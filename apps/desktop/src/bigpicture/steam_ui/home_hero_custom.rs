//! A bounded, owner-scoped lookup. Don't enumerate userdata or allow file:
//! input from the network. Off the UI thread, probe only the two fixed names
//! under the active Steam account. Cached misses also avoid per-frame I/O.
use super::gap15;
use egui::{Context, Id};
use std::{
    collections::VecDeque,
    fs,
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_SOURCE: u64 = 8 * 1024 * 1024;
const CACHE_ENTRIES: usize = 3; // active, inactive, hidden next
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
type Key = (std::path::PathBuf, u32, model::AppId);

#[derive(Clone)]
struct Sample {
    image: egui::ColorImage,
    delay: u32,
}
struct Clip {
    samples: Vec<Sample>,
    total: u64,
}
impl Clip {
    fn at(&self, seconds: f64) -> usize {
        let cycle = (seconds.max(0.0) * 1000.0) as u64 % self.total.max(1);
        let mut end = 0u64;
        self.samples
            .iter()
            .position(|f| {
                end += u64::from(f.delay);
                cycle < end
            })
            .unwrap_or(0)
    }
}

struct Asset {
    uri: String,
    clip: Clip,
    gpu: Option<(usize, egui::TextureHandle)>,
}
enum State {
    Loading,
    Ready(Option<Asset>),
}
struct Entry {
    key: Key,
    stamp: Instant,
    playback: bool,
    state: Arc<Mutex<State>>,
}
#[derive(Default)]
struct Cache(VecDeque<Entry>);

/// Release the compressed/decompressed artwork and GPU handles when the stage disappears.
pub(super) fn clear(ctx: &Context) {
    ctx.data_mut(|d| d.remove::<Arc<Mutex<Cache>>>(Id::unique("steam-home-owner-hero-cache")));
}

pub(super) fn frame(
    ctx: &Context,
    art: Option<gap15::PortraitArt<'_>>,
    app: model::AppId,
    elapsed: f64,
    animate: bool,
) -> Result<Option<(String, egui::TextureHandle)>, ()> {
    let Some((root, rt, uid)) = art.filter(|(r, _, u)| r.is_absolute() && *u != 0 && app != 0)
    else {
        return Ok(None);
    };
    let id = Id::unique("steam-home-owner-hero-cache");
    let cache = ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(id, || Arc::new(Mutex::new(Cache::default())))
            .clone()
    });
    let key = (root.to_owned(), uid, app);
    let mut c = cache.lock().map_err(|_| ())?;
    let mut previous = None;
    let mut state = None;
    if let Some(pos) = c.0.iter().position(|e| e.key == key) {
        let entry = c.0.remove(pos).ok_or(())?;
        let valid = entry.stamp.elapsed() < Duration::from_secs(180);
        // Upgrade a static probe on the first visible frame only when it
        // actually found custom art. Cache misses remain valid.
        let needs_upgrade = animate
            && !entry.playback
            && entry
                .state
                .lock()
                .ok()
                .is_some_and(|s| matches!(&*s, State::Ready(Some(_))));
        if valid && !needs_upgrade {
            state = Some(entry.state.clone());
            c.0.push_back(entry);
        } else {
            previous = Some(entry);
        }
    }
    let state = if let Some(state) = state {
        state
    } else {
        let Ok(permit) = WORKERS.try_acquire() else {
            if let Some(previous) = previous {
                c.0.push_back(previous);
            }
            return Err(());
        };
        let entry = previous
            .map(|e| e.state)
            .unwrap_or_else(|| Arc::new(Mutex::new(State::Loading)));
        if c.0.len() >= CACHE_ENTRIES {
            c.0.pop_front();
        }
        c.0.push_back(Entry {
            key: key.clone(),
            stamp: Instant::now(),
            playback: animate,
            state: entry.clone(),
        });
        let weak = Arc::downgrade(&entry);
        let ctx = ctx.clone();
        rt.spawn_blocking(move || {
            if weak.strong_count() != 0 {
                let found = read(&key.0, key.1, key.2, animate);
                if let Some(cell) = weak.upgrade()
                    && let Ok(mut slot) = cell.lock()
                {
                    *slot = State::Ready(found);
                }
            }
            // A later focus may have been throttled while both workers were
            // busy. One completion wake after returning the permit is enough.
            drop(permit);
            ctx.request_repaint();
        });
        entry
    };
    drop(c);
    let mut slot = state.lock().map_err(|_| ())?;
    let State::Ready(result) = &mut *slot else {
        return Err(());
    };
    let Some(asset) = result else { return Ok(None) };
    let idx = if animate { asset.clip.at(elapsed) } else { 0 };
    if !asset.gpu.as_ref().is_some_and(|(last, _)| *last == idx) {
        let image = asset.clip.samples.get(idx).ok_or(())?.image.clone();
        if let Some((last, handle)) = &mut asset.gpu {
            handle.set(image, egui::TextureOptions::LINEAR);
            *last = idx;
        } else {
            asset.gpu = Some((
                idx,
                ctx.load_texture(&asset.uri, image, egui::TextureOptions::LINEAR),
            ));
        }
    }
    Ok(Some((
        asset.uri.clone(),
        asset.gpu.as_ref().ok_or(())?.1.clone(),
    )))
}

fn plain_dir(p: &Path) -> bool {
    p.symlink_metadata()
        .ok()
        .is_some_and(|m| m.is_dir() && !local::is_symlink_or_reparse(&m))
}
fn read(root: &Path, uid: u32, app: u32, animated: bool) -> Option<Asset> {
    if app == 0 || uid == 0 || !root.is_absolute() || !plain_dir(root) {
        return None;
    }
    let mut grid = root.to_owned();
    for c in ["userdata", &uid.to_string(), "config", "grid"] {
        grid.push(c);
        if !plain_dir(&grid) {
            return None;
        }
    }
    for ext in ["png", "webp"] {
        let path = grid.join(format!("{app}_hero.{ext}"));
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if !meta.is_file() || local::is_symlink_or_reparse(&meta) || meta.len() > MAX_SOURCE {
            continue;
        }
        let mut o = fs::OpenOptions::new();
        o.read(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            o.custom_flags(0x0020_0000);
        }
        let Ok(file) = o.open(&path) else { continue };
        if !file.metadata().ok().is_some_and(|m| {
            m.is_file() && !local::is_symlink_or_reparse(&m) && m.len() <= MAX_SOURCE
        }) {
            continue;
        }
        let mut bytes = Vec::new();
        if file.take(MAX_SOURCE + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > MAX_SOURCE
        {
            continue;
        }
        if let Some(clip) = decode(&bytes, animated) {
            let uri = reqwest::Url::from_file_path(&path).ok()?.to_string();
            return Some(Asset {
                uri,
                clip,
                gpu: None,
            });
        }
    }
    None
}

// Use image's existing APNG/WebP animation decoders and keep one decoder
// alive for the entire stream. No per-frame reopen/redecode and no collection
// of raw full-size frames. Bound compressed input, canvas, intermediate
// allocation, total decoded pixels and retained pixels independently.
const KEEP_BYTES: usize = 16 * 1024 * 1024;
const FRAME_LIMIT: usize = 240;
const PIXEL_WORK_LIMIT: u64 = 320_000_000;
fn decode(bytes: &[u8], play: bool) -> Option<Clip> {
    use image::{AnimationDecoder, ImageDecoder};
    use std::io::Cursor;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(2160);
    limits.max_alloc = Some(64 << 20);
    if bytes.len() as u64 > MAX_SOURCE {
        return None;
    }
    let input = Cursor::new(bytes);
    let render_static = |image: image::DynamicImage| {
        let (w, h) = (image.width(), image.height());
        if w <= h || h == 0 {
            return None;
        }
        let image = image.thumbnail(1920, 1080).into_rgba8();
        let rgba = egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            image.as_raw(),
        );
        Some(Clip {
            samples: vec![Sample {
                image: rgba,
                delay: 1000,
            }],
            total: 1000,
        })
    };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let decoder = image::codecs::png::PngDecoder::with_limits(input, limits).ok()?;
        let (w, h) = decoder.dimensions();
        if w <= h || h == 0 {
            return None;
        }
        if !decoder.is_apng().ok()? {
            return render_static(image::DynamicImage::from_decoder(decoder).ok()?);
        }
        let n = png_count(bytes)?;
        return collect(decoder.apng().ok()?.into_frames(), w, h, n, play);
    }
    if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return None;
    }
    let (n, bound) = webp_layout(bytes)?;
    let mut decoder = image::codecs::webp::WebPDecoder::new(input).ok()?;
    decoder.set_limits(limits.clone()).ok()?;
    let (w, h) = decoder.dimensions();
    if w <= h || h == 0 || !bound.is_none_or(|(fw, fh)| fw <= w && fh <= h) {
        return None;
    }
    limits.reserve(u64::from(w) * u64::from(h) * 16).ok()?;
    if n == 0 {
        render_static(image::DynamicImage::from_decoder(decoder).ok()?)
    } else {
        collect(decoder.into_frames(), w, h, n, play)
    }
}
fn png_count(mut s: &[u8]) -> Option<usize> {
    s = s.get(8..)?;
    while s.len() >= 12 {
        let n = u32::from_be_bytes(s.get(..4)?.try_into().ok()?) as usize;
        let tag = s.get(4..8)?;
        if tag == b"acTL" && n == 8 {
            return Some(u32::from_be_bytes(s.get(8..12)?.try_into().ok()?) as usize);
        }
        if tag == b"IDAT" {
            return None;
        }
        s = s.get(n.checked_add(12)?..)?;
    }
    None
}
fn webp_chunk(s: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let n = u32::from_le_bytes(s.get(4..8)?.try_into().ok()?) as usize;
    let (payload, rest) = s.get(8..)?.split_at_checked(n)?;
    Some((s.get(..4)?, payload, rest.get(n % 2..)?))
}
// The WebP backend allocates VP8 planes using the embedded VP8 extent;
// validate each frame against its ANMF extent before entering that backend.
fn webp_layout(bytes: &[u8]) -> Option<(usize, Option<(u32, u32)>)> {
    let mut s = bytes.get(12..)?;
    let (mut count, mut largest) = (0usize, None);
    while !s.is_empty() {
        let (tag, payload, next) = webp_chunk(s)?;
        s = next;
        if tag != b"ANMF" {
            continue;
        }
        let u24 = |offset: usize| -> Option<u32> {
            let v = payload.get(offset..offset + 3)?;
            Some(u32::from_le_bytes([v[0], v[1], v[2], 0]) + 1)
        };
        let (w, h) = (u24(6)?, u24(9)?);
        let mut frame = payload.get(16..)?;
        let (first, _, rest) = webp_chunk(frame)?;
        if first == b"ALPH" {
            frame = rest;
        }
        let (kind, data, _) = webp_chunk(frame)?;
        let actual = match kind {
            b"VP8 " => {
                let v = data.get(6..10)?;
                (
                    u32::from(u16::from_le_bytes([v[0], v[1]]) & 0x3fff),
                    u32::from(u16::from_le_bytes([v[2], v[3]]) & 0x3fff),
                )
            }
            b"VP8L" if data.first() == Some(&0x2f) => {
                let bits = u32::from_le_bytes(data.get(1..5)?.try_into().ok()?);
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            _ => return None,
        };
        if actual != (w, h) {
            return None;
        }
        let (pw, ph) = largest.unwrap_or((0, 0));
        largest = Some((w.max(pw), h.max(ph)));
        count = count.checked_add(1)?;
    }
    Some((count, largest))
}
fn collect(frames: image::Frames<'_>, w: u32, h: u32, declared: usize, play: bool) -> Option<Clip> {
    let pixels = u64::from(w) * u64::from(h);
    let full = play
        && (2..=FRAME_LIMIT).contains(&declared)
        && pixels.saturating_mul(declared as u64) <= PIXEL_WORK_LIMIT;
    let n = if full { declared } else { 1 };
    let budget = (KEEP_BYTES / (4 * n)) as f64;
    let k = ((budget / pixels as f64).sqrt())
        .min(1600.0 / f64::from(w))
        .min(1.0);
    let dims = (
        (f64::from(w) * k).floor().max(1.0) as u32,
        (f64::from(h) * k).floor().max(1.0) as u32,
    );
    let mut samples = Vec::with_capacity(n);
    let mut total = 0u64;
    for frame in frames.take(n) {
        let frame = frame.ok()?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay = (num / den.max(1)).clamp(1, 60_000);
        let img = frame.into_buffer();
        if img.dimensions() != (w, h) {
            return None;
        }
        let img = if img.dimensions() == dims {
            img
        } else {
            image::imageops::resize(&img, dims.0, dims.1, image::imageops::FilterType::Triangle)
        };
        samples.push(Sample {
            delay,
            image: egui::ColorImage::from_rgba_unmultiplied(
                [dims.0 as usize, dims.1 as usize],
                img.as_raw(),
            ),
        });
        total += u64::from(delay);
    }
    (samples.len() == n && n != 0).then_some(Clip { samples, total })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Synthetic, solid red and blue pixels. No Steam/user media.
    const APNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 2, 8, 6,
        0, 0, 0, 127, 168, 125, 99, 0, 0, 0, 8, 97, 99, 84, 76, 0, 0, 0, 2, 0, 0, 0, 0, 243, 141,
        147, 112, 0, 0, 0, 26, 102, 99, 84, 76, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 2, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 1, 0, 10, 0, 0, 117, 136, 215, 19, 0, 0, 0, 18, 73, 68, 65, 84, 120, 156, 99,
        248, 207, 192, 240, 31, 25, 51, 160, 11, 0, 0, 15, 33, 15, 241, 4, 55, 198, 159, 0, 0, 0,
        26, 102, 99, 84, 76, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0,
        10, 0, 0, 238, 251, 61, 199, 0, 0, 0, 21, 102, 100, 65, 84, 0, 0, 0, 2, 120, 156, 99, 96,
        96, 248, 255, 31, 21, 163, 9, 0, 0, 255, 34, 15, 241, 163, 163, 141, 66, 0, 0, 0, 0, 73,
        69, 78, 68, 174, 66, 96, 130,
    ];
    const WEBP: &[u8] = &[
        82, 73, 70, 70, 132, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 88, 10, 0, 0, 0, 2, 0, 0, 0, 7,
        0, 0, 3, 0, 0, 65, 78, 73, 77, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 65, 78, 77, 70, 40, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 7, 0, 0, 3, 0, 0, 100, 0, 0, 2, 86, 80, 56, 76, 15, 0, 0, 0, 47, 7, 192,
        0, 0, 7, 16, 253, 143, 254, 7, 34, 162, 255, 1, 0, 65, 78, 77, 70, 40, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 7, 0, 0, 3, 0, 0, 100, 0, 0, 0, 86, 80, 56, 76, 15, 0, 0, 0, 47, 7, 192, 0, 0, 7, 16,
        209, 255, 254, 7, 34, 162, 255, 1, 0,
    ];
    #[test]
    fn w112_hero_actual_apng_webp_frames_and_static_policy() {
        for b in [APNG, WEBP] {
            let clip = decode(b, true).expect("bounded two-frame custom Hero");
            assert_eq!((clip.samples.len(), clip.total), (2, 200));
            assert_eq!(clip.at(0.0), 0);
            assert_eq!(clip.at(0.15), 1);
            assert_eq!(clip.at(0.2), 0);
            assert!(clip.samples[0].image.pixels[0].r() > 225);
            assert!(clip.samples[1].image.pixels[0].b() > 225);
            let poster = decode(b, false).expect("static poster");
            assert_eq!(poster.samples.len(), 1);
            assert_eq!(poster.at(8.0), 0);
        }
    }
    #[test]
    fn w112_hero_custom_resolves_the_exact_owner_and_app_only() {
        let tmp = tempfile::tempdir().unwrap();
        let grid = tmp.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        std::fs::write(grid.join("42_hero.png"), APNG).unwrap();
        let asset = read(tmp.path(), 7, 42, true).unwrap();
        assert!(asset.uri.ends_with("/7/config/grid/42_hero.png"));
        assert_eq!(asset.clip.samples.len(), 2);
        assert!(read(tmp.path(), 8, 42, true).is_none());
        assert!(read(tmp.path(), 7, 43, true).is_none());
        assert!(read(tmp.path(), 0, 42, true).is_none());
    }
}
