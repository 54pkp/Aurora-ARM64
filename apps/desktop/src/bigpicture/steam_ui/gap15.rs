//! Responsive shelves for the account-backed Installed and Soundtracks tabs.
use egui::{Id, Rect, Ui, load::{Bytes, BytesLoadResult, BytesLoader, BytesPoll, LoadError}};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::Semaphore};

#[path = "gap15_rules.rs"]
mod rules;
pub(super) use rules::{Gallery, Section, dated_bucket};

/// Keep the old six-column packer for six-up views; smaller or larger layouts
/// use the same stable source indices and section breaks with their actual columns.
pub(super) enum ShelfRows {
    Six(rules::Shelves),
    Reflow { cells: Vec<rules::Cell>, headings: Vec<(Section, f32)>, rows: Vec<usize> },
}

impl ShelfRows {
    pub(super) fn pack(grid: Gallery, columns: usize, keys: impl IntoIterator<Item = Section>) -> Self {
        if columns == 6 { return Self::Six(rules::Shelves::pack(grid, keys)); }
        let cols = columns.max(1);
        let (mut cells, mut headings, mut rows) = (Vec::new(), Vec::new(), Vec::new());
        let (mut previous, mut column, mut y) = (None, 0, 0.0);
        for key in keys {
            let changed = previous != Some(key);
            if changed || column == cols {
                if !rows.is_empty() { y += grid.pitch() + if changed { 90.0 * grid.u } else { 0.0 }; }
                rows.push(cells.len());
                column = 0;
            }
            if changed && key != Section::Flat { headings.push((key, y - grid.heading_lead())); }
            cells.push(rules::Cell { row: rows.len() - 1, col: column, y });
            column += 1;
            previous = Some(key);
        }
        Self::Reflow { cells, headings, rows }
    }
    pub(super) fn cells(&self) -> &[rules::Cell] {
        match self { Self::Six(s) => &s.cells, Self::Reflow { cells, .. } => cells }
    }
    pub(super) fn headings(&self) -> &[(Section, f32)] {
        match self { Self::Six(s) => &s.headings, Self::Reflow { headings, .. } => headings }
    }
    /// Page by the real vertical distance between packed row starts. Section
    /// headings consume viewport space; at least the adjacent row remains
    /// reachable even when the clip is shorter than one row.
    pub(super) fn page_visible(&self, from: Option<usize>, down: bool, clip: Rect) -> Option<usize> {
        if !clip.is_finite() || !clip.is_positive() { return None; }
        let cells = self.cells();
        let Some(cell) = from.and_then(|i| cells.get(i)) else {
            return self.page(from, down, 1);
        };
        let height = clip.height();
        let target = if down {
            let end = cells.partition_point(|next| next.y - cell.y <= height);
            cells[end - 1].row
        } else {
            let first = cells.partition_point(|next| cell.y - next.y > height);
            cells[first].row
        };
        self.page(from, down, target.abs_diff(cell.row))
    }

    pub(super) fn page(&self, from: Option<usize>, down: bool, count: usize) -> Option<usize> {
        match self {
            Self::Six(s) => s.page(from, down, count),
            Self::Reflow { cells, rows, .. } => {
                if rows.is_empty() { return None; }
                let Some(cell) = from.and_then(|i| cells.get(i)) else { return down.then_some(0); };
                let step = count.max(1);
                let row = if down { cell.row.saturating_add(step).min(rows.len()-1) }
                          else { cell.row.saturating_sub(step) };
                let end = rows.get(row+1).copied().unwrap_or(cells.len());
                Some((rows[row] + cell.col).min(end-1))
            }
        }
    }
}

pub(super) fn shelf_grid(metrics: &super::LibraryGridMetrics, unit: f32, album: bool) -> Gallery {
    Gallery { u: unit, album, edge: metrics.gutter, gap: metrics.gap, width: metrics.card_w,
        height: if album { metrics.card_w } else { metrics.card_h }, row_gap: metrics.row_gap,
        installed_recent_css: None }
}


#[derive(Clone, Copy)]
pub(super) struct Reference<'a> {
    pub grid: Gallery,
    pub steam_root: &'a Path,
    pub installed: &'a [model::InstalledGame],
    pub runtime: &'a Handle,
}

pub(super) fn candidate(model: &super::LibraryModel) -> bool {
    use super::LibraryTab;
    matches!(
        model.active_tab,
        LibraryTab::Installed | LibraryTab::Soundtracks
    ) && !model.loading_library
        && !model.games.is_empty()
        && model.drilled_collection.is_none()
        && !model.search_open
        && model.search_query.is_empty()
}

pub(super) fn heading(key: Section) -> Option<std::borrow::Cow<'static, str>> {
    use i18n::t;
    let han = i18n::language() == i18n::Lang::SimplifiedChinese;
    Some(match key {
        Section::Flat => return None,
        Section::Unknown => t!("Unknown").into(),
        Section::Never if han => "从不".into(),
        Section::Never => t!("Never").into(),
        Section::Recent => t!("Recent").into(),
        Section::Year(y) => y.to_string().into(),
        Section::Month(m) if han => {
            let months = [
                "一月",
                "二月",
                "三月",
                "四月",
                "五月",
                "六月",
                "七月",
                "八月",
                "九月",
                "十月",
                "十一月",
                "十二月",
            ];
            (*months.get(usize::from(m.checked_sub(1)?))?).into()
        }
        Section::Month(m) => {
            let names = [
                t!("January"),
                t!("February"),
                t!("March"),
                t!("April"),
                t!("May"),
                t!("June"),
                t!("July"),
                t!("August"),
                t!("September"),
                t!("October"),
                t!("November"),
                t!("December"),
            ];
            (*names.get(usize::from(m.checked_sub(1)?))?).into()
        }
    })
}

// The cache root may itself be a legitimate library mount. Nothing below
// that root may redirect a lookup to a sibling app or another filesystem.
fn plain_dir(dir: &Path) -> bool {
    dir.symlink_metadata().is_ok_and(|m| m.is_dir() && !local::is_symlink_or_reparse(&m))
}

fn library_cache(root: &Path) -> Option<std::path::PathBuf> {
    if !root.is_absolute() { return None; }
    let parent = root.join("appcache");
    let cache = parent.join("librarycache");
    (plain_dir(&parent) && plain_dir(&cache)).then_some(cache)
}

fn dimensions(path: &Path) -> Option<(u32, u32)> {
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() || local::is_symlink_or_reparse(&m) || m.len() > LOCAL_ART_MAX_BYTES { return None; }
    let file = std::fs::File::open(path).ok()?;
    static_art_dimensions(std::io::BufReader::new(file))
}

const LOCAL_ART_MAX_BYTES: u64 = 8 * 1024 * 1024;

fn static_art_dimensions(reader: impl std::io::BufRead + std::io::Seek) -> Option<(u32, u32)> {
    // Steam cache filenames can keep a JPEG suffix around PNG content.
    let reader = image::ImageReader::new(reader).with_guessed_format().ok()?;
    match reader.format()? {
        image::ImageFormat::Jpeg | image::ImageFormat::Png | image::ImageFormat::WebP =>
            reader.into_dimensions().ok(),
        _ => None,
    }
}

const ART_EXTS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
const ALBUM_NAMES: [&str; 9] = [
    "album_cover", "albumcover", "cover_art", "album", "cover", "front", "folder", "albumart", "jacket",
];

/// Select by intent, resolution, then lexical path, not OS enumeration order.
/// Metadata-only probing is bounded; for huge directories still try common exact names.
fn ranked_album(dir: &Path, hashed: bool) -> Vec<std::path::PathBuf> {
    if !plain_dir(dir) { return Vec::new(); }
    let Ok(entries) = dir.read_dir() else { return Vec::new(); };
    let mut entries = entries.take(257).flatten().map(|e| e.path()).collect::<Vec<_>>();
    if entries.len() == 257 {
        if hashed { return Vec::new(); }
        entries = ALBUM_NAMES.iter().flat_map(|name| ART_EXTS.iter().map(move |ext| dir.join(format!("{name}.{ext}")))).collect();
    }
    let mut ranked = entries.into_iter().filter_map(|path| {
        let ext = path.extension()?.to_str()?;
        if !ART_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)) { return None; }
        let name = path.file_stem()?.to_str()?.to_ascii_lowercase();
        let priority = if hashed {
            if name.len() != 40 || !name.bytes().all(|c| c.is_ascii_hexdigit()) { return None; }
            0
        } else {
            ALBUM_NAMES.iter().position(|&known| known == name)?
        };
        let (w,h) = verified_album_dimensions(&path)?;
        let side = w.min(h);
        if !valid_album_dimensions(w, h, hashed) { return None; }
        Some((priority, std::cmp::Reverse(side), path))
    }).collect::<Vec<_>>();
    ranked.sort_unstable();
    ranked.into_iter().take(4).map(|(_,_,path)| path).collect()
}

// Album sources are often genuine 3000x3000 square artwork. Only this
// purpose-specific worker may accept those pixels, and it publishes a
// bounded thumbnail rather than the original full-size raster to egui.
const ALBUM_MAX_SIDE: u32 = 4096;
const ALBUM_THUMB_SIDE: u32 = 768;

fn valid_album_dimensions(w: u32, h: u32, hashed: bool) -> bool {
    let side = w.min(h);
    (128..=ALBUM_MAX_SIDE).contains(&side) && w.max(h) <= ALBUM_MAX_SIDE
        && (!hashed || (w == h && side >= 256)) && w.abs_diff(h) <= side / 8
}

#[derive(Clone, Copy)]
enum AlbumSourceKind { Named, Hashed, Fallback(CachedArtwork) }

fn album_thumbnail(bytes: &[u8], kind: AlbumSourceKind) -> Option<(Bytes, egui::Vec2)> {
    if bytes.is_empty() || bytes.len() as u64 > LOCAL_ART_MAX_BYTES { return None; }
    let (w,h) = static_art_dimensions(std::io::Cursor::new(bytes))?;
    let valid = match kind {
        AlbumSourceKind::Named => valid_album_dimensions(w,h,false),
        AlbumSourceKind::Hashed => valid_album_dimensions(w,h,true),
        AlbumSourceKind::Fallback(kind) => valid_game_art_size(kind,w,h),
    };
    if !valid { return None; }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(if matches!(kind, AlbumSourceKind::Fallback(_)) { 8192 } else { ALBUM_MAX_SIDE });
    limits.max_image_height = limits.max_image_width;
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    if (decoded.width(), decoded.height()) != (w,h) { return None; }
    let thumbnail = if w.max(h) > ALBUM_THUMB_SIDE {
        decoded.resize(ALBUM_THUMB_SIDE, ALBUM_THUMB_SIDE, image::imageops::FilterType::Triangle)
    } else { decoded };
    let (w,h) = (thumbnail.width(), thumbnail.height());
    if w == 0 || h == 0 || w.max(h) > ALBUM_THUMB_SIDE { return None; }
    let mut output = std::io::Cursor::new(Vec::new());
    thumbnail.write_to(&mut output, image::ImageFormat::Png).ok()?;
    let output = output.into_inner();
    (output.len() as u64 <= LOCAL_ART_MAX_BYTES)
        .then(|| (Bytes::from(output), egui::vec2(w as f32,h as f32)))
}

fn file_url(path: std::path::PathBuf) -> Option<String> {
    reqwest::Url::from_file_path(path).ok().map(|u| u.to_string())
}

/// Resolve only this soundtrack's album: explicit app-cache art, installed
/// album art for a matching manifest, or the app's best hashed square.
/// Each tier has a bounded number of decode attempts so a malformed preferred
/// candidate does not permanently hide the next valid cover or fallback.
fn album_candidates(root: &Path, app_id: model::AppId, installs: &[model::InstalledGame])
    -> Vec<(std::path::PathBuf, AlbumSourceKind)>
{
    if app_id == 0 || !root.is_absolute() { return Vec::new(); }
    let cached = library_cache(root).map(|p| p.join(app_id.to_string()));
    let mut candidates = Vec::new();
    if let Some(dir) = &cached {
        candidates.extend(ranked_album(dir,false).into_iter().map(|path|(path,AlbumSourceKind::Named)));
    }
    let mut dirs: Vec<_> = installs.iter()
        .filter_map(|g| local::soundtrack::cover_directory(app_id, g)).collect();
    dirs.sort();
    dirs.dedup();
    candidates.extend(dirs.iter().flat_map(|dir| ranked_album(dir,false)).take(4)
        .map(|path|(path,AlbumSourceKind::Named)));
    if let Some(dir) = &cached {
        candidates.extend(ranked_album(dir,true).into_iter().map(|path|(path,AlbumSourceKind::Hashed)));
    }
    candidates
}

#[cfg(test)]
fn album_file(root: &Path, app_id: model::AppId, installs: &[model::InstalledGame]) -> Option<String> {
    album_candidates(root,app_id,installs).into_iter().next().and_then(|(path,_)|file_url(path))
}

fn read_album_source(root: &Path, app: model::AppId, installs: &[model::InstalledGame], lang: &str)
    -> Option<(Bytes,egui::Vec2)>
{
    let decode = |path: &Path, kind| {
        let bytes = crate::local_art::read_verified_art_source(path, LOCAL_ART_MAX_BYTES)?;
        album_thumbnail(&bytes,kind)
    };
    for (path,kind) in album_candidates(root,app,installs) {
        if let Some(source) = decode(&path,kind) { return Some(source); }
    }
    // The ordinary existing same-App fallback probes retain their slot/locale
    // restrictions. Only fully verified bytes, never the raw file URI, leave
    // this worker. This also fixes cold-cache portrait/header fallback.
    for capsule in [true,false] {
        if let Some(path) = game_cache_file(root,app,capsule,lang)
            .and_then(|uri|reqwest::Url::parse(&uri).ok()?.to_file_path().ok())
        {
            if let Some(source) = decode(&path,AlbumSourceKind::Fallback(CachedArtwork::for_game_card(capsule))) {
                return Some(source);
            }
        }
    }
    None
}

pub(super) type ArtRoot<'a> = (&'a Path, &'a Handle);

/// Steam root, runtime, and the active account's numeric userdata directory.
pub(in super::super) type PortraitArt<'a> = (&'a Path, &'a Handle, u32);

fn steam_artwork_language() -> &'static str {
    client::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name())
}

#[derive(Clone, Copy)]
enum CachedArtwork { Header, Portrait, Hero }

impl CachedArtwork {
    fn for_game_card(capsule: bool) -> Self {
        if capsule { Self::Portrait } else { Self::Header }
    }

    fn slot(self) -> &'static str {
        match self {
            Self::Header => "header.jpg",
            Self::Portrait => "library_600x900.jpg",
            Self::Hero => "library_hero.jpg",
        }
    }

    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Header => &["header", "library_header"],
            Self::Portrait => model::art::PORTRAIT_STEMS,
            Self::Hero => &["library_hero"],
        }
    }
}

fn verified_album_dimensions(path: &Path) -> Option<(u32,u32)> {
    crate::local_art::verified_art_dimensions(path, LOCAL_ART_MAX_BYTES)
}

fn game_cache_file(root: &Path, app: model::AppId, capsule: bool, lang: &str) -> Option<String> {
    let kind = CachedArtwork::for_game_card(capsule);
    let catalog = model::art::catalog_paths_by_locale(app, kind.slot(), lang);
    // Album fallback uses the identical existing slot/locale resolver but
    // even candidate header probes use pinned verified handles.
    cached_game_file_with_reader(root,app,kind,lang,CachedCatalog::Ordered(&catalog),false,&[],verified_album_dimensions)
}

// Neither a suffix nor a PICS flag alone proves a denser source. When
// a valid standard same-locale card is present, a high-density alternative
// must have more source pixels on both axes. This is a lower-bound check,
// not proof of an independently authored 2x image; provenance is separate.
fn valid_game_art_with_pixel_gain(
    path: std::path::PathBuf, kind: CachedArtwork, baseline: Option<(u32, u32)>, rejected: &[String],
) -> Option<String> {
    valid_game_art_with_reader(path,kind,baseline,rejected,dimensions)
}

type ArtDimensions = fn(&Path) -> Option<(u32,u32)>;

fn valid_game_art_with_reader(
    path: std::path::PathBuf, kind: CachedArtwork, baseline: Option<(u32,u32)>, rejected: &[String], read: ArtDimensions,
) -> Option<String> {
    let (w, h) = read(&path)?;
    if baseline.is_some_and(|(bw, bh)| w <= bw || h <= bh) {
        return None;
    }
    valid_game_art_size(kind, w, h).then(|| file_url(path)).flatten()
        .filter(|uri| !rejected.contains(uri))
}

fn valid_game_art_size(kind: CachedArtwork, w: u32, h: u32) -> bool {
    // Raw same-app file URIs decode at their original dimensions. Limit
    // decoded pixels as well as compressed bytes before admitting a texture.
    // 4096x2160 is the largest admitted Hero; normal 1x/2x cards fit easily.
    if w == 0 || h == 0 || w > 8192 || h > 8192
        || u64::from(w)*u64::from(h)>4096*2160 { return false; }
    match kind {
        CachedArtwork::Portrait => w < h,
        CachedArtwork::Header => w > h && h <= 4096,
        // Local file URLs are decoded at their original dimensions.
        CachedArtwork::Hero => w > h && w <= 4096 && h <= 2160,
    }
}

fn local_art_dimensions(uri: &str) -> Option<(u32, u32)> {
    // Only called for a resolved app-owned local file URL, not a remote URI.
    let path = reqwest::Url::parse(uri).ok()?.to_file_path().ok()?;
    dimensions(&path)
}

#[cfg(test)]
fn exact_cached_game_art(
    dir: &Path, relative: &str, kind: CachedArtwork, baseline: Option<(u32, u32)>, rejected: &[String],
) -> Option<String> {
    exact_cached_art_with_reader(dir,relative,kind,baseline,rejected,dimensions)
}

fn exact_cached_art_with_reader(
    dir: &Path, relative: &str, kind: CachedArtwork, baseline: Option<(u32, u32)>, rejected: &[String], read: ArtDimensions,
) -> Option<String> {
    if model::art::catalog_slot(relative) != Some(kind.slot()) { return None; }
    let mut parts = relative.split('/').peekable();
    let mut path = dir.to_owned();
    let mut depth = 0;
    while let Some(part) = parts.next() {
        if parts.peek().is_some() {
            depth += 1;
            if depth > 3 || part.is_empty() || part.len() > 128
                || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            { return None; }
            path.push(part);
            if !plain_dir(&path) { return None; }
        } else {
            path.push(part);
        }
    }
    valid_game_art_with_reader(path, kind, baseline, rejected,read)
}

fn custom_card_file(root: &Path, account: u32, app: model::AppId, kind: CachedArtwork, rejected: &[String]) -> Option<String> {
    if app == 0 || account == 0 || !root.is_absolute() { return None; }
    let suffix = match kind {
        CachedArtwork::Header => "",
        CachedArtwork::Portrait => "p",
        CachedArtwork::Hero => return None,
    };
    let owner = account.to_string();
    let mut grid = root.to_owned();
    for segment in ["userdata", owner.as_str(), "config", "grid"] {
        grid.push(segment);
        if !plain_dir(&grid) { return None; }
    }
    let stem = format!("{app}{suffix}");
    if let Some(found) = ART_EXTS.into_iter().find_map(|ext| {
        valid_game_art_with_pixel_gain(grid.join(format!("{stem}.{ext}")), kind, None, rejected)
    }) {
        return Some(found);
    }
    // On case-sensitive Linux/Android filesystems, user-copied SteamGridDB
    // overrides may carry uppercase extensions (e.g. `70300p.PNG`). Perform a
    // bounded deterministic scan of the owner's grid folder only when the
    // direct lowercase probe missed (on case-insensitive Windows, the direct
    // probe already matched the file and a second scan would alias `rejected`).
    if cfg!(windows) {
        return None;
    }
    let mut matched: Vec<std::path::PathBuf> = grid.read_dir().ok()?.take(256).flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_stem().and_then(|s| s.to_str()) == Some(stem.as_str())
                && path.extension().and_then(|e| e.to_str())
                    .is_some_and(|ext| ART_EXTS.iter().any(|allowed| allowed.eq_ignore_ascii_case(ext)))
        })
        .collect();
    matched.sort_unstable();
    matched.into_iter().find_map(|path| valid_game_art_with_pixel_gain(path, kind, None, rejected))
}

#[cfg(test)]
fn portrait_file(
    root: &Path, account: u32, app: model::AppId, lang: &str, catalog: &[Vec<String>; 3], prefer_2x: bool,
) -> Option<String> {
    custom_card_file(root, account, app, CachedArtwork::Portrait, &[])
        .or_else(|| cached_game_file_with_density(root, app, CachedArtwork::Portrait, lang, catalog, prefer_2x))
}

#[cfg(test)]
fn header_file(
    root: &Path, account: u32, app: model::AppId, lang: &str, catalog: &[Vec<String>; 3], prefer_2x: bool,
) -> Option<String> {
    custom_card_file(root, account, app, CachedArtwork::Header, &[])
        .or_else(|| cached_game_file_with_density(root, app, CachedArtwork::Header, lang, catalog, prefer_2x))
}

// A card's PICS catalog retains density metadata instead of flattening the
// tiers before the local named-cache fallback has a chance to find that tier.
fn card_file_with_tiers(
    root: &Path, account: u32, app: model::AppId, kind: CachedArtwork, lang: &str,
    catalog: &model::art::LocaleDensityPaths, prefer_2x: bool, rejected: &[String],
) -> Option<String> {
    custom_card_file(root, account, app, kind, rejected)
        .or_else(|| cached_game_file_ordered(root, app, kind, lang, CachedCatalog::Tiered(catalog), prefer_2x, rejected))
}

#[derive(Clone, Copy)]
enum CachedCatalog<'a> {
    Ordered(&'a [Vec<String>; 3]),
    Tiered(&'a model::art::LocaleDensityPaths),
}

/// Resolve only this app's exact or bounded named cache entries, in locale order.
fn cached_game_file(
    root: &Path, app: model::AppId, kind: CachedArtwork, lang: &str, catalog: &[Vec<String>; 3],
) -> Option<String> {
    cached_game_file_with_density(root, app, kind, lang, catalog, false)
}

fn cached_game_file_with_density(
    root: &Path, app: model::AppId, kind: CachedArtwork, lang: &str, catalog: &[Vec<String>; 3], prefer_2x: bool,
) -> Option<String> {
    cached_game_file_ordered(root, app, kind, lang, CachedCatalog::Ordered(catalog), prefer_2x, &[])
}

fn cached_game_file_ordered(
    root: &Path, app: model::AppId, kind: CachedArtwork, lang: &str, catalog: CachedCatalog<'_>, prefer_2x: bool, rejected: &[String],
) -> Option<String> {
    cached_game_file_with_reader(root,app,kind,lang,catalog,prefer_2x,rejected,dimensions)
}

#[allow(clippy::too_many_arguments)]
fn cached_game_file_with_reader(
    root: &Path, app: model::AppId, kind: CachedArtwork, lang: &str, catalog: CachedCatalog<'_>, prefer_2x: bool, rejected: &[String],
    read: ArtDimensions,
) -> Option<String> {
    if app == 0 || !root.is_absolute() { return None; }
    let cache = library_cache(root)?;
    let dir = cache.join(app.to_string());
    let safe_dir = plain_dir(&dir);
    // The catalog is already scoped to this app and artwork slot.
    let exact = |paths: &[String], baseline: Option<(u32, u32)>| {
        if !safe_dir { return None; }
        paths.iter().find_map(|relative| exact_cached_art_with_reader(&dir, relative, kind, baseline, rejected,read))
    };
    let preferred_current = match catalog {
        CachedCatalog::Ordered(groups) => Some(&groups[0]),
        CachedCatalog::Tiered(groups) if !prefer_2x => Some(&groups[0][0]),
        // A high-density exact path must not skip the local standard
        // comparison when both real files are available.
        CachedCatalog::Tiered(_) => None,
    };
    if let Some(value) = preferred_current.and_then(|paths| exact(paths, None)) { return Some(value); }
    // Probe only bounded, ordinary app-owned folders. Flat and nested files
    // use the same locale order; never roam other app or userdata directories.
    let mut hashes = Vec::new();
    if safe_dir && let Ok(entries) = dir.read_dir() {
        let entries: Vec<_> = entries.take(129).collect();
        if entries.len() <= 128 {
            hashes = entries.into_iter().flatten().filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let path = entry.path();
                (name.len() == 40 && name.bytes().all(|b| b.is_ascii_hexdigit()) && plain_dir(&path))
                    .then_some(path)
            }).collect();
            // The outer 128-entry guard already bounds this scan. Discarding
            // every hash at 17 also lost valid covers among old asset versions.
            hashes.sort_unstable();
        }
    }
    let localized = !lang.is_empty() && lang.len() <= 32
        && lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let named = |language: &str, density: Option<bool>, baseline: Option<(u32, u32)>, other_tier: &[String]| {
        named_cached_game_art(
            &cache, &dir, safe_dir, &hashes, app, kind, language, prefer_2x, density, baseline, other_tier, rejected,read,
        )
    };
    let selected = match catalog {
        CachedCatalog::Ordered(groups) => {
            // Preserve the independent Hero/legacy resolver's previous order.
            if localized && !lang.eq_ignore_ascii_case("english") {
                if let Some(value) = named(lang, None, None, &[]) { return Some(value); }
            }
            exact(&groups[1], None)
                .or_else(|| named("english", None, None, &[]))
                .or_else(|| exact(&groups[2], None))
                .or_else(|| named("", None, None, &[]))
        }
        CachedCatalog::Tiered(groups) => {
            let locale = |tiers: &[Vec<String>; 2], language: Option<&str>| {
                let alternate = || {
                    exact(&tiers[1], None).or_else(|| {
                        language.and_then(|name| named(name, Some(!prefer_2x), None, &tiers[0]))
                    })
                };
                if prefer_2x {
                    // Check actual source dimensions for both declared PICS
                    // and named dense candidates. Missing local standard art
                    // leaves density unverified, not an automatic rejection.
                    let standard = alternate();
                    let baseline = standard.as_deref().and_then(local_art_dimensions);
                    exact(&tiers[0], baseline)
                        .or_else(|| language.and_then(|name| named(name, Some(true), baseline, &tiers[1])))
                        .or(standard)
                } else {
                    exact(&tiers[0], None)
                        .or_else(|| language.and_then(|name| named(name, Some(false), None, &tiers[1])))
                        .or_else(alternate)
                }
            };
            // Finish both densities of the current locale before English or
            // default. Exact PICS wins within its tier, but a genuine named
            // preferred-density file must not lose to an alternate-density exact one.
            locale(&groups[0], localized.then_some(lang))
                .or_else(|| if !lang.eq_ignore_ascii_case("english") {
                    locale(&groups[1], Some("english"))
                } else { None })
                .or_else(|| locale(&groups[2], Some("")))
        }
    };
    selected
        .or_else(|| {
            // Steam's generated portrait is separate from its authored capsules.
            // Keep it last, probing the bounded app/hash folders first and then
            // legacy flat `{app}_portrait*.png` files in librarycache.
            if !matches!(kind, CachedArtwork::Portrait) { return None; }
            let generated = |filename: &str| {
                let nested = if safe_dir {
                    std::iter::once(dir.as_path()).chain(hashes.iter().map(|p| p.as_path()))
                        .find_map(|folder| valid_game_art_with_reader(folder.join(filename), kind, None, rejected,read))
                } else {
                    None
                };
                nested.or_else(|| {
                    valid_game_art_with_reader(cache.join(format!("{app}_{filename}")), kind, None, rejected,read)
                })
            };
            (localized && !lang.eq_ignore_ascii_case("english"))
                .then(|| generated(&format!("portrait_{lang}.png"))).flatten()
                .or_else(|| generated("portrait_english.png"))
                .or_else(|| generated("portrait.png"))
        })
}

// PICS can identify an unsuffixed filename as image2x. Do not let the
// name probe reclaim that same file as 1x (or compare it to itself).
fn declared_in_other_density(relative: &Path, other_tier: &[String]) -> bool {
    other_tier.iter().any(|declared| {
        let mut actual = relative.components();
        Path::new(declared).components().all(|part| {
            actual.next().is_some_and(|candidate| {
                if cfg!(windows) {
                    part.as_os_str().eq_ignore_ascii_case(candidate.as_os_str())
                } else {
                    part == candidate
                }
            })
        }) && actual.next().is_none()
    })
}

#[allow(clippy::too_many_arguments)]
fn named_cached_game_art(
    cache: &Path, dir: &Path, safe_dir: bool, hashes: &[std::path::PathBuf],
    app: model::AppId, kind: CachedArtwork, lang: &str, prefer_2x: bool, only_density: Option<bool>,
    baseline: Option<(u32, u32)>, other_tier: &[String], rejected: &[String], read: ArtDimensions,
) -> Option<String> {
    let suffix = if lang.is_empty() { String::new() } else { format!("_{lang}") };
    // Preserve the exact PICS candidates checked by the caller. For the
    // named card fallback, finish each density tier across all same-app
    // layouts before accepting another density. Never fall to English for 2x.
    // The independently resolved wallpaper retains its existing layout order.
    let mut deferred_flat = Vec::new();
    for dense in [prefer_2x, !prefer_2x] {
        if only_density.is_some_and(|requested| requested != dense) { continue; }
        let mut filenames = Vec::new();
        for base in kind.names() {
            for ext in ART_EXTS {
                if dense {
                    filenames.push(format!("{base}{suffix}_2x.{ext}"));
                    if !lang.is_empty() { filenames.push(format!("{base}_2x{suffix}.{ext}")); }
                } else {
                    filenames.push(format!("{base}{suffix}.{ext}"));
                }
            }
        }

        // Within a density tier, prefer the modern app-owned directory
        // (including bounded hashed folders) over a legacy flat filename.
        if safe_dir {
            for name in &filenames {
                for folder in std::iter::once(dir).chain(hashes.iter().map(|path| path.as_path())) {
                    let path = folder.join(name);
                    if !other_tier.is_empty() && path.strip_prefix(dir)
                        .is_ok_and(|relative| declared_in_other_density(relative, other_tier))
                    {
                        continue;
                    }
                    if let Some(value) = valid_game_art_with_reader(path, kind, baseline, rejected,read) {
                        return Some(value);
                    }
                }
            }
        }
        if matches!(kind, CachedArtwork::Hero) {
            deferred_flat.extend(filenames);
        } else if let Some(value) = filenames.iter().find_map(|name| {
            valid_game_art_with_reader(cache.join(format!("{app}_{name}")), kind, baseline, rejected,read)
        }) {
            return Some(value);
        }
    }
    deferred_flat.into_iter().find_map(|name| {
        valid_game_art_with_reader(cache.join(format!("{app}_{name}")), kind, baseline, rejected,read)
    })
}

// Short-lived lookup state is explicitly bounded, not one indefinitely
// retained egui temp-map value per visited game/source. A checked result is
// admitted only by the exact still-current worker ticket.
#[derive(Clone)]
enum ArtProbe<T> { Pending(u64), Checked(T) }
struct ArtProbeState<T> {
    next:u64,
    entries:std::collections::VecDeque<(Id,Instant,ArtProbe<T>)>,
}
struct ArtworkMemo<T>(egui::mutex::Mutex<ArtProbeState<T>>);
impl<T> Default for ArtworkMemo<T> {
    fn default()->Self {
        Self(egui::mutex::Mutex::new(ArtProbeState{next:0,entries:Default::default()}))
    }
}
impl<T:Clone> ArtworkMemo<T> {
    const MAX_ENTRIES:usize=512;
    const TTL:Duration=Duration::from_secs(180);

    fn prune(state:&mut ArtProbeState<T>,now:Instant){
        state.entries.retain(|(_,when,_)|now.saturating_duration_since(*when)<Self::TTL);
    }
    fn get(&self,key:Id,now:Instant)->Option<ArtProbe<T>> {
        let mut state=self.0.lock();
        Self::prune(&mut state,now);
        let pos=state.entries.iter().position(|(id,_,_)|*id==key)?;
        let entry=state.entries.remove(pos)?;
        let result=entry.2.clone();
        state.entries.push_back(entry); // LRU recency, not an immortal TTL
        Some(result)
    }
    fn begin(&self,key:Id,now:Instant)->Option<u64>{
        let mut state=self.0.lock();
        Self::prune(&mut state,now);
        if state.entries.iter().any(|(id,_,entry)|*id==key&&matches!(entry,ArtProbe::Pending(_))){
            return None;
        }
        state.entries.retain(|(id,_,_)|*id!=key);
        let ticket=state.next.checked_add(1)?;
        state.next=ticket;
        while state.entries.len()>=Self::MAX_ENTRIES{state.entries.pop_front();}
        state.entries.push_back((key,now,ArtProbe::Pending(ticket)));
        Some(ticket)
    }
    fn complete(&self,key:Id,ticket:u64,now:Instant,resolve:impl FnOnce()->T)->bool{
        let mut state=self.0.lock();
        Self::prune(&mut state,now);
        let Some(pos)=state.entries.iter().position(|(id,_,entry)|
            *id==key&&matches!(entry,ArtProbe::Pending(current) if *current==ticket))
        else{return false;};
        // Keep byte publication within this same ticket fence. A late worker
        // must not repopulate the compressed LRU after a reset or replacement.
        let result=resolve();
        state.entries.remove(pos);
        state.entries.push_back((key,now,ArtProbe::Checked(result)));
        true
    }
    fn clear(&self){self.0.lock().entries.clear();} // tickets never reused on reset
}

#[derive(Clone)]
struct CardResolved {local:Option<String>,rejected:Vec<String>}

/// Bytes supplied only by same-app artwork resolvers, not a general file loader.
/// Keep a small compressed LRU so a texture can reload after a GPU eviction.
#[derive(Default)]
struct LocalGameArtBytes(
    egui::mutex::Mutex<std::collections::VecDeque<(String, (Bytes, egui::Vec2))>>,
    ArtworkMemo<CardResolved>,
    ArtworkMemo<Option<String>>,
    ArtworkMemo<Option<String>>,
);

impl LocalGameArtBytes {
    fn contains(&self, uri: &str) -> bool {
        self.0.lock().iter().any(|(key, _)| key == uri)
    }

    fn insert(&self, uri: String, source: (Bytes, egui::Vec2)) {
        const MAX_BYTES: usize = 24 * 1024 * 1024;
        if source.0.len()>MAX_BYTES{return;}
        let mut entries = self.0.lock();
        entries.retain(|(key, _)| key != &uri);
        let mut total = source.0.len() + entries.iter().map(|(_, (data, _))| data.len()).sum::<usize>();
        while total > MAX_BYTES || entries.len() >= 64 {
            let Some((_, oldest)) = entries.pop_front() else { break };
            total -= oldest.0.len();
        }
        entries.push_back((uri, source));
    }
}

impl BytesLoader for LocalGameArtBytes {
    fn id(&self) -> &str { egui::generate_loader_id!(LocalGameArtBytes) }

    fn load(&self, _: &egui::Context, uri: &str) -> BytesLoadResult {
        let mut entries = self.0.lock();
        let index = entries.iter().position(|(key, _)| key == uri).ok_or(LoadError::NotSupported)?;
        let entry = entries.remove(index).expect("the artwork LRU is locked");
        let (bytes, size) = entry.1.clone();
        entries.push_back(entry);
        Ok(BytesPoll::Ready { size: Some(size), bytes, mime: None })
    }

    // egui also calls this when uploading a texture. Keep the bounded source
    // cache across uploads; a full image reset still drops all sources.
    fn forget(&self, _: &str) {}
    fn forget_all(&self) {
        // Retire all probe tickets before clearing their byte backing.
        self.1.clear();self.2.clear();self.3.clear();
        self.0.lock().clear();
    }
    fn byte_size(&self) -> usize { self.0.lock().iter().map(|(_, (data, _))| data.len()).sum() }
}

fn local_game_art_loader(ui: &Ui) -> Arc<LocalGameArtBytes> {
    let loader = ui.data_mut(|d| d.get_temp_mut_or_default::<Arc<LocalGameArtBytes>>(
        Id::new("steam-local-game-art-loader"),
    ).clone());
    if !ui.ctx().is_loader_installed(loader.id()) {
        ui.ctx().add_bytes_loader(loader.clone());
    }
    loader
}

fn read_selected_game_art(root: &Path, uri: &str, kind: CachedArtwork) -> Option<(Bytes, egui::Vec2)> {
    use std::io::Read as _;
    let path = reqwest::Url::parse(uri).ok()?.to_file_path().ok()?;
    let relative = path.strip_prefix(root).ok()?;
    if !relative.components().all(|c| matches!(c, std::path::Component::Normal(_))) { return None; }
    if path.ancestors().skip(1).take_while(|dir| *dir != root).any(|dir| !plain_dir(dir)) { return None; }
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || local::is_symlink_or_reparse(&metadata) || metadata.len() > LOCAL_ART_MAX_BYTES {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() || local::is_symlink_or_reparse(&opened) { return None; }
    let mut bytes = Vec::new();
    file.take(LOCAL_ART_MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LOCAL_ART_MAX_BYTES { return None; }
    let (w, h) = static_art_dimensions(std::io::Cursor::new(&bytes))?;
    valid_game_art_size(kind, w, h).then(|| (Bytes::from(bytes), egui::vec2(w as f32, h as f32)))
}

/// Card artwork lookup result distinguishing an in-flight/throttled local disk
/// probe (`pending = true`) from a completed probe so callers paint a clean dark
/// matte (or retain a resident texture) during `Loading` instead of flashing
/// white missing-title text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct CardArtLookup {
    pub urls: Vec<String>,
    pub pending: CardArtProbe,
}

/// Preserve the resolver's source even when there are no candidate URLs yet.
/// Both Home and Library forward this value unchanged to the shared painter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum CardArtProbe {
    Pending(Id),
    Checked(Id),
}

impl CardArtProbe {
    pub(in super::super) fn source(self) -> Id {
        match self { Self::Pending(source) | Self::Checked(source) => source }
    }

    pub(in super::super) fn is_pending(self) -> bool {
        matches!(self, Self::Pending(_))
    }
}

// No slot, density or geometry here: Header and Portrait may retain one another
// within a source. None is the remote-only route, distinct from every Steam root.
pub(in super::super) fn card_art_source(root: Option<&Path>, language: &str) -> Id {
    Id::new(("steam-card-resident-source", root, language))
}

impl CardArtLookup {
    fn waiting(source: Id) -> Self {
        Self { urls: Vec::new(), pending: CardArtProbe::Pending(source) }
    }

    fn checked(source: Id, urls: Vec<String>) -> Self {
        Self { urls, pending: CardArtProbe::Checked(source) }
    }
}

impl Default for CardArtLookup {
    fn default() -> Self {
        Self::checked(card_art_source(None, steam_artwork_language()), Vec::new())
    }
}

/// Shared portrait-only order for Steam Home and Library: a verified local
/// portrait first, then the language-aware CDN/sized-image cache.
pub(in super::super) fn portrait_art(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId, base_rect: Rect,
) -> CardArtLookup {
    card_art_lookup(ui, art, app, base_rect, CachedArtwork::Portrait, false, steam_artwork_language())
}

/// Featured landscape art: only the same game's validated header, local first.
pub(in super::super) fn header_art(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId, base_rect: Rect,
) -> CardArtLookup {
    card_art_lookup(ui, art, app, base_rect, CachedArtwork::Header, false, steam_artwork_language())
}

/// Prefetch variant of [`portrait_art`] allowing offscreen adjacent carousel slots
/// (`0..=4` / `focused ± 2`) to warm local disk probes and GPU textures in advance.
pub(in super::super) fn prefetch_portrait_urls(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId, base_rect: Rect,
) -> CardArtLookup {
    card_art_lookup(ui, art, app, base_rect, CachedArtwork::Portrait, true, steam_artwork_language())
}

/// Prefetch variant of [`header_art`] allowing offscreen adjacent carousel slots
/// (`0..=4` / `focused ± 2`) to warm local disk probes and GPU textures in advance.
pub(in super::super) fn prefetch_header_urls(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId, base_rect: Rect,
) -> CardArtLookup {
    card_art_lookup(ui, art, app, base_rect, CachedArtwork::Header, true, steam_artwork_language())
}

/// Shared portrait-only URL list (backwards-compatible wrapper over [`portrait_art`]).
pub(in super::super) fn portrait_urls(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId, rect: Rect,
) -> Vec<String> {
    portrait_art(ui, art, app, rect).urls
}

/// Featured landscape header URL list (backwards-compatible wrapper over [`header_art`]).
pub(in super::super) fn header_urls(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId, rect: Rect,
) -> Vec<String> {
    header_art(ui, art, app, rect).urls
}

fn card_art_lookup(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId, rect: Rect,
    kind: CachedArtwork, allow_offscreen: bool, lang: &'static str,
) -> CardArtLookup {
    let art = art.filter(|(root, ..)| root.is_absolute());
    let source = if let Some((root, _, account)) = art {
        Id::new((card_art_source(Some(root), lang), account))
    } else { card_art_source(None, lang) };
    if app == 0 {
        return CardArtLookup::checked(source, Vec::new());
    }
    // All Game Mode cards share the same density key, including prefetch,
    // fresh viewports and the first frame before the skin is published.
    let prefer_2x = true;
    let remote = match kind {
        CachedArtwork::Header => model::art::header_for_locale(app, lang, prefer_2x),
        CachedArtwork::Portrait => model::art::capsule_for_locale(app, lang, prefer_2x),
        CachedArtwork::Hero => return CardArtLookup::checked(source, Vec::new()),
    };
    let Some((root, runtime, account)) = art else {
        return CardArtLookup::checked(source, vec![remote]);
    };
    if !allow_offscreen && !rect.intersect(ui.clip_rect()).is_positive() {
        return CardArtLookup::waiting(source);
    }
    // The production context has no general file URL loader. Admit only
    // same-app, same-slot bytes for both card shapes, not merely portraits.
    // A valid dimension header can still hide a corrupt image payload.
    // W10 J0 registered URI: never admit a raw custom-art filesystem URI.
    // Only capsule is valid for a portrait; Hero/Logo cannot masquerade as Header.
    let custom = if account != 0 && matches!(kind, CachedArtwork::Portrait) {
        crate::builtin::library::custom_art(app, "capsule")
            .filter(|uri| uri.starts_with("file:///aurora-local-art/"))
    } else { None };
    let candidates = |local: Option<String>| {
        custom.iter().cloned().chain(local).chain(std::iter::once(remote.clone())).collect()
    };
    let loader = local_game_art_loader(ui);
    const MAX_FAILED_CARD_ART: usize = 4;
    let key = Id::new(("steam-card-art", kind.slot(), root, account, app, lang, prefer_2x, &remote));
    let mut rejected = match loader.1.get(key,Instant::now()) {
        Some(ArtProbe::Pending(_)) => return CardArtLookup { urls: custom.iter().cloned().collect(), pending: CardArtProbe::Pending(source) },
        Some(ArtProbe::Checked(CardResolved{local:Some(local),mut rejected})) => {
            match egui::Image::new(local.as_str()).load_for_size(ui.ctx(), rect.size()) {
                // A resident or decoding texture does not need another source
                // read just because the compressed-source LRU evicted it.
                Ok(_) => return CardArtLookup::checked(source, candidates(Some(local))),
                Err(_) if loader.contains(&local) => rejected.push(local),
                Err(_) => {} // Lost source, not a decoder failure. Re-admit it.
            }
            rejected
        }
        Some(ArtProbe::Checked(CardResolved{local:None,..})) => {
            return CardArtLookup::checked(source, candidates(None));
        }
        None => Vec::new(),
    };
    if rejected.len() >= MAX_FAILED_CARD_ART {
        let now=Instant::now();
        let Some(ticket)=loader.1.begin(key,now) else {
            return CardArtLookup{urls:custom.iter().cloned().collect(),pending:CardArtProbe::Pending(source)};
        };
        loader.1.complete(key,ticket,now,||CardResolved{local:None,rejected});
        return CardArtLookup::checked(source, candidates(None));
    }
    let throttle = ui.data_mut(|d| {
        d.get_temp_mut_or_insert_with(Id::new(("steam-card-art-workers", kind.slot())), || {
            Arc::new(Semaphore::new(2))
        }).clone()
    });
    let Ok(permit) = throttle.try_acquire_owned() else {
        return CardArtLookup::waiting(source);
    };
    let Some(ticket)=loader.1.begin(key,Instant::now()) else{return CardArtLookup::waiting(source);};
    let root = root.to_owned();
    let ctx = ui.ctx().clone();
    runtime.spawn_blocking(move || {
        let catalog = model::art::catalog_paths_by_locale_and_density(app, kind.slot(), lang, prefer_2x);
        let local = loop {
            if rejected.len() >= MAX_FAILED_CARD_ART { break None; }
            let Some(uri) = card_file_with_tiers(&root, account, app, kind, lang, &catalog, prefer_2x, &rejected)
                else { break None; };
            if let Some(bytes) = read_selected_game_art(&root, &uri, kind) {
                break Some((uri,bytes));
            }
            rejected.push(uri);
        };
        loader.1.complete(key,ticket,Instant::now(),||CardResolved {
            local:local.map(|(uri,bytes)|{loader.insert(uri.clone(),bytes);uri}),
            rejected,
        });
        drop(permit);
        ctx.request_repaint();
    });
    CardArtLookup { urls: custom.iter().cloned().collect(), pending: CardArtProbe::Pending(source) }
}

/// Only this game's Hero slot, never another game, a capsule, or account art.
fn hero_file(root: &Path, app: model::AppId, lang: &str) -> Option<String> {
    let kind = CachedArtwork::Hero;
    let catalog = model::art::catalog_paths_by_locale(app, kind.slot(), lang);
    cached_game_file(root, app, kind, lang, &catalog)
}

// A registered Properties override is owner-admitted and versioned. Its
// URI, not an arbitrary local path or other art slot, is the priority source.
fn admitted_registered_hero(
    account: u32, app: model::AppId, lookup: impl FnOnce() -> Option<String>,
    registered: impl FnOnce(&str) -> bool,
) -> Option<String> {
    if account == 0 || app == 0 { return None; }
    lookup().filter(|uri| uri.starts_with("file:///aurora-local-art/") && registered(uri))
}

pub(in super::super) fn registered_hero_url(art: Option<PortraitArt<'_>>, app: model::AppId) -> Option<String> {
    admitted_registered_hero(art.map_or(0, |(_,_,account)| account), app,
        || crate::builtin::library::custom_art(app, "hero"), crate::local_art::is_registered_uri)
}

pub(in super::super) fn is_registered_hero_source(uri: &str) -> bool {
    let source = ui::widgets::parse_sized(uri).map_or(uri, |(source,_,_,_)| source);
    source.starts_with("file:///aurora-local-art/")
}

pub(in super::super) fn registered_hero_source_current(uri: &str) -> bool {
    let source = ui::widgets::parse_sized(uri).map_or(uri, |(source,_,_,_)| source);
    !is_registered_hero_source(uri) || crate::local_art::is_registered_uri(source)
}

pub(super) fn hero_stock_urls(
    ui: &Ui, art: Option<(&Path, &Handle)>, app: model::AppId,
) -> Vec<String> {
    if app == 0 { return Vec::new(); }
    let lang = steam_artwork_language();
    let remote = model::art::hero_for_locale(app, lang);
    let Some((root, runtime)) = art.filter(|(root, _)| root.is_absolute()) else {
        return vec![remote];
    };
    let loader = local_game_art_loader(ui);
    let key = Id::new(("steam-home-hero-art", root, app, lang, &remote));
    match loader.2.get(key,Instant::now()) {
        Some(ArtProbe::Pending(_)) => return Vec::new(),
        Some(ArtProbe::Checked(Some(local))) => {
            // A Hero texture can outlive its compressed LRU entry. Otherwise
            // re-admit the verified source instead of dropping to the CDN.
            if loader.contains(&local) || matches!(ui.ctx().try_load_texture(
                &local, egui::TextureOptions::LINEAR, egui::load::SizeHint::default(),
            ), Ok(egui::load::TexturePoll::Ready { .. })) {
                return vec![local, remote];
            }
        }
        Some(ArtProbe::Checked(None)) => return vec![remote],
        None => {}
    }
    let throttle = ui.data_mut(|d| {
        d.get_temp_mut_or_insert_with(Id::new("steam-home-hero-art-workers"), || {
            Arc::new(Semaphore::new(2))
        }).clone()
    });
    let Ok(permit) = throttle.try_acquire_owned() else { return Vec::new(); };
    let Some(ticket)=loader.2.begin(key,Instant::now()) else{return Vec::new();};
    let root = root.to_owned();
    let ctx = ui.ctx().clone();
    runtime.spawn_blocking(move || {
        let local = hero_file(&root, app, lang).and_then(|uri| {
            let bytes = read_selected_game_art(&root, &uri, CachedArtwork::Hero)?;
            Some((uri,bytes))
        });
        loader.2.complete(key,ticket,Instant::now(),||local.map(|(uri,bytes)|{
            loader.insert(uri.clone(),bytes);uri
        }));
        drop(permit);
        ctx.request_repaint();
    });
    Vec::new()
}

/// Prefer the registered exact override, then verified local Steam cache and
/// CDN. A pending stock probe is still pending when an override candidate
/// exists but fails its landscape/decode check.
pub(in super::super) fn hero_lookup(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId, registered: Option<String>,
) -> (Vec<String>, bool) {
    let stock = hero_stock_urls(ui, art.map(|(root,rt,_)| (root,rt)), app);
    let pending = app != 0 && stock.is_empty();
    (hero_candidates(registered, stock), pending)
}

fn hero_candidates(registered: Option<String>, stock: Vec<String>) -> Vec<String> {
    registered.into_iter().chain(stock).collect()
}

#[cfg(test)]
pub(in super::super) fn hero_urls(
    ui: &Ui, art: Option<PortraitArt<'_>>, app: model::AppId,
) -> Vec<String> {
    hero_lookup(ui,art,app,registered_hero_url(art,app)).0
}

// No raw installed or cache path enters the loader URI. Keep the original
// same-App witness order and fingerprint exactly, including an empty bucket.
fn album_key_from_witness(root:&Path,app:model::AppId,lang:&str,witness:u64)->Id {
    Id::new(("aurora-library-album-source",root,app,lang,witness))
}
#[cfg(test)]
fn album_source_key(root: &Path, app: model::AppId, lang: &str, installs: &[model::InstalledGame]) -> Id {
    use std::hash::{Hash,Hasher};
    let mut witness = std::collections::hash_map::DefaultHasher::new();
    for row in installs.iter().filter(|row|row.app_id == app) {
        row.library.hash(&mut witness);
        row.install_dir.hash(&mut witness);
    }
    album_key_from_witness(root,app,lang,witness.finish())
}

#[derive(Default)]
struct AlbumInstallBucket<'a> {
    rows:Vec<&'a model::InstalledGame>,
    witness:std::collections::hash_map::DefaultHasher,
}
impl AlbumInstallBucket<'_> {
    fn key(&self,root:&Path,app:model::AppId,lang:&str)->Id{
        use std::hash::Hasher;
        album_key_from_witness(root,app,lang,self.witness.finish())
    }
    // Only the admitted worker may take owned copies. The grid itself retains
    // no owned installation records, and a hot/negative hit never clones.
    fn owned_rows(&self)->Vec<model::InstalledGame>{
        self.rows.iter().map(|&row|(*row).clone()).collect()
    }
}

/// Borrowed only for one actual album grid paint; never in egui data, a
/// worker, or another frame. Needed IDs without installs get a real empty
/// bucket. Unrequested IDs are not permission to run a new disk worker.
pub(super) struct AlbumInstallIndex<'a> {
    root:&'a Path,
    source:&'a [model::InstalledGame],
    language:&'static str,
    buckets:std::collections::HashMap<model::AppId,AlbumInstallBucket<'a>>,
}
impl<'a> AlbumInstallIndex<'a> {
    pub(super) fn for_grid(scene:Reference<'a>,needed:impl IntoIterator<Item=model::AppId>)->Self{
        Self::build(scene,steam_artwork_language(),needed,||{})
    }
    fn build(scene:Reference<'a>,language:&'static str,needed:impl IntoIterator<Item=model::AppId>,
        mut visited:impl FnMut())->Self {
        use std::hash::Hash;
        let mut buckets:std::collections::HashMap<_,AlbumInstallBucket<'a>>=needed.into_iter()
            .map(|app|(app,AlbumInstallBucket::default())).collect();
        // Exactly one pass, in original install table order, irrespective of
        // duplicate visible cards or a hot artwork cache. No scan if no cards.
        if !buckets.is_empty(){
            for row in scene.installed {
                visited();
                if let Some(bucket)=buckets.get_mut(&row.app_id){
                    row.library.hash(&mut bucket.witness);
                    row.install_dir.hash(&mut bucket.witness);
                    bucket.rows.push(row);
                }
            }
        }
        Self{root:scene.steam_root,source:scene.installed,language,buckets}
    }
    fn bucket(&self,scene:Reference<'_>,app:model::AppId)->Option<&AlbumInstallBucket<'a>> {
        if !scene.grid.album || self.root!=scene.steam_root || !std::ptr::eq(self.source,scene.installed)
            || self.language!=steam_artwork_language(){return None;}
        self.buckets.get(&app)
    }
    #[cfg(test)]
    pub(super) fn indexed_ids(&self)->Vec<model::AppId>{
        let mut ids:Vec<_>=self.buckets.keys().copied().collect();
        ids.sort_unstable();ids
    }
}

fn complete_album_source(loader: &LocalGameArtBytes, key: Id, ticket: u64, now: Instant,
    source: Option<(Bytes,egui::Vec2)>) -> bool
{
    loader.3.complete(key,ticket,now,||source.map(|source| {
        // Versioned opaque URI prevents a previous failed decoder entry from
        // poisoning a refetch after source and texture eviction.
        let uri = format!("file:///aurora-album-art/{:016x}{ticket:016x}.png",key.value());
        loader.insert(uri.clone(),source);
        uri
    }))
}

pub(super) fn album_cover_lookup(
    ui: &Ui,
    scene: Reference<'_>,
    index: Option<&AlbumInstallIndex<'_>>,
    id: model::AppId,
    rect: Rect,
) -> CardArtLookup {
    let (root, runtime): ArtRoot<'_> = (scene.steam_root, scene.runtime);
    let lang = steam_artwork_language();
    let Some(bucket)=index.and_then(|index|index.bucket(scene,id))else{
        // Missing the current grid index is unknown, not an empty installation
        // witness. In particular never reuse the previous card's cached source.
        let source=Id::new(("aurora-library-album-unindexed",root,id,lang));
        return if !scene.grid.album || !root.is_absolute() || id==0 {
            CardArtLookup::checked(source,Vec::new())
        }else{CardArtLookup::waiting(source)};
    };
    let source = bucket.key(root,id,lang);
    if !scene.grid.album || !root.is_absolute() || id == 0 {
        return CardArtLookup::checked(source, Vec::new());
    }
    if !rect.intersect(ui.clip_rect()).is_positive() {
        return CardArtLookup::waiting(source);
    }
    let loader=local_game_art_loader(ui);
    let key = source;
    match loader.3.get(key,Instant::now()) {
        Some(ArtProbe::Pending(_)) => return CardArtLookup::waiting(source),
        Some(ArtProbe::Checked(Some(uri))) => {
            if loader.contains(&uri) || matches!(ui.ctx().try_load_texture(
                &uri,egui::TextureOptions::LINEAR,egui::load::SizeHint::default(),
            ), Ok(egui::load::TexturePoll::Ready{..})) {
                return CardArtLookup::checked(source,vec![uri]);
            }
            // Compressed LRU and texture both lost: start a fresh exact worker
            // ticket. Pending must not masquerade as permanent missing art.
        }
        Some(ArtProbe::Checked(None)) => return CardArtLookup::checked(source,Vec::new()),
        None => {}
    }
    let throttle = ui.data_mut(|d| {
        d.get_temp_mut_or_insert_with(Id::new("w196-gap15-art-workers"), || {
            Arc::new(Semaphore::new(2))
        })
        .clone()
    });
    let Ok(permit) = throttle.try_acquire_owned() else {
        return CardArtLookup::waiting(source);
    };
    let Some(ticket)=loader.3.begin(key,Instant::now()) else{return CardArtLookup::waiting(source);};
    let root = root.to_owned();
    let installs = bucket.owned_rows();
    let ctx = ui.ctx().clone();
    runtime.spawn_blocking(move || {
        let bytes = read_album_source(&root,id,&installs,lang);
        complete_album_source(&loader,key,ticket,Instant::now(),bytes);
        drop(permit);
        ctx.request_repaint();
    });
    CardArtLookup::waiting(source)
}

#[cfg(test)]
mod tests {
    #[test]
    fn w52_album_install_index_single_scan_order_empty_move_and_locale(){
        use super::*;
        use std::cell::Cell;
        let rt=tokio::runtime::Builder::new_current_thread().build().unwrap();
        let grid=Gallery::fit(1920.,1.,true).unwrap();
        let root=Path::new("synthetic-root");
        let rows:Vec<_>=(0..5000u32).map(|i|model::InstalledGame{
            app_id:if i%263==0{44}else{100+i%997},
            name:format!("synthetic {i}"),
            install_dir:std::path::PathBuf::from(format!("library-{}/steamapps/music/album-{i}",i%3)),
            library:std::path::PathBuf::from(format!("library-{}",i%3)),
            size_on_disk:0,last_updated:None,last_update_bytes:None,last_played:None,playtime_minutes:None,
            state:model::InstallState::Installed
        }).collect();
        let scene=Reference{grid,steam_root:root,installed:&rows,runtime:rt.handle()};
        let visits=Cell::new(0usize);
        let needed=[44,100,101,1099,44,100,1099];
        let lang=steam_artwork_language();
        let index=AlbumInstallIndex::build(scene,lang,needed,||visits.set(visits.get()+1));
        assert_eq!(visits.get(),5000,"one scan of actual supplied installation rows");
        assert_eq!(index.indexed_ids(),vec![44,100,101,1099]);
        assert!(index.buckets[&1099].rows.is_empty(),"confirmed no current copy is an explicit empty bucket");
        assert!(!index.buckets.contains_key(&999),"never copy unneeded AppIds");
        let original:Vec<_>=rows.iter().filter(|r|r.app_id==44).collect();
        let bucket=index.bucket(scene,44).unwrap();
        assert_eq!(bucket.rows.len(),original.len());assert!(bucket.rows.len()>1);
        assert!(bucket.rows.iter().zip(&original).all(|(&current,&prior)|std::ptr::eq(current,prior)),
            "all same-App copies retained, original order, borrowed not cloned");
        let worker=bucket.owned_rows();
        assert_eq!(worker.len(),original.len());
        for (cloned,prior) in worker.iter().zip(original){assert_eq!(cloned.install_dir,prior.install_dir);assert_eq!(cloned.library,prior.library);}
        // Duplicate visible cards and both paint passes use prehashed same-App witnesses.
        let visible=[44,100,101,1099];
        for _ in 0..24{
            for id in visible{
                let current=index.bucket(scene,id).unwrap();
                assert_eq!(current.key(root,id,lang),album_source_key(root,id,lang,&rows));
            }
        }
        assert_eq!(visits.get(),5000,"zero additional full-table scan at repeated lookup");
        assert!(index.bucket(scene,999).is_none(),"unindexed differs from confirmed absent");
        let mut changed=rows.clone();
        changed[0].install_dir=std::path::PathBuf::from("other-library/steamapps/music/moved");
        let next_scene=Reference{installed:&changed,..scene};
        assert!(index.bucket(next_scene,44).is_none(),"never reuse a prior grid/snapshot");
        let next_visits=Cell::new(0usize);
        let next=AlbumInstallIndex::build(next_scene,lang,[44],||next_visits.set(next_visits.get()+1));
        assert_eq!(next_visits.get(),5000);
        assert_ne!(next.bucket(next_scene,44).unwrap().key(root,44,lang),bucket.key(root,44,lang));
        let removed:Vec<_>=rows.iter().filter(|r|r.app_id!=44).cloned().collect();
        let removed_scene=Reference{installed:&removed,..scene};
        let removed=AlbumInstallIndex::build(removed_scene,lang,[44],||{});
        let empty=removed.bucket(removed_scene,44).unwrap();
        assert!(empty.rows.is_empty());
        assert_eq!(empty.key(root,44,lang),album_source_key(root,44,lang,&[]));
        assert_ne!(empty.key(root,44,lang),bucket.key(root,44,lang));
        let lang2=if lang=="english"{"french"}else{"english"};
        let changed_language=AlbumInstallIndex::build(scene,lang2,[44],||{});
        assert_ne!(changed_language.buckets[&44].key(root,44,lang2),bucket.key(root,44,lang));
        assert!(changed_language.bucket(scene,44).is_none());
        let other_root=Path::new("synthetic-other-root");
        assert!(index.bucket(Reference{steam_root:other_root,..scene},44).is_none());
        assert_ne!(bucket.key(other_root,44,lang),bucket.key(root,44,lang));
        let no_cards=Cell::new(0);
        let none=AlbumInstallIndex::build(scene,lang,[],||no_cards.set(no_cards.get()+1));
        assert_eq!(no_cards.get(),0);assert!(none.buckets.is_empty());
    }

    #[test]
    fn w52_album_install_index_unrequested_or_clipped_never_admits_worker(){
        use super::*;
        let temp=tempfile::tempdir().unwrap();
        let rt=tokio::runtime::Builder::new_current_thread().build().unwrap();
        let grid=Gallery::fit(1920.,1.,true).unwrap();
        let scene=Reference{grid,steam_root:temp.path(),installed:&[],runtime:rt.handle()};
        let index=AlbumInstallIndex::for_grid(scene,[44]);
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut output=ctx.run_ui(Default::default(),|ui|{
            let rect=ui.clip_rect();
            let missing=album_cover_lookup(ui,scene,Some(&index),45,rect);
            assert!(missing.pending.is_pending() && missing.urls.is_empty());
            let clipped=Rect::from_min_size(rect.max+egui::vec2(100.,100.),egui::vec2(20.,20.));
            let known=album_cover_lookup(ui,scene,Some(&index),44,clipped);
            assert!(known.pending.is_pending() && known.urls.is_empty());
            assert_ne!(missing.pending.source(),known.pending.source());
            assert_eq!(known.pending.source(),album_source_key(temp.path(),44,steam_artwork_language(),&[]));
            assert!(ui.data(|d|d.get_temp::<Arc<LocalGameArtBytes>>(Id::new("steam-local-game-art-loader"))).is_none(),
                "no loader, permit, clone or worker before valid current visible lookup");
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_album_verified_bytes_load_ready_then_refetch_after_both_evictions() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let first = root.join("appcache/librarycache/44");
        let other = root.join("appcache/librarycache/45");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let path = first.join("album_cover.png");
        let other_path = other.join("album_cover.png");
        image::RgbImage::from_pixel(3000,3000,image::Rgb([17,34,51])).save(&path).unwrap();
        image::RgbImage::from_pixel(256,256,image::Rgb([71,82,93])).save(&other_path).unwrap();
        // No raw file loading: the same actual lookup worker must register
        // opaque bytes before the egui texture loader can produce a texture.
        let raw_uri = file_url(path).unwrap();
        let other_raw_uri = file_url(other_path).unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        egui_extras::install_image_loaders(&ctx);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let grid = Gallery::fit(1920.,1.,true).unwrap();
        let frame_lookup = |textures: &mut crate::test_textures::FrameTextures|{
            let (mut lookup,mut loader) = (None,None);
            let mut output = ctx.run_ui(Default::default(),|ui|{
                let rect=Rect::from_min_size(ui.clip_rect().min,egui::vec2(200.,200.));
                let scene=Reference{grid,steam_root:root,installed:&[],runtime:rt.handle()};
                let index=AlbumInstallIndex::for_grid(scene,[44]);
                lookup=Some(album_cover_lookup(ui,scene,Some(&index),44,rect));
                loader=Some(local_game_art_loader(ui));
            });
            textures.finish(&mut output);
            (lookup.unwrap(),loader.unwrap())
        };
        let resolve = |textures: &mut crate::test_textures::FrameTextures| {
            let deadline=Instant::now()+Duration::from_secs(15);
            loop {
                let (lookup,loader)=frame_lookup(textures);
                if !lookup.pending.is_pending() {
                    assert_eq!(lookup.urls.len(),1);
                    break (lookup.urls[0].clone(),loader);
                }
                assert!(Instant::now()<deadline,"album source lookup timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(ctx.try_load_bytes(&raw_uri).is_err());
        let (uri,loader)=resolve(&mut textures);
        assert!(uri.starts_with("file:///aurora-album-art/"));
        assert!(!uri.contains("album_cover") && !uri.contains(&raw_uri));
        assert!(ctx.try_load_bytes(&raw_uri).is_err() && ctx.try_load_bytes(&other_raw_uri).is_err());
        assert!(matches!(ctx.try_load_bytes(&uri),Ok(BytesPoll::Ready{size:Some(size),..}) if size==egui::vec2(768.,768.)));
        let texture_ready = |textures: &mut crate::test_textures::FrameTextures, uri:&str| {
            let deadline=Instant::now()+Duration::from_secs(8);
            loop {
                let mut ready=false;
                let mut output=ctx.run_ui(Default::default(),|ui| {
                    match ui.ctx().try_load_texture(uri,egui::TextureOptions::LINEAR,egui::load::SizeHint::default()).unwrap(){
                        egui::load::TexturePoll::Ready{texture}=>{
                            assert_eq!(texture.size,egui::vec2(768.,768.));
                            ready=true;
                        }
                        egui::load::TexturePoll::Pending{..}=>{}
                    }
                });
                textures.finish(&mut output);
                if ready{break;}
                assert!(Instant::now()<deadline,"album texture did not decode");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        texture_ready(&mut textures, &uri);
        let admitted=loader.3.0.lock().next;
        for _ in 0..8{
            let (hit,again)=frame_lookup(&mut textures);
            assert_eq!(hit.urls,vec![uri.clone()]);
            assert!(!hit.pending.is_pending());
            assert_eq!(again.3.0.lock().next,admitted,"hot exact album never starts another worker");
        }
        loader.0.lock().clear(); // Evict compressed bytes only.
        assert_eq!(frame_lookup(&mut textures).0.urls,vec![uri.clone()],"resident texture remains valid");
        ctx.forget_image(&uri); // Then evict the actual texture/decoder state.
        assert!(ctx.try_load_bytes(&uri).is_err());
        let (next,_)=resolve(&mut textures);
        assert_ne!(next,uri,"fresh ticket must not reuse stale decoder result");
        assert!(matches!(ctx.try_load_bytes(&next),Ok(BytesPoll::Ready{size:Some(size),..}) if size==egui::vec2(768.,768.)));
        texture_ready(&mut textures, &next);
        assert!(ctx.try_load_bytes(&uri).is_err());
    }

    #[test]
    fn w52_album_read_scope_bounds_secondary_volume_and_stale_ticket() {
        use super::*;
        let temp=tempfile::tempdir().unwrap();
        let root=temp.path().join("primary");
        let secondary=temp.path().join("secondary");
        let owned=secondary.join("steamapps/music/Synthetic Album");
        let cache=root.join("appcache/librarycache/44");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(&owned).unwrap();
        let too_big=cache.join("album_cover.png");
        std::fs::File::create(&too_big).unwrap().set_len(LOCAL_ART_MAX_BYTES+1).unwrap();
        let corrupt=cache.join("albumcover.png");
        std::fs::write(&corrupt,b"not an image").unwrap();
        let cover=owned.join("cover.png");
        image::RgbImage::new(350,340).save(&cover).unwrap();
        let row=model::InstalledGame{app_id:44,name:"Synthetic".into(),install_dir:owned.clone(),
            library:secondary.clone(),size_on_disk:0,last_updated:None,last_update_bytes:None,
            last_played:None,playtime_minutes:None,state:model::InstallState::Installed};
        let rows=[row.clone()];
        assert!(crate::local_art::read_verified_art_source(&too_big,LOCAL_ART_MAX_BYTES).is_none());
        assert!(crate::local_art::verified_art_dimensions(&corrupt,LOCAL_ART_MAX_BYTES).is_none());
        assert!(album_thumbnail(b"not an image",AlbumSourceKind::Named).is_none());
        assert!(!valid_album_dimensions(4097,4097,false));
        assert!(valid_album_dimensions(3000,3000,true));
        assert!(!valid_album_dimensions(350,340,true));
        assert!(read_album_source(&root,45,&rows,"english").is_none(),"other AppID cannot borrow an installed cover");
        assert!(read_album_source(&root,44,&[],"english").is_none(),"no manifest witness means no secondary read");
        let source=read_album_source(&root,44,&rows,"english").unwrap();
        assert_eq!(source.1,egui::vec2(350.,340.));
        // Same AppID with a replaced install witness cannot retain prior art.
        let mut moved=row.clone();moved.install_dir=secondary.join("steamapps/music/Moved");
        assert_ne!(album_source_key(&root,44,"english",&rows),album_source_key(&root,44,"english",&[moved]));
        let key=album_source_key(&root,44,"english",&rows);
        let loader=LocalGameArtBytes::default();
        let now=Instant::now();
        let retired=loader.3.begin(key,now).unwrap();
        loader.3.clear();
        let current=loader.3.begin(key,now).unwrap();
        assert!(!complete_album_source(&loader,key,retired,now,Some(source.clone())));
        assert_eq!(loader.byte_size(),0);
        assert!(complete_album_source(&loader,key,current,now,Some(source)));
        let Some(ArtProbe::Checked(Some(uri)))=loader.3.get(key,now) else {panic!("current ticket did not publish")};
        assert!(matches!(loader.load(&egui::Context::default(),&uri),
            Ok(BytesPoll::Ready{size:Some(size),..}) if size==egui::vec2(350.,340.)));
        assert!(loader.load(&egui::Context::default(),&file_url(cover).unwrap()).is_err());
        // A same-App ordinary fallback is only accepted with its native
        // orientation and the existing raw game-art dimensions restrictions.
        image::RgbImage::new(300,450).save(cache.join("library_600x900.png")).unwrap();
        assert_eq!(read_album_source(&root,44,&[],"english").unwrap().1,egui::vec2(300.,450.));
        assert!(read_album_source(&root,45,&[],"english").is_none());
    }

    #[test]
    fn w47_artwork_probe_bound_and_ticket_reject_late_publication() {
        use super::*;
        let memo=ArtworkMemo::<u32>::default();
        let now=Instant::now();
        let key=Id::new(("owner-a",12));
        let other=Id::new(("owner-b",12));
        let first=memo.begin(key,now).unwrap();
        assert!(memo.begin(key,now).is_none());
        let after=now+ArtworkMemo::<u32>::TTL;
        let second=memo.begin(key,after).unwrap();
        assert_ne!(first,second);
        assert!(!memo.complete(key,first,after,||panic!("retired source bytes must not publish")));
        assert!(memo.complete(key,second,after,||42));
        assert!(matches!(memo.get(key,after),Some(ArtProbe::Checked(42))));
        assert!(memo.get(other,after).is_none());
        let pending=memo.begin(other,after).unwrap();
        memo.clear();
        assert!(!memo.complete(other,pending,after,||panic!("reset must retire producer")));
        let current=memo.begin(other,after).unwrap();
        assert_ne!(pending,current);
        for n in 0..ArtworkMemo::<u32>::MAX_ENTRIES+20{
            let k=Id::new(("fixture",n));let tick=memo.begin(k,after).unwrap();
            assert!(memo.complete(k,tick,after,||n as u32));
        }
        assert_eq!(memo.0.lock().entries.len(),ArtworkMemo::<u32>::MAX_ENTRIES);
        assert!(!memo.complete(other,current,after,||panic!("evicted producer cannot repopulate")));
    }

    #[test]
    fn w47_raw_art_dimension_budget_preserves_real_low_and_high_density() {
        use super::*;
        assert!(valid_game_art_size(CachedArtwork::Portrait,300,450));
        assert!(valid_game_art_size(CachedArtwork::Portrait,600,900));
        assert!(valid_game_art_size(CachedArtwork::Hero,4096,2160));
        assert!(!valid_game_art_size(CachedArtwork::Portrait,7000,8192));
        assert!(!valid_game_art_size(CachedArtwork::Header,8192,4096));
    }

    #[test]
    fn w112_interleaved_card_lookups_keep_their_own_source_even_without_urls() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        // These absolute paths are identity fixtures only: offscreen calls return
        // before any disk probe. A prefetch or another card cannot replace A's scope.
        let a = std::env::temp_dir().join("w112-steam-a");
        let b = std::env::temp_dir().join("w112-steam-b");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
        let off = screen.translate(egui::vec2(500.0, 0.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(screen);
            // Pass the same captured languages as the production wrappers; do not
            // mutate global UI/IPC language while other tests may be running.
            let lookup = |root: Option<&Path>, kind, lang| {
                let art = root.map(|path| (path, runtime.handle(), 7));
                card_art_lookup(ui, art, 42, off, kind, false, lang)
            };
            let portrait_a = lookup(Some(&a), CachedArtwork::Portrait, "english");
            let portrait_b = lookup(Some(&b), CachedArtwork::Portrait, "english");
            let header_a = lookup(Some(&a), CachedArtwork::Header, "english");
            let localized_a = lookup(Some(&a), CachedArtwork::Portrait, "schinese");
            let remote = lookup(None, CachedArtwork::Portrait, "english");
            for lookup in [&portrait_a, &portrait_b, &header_a, &localized_a] {
                assert!(lookup.urls.is_empty() && lookup.pending.is_pending());
            }
            assert!(!remote.pending.is_pending());
            assert_eq!(portrait_a.pending, header_a.pending);
            assert_ne!(portrait_a.pending.source(), portrait_b.pending.source());
            assert_ne!(portrait_a.pending.source(), localized_a.pending.source());
            assert_ne!(portrait_a.pending.source(), remote.pending.source());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn responsive_shelves_keep_focus_on_the_ragged_last_row() {
        use super::*;
        let metrics = super::super::LibraryGridMetrics { gutter: 16., cols: 3, gap: 12.,
            row_gap: 20., card_w: 120., card_h: 180. };
        for album in [false,true] {
            let g=shelf_grid(&metrics,1.,album);
            assert_eq!(g.height, if album { g.width } else { 180. });
            for cols in [1,3,6] {
                let p=ShelfRows::pack(g, cols, [Section::Flat; 8]);
                assert_eq!(p.cells()[7].row, 7/cols);
                assert_eq!(p.cells()[7].col, 7%cols);
                assert_eq!(p.page(Some(cols-1),true,20), Some(7));
                assert!(p.cells()[7].y > 0.0);
            }
        }
    }
    #[test]
    fn m55g_packed_page_uses_effective_clip_and_preserves_short_tail() {
        use super::*;
        use egui::{pos2, Rect};
        for album in [false, true] {
            for (u, cols) in [(1., 6), (0.75, 3), (1.25, 6)] {
                let grid = Gallery::fit(1920. * u, u, album).unwrap();
                let keys = [vec![Section::Recent; cols], vec![Section::Unknown; cols],
                    vec![Section::Month(11); cols], vec![Section::Unknown; 2]].concat();
                let packed = ShelfRows::pack(grid, cols, keys);
                let stride = grid.pitch();
                let outer = Rect::from_min_size(pos2(0., 0.), egui::vec2(1920. * u, 3. * stride));
                let view = Rect::from_min_size(pos2(0., 20. * u), egui::vec2(1920. * u, 2.5 * stride));
                let parent = Rect::from_min_size(pos2(0., 35. * u), egui::vec2(1920. * u, 2.05 * stride));
                let clip = outer.intersect(view).intersect(parent);
                let start = cols - 1;
                let target = packed.page_visible(Some(start), true, clip).unwrap();
                assert_eq!(target, 2 * cols - 1);
                assert_eq!(packed.page_visible(Some(3 * cols - 1), false, clip), Some(2 * cols - 1));
                let old = packed.page(Some(start), true, (clip.height() / stride).floor() as usize).unwrap();
                assert!(packed.cells()[old].y - packed.cells()[start].y > clip.height());
                assert!(packed.cells()[target].y - packed.cells()[start].y <= clip.height());
                // Broader clip permits two packed rows; last ragged row clamps
                // the original column, including a repeated heading key.
                assert_eq!(packed.page_visible(Some(2 * cols - 1), true, outer), Some(3 * cols + 1));
                assert_eq!(packed.page_visible(Some(3 * cols + 1), true, outer), Some(3 * cols + 1));
                assert_eq!(packed.page_visible(None, true, clip), Some(0));
                assert_eq!(packed.page_visible(None, false, clip), None);
                assert_eq!(packed.page_visible(Some(start), true, Rect::NOTHING), None);
                let tiny = Rect::from_min_size(pos2(0., 0.), egui::vec2(100., 1.));
                assert_eq!(packed.page_visible(Some(start), true, tiny), Some(2 * cols - 1));
                let flat = ShelfRows::pack(grid, cols, vec![Section::Flat; cols * 4]);
                assert_eq!(flat.page_visible(Some(start), true, clip), flat.page(Some(start), true, 2));
            }
        }
    }

    // The two Unknown bands are separate occurrences, despite their identical
    // display text. The input here is the currently projected AppId sequence;
    // hiding a group is simulated at the input boundary, not by UI clicks.
    #[test]
    fn m54y_reflow_pages_respect_repeated_heading_occurrences_and_visible_ids() {
        use super::*;
        let items = [
            (10, Section::Recent), (11, Section::Recent),
            (20, Section::Unknown), (21, Section::Unknown), (22, Section::Unknown),
            (23, Section::Unknown), (24, Section::Unknown), (25, Section::Unknown),
            (26, Section::Unknown),
            (30, Section::Month(11)), (31, Section::Month(11)), (32, Section::Month(11)),
            (33, Section::Month(11)), (34, Section::Month(11)), (35, Section::Month(11)),
            (40, Section::Unknown), (41, Section::Unknown),
        ];
        for album in [false, true] {
            for (cols, omit_first_unknown) in [(6, false), (3, false), (3, true), (6, false)] {
                let grid = Gallery::fit(1920., 1., album).unwrap();
                let visible: Vec<_> = items.iter().copied().filter(|(id, _)|
                    !omit_first_unknown || !(20..=26).contains(id)
                ).collect();
                let packed = ShelfRows::pack(grid, cols, visible.iter().map(|&(_, key)| key));
                let index_of = |id| visible.iter().position(|&(app, _)| app == id).unwrap();
                let tail = index_of(41);
                let focus = index_of(35);
                let keys: Vec<_> = packed.headings().iter().map(|&(key, _)| key).collect();
                if omit_first_unknown {
                    assert_eq!(keys, [Section::Recent, Section::Month(11), Section::Unknown]);
                } else {
                    assert_eq!(keys, [Section::Recent, Section::Unknown, Section::Month(11), Section::Unknown]);
                }
                let head_indices: Vec<_> = visible.iter().enumerate().filter_map(|(i, &(_, key))|
                    (i == 0 || visible[i - 1].1 != key).then_some(i)).collect();
                for ((_, heading_y), index) in packed.headings().iter().zip(head_indices) {
                    assert_eq!(packed.cells()[index].col, 0);
                    assert!((packed.cells()[index].y - grid.heading_lead() - heading_y).abs() < 0.001);
                }
                assert_eq!(packed.page(Some(focus), true, 1), Some(tail));
                assert_eq!(packed.page(Some(tail), true, usize::MAX), Some(tail));
                let backward = packed.page(Some(tail), false, 1).unwrap();
                assert_eq!(visible[backward].0, if cols == 3 { 34 } else { 31 });
                assert_eq!(packed.cells()[backward].row + 1, packed.cells()[tail].row);

                let clip_top = 186.;
                let clip_bottom = clip_top + grid.height * 1.5;
                let cover_top = grid.top(clip_top) + packed.cells()[tail].y;
                let target = grid.reveal(0., 0., cover_top, clip_top, clip_bottom).unwrap();
                assert!(cover_top - target >= clip_top - 0.001);
                assert!(cover_top - target + grid.height <= clip_bottom + 0.001);
                let again = grid.reveal(target, target * 0.5, cover_top - target * 0.5,
                    clip_top, clip_bottom).unwrap();
                assert!((again - target).abs() < 0.001);
            }
        }
    }

    use super::*;
    #[test]
    fn local_header_is_app_scoped_and_supports_both_cache_layouts() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("appcache/librarycache");
        std::fs::create_dir_all(cache.join("42")).unwrap();
        let image = image::RgbImage::new(460, 215);
        image.save(cache.join("42/header.png")).unwrap();
        assert!(game_cache_file(temp.path(), 42, false, "english").unwrap().ends_with("/42/header.png"));
        assert!(game_cache_file(temp.path(), 43, false, "english").is_none());
        image.save(cache.join("43_header.png")).unwrap();
        assert!(game_cache_file(temp.path(), 43, false, "english").unwrap().ends_with("/43_header.png"));
        assert!(game_cache_file(temp.path(), 0, false, "english").is_none());
    }
    #[test]
    fn localized_header_remains_discoverable_among_old_hash_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = 4_292_396;
        let dir = root.join("appcache/librarycache").join(app.to_string());
        for i in 0..17 { std::fs::create_dir_all(dir.join(format!("{i:040x}"))).unwrap(); }
        let selected = dir.join(format!("{:040x}", 16)).join("library_header_schinese.png");
        let header = image::RgbImage::new(460, 215);
        header.save(&selected).unwrap();
        header.save(dir.join("header_english.png")).unwrap();
        let catalog = Default::default();
        assert_eq!(header_file(root, 0, app, "schinese", &catalog, false), file_url(selected));
        assert_eq!(header_file(root, 0, app, "french", &catalog, false), file_url(dir.join("header_english.png")));
        assert!(header_file(root, 0, app + 1, "schinese", &catalog, false).is_none());
    }

    #[test]
    fn local_hero_is_app_and_slot_scoped_with_locale_and_flat_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let cache = root.join("appcache/librarycache");
        let hash = "a".repeat(40);
        let nested = cache.join("42").join(&hash);
        std::fs::create_dir_all(&nested).unwrap();
        let wide = image::RgbImage::new(384, 124);
        wide.save(cache.join("42_library_hero.png")).unwrap();
        wide.save(cache.join("43_header.png")).unwrap();
        wide.save(nested.join("library_hero_schinese.png")).unwrap();
        image::RgbImage::new(124, 384).save(cache.join("43_library_hero.png")).unwrap();

        assert!(hero_file(root, 42, "schinese").unwrap().ends_with("/library_hero_schinese.png"));
        assert!(hero_file(root, 42, "german").unwrap().ends_with("/42_library_hero.png"));
        assert!(hero_file(root, 43, "schinese").is_none());
        assert!(hero_file(root, 44, "schinese").is_none());
        assert!(hero_file(root, 0, "english").is_none());
    }

    #[test]
    fn localized_hero_remains_discoverable_among_old_hash_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = 4_292_395;
        let dir = root.join("appcache/librarycache").join(app.to_string());
        for i in 0..17 { std::fs::create_dir_all(dir.join(format!("{i:040x}"))).unwrap(); }
        let selected = dir.join(format!("{:040x}", 16)).join("library_hero_schinese.png");
        let hero = image::RgbImage::new(192, 62);
        hero.save(&selected).unwrap();
        hero.save(dir.join("library_hero_english.png")).unwrap();
        hero.save(dir.join("library_hero_blur_schinese.png")).unwrap();
        assert_eq!(hero_file(root, app, "schinese"), file_url(selected));
        assert_eq!(hero_file(root, app, "french"), file_url(dir.join("library_hero_english.png")));
    }

    #[test]
    fn m29yg_registered_hero_precedes_stock_only_for_admitted_owner_and_uri() {
        let uri = "file:///aurora-local-art/synthetic-hero-version";
        let make = || Some(uri.to_owned());
        assert_eq!(admitted_registered_hero(0, 42, || panic!("no owner lookup"), |_| true), None);
        assert_eq!(admitted_registered_hero(7, 0, || panic!("no app lookup"), |_| true), None);
        assert_eq!(admitted_registered_hero(7, 42, || Some("file:///arbitrary.png".into()), |_| true), None);
        assert_eq!(admitted_registered_hero(7, 42, make, |_| false), None);
        let hero = admitted_registered_hero(7, 42, make, |candidate| candidate == uri);
        assert_eq!(hero_candidates(hero, vec!["local-stock".into(), "remote-stock".into()]),
            vec![uri.to_owned(), "local-stock".into(), "remote-stock".into()]);
        assert_eq!(hero_candidates(None, vec!["remote-stock".into()]), vec!["remote-stock".to_owned()]);
    }

    #[test]
    fn home_hero_loads_only_selected_local_art_and_recovers_after_reset() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = 4_292_393;
        let cache = root.join("appcache/librarycache");
        let dir = cache.join(app.to_string()).join("b".repeat(40));
        std::fs::create_dir_all(&dir).unwrap();
        let hero = dir.join("library_hero.png");
        let unrelated = cache.join("4292394_library_hero.png");
        for path in [&hero, &unrelated] {
            image::RgbImage::new(192, 62).save(path).unwrap();
        }
        let uri = file_url(hero).unwrap();
        let other = file_url(unrelated).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        egui_extras::install_image_loaders(&ctx);
        let frame_urls = |textures: &mut crate::test_textures::FrameTextures| {
            let mut urls = Vec::new();
            let mut frame = ctx.run_ui(Default::default(), |ui| {
                urls = hero_urls(ui, Some((root, rt.handle(), 0)), app);
            });
            textures.finish(&mut frame);
            urls
        };
        let resolve = |textures: &mut crate::test_textures::FrameTextures| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let urls = frame_urls(textures);
                if !urls.is_empty() { break urls; }
                assert!(Instant::now() < deadline, "Hero source lookup timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(ctx.try_load_bytes(&uri).is_err());
        let first = resolve(&mut textures);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0], uri);
        assert!(matches!(ctx.try_load_bytes(&uri), Ok(BytesPoll::Ready { size: Some(size), .. })
            if size == egui::vec2(192.0, 62.0)));
        assert!(ctx.try_load_bytes(&other).is_err());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match ctx.try_load_texture(&uri, egui::TextureOptions::LINEAR, egui::load::SizeHint::default()).unwrap() {
                egui::load::TexturePoll::Ready { texture } => {
                    assert_eq!(texture.size, egui::vec2(192.0, 62.0));
                    break;
                }
                egui::load::TexturePoll::Pending { .. } => {
                    assert!(Instant::now() < deadline, "local Hero did not decode");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        ctx.forget_all_images();
        assert!(ctx.try_load_bytes(&uri).is_err());
        assert_eq!(resolve(&mut textures), first);
        assert!(matches!(ctx.try_load_bytes(&uri), Ok(BytesPoll::Ready { size: Some(size), .. })
            if size == egui::vec2(192.0, 62.0)));
        assert!(ctx.try_load_bytes(&other).is_err());
    }

    #[test]
    fn local_portrait_requires_portrait_art_for_the_same_app() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("appcache/librarycache");
        let nested = cache.join("42");
        std::fs::create_dir_all(&nested).unwrap();
        let wide = image::RgbImage::new(460, 215);
        let portrait = image::RgbImage::new(600, 900);
        wide.save(nested.join("header.png")).unwrap();
        wide.save(nested.join("library_600x900.png")).unwrap();
        assert!(game_cache_file(temp.path(), 42, true, "english").is_none());
        portrait.save(nested.join("library_600x900.png")).unwrap();
        portrait.save(cache.join("43_library_600x900.png")).unwrap();
        assert!(game_cache_file(temp.path(), 42, true, "english").unwrap().ends_with("/42/library_600x900.png"));
        assert!(game_cache_file(temp.path(), 43, true, "english").unwrap().ends_with("/43_library_600x900.png"));
        assert!(game_cache_file(temp.path(), 44, true, "english").is_none());
    }

    #[test]
    fn shared_portrait_loader_decodes_selected_file_without_general_file_access() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let grid = root.join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        let app = 983_706;
        let portrait = grid.join(format!("{app}p.png"));
        let unrelated = grid.join("983707p.png");
        for path in [&portrait, &unrelated] {
            image::RgbImage::new(60, 90).save(path).unwrap();
        }
        let local_uri = file_url(portrait).unwrap();
        let unrelated_uri = file_url(unrelated).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        egui_extras::install_image_loaders(&ctx); // production flags, no general file loader
        assert!(ctx.try_load_bytes(&local_uri).is_err());

        let frame_urls = |textures: &mut crate::test_textures::FrameTextures, account| {
            let mut urls = Vec::new();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 480.0));
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let rect = Rect::from_min_size(ui.clip_rect().min, egui::vec2(60.0, 90.0));
                urls = portrait_urls(ui, Some((root, rt.handle(), account)), app, rect);
            });
            textures.finish(&mut frame);
            urls
        };
        let resolve = |textures: &mut crate::test_textures::FrameTextures, account| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let urls = frame_urls(textures, account);
                if !urls.is_empty() { break urls; }
                assert!(Instant::now() < deadline, "portrait source lookup timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let owned = resolve(&mut textures, 7);
        assert_eq!(owned.len(), 2);
        assert_eq!(owned[0], local_uri);
        assert!(matches!(ctx.try_load_bytes(&local_uri), Ok(BytesPoll::Ready { .. })));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match ctx.try_load_texture(&local_uri, egui::TextureOptions::LINEAR, egui::load::SizeHint::default()).unwrap() {
                egui::load::TexturePoll::Ready { texture } => {
                    assert_eq!(texture.size, egui::vec2(60.0, 90.0));
                    break;
                }
                egui::load::TexturePoll::Pending { .. } => {
                    assert!(Instant::now() < deadline, "selected image did not decode");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        let loader = ctx.data(|d| d.get_temp::<Arc<LocalGameArtBytes>>(Id::new("steam-local-game-art-loader"))).unwrap();
        loader.0.lock().clear(); // Source evicted, but the renderer still owns the uploaded texture.
        assert!(ctx.try_load_bytes(&local_uri).is_err());
        assert_eq!(frame_urls(&mut textures, 7), owned, "a resident same-owner texture must not flash blank");
        assert!(ctx.try_load_bytes(&local_uri).is_err(), "no file re-probe was needed");
        assert!(ctx.try_load_bytes(&unrelated_uri).is_err());
        assert_eq!(resolve(&mut textures, 8), owned[1..]);
        ctx.forget_all_images();
        assert_eq!(resolve(&mut textures, 7), owned, "a texture reset must permit the approved source to reload");

        let cdn = model::art::candidate_urls(&owned[1]).unwrap();
        assert_eq!(cdn.last().unwrap().split('/').next_back(), Some("portrait.png?v=2"));
        let app_segment = format!("/{app}/");
        assert!(cdn.iter().all(|uri| uri.contains(&app_segment) && !uri.contains("header") && !uri.contains("hero")));
    }

    #[test]
    fn shared_portrait_skips_decoder_failure_without_caching_the_app_as_missing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = 983_709;
        let dir = root.join("appcache/librarycache").join(app.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("library_capsule.png");
        let bad = dir.join("library_600x900.png");
        image::RgbImage::new(60, 90).save(&good).unwrap();
        let bytes = std::fs::read(&good).unwrap();
        let truncated = (33..bytes.len()).find(|&n| {
            static_art_dimensions(std::io::Cursor::new(&bytes[..n])) == Some((60, 90))
                && image::load_from_memory(&bytes[..n]).is_err()
        }).expect("the fixture must pass the dimension probe but fail decoding");
        std::fs::write(&bad, &bytes[..truncated]).unwrap();
        let good = file_url(good).unwrap();
        let bad = file_url(bad).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        egui_extras::install_image_loaders(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 480.0));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_bad = false;
        loop {
            let mut ready = false;
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let rect = Rect::from_min_size(ui.clip_rect().min, egui::vec2(60.0, 90.0));
                let urls = portrait_urls(ui, Some((root, rt.handle(), 7)), app, rect);
                if urls.first() == Some(&bad) { saw_bad = true; }
                if urls.first() == Some(&good) {
                    ready = matches!(egui::Image::new(good.as_str()).load_for_size(&ctx, rect.size()),
                        Ok(egui::load::TexturePoll::Ready { .. }));
                } else {
                    assert!(urls.is_empty() || urls.first() == Some(&bad), "do not fall to CDN ahead of viable local art");
                }
            });
            textures.finish(&mut frame);
            if ready { break; }
            assert!(Instant::now() < deadline, "no fallback portrait reached the texture");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(saw_bad, "must exercise the selected candidate's actual decoder failure");
    }

    #[test]
    fn shared_header_loader_uses_owner_then_localized_hash_without_general_file_access() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = 983_710;
        let hash = root.join("appcache/librarycache").join(app.to_string()).join("a".repeat(40));
        let owner = root.join("userdata/7/config/grid");
        std::fs::create_dir_all(&hash).unwrap();
        std::fs::create_dir_all(&owner).unwrap();
        let lang = steam_artwork_language();
        let suffix = if lang.is_empty() { String::new() } else { format!("_{lang}") };
        let good = hash.join(format!("library_header{suffix}.png"));
        let bad = hash.join(format!("header{suffix}.png"));
        let custom = owner.join(format!("{app}.png"));
        let unrelated = owner.join("983711.png");
        for path in [&good, &custom, &unrelated] {
            image::RgbImage::new(90, 60).save(path).unwrap();
        }
        // A header that passes dimension inspection but fails actual decode
        // must not poison the valid same-locale versioned cache fallback.
        let bytes = std::fs::read(&good).unwrap();
        let truncated = (33..bytes.len()).find(|&n| {
            static_art_dimensions(std::io::Cursor::new(&bytes[..n])) == Some((90, 60))
                && image::load_from_memory(&bytes[..n]).is_err()
        }).expect("fixture must pass the dimension probe but fail decoding");
        std::fs::write(&bad, &bytes[..truncated]).unwrap();
        let [good, bad, custom, unrelated] = [good, bad, custom, unrelated]
            .map(|p| file_url(p).unwrap());
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        egui_extras::install_image_loaders(&ctx);
        assert!(ctx.try_load_bytes(&custom).is_err());
        assert!(ctx.try_load_bytes(&unrelated).is_err());

        let resolve = |textures: &mut crate::test_textures::FrameTextures, account, expected: &String| {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 480.0));
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut saw_bad = false;
            loop {
                let mut ready = false;
                let mut frame = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    let rect = Rect::from_min_size(ui.clip_rect().min, egui::vec2(90.0, 60.0));
                    let urls = header_urls(ui, Some((root, rt.handle(), account)), app, rect);
                    if urls.first() == Some(&bad) { saw_bad = true; }
                    if urls.first() == Some(expected) {
                        assert_eq!(urls.len(), 2);
                        assert!(matches!(ctx.try_load_bytes(expected), Ok(BytesPoll::Ready { .. })));
                        ready = matches!(egui::Image::new(expected.as_str()).load_for_size(&ctx, rect.size()),
                            Ok(egui::load::TexturePoll::Ready { ref texture }) if texture.size == egui::vec2(90.0, 60.0));
                    } else {
                        assert!(urls.is_empty() || urls.first() == Some(&bad),
                            "do not fall to CDN ahead of same-slot local art");
                    }
                });
                textures.finish(&mut frame);
                if ready { break saw_bad; }
                assert!(Instant::now() < deadline, "verified header did not reach the production decoder");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(!resolve(&mut textures, 7, &custom), "current owner override takes priority");
        assert!(ctx.try_load_bytes(&good).is_err());
        assert!(resolve(&mut textures, 8, &good), "exercise corrupt file then valid localized hash");
        assert!(ctx.try_load_bytes(&unrelated).is_err(), "no general file access");
        ctx.forget_all_images();
        assert!(!resolve(&mut textures, 7, &custom), "approved source reloads after texture reset");
    }

    #[test]
    fn portrait_probe_uses_image_bytes_in_hash_cache_and_owner_grid() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let hash = root.join("appcache/librarycache/42").join("a".repeat(40));
        let grid = root.join("userdata/7/config/grid");
        std::fs::create_dir_all(&hash).unwrap();
        std::fs::create_dir_all(&grid).unwrap();
        let shared = hash.join("library_capsule_schinese.jpg");
        let custom = grid.join("42p.jpg");
        let png = image::ImageFormat::Png;
        let portrait = image::RgbImage::new(60, 90);
        portrait.save_with_format(&shared, png).unwrap();
        portrait.save_with_format(&custom, png).unwrap();
        let catalog = [Vec::new(), Vec::new(), Vec::new()];
        let find = |owner| portrait_file(root, owner, 42, "schinese", &catalog, false);

        assert_eq!(find(7), file_url(custom.clone()));
        assert_eq!(find(8), file_url(shared.clone()));
        image::RgbImage::new(90, 60).save_with_format(&custom, png).unwrap();
        assert_eq!(find(7), file_url(shared.clone()));
        std::fs::write(shared, b"not an image").unwrap();
        assert!(find(7).is_none());
    }

    #[test]
    fn portrait_prefers_owner_then_exact_and_localized_disk_cache() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let hash = "a".repeat(40);
        let nested = root.join("appcache/librarycache/42");
        let hashed = nested.join(&hash);
        let grid = root.join("userdata/7/config/grid");
        std::fs::create_dir_all(&hashed).unwrap();
        std::fs::create_dir_all(&grid).unwrap();
        let image = image::RgbImage::new(60, 90);
        image.save(grid.join("42p.png")).unwrap();
        let modern = hashed.join("library_capsule_schinese_2x.jpg");
        image.save(&modern).unwrap();
        image.save(nested.with_file_name("42_library_600x900_schinese.jpg")).unwrap();
        image.save(nested.join("library_600x900_english.jpg")).unwrap();
        // A valid exact relative path that the generic hex-folder scan
        // cannot discover, so the result proves the second exact candidate.
        let specific = nested.join("locale-exact");
        std::fs::create_dir_all(&specific).unwrap();
        image.save(specific.join("library_capsule_schinese_2x.jpg")).unwrap();
        let valid = "locale-exact/library_capsule_schinese_2x.jpg".to_owned();
        let catalog = [
            vec!["missing/library_capsule_schinese.jpg".into(), valid.clone()],
            vec!["library_600x900_english.jpg".into()],
            Vec::new(),
        ];
        let only_english = [Vec::new(), catalog[1].clone(), Vec::new()];
        assert!(portrait_file(root, 7, 42, "schinese", &catalog, false).unwrap().ends_with("/userdata/7/config/grid/42p.png"));
        // A missing first catalog path must not hide the second real portrait.
        assert!(portrait_file(root, 8, 42, "schinese", &catalog, false).unwrap().ends_with("/locale-exact/library_capsule_schinese_2x.jpg"));
        // Named candidates use the current language, then the requested
        // density across layouts, with modern-before-flat within the tier.
        assert!(portrait_file(root, 8, 42, "schinese", &only_english, false).unwrap()
            .ends_with("/42_library_600x900_schinese.jpg"));
        assert!(portrait_file(root, 8, 42, "schinese", &only_english, true).unwrap()
            .ends_with(&format!("/{hash}/library_capsule_schinese_2x.jpg")));
        std::fs::remove_file(modern).unwrap();
        assert!(portrait_file(root, 8, 42, "schinese", &only_english, true).unwrap()
            .ends_with("/42_library_600x900_schinese.jpg"));
        assert!(portrait_file(root, 8, 42, "french", &only_english, false).unwrap().ends_with("/library_600x900_english.jpg"));
        assert!(portrait_file(root, 7, 43, "schinese", &catalog, false).is_none());
        assert!(exact_cached_game_art(&nested, &format!("https://example.invalid/43/{valid}"), CachedArtwork::Portrait, None, &[]).is_none());
        assert!(exact_cached_game_art(&nested, &valid.replace("locale-exact", "%2e%2e"), CachedArtwork::Portrait, None, &[]).is_none());

        // The legacy flat current-language asset still outranks the fully
        // specified English path for the same game.
        let other = root.join("appcache/librarycache/44");
        std::fs::create_dir_all(&other).unwrap();
        image.save(other.join("library_600x900_english.jpg")).unwrap();
        image.save(other.with_file_name("44_library_600x900_schinese.jpg")).unwrap();
        assert!(portrait_file(root, 8, 44, "schinese", &only_english, false).unwrap()
            .ends_with("/44_library_600x900_schinese.jpg"));
        assert!(portrait_file(root, 8, 44, "french", &only_english, false).unwrap()
            .ends_with("/44/library_600x900_english.jpg"));
    }

    #[test]
    fn dense_portrait_cache_prefers_locale_and_never_substitutes_clear_hero() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let cache = root.join("appcache/librarycache");
        let hero_app = cache.join("70300");
        let capsule_app = cache.join("4842880");
        let hashed = capsule_app.join("a".repeat(40));
        std::fs::create_dir_all(&hero_app).unwrap();
        std::fs::create_dir_all(&hashed).unwrap();
        // Geometry fixtures only; no copyrighted artwork in this test.
        let wide = image::RgbImage::new(192, 62);
        let portrait = image::RgbImage::new(30, 45);
        let dense_portrait = image::RgbImage::new(60, 90);
        wide.save(hero_app.join("library_hero.png")).unwrap();
        wide.save(capsule_app.join("library_hero_blur.png")).unwrap();
        wide.save(capsule_app.join("library_600x900_schinese_2x.png")).unwrap();
        let standard = hashed.join("library_capsule_schinese.png");
        let dense = hashed.join("library_capsule_2x_schinese.png");
        portrait.save(&standard).unwrap();
        dense_portrait.save(&dense).unwrap();
        dense_portrait.save(capsule_app.join("game_capsule_english_2x.png")).unwrap();
        let missing = [Vec::new(), Vec::new(), Vec::new()];
        assert_eq!(portrait_file(root, 0, 4842880, "schinese", &missing, true), file_url(dense.clone()));
        assert_eq!(portrait_file(root, 0, 4842880, "schinese", &missing, false), file_url(standard.clone()));
        std::fs::remove_file(dense).unwrap();
        assert_eq!(portrait_file(root, 0, 4842880, "schinese", &missing, true), file_url(standard));
        assert!(portrait_file(root, 0, 70300, "schinese", &missing, true).is_none());
        assert!(hero_file(root, 4842880, "schinese").is_none());
        assert!(exact_cached_game_art(&capsule_app, "library_hero_blur.png", CachedArtwork::Hero, None, &[]).is_none());
        assert_eq!(hero_file(root, 70300, "schinese"), file_url(hero_app.join("library_hero.png")));
    }

    #[test]
    fn localized_header_cache_uses_exact_and_hashed_paths_before_english() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let nested = root.join("appcache/librarycache/41");
        let hash = "b".repeat(40);
        let hashed = nested.join(&hash);
        let specific = nested.join("exact-art");
        std::fs::create_dir_all(&hashed).unwrap();
        std::fs::create_dir_all(&specific).unwrap();
        let wide = image::RgbImage::new(90, 45);
        let portrait = image::RgbImage::new(45, 90);
        wide.save(specific.join("header_schinese_2x.png")).unwrap();
        wide.save(hashed.join("library_header_schinese_2x.png")).unwrap();
        wide.save(nested.join("header_english.png")).unwrap();
        portrait.save(nested.join("header_schinese.png")).unwrap();
        let exact = [
            vec!["exact-art/header_schinese_2x.png".into()],
            vec!["header_english.png".into()],
            Vec::new(),
        ];
        let english_only = [Vec::new(), exact[1].clone(), Vec::new()];
        assert!(cached_game_file(root, 41, CachedArtwork::Header, "schinese", &exact).unwrap()
            .ends_with("/exact-art/header_schinese_2x.png"));
        assert!(cached_game_file(root, 41, CachedArtwork::Header, "schinese", &english_only).unwrap()
            .ends_with(&format!("/{hash}/library_header_schinese_2x.png")));
        assert!(cached_game_file(root, 41, CachedArtwork::Header, "english", &english_only).unwrap()
            .ends_with("/41/header_english.png"));
        assert!(cached_game_file(root, 41, CachedArtwork::Portrait, "schinese", &exact).is_none());
        assert!(cached_game_file(root, 40, CachedArtwork::Header, "schinese", &exact).is_none());
    }

    #[test]
    fn header_prefers_same_app_and_language_then_density_without_cross_slot_art() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cache = root.join("appcache/librarycache");
        let app = cache.join("81");
        let other = cache.join("82");
        let grid = root.join("userdata/7/config/grid");
        for dir in [&app, &other, &grid] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let standard = app.join("library_header_schinese.png");
        let dense = app.join("library_header_2x_schinese.png");
        let english = cache.join("81_library_header_english_2x.png");
        let custom = grid.join("81.png");
        let wide = image::RgbImage::new(46, 21);
        let wide_2x = image::RgbImage::new(92, 42);
        wide.save(&standard).unwrap();
        wide_2x.save(&dense).unwrap();
        wide_2x.save(&english).unwrap();
        image::RgbImage::new(32, 32).save(&custom).unwrap();
        wide.save(other.join("library_hero.png")).unwrap();
        image::RgbImage::new(21, 46).save(other.join("library_capsule.png")).unwrap();
        let none = [Vec::new(), Vec::new(), Vec::new()];

        assert_eq!(header_file(root, 7, 81, "schinese", &none, true), file_url(dense.clone()));
        assert_eq!(header_file(root, 7, 81, "schinese", &none, false), file_url(standard.clone()));
        std::fs::remove_file(dense).unwrap();
        assert_eq!(header_file(root, 7, 81, "schinese", &none, true), file_url(standard.clone()));
        assert_eq!(header_file(root, 7, 81, "english", &none, true), file_url(english));
        assert!(header_file(root, 7, 82, "schinese", &none, true).is_none());

        wide.save(&custom).unwrap();
        assert_eq!(header_file(root, 7, 81, "schinese", &none, true), file_url(custom));
        assert_eq!(header_file(root, 8, 81, "schinese", &none, true), file_url(standard));
    }

    #[test]
    fn invalid_owner_grid_never_selects_another_accounts_valid_card() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cache = root.join("appcache/librarycache/86");
        let owner = root.join("userdata/7/config/grid");
        let other = root.join("userdata/8/config/grid");
        for dir in [&cache, &owner, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let header = image::RgbImage::new(46, 21);
        let portrait = image::RgbImage::new(21, 46);
        let local_header = cache.join("header_schinese.png");
        let local_portrait = cache.join("library_capsule_schinese.png");
        header.save(&local_header).unwrap();
        portrait.save(&local_portrait).unwrap();
        // Only the unrelated owner's custom cards have the right shape.
        portrait.save(owner.join("86.png")).unwrap();
        header.save(owner.join("86p.png")).unwrap();
        header.save(other.join("86.png")).unwrap();
        portrait.save(other.join("86p.png")).unwrap();
        let none = [Vec::new(), Vec::new(), Vec::new()];
        assert_eq!(header_file(root, 7, 86, "schinese", &none, true), file_url(local_header.clone()));
        assert_eq!(portrait_file(root, 7, 86, "schinese", &none, true), file_url(local_portrait.clone()));
        assert_eq!(header_file(root, 8, 86, "schinese", &none, true), file_url(other.join("86.png")));
        assert_eq!(portrait_file(root, 8, 86, "schinese", &none, true), file_url(other.join("86p.png")));
        std::fs::remove_file(local_header).unwrap();
        std::fs::remove_file(local_portrait).unwrap();
        assert!(header_file(root, 7, 86, "schinese", &none, true).is_none());
        assert!(portrait_file(root, 7, 86, "schinese", &none, true).is_none());
    }

    #[test]
    fn named_density_fallback_checks_flat_and_hash_before_alternate_density() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cache = root.join("appcache/librarycache");
        let nested = cache.join("85").join("b".repeat(40));
        std::fs::create_dir_all(&nested).unwrap();
        let none = [Vec::new(), Vec::new(), Vec::new()];
        for (kind, stem, size) in [
            (CachedArtwork::Header, "header", (46, 21)),
            (CachedArtwork::Portrait, "library_600x900", (21, 46)),
        ] {
            let low = nested.join(format!("{stem}_schinese.png"));
            let high = cache.join(format!("85_{stem}_schinese_2x.png"));
            let english_high = nested.join(format!("{stem}_2x_english.png"));
            let image = image::RgbImage::new(size.0, size.1);
            let dense = image::RgbImage::new(size.0 * 2, size.1 * 2);
            image.save(&low).unwrap();
            dense.save(&high).unwrap();
            dense.save(&english_high).unwrap();

            assert_eq!(cached_game_file_with_density(root, 85, kind, "schinese", &none, false),
                file_url(low.clone()));
            assert_eq!(cached_game_file_with_density(root, 85, kind, "schinese", &none, true),
                file_url(high.clone()));

            // When both dense candidates exist, the same-size modern one wins.
            let modern_high = nested.join(format!("{stem}_2x_schinese.png"));
            dense.save(&modern_high).unwrap();
            assert_eq!(cached_game_file_with_density(root, 85, kind, "schinese", &none, true),
                file_url(modern_high.clone()));
            std::fs::remove_file(modern_high).unwrap();
            std::fs::remove_file(high).unwrap();
            assert_eq!(cached_game_file_with_density(root, 85, kind, "schinese", &none, true),
                file_url(low));
        }
    }

    #[test]
    fn named_high_density_card_beats_exact_low_density_for_same_locale() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let app = 4_012_052_201;
        let cache = root.join("appcache/librarycache");
        let modern = cache.join(app.to_string());
        let hashed = modern.join("c".repeat(40));
        let owner = root.join("userdata/7/config/grid");
        std::fs::create_dir_all(&hashed).unwrap();
        std::fs::create_dir_all(&owner).unwrap();

        for (kind, stem, size, custom_name) in [
            (CachedArtwork::Header, "header", (46, 21), format!("{app}.png")),
            (CachedArtwork::Portrait, "library_capsule", (21, 46), format!("{app}p.png")),
        ] {
            let low = format!("current/{stem}.png");
            let high = match kind {
                CachedArtwork::Header => format!("current2x/{stem}_2x_schinese.png"),
                _ => format!("current2x/{stem}.png"), // explicit PICS density without a suffix
            };
            let english = format!("english/{stem}.png");
            let named = hashed.join(format!("{stem}_schinese_2x.png"));
            let paths = [(&low, "schinese", false), (&high, "schinese", true), (&english, "english", true)]
                .map(|(path, language, double_density)| model::art::CatalogPath {
                    language: language.into(), path: (*path).clone(), double_density, store_asset_mtime: Some(123),
                });
            model::art::replace_catalog(std::iter::once((app, paths.as_slice())), || "schinese");
            let prefer_high = model::art::catalog_paths_by_locale_and_density(app, kind.slot(), "schinese", true);
            let prefer_low = model::art::catalog_paths_by_locale_and_density(app, kind.slot(), "schinese", false);
            model::art::replace_catalog(std::iter::once((app, &[][..])), || "schinese");
            assert_eq!(prefer_high[0][0], vec![high.clone()]);
            assert_eq!(prefer_high[0][1], vec![low.clone()]);
            assert_eq!(prefer_low[0][0], vec![low.clone()]);
            assert_eq!(prefer_high[1][0], vec![english.clone()]);

            let image = image::RgbImage::new(size.0, size.1);
            let dense = image::RgbImage::new(size.0 * 2, size.1 * 2);
            for relative in [&low, &high, &english] {
                std::fs::create_dir_all(modern.join(relative).parent().unwrap()).unwrap();
            }
            image.save(modern.join(&low)).unwrap();
            dense.save(modern.join(&english)).unwrap();
            dense.save(&named).unwrap();
            // The declared dense path is missing; the genuine named one
            // keeps the requested language and density before the exact 1x.
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(named.clone()));
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_low, false, &[]),
                file_url(modern.join(&low)));
            // A declared PICS high-density path also needs actual gain when
            // the standard file is available. Do not give a same-size or
            // one-axis-only declared image priority over a real denser file.
            image.save(modern.join(&high)).unwrap();
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(named.clone()));
            image::RgbImage::new(size.0 * 2, size.1).save(modern.join(&high)).unwrap();
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(named.clone()));
            dense.save(modern.join(&high)).unwrap();
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(modern.join(&high)));
            // A valid same-owner custom file still precedes both density tiers.
            let custom = owner.join(custom_name);
            image.save(&custom).unwrap();
            assert_eq!(card_file_with_tiers(root, 7, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(custom));
            std::fs::remove_file(modern.join(&high)).unwrap();
            // A plausible _2x filename with the exact same source pixel
            // dimensions is not a valid improvement over declared 1x.
            image.save(&named).unwrap();
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(modern.join(&low)));
            // Increasing just one axis is not the expected density gain.
            image::RgbImage::new(size.0 * 2, size.1).save(&named).unwrap();
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(modern.join(&low)));
            // Do not stop at the mislabeled hashed candidate: a later real
            // dense legacy candidate for this same locale can still win.
            let flat = cache.join(format!("{app}_{stem}_2x_schinese.png"));
            dense.save(&flat).unwrap();
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(flat.clone()));
            std::fs::remove_file(flat).unwrap();
            image::RgbImage::new(size.1, size.0).save(&named).unwrap();
            // Wrong-shape named 2x is not a substitute; keep Chinese 1x
            // before the genuine English 2x.
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(modern.join(&low)));
            // Without a standard local file, retain the declared same-locale
            // source as usable art; do not infer its physical density.
            std::fs::remove_file(modern.join(&low)).unwrap();
            image.save(modern.join(&high)).unwrap();
            assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &prefer_high, true, &[]),
                file_url(modern.join(&high)));
        }
    }

    #[test]
    fn named_portrait_does_not_reclassify_declared_image2x_as_standard() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let app = 4_012_052_202;
        let hash = "c".repeat(40);
        let dir = root.join(format!("appcache/librarycache/{app}/{hash}"));
        std::fs::create_dir_all(&dir).unwrap();
        let declared = dir.join("library_600x900_schinese.png");
        let standard = dir.join("library_capsule_schinese.png");
        let dense_alternate = dir.join("library_capsule_schinese_2x.png");
        for (path, (w, h)) in [(&declared, (42, 92)), (&standard, (21, 46)), (&dense_alternate, (63, 138))] {
            image::RgbImage::new(w, h).save(path).unwrap();
        }
        let kind = CachedArtwork::Portrait;
        let catalog = [model::art::CatalogPath {
            path: format!("{hash}/library_600x900_schinese.png"),
            language: "schinese".into(), double_density: true, store_asset_mtime: None,
        }];
        model::art::replace_catalog(std::iter::once((app, catalog.as_slice())), || "schinese");
        let low = model::art::catalog_paths_by_locale_and_density(app, kind.slot(), "schinese", false);
        let high = model::art::catalog_paths_by_locale_and_density(app, kind.slot(), "schinese", true);
        model::art::replace_catalog(std::iter::once((app, &[][..])), || "schinese");

        // The unsuffixed exact 2x must not outrank a named 1x in 1x mode,
        // or reject itself as the 1x baseline when resolving 2x.
        assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &low, false, &[]), file_url(standard.clone()));
        assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &high, true, &[]), file_url(declared.clone()));
        std::fs::remove_file(standard).unwrap();
        assert_eq!(card_file_with_tiers(root, 0, app, kind, "schinese", &low, false, &[]), file_url(declared));
    }

    #[test]
    fn nested_pics_header_keeps_declared_density_with_same_basename() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let app = 4_012_052_000;
        let dir = root.join(format!("appcache/librarycache/{app}"));
        let standard = "source/standard/library_header_schinese.png";
        let dense = "source/retina/library_header_schinese.png";
        let english = "header_english_2x.png";
        let portrait = "library_capsule_schinese.png";
        let paths = [(standard, "schinese", false), (dense, "schinese", true),
                     (english, "english", true), (portrait, "schinese", false)]
            .map(|(path, language, double_density)| model::art::CatalogPath {
                language: language.into(),
                path: path.into(),
                double_density,
                store_asset_mtime: Some(123),
            });
        for (path, size) in [(standard, (46, 21)), (dense, (92, 42)), (english, (92, 42))] {
            let file = dir.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            image::RgbImage::new(size.0, size.1).save(file).unwrap();
        }
        model::art::replace_catalog(std::iter::once((app, paths.as_slice())), || "english");
        let high = model::art::header_paths_by_locale(app, "schinese", true);
        let low = model::art::header_paths_by_locale(app, "schinese", false);
        let remote = model::art::header_for_locale(app, "schinese", true);
        model::art::replace_catalog(std::iter::once((app, &[][..])), || "english");

        assert_eq!(high[0], vec![dense.to_owned(), standard.to_owned()]);
        assert_eq!(low[0], vec![standard.to_owned(), dense.to_owned()]);
        assert_eq!(high[1], vec![english.to_owned()]);
        assert_eq!(header_file(root, 0, app, "schinese", &high, true), file_url(dir.join(dense)));
        assert_eq!(header_file(root, 0, app, "schinese", &low, false), file_url(dir.join(standard)));
        assert!(exact_cached_game_art(&dir, "source/retina/../standard/library_header_schinese.png",
            CachedArtwork::Header, None, &[]).is_none());

        let (slot, urls) = model::art::candidate_urls_with_slot(&remote).unwrap();
        assert_eq!(slot, "header.jpg");
        for (url, path) in urls.iter().zip([dense, standard, english]) {
            assert!(url.ends_with(&format!("/{app}/{path}?t=123")));
        }
        assert!(urls.len() >= 3);
        assert!(urls.iter().all(|url| !url.contains("library_capsule") && !url.contains("library_hero")));
    }

    #[test]
    fn pregenerated_local_portrait_stays_in_its_own_app_and_shape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("appcache/librarycache/83");
        std::fs::create_dir_all(&dir).unwrap();
        let candidate = dir.join("portrait.png");
        let portrait = image::RgbImage::new(21, 46);
        let wide = image::RgbImage::new(46, 21);
        let none = [Vec::new(), Vec::new(), Vec::new()];
        wide.save(&candidate).unwrap();
        assert!(portrait_file(root, 0, 83, "schinese", &none, true).is_none());

        portrait.save(&candidate).unwrap();
        assert_eq!(portrait_file(root, 0, 83, "schinese", &none, true), file_url(candidate));
        assert!(header_file(root, 0, 83, "schinese", &none, true).is_none());
        assert!(portrait_file(root, 0, 84, "schinese", &none, true).is_none());

        let localized = dir.join("library_capsule_schinese.png");
        portrait.save(&localized).unwrap();
        assert_eq!(portrait_file(root, 0, 83, "schinese", &none, true), file_url(localized));
    }

    #[test]
    fn versioned_cache_keeps_named_and_generated_portraits_with_many_hashes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let app = root.join("appcache/librarycache/91");
        for i in 0..18 {
            std::fs::create_dir_all(app.join(format!("{i:040x}"))).unwrap();
        }
        let dir = app.join(format!("{:040x}", 17));
        let generated = dir.join("portrait_schinese.png");
        let standard = app.join("portrait.png");
        let genuine = dir.join("library_capsule_schinese.jpg");
        let portrait = image::RgbImage::new(30, 45);
        image::RgbImage::new(45, 30).save(&generated).unwrap();
        portrait.save(&standard).unwrap();
        let none = [Vec::new(), Vec::new(), Vec::new()];
        let find = |id, lang| card_file_with_tiers(root, 0, id, CachedArtwork::Portrait, lang, &Default::default(), false, &[]);
        assert_eq!(find(91, "schinese"), file_url(standard.clone()), "reject a landscape decoy");
        portrait.save(&generated).unwrap();
        assert_eq!(find(91, "schinese"), file_url(generated));
        assert_eq!(find(91, "french"), file_url(standard));
        assert!(find(92, "schinese").is_none(), "do not borrow another AppID's art");
        assert!(header_file(root, 0, 91, "schinese", &none, false).is_none());
        portrait.save(&genuine).unwrap();
        assert_eq!(find(91, "schinese"), file_url(genuine), "authored capsule outranks generated");
    }

    #[test]
    fn installed_cover_is_resolved_without_a_cache_and_without_crossing_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("steamapps/music/Synthetic Album");
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbImage::new(350,340).save(dir.join("Cover.png")).unwrap();
        let row = model::InstalledGame { app_id: 44, name: "Synthetic".into(), install_dir: dir,
            library: tmp.path().to_owned(), size_on_disk: 0, last_updated: None, last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed };
        let rows = [row];
        assert!(album_file(tmp.path(), 44, &rows).unwrap().ends_with("/Cover.png"));
        assert!(album_file(tmp.path(), 45, &rows).is_none());
        let dir = tmp.path().join("appcache/librarycache/44");
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbImage::new(300,450).save(dir.join("library_600x900.png")).unwrap();
        assert!(game_cache_file(tmp.path(), 44, true, "english").unwrap().ends_with("/44/library_600x900.png"));
        assert!(game_cache_file(tmp.path(), 45, true, "english").is_none());
    }

    #[test]
    fn albums_rank_named_then_large_hash_then_lexical_and_stay_app_scoped() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("appcache/librarycache/44");
        std::fs::create_dir_all(&dir).unwrap();
        let hash_a = format!("{}.png", "a".repeat(40));
        let hash_b = format!("{}.png", "b".repeat(40));
        let save = |p: &Path, w, h| image::RgbImage::new(w, h).save(p).unwrap();
        save(&dir.join(&hash_a), 32, 32);
        save(&dir.join("header.png"), 256, 256);
        assert!(album_file(tmp.path(), 44, &[]).is_none());
        save(&dir.join(&hash_a), 256, 256);
        assert!(album_file(tmp.path(), 44, &[]).unwrap().ends_with(&hash_a));
        assert!(album_file(tmp.path(), 45, &[]).is_none());
        save(&dir.join(&hash_b), 256, 256);
        assert!(album_file(tmp.path(), 44, &[]).unwrap().ends_with(&hash_a));
        save(&dir.join(&hash_b), 512, 512);
        assert!(album_file(tmp.path(), 44, &[]).unwrap().ends_with(&hash_b));
        save(&dir.join("album_cover.png"), 256, 256);
        assert_eq!(
            album_file(tmp.path(), 44, &[])
                .unwrap()
                .ends_with("/album_cover.png"),
            true
        );
    }

    #[test]
    fn tb0_audit_all_four_localized_hash_override_and_generated_portrait_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let app = 70300;
        let cache = root.join("appcache/librarycache");
        let app_dir = cache.join(app.to_string());
        let hash40 = "0123456789abcdef0123456789abcdef01234567";
        let hash_dir = app_dir.join(hash40);
        let grid_owner = root.join("userdata/7/config/grid");
        let grid_other = root.join("userdata/9/config/grid");
        for dir in [&hash_dir, &grid_owner, &grid_other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let portrait_1x = image::RgbImage::new(30, 45);
        let portrait_2x = image::RgbImage::new(60, 90);
        let wide = image::RgbImage::new(92, 43);
        let empty = Default::default();

        // Path 4a: Legacy flat generated portrait works even before app_dir contains portraits.
        let flat_gen_zh = cache.join(format!("{app}_portrait_schinese.png"));
        let flat_gen = cache.join(format!("{app}_portrait.png"));
        portrait_1x.save(&flat_gen).unwrap();
        assert_eq!(
            card_file_with_tiers(root, 7, app, CachedArtwork::Portrait, "schinese", &empty, true, &[]),
            file_url(flat_gen.clone())
        );
        portrait_1x.save(&flat_gen_zh).unwrap();
        assert_eq!(
            card_file_with_tiers(root, 7, app, CachedArtwork::Portrait, "schinese", &empty, true, &[]),
            file_url(flat_gen_zh.clone())
        );

        // Path 1 + 2: `<40-hex-hash>` localized `_schinese` portrait & header outrank generated & English.
        let en_portrait = app_dir.join("library_600x900_english.jpg");
        let zh_portrait_1x = hash_dir.join("library_600x900_schinese.jpg");
        let zh_portrait_2x = hash_dir.join("library_capsule_schinese_2x.jpg");
        let zh_header_2x = hash_dir.join("header_schinese_2x.jpg");
        portrait_1x.save(&en_portrait).unwrap();
        portrait_1x.save(&zh_portrait_1x).unwrap();
        portrait_2x.save(&zh_portrait_2x).unwrap();
        wide.save(&zh_header_2x).unwrap();
        assert_eq!(
            card_file_with_tiers(root, 7, app, CachedArtwork::Portrait, "schinese", &empty, false, &[]),
            file_url(zh_portrait_1x.clone())
        );
        assert_eq!(
            card_file_with_tiers(root, 7, app, CachedArtwork::Portrait, "schinese", &empty, true, &[]),
            file_url(zh_portrait_2x.clone())
        );
        assert_eq!(
            card_file_with_tiers(root, 7, app, CachedArtwork::Header, "schinese", &empty, true, &[]),
            file_url(zh_header_2x.clone())
        );

        // Path 3: `userdata/<account>/config/grid/<appid>p` custom override (incl. uppercase ext)
        // takes priority ONLY for that account and strictly rejects wrong aspect shapes.
        let custom_upper = grid_owner.join(format!("{app}p.PNG"));
        wide.save(&custom_upper).unwrap(); // landscape decoy must be rejected for portrait slot
        assert_eq!(
            card_file_with_tiers(root, 7, app, CachedArtwork::Portrait, "schinese", &empty, true, &[]),
            file_url(zh_portrait_2x.clone())
        );
        portrait_2x.save(&custom_upper).unwrap();
        let chosen_custom =
            card_file_with_tiers(root, 7, app, CachedArtwork::Portrait, "schinese", &empty, true, &[])
                .expect("custom portrait override");
        let expected_custom = file_url(custom_upper).unwrap();
        assert!(
            chosen_custom.eq_ignore_ascii_case(&expected_custom),
            "expected custom override {expected_custom}, got {chosen_custom}"
        );
        // Account isolation: account 9 must NEVER see account 7's override.
        assert_eq!(
            card_file_with_tiers(root, 9, app, CachedArtwork::Portrait, "schinese", &empty, true, &[]),
            file_url(zh_portrait_2x)
        );
        // Rejected custom override falls back cleanly to localized hash cache.
        let rejected = [chosen_custom];
        assert_eq!(
            card_file_with_tiers(root, 7, app, CachedArtwork::Portrait, "schinese", &empty, false, &rejected),
            file_url(zh_portrait_1x)
        );

        // Path 4b: CDN fallback chain always terminates on `portrait.png?v=2` for portraits only.
        let remote_portrait = model::art::capsule_for_locale(app, "schinese", true);
        let portrait_chain = model::art::candidate_urls(&remote_portrait).unwrap();
        assert!(portrait_chain[portrait_chain.len() - 2].ends_with(&format!("/{app}/portrait.png?v=2")));
        assert!(portrait_chain[portrait_chain.len() - 1].ends_with(&format!("/{app}/portrait.png?v=2")));
        let remote_header = model::art::header_for_locale(app, "schinese", true);
        let header_chain = model::art::candidate_urls(&remote_header).unwrap();
        assert!(header_chain.iter().all(|u| !u.contains("portrait.png")));
    }

    #[test]
    fn w112_game_mode_uses_one_density_across_header_and_portrait_sizes() {
        let header_app = 4_012_052_921;
        let portrait_app = 4_012_052_922;
        let header_rows = [
            model::art::CatalogPath {
                language: String::new(),
                path: "h1/header.jpg".into(),
                double_density: false,
                store_asset_mtime: Some(92),
            },
            model::art::CatalogPath {
                language: String::new(),
                path: "h2/header_2x.jpg".into(),
                double_density: true,
                store_asset_mtime: Some(92),
            },
        ];
        let portrait_rows = [
            model::art::CatalogPath {
                language: String::new(),
                path: "p1/library_600x900.jpg".into(),
                double_density: false,
                store_asset_mtime: Some(92),
            },
            model::art::CatalogPath {
                language: String::new(),
                path: "p2/library_600x900_2x.jpg".into(),
                double_density: true,
                store_asset_mtime: Some(92),
            },
        ];
        model::art::replace_catalog(
            [(header_app, header_rows.as_slice()), (portrait_app, portrait_rows.as_slice())].into_iter(),
            || "english",
        );

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let mut featured_urls = Vec::new();
        let mut small_header_urls = Vec::new();
        let mut portrait_207_urls = Vec::new();
        let mut portrait_360_urls = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                // Odin 3 1080p featured Home card 0 (`682×319 px` @ 1.0 ppp) exceeds 460px 1× header.
                featured_urls = header_urls(ui, None, header_app, Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(682.0, 319.0)));
                // Small header (`300×140 px`) keeps the same 2× tier.
                small_header_urls = header_urls(ui, None, header_app, Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 140.0)));
                // Odin 3 1080p Home portrait card (`207×312 px`) fits within 300px 1× portrait.
                portrait_207_urls = portrait_urls(ui, None, portrait_app, Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(207.0, 312.0)));
                // Large portrait (`360×540 px`) uses the same 2× portrait.
                portrait_360_urls = portrait_urls(ui, None, portrait_app, Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 540.0)));
            },
        );
        model::art::replace_catalog(
            [(header_app, &[][..]), (portrait_app, &[][..])].into_iter(),
            || "english",
        );
        textures.finish(&mut out);
        assert_eq!(featured_urls.len(), 1);
        assert_eq!(small_header_urls.len(), 1);
        assert_eq!(portrait_207_urls.len(), 1);
        assert_eq!(portrait_360_urls.len(), 1);
        let featured_chain = model::art::candidate_urls(&featured_urls[0]).unwrap();
        let small_chain = model::art::candidate_urls(&small_header_urls[0]).unwrap();
        assert!(
            featured_chain[0].ends_with("/h2/header_2x.jpg?t=92"),
            "682px wide featured Home card must prioritize 2x header candidate: {featured_chain:?}"
        );
        assert!(
            small_chain[0].ends_with("/h2/header_2x.jpg?t=92"),
            "300px wide header at 1x ppp must prioritize the same 2x tier: {small_chain:?}"
        );
        let p207_chain = model::art::candidate_urls(&portrait_207_urls[0]).unwrap();
        let p360_chain = model::art::candidate_urls(&portrait_360_urls[0]).unwrap();
        assert!(
            p207_chain[0].ends_with("/p2/library_600x900_2x.jpg?t=92"),
            "207px portrait at 1x ppp stays on the 2x tier: {p207_chain:?}"
        );
        assert!(
            p360_chain[0].ends_with("/p2/library_600x900_2x.jpg?t=92"),
            "360px portrait keeps the same 2x tier: {p360_chain:?}"
        );
    }

    #[test]
    fn re8_steam_game_mode_locks_prefer_2x_across_281px_to_310px_focus_zoom() {
        let app = 4_012_052_981;
        let rows = [
            model::art::CatalogPath {
                language: String::new(),
                path: "p1/library_600x900.jpg".into(),
                double_density: false,
                store_asset_mtime: Some(98),
            },
            model::art::CatalogPath {
                language: String::new(),
                path: "p2/library_600x900_2x.jpg".into(),
                double_density: true,
                store_asset_mtime: Some(98),
            },
        ];
        model::art::replace_catalog(std::iter::once((app, rows.as_slice())), || "english");

        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let resting = Rect::from_min_size(egui::pos2(60.0, 200.0), egui::vec2(281.0, 421.5));
        let zoomed = Rect::from_min_size(egui::pos2(45.5, 178.25), egui::vec2(310.0, 465.0));

        // 1. Under SteamGameMode at both 1.0 ppp (1920x1080 logical) and 1.42 ppp (Odin 3 1080p),
        //    prefer_2x MUST stay locked to true across unfocused 281px -> focused 310px!
        for ppp in [1.0_f32, 1.42] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.set_pixels_per_point(ppp);
            ctx.data_mut(|d| {
                d.insert_temp(
                    Id::unique("aurora_active_skin"),
                    crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                );
            });
            let mut unfocused_lookup = CardArtLookup::default();
            let mut zoomed_lookup = CardArtLookup::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    unfocused_lookup = portrait_art(ui, None, app, resting);
                    zoomed_lookup = portrait_art(ui, None, app, zoomed);
                },
            );
            textures.finish(&mut out);
            assert!(!unfocused_lookup.pending.is_pending() && !zoomed_lookup.pending.is_pending());
            assert_eq!(unfocused_lookup.urls, zoomed_lookup.urls, "ppp={ppp} must keep identical URL across 281px->310px");
            let chain = model::art::candidate_urls(&unfocused_lookup.urls[0]).unwrap();
            assert!(
                chain[0].ends_with("/p2/library_600x900_2x.jpg?t=98"),
                "SteamGameMode must lock 2x tier even at 281px (ppp={ppp}): {chain:?}"
            );
        }

        // 2. With a real local Steam root, focusing 281px -> 310px hits the EXACT SAME
        //    checked cache entry with 0 re-probes (never re-entering Lookup::Pending).
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(format!("appcache/librarycache/{app}"));
        std::fs::create_dir_all(dir.join("p2")).unwrap();
        let file = dir.join("p2/library_600x900_2x.jpg");
        image::RgbImage::new(60, 90).save_with_format(&file, image::ImageFormat::Png).unwrap();
        let expected_local = file_url(file).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.set_pixels_per_point(1.42);
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        egui_extras::install_image_loaders(&ctx);

        let mut saw_pending = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        let settled = loop {
            let mut res = CardArtLookup::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    res = portrait_art(ui, Some((tmp.path(), rt.handle(), 7)), app, resting);
                },
            );
            textures.finish(&mut out);
            if res.pending.is_pending() {
                saw_pending = true;
                assert!(res.urls.is_empty(), "Lookup::Pending must report empty urls + pending=true");
            } else {
                break res;
            }
            assert!(Instant::now() < deadline, "local 2x portrait lookup timed out");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(saw_pending, "first cold frame must report pending=true while local worker scans");
        assert_eq!(settled.urls.first(), Some(&expected_local));

        // Immediately zoom 281px -> 310px on the next frame: MUST NOT re-enter Pending!
        let mut zoomed_res = CardArtLookup::default();
        let mut out2 = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                ui.set_clip_rect(screen);
                zoomed_res = portrait_art(ui, Some((tmp.path(), rt.handle(), 7)), app, zoomed);
            },
        );
        textures.finish(&mut out2);
        assert!(!zoomed_res.pending.is_pending(), "281px -> 310px zoom must NEVER re-enter Lookup::Pending");
        assert_eq!(zoomed_res.urls, settled.urls);

        model::art::replace_catalog(std::iter::once((app, &[][..])), || "english");
    }
}
