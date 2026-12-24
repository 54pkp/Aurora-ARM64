//! Explicit local fixture artwork. No URLs, live asset cache or application loader.

use crate::atlas::TexturePixels;
use crate::scene::detail_body_paint::{DETAIL_BLUR_MAX_BYTES, detail_blur_dimensions_allowed};
use egui::{Color32, FontData, TextureId};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File},
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::Arc,
};
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};

pub(crate) const COVER_COUNT: usize = 6;
pub(crate) const CAPTURED_HOME_COUNT: usize = COVER_COUNT + 1;
const HUSHWOOD_APPID: u32 = 4_842_880;
// Exact, recorded zh-CN Home news asset. Optional by design: no sharp Hero,
// generic banner, arbitrary path or reference-image substitute is admissible.
const CAPTURED_HOME_NEWS: &str =
    "assets/home/news_5a4b2fe3e162654a9d88f213522c1d4759db6f7e_1797545956.png";
const CAPTURED_HOME_APPIDS: [u32; CAPTURED_HOME_COUNT] =
    [70300, 553420, 3405340, HUSHWOOD_APPID, 210970, 460950, 736260];
const LEGACY_CAPTURED_HOME_APPIDS: [u32; COVER_COUNT] =
    [70300, 553420, 3405340, 210970, 460950, 736260];

pub(crate) fn captured_home_slots(
    hushwood_texture: Option<usize>,
) -> [Option<usize>; CAPTURED_HOME_COUNT] {
    [Some(0), Some(1), Some(2), hushwood_texture, Some(3), Some(4), Some(5)]
}
pub(crate) const AVATAR_INDEX: usize = COVER_COUNT;
pub(crate) const HERO_INDEX: usize = COVER_COUNT + 1;
pub(crate) const LOGO_INDEX: usize = COVER_COUNT + 2;
pub(crate) const HOME_HERO_INDEX: usize = LOGO_INDEX + 1;
pub(crate) const LIBRARY_FIRST_INDEX: usize = HOME_HERO_INDEX + 1;
pub(crate) const LIBRARY_COUNT: usize = 12;
pub(crate) const HOME_FOCUS_HEADER_INDEX: usize = LIBRARY_FIRST_INDEX + LIBRARY_COUNT;
pub(crate) const DETAIL_HERO_BLUR_INDEX: usize = HOME_FOCUS_HEADER_INDEX + 1;
pub(crate) fn id(index: usize) -> TextureId {
    TextureId::User(1 + index as u64)
}
const MAX_FILE: usize = 16 * 1024 * 1024;
const MAX_EDGE: u32 = 4096;
const MAX_PIXELS: usize = 4 * 1024 * 1024;
const MAX_FONT: usize = 24 * 1024 * 1024;

/// One local PNG/JPEG fixture or an in-memory synthetic image.
pub struct FixtureTexture(pub(crate) TexturePixels);

impl FixtureTexture {
    pub fn read_png(path: &Path) -> Result<Self, Box<dyn Error>> {
        Self::from_png(&Self::read_local_bytes(path)?)
    }

    /// Read a local PNG or JPEG by its signature.
    pub fn read_image(path: &Path) -> Result<Self, Box<dyn Error>> {
        Self::from_image_bytes(&Self::read_local_bytes(path)?)
    }

    fn read_local_bytes(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_FILE as u64 {
            return Err("expected a regular image fixture at most 16 MiB".into());
        }
        let mut bytes = Vec::new();
        file.take((MAX_FILE + 1) as u64).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub fn from_png(bytes: &[u8]) -> Result<Self, Box<dyn Error>> {
        if bytes.len() > MAX_FILE {
            return Err("fixture PNG exceeds 16 MiB".into());
        }
        let mut decoder = png::Decoder::new_with_limits(
            Cursor::new(bytes),
            png::Limits {
                bytes: 32 * 1024 * 1024,
            },
        );
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let info = reader.info();
        let (w, h) = (info.width, info.height);
        if !within_limits(w as usize, h as usize) || info.animation_control().is_some() {
            return Err("fixture PNG exceeds image bounds or is animated".into());
        }
        let mut bytes = vec![
            0;
            reader
                .output_buffer_size()
                .ok_or("invalid PNG output size")?
        ];
        let info = reader.next_frame(&mut bytes)?;
        let channels = match (info.color_type, info.bit_depth) {
            (png::ColorType::Grayscale, png::BitDepth::Eight) => 1,
            (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => 2,
            (png::ColorType::Rgb, png::BitDepth::Eight) => 3,
            (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
            _ => return Err("fixture PNG must normalize to 8-bit grayscale or RGB(A)".into()),
        };
        let pixels = bytes[..info.buffer_size()]
            .chunks_exact(channels)
            .map(|p| match p {
                [gray] => Color32::from_gray(*gray),
                [gray, alpha] => Color32::from_rgba_unmultiplied(*gray, *gray, *gray, *alpha),
                [r, g, b] => Color32::from_rgb(*r, *g, *b),
                [r, g, b, a] => Color32::from_rgba_unmultiplied(*r, *g, *b, *a),
                _ => unreachable!("validated channel count"),
            })
            .collect();
        reader.finish()?;
        Ok(Self(TexturePixels {
            size: [w as usize, h as usize],
            pixels,
        }))
    }

    fn from_art(bytes: &[u8], path: &str) -> Result<Self, Box<dyn Error>> {
        if !path.ends_with(".png") && !path.ends_with(".jpg") && !path.ends_with(".jpeg") {
            return Err("unsupported fixture artwork extension".into());
        }
        Self::from_image_bytes(bytes)
    }

    fn from_image_bytes(bytes: &[u8]) -> Result<Self, Box<dyn Error>> {
        if bytes.len() > MAX_FILE {
            return Err("image fixture exceeds 16 MiB".into());
        }
        // Cache filenames are slot metadata; some .jpg files are really PNG.
        // Resolve only the two admitted formats by their actual signatures.
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Self::from_png(bytes);
        }
        if !bytes.starts_with(b"\xff\xd8\xff") {
            return Err("unsupported fixture artwork signature".into());
        }
        let options = DecoderOptions::default()
            .set_max_width(MAX_EDGE as usize)
            .set_max_height(MAX_EDGE as usize)
            .jpeg_set_out_colorspace(ColorSpace::RGB);
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
        decoder
            .decode_headers()
            .map_err(|e| format!("invalid fixture JPEG: {e:?}"))?;
        let (w, h) = decoder.dimensions().ok_or("missing JPEG dimensions")?;
        if !within_limits(w, h) {
            return Err("fixture JPEG exceeds image bounds".into());
        }
        let rgb = decoder
            .decode()
            .map_err(|e| format!("invalid fixture JPEG: {e:?}"))?;
        if rgb.len() != w * h * 3 {
            return Err("fixture JPEG did not decode to expected RGB".into());
        }
        Ok(Self(TexturePixels {
            size: [w, h],
            pixels: rgb
                .chunks_exact(3)
                .map(|p| Color32::from_rgb(p[0], p[1], p[2]))
                .collect(),
        }))
    }

    pub(crate) fn synthetic() -> Self {
        let pixels = (0..6)
            .flat_map(|y| {
                (0..4).map(move |x| {
                    if (x / 2 + y / 2) % 2 == 0 {
                        Color32::from_rgb(53, 114, 153)
                    } else {
                        Color32::from_rgba_unmultiplied(234, 135, 59, 200)
                    }
                })
            })
            .collect();
        Self(TexturePixels {
            size: [4, 6],
            pixels,
        })
    }

    pub(crate) fn size(&self) -> [usize; 2] {
        self.0.size
    }
}

fn within_limits(w: usize, h: usize) -> bool {
    w > 0 && h > 0 && w <= MAX_EDGE as usize && h <= MAX_EDGE as usize && w * h <= MAX_PIXELS
}

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    credentials_included: bool,
    games: Vec<Game>,
    files: Vec<Entry>,
    #[serde(default)]
    golden_scene_bindings: Option<String>,
    #[serde(default)]
    library_grid_state: Option<String>,
    #[serde(default)]
    detail_activity_state: Option<String>,
}

#[derive(Deserialize)]
struct BindingFile {
    schema_version: u32,
    scenes: SceneBindings,
}

#[derive(Deserialize)]
struct SceneBindings {
    #[serde(rename = "home.topbar.default")]
    home: HomeBinding,
    #[serde(rename = "library.grid.default")]
    grid: GridBinding,
    #[serde(rename = "library.detail.default")]
    detail: DetailBinding,
}

#[derive(Deserialize)]
struct HomeBinding {
    locale: String,
    focused_appid: u32,
    hero_appid: u32,
    carousel_appids: Vec<u32>,
    #[serde(default)]
    news_banner_path: Option<String>,
}

impl HomeBinding {
    fn uses_captured_positions(&self) -> bool {
        self.focused_appid == CAPTURED_HOME_APPIDS[0]
            && self.carousel_appids.as_slice() == CAPTURED_HOME_APPIDS.as_slice()
    }
}

#[derive(Deserialize)]
struct GridBinding {
    locale: String,
    grid_appids: [u32; LIBRARY_COUNT],
}

#[derive(Deserialize)]
struct DetailBinding {
    locale: String,
    appid: u32,
    // Optional independent, approved same-view Activity capture identity.
    #[serde(default)]
    activity_capture_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoundDetail {
    ArtworkOnly,
    InstalledActivity,
}

impl DetailBinding {
    fn presentation(&self) -> BoundDetail {
        // Schema-1 library.detail.default's recorded dsh44 zh-CN state:
        // TUNIC, installed Play focused, Activity selected. Other bound
        // AppIDs do not inherit that captured state.
        match (self.locale.as_str(), self.appid) {
            ("zh-CN", 553420) => BoundDetail::InstalledActivity,
            _ => BoundDetail::ArtworkOnly,
        }
    }
}

// These records are fixture data, never an inferred count or screenshot crop.
// Existing real UI and this offline adapter use the same Activity painter.
const DETAIL_FRIEND_LIMIT: usize = 12;
const DETAIL_FRIEND_NAME_BYTES: usize = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetailActivitySource {
    schema_version: u32,
    source: String,
    credentials_included: bool,
    approved_projection: bool,
    capture_id: String,
    scene: String,
    locale: String,
    appid: u32,
    tab: String,
    focus: String,
    viewport: [u32; 2],
    friends: Vec<DetailFriendSource>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetailFriendSource {
    name: String,
    in_game_now: bool,
    avatar: Option<String>,
}

fn activity_capture_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        && id.bytes().any(|c| c != b'0')
}

impl DetailActivitySource {
    fn read(bytes: &[u8], binding: &DetailBinding) -> Result<Self, Box<dyn Error>> {
        let state: Self = serde_json::from_slice(bytes)?;
        if binding.presentation() != BoundDetail::InstalledActivity
            || binding.activity_capture_id.as_deref() != Some(state.capture_id.as_str())
            || !activity_capture_id(&state.capture_id)
            || state.schema_version != 1 || state.credentials_included || !state.approved_projection
            || state.source != "independent_same_view_activity"
            || state.scene != "library.detail.default" || state.locale != binding.locale
            || state.appid != binding.appid || state.tab != "activity" || state.focus != "play"
            || state.viewport != [1920, 1080] || state.friends.len() > DETAIL_FRIEND_LIMIT
        {
            return Err("Detail Activity source does not match the approved captured view".into());
        }
        for (index, friend) in state.friends.iter().enumerate() {
            if friend.name.trim().is_empty() || friend.name.len() > DETAIL_FRIEND_NAME_BYTES
                || friend.name.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            {
                return Err("invalid Detail Activity display label".into());
            }
            if let Some(path) = &friend.avatar {
                let stem = format!("assets/detail-activity/{}/avatar-{index}", state.capture_id);
                if path != &format!("{stem}.png") && path != &format!("{stem}.jpg") {
                    return Err("Detail Activity avatar is not bound to the same captured row".into());
                }
            }
        }
        Ok(state)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DetailFriendCapture {
    name: [u8; DETAIL_FRIEND_NAME_BYTES],
    name_len: usize,
    pub(crate) in_game_now: bool,
    pub(crate) avatar_index: Option<usize>,
}

impl DetailFriendCapture {
    pub(crate) fn name(&self) -> &str {
        // Only a validated UTF-8 source fills this bounded buffer.
        std::str::from_utf8(&self.name[..self.name_len]).expect("verified Activity display label")
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DetailActivityCapture {
    pub(crate) friends: [Option<DetailFriendCapture>; DETAIL_FRIEND_LIMIT],
}

#[derive(Clone, Copy, Default)]
pub(crate) struct FixturePresentation {
    pub(crate) home_focus: Option<usize>,
    pub(crate) home_captured_slots: Option<[Option<usize>; CAPTURED_HOME_COUNT]>,
    pub(crate) home_news_banner: Option<usize>,
    pub(crate) home_glow: Option<usize>,
    pub(crate) library_capture: Option<crate::library_capture::LibraryCapture>,
    pub(crate) tb15_projection: Option<crate::tb15_batch::Projection>,
    pub(crate) library_focus_art: Option<crate::library_capture::FocusArt>,
    pub(crate) detail: Option<BoundDetail>,
    pub(crate) detail_has_blur: bool,
    pub(crate) detail_activity: Option<DetailActivityCapture>,
}

impl BindingFile {
    fn read(bytes: &[u8]) -> Result<(SceneBindings, usize), Box<dyn Error>> {
        let binding: Self = serde_json::from_slice(bytes)?;
        let mut scenes = binding.scenes;
        if binding.schema_version != 1
            || scenes.home.locale != "zh-CN"
            || scenes.grid.locale != scenes.home.locale
            || scenes.detail.locale != scenes.home.locale
        {
            return Err("unsupported or mixed golden scene locale/schema".into());
        }
        // The original dsh44 binding listed only the staged six covers.
        // Recover its omitted captured slot only for that exact state/order.
        if scenes.home.focused_appid == CAPTURED_HOME_APPIDS[0]
            && scenes.home.carousel_appids.as_slice() == LEGACY_CAPTURED_HOME_APPIDS.as_slice()
        {
            scenes.home.carousel_appids = CAPTURED_HOME_APPIDS.to_vec();
        }
        if scenes.home.carousel_appids.len() != COVER_COUNT && !scenes.home.uses_captured_positions() {
            return Err("golden Home carousel does not match a supported capture order".into());
        }
        let distinct = |ids: &[u32]| {
            !ids.contains(&0) && ids.iter().collect::<BTreeSet<_>>().len() == ids.len()
        };
        if !distinct(&scenes.home.carousel_appids)
            || !distinct(&scenes.grid.grid_appids)
            || scenes.detail.appid == 0
            || scenes.home.hero_appid != scenes.home.focused_appid
        {
            return Err("golden scene has duplicate games or inconsistent focus/Hero".into());
        }
        if let Some(path) = scenes.home.news_banner_path.as_deref()
            && (!scenes.home.uses_captured_positions() || path != CAPTURED_HOME_NEWS)
        {
            return Err("news art must be the exact captured Home source and state".into());
        }
        let focused = scenes
            .home
            .carousel_appids
            .iter()
            .position(|&appid| appid == scenes.home.focused_appid)
            .ok_or("golden Home focus is not in its carousel")?;
        Ok((scenes, focused))
    }
}

#[derive(Deserialize)]
struct Game {
    appid: u32,
    assets: BTreeMap<String, String>,
}

fn home_has_header_2x(game: &Game) -> bool {
    game.assets.contains_key("header_2x") || game.assets.contains_key("header_2x_zh")
}

fn game_art_path<'a>(game: &'a Game, slot: &str) -> Result<&'a str, Box<dyn Error>> {
    let local = format!("{slot}_zh");
    let path = game
        .assets
        .get(&local)
        .or_else(|| game.assets.get(slot))
        .ok_or("required fixture art slot is missing")?;
    // Do not allow a slot to redirect to an arbitrary manifested resource.
    let base = format!("assets/librarycache/{}/", game.appid);
    let filename = path
        .strip_prefix(&base)
        .ok_or("fixture game art belongs to another game")?;
    let name = filename.rsplit_once('.').map(|(name, _)| name);
    if slot == "hero" && name.is_some_and(|name| name.starts_with("hero_blur")) {
        return Err("clear Hero cannot use the blur slot".into());
    }
    if ![Some(slot), Some(local.as_str())].contains(&name)
        && !name.is_some_and(|name| {
            name.starts_with(&format!("{slot}_")) && !name.contains('/')
        })
    {
        return Err("fixture asset does not match the requested slot".into());
    }
    Ok(path)
}

fn captured_hushwood(
    game: Option<&Game>,
    load: impl FnOnce(&Game, &str) -> Result<FixtureTexture, Box<dyn Error>>,
) -> Result<Option<FixtureTexture>, Box<dyn Error>> {
    let Some(game) = game else {
        return Ok(None);
    };
    if game.appid != HUSHWOOD_APPID {
        return Err("captured Hushwood cover belongs to another game".into());
    }
    if !game.assets.contains_key("capsule_zh") && !game.assets.contains_key("capsule") {
        return Ok(None);
    }
    let art = load(game, "capsule")?;
    if art.size() != [300, 450] {
        return Err("captured Hushwood cover requires the 300x450 portrait slot".into());
    }
    Ok(Some(art))
}

fn bound_home_header(
    game: &Game,
    mut load: impl FnMut(&Game, &str) -> Result<FixtureTexture, Box<dyn Error>>,
    entries: &BTreeMap<&str, &Entry>,
) -> Result<(FixtureTexture, bool), Box<dyn Error>> {
    // The same focused AppID's expanded card uses a 920x430 header in the
    // capture. This is not the normal 1920x620 Home backdrop (Hero).
    let exact_2x = home_has_header_2x(game);
    let art = load(game, if exact_2x { "header_2x" } else { "header" })?;
    if !exact_2x || art.size() == [920, 430] {
        return Ok((art, false));
    }
    if art.size() != [460, 215] {
        return Err("bound Home header_2x has unexpected dimensions".into());
    }
    // A fake 2x alias may be accepted only when the manifested file has the
    // same AppID, byte count and SHA-256 as the standard Header. Comparing
    // decoded pixels alone is not byte identity and is not sufficient.
    let declared_path = game_art_path(game, "header_2x")?;
    let standard_path = game_art_path(game, "header")?;
    let declared = entries
        .get(declared_path)
        .filter(|entry| entry.kind == "game_art")
        .ok_or("declared Home header_2x is not a manifested game art resource")?;
    let standard_entry = entries
        .get(standard_path)
        .filter(|entry| entry.kind == "game_art")
        .ok_or("same-AppID standard Header is not a manifested game art resource")?;
    if declared.sha256 != standard_entry.sha256 || declared.bytes != standard_entry.bytes {
        return Err("bound Home header_2x is not a byte-identical same-AppID standard Header duplicate".into());
    }
    let standard = load(game, "header")?;
    if standard.size() != [460, 215] {
        return Err("same-AppID standard Header used by fallback is not 460x215".into());
    }
    eprintln!(
        "Home AppID {}: true 920x430 header_2x unavailable; 460x215 alias is a same-AppID standard Header sha256 duplicate (1x diagnostic fallback, not true 2x)",
        game.appid
    );
    Ok((standard, true))
}

// A separate publisher hero_blur is optional, never a derivation from hero.
fn detail_blur_path(game: &Game) -> Result<Option<&str>, Box<dyn Error>> {
    let Some(path) = game.assets.get("hero_blur_zh").or_else(|| game.assets.get("hero_blur")) else {
        return Ok(None);
    };
    let file = path.strip_prefix(&format!("assets/librarycache/{}/", game.appid))
        .ok_or("Detail blur belongs to another game")?;
    let stem = file.rsplit_once('.').map(|(stem, _)| stem);
    if !matches!(stem, Some("hero_blur" | "hero_blur_zh")) {
        return Err("Detail blur must use its own artwork slot".into());
    }
    Ok(Some(path))
}

fn verified_detail_blur(
    game: &Game,
    entries: &BTreeMap<&str, &Entry>,
    get: impl FnOnce(&str, usize) -> Result<Vec<u8>, Box<dyn Error>>,
) -> Result<Option<FixtureTexture>, Box<dyn Error>> {
    let Some(path) = detail_blur_path(game)? else {
        return Ok(None);
    };
    let sharp = entries.get(game_art_path(game, "hero")?)
        .filter(|e| e.kind == "game_art").ok_or("Detail Hero is not manifested")?;
    let blur = entries.get(path)
        .filter(|e| e.kind == "game_art").ok_or("Detail blur is not manifested")?;
    // Different names / texture handles do not prove different content.
    if blur.sha256 == sharp.sha256 {
        return Err("Detail blur duplicates the sharp Hero bytes".into());
    }
    let art = FixtureTexture::from_art(&get(path, DETAIL_BLUR_MAX_BYTES)?, path)?;
    let [w, h] = art.size();
    if !detail_blur_dimensions_allowed(w as u32, h as u32) {
        return Err("Detail blur exceeds live landscape dimensions".into());
    }
    Ok(Some(art))
}

#[derive(Deserialize)]
struct Entry {
    path: String,
    bytes: usize,
    sha256: String,
    kind: String,
}

pub(crate) struct FixtureFonts {
    pub(crate) regular: Arc<FontData>,
    pub(crate) bold: Option<Arc<FontData>>,
}

pub struct FixtureSet {
    pub(crate) art: Vec<FixtureTexture>,
    pub(crate) fonts: FixtureFonts,
    pub(crate) presentation: FixturePresentation,
    pub(crate) missing_sources: Vec<String>,
}

impl FixtureSet {
    /// Missing captured assets are diagnostics, never replacement textures.
    pub fn missing_sources(&self) -> &[String] {
        &self.missing_sources
    }

    /// Read selected resources from the sanitized local QA manifest. Source locations,
    /// game titles, account metadata and anything not selected below are never used.
    pub fn read(root: &Path) -> Result<Self, Box<dyn Error>> {
        Self::read_pinned(root, None)
    }

    pub(crate) fn read_pinned(root: &Path, sha: Option<&str>) -> Result<Self, Box<dyn Error>> {
        let root = fs::canonicalize(root)?;
        if !root.is_dir() {
            return Err("fixture root must be a directory".into());
        }
        let bytes = read_limited(&root, "fixture.json", 1024 * 1024)?;
        if sha.is_some_and(|want| format!("{:x}", Sha256::digest(&bytes)) != want) {
            return Err("TB1.5 fixture manifest SHA-256 changed".into());
        }
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        if manifest.schema_version != 1
            || manifest.credentials_included
            || manifest.files.len() > 4096
            || manifest.games.len() > 512
        {
            return Err("unsupported or unsanitized fixture manifest".into());
        }
        let mut entries = BTreeMap::new();
        for entry in &manifest.files {
            if !safe_relative(&entry.path) || entries.insert(entry.path.as_str(), entry).is_some() {
                return Err("invalid or duplicate fixture manifest path".into());
            }
        }
        let get = |path: &str, kind: &str, max: usize| -> Result<Vec<u8>, Box<dyn Error>> {
            let entry = entries
                .get(path)
                .filter(|entry| entry.kind == kind)
                .ok_or("selected resource is not declared with the expected kind")?;
            let bytes = read_limited(&root, path, max.min(entry.bytes))?;
            if bytes.len() != entry.bytes || format!("{:x}", Sha256::digest(&bytes)) != entry.sha256
            {
                return Err("fixture resource changed or failed SHA-256 verification".into());
            }
            Ok(bytes)
        };
        let mut art = Vec::new();
        let game_art = |game: &Game, slot: &str| -> Result<FixtureTexture, Box<dyn Error>> {
            let path = game_art_path(game, slot)?;
            let bytes = get(path, "game_art", MAX_FILE)?;
            FixtureTexture::from_art(&bytes, path)
        };
        // The capture binding is metadata, never an image source. Ignore any
        // golden_png value; only the digest-checked fixture manifest resolves art.
        let bindings = manifest
            .golden_scene_bindings
            .as_ref()
            .map(|name| BindingFile::read(&read_limited(&root, name, 64 * 1024)?))
            .transpose()?;
        let mut games_by_id = BTreeMap::new();
        for game in &manifest.games {
            if game.appid == 0 || games_by_id.insert(game.appid, game).is_some() {
                return Err("invalid or duplicate fixture game ID".into());
            }
        }
        let game = |appid: u32| {
            games_by_id
                .get(&appid)
                .copied()
                .ok_or_else(|| format!("golden scene requires unstaged AppID {appid}"))
        };
        let home = match &bindings {
            Some((scenes, _)) => scenes
                .home
                .carousel_appids
                .iter()
                // Keep the existing six texture indices stable. The seventh
                // captured cover is loaded separately only when verified.
                .filter(|&&id| !(scenes.home.uses_captured_positions() && id == HUSHWOOD_APPID))
                .map(|&id| game(id))
                .collect::<Result<Vec<_>, _>>()?,
            None => manifest
                .games
                .get(..COVER_COUNT)
                .ok_or("need six fixture games")?
                .iter()
                .collect(),
        };
        for g in &home {
            art.push(game_art(g, "capsule")?);
        }
        let avatar = manifest
            .files
            .iter()
            .find(|entry| entry.kind == "avatar" && entry.path.starts_with("assets/avatars/"))
            .ok_or("fixture avatar is missing")?;
        art.push(FixtureTexture::from_art(
            &get(&avatar.path, "avatar", MAX_FILE)?,
            &avatar.path,
        )?);
        // Hero and logo are both from the bound Detail game, independently
        // of the selected Home game and the order of the manifest inventory.
        let detail = match &bindings {
            Some((scenes, _)) => game(scenes.detail.appid)?,
            None => home[0],
        };
        art.push(game_art(detail, "hero")?);
        art.push(game_art(detail, "logo")?);
        if bindings.is_none() && manifest.library_grid_state.is_some() {
            return Err("Library capture state requires a scene binding".into());
        }
        let mut presentation = FixturePresentation::default();
        let mut missing_sources = Vec::new();
        let mut detail_activity_source = None;
        if bindings.is_none() && manifest.detail_activity_state.is_some() {
            return Err("Detail Activity source requires a captured scene binding".into());
        }
        if let Some((scenes, focused)) = &bindings {
            presentation.home_focus = Some(*focused);
            presentation.detail = Some(scenes.detail.presentation());
            match (&manifest.detail_activity_state, &scenes.detail.activity_capture_id) {
                (Some(path), Some(capture_id)) => {
                    if !activity_capture_id(capture_id)
                        || path != &format!("assets/detail-activity/{capture_id}/state.json")
                    {
                        return Err("Detail Activity source path is not bound to the capture identity".into());
                    }
                    detail_activity_source = Some(DetailActivitySource::read(
                        &get(path, "detail_activity_state", 16 * 1024)?, &scenes.detail,
                    )?);
                    missing_sources.push("library.detail.default: independent same-view Activity friends staged; other activity, playtime, family-library and compatibility state not staged; true footer composition unverified".into());
                }
                (None, None) => {
                    if presentation.detail == Some(BoundDetail::InstalledActivity) {
                        missing_sources.push("library.detail.default: independent same-view Activity/friends, playtime, family-library and compatibility state not staged; lower content and true footer composition unverified".into());
                    }
                }
                _ => return Err("Detail Activity requires both independent capture identity and manifested data".into()),
            }
            if crate::library_capture::matches_grid(&scenes.grid.locale, &scenes.grid.grid_appids) {
                let state = match manifest.library_grid_state.as_deref() {
                    Some(path) => crate::library_capture::LibraryCapture::read(
                        &get(path, "library_grid_state", 16 * 1024)?,
                    )?,
                    None => crate::library_capture::LibraryCapture::captured(),
                };
                missing_sources.extend(state.missing_sources().map(str::to_owned));
                presentation.library_capture = Some(state);
            } else if manifest.library_grid_state.is_some() {
                return Err("Library capture state does not match bound grid".into());
            }
            art.push(game_art(game(scenes.home.hero_appid)?, "hero")?);
            for &id in &scenes.grid.grid_appids {
                art.push(game_art(game(id)?, "capsule")?);
            }
            let focused_game = home[*focused];
            let (header, used_standard_fallback) =
                bound_home_header(focused_game, game_art, &entries)?;
            art.push(header);
            if !home_has_header_2x(focused_game) {
                missing_sources.push(format!(
                    "home.topbar.default AppID {}: header_2x (920x430); same-AppID standard header used",
                    focused_game.appid
                ));
            } else if used_standard_fallback {
                missing_sources.push(format!(
                    "home.topbar.default AppID {}: true header_2x (920x430) unavailable; 460x215 same-AppID standard Header sha256 duplicate used as 1x diagnostic fallback (not true 2x)",
                    focused_game.appid
                ));
            }
            if let Some(blur) = verified_detail_blur(detail, &entries, |path, max| {
                get(path, "game_art", max)
            })? {
                art.push(blur);
                presentation.detail_has_blur = true;
            } else if presentation.detail == Some(BoundDetail::InstalledActivity) {
                missing_sources.push(format!(
                    "library.detail.default AppID {}: hero_blur; no substitute image",
                    detail.appid
                ));
            }
            if scenes.home.uses_captured_positions() {
                let hushwood_game = games_by_id.get(&HUSHWOOD_APPID).copied();
                let index = captured_hushwood(hushwood_game, game_art)?.map(|texture| {
                    let index = art.len();
                    art.push(texture);
                    index
                });
                if index.is_none() {
                    missing_sources.push(
                        "home.topbar.default AppID 4842880: capsule (300x450); captured slot 4 blank".into()
                    );
                }
                presentation.home_captured_slots = Some(captured_home_slots(index));
                // The measured CSS glow references the standard Header, not
                // the dense focus image. Filter only this verified same-game
                // source and append texture indices after the shared slots.
                if let Ok(glow_source) = game_art(focused_game, "header") {
                    if let Some(glow) = crate::home_scene_paint::header_glow(
                        glow_source.0.size, &glow_source.0.pixels,
                    ) {
                        presentation.home_glow = Some(art.len());
                        art.push(FixtureTexture(TexturePixels { size: glow.size, pixels: glow.pixels }));
                    }
                }
                if presentation.home_glow.is_none() {
                    missing_sources.push("home.topbar.default: verified standard Header glow source unavailable".into());
                }
                if let Some(path) = scenes.home.news_banner_path.as_deref() {
                    let bytes = get(path, "home_news_banner", MAX_FILE)?;
                    let banner = FixtureTexture::from_art(&bytes, path)?;
                    if banner.size() != [1882, 616] {
                        return Err("captured Home news banner dimensions changed".into());
                    }
                    presentation.home_news_banner = Some(art.len());
                    art.push(banner);
                } else {
                    missing_sources.push("home.topbar.default: recorded news banner source not staged; footer backdrop remains incomplete".into());
                }
            }
        }

        if presentation.library_capture.is_some() {
            // The exact capture grid pins TUNIC as its focus. Derive the
            // material from that same verified capsule, after fixed slots,
            // never from a screenshot, another title, or runtime state.
            if let Some((capsule, glow)) = crate::library_capture::focus_surfaces(&art[LIBRARY_FIRST_INDEX]) {
                let capsule_index = art.len();
                art.extend([capsule, glow]);
                presentation.library_focus_art = Some(crate::library_capture::FocusArt {
                    capsule: capsule_index, glow: capsule_index + 1,
                });
            }
        }

        // After the fixed art slots (including optional blur/library/Home
        // artwork), append only the explicitly supplied, digest-checked avatars.
        if let Some(source) = detail_activity_source {
            let mut friends = [None; DETAIL_FRIEND_LIMIT];
            for (index, row) in source.friends.into_iter().enumerate() {
                let avatar_index = if let Some(path) = row.avatar {
                    let avatar = FixtureTexture::from_art(
                        &get(&path, "detail_activity_avatar", 2 * 1024 * 1024)?, &path,
                    )?;
                    let [w, h] = avatar.size();
                    if w == 0 || h == 0 || w > 512 || h > 512 {
                        return Err("Detail Activity avatar exceeds captured row art bounds".into());
                    }
                    let index = art.len();
                    art.push(avatar);
                    Some(index)
                } else { None };
                let mut name = [0; DETAIL_FRIEND_NAME_BYTES];
                let name_len = row.name.len();
                name[..name_len].copy_from_slice(row.name.as_bytes());
                friends[index] = Some(DetailFriendCapture { name, name_len, in_game_now: row.in_game_now, avatar_index });
            }
            presentation.detail_activity = Some(DetailActivityCapture { friends });
        }

        let (font_path, index) = if entries.contains_key("fonts/NotoSansCJK-Regular.ttc") {
            ("fonts/NotoSansCJK-Regular.ttc", 2) // Simplified Chinese face in the fixture collection.
        } else {
            ("fonts/DroidSansFallbackFull.ttf", 0)
        };
        let read_font = |path, face| -> Result<Arc<FontData>, Box<dyn Error>> {
            let bytes = get(path, "font", MAX_FONT)?;
            let parsed = skrifa::FontRef::from_index(&bytes, face)?;
            use skrifa::MetadataProvider as _;
            let charmap = parsed.charmap();
            let labels = crate::scene::LOCALIZED_KEYS
                .iter()
                .copied()
                .chain(crate::scene::settings_capture::label_keys())
                .map(|key| i18n::tr_for_language(i18n::Lang::SimplifiedChinese, key));
            if labels
                .chain(crate::scene::CJK_TITLES)
                .flat_map(str::chars)
                .filter(|ch| !ch.is_ascii())
                .any(|ch| charmap.map(ch).is_none())
            {
                return Err("fixture font face lacks configured Chinese UI glyphs".into());
            }
            let mut font = FontData::from_owned(bytes);
            font.index = face;
            Ok(Arc::new(font))
        };
        let bold_path = "fonts/NotoSansCJK-Bold.ttc";
        let fonts = FixtureFonts {
            regular: read_font(font_path, index)?,
            bold: entries
                .contains_key(bold_path)
                .then(|| read_font(bold_path, 2))
                .transpose()?,
        };
        Ok(Self {
            art,
            fonts,
            presentation,
            missing_sources,
        })

    }
}

/// Only exact same-AppID capsule bytes from a separately pinned scene archive.
pub(crate) fn read_pinned_capsule(root: &Path, appid: u32, slot: &str, name: &str, size: usize, sha: &str)
    -> Result<FixtureTexture, Box<dyn Error>>
{
    if appid == 0 || !matches!(slot, "capsule" | "capsule_zh")
        || name != format!("assets/librarycache/{appid}/{slot}.jpg") || size == 0 || sha.len() != 64 {
        return Err("invalid TB1.5 capsule identity".into());
    }
    let bytes = read_limited(root, name, MAX_FILE.min(size))?;
    if bytes.len() != size || format!("{:x}", Sha256::digest(&bytes)) != sha {
        return Err("TB1.5 capsule byte count or SHA-256 changed".into());
    }
    let art = FixtureTexture::from_art(&bytes, name)?;
    let [w, h] = art.size();
    if w >= h { return Err("TB1.5 capsule is not portrait art".into()); }
    Ok(art)
}

fn safe_relative(name: &str) -> bool {
    name.split('/').all(|piece| {
        !piece.is_empty()
            && piece != "."
            && piece != ".."
            && !piece.ends_with('.')
            && piece
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    })
}

fn read_limited(root: &Path, name: &str, limit: usize) -> Result<Vec<u8>, Box<dyn Error>> {
    if !safe_relative(name) {
        return Err("invalid fixture resource path".into());
    }
    let resolved: PathBuf = fs::canonicalize(root.join(name))?;
    if !resolved.starts_with(root) {
        return Err("fixture resource resolves outside the fixture root".into());
    }
    let file = File::open(resolved)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err("fixture resource is not a bounded regular file".into());
    }
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("fixture resource exceeds size limit".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_png(width: u32, height: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        bytes
    }

    fn example_binding() -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "scenes": {
                "home.topbar.default": {
                    "locale": "zh-CN",
                    "focused_appid": 22,
                    "hero_appid": 22,
                    "carousel_appids": [11,22,33,44,55,66],
                },
                "library.grid.default": {
                    "locale": "zh-CN",
                    "grid_appids": [33,11,22,44,55,66,77,88,99,111,222,333],
                },
                "library.detail.default": {
                    "locale": "zh-CN",
                    "appid": 33,
                    // Reference paths are never resolved as fixture artwork.
                    "golden_png": "unopened-reference.png",
                },
            }
        })
    }

    #[test]
    fn home_news_banner_can_only_bind_exact_captured_state_and_path() {
        let mut wrong = example_binding();
        wrong["scenes"]["home.topbar.default"]["news_banner_path"] =
            serde_json::json!(CAPTURED_HOME_NEWS);
        assert!(BindingFile::read(&serde_json::to_vec(&wrong).unwrap()).is_err());
        let scene = &mut wrong["scenes"]["home.topbar.default"];
        scene["focused_appid"] = serde_json::json!(CAPTURED_HOME_APPIDS[0]);
        scene["hero_appid"] = serde_json::json!(CAPTURED_HOME_APPIDS[0]);
        scene["carousel_appids"] = serde_json::json!(CAPTURED_HOME_APPIDS);
        assert!(BindingFile::read(&serde_json::to_vec(&wrong).unwrap()).is_ok());
        wrong["scenes"]["home.topbar.default"]["news_banner_path"] =
            serde_json::json!("assets/home/other.png");
        assert!(BindingFile::read(&serde_json::to_vec(&wrong).unwrap()).is_err());
    }

    #[test]
    fn bound_home_header_selects_only_declared_same_game_shape() {
        let mut game = Game { appid: 70300, assets: BTreeMap::new() };
        let no_entries: BTreeMap<&str, &Entry> = BTreeMap::new();
        assert!(bound_home_header(&game, |g, slot| {
            assert_eq!((g.appid, slot), (70300, "header"));
            Ok(FixtureTexture::synthetic())
        }, &no_entries).is_ok());
        game.assets.insert("header_2x".into(), "assets/librarycache/70300/header_2x.jpg".into());
        assert!(bound_home_header(&game, |g, slot| {
            assert_eq!((g.appid, slot), (70300, "header_2x"));
            Ok(FixtureTexture::synthetic())
        }, &no_entries).is_err());
        let bytes = make_png(920, 430, png::ColorType::Rgb, &[14, 20, 27].repeat(920 * 430));
        let (texture, used_fallback) = bound_home_header(&game, |_, slot| {
            assert_eq!(slot, "header_2x");
            FixtureTexture::from_png(&bytes)
        }, &no_entries).unwrap();
        assert_eq!(texture.size(), [920, 430]);
        assert!(!used_fallback);
    }

    fn header_entry(path: &str, bytes: usize, sha256: &str) -> Entry {
        Entry {
            path: path.to_owned(),
            bytes,
            sha256: sha256.to_owned(),
            kind: "game_art".to_owned(),
        }
    }

    #[test]
    fn bound_home_header_falls_back_only_for_sha256_identical_460x215_standard_alias() {
        let standard_path = "assets/librarycache/70300/header.jpg";
        let alias_path = "assets/librarycache/70300/header_2x.jpg";
        let mut game = Game { appid: 70300, assets: BTreeMap::new() };
        game.assets.insert("header".into(), standard_path.into());
        game.assets.insert("header_2x".into(), alias_path.into());
        let png = make_png(460, 215, png::ColorType::Rgb, &[14, 20, 27].repeat(460 * 215));
        let sha = format!("{:x}", Sha256::digest(&png));
        let standard = header_entry(standard_path, png.len(), &sha);
        let alias = header_entry(alias_path, png.len(), &sha);
        let entries = BTreeMap::from([(standard_path, &standard), (alias_path, &alias)]);

        let mut calls = Vec::new();
        let (texture, used_fallback) = bound_home_header(&game, |g, slot| {
            assert_eq!(g.appid, 70300);
            calls.push(slot.to_owned());
            FixtureTexture::from_png(&png)
        }, &entries).unwrap();
        assert!(used_fallback);
        assert_eq!(calls, vec!["header_2x".to_owned(), "header".to_owned()]);
        assert_eq!(texture.size(), [460, 215]);

        // Equal decoded pixels are insufficient: a different manifest digest
        // must reject the alias and must not silently continue to standard.
        let different = header_entry(alias_path, png.len(), &"0".repeat(64));
        let mismatched = BTreeMap::from([(standard_path, &standard), (alias_path, &different)]);
        let err = bound_home_header(&game, |_, slot| {
            assert_eq!(slot, "header_2x", "digest mismatch must not fall through");
            FixtureTexture::from_png(&png)
        }, &mismatched).err().unwrap();
        assert!(err.to_string().contains("not a byte-identical"));

        // The standard Header must also decode to the verified 460x215 shape.
        let wrong_size = make_png(460, 214, png::ColorType::Rgb, &[14, 20, 27].repeat(460 * 214));
        let err = bound_home_header(&game, |_, slot| {
            FixtureTexture::from_png(if slot == "header_2x" { &png } else { &wrong_size })
        }, &entries).err().unwrap();
        assert!(err.to_string().contains("not 460x215"));

        let mut wrong_app = game;
        wrong_app.assets.insert("header_2x".into(), "assets/librarycache/553420/header_2x.jpg".into());
        let err = bound_home_header(&wrong_app, |_, slot| {
            assert_eq!(slot, "header_2x");
            FixtureTexture::from_png(&png)
        }, &mismatched).err().unwrap();
        assert!(err.to_string().contains("another game"));

        let missing_standard = Game {
            appid: 70300,
            assets: BTreeMap::from([("header_2x".into(), alias_path.into())]),
        };
        let err = bound_home_header(&missing_standard, |_, _| {
            FixtureTexture::from_png(&png)
        }, &BTreeMap::new()).err().unwrap();
        assert!(err.to_string().contains("required fixture art slot is missing"));
    }

    #[test]
    fn scene_binding_preserves_distinct_order_and_focus() {
        let (scenes, focus) =
            BindingFile::read(&serde_json::to_vec(&example_binding()).unwrap()).unwrap();
        assert_eq!(focus, 1);
        assert_eq!(scenes.home.carousel_appids, [11, 22, 33, 44, 55, 66]);
        assert_eq!(scenes.home.hero_appid, 22);
        assert_eq!(
            scenes.grid.grid_appids,
            [33, 11, 22, 44, 55, 66, 77, 88, 99, 111, 222, 333]
        );
        assert_eq!(scenes.detail.appid, 33);
    }

    #[test]
    fn captured_home_order_restores_only_the_known_omission() {
        let mut value = example_binding();
        let home = &mut value["scenes"]["home.topbar.default"];
        home["focused_appid"] = 70300.into();
        home["hero_appid"] = 70300.into();
        home["carousel_appids"] = serde_json::json!(LEGACY_CAPTURED_HOME_APPIDS);
        let parse = |value: &serde_json::Value| BindingFile::read(&serde_json::to_vec(value).unwrap());
        let (scenes, focus) = parse(&value).unwrap();
        assert!(scenes.home.uses_captured_positions());
        assert_eq!(scenes.home.carousel_appids.as_slice(), CAPTURED_HOME_APPIDS.as_slice());
        assert_eq!(focus, 0);
        assert_eq!(captured_home_slots(None), [Some(0), Some(1), Some(2), None, Some(3), Some(4), Some(5)]);
        assert_eq!(captured_home_slots(Some(24))[3], Some(24));

        let home = &mut value["scenes"]["home.topbar.default"];
        home["carousel_appids"] = serde_json::json!(CAPTURED_HOME_APPIDS);
        assert!(parse(&value).unwrap().0.home.uses_captured_positions());
        value["scenes"]["home.topbar.default"]["carousel_appids"] =
            serde_json::json!([70300, 553420, HUSHWOOD_APPID, 3405340, 210970, 460950, 736260]);
        assert!(parse(&value).is_err());

        let mut generic = example_binding();
        let home = &mut generic["scenes"]["home.topbar.default"];
        home["focused_appid"] = 11.into();
        home["hero_appid"] = 11.into();
        assert!(!parse(&generic).unwrap().0.home.uses_captured_positions());
    }

    #[test]
    fn captured_hushwood_does_not_substitute_or_suppress_invalid_art() {
        let mut game = Game { appid: HUSHWOOD_APPID, assets: BTreeMap::new() };
        let no_load = |_: &Game, _: &str| -> Result<FixtureTexture, Box<dyn Error>> {
            panic!("must not resolve absent/wrong-game art")
        };
        assert!(captured_hushwood(None, no_load).unwrap().is_none());
        assert!(captured_hushwood(Some(&game), no_load).unwrap().is_none());
        game.assets.insert("capsule".into(), "assets/librarycache/4842880/capsule.jpg".into());
        assert!(captured_hushwood(Some(&game), |_, _| Ok(FixtureTexture::synthetic())).is_err());
        let bytes = make_png(300, 450, png::ColorType::Rgb, &[14, 20, 27].repeat(300 * 450));
        assert!(captured_hushwood(Some(&game), |g, slot| {
            assert_eq!((g.appid, slot), (HUSHWOOD_APPID, "capsule"));
            FixtureTexture::from_png(&bytes)
        }).unwrap().is_some());
        game.appid = 210970;
        assert!(captured_hushwood(Some(&game), no_load).is_err());
    }

    #[test]
    fn scene_binding_fails_closed_on_missing_focus_mixed_locale_or_duplicate_app() {
        let encode = |value: &serde_json::Value| serde_json::to_vec(value).unwrap();
        let mut mismatched = example_binding();
        mismatched["scenes"]["home.topbar.default"]["hero_appid"] = 33.into();
        assert!(BindingFile::read(&encode(&mismatched)).is_err());
        let mut missing = example_binding();
        missing["scenes"]["home.topbar.default"]["focused_appid"] = 77.into();
        missing["scenes"]["home.topbar.default"]["hero_appid"] = 77.into();
        assert!(BindingFile::read(&encode(&missing)).is_err());
        let mut mixed = example_binding();
        mixed["scenes"]["library.detail.default"]["locale"] = "en-US".into();
        assert!(BindingFile::read(&encode(&mixed)).is_err());
        let mut duplicate = example_binding();
        duplicate["scenes"]["library.grid.default"]["grid_appids"][0] = 11.into();
        assert!(BindingFile::read(&encode(&duplicate)).is_err());
    }

    #[test]
    fn bound_detail_keeps_unknown_game_in_artwork_only_mode() {
        let detail = |appid| DetailBinding { locale: "zh-CN".into(), appid, activity_capture_id: None };
        assert_eq!(detail(553420).presentation(), BoundDetail::InstalledActivity);
        assert_eq!(detail(33).presentation(), BoundDetail::ArtworkOnly);
        let other_locale = DetailBinding { locale: "en-US".into(), appid: 553420, activity_capture_id: None };
        assert_eq!(other_locale.presentation(), BoundDetail::ArtworkOnly);
    }

    #[test]
    fn detail_activity_admits_only_independent_exact_view_and_explicit_rows() {
        let capture = "a".repeat(64);
        let binding = DetailBinding { locale: "zh-CN".into(), appid: 553420,
            activity_capture_id: Some(capture.clone()) };
        let sample = serde_json::json!({
            "schema_version": 1, "source": "independent_same_view_activity",
            "credentials_included": false, "approved_projection": true,
            "capture_id": capture, "scene": "library.detail.default",
            "locale": "zh-CN", "appid": 553420, "tab": "activity", "focus": "play",
            "viewport": [1920,1080], "friends": []
        });
        let read = |state: &serde_json::Value| DetailActivitySource::read(
            &serde_json::to_vec(state).unwrap(), &binding);
        assert!(read(&sample).unwrap().friends.is_empty(), "verified empty never invents rows");
        // Unit marker only, never exported to a visual comparison fixture.
        let mut supplied = sample.clone();
        supplied["friends"] = serde_json::json!([{"name":"unit_marker","in_game_now":true,
            "avatar":format!("assets/detail-activity/{}/avatar-0.png", capture)}]);
        assert_eq!(read(&supplied).unwrap().friends.len(), 1);
        for (field, bad) in [
            ("appid", serde_json::json!(33)),
            ("locale", serde_json::json!("en-US")),
            ("tab", serde_json::json!("community")),
            ("focus", serde_json::json!("gear")),
            ("capture_id", serde_json::json!("b".repeat(64))),
            ("source", serde_json::json!("golden_ocr")),
            ("approved_projection", serde_json::json!(false)),
            ("credentials_included", serde_json::json!(true)),
            ("viewport", serde_json::json!([1280,720])),
        ] {
            let mut changed = sample.clone();
            changed[field] = bad;
            assert!(read(&changed).is_err(), "reject mismatching {field}");
        }
        let mut changed = supplied.clone();
        changed["friends"][0]["avatar"] = serde_json::json!("assets/avatars/generic.png");
        assert!(read(&changed).is_err());
        let mut changed = supplied.clone();
        changed["friends"][0]["name"] = serde_json::json!(" ");
        assert!(read(&changed).is_err());
        let mut changed = supplied.clone();
        changed["friends"][0]["account_id"] = serde_json::json!("forbidden");
        assert!(read(&changed).is_err());
        let mut changed = supplied;
        let rows = vec![changed["friends"][0].clone(); DETAIL_FRIEND_LIMIT+1];
        changed["friends"] = serde_json::json!(rows);
        assert!(read(&changed).is_err());
    }

    #[test]
    fn detail_blur_cannot_alias_clear_hero_a_golden_or_another_game() {
        let mut game = Game { appid: 553420, assets: BTreeMap::new() };
        assert_eq!(detail_blur_path(&game).unwrap(), None);
        let genuine = "assets/librarycache/553420/hero_blur.jpg";
        game.assets.insert("hero_blur".into(), genuine.into());
        assert_eq!(detail_blur_path(&game).unwrap(), Some(genuine));
        for other in [
            "assets/librarycache/553420/hero.jpg",
            "assets/librarycache/553420/folder/hero_blur.jpg",
            "assets/librarycache/33/hero_blur.jpg",
            "library.detail.default.png",
        ] {
            game.assets.insert("hero_blur".into(), other.into());
            assert!(detail_blur_path(&game).is_err(), "{other}");
        }
    }

    #[test]
    fn detail_blur_rejects_renamed_sharp_bytes_and_large_or_portrait_rasters() {
        let hero = "assets/librarycache/553420/hero.jpg";
        let blur = "assets/librarycache/553420/hero_blur.jpg";
        let game = Game {
            appid: 553420,
            assets: BTreeMap::from([("hero".into(), hero.into()), ("hero_blur".into(), blur.into())]),
        };
        let entry = |path: &str, bytes: &[u8]| Entry {
            path: path.into(),
            bytes: bytes.len(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
            kind: "game_art".into(),
        };
        let image = |w, h, color| make_png(w, h, png::ColorType::Rgb, &vec![color; (w * h * 3) as usize]);
        let sharp_bytes = image(192, 62, 17);
        let sharp = entry(hero, &sharp_bytes);
        let check = |bytes: &[u8]| {
            let manifest = entry(blur, bytes);
            verified_detail_blur(&game, &BTreeMap::from([(hero, &sharp), (blur, &manifest)]), |path, max| {
                assert_eq!((path, max), (blur, DETAIL_BLUR_MAX_BYTES));
                assert_ne!(bytes, sharp_bytes.as_slice(), "alias must not reach decode");
                Ok(bytes.to_vec())
            })
        };
        assert!(check(&sharp_bytes).is_err());
        assert!(check(&image(1920, 620, 18)).is_err());
        assert!(check(&image(62, 192, 18)).is_err());
        assert_eq!(check(&image(192, 62, 18)).unwrap().unwrap().size(), [192, 62]);
    }

    #[test]
    fn manifest_paths_are_plain_relative_paths() {
        assert!(safe_relative(
            "assets/librarycache/123/capsule_schinese.jpg"
        ));
        for bad in [
            "",
            "../a",
            "assets/../a",
            "/root",
            "D:/local",
            "a\\b",
            "a//b",
            "a/.",
        ] {
            assert!(!safe_relative(bad), "{bad}");
        }
    }

    #[test]
    fn grayscale_alpha_logo_uses_real_coverage() {
        let bytes = make_png(4, 4, png::ColorType::GrayscaleAlpha, &[255, 64].repeat(16));
        let logo = FixtureTexture::from_art(&bytes, "cached_logo.jpg").unwrap();
        assert_eq!(logo.0.sample(egui::pos2(0.5, 0.5)), [64.0; 4]);
    }

    #[test]
    fn explicit_png_load_preserves_premultiplied_alpha_and_rejects_bad_art() {
        let png = make_png(
            4,
            4,
            png::ColorType::Rgba,
            &[255, 0, 0, 128, 30, 10, 20, 255].repeat(8),
        );
        let texture = FixtureTexture::from_png(&png).unwrap();
        assert_eq!(texture.size(), [4, 4]);
        assert_eq!(
            texture.0.sample(egui::pos2(0.0, 0.5)),
            [128.0, 0.0, 0.0, 128.0]
        );
        assert_eq!(
            texture.0.sample(egui::pos2(1.0, 0.5)),
            [30.0, 10.0, 20.0, 255.0]
        );
        assert!(FixtureTexture::from_png(b"not a PNG").is_err());
        assert!(FixtureTexture::from_png(&png[..png.len() / 2]).is_err());
        let too_wide = make_png(
            MAX_EDGE + 1,
            1,
            png::ColorType::Rgb,
            &vec![0; (MAX_EDGE as usize + 1) * 3],
        );
        assert!(FixtureTexture::from_png(&too_wide).is_err());
    }
}
