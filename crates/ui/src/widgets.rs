//! Reusable widgets. Everything takes the [`Theme`] explicitly so plugins,
//! extensions and built-in pages all look the same.

use crate::{Theme, WidgetStyle};
use crate::theme::{bold, medium, semibold};
use std::borrow::Cow;
use std::sync::{Mutex, MutexGuard};
#[cfg(test)]
use std::sync::atomic::Ordering;
use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Rect, Response, RichText, Sense,
    Stroke, StrokeKind, Ui, Vec2, load::{Bytes, BytesPoll, LoadError, TextureLoadResult, TexturePoll}, pos2, vec2,
};

#[inline]
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Clamp a progress/blend fraction to `0.0..=1.0`, mapping `NaN`/non-finite to `0.0`.
#[inline]
fn finite_fraction(value: f32) -> f32 {
    if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 }
}

/// Clamp a UI dimension to `>= 0.0`, mapping `NaN`/`Inf` to `0.0`.
#[inline]
fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

// ---------- focus ----------

/// Give a text field keyboard focus on the frame it appears (when `want`),
/// and not again while it stays on screen.
///
/// Never call `request_focus` on every frame, or until the field reports
/// focus: each call makes egui-winit recreate the X11 input context, winit
/// answers with IME events it handles in a loop, eframe repaints from inside
/// that loop, and the field asks again. winit then never reads X events again,
/// so on X11 the window ignores input and the window manager's ping ("not
/// responding").
pub fn autofocus(r: &Response, want: bool) {
    let key = r.id.with("autofocus-seen");
    let pass = r.ctx.cumulative_pass_nr();
    let last = r.ctx.data_mut(|d| {
        let last = d.get_temp::<u64>(key);
        d.insert_temp(key, pass);
        last
    });
    // Shown on the previous pass too: it has been on screen, leave focus alone.
    let shown_before = last.is_some_and(|l| l + 1 >= pass);
    if want && !shown_before {
        r.request_focus();
    }
}

// ---------- text ----------

pub fn text(s: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(s).size(size).color(color)
}
pub fn text_medium(s: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(s).size(size).color(color).family(medium())
}
pub fn text_semibold(s: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(s).size(size).color(color).family(semibold())
}
pub fn text_bold(s: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(s).size(size).color(color).family(bold())
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn font_medium(size: f32) -> FontId {
    FontId::new(size, medium())
}
pub fn font_semibold(size: f32) -> FontId {
    FontId::new(size, semibold())
}
pub fn font_bold(size: f32) -> FontId {
    FontId::new(size, bold())
}

/// Blend premultiplied color channels, preserving translucent endpoints.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = finite_fraction(t);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

// ---------- painting ----------

/// Four-corner gradient fill (no rounding).
pub fn gradient(painter: &egui::Painter, rect: Rect, a: Color32, b: Color32, horizontal: bool) {
    let mut mesh = egui::Mesh::default();
    let (c0, c1, c2, c3) = if horizontal { (a, b, b, a) } else { (a, a, b, b) };
    mesh.colored_vertex(rect.left_top(), c0);
    mesh.colored_vertex(rect.right_top(), c1);
    mesh.colored_vertex(rect.right_bottom(), c2);
    mesh.colored_vertex(rect.left_bottom(), c3);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}

/// Fade `rect` from transparent (top) to `color` (bottom), starting at `from` (0..1).
pub fn fade_down(ui: &Ui, rect: Rect, color: Color32, from: f32) {
    let from = finite_fraction(from);
    let top = rect.top() + rect.height() * from;
    let r = Rect::from_min_max(pos2(rect.left(), top), rect.max);
    gradient(&ui.painter_at(rect), r, Color32::TRANSPARENT, color, false);
}

/// Fade from `color` (left) to transparent at `to` (0..1).
pub fn fade_right(ui: &Ui, rect: Rect, color: Color32, to: f32) {
    let to = finite_fraction(to);
    let r = Rect::from_min_max(rect.min, pos2(rect.left() + rect.width() * to, rect.bottom()));
    gradient(&ui.painter_at(rect), r, color, Color32::TRANSPARENT, true);
}

/// A 256-step alpha ramp (opaque white -> transparent) along x or y,
/// made once per context. Clamped at the edges, so uv outside 0..1 holds
/// the end values.
fn ramp(ctx: &egui::Context, vertical: bool) -> egui::TextureId {
    let id = egui::Id::unique(("ui-fade-ramp", vertical));
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return tex.id();
    }
    let pixels: Vec<Color32> = (0..256u32).map(|i| { let a = (255 - i) as u8; Color32::from_rgba_premultiplied(a, a, a, a) }).collect();
    let size = if vertical { [1, 256] } else { [256, 1] };
    let tex = ctx.load_texture("fade-ramp", egui::ColorImage::new(size, pixels), egui::TextureOptions::LINEAR);
    let tid = tex.id();
    ctx.data_mut(|d| d.insert_temp(id, tex));
    tid
}

/// [`fade_right`] that keeps `rect`'s rounded corners.
pub fn fade_right_rounded(ui: &Ui, rect: Rect, color: Color32, to: f32, radius: CornerRadius) {
    // u = 0 at the left edge, 1 at `to`; beyond that the ramp stays clear.
    let to = finite_fraction(to).max(0.01);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0 / to, 1.0));
    let shape = egui::epaint::RectShape::filled(rect, radius, color).with_texture(ramp(ui.ctx(), false), uv);
    ui.painter().add(shape);
}

/// [`fade_down`] that keeps `rect`'s rounded corners.
pub fn fade_down_rounded(ui: &Ui, rect: Rect, color: Color32, from: f32, radius: CornerRadius) {
    // The ramp runs opaque -> clear, so it is read bottom-up: v = 0 at the
    // bottom edge, 1 at `from`, clear above.
    let span = (1.0 - finite_fraction(from)).max(0.01);
    let uv = Rect::from_min_max(pos2(0.0, 1.0 / span), pos2(1.0, 0.0));
    let shape = egui::epaint::RectShape::filled(rect, radius, color).with_texture(ramp(ui.ctx(), true), uv);
    ui.painter().add(shape);
}

/// How a remote image is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageState {
    Loading,
    Ready,
    /// Failed for good (after a few retries), e.g. the image doesn't exist.
    Missing,
}

/// Resolution state of a cover artwork lookup across a fallback URL chain.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CoverStatus {
    /// A decoded texture is ready and painted (or retained from a resident cover).
    Ready,
    /// At least one candidate URL (or upstream local lookup) is still pending/loading.
    Loading,
    /// All candidate URLs have permanently failed (e.g. HTTP 4xx, unsupported, or retries exhausted).
    Missing,
}

/// Pixel sizes still pictures are decoded at (the app's sized image
/// loader): a few steps, so a picture drawn at slightly different sizes
/// shares one texture.
const STEPS: [u32; 11] = [64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536, 2048];
const SIZED: &str = "#sir-fit=";
pub const BLUR_BOTTOM_SUFFIX: &str = ",blur-bottom";
/// A sized picture blurred all over (a "frosted glass" backdrop).
pub const BLUR_SUFFIX: &str = ",blur";

fn step(px: f32) -> Option<u32> {
    STEPS.iter().copied().find(|s| *s as f32 >= px.ceil())
}

// Only the registered local-art capability may enter this loader; never
// interpret an arbitrary file URI as a local path.
fn sized_source(url: &str) -> bool {
    if url.contains('#') { return false; }
    if url.starts_with("https://") || url.starts_with("http://") { return true; }
    url.strip_prefix("file:///aurora-local-art/")
        .and_then(|leaf| leaf.rsplit_once('.'))
        .is_some_and(|(token, ext)| token.len() == 32
            && token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && matches!(ext, "jpg" | "jpeg" | "png" | "webp"))
}

/// `url` with the size it's drawn at (`px`, in pixels), so the picture is
/// decoded at that size instead of in full: `<url>#sir-fit=<cover|contain>,<w>x<h>`.
/// Animations, unknown formats and very large draws keep the plain URL.
pub fn sized_url(url: &str, px: Vec2, cover: bool) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url).as_bytes();
    let still = [b".jpg".as_slice(), b".jpeg", b".png", b".webp"].iter().any(|extension| {
        path.len() >= extension.len() && path[path.len() - extension.len()..].eq_ignore_ascii_case(extension)
    });
    match (still, step(px.x), step(px.y)) {
        (true, Some(w), Some(h)) if sized_source(url) => format!("{url}{SIZED}{},{w}x{h}", if cover { "cover" } else { "contain" }),
        _ => url.to_string(),
    }
}

/// The parts of a [`sized_url`]: (plain URL, cover, width, height).
pub const USE_ORIGINAL_IMAGE: &str = "load the original image for animation";

pub fn parse_sized(uri: &str) -> Option<(&str, bool, u32, u32)> {
    let (url, spec) = uri.split_once(SIZED)?;
    let (mode, size) = spec.split_once(',')?;
    let (w, h) = size.split_once('x')?;
    let (w, h) = (w.parse().ok()?, h.parse().ok()?);
    (sized_source(url) && matches!(mode, "cover" | "contain") && STEPS.contains(&w) && STEPS.contains(&h))
        .then_some((url, mode == "cover", w, h))
}

#[cfg(test)]
mod sized_uri_boundary_tests {
    use super::*;
    #[test]
    fn sized_source_is_http_or_one_registered_opaque_leaf() {
        let good = "file:///aurora-local-art/1234567890abcdef1234567890abcdef.png";
        let sized = sized_url(good, vec2(129.0, 65.0), false);
        assert_eq!(parse_sized(&sized), Some((good, false, 192, 96)));
        for raw in ["file:///tmp/a.png", "file://server/share/a.png",
            "file:///aurora-local-art/../../a.png",
            "file:///aurora-local-art/1234567890abcdef1234567890abcdef.png?path=1",
            "http-fake://evil/a.png"] {
            assert_eq!(sized_url(raw, vec2(64.0, 64.0), false), raw);
            assert!(parse_sized(&format!("{raw}#sir-fit=cover,64x64")).is_none());
        }
        assert!(parse_sized(&format!("{good}#sir-fit=other,64x64")).is_none());
        assert!(parse_sized(&format!("{good}#sir-fit=cover,0x4294967295")).is_none());
    }
}

/// Plain URLs known missing for good, and ones asked for (see [`image_state`]).
static SEEN: std::sync::Mutex<Option<std::collections::HashMap<String, ImageState>>> = std::sync::Mutex::new(None);

fn note_state(url: &str, state: ImageState) {
    let mut guard = lock_unpoisoned(&SEEN);
    let map = guard.get_or_insert_with(Default::default);
    if map.get(url) != Some(&state) {
        if map.len() >= IMAGE_HISTORY_LIMIT && !map.contains_key(url) {
            map.clear();
        }
        map.insert(url.to_string(), state);
    }
}

/// Per-context retry history for the actual texture request URI (including
/// its decode bucket), not the plain artwork URL shared by other card sizes.
type ImageRetryHistory = std::collections::HashMap<String, (u32, f64)>;

fn image_retry_history_id() -> egui::Id {
    egui::Id::unique("ui-image-retry-history")
}
const RETRIES: u32 = 3;
const IMAGE_HISTORY_LIMIT: usize = 4096;

/// Load an image, retrying failed downloads a few times with a pause.
/// Steam's image servers sometimes drop a connection when many images load
/// at once; without this a dropped one would stay blank.
fn load(ui: &Ui, url: &str, size: Vec2, cover: bool) -> (ImageState, Option<egui::load::SizedTexture>) {
    let (state, texture) = load_sized(ui, url, size, cover);
    if !url.is_empty() {
        note_state(url, state);
    }
    (state, texture)
}

fn load_sized(ui: &Ui, url: &str, size: Vec2, cover: bool) -> (ImageState, Option<egui::load::SizedTexture>) {
    if url.is_empty() {
        return (ImageState::Missing, None);
    }
    let uri = sized_url(url, size * ui.ctx().pixels_per_point(), cover);
    let (state, texture, _) = load_uri_with_source(ui, url, &uri, size);
    (state, texture)
}

// The source is the URI which owns the texture after an animation falls
// back to its original image (the animation family, not an individual
// egui frame suffix). Retention must expire with that URI.
fn load_uri_with_source<'a>(
    ui: &Ui, url: &'a str, uri: &'a str, size: Vec2,
) -> (ImageState, Option<egui::load::SizedTexture>, &'a str) {
    let result = if uri == url {
        egui::Image::new(url).load_for_size(ui.ctx(), size)
    } else {
        // The sized decoder must see its URI intact, including for WebP.
        ui.ctx().try_load_texture(uri, egui::TextureOptions::LINEAR, egui::load::SizeHint::default())
    };
    let (result, source) = match result {
        Err(egui::load::LoadError::Loading(reason)) if reason == USE_ORIGINAL_IMAGE && uri != url => {
            (egui::Image::new(url).load_for_size(ui.ctx(), size), url)
        }
        other => (other, uri),
    };
    let (state, texture) = match result {
        Ok(TexturePoll::Ready { texture }) => {
            // A successful decode closes this failure episode. A later
            // transient miss (cache pressure, another focus transition) gets
            // its own bounded retry budget instead of flashing Missing.
            ui.data_mut(|d| {
                d.get_temp_mut_or_default::<ImageRetryHistory>(image_retry_history_id()).remove(source);
            });
            (ImageState::Ready, Some(texture))
        },
        Ok(TexturePoll::Pending { .. }) => (ImageState::Loading, None),
        // Permanent failures: HTTP 4xx, cache-only misses, offline preview blocks,
        // or contexts/schemes with no supporting image loader will never succeed on retry.
        Err(egui::load::LoadError::Loading(e))
            if e.starts_with("HTTP 4")
                || e == "Artwork not in local cache"
                || e == "Remote images unavailable in offline preview" =>
        {
            (ImageState::Missing, None)
        }
        Err(
            egui::load::LoadError::NoImageLoaders
            | egui::load::LoadError::NotSupported
            | egui::load::LoadError::FormatNotSupported { .. }
            | egui::load::LoadError::NoMatchingBytesLoader
            | egui::load::LoadError::NoMatchingImageLoader { .. }
            | egui::load::LoadError::NoMatchingTextureLoader,
        ) => (ImageState::Missing, None),
        Err(egui::load::LoadError::Loading(_)) => {
            let now = ui.input(|i| i.time);
            let (exhausted, retry) = ui.data_mut(|d| {
                let map = d.get_temp_mut_or_default::<ImageRetryHistory>(image_retry_history_id());
                if map.len() >= IMAGE_HISTORY_LIMIT && !map.contains_key(source) {
                    map.clear();
                }
                let entry = map.entry(source.to_owned()).or_insert((0, now));
                if entry.0 >= RETRIES {
                    return (true, false);
                }
                // Wait 2 s, 4 s, 6 s between attempts.
                let retry = now - entry.1 > 2.0 * (entry.0 + 1) as f64;
                if retry {
                    entry.0 += 1;
                    entry.1 = now;
                }
                (false, retry)
            });
            if exhausted {
                (ImageState::Missing, None)
            } else {
                // Forgetting may call other loaders and context data users;
                // never do it while holding the retry history's context lock.
                if retry {
                    ui.ctx().forget_image(url);
                    if uri != url {
                        ui.ctx().forget_image(uri);
                    }
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                (ImageState::Loading, None)
            }
        }
    };
    (state, texture, source)
}

/// Whether an image loaded, is loading, or is missing. For a picture drawn
/// before, what that draw found (no extra texture at another size).
pub fn image_state(ui: &Ui, url: &str) -> ImageState {
    if let Some(state) = lock_unpoisoned(&SEEN).as_ref().and_then(|m| m.get(url).copied()) {
        return state;
    }
    load(ui, url, Vec2::splat(64.0), false).0
}

/// Draw a remote image covering `rect` (center-cropped). True only when ready.
pub fn paint_cover(ui: &Ui, rect: Rect, url: &str, radius: CornerRadius) -> bool {
    paint_cover_state(ui, rect, url, radius) == ImageState::Ready
}

/// Draw a center-cropped cover and return the state from that same load.
/// Loading is distinct from permanent Missing (including an empty URL);
/// callers can choose their placeholder without a second image lookup.
pub fn paint_cover_state(ui: &Ui, rect: Rect, url: &str, radius: CornerRadius) -> ImageState {
    let (state, texture) = load(ui, url, rect.size(), true);
    if let Some(texture) = texture {
        paint_cover_texture(ui, rect, texture, radius);
    }
    state
}

fn cover_texture_uv(rect: Rect, tex: Vec2) -> Option<Rect> {
    if !rect.is_positive() || !rect.width().is_finite() || !rect.height().is_finite()
        || !tex.x.is_finite() || !tex.y.is_finite() || tex.x <= 0.0 || tex.y <= 0.0
    {
        return None;
    }
    let (ta, ra) = (tex.x / tex.y, rect.width() / rect.height());
    let uv = if ta > ra {
        let w = ra / ta;
        Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0))
    } else {
        let h = ta / ra;
        Rect::from_min_max(pos2(0.0, (1.0 - h) / 2.0), pos2(1.0, (1.0 + h) / 2.0))
    };
    uv.is_positive().then_some(uv)
}

fn paint_cover_texture(ui: &Ui, rect: Rect, texture: egui::load::SizedTexture, radius: CornerRadius) {
    if let Some(uv) = cover_texture_uv(rect, texture.size) {
        egui::Image::from_texture(texture).uv(uv).corner_radius(radius).paint_at(ui, rect);
    }
}

/// Resolve the first available cover texture using an invariant `request_size`
/// for the `#sir-fit=` decode bucket (decoupled from any focus-zoom draw rect),
/// distinguishing `CoverStatus::Loading` from permanent `CoverStatus::Missing`.
pub fn cover_texture_first_with_uri(
    ui: &Ui,
    request_size: Vec2,
    urls: &[&str],
) -> (CoverStatus, Option<(egui::load::SizedTexture, String)>) {
    let ppp = ui.ctx().pixels_per_point();
    let mut local_pending = false;
    for url in urls {
        if url.is_empty() {
            continue;
        }
        let uri = sized_url(url, request_size * ppp, true);
        let (state, texture, source) = load_uri_with_source(ui, url, &uri, request_size);
        note_state(url, state);
        match (state, texture) {
            (_, Some(texture)) => {
                let hint = if source == uri { uri } else { source.to_owned() };
                return (CoverStatus::Ready, Some((texture, hint)));
            }
            (ImageState::Missing, _) => continue,
            (ImageState::Loading, _) | (ImageState::Ready, None)
                if url.starts_with("file:///aurora-local-art/") => {
                local_pending = true;
                continue;
            }
            (ImageState::Loading, _) | (ImageState::Ready, None) => {
                return (CoverStatus::Loading, None);
            }
        }
    }
    (if local_pending { CoverStatus::Loading } else { CoverStatus::Missing }, None)
}

/// Resolve the first available cover texture using an invariant `request_size`
/// for its `#sir-fit=` texture URI bucket, distinguishing `CoverStatus::Loading`
/// from permanent `CoverStatus::Missing`.
pub fn cover_texture_first_for_size(
    ui: &Ui,
    request_size: Vec2,
    urls: &[&str],
) -> (CoverStatus, Option<egui::load::SizedTexture>) {
    let (status, entry) = cover_texture_first_with_uri(ui, request_size, urls);
    (status, entry.map(|(texture, _)| texture))
}

/// Paint an already-resolved cover texture center-cropped inside `rect`.
pub fn paint_cover_texture_at(
    ui: &Ui,
    rect: Rect,
    texture: egui::load::SizedTexture,
    radius: CornerRadius,
) {
    paint_cover_texture(ui, rect, texture, radius);
}

/// Paint an already-resolved cover texture center-cropped inside `rect` with `tint`.
pub fn paint_tinted_cover_texture_at(
    ui: &Ui,
    rect: Rect,
    texture: egui::load::SizedTexture,
    radius: CornerRadius,
    tint: Color32,
) {
    if let Some(uv) = cover_texture_uv(rect, texture.size) {
        egui::Image::from_texture(texture)
            .uv(uv)
            .corner_radius(radius)
            .tint(tint)
            .paint_at(ui, rect);
    }
}

/// Only a distinctly landscape texture in a distinctly portrait capsule
/// gets banner treatment. Leave same-orientation and near-square art on
/// the existing cover path; this does not change the loaded URI or texture.
fn portrait_fallback_banner_rect(rect: Rect, tex: Vec2) -> Option<Rect> {
    if !rect.is_finite() || !rect.is_positive() || !tex.x.is_finite() || !tex.y.is_finite()
        || tex.x <= 0.0 || tex.y <= 0.0
        || rect.width() / rect.height() >= 0.95 || tex.x / tex.y <= 1.15
    {
        return None;
    }
    // Contain at the full slot width. The opposing orientations guarantee
    // positive top/bottom margins and no stretch or crop at either banner end.
    let height = rect.width() * (tex.y / tex.x);
    let cy = rect.center().y;
    let banner = Rect::from_min_max(pos2(rect.left(), cy - height * 0.5), pos2(rect.right(), cy + height * 0.5));
    (banner.is_finite() && banner.is_positive() && banner.top() > rect.top()
        && banner.bottom() < rect.bottom()).then_some(banner)
}

/// Explicit portrait-capsule treatment of an already-resolved fallback.
/// Returns false for ordinary cover art (the caller retains the old paint).
/// Each gutter and the image receive the layer's opacity once, rather than
/// fading a whole matte *under* a separately faded banner. An existing soft
/// backdrop may supply its original spread/opacity; no new blur is introduced.
pub fn paint_portrait_fallback_banner_at(
    ui: &Ui, rect: Rect, texture: egui::load::SizedTexture, radius: CornerRadius,
    tint: Color32, soften: Option<(f32, f32)>,
) -> bool {
    let Some(banner) = portrait_fallback_banner_rect(rect, texture.size) else { return false; };
    if tint.a() == 0 { return true; }
    let matte = Color32::from_rgba_unmultiplied(20, 24, 30, tint.a());
    // Round only the outside card corners; neither banner edge loses content.
    let top = Rect::from_min_max(rect.min, pos2(rect.right(), banner.top()));
    let bottom = Rect::from_min_max(pos2(rect.left(), banner.bottom()), rect.max);
    ui.painter().rect_filled(top, CornerRadius { nw: radius.nw, ne: radius.ne, sw: 0, se: 0 }, matte);
    ui.painter().rect_filled(bottom, CornerRadius { nw: 0, ne: 0, sw: radius.sw, se: radius.se }, matte);
    if let Some((spread, opacity)) = soften {
        paint_soft_cover_layer(ui, banner, texture, CornerRadius::ZERO, spread, false, opacity);
    } else {
        egui::Image::from_texture(texture)
            .uv(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)))
            .corner_radius(CornerRadius::ZERO)
            .tint(tint)
            .paint_at(ui, banner);
    }
    true
}

/// Art-tile-only variant: same existing first-available resolver and sized
/// request, but a horizontal fallback on a vertical tile remains legible.
pub fn paint_portrait_capsule_first(ui: &Ui, rect: Rect, urls: &[&str], radius: CornerRadius) -> bool {
    let Some(texture) = cover_texture_first(ui, rect, urls) else { return false; };
    if !paint_portrait_fallback_banner_at(ui, rect, texture, radius, Color32::WHITE, None) {
        paint_cover_texture(ui, rect, texture, radius);
    }
    true
}

/// The first available cover uses the same ordinary decoded texture in
/// either rendering mode. Do not start a fallback while its primary loads.
pub fn cover_texture_first(ui: &Ui, rect: Rect, urls: &[&str]) -> Option<egui::load::SizedTexture> {
    cover_texture_first_for_size(ui, rect.size(), urls).1
}


/// Paint the same cover crop and sized texture with a caller-selected tint.
/// Keeps the default painter and placeholder behavior untouched.
pub fn paint_tinted_cover_first(
    ui: &Ui, rect: Rect, urls: &[&str], radius: CornerRadius, tint: Color32,
) -> bool {
    let Some(texture) = cover_texture_first(ui, rect, urls) else { return false };
    paint_tinted_cover_texture_at(ui, rect, texture, radius, tint);
    true
}

/// Draw the first of `urls` that exists, covering `rect`. A later URL is only
/// fetched once the earlier ones failed for good, not while they're still
/// loading, so a fallback never competes with the image it stands in for.
pub fn paint_cover_first(ui: &Ui, rect: Rect, urls: &[&str], radius: CornerRadius) -> bool {
    let Some(texture) = cover_texture_first(ui, rect, urls) else { return false };
    paint_cover_texture(ui, rect, texture, radius);
    true
}

// Gaussian-like 3x3 taps. Weighted source-over uses w/sum_through_w
// so each opaque sample contributes its normalized weight, not nine
// near-transparent draws that change the backdrop's total opacity.
fn cover_frost_taps(uv: Rect, rect: Rect, spread: f32) -> Option<[(Rect, u8); 9]> {
    cover_frost_taps_at_opacity(uv, rect, spread, 1.0)
}

fn cover_frost_taps_at_opacity(
    uv: Rect, rect: Rect, spread: f32, opacity: f32,
) -> Option<[(Rect, u8); 9]> {
    if !spread.is_finite() || spread <= 0.0 || !rect.is_positive() || !uv.is_positive()
        || !(0.0..=1.0).contains(&opacity) || opacity == 0.0
        || !rect.width().is_finite() || !rect.height().is_finite()
        || !uv.width().is_finite() || !uv.height().is_finite()
    {
        return None;
    }
    let spread = spread.min(rect.width().min(rect.height()) * 0.06);
    if spread < 0.25 {
        return None;
    }
    let step = uv.size() * vec2(spread / rect.width(), spread / rect.height());
    let axis = [1_u16, 2, 1];
    let mut total = 0_u16;
    // Reuse the cover's center crop, allowing the default clamp-to-edge
    // sampler to handle UVs just beyond its texture for the outer taps.
    Some(std::array::from_fn(|i| {
        let (x, y) = (i % 3, i / 3);
        let weight = axis[x] * axis[y];
        total += weight;
        let shift = vec2((x as f32 - 1.0) * step.x, (y as f32 - 1.0) * step.y);
        let alpha = if opacity == 1.0 {
            ((255 * weight + total / 2) / total) as u8
        } else {
            // Painter attenuates EACH tap by opacity. Compensate for the
            // later taps' source-over so an opaque poster's aggregate alpha
            // is still opacity, not nine layered copies of the same dimming.
            let behind_later_taps = 16.0 - opacity * f32::from(16 - total);
            (255.0 * f32::from(weight) / behind_later_taps).round() as u8
        };
        (uv.translate(shift), alpha)
    }))
}

/// Paint an already-resolved cover texture with a bounded 3x3 softening kernel.
pub fn paint_soft_cover_texture_at(
    ui: &Ui,
    rect: Rect,
    texture: egui::load::SizedTexture,
    radius: CornerRadius,
    spread: f32,
    disabled_backdrop: bool,
) {
    paint_soft_cover_layer(ui, rect, texture, radius, spread, disabled_backdrop, 1.0);
}

/// Paint one composed layer. Use the total opacity when weighting blur taps
/// so nine samples do not multiply the intended foreground alpha.
pub fn paint_soft_cover_layer(
    ui: &Ui, rect: Rect, texture: egui::load::SizedTexture, radius: CornerRadius,
    spread: f32, disabled_backdrop: bool, opacity: f32,
) {
    if !(0.0..=1.0).contains(&opacity) || opacity == 0.0 { return; }
    let Some(uv) = cover_texture_uv(rect, texture.size) else { return };
    let taps = if disabled_backdrop {
        (!ui.is_enabled() && ui.is_visible())
            .then(|| cover_frost_taps_at_opacity(uv, rect, spread, ui.opacity() * opacity))
            .flatten()
    } else if ui.opacity() >= 0.99 && opacity == 1.0 {
        cover_frost_taps(uv, rect, spread)
    } else if ui.opacity() >= 0.99 {
        cover_frost_taps_at_opacity(uv, rect, spread, ui.opacity() * opacity)
    } else {
        None
    };
    if let Some(taps) = taps {
        for (sample, alpha) in taps {
            egui::Image::from_texture(texture.clone())
                .uv(sample)
                .corner_radius(radius)
                .tint(Color32::from_white_alpha((f32::from(alpha) * opacity).round() as u8))
                .paint_at(ui, rect);
        }
    } else {
        paint_tinted_cover_texture_at(ui, rect, texture, radius, Color32::from_white_alpha((255.0 * opacity).round() as u8));
    }
}

/// Soften an already selected cover for an occluded backdrop with a bounded
/// tap kernel. This uses the same sized URI and texture ID as normal art, and
/// neither loads blur variants nor allocates another texture.
pub fn paint_soft_cover_first(ui: &Ui, rect: Rect, urls: &[&str], radius: CornerRadius, spread: f32) -> bool {
    let Some(texture) = cover_texture_first(ui, rect, urls) else { return false };
    paint_soft_cover_texture_at(ui, rect, texture, radius, spread, false);
    true
}

/// Paint the same-sized cover as a weighted backdrop on an already-disabled Ui.
/// The caller owns input suppression. Keep the painter's existing dimming,
/// visibility and clip, without an extra image request or an offscreen texture.
pub fn paint_soft_cover_first_on_disabled_backdrop(
    ui: &Ui, rect: Rect, urls: &[&str], radius: CornerRadius, spread: f32,
) -> bool {
    let Some(texture) = cover_texture_first(ui, rect, urls) else { return false };
    paint_soft_cover_texture_at(ui, rect, texture, radius, spread, true);
    true
}

#[cfg(test)]
mod cover_frost_tests {
    use super::*;

    #[test]
    fn w52_portrait_fallback_banner_contains_both_ends_with_one_opacity_layer() {
        use egui::emath::GuiRounding;

        let slot = Rect::from_min_size(pos2(80.0, 60.0), vec2(200.0, 300.0));
        let tex = vec2(460.0, 215.0);
        let banner = portrait_fallback_banner_rect(slot, tex).unwrap();
        assert_eq!(banner.left(), slot.left());
        assert_eq!(banner.right(), slot.right());
        assert!((banner.height() - 200.0 * 215.0 / 460.0).abs() < 0.001);
        assert!((banner.center().y - slot.center().y).abs() < 0.001);
        let old = cover_texture_uv(slot, tex).unwrap();
        assert!((old.width() - (2.0 / 3.0) / (460.0 / 215.0)).abs() < 0.00001);
        assert!(old.left() > 0.34 && old.right() < 0.66);
        // No change to same-orientation and near-square cover art.
        assert!(portrait_fallback_banner_rect(slot, vec2(400.0, 600.0)).is_none());
        assert!(portrait_fallback_banner_rect(slot, vec2(200.0, 200.0)).is_none());
        assert!(portrait_fallback_banner_rect(Rect::from_min_size(slot.min, tex), tex).is_none());
        assert!(portrait_fallback_banner_rect(slot, vec2(f32::NAN, 100.0)).is_none());
        assert!(portrait_fallback_banner_rect(Rect::ZERO, tex).is_none());

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 500.0));
        // Distinct end columns make a cropped or mirrored banner observable in
        // the renderer's uploaded image, not just on a symbolic texture id.
        let mut source = egui::ColorImage::filled([460, 215], Color32::GREEN);
        for row in source.pixels.chunks_exact_mut(460) {
            row[0] = Color32::RED;
            row[459] = Color32::BLUE;
        }
        let handle = ctx.load_texture("w52-synthetic-banner-ends", source, egui::TextureOptions::NEAREST);
        let id = handle.id();
        let texture = egui::load::SizedTexture::new(id, tex);
        for alpha in [0, 64, 128, 255] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert!(paint_portrait_fallback_banner_at(ui, slot, texture,
                    CornerRadius::same(4), Color32::from_white_alpha(alpha), None));
            });
            let layers = textures.with_frame(&mut out, |frame, output| {
                output.shapes.iter().filter_map(|shape| {
                    let egui::Shape::Rect(rect) = &shape.shape else { return None };
                    let brush = rect.brush.as_ref().filter(|b| b.fill_texture_id == id)?;
                    let image = frame.image(brush.fill_texture_id).expect("painted banner must be uploaded");
                    assert_eq!(image.size, [460, 215]);
                    let pixel = |uv: egui::Pos2| {
                        let [w, h] = image.size;
                        let x = ((uv.x * w as f32) as usize).min(w - 1);
                        let y = ((uv.y * h as f32) as usize).min(h - 1);
                        image.pixels[y * w + x]
                    };
                    Some((rect.rect, brush.uv, rect.fill,
                        pixel(brush.uv.left_center()), pixel(brush.uv.right_center())))
                }).collect::<Vec<_>>()
            });
            let matte = Color32::from_rgba_unmultiplied(20, 24, 30, alpha);
            if alpha != 0 {
                let gutters = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(r) if r.fill == matte && r.brush.is_none() => Some(r.rect),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(gutters, vec![
                    Rect::from_min_max(slot.min, pos2(slot.right(), banner.top())),
                    Rect::from_min_max(pos2(slot.left(), banner.bottom()), slot.max),
                ], "only two non-overlapping matte margins, never an extra alpha layer beneath the banner");
            }
            let raster = banner.round_to_pixels(out.pixels_per_point);
            let mut layers = layers.into_iter();
            if alpha == 0 {
                assert!(layers.next().is_none(), "zero opacity emits no banner layer");
            } else {
                assert_eq!(
                    layers.next(),
                    Some((
                        raster,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::from_white_alpha(alpha),
                        Color32::RED,
                        Color32::BLUE,
                    )),
                    "sample both uploaded ends over full UVs at the exact centered banner, with one tint",
                );
                assert!(layers.next().is_none(), "no extra textured banner layer");
            }

            let meshes = ctx.tessellate(out.shapes, out.pixels_per_point);
            let vertices = meshes
                .iter()
                .filter_map(|m| match &m.primitive {
                    egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == id => {
                        Some(mesh.vertices.iter())
                    }
                    _ => None,
                })
                .flatten()
                .collect::<Vec<_>>();
            if alpha == 0 {
                assert!(vertices.is_empty());
                continue;
            }
            assert!(!vertices.is_empty());
            // Epaint maps UVs at the actual shifted feather vertices, not
            // the source rectangle corners. [0, 1] is attained at the raster
            // edges by the affine mapping, not at the transparent fringe.
            for v in &vertices {
                let expected_u = (v.pos.x - raster.left()) / raster.width();
                let expected_v = (v.pos.y - raster.top()) / raster.height();
                assert!((v.uv.x - expected_u).abs() < 0.0001);
                assert!((v.uv.y - expected_v).abs() < 0.0001);
                assert!(v.color.a() == 0 || v.color.a() == alpha);
            }
            assert_eq!(vertices.iter().map(|v| v.color.a()).max(), Some(alpha));
            let min_x = vertices
                .iter()
                .filter(|v| v.color.a() != 0)
                .map(|v| v.pos.x)
                .fold(f32::INFINITY, f32::min);
            let max_x = vertices
                .iter()
                .filter(|v| v.color.a() != 0)
                .map(|v| v.pos.x)
                .fold(f32::NEG_INFINITY, f32::max);
            assert!((min_x - slot.left()).abs() <= 1.0 && (max_x - slot.right()).abs() <= 1.0);
        }
    }

    #[test]
    fn w30_disabled_cover_frost_preserves_total_opacity_and_kernel_weights() {
        let rect = Rect::from_min_size(pos2(69.0, 281.0), vec2(255.0, 382.5));
        let crop = cover_texture_uv(rect, vec2(400.0, 600.0)).unwrap();
        let full = cover_frost_taps(crop, rect, 9.0).unwrap();
        assert_eq!(cover_frost_taps_at_opacity(crop, rect, 9.0, 1.0), Some(full));
        for m in [0.25_f32, 0.5, 0.85] {
            let taps = cover_frost_taps_at_opacity(crop, rect, 9.0, m).unwrap();
            let mut remaining = 1.0_f32;
            for (((uv, alpha), (old_uv, _)), weight) in taps.into_iter().zip(full)
                .zip([1.0, 2.0, 1.0, 2.0, 4.0, 2.0, 1.0, 2.0, 1.0]).rev()
            {
                assert_eq!(uv, old_uv);
                let alpha = f32::from(Color32::from_white_alpha(alpha).gamma_multiply(m).a()) / 255.0;
                assert!((alpha * remaining - m * weight / 16.0).abs() < 0.004);
                remaining *= 1.0 - alpha;
            }
            assert!((1.0 - remaining - m).abs() < 0.008);
        }
        for invalid in [0.0, -1.0, 1.1, f32::NAN] {
            assert!(cover_frost_taps_at_opacity(crop, rect, 9.0, invalid).is_none());
        }
    }

    #[test]
    fn w18_cover_frost_kernel_is_bounded_and_normalized_on_the_same_crop() {
        let rect = Rect::from_min_size(pos2(69.0, 281.0), vec2(255.0, 382.5));
        let crop = cover_texture_uv(rect, vec2(400.0, 600.0)).unwrap();
        let taps = cover_frost_taps(crop, rect, 9.0).unwrap();
        assert_eq!(taps[4].0, crop);
        assert_eq!(taps[0].1, 255);
        let mut remaining = 1.0_f32;
        for ((uv, alpha), expected) in taps.into_iter().zip([1.0, 2.0, 1.0, 2.0, 4.0, 2.0, 1.0, 2.0, 1.0]).rev() {
            assert!((uv.width() - crop.width()).abs() < 1e-5 && (uv.height() - crop.height()).abs() < 1e-5);
            let weight = f32::from(alpha) / 255.0;
            assert!((weight * remaining - expected / 16.0).abs() < 0.005);
            remaining *= 1.0 - weight;
        }
        assert_eq!(remaining, 0.0);
        let clamped = cover_frost_taps(crop, rect, 10000.0).unwrap();
        assert!((clamped[8].0.center().x - crop.center().x) <= 0.061);
        assert!(cover_frost_taps(crop, rect, f32::NAN).is_none());
        assert!(cover_frost_taps(crop, rect, 0.0).is_none());
    }

    #[test]
    fn re8_cover_status_splits_loading_from_missing_and_keeps_invariant_sized_uri() {
        use std::sync::{Arc, Mutex};
        use egui::load::{SizeHint, SizedTexture, TextureLoader};

        struct StatusLoader {
            calls: Mutex<Vec<String>>,
        }
        impl TextureLoader for StatusLoader {
            fn id(&self) -> &str { "re8-widgets-cover-status-test" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                let base = parse_sized(uri).map_or(uri, |(u, ..)| u);
                if base.ends_with("/ready.jpg") {
                    Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(egui::TextureId::User(901), vec2(300.0, 450.0)),
                    })
                } else if base.ends_with("/pending.jpg") {
                    Ok(TexturePoll::Pending { size: None })
                } else if base.ends_with("/missing.jpg") {
                    Err(LoadError::Loading("HTTP 404 Not Found".into()))
                } else {
                    Err(LoadError::NotSupported)
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let loader = Arc::new(StatusLoader { calls: Mutex::new(Vec::new()) });
        ctx.add_texture_loader(loader.clone());

        let ready = "https://cdn.example/re8/ready.jpg";
        let pending = "https://cdn.example/re8/pending.jpg";
        let missing = "https://cdn.example/re8/missing.jpg";
        let unsupported = "https://cdn.example/re8/unsupported.jpg";
        let base_size = vec2(281.0, 421.5);

        let mut out = ctx.run_ui(Default::default(), |ui| {
            // 1. Pending primary yields Loading (and does NOT probe fallback yet).
            let (st, tex) = cover_texture_first_with_uri(ui, base_size, &[pending, ready]);
            assert_eq!(st, CoverStatus::Loading);
            assert!(tex.is_none());

            // 2. Permanent 404 / NotSupported falls through to Loading or Ready or Missing.
            let (st, tex) = cover_texture_first_with_uri(ui, base_size, &[missing, pending]);
            assert_eq!(st, CoverStatus::Loading);
            assert!(tex.is_none());

            let (st, tex) = cover_texture_first_with_uri(ui, base_size, &[missing, unsupported]);
            assert_eq!(st, CoverStatus::Missing);
            assert!(tex.is_none());

            let (st, tex) = cover_texture_first_with_uri(ui, base_size, &[]);
            assert_eq!(st, CoverStatus::Missing);
            assert!(tex.is_none());

            // 3. Ready returns the exact invariant #sir-fit= URI for base_size even when painted
            //    at a zoomed draw rect (310x465).
            let (st1, entry1) = cover_texture_first_with_uri(ui, base_size, &[missing, ready]);
            assert_eq!(st1, CoverStatus::Ready);
            let (tex1, uri1) = entry1.expect("ready texture");
            assert_eq!(parse_sized(&uri1), Some((ready, true, 384, 512)));
            paint_cover_texture_at(
                ui,
                Rect::from_min_size(pos2(0.0, 0.0), vec2(310.0, 465.0)),
                tex1,
                CornerRadius::ZERO,
            );
        });
        textures.finish(&mut out);

        // A context with no loaders installed resolves immediately to Missing (never hangs in Loading).
        let bare = egui::Context::default();
        let mut bare_textures = crate::test_textures::FrameTextures::default();
        let mut bare_out = bare.run_ui(Default::default(), |ui| {
            let (st, tex) = cover_texture_first_for_size(ui, base_size, &[ready]);
            assert_eq!(st, CoverStatus::Missing);
            assert!(tex.is_none());
        });
        bare_textures.finish(&mut bare_out);
    }

    #[test]
    fn w119_cover_retry_episode_is_scoped_to_context_and_actual_texture_uri() {
        use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
        use egui::load::{SizeHint, SizedTexture, TextureLoader};

        const ART: &str = "https://cdn.example/w119/retry.jpg";
        const FALLBACK: &str = "https://cdn.example/w119/fallback.jpg";
        struct Fixture {
            ready: AtomicBool,
            calls: Mutex<Vec<String>>,
            forgets: Mutex<Vec<String>>,
        }
        impl TextureLoader for Fixture {
            fn id(&self) -> &str { "w119-cover-retry-episode" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                let base = parse_sized(uri).map_or(uri, |(url, ..)| url);
                if base == FALLBACK {
                    return Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(egui::TextureId::User(119), vec2(300.0, 450.0)),
                    });
                }
                if base != ART {
                    return Err(LoadError::NotSupported);
                }
                if self.ready.load(Ordering::Acquire) {
                    Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(egui::TextureId::User(120), vec2(300.0, 450.0)),
                    })
                } else {
                    Err(LoadError::Loading("temporary texture decode failure".into()))
                }
            }
            fn forget(&self, uri: &str) { self.forgets.lock().unwrap().push(uri.to_owned()); }
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let ctx = egui::Context::default();
        let other = egui::Context::default();
        let mut ctx_textures = crate::test_textures::FrameTextures::default();
        let mut other_textures = crate::test_textures::FrameTextures::default();
        let loader = Arc::new(Fixture {
            ready: AtomicBool::new(false),
            calls: Mutex::new(Vec::new()),
            forgets: Mutex::new(Vec::new()),
        });
        ctx.add_texture_loader(loader.clone());
        other.add_texture_loader(loader.clone());
        let narrow = vec2(180.0, 270.0);
        let wide = vec2(281.0, 421.5);
        let frame = |ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, time, size, urls: &[&str], want| {
            let mut out = ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| {
                let (status, cover) = cover_texture_first_with_uri(ui, size, urls);
                assert_eq!(status, want);
                assert_eq!(cover.is_some(), want == CoverStatus::Ready);
            });
            textures.finish(&mut out);
        };

        // Exactly three bounded retries on the invariant narrow card.
        for time in [0.0, 3.0, 8.0, 15.0] {
            frame(&ctx, &mut ctx_textures, time, narrow, &[ART, FALLBACK], CoverStatus::Loading);
        }
        let narrow_uri = sized_url(ART, narrow * ctx.pixels_per_point(), true);
        let wide_uri = sized_url(ART, wide * ctx.pixels_per_point(), true);
        assert_ne!(narrow_uri, wide_uri);
        assert_eq!(loader.forgets.lock().unwrap().iter().filter(|uri| uri.as_str() == narrow_uri.as_str()).count(), 3);
        // Exhaustion itself still falls through to a genuine ready fallback.
        frame(&ctx, &mut ctx_textures, 16.0, narrow, &[ART], CoverStatus::Missing);
        frame(&ctx, &mut ctx_textures, 17.0, narrow, &[ART, FALLBACK], CoverStatus::Ready);

        // Different bucket and different context are first failures, not
        // exhausted artwork. Neither may prematurely reveal the fallback.
        let before = loader.calls.lock().unwrap().len();
        frame(&ctx, &mut ctx_textures, 18.0, wide, &[ART, FALLBACK], CoverStatus::Loading);
        frame(&other, &mut other_textures, 18.0, narrow, &[ART, FALLBACK], CoverStatus::Loading);
        let calls = loader.calls.lock().unwrap();
        assert_eq!(&calls[before..], &[wide_uri, narrow_uri]);
        drop(calls);

        // A success in the original narrow bucket resets only that episode.
        loader.ready.store(true, Ordering::Release);
        frame(&ctx, &mut ctx_textures, 19.0, narrow, &[ART], CoverStatus::Ready);
        loader.ready.store(false, Ordering::Release);
        let before = loader.forgets.lock().unwrap().len();
        frame(&ctx, &mut ctx_textures, 20.0, narrow, &[ART, FALLBACK], CoverStatus::Loading);
        assert_eq!(loader.forgets.lock().unwrap().len(), before,
            "a recovered texture starts a fresh retry episode");
    }

    #[test]
    fn w119_cover_resident_hint_tracks_original_animation_uri() {
        use std::sync::Arc;
        use egui::load::{SizeHint, SizedTexture, TextureLoader};
        const ART: &str = "https://cdn.example/w119/motion.webp";
        struct Animated;
        impl TextureLoader for Animated {
            fn id(&self) -> &str { "w119-cover-original-source" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                if parse_sized(uri).is_some_and(|(url, ..)| url == ART) {
                    return Err(LoadError::Loading(USE_ORIGINAL_IMAGE.into()));
                }
                // Image::load_for_size adds a numeric frame suffix for WebP;
                // the retry/retention owner remains the original family URI.
                if egui::decode_animated_image_uri(uri).is_ok_and(|(url, index)| url == ART && index == 0) {
                    return Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(egui::TextureId::User(121), vec2(600.0, 900.0)),
                    });
                }
                Err(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.add_texture_loader(Arc::new(Animated));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let (status, texture) = cover_texture_first_with_uri(ui, vec2(281.0, 421.5), &[ART]);
            assert_eq!(status, CoverStatus::Ready);
            let (texture, source) = texture.expect("original animation ready");
            assert_eq!(texture.id, egui::TextureId::User(121));
            assert_eq!(source, ART, "forget(original) must invalidate the resident hint");
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w114_paint_cover_state_pending_then_ready_and_missing_uses_one_poll_per_paint() {
        use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}};
        use egui::load::{SizeHint, SizedTexture, TextureLoader};

        // This loader intercepts every fixture URI; no HTTP/bytes loader,
        // external texture resource or renderer is needed.
        const DYNAMIC: &str = "https://cdn.example/w114/state.jpg";
        const LEGACY: &str = "https://cdn.example/w114/legacy.jpg";
        const MISSING: &str = "https://cdn.example/w114/missing.jpg";
        const LEGACY_MISSING: &str = "https://cdn.example/w114/legacy-missing.jpg";
        struct TransitionLoader {
            ready: AtomicBool,
            calls: Mutex<Vec<String>>,
            forgets: AtomicUsize,
        }
        impl TextureLoader for TransitionLoader {
            fn id(&self) -> &str { "w114-paint-cover-state-test" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                let base = parse_sized(uri).map_or(uri, |(u, ..)| u);
                if base == MISSING || base == LEGACY_MISSING {
                    return Err(LoadError::Loading("HTTP 404 Not Found".into()));
                }
                if base != DYNAMIC && base != LEGACY {
                    return Err(LoadError::NotSupported);
                }
                if self.ready.load(Ordering::Acquire) {
                    Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(egui::TextureId::User(114), vec2(300.0, 450.0)),
                    })
                } else {
                    Ok(TexturePoll::Pending { size: None })
                }
            }
            fn forget(&self, _: &str) { self.forgets.fetch_add(1, Ordering::Relaxed); }
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let loader = Arc::new(TransitionLoader {
            ready: AtomicBool::new(false), calls: Mutex::new(Vec::new()),
            forgets: AtomicUsize::new(0),
        });
        ctx.add_texture_loader(loader.clone());
        let rect = Rect::from_min_size(pos2(15.0, 15.0), vec2(281.0, 421.5));

        // The same URI and rectangle is first Pending, then becomes Ready
        // on a later egui frame, with no forget/retry or double lookup.
        for (ready, expected) in [(false, ImageState::Loading), (true, ImageState::Ready)] {
            loader.ready.store(ready, Ordering::Release);
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let expected_uri = sized_url(DYNAMIC, rect.size() * ui.ctx().pixels_per_point(), true);
                let before = loader.calls.lock().unwrap().len();
                assert_eq!(paint_cover_state(ui, rect, DYNAMIC, CornerRadius::ZERO), expected);
                assert_eq!(&loader.calls.lock().unwrap()[before..], &[expected_uri]);

                // The existing bool API is equivalent, in a separate fixture
                // URI so that each check exercises exactly one loader poll.
                let legacy_uri = sized_url(LEGACY, rect.size() * ui.ctx().pixels_per_point(), true);
                let before = loader.calls.lock().unwrap().len();
                assert_eq!(paint_cover(ui, rect, LEGACY, CornerRadius::ZERO), ready);
                assert_eq!(&loader.calls.lock().unwrap()[before..], &[legacy_uri]);
            });
            textures.finish(&mut out);
        }

        let mut out = ctx.run_ui(Default::default(), |ui| {
            let uri = sized_url(MISSING, rect.size() * ui.ctx().pixels_per_point(), true);
            let before = loader.calls.lock().unwrap().len();
            assert_eq!(paint_cover_state(ui, rect, MISSING, CornerRadius::ZERO), ImageState::Missing);
            assert_eq!(&loader.calls.lock().unwrap()[before..], &[uri]);

            let legacy_uri = sized_url(LEGACY_MISSING, rect.size() * ui.ctx().pixels_per_point(), true);
            let before = loader.calls.lock().unwrap().len();
            assert!(!paint_cover(ui, rect, LEGACY_MISSING, CornerRadius::ZERO));
            assert_eq!(&loader.calls.lock().unwrap()[before..], &[legacy_uri]);

            // Empty URL is a permanent miss without invoking any loader.
            let before = loader.calls.lock().unwrap().len();
            assert_eq!(paint_cover_state(ui, rect, "", CornerRadius::ZERO), ImageState::Missing);
            assert_eq!(loader.calls.lock().unwrap().len(), before);
        });
        textures.finish(&mut out);
        assert_eq!(loader.forgets.load(Ordering::Relaxed), 0);
        let calls = loader.calls.lock().unwrap();
        let dynamic: Vec<_> = calls.iter().filter(|uri| {
            parse_sized(uri).is_some_and(|(base, ..)| base == DYNAMIC)
        }).collect();
        assert!(dynamic.len() >= 2);
        assert!(dynamic.iter().all(|uri| *uri == dynamic[0]));
    }
}

/// Draw one cover with blur increasing toward the bottom. Return the sized
/// variant so the caller can release it when leaving the game page.
pub fn paint_blurred_cover_first(ui: &Ui, screen: Rect, rect: Rect, urls: &[&str]) -> Option<String> {
    let px = screen.size() * ui.ctx().pixels_per_point();
    // A viewport resize or zoom should not produce a new texture every frame.
    let px = px * (1536.0 / px.x.max(px.y).max(1.0)).min(1.0);
    for url in urls.iter().copied().filter(|url| !url.is_empty()) {
        let mut uri = sized_url(url, px, true);
        if uri != url {
            uri.push_str(BLUR_BOTTOM_SUFFIX);
        }
        let (state, texture, _) = load_uri_with_source(ui, url, &uri, screen.size());
        match (state, texture) {
            (_, Some(texture)) => {
                paint_cover_texture(ui, rect, texture, CornerRadius::ZERO);
                return (uri != url).then_some(uri);
            }
            (ImageState::Missing, _) => continue,
            _ => return (uri != url).then_some(uri),
        }
    }
    None
}

/// A Steam profile background: drawn at its own size (CSS pixels = points),
/// centered on `center_x` from `top`, like Steam's `center top no-repeat`;
/// or `fill_width` wide when the profile uses "Full Screen". Returns where
/// it was drawn.
pub fn paint_page_background(ui: &Ui, center_x: f32, top: f32, url: &str, fill_width: Option<f32>) -> Option<Rect> {
    // Asked for at up to 4K so the decoder keeps the picture's own size.
    let (_, texture) = load(ui, url, vec2(3840.0, 2160.0) / ui.ctx().pixels_per_point(), false);
    let texture = texture?;
    let size = match fill_width {
        Some(w) => vec2(w, w * texture.size.y / texture.size.x.max(1.0)),
        None => texture.size,
    };
    let rect = Rect::from_min_size(pos2(center_x - size.x / 2.0, top), size);
    egui::Image::from_texture(texture).paint_at(ui, rect);
    Some(rect)
}

/// A blurred copy of a [`paint_page_background`] picture drawn at `rect`,
/// cut to `area`: Steam's frosted content on game profiles. A shape, so it
/// can go under content drawn before it. `None` while it's being made.
pub fn blurred_background_shape(ui: &Ui, rect: Rect, area: Rect, url: &str) -> Option<egui::Shape> {
    let part = rect.intersect(area);
    if !part.is_positive() {
        return None;
    }
    // Blurring a smaller copy is cheaper and looks the same.
    let px = (rect.size() * ui.ctx().pixels_per_point() * 0.5).max(vec2(16.0, 16.0));
    let mut uri = sized_url(url, px, false);
    if uri == url {
        return None;
    }
    uri.push_str(BLUR_SUFFIX);
    let Ok(TexturePoll::Ready { texture }) = ui.ctx().try_load_texture(&uri, egui::TextureOptions::LINEAR, egui::load::SizeHint::default()) else {
        return None;
    };
    let uv = |p: egui::Pos2| pos2((p.x - rect.left()) / rect.width(), (p.y - rect.top()) / rect.height());
    Some(egui::Shape::image(texture.id, part, Rect::from_min_max(uv(part.min), uv(part.max)), Color32::WHITE))
}

/// Start loading the image [`paint_cover_first`] would show, without drawing.
pub fn prefetch_first(ui: &Ui, urls: &[&str], size: Vec2) {
    for url in urls {
        if load(ui, url, size, true).0 != ImageState::Missing {
            return;
        }
    }
}

/// Resolve the standard contain texture without drawing it.
pub fn load_contained_texture(ui: &Ui, url: &str, size: Vec2) -> Option<egui::load::SizedTexture> {
    load(ui, url, size, false).1
}

/// Draw a remote image as large as fits in `rect`, anchored by `align`.
pub fn paint_contain(ui: &Ui, rect: Rect, url: &str, align: Align2) -> bool {
    paint_contain_state(ui, rect, url, align) == ImageState::Ready
}

/// Paint a contained image and report the state of that same sized lookup (retaining Loading vs Missing).
pub fn paint_contain_state(ui: &Ui, rect: Rect, url: &str, align: Align2) -> ImageState {
    let (state, texture) = load(ui, url, rect.size(), false);
    if let Some(texture) = texture {
        paint_contain_texture(ui, rect, texture, align);
    }
    state
}

fn portrait_header_art_rect(rect: Rect, texture: Vec2) -> Option<Rect> {
    if !rect.is_positive() || !rect.width().is_finite() || !rect.height().is_finite()
        || rect.width() >= rect.height()
        || !texture.x.is_finite() || !texture.y.is_finite()
        || texture.y <= 0.0 || texture.x < 1.45 * texture.y
    {
        return None;
    }
    let band = Rect::from_min_max(
        pos2(rect.left(), rect.top() + rect.height() * 0.15),
        pos2(rect.right(), rect.top() + rect.height() * 0.48),
    );
    let scale = (band.width() / texture.x).min(band.height() / texture.y);
    Some(Align2::CENTER_CENTER.align_size_within_rect(texture * scale, band))
}

/// Draw a landscape fallback without chopping its title or art into a portrait
/// crop. Keep the full sharp source in the upper band, with a muted surround
/// drawn from the same loaded texture. Other viewports or source aspects keep
/// the existing cover geometry. The caller decides when fallback is allowed.
pub fn paint_portrait_header_fallback(ui: &Ui, rect: Rect, url: &str, radius: CornerRadius) -> bool {
    if !rect.is_positive() || !rect.width().is_finite() || !rect.height().is_finite() {
        return false;
    }
    let (_, Some(texture)) = load(ui, url, rect.size(), false) else { return false };
    let Some(uv) = cover_texture_uv(rect, texture.size) else { return false };
    let Some(artwork) = portrait_header_art_rect(rect, texture.size) else {
        paint_cover_texture(ui, rect, texture, radius);
        return true;
    };
    let surround = Color32::from_rgb(109, 116, 126);
    if let Some(taps) = cover_frost_taps(uv, rect, rect.width() * 0.05).filter(|_| ui.opacity() >= 0.99) {
        for (sample, alpha) in taps {
            egui::Image::from_texture(texture.clone()).uv(sample).corner_radius(radius)
                .tint(surround.gamma_multiply(f32::from(alpha) / 255.0)).paint_at(ui, rect);
        }
    } else {
        egui::Image::from_texture(texture.clone()).uv(uv).corner_radius(radius)
            .tint(surround).paint_at(ui, rect);
    }
    egui::Image::from_texture(texture).paint_at(ui, artwork);
    true
}

fn paint_contain_texture(ui: &Ui, rect: Rect, texture: egui::load::SizedTexture, align: Align2) {
    if !rect.is_positive() || !texture.size.x.is_finite() || !texture.size.y.is_finite() || texture.size.x <= 0.0 || texture.size.y <= 0.0 {
        return;
    }
    let scale = (rect.width() / texture.size.x).min(rect.height() / texture.size.y);
    let target = align.align_size_within_rect(texture.size * scale, rect);
    egui::Image::from_texture(texture).paint_at(ui, target);
}

// ---------- animated pictures (avatars, avatar frames) ----------

/// Context-local decoded pixels; workers never own GPU textures.
enum Apng {
    Decoding,
    Failed,
    Decoded(Vec<egui::ColorImage>, Vec<u32>, bool),
}

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

type AnimationKey = (egui::ViewportId, String);
type AnimationMailbox = Mutex<Option<Apng>>;

struct AnimationFrame {
    index: usize,
    used_frame: u64,
    texture: egui::TextureHandle,
}

struct AnimationEntry {
    // A retired consumer or clear destroys the authoritative mailbox. An
    // already upgraded worker ticket can only publish to that orphan.
    mailbox: Arc<AnimationMailbox>,
    body: Apng,
    frames: Vec<AnimationFrame>,
    seen_pass: Option<u64>,
    sampled_frame: Option<u64>,
    previous: Option<f64>,
    elapsed: f64,
}

impl Default for AnimationEntry {
    fn default() -> Self {
        Self {
            mailbox: Arc::new(Mutex::new(None)), body: Apng::Decoding,
            frames: Vec::new(), seen_pass: None, sampled_frame: None,
            previous: None, elapsed: 0.0,
        }
    }
}

#[derive(Default)]
struct AnimationUploadBudget {
    frame: u64,
    bytes: usize,
    count: usize,
}

#[derive(Default)]
struct AnimationState {
    entries: HashMap<AnimationKey, AnimationEntry>,
    waiting: VecDeque<AnimationKey>,
    uploads: HashMap<egui::ViewportId, AnimationUploadBudget>,
}

#[derive(Default)]
struct AnimationCache(Mutex<AnimationState>);

const APNG_CACHE: usize = 24;
const APNG_MAX_FRAMES: usize = 300;
const APNG_MAX_SIDE: u32 = 256;
const ANIMATION_FRAME_BYTES: usize = APNG_MAX_SIDE as usize * APNG_MAX_SIDE as usize * 4;
const ANIMATION_DECODED_BYTES: usize = (8 << 20) - 2 * ANIMATION_FRAME_BYTES;
// Includes the first preview in the body or mailbox while the worker
// publishes the final compacted timeline; worker scratch is separately bounded.
const ANIMATION_RESIDENT_CPU_BYTES: usize = APNG_CACHE * (ANIMATION_DECODED_BYTES + 2 * ANIMATION_FRAME_BYTES);
const ANIMATION_TEXTURES_PER_ENTRY: usize = 2;
const ANIMATION_RESIDENT_GPU_BYTES: usize = APNG_CACHE * ANIMATION_TEXTURES_PER_ENTRY * ANIMATION_FRAME_BYTES;
const ANIMATION_UPLOAD_BYTES: usize = 1 << 20;
const ANIMATION_UPLOAD_COUNT: usize = 4;

fn animation_image_bytes(image: &egui::ColorImage) -> usize {
    image.pixels.len() * std::mem::size_of::<Color32>()
}

fn animation_body_bytes(body: &Apng) -> usize {
    match body {
        Apng::Decoded(images, _, _) => images.iter().map(animation_image_bytes).sum(),
        _ => 0,
    }
}

impl AnimationState {
    fn trim_viewport(&mut self, viewport: egui::ViewportId, pass: u64, live: &[egui::ViewportId]) {
        self.entries.retain(|(id, _), entry| {
            if *id == viewport { entry.seen_pass == Some(pass) } else { live.contains(id) }
        });
        self.waiting.retain(|key| self.entries.contains_key(key));
        self.uploads.retain(|id, _| self.entries.keys().any(|(owner, _)| owner == id));
    }

    fn cpu_bytes(&self) -> usize {
        self.entries.values().map(|entry| {
            animation_body_bytes(&entry.body)
                + lock_unpoisoned(&entry.mailbox).as_ref().map_or(0, animation_body_bytes)
        }).sum()
    }

    fn gpu_bytes(&self) -> usize {
        self.entries.values().flat_map(|entry| &entry.frames)
            .map(|frame| frame.texture.byte_size()).sum()
    }
}

// Lifecycle-only TextureLoader. Recognized animation consumers call this
// cache explicitly, while unrelated image requests fall through unchanged.
// All existing forget_image/forget_all_images calls now revoke these tickets.
impl egui::load::TextureLoader for AnimationCache {
    fn id(&self) -> &str { "aurora-ui-animation-lifecycle" }
    fn load(&self, _: &egui::Context, _: &str, _: egui::TextureOptions, _: egui::SizeHint) -> TextureLoadResult {
        Err(LoadError::NotSupported)
    }
    fn forget(&self, uri: &str) {
        let mut state = lock_unpoisoned(&self.0);
        let original = parse_sized(uri).map_or(uri, |(url, ..)| url);
        state.entries.retain(|(_, url), _| url != original && url != uri);
        state.waiting.retain(|(_, url)| url != original && url != uri);
    }
    fn forget_all(&self) {
        let mut state = lock_unpoisoned(&self.0);
        state.entries.clear();
        state.waiting.clear();
        // A clear in mid-frame must not reset its upload allowance.
    }
    fn byte_size(&self) -> usize {
        let state = lock_unpoisoned(&self.0);
        state.cpu_bytes() + state.gpu_bytes()
    }
}

fn animation_cache(ctx: &egui::Context) -> Arc<AnimationCache> {
    let key = egui::Id::new("aurora-ui-animation-cache");
    let (cache, install) = ctx.data_mut(|data| {
        if let Some(cache) = data.get_temp::<Arc<AnimationCache>>(key) {
            (cache, false)
        } else {
            let cache = Arc::new(AnimationCache::default());
            data.insert_temp(key, Arc::clone(&cache));
            (cache, true)
        }
    });
    if install {
        ctx.add_texture_loader(cache.clone());
        let weak = Arc::downgrade(&cache);
        ctx.on_end_pass("aurora-ui-animation-retire", Arc::new(move |ui| {
            let ctx = ui.ctx();
            if !ctx.will_discard() && let Some(cache) = weak.upgrade() {
                let viewport = ctx.viewport_id();
                let pass = ctx.cumulative_pass_nr();
                let live: Vec<_> = ctx.input(|input| input.raw.viewports.keys().copied().collect());
                lock_unpoisoned(&cache.0).trim_viewport(viewport, pass, &live);
            }
        }));
    }
    cache
}

fn publish_animation(ticket: &Weak<AnimationMailbox>, body: Apng) -> bool {
    let Some(mailbox) = ticket.upgrade() else { return false };
    *lock_unpoisoned(&mailbox) = Some(body);
    true
}

const MAX_ANIMATION_DIMENSION: u32 = 4096;
const MAX_ANIMATION_ALLOC: u64 = 64 << 20;
const MAX_ANIMATION_DECODERS: usize = 4;
const MAX_ANIMATION_SOURCE: usize = 16 << 20;
const MAX_ANIMATION_INFLIGHT_SOURCE: usize = 32 << 20;
static ANIMATION_USAGE: std::sync::Mutex<(usize, usize)> = std::sync::Mutex::new((0, 0));

struct AnimationDecodeSlot(usize);

impl AnimationDecodeSlot {
    fn acquire(bytes: usize) -> Option<Self> {
        let mut used = lock_unpoisoned(&ANIMATION_USAGE);
        if used.0 >= MAX_ANIMATION_DECODERS || bytes > MAX_ANIMATION_SOURCE
            || bytes > MAX_ANIMATION_INFLIGHT_SOURCE.saturating_sub(used.1) { return None; }
        used.0 += 1;
        used.1 += bytes;
        Some(Self(bytes))
    }
}

impl Drop for AnimationDecodeSlot {
    fn drop(&mut self) {
        let mut used = lock_unpoisoned(&ANIMATION_USAGE);
        used.0 -= 1;
        used.1 -= self.0;
    }
}

fn is_apng(bytes: &[u8]) -> bool {
    let Some(mut chunks) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") else { return false };
    while let Some(header) = chunks.get(..8) {
        match &header[4..] {
            b"acTL" => return true,
            b"IDAT" | b"IEND" => return false,
            _ => {}
        }
        let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let Some(rest) = size.checked_add(12).and_then(|end| chunks.get(end..)) else { return false };
        chunks = rest;
    }
    false
}

fn is_animated_webp(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RIFF")
        && bytes.get(8..16) == Some(b"WEBPVP8X")
        && bytes.get(20).is_some_and(|flags| flags & 0x02 != 0)
}

fn is_animation(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF8") || is_animated_webp(bytes) || is_apng(bytes)
}

/// The chunk tag, payload and next chunk in a WebP RIFF stream.
fn webp_chunk(bytes: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let size = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    let (payload, rest) = bytes.get(8..)?.split_at_checked(size)?;
    Some((&bytes[..4], payload, rest.get(size % 2..)?))
}

/// The WebP decoder allocates lossy frame planes from the inner VP8
/// dimensions before checking them against the animation frame header.
fn webp_frame_dimensions_match(bytes: &[u8]) -> Option<()> {
    let mut chunks = bytes.get(12..)?;
    while chunks.len() >= 8 {
        let (tag, payload, rest) = webp_chunk(chunks)?;
        chunks = rest;
        if tag != b"ANMF" {
            continue;
        }
        // A frame header and its padded subchunks always have even length.
        if payload.len() % 2 != 0 {
            return None;
        }
        let (tag, frame, rest) = webp_chunk(payload.get(16..)?)?;
        let (tag, frame) = if tag == b"ALPH" {
            let (tag, frame, _) = webp_chunk(rest)?;
            (tag, frame)
        } else {
            (tag, frame)
        };
        if tag == b"VP8 " {
            let frame_size = |at| u32::from_le_bytes([payload[at], payload[at + 1], payload[at + 2], 0]) + 1;
            let header = frame.get(6..10)?;
            let vp8_size = |at| u32::from(u16::from_le_bytes([header[at], header[at + 1]]) & 0x3fff);
            if frame_size(6) != vp8_size(0) || frame_size(9) != vp8_size(2) {
                return None;
            }
        }
    }
    Some(())
}

#[cfg(test)]
fn decode_apng(bytes: &[u8]) -> Option<(Vec<egui::ColorImage>, Vec<u32>)> {
    decode_animation(bytes, |_, _| {})
}

#[cfg(test)]
fn decode_animation(bytes: &[u8], preview: impl FnMut(&[egui::ColorImage], &[u32])) -> Option<(Vec<egui::ColorImage>, Vec<u32>)> {
    decode_animation_live(bytes, || true, preview)
}

fn decode_animation_live(bytes: &[u8], live: impl Fn() -> bool, mut preview: impl FnMut(&[egui::ColorImage], &[u32])) -> Option<(Vec<egui::ColorImage>, Vec<u32>)> {
    if !live() || bytes.len() > MAX_ANIMATION_SOURCE { return None; }
    use image::{AnimationDecoder, ImageDecoder};
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_ANIMATION_DIMENSION);
    limits.max_image_height = Some(MAX_ANIMATION_DIMENSION);
    limits.max_alloc = Some(MAX_ANIMATION_ALLOC);
    let cursor = std::io::Cursor::new(bytes);
    let frames = if bytes.starts_with(b"GIF8") {
        let mut decoder = image::codecs::gif::GifDecoder::new(cursor).ok()?;
        decoder.set_limits(limits).ok()?;
        decoder.into_frames()
    } else if is_animated_webp(bytes) {
        let mut decoder = image::codecs::webp::WebPDecoder::new(cursor).ok()?;
        decoder.set_limits(limits.clone()).ok()?;
        let (width, height) = decoder.dimensions();
        // WebP's set_limits only checks dimensions. Budget the frame, the
        // accumulated canvas, the output, and decoder scratch at RGBA size.
        limits.reserve(u64::from(width) * u64::from(height) * 16).ok()?;
        webp_frame_dimensions_match(bytes)?;
        decoder.into_frames()
    } else {
        image::codecs::png::PngDecoder::with_limits(cursor, limits).ok()?.apng().ok()?.into_frames()
    };
    let mut images = Vec::new();
    let mut delays: Vec<u32> = Vec::new();
    // Keep the whole timeline. If an exceptionally long animation exceeds
    // the frame budget, merge adjacent frames and retain their total delay.
    let mut stride = 1usize;
    let mut seen = 0usize;
    let mut frames = frames;
    while live() {
        let Some(frame) = frames.next() else { break };
        // Some Steam uploads have malformed trailing metadata after valid
        // frames. Preserve the frames already decoded, as browsers do.
        let Ok(frame) = frame else { break };
        let (n, d) = frame.delay().numer_denom_ms();
        let delay = (n / d.max(1)).max(1);
        if seen % stride != 0 {
            if let Some(last) = delays.last_mut() { *last = last.saturating_add(delay); }
            seen += 1;
            if seen % 24 == 0 { preview(&images, &delays); }
            continue;
        }
        seen += 1;
        let mut buf = frame.into_buffer();
        let (w, h) = buf.dimensions();
        if w.max(h) > APNG_MAX_SIDE {
            let k = APNG_MAX_SIDE as f32 / w.max(h) as f32;
            buf = image::imageops::resize(&buf, ((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1), image::imageops::FilterType::Triangle);
        }
        let image = egui::ColorImage::from_rgba_unmultiplied([buf.width() as usize, buf.height() as usize], buf.as_raw());
        // Count bytes, not just frames. Preserve the full timeline when
        // compaction drops a sample by merging its delay into its neighbor.
        while images.len() >= APNG_MAX_FRAMES
            || images.iter().map(animation_image_bytes).sum::<usize>() + animation_image_bytes(&image) > ANIMATION_DECODED_BYTES
        {
            let mut compact_images = Vec::with_capacity(images.len() / 2 + 1);
            let mut compact_delays: Vec<u32> = Vec::with_capacity(images.len() / 2 + 1);
            for (i, (image, delay)) in images.drain(..).zip(delays.drain(..)).enumerate() {
                if i % 2 == 0 { compact_images.push(image); compact_delays.push(delay); }
                else if let Some(last) = compact_delays.last_mut() { *last = last.saturating_add(delay); }
            }
            images = compact_images;
            delays = compact_delays;
            stride = stride.saturating_mul(2);
        }
        images.push(image);
        delays.push(delay);
        // Start playing while the rest of a long animation is decoded.
        if seen % 24 == 0 { preview(&images, &delays); }
    }
    (live() && !images.is_empty()).then_some((images, delays))
}

/// The frame to show at `time` (seconds) and how long until the next one.
fn frame_at(delays: &[u32], time: f64) -> (usize, u64) {
    let total: u64 = delays.iter().map(|d| *d as u64).sum::<u64>().max(1);
    let now = (time * 1000.0) as u64 % total;
    let mut at = 0u64;
    for (i, d) in delays.iter().enumerate() {
        at += *d as u64;
        if now < at {
            return (i, at - now);
        }
    }
    (0, delays.first().copied().unwrap_or(100) as u64)
}

/// The current frame of an animation, decoding it in the background. Workers
/// never hold an egui Context, upload, or wake a retired view.
fn animation_texture(ctx: &egui::Context, url: &str, bytes: Bytes, animate: bool, max_fps: f32) -> TextureLoadResult {
    let cache = animation_cache(ctx);
    let viewport = ctx.viewport_id();
    let pass = ctx.cumulative_pass_nr();
    let frame = ctx.cumulative_frame_nr();
    let now = ctx.input(|i| i.time);
    let key = (viewport, url.to_owned());
    let pending = || Ok(TexturePoll::Pending { size: None });
    let retry = || ctx.request_repaint_after(std::time::Duration::from_millis(16));
    // Invisible widgets do not maintain an effective consumer generation.
    if !animate {
        let state = lock_unpoisoned(&cache.0);
        return match state.entries.get(&key).map(|entry| &entry.body) {
            Some(Apng::Decoded(images, _, _)) => Ok(TexturePoll::Pending {
                size: images.first().map(|image| vec2(image.size[0] as f32, image.size[1] as f32)),
            }),
            Some(Apng::Failed) => Err(LoadError::Loading("Could not decode animation".into())),
            _ => pending(),
        };
    }
    let mut state = lock_unpoisoned(&cache.0);
    if !state.entries.contains_key(&key) {
        if bytes.len() > MAX_ANIMATION_SOURCE {
            return Err(LoadError::Loading("animation source exceeds byte limit".into()));
        }
        if state.entries.len() >= APNG_CACHE {
            drop(state);
            retry();
            return pending();
        }
        let Some(slot) = AnimationDecodeSlot::acquire(bytes.len()) else {
            drop(state);
            retry();
            return pending();
        };
        let entry = AnimationEntry { seen_pass: Some(pass), ..Default::default() };
        let ticket = Arc::downgrade(&entry.mailbox);
        std::thread::Builder::new().spawn(move || {
            let mut previewed = false;
            let result = decode_animation_live(&bytes, || ticket.strong_count() != 0, |images, delays| {
                // Publish one small initial frame before completing the rest.
                if !previewed && !images.is_empty() {
                    previewed = publish_animation(&ticket, Apng::Decoded(vec![images[0].clone()], vec![delays[0]], false));
                }
            });
            publish_animation(&ticket, match result {
                Some((images, delays)) => Apng::Decoded(images, delays, true),
                None => Apng::Failed,
            });
            drop(slot);
        }).map_err(|err| LoadError::Loading(err.to_string()))?;
        state.entries.insert(key, entry);
        drop(state);
        retry();
        return pending();
    }
    let AnimationState { entries, waiting, uploads } = &mut *state;
    let entry = entries.get_mut(&key).expect("admitted animation");
    entry.seen_pass = Some(pass);
    // Never destroy handles already referenced by meshes in this same frame
    // when the final decode arrives between two consumers of the same URL.
    if entry.sampled_frame != Some(frame) {
        let publication = lock_unpoisoned(&entry.mailbox).take();
        if let Some(body) = publication {
            if matches!(&entry.body, Apng::Decoding) {
                // Time spent waiting for a decoder is not playback time.
                entry.previous = None;
                entry.elapsed = 0.0;
            }
            entry.frames.clear();
            entry.body = body;
        }
        if matches!(&entry.body, Apng::Decoded(..)) {
            let previous = entry.previous.replace(now).unwrap_or(now);
            entry.elapsed += (now - previous).clamp(0.0, 0.25);
        }
        entry.sampled_frame = Some(frame);
    }
    let Apng::Decoded(images, delays, complete) = &entry.body else {
        if matches!(&entry.body, Apng::Failed) {
            waiting.retain(|queued| queued != &key);
            return Err(LoadError::Loading("Could not decode animation".into()));
        }
        drop(state);
        retry();
        return pending();
    };
    let total = delays.iter().map(|d| *d as f64).sum::<f64>() / 1000.0;
    if !*complete {
        entry.elapsed = entry.elapsed.min((total - 0.001).max(0.0));
    }
    let (index, wait) = frame_at(delays, entry.elapsed);
    let floor = (1000.0 / max_fps.max(1.0)) as u64;
    let mut next = if *complete { wait.max(floor) } else { 16 };
    let result = if let Some(found) = entry.frames.iter_mut().find(|texture| texture.index == index) {
        waiting.retain(|queued| queued != &key);
        found.used_frame = frame;
        Ok(TexturePoll::Ready { texture: egui::load::SizedTexture::from_handle(&found.texture) })
    } else {
        let budget = uploads.entry(viewport).or_default();
        if budget.frame != frame { *budget = AnimationUploadBudget { frame, ..Default::default() }; }
        if !waiting.contains(&key) { waiting.push_back(key.clone()); }
        let bytes = animation_image_bytes(&images[index]);
        let replace = (entry.frames.len() >= ANIMATION_TEXTURES_PER_ENTRY).then(|| {
            entry.frames.iter().enumerate().filter(|(_, texture)| texture.used_frame != frame)
                .min_by_key(|(_, texture)| texture.used_frame).map(|(i, _)| i)
        }).flatten();
        let has_room = entry.frames.len() < ANIMATION_TEXTURES_PER_ENTRY || replace.is_some();
        // FIFO misses prevent continuously animating early widgets from
        // monopolizing the allowance of later visible avatars.
        let is_turn = waiting.iter().find(|(id, _)| *id == viewport) == Some(&key);
        if is_turn && has_room && budget.count < ANIMATION_UPLOAD_COUNT
            && bytes <= ANIMATION_UPLOAD_BYTES.saturating_sub(budget.bytes)
        {
            waiting.retain(|queued| queued != &key);
            budget.bytes += bytes;
            budget.count += 1;
            let texture = if let Some(i) = replace {
                // Reuse a previous-frame allocation, never one referenced by
                // a mesh in the current frame. The upload remains budgeted.
                let old = &mut entry.frames[i];
                old.texture.set(images[index].clone(), egui::TextureOptions::LINEAR);
                old.index = index;
                old.used_frame = frame;
                egui::load::SizedTexture::from_handle(&old.texture)
            } else {
                let texture = ctx.load_texture(format!("{url}#apng{index}"), images[index].clone(), egui::TextureOptions::LINEAR);
                let sized = egui::load::SizedTexture::from_handle(&texture);
                entry.frames.push(AnimationFrame { index, used_frame: frame, texture });
                sized
            };
            Ok(TexturePoll::Ready { texture })
        } else {
            next = 16;
            if let Some(last) = entry.frames.iter_mut().max_by_key(|texture| texture.used_frame) {
                last.used_frame = frame;
                Ok(TexturePoll::Ready { texture: egui::load::SizedTexture::from_handle(&last.texture) })
            } else { pending() }
        }
    };
    debug_assert!(state.cpu_bytes() <= ANIMATION_RESIDENT_CPU_BYTES);
    debug_assert!(state.gpu_bytes() <= ANIMATION_RESIDENT_GPU_BYTES);
    drop(state);
    ctx.request_repaint_after(std::time::Duration::from_millis(next));
    result
}

enum AnimatedFit {
    Cover(CornerRadius),
    Contain(Align2),
}

// The worker and upload budget can both be pending. A bool cannot distinguish
// either from a real decode error, so callers choosing another source must use
// the state from the request that would actually paint this candidate.
fn paint_animated_state(ui: &Ui, rect: Rect, url: &str, fit: AnimatedFit, max_fps: f32) -> ImageState {
    if !ui.is_rect_visible(rect) {
        return ImageState::Loading; // no request or claim of a ready texture
    }
    let ctx = ui.ctx();
    match ctx.try_load_bytes(url) {
        Ok(BytesPoll::Ready { bytes, .. }) if is_animation(&bytes) => {
            match animation_texture(ctx, url, bytes, true, max_fps) {
                Ok(TexturePoll::Ready { texture }) => {
                    match fit {
                        AnimatedFit::Cover(radius) => paint_cover_texture(ui, rect, texture, radius),
                        AnimatedFit::Contain(align) => paint_contain_texture(ui, rect, texture, align),
                    }
                    ImageState::Ready
                }
                Ok(TexturePoll::Pending { .. }) => ImageState::Loading,
                Err(_) => ImageState::Missing,
            }
        }
        Ok(BytesPoll::Pending { .. }) => ImageState::Loading,
        // Ordinary stills and texture-only loaders keep the existing sized
        // image loader's permanent-failure versus bounded-retry semantics.
        _ => match fit {
            AnimatedFit::Cover(radius) => paint_cover_state(ui, rect, url, radius),
            AnimatedFit::Contain(align) => paint_contain_state(ui, rect, url, align),
        },
    }
}

/// Cover/crop, reporting the effective state of this exact image source.
pub fn paint_cover_animated_state(ui: &Ui, rect: Rect, url: &str, radius: CornerRadius, max_fps: f32) -> ImageState {
    paint_animated_state(ui, rect, url, AnimatedFit::Cover(radius), max_fps)
}

/// Contain, reporting the effective state of this exact image source.
pub fn paint_contain_animated_state(ui: &Ui, rect: Rect, url: &str, align: Align2, max_fps: f32) -> ImageState {
    paint_animated_state(ui, rect, url, AnimatedFit::Contain(align), max_fps)
}

/// Like [`paint_cover`], but animated GIFs, WebPs and APNGs play, at most
/// `max_fps` frames a second and only while `rect` is on screen.
pub fn paint_cover_animated(ui: &Ui, rect: Rect, url: &str, radius: CornerRadius, max_fps: f32) -> bool {
    // Preserve the bool contract: invisible is handled without a fallback.
    !ui.is_rect_visible(rect) || paint_cover_animated_state(ui, rect, url, radius, max_fps) == ImageState::Ready
}

/// Like [`paint_contain`], with animated GIF/WebP/APNG playback while visible.
pub fn paint_contain_animated(ui: &Ui, rect: Rect, url: &str, align: Align2, max_fps: f32) -> bool {
    !ui.is_rect_visible(rect) || paint_contain_animated_state(ui, rect, url, align, max_fps) == ImageState::Ready
}

/// A remote picture `width` wide at its own shape (no cropping), at most
/// `max_height` tall. Animations play at most `max_fps` frames a second and
/// only while on screen. Shows a 16:9 placeholder until it loads.
pub fn picture_fit_width(ui: &mut Ui, t: &Theme, url: &str, width: f32, max_height: f32, max_fps: f32) -> Response {
    let ctx = ui.ctx();
    let original = parse_sized(url).map_or(url, |(original, _, _, _)| original);
    let ahead = Rect::from_min_size(ui.cursor().min, vec2(width, max_height));
    let texture = match ctx.try_load_bytes(original) {
        Ok(BytesPoll::Ready { bytes, .. }) if is_animation(&bytes) => {
            animation_texture(ctx, original, bytes, ui.is_rect_visible(ahead), max_fps)
        }
        Ok(BytesPoll::Pending { size }) => Ok(TexturePoll::Pending { size }),
        // Recognized animations always stay on the bounded decoder path.
        _ => egui::Image::new(url).load_for_size(ctx, vec2(width, max_height)),
    };
    match texture {
        Ok(egui::load::TexturePoll::Ready { texture }) if texture.size.x > 0.0 => {
            let mut size = vec2(width, width * texture.size.y / texture.size.x);
            if size.y > max_height {
                size = vec2(max_height * texture.size.x / texture.size.y, max_height);
            }
            let (outer, resp) = ui.allocate_exact_size(vec2(width, size.y), Sense::click());
            let rect = Align2::CENTER_TOP.align_size_within_rect(size, outer);
            egui::Image::from_texture(texture).paint_at(ui, rect);
            resp
        }
        Err(_) => {
            let (rect, resp) = ui.allocate_exact_size(vec2(width, width * 9.0 / 16.0), Sense::click());
            placeholder(ui, t, rect, "", CornerRadius::ZERO);
            resp
        }
        Ok(TexturePoll::Pending { size: Some(size) }) if size.x.is_finite() && size.y.is_finite() && size.x > 0.0 && size.y > 0.0 => {
            let height = (width * size.y / size.x).min(max_height);
            let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
            if ui.is_rect_visible(rect) { skeleton(ui, t, rect, CornerRadius::ZERO); }
            resp
        }
        _ => {
            let (rect, resp) = ui.allocate_exact_size(vec2(width, width * 9.0 / 16.0), Sense::click());
            skeleton(ui, t, rect, CornerRadius::ZERO);
            resp
        }
    }
}

/// Animated loading placeholder.
pub fn skeleton(ui: &Ui, t: &Theme, rect: Rect, radius: CornerRadius) {
    let time = ui.input(|i| i.time) as f32;
    let k = (time * 2.2 + rect.left() * 0.004).sin() * 0.5 + 0.5;
    ui.painter().rect_filled(rect, radius, mix(t.surface, t.surface_hover, k));
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

/// Placeholder with a title, for apps that have no art.
pub fn placeholder(ui: &Ui, t: &Theme, rect: Rect, title: &str, radius: CornerRadius) {
    let p = ui.painter();
    p.rect_filled(rect, radius, t.surface_hover);
    if t.widget_style != WidgetStyle::Adwaita {
        gradient(&ui.painter_at(rect.shrink(1.0)), rect.shrink(1.0), t.accent.gamma_multiply(0.10), t.accent_2.gamma_multiply(0.05), false);
    }
    let galley = p.layout(title.to_string(), font_semibold(15.0), t.text_dim, rect.width() - 24.0);
    p.galley(rect.center() - galley.size() / 2.0, galley, t.text_dim);
}

/// Image if loaded, shimmer while loading, a plain tile if it's missing.
pub fn image_or_skeleton(ui: &Ui, t: &Theme, rect: Rect, url: &str, radius: CornerRadius) {
    image_or_title(ui, t, rect, url, "", radius);
}

/// Image if loaded; otherwise a titled placeholder once it's known missing.
pub fn image_or_title(ui: &Ui, t: &Theme, rect: Rect, url: &str, title: &str, radius: CornerRadius) {
    match paint_cover_state(ui, rect, url, radius) {
        ImageState::Ready => {}
        ImageState::Loading => skeleton(ui, t, rect, radius),
        ImageState::Missing => placeholder(ui, t, rect, title, radius),
    }
}

// ---------- containers ----------

/// A dialog (egui Modal) with room around its content: 28 px padding and
/// the large corner radius, instead of the tight popup-menu frame.
pub fn modal(ctx: &egui::Context, id: egui::Id) -> egui::Modal {
    let style = ctx.global_style();
    let r = style.visuals.window_corner_radius.nw;
    // The page color, not the control color, so buttons inside stand out.
    let frame = Frame::popup(&style)
        .fill(style.visuals.panel_fill)
        .inner_margin(Margin::same(28))
        .corner_radius(if r == 0 { CornerRadius::ZERO } else { CornerRadius::same(r.max(10)) });
    egui::Modal::new(id).frame(frame)
}


pub fn card(t: &Theme) -> Frame {
    Frame::new()
        .fill(t.surface)
        .corner_radius(t.corner())
        .inner_margin(Margin::same(18))
}

pub fn panel(t: &Theme) -> Frame {
    Frame::new().fill(t.raised).corner_radius(t.corner_small()).inner_margin(Margin::same(12))
}

// ---------- buttons ----------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    Play,
    Danger,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Sm,
    Md,
    Lg,
}

/// Adwaita uses a 34 px minimum target even for compact controls.
fn control_height(t: &Theme, height: f32) -> f32 {
    if t.widget_style == WidgetStyle::Adwaita { height.max(t.native_metrics.map(|m| m.min_height).unwrap_or(34.0)) } else { height }
}

fn focus_ring(ui: &Ui, t: &Theme, response: &Response, rect: Rect) {
    if t.widget_style == WidgetStyle::Adwaita && response.has_focus() && ui.is_enabled() {
        ui.painter().rect_stroke(rect.expand(2.0), t.corner_small(), Stroke::new(2.0, t.accent), StrokeKind::Outside);
    }
}

/// The one button. `icon` is a glyph from [`crate::icons`].
pub fn button(ui: &mut Ui, t: &Theme, icon: Option<&str>, label: &str, kind: Kind, size: Size) -> Response {
    let (h, fs, pad) = match size {
        Size::Sm => (28.0, 13.0, 12.0),
        Size::Md => (34.0, 13.5, 16.0),
        Size::Lg => (44.0, 15.0, 22.0),
    };
    let h = control_height(t, h);
    let pad = t.native_metrics.map(|m| m.padding[1].max(m.padding[3])).unwrap_or(pad);
    let text = match icon {
        Some(i) if !label.is_empty() => {
            let mut combined = String::with_capacity(i.len() + 2 + label.len());
            combined.push_str(i);
            combined.push_str("  ");
            combined.push_str(label);
            combined
        }
        Some(i) => i.to_string(),
        None => label.to_string(),
    };
    let (bg, fg, border) = match kind {
        Kind::Primary => (t.accent, t.on_accent, Color32::TRANSPARENT),
        Kind::Play => (t.play, Color32::WHITE, Color32::TRANSPARENT),
        Kind::Danger => (t.danger.gamma_multiply(0.16), t.danger, Color32::TRANSPARENT),
        Kind::Secondary => (if t.widget_style == WidgetStyle::Adwaita { t.chrome } else { t.raised }, t.text, Color32::TRANSPARENT),
        Kind::Ghost => (Color32::TRANSPARENT, t.text_dim, Color32::TRANSPARENT),
    };
    let galley = ui.painter().layout_no_wrap(text, font_medium(fs), fg);
    let w = if label.is_empty() { h } else { galley.size().x + pad * 2.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() && enabled, 0.12);
        let pressed = resp.is_pointer_button_down_on();
        let fill = match kind {
            Kind::Ghost => mix(Color32::TRANSPARENT, t.surface_hover, hover),
            Kind::Secondary => mix(bg, t.surface_hover, hover),
            _ => mix(bg, mix(bg, Color32::WHITE, 0.10), hover),
        };
        let fill = if pressed { mix(fill, Color32::BLACK, 0.12) } else { fill };
        let fill = if enabled { fill } else { fill.gamma_multiply(0.45) };
        let r = t.corner_small();
        // Flat: one fill, no drop shadow, no gloss.
        let p = ui.painter();
        let native = t.widget_style == WidgetStyle::Adwaita
            && kind == Kind::Secondary
            && crate::native_style::paint_button(ui, t.dark, rect, resp.hovered(), pressed, enabled);
        if !native { p.rect_filled(rect, r, fill); }
        if border != Color32::TRANSPARENT {
            p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
        }
        let fg = if enabled { mix(fg, if kind == Kind::Ghost { t.text } else { fg }, hover) } else { fg.gamma_multiply(0.6) };
        p.galley(rect.center() - galley.size() / 2.0, galley, fg);
        focus_ring(ui, t, &resp, rect);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Square icon button with optional red badge.
pub fn icon_button(ui: &mut Ui, t: &Theme, icon: &str, tooltip: &str, active: bool, badge: usize) -> Response {
    icon_button_sized(ui, t, icon, tooltip, active, badge, 32.0)
}

/// Wishlist toggle button with a heart icon.
pub fn heart_button(ui: &mut Ui, t: &Theme, on: bool, tooltip: &str) -> Response {
    icon_button(ui, t, crate::icons::HEART, tooltip, on, 0)
}

/// [`icon_button`] at another size (the header uses larger controls).
pub fn icon_button_sized(ui: &mut Ui, t: &Theme, icon: &str, tooltip: &str, active: bool, badge: usize, size: f32) -> Response {
    let size = control_height(t, finite_non_neg(size));
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let enabled = ui.is_enabled();
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() && enabled, 0.12);
    let p = ui.painter();
    let base = if t.widget_style == WidgetStyle::Adwaita { Color32::TRANSPARENT } else { t.raised };
    let bg = if active { active_fill(t) } else { mix(base, t.surface_hover, hover) };
    let native = t.widget_style == WidgetStyle::Adwaita && !active && resp.hovered()
        && crate::native_style::paint_button(ui, t.dark, rect, true, resp.is_pointer_button_down_on(), enabled);
    if !native { p.rect_filled(rect, t.corner_small(), if enabled { bg } else { bg.gamma_multiply(0.5) }); }
    let color = if active { if t.widget_style == WidgetStyle::Adwaita { t.text } else { t.accent_text() } } else { mix(t.text_dim, t.text, hover) };
    let color = if enabled { color } else { color.gamma_multiply(0.45) };
    p.text(rect.center(), Align2::CENTER_CENTER, icon, font(size / 2.0), color);
    if badge > 0 {
        let c = rect.right_top() + vec2(-8.0, 8.0);
        let label = if badge > 99 { "99+".to_string() } else { badge.to_string() };
        let w = (label.len() as f32 * 6.0 + 8.0).max(16.0);
        let b = Rect::from_center_size(c, vec2(w, 16.0));
        p.rect_filled(b, CornerRadius::same(8), t.danger_fill());
        p.text(c, Align2::CENTER_CENTER, label, font_bold(10.0), Color32::WHITE);
    }
    focus_ring(ui, t, &resp, rect);
    resp.on_hover_text(tooltip).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A clickable row inside a dropdown menu or popup: icon and single-line label,
/// highlighted when hovered or `selected`. Safe for egui sizing passes.
pub fn menu_row(ui: &mut Ui, t: &Theme, icon: &str, label: &str, selected: bool) -> Response {
    menu_row_impl(ui, t, icon, label, None, false, selected)
}

/// Top navigation tab with an animated underline.
/// A row in a dropdown menu: icon and label, the full menu width, with a
/// highlight while hovered so it's clear which item a click will hit.
pub fn menu_item(ui: &mut Ui, t: &Theme, icon: &str, label: &str) -> Response {
    menu_item_tinted(ui, t, icon, label, None)
}

/// [`menu_item`] in its own color, e.g. red for "Uninstall…".
pub fn menu_item_tinted(ui: &mut Ui, t: &Theme, icon: &str, label: &str, tint: Option<Color32>) -> Response {
    menu_row_impl(ui, t, icon, label, tint, false, false)
}

/// A menu row that opens a submenu (a caret on the right), shown with
/// [`egui::containers::menu::SubMenu`].
pub fn submenu_item(ui: &mut Ui, t: &Theme, icon: &str, label: &str) -> Response {
    menu_row_impl(ui, t, icon, label, None, true, false)
}

/// A thin line between groups of menu rows.
pub fn menu_separator(ui: &mut Ui, t: &Theme) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.min_rect().width().max(1.0), 9.0), Sense::hover());
    let x = ui.max_rect().x_range();
    ui.painter().hline(x, rect.center().y, Stroke::new(1.0, t.border));
}

/// The tight row spacing of a popup menu (call at the top of its contents).
pub fn menu_spacing(ui: &mut Ui) {
    ui.spacing_mut().item_spacing.y = 2.0;
}

fn menu_row_impl(ui: &mut Ui, t: &Theme, icon: &str, label: &str, tint: Option<Color32>, sub: bool, selected: bool) -> Response {
    // As wide as the label needs during egui's sizing pass so popup menus do
    // not stretch to the whole screen; outside sizing passes, clamp to
    // available width so bounded dropdowns truncate long labels instead of overflowing.
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font_medium(13.5), t.text).size().x;
    let text_left_pad = if icon.is_empty() { 12.0 } else { 36.0 };
    let natural = text_left_pad + text_w + if sub { 40.0 } else { 16.0 };
    let width = if ui.is_sizing_pass() { natural } else { ui.available_width().max(natural) };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, control_height(t, 30.0)), Sense::click());
    if ui.is_rect_visible(rect) {
        let open = sub && egui::Popup::is_id_open(ui.ctx(), egui::containers::menu::SubMenu::id_from_widget_id(resp.id));
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() || open || selected, 0.08);
        let p = ui.painter();
        if hover > 0.0 {
            let fill = if selected { active_fill(t) } else { t.surface_hover };
            p.rect_filled(rect, t.corner_small(), fill.gamma_multiply(hover));
        }
        let y = rect.center().y;
        let (icon_c, text_c) = match tint {
            Some(c) => (c, c),
            None if selected => (t.accent, t.text),
            None => (mix(t.text_dim, t.text, hover), mix(t.text_dim, t.text, 0.6 + 0.4 * hover)),
        };
        if !icon.is_empty() {
            p.text(pos2(rect.left() + 18.0, y), egui::Align2::CENTER_CENTER, icon, font(14.0), icon_c);
        }
        let text_left = rect.left() + text_left_pad;
        let max_w = (rect.right() - if sub { 28.0 } else { 10.0 } - text_left).max(16.0);
        let mut job = egui::text::LayoutJob::single_section(label.to_string(), egui::TextFormat::simple(font_medium(13.5), text_c));
        job.wrap = egui::text::TextWrapping { max_width: max_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let galley = p.layout_job(job);
        p.galley(pos2(text_left, y - galley.size().y / 2.0), galley, text_c);
        if sub {
            p.text(pos2(rect.right() - 12.0, y), egui::Align2::CENTER_CENTER, crate::icons::CARET_RIGHT, font(12.0), icon_c);
        }
        focus_ring(ui, t, &resp, rect);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn nav_tab(ui: &mut Ui, t: &Theme, label: &str, selected: bool, height: f32) -> Response {
    nav_tab_icon(ui, t, None, label, selected, height)
}

/// Fill of an active control: the accent at low strength over the chrome.
pub fn active_fill(t: &Theme) -> Color32 {
    if t.widget_style == WidgetStyle::Adwaita {
        if t.dark { mix(t.chrome, Color32::WHITE, 0.2) } else { Color32::WHITE }
    } else {
        mix(t.chrome, t.accent, 0.15)
    }
}

/// Navigation button: a 32 px filled tab with an optional icon, centered in
/// a row `height` tall. The open page gets an accent-tinted fill and accent
/// text, the others the neutral control fill.
pub fn nav_tab_icon(ui: &mut Ui, t: &Theme, icon: Option<&str>, label: &str, selected: bool, height: f32) -> Response {
    // Laid out without a color, so the state color below applies.
    let fs = if height >= 48.0 { 13.5 } else { 13.0 };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font_medium(fs), Color32::PLACEHOLDER);
    let icon_w = if icon.is_some() { 22.0 } else { 0.0 };
    let w = galley.size().x + 24.0 + icon_w;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let sel = ui.ctx().animate_bool_with_time(resp.id.with("sel"), selected, 0.15);
    let pill = Rect::from_center_size(rect.center(), vec2(w, height.min(CONTROL_LG)));
    let fill = mix(mix(t.raised, t.surface_hover, hover), active_fill(t), sel);
    let selected_color = if t.widget_style == WidgetStyle::Adwaita { t.text } else { t.accent_text() };
    let color = mix(mix(t.text_dim, t.text, hover), selected_color, sel);
    let p = ui.painter();
    p.rect_filled(pill, t.corner_small(), fill);
    let mut x = pill.left() + 12.0;
    if let Some(i) = icon {
        p.text(pos2(x + 7.0, pill.center().y), Align2::CENTER_CENTER, i, font(15.0), color);
        x += icon_w;
    }
    p.galley(pos2(x, pill.center().y - galley.size().y / 2.0), galley, color);
    focus_ring(ui, t, &resp, pill);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Rounded filter chip.
pub fn chip(ui: &mut Ui, t: &Theme, label: &str, selected: bool) -> Response {
    tinted_chip(ui, t, label, None, selected)
}

/// A chip in its own color, e.g. an item rarity: a colored dot and text,
/// and a tinted fill when selected.
pub fn tinted_chip(ui: &mut Ui, t: &Theme, label: &str, tint: Option<Color32>, selected: bool) -> Response {
    chip_impl(ui, t, label, tint, selected, None)
}

/// A chip stretched to `width`, its label centered (e.g. a full-row button
/// under a row of chips).
pub fn wide_chip(ui: &mut Ui, t: &Theme, label: &str, selected: bool, width: f32) -> Response {
    chip_impl(ui, t, label, None, selected, Some(width))
}

/// The width [`chip`] gives `label`.
pub fn chip_width(ui: &Ui, label: &str) -> f32 {
    ui.painter().layout_no_wrap(label.to_string(), font_medium(13.0), Color32::PLACEHOLDER).size().x + 24.0
}

fn chip_impl(ui: &mut Ui, t: &Theme, label: &str, tint: Option<Color32>, selected: bool, width: Option<f32>) -> Response {
    let galley = ui.painter().layout_no_wrap(label.to_string(), font_medium(13.0), Color32::PLACEHOLDER);
    let dot = if tint.is_some() { 14.0 } else { 0.0 };
    let natural = galley.size().x + 24.0 + dot;
    let (rect, resp) = ui.allocate_exact_size(vec2(width.map_or(natural, |w| w.max(natural)), control_height(t, 28.0)), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let p = ui.painter();
    let r = t.corner_small();
    let accent = tint.unwrap_or(t.accent);
    if selected {
        p.rect_filled(rect, r, if t.widget_style == WidgetStyle::Adwaita && tint.is_none() { active_fill(t) } else { mix(t.chrome, accent, 0.18) });
    } else {
        p.rect_filled(rect, r, mix(t.raised, t.surface_hover, hover));
    }
    let color = match (tint, selected) {
        (Some(c), _) => mix(c, t.text, if selected { 0.25 } else { 0.1 + hover * 0.2 }),
        (None, true) => if t.widget_style == WidgetStyle::Adwaita { t.text } else { t.accent_text() },
        (None, false) => mix(t.text_dim, t.text, hover),
    };
    if let Some(c) = tint {
        p.circle_filled(egui::pos2(rect.left() + 16.0, rect.center().y), 4.0, c);
    }
    let x = if width.is_some() { rect.center().x - galley.size().x / 2.0 } else { rect.left() + 12.0 + dot };
    let pos = egui::pos2(x, rect.center().y - galley.size().y / 2.0);
    p.galley(pos, galley, color);
    focus_ring(ui, t, &resp, rect);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// An on/off chip with a checkmark, for quick filters.
pub fn toggle_chip(ui: &mut Ui, t: &Theme, label: &str, on: &mut bool) -> Response {
    let text: Cow<'_, str> = if *on {
        let mut s = String::with_capacity(crate::icons::CHECK.len() + 2 + label.len());
        s.push_str(crate::icons::CHECK);
        s.push_str("  ");
        s.push_str(label);
        Cow::Owned(s)
    } else {
        Cow::Borrowed(label)
    };
    let mut r = chip(ui, t, &text, *on);
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r
}

/// Small non-interactive label pill.
pub fn pill(ui: &mut Ui, text_: &str, fg: Color32, bg: Color32) {
    let galley = ui.painter().layout_no_wrap(text_.to_string(), font_semibold(11.0), fg);
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x + 14.0, 20.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(5), bg);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, fg);
}

/// Segmented control: side-by-side buttons, the chosen one accent-tinted
/// (like NEVKO's Friends / Chats switch). Returns true if the selection changed.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, t: &Theme, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (opt, label) in options {
            let on = *value == *opt;
            let galley = ui.painter().layout_no_wrap(label.to_string(), font_medium(13.0), Color32::PLACEHOLDER);
            let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 24.0, control_height(t, 30.0)), Sense::click());
            let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
            let fill = if on { active_fill(t) } else { mix(t.raised, t.surface_hover, hover) };
            ui.painter().rect_filled(rect, t.corner_small(), fill);
            let c = if on { if t.widget_style == WidgetStyle::Adwaita { t.text } else { t.accent_text() } } else { mix(t.text_dim, t.text, hover) };
            ui.painter().galley(rect.center() - galley.size() / 2.0, galley, c);
            focus_ring(ui, t, &resp, rect);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
                *value = *opt;
                changed = true;
            }
        }
    });
    changed
}

/// Height of the header's controls (tabs, search, icon buttons).
pub const CONTROL_LG: f32 = 36.0;

/// Compact search field (32 px tall) with a clear button.
pub fn search(ui: &mut Ui, t: &Theme, value: &mut String, hint: &str, width: f32) -> Response {
    search_sized(ui, t, value, hint, width, 32.0)
}

/// [`search`] at another height.
pub fn search_sized(ui: &mut Ui, t: &Theme, value: &mut String, hint: &str, width: f32, height: f32) -> Response {
    let width = finite_non_neg(width);
    let height = control_height(t, finite_non_neg(height));
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let r = t.corner_small();
    let fill = if t.widget_style == WidgetStyle::Adwaita { ui.visuals().extreme_bg_color } else { t.raised };
    ui.painter().rect_filled(rect, r, fill);
    if t.widget_style == WidgetStyle::Adwaita {
        ui.painter().rect_stroke(rect, r, Stroke::new(1.0, t.border), StrokeKind::Inside);
    }
    ui.painter().text(rect.left_center() + vec2(15.0, 0.0), Align2::CENTER_CENTER, crate::icons::SEARCH, font(14.0), t.text_faint);
    let clear_w = if value.is_empty() { 0.0 } else { 26.0 };
    let field = Rect::from_min_max(pos2(rect.left() + 30.0, rect.top()), pos2(rect.right() - 12.0 - clear_w, rect.bottom()));
    let resp = ui.put(
        field,
        egui::TextEdit::singleline(value)
            .hint_text(text(hint, 13.5, t.text_faint))
            .font(font(13.5))
            .frame(Frame::NONE)
            .margin(vec2(0.0, 0.0))
            .align(Align2::LEFT_CENTER)
            .desired_width(field.width()),
    ).with_edit_menu();
    if t.widget_style == WidgetStyle::Adwaita {
        focus_ring(ui, t, &resp, rect);
    } else if resp.has_focus() {
        ui.painter().rect_stroke(rect, r, Stroke::new(1.0, t.accent.gamma_multiply(0.6)), StrokeKind::Inside);
    }
    if !value.is_empty() {
        let c = pos2(rect.right() - 20.0, rect.center().y);
        let x = ui.interact(Rect::from_center_size(c, Vec2::splat(20.0)), resp.id.with("clear"), Sense::click());
        ui.painter().text(c, Align2::CENTER_CENTER, crate::icons::X, font(12.0), if x.hovered() { t.text } else { t.text_faint });
        if x.clicked() {
            value.clear();
        }
    }
    resp
}

/// Labeled text input used on forms.
pub fn field(ui: &mut Ui, t: &Theme, label: &str, value: &mut String, password: bool) -> Response {
    ui.label(text_medium(label, 12.5, t.text_dim));
    ui.add_space(-2.0);
    let resp = ui.add(
        egui::TextEdit::singleline(value)
            .password(password)
            .font(font(15.0))
            .desired_width(f32::INFINITY)
            .margin(if t.widget_style == WidgetStyle::Adwaita { vec2(9.0, 7.0) } else { vec2(12.0, 10.0) }),
    ).with_edit_menu();
    focus_ring(ui, t, &resp, resp.rect);
    resp
}

// ---------- people ----------

/// Round avatar with an optional presence dot.
pub fn avatar(ui: &mut Ui, t: &Theme, url: &str, size: f32, status: Option<Color32>) -> Response {
    let size = finite_non_neg(size);
    avatar_rounded(ui, t, url, size, status, CornerRadius::same((size / 2.0) as u8))
}

/// Like [`avatar`], with its own corner rounding (e.g. the theme's, to sit
/// inside a button).
pub fn avatar_rounded(ui: &mut Ui, t: &Theme, url: &str, size: f32, status: Option<Color32>, radius: CornerRadius) -> Response {
    let size = finite_non_neg(size);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    if !paint_cover(ui, rect, url, radius) {
        ui.painter().rect_filled(rect, radius, t.surface_hover);
    }
    if let Some(c) = status {
        let r = (size * 0.14).max(4.0);
        let center = rect.right_bottom() - Vec2::splat(r * 0.9);
        ui.painter().circle_filled(center, r + 2.0, t.chrome);
        ui.painter().circle_filled(center, r, c);
    }
    resp
}

// ---------- games ----------

/// Library capsule (2:3) with hover lift and installed marker.
pub fn game_tile(ui: &mut Ui, t: &Theme, url: &str, fallback_url: &str, title: &str, installed: bool, size: Vec2) -> Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        // Load tiles up to a screen above and below ahead of time, so they
        // are ready when scrolled to (and stay loaded while close by).
        let clip = ui.clip_rect();
        if clip.expand2(vec2(0.0, clip.height())).intersects(rect) {
            prefetch_first(ui, &[url, fallback_url], size);
        }
        return resp;
    }
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.15);
    let r = t.corner_small();
    let img = rect.expand(hover * 3.0);
    if hover > 0.0 {
        ui.painter().rect_filled(img.translate(vec2(0.0, 8.0 * hover)), r, Color32::from_black_alpha((90.0 * hover) as u8));
    }
    if !paint_cover_first(ui, img, &[url, fallback_url], r) {
        placeholder(ui, t, img, title, r);
    }
    let p = ui.painter();
    if !installed {
        p.rect_filled(img, r, Color32::from_black_alpha(90));
    }
    if hover > 0.0 {
        p.rect_stroke(img, r, Stroke::new(1.5, t.accent.gamma_multiply(hover)), StrokeKind::Outside);
    }
    if installed {
        let c = img.left_bottom() + vec2(14.0, -14.0);
        p.circle_filled(c, 7.0, Color32::from_black_alpha(160));
        p.circle_filled(c, 4.0, t.play);
    }
    focus_ring(ui, t, &resp, rect);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Price with an optional discount badge and struck-through original.
pub fn price_tag(ui: &mut Ui, t: &Theme, label: &str, original: Option<&str>, discount: u8) {
    if discount == 0 {
        ui.label(text_semibold(label, 14.0, t.text));
        return;
    }
    // Like Steam: a green "-10%" block joined to a dark block with the old
    // price struck through above the new one.
    let pct = ui.painter().layout_no_wrap(format!("-{discount}%"), font_bold(17.0), Color32::from_rgb(0xBE, 0xEE, 0x11));
    let new = ui.painter().layout_no_wrap(label.to_string(), font_semibold(14.0), t.text);
    let old = original.map(|o| ui.painter().layout_no_wrap(o.to_string(), font(11.0), t.text_faint));
    let h = 36.0;
    let pct_w = pct.size().x + 16.0;
    let price_w = new.size().x.max(old.as_ref().map(|g| g.size().x).unwrap_or(0.0)) + 16.0;
    let (rect, _) = ui.allocate_exact_size(vec2(pct_w + price_w, h), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    let left = Rect::from_min_size(rect.min, vec2(pct_w, h));
    let right = Rect::from_min_max(egui::pos2(left.right(), rect.top()), rect.max);
    let r = CornerRadius::same(3);
    p.rect_filled(left, CornerRadius { nw: r.nw, sw: r.sw, ne: 0, se: 0 }, t.discount);
    p.rect_filled(right, CornerRadius { nw: 0, sw: 0, ne: r.ne, se: r.se }, Color32::from_black_alpha(140));
    p.galley(left.center() - pct.size() / 2.0, pct, Color32::from_rgb(0xBE, 0xEE, 0x11));
    match old {
        Some(old) => {
            let x = right.right() - 8.0;
            let top = egui::pos2(x - old.size().x, right.top() + 3.0);
            let strike_y = top.y + old.size().y / 2.0;
            let old_w = old.size().x;
            p.galley(top, old, t.text_faint);
            p.line_segment([egui::pos2(top.x - 1.0, strike_y), egui::pos2(top.x + old_w + 1.0, strike_y)], Stroke::new(1.0, t.text_faint));
            p.galley(egui::pos2(x - new.size().x, right.bottom() - 3.0 - new.size().y), new, t.text);
        }
        None => {
            p.galley(right.center() - new.size() / 2.0, new, t.text);
        }
    }
}

// ---------- layout helpers ----------

/// A centered column at most `max` wide with at least `pad` on each side.
pub fn centered<R>(ui: &mut Ui, max: f32, pad: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let avail = finite_non_neg(ui.available_width());
    let max = finite_non_neg(max);
    let pad = finite_non_neg(pad);
    let width = (avail - pad * 2.0).min(max).max(100.0);
    let left = ((avail - width) / 2.0).max(0.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(left);
        ui.vertical(|ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            add(ui)
        })
        .inner
    })
    .inner
}

pub fn page_title(ui: &mut Ui, t: &Theme, title: &str, subtitle: Option<&str>) {
    ui.label(text_bold(title, 28.0, t.text));
    if let Some(s) = subtitle {
        ui.label(text(s, 14.0, t.text_dim));
    }
    ui.add_space(14.0);
}

/// Section header; returns true if the action link was clicked.
pub fn section(ui: &mut Ui, t: &Theme, title: &str, action: Option<&str>) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.label(text_bold(title, 18.0, t.text));
        if let Some(a) = action {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let r = ui.add(egui::Label::new(text_medium(a, 13.0, t.text_dim)).sense(Sense::click()));
                if r.hovered() {
                    ui.painter().hline(r.rect.x_range(), r.rect.bottom(), Stroke::new(1.0, t.text_dim));
                }
                clicked = r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            });
        }
    });
    ui.add_space(6.0);
    clicked
}

/// Label that heads a group in a list, NEVKO style: sentence case and a
/// middle dot before the count ("In game · 6"), never shouted in capitals.
pub fn caption(ui: &mut Ui, t: &Theme, s: &str) {
    ui.label(caption_text(t, s));
}

pub fn caption_text(t: &Theme, s: &str) -> RichText {
    let replaced: Cow<'_, str> = if s.contains(" — ") {
        Cow::Owned(s.replace(" — ", " · "))
    } else {
        Cow::Borrowed(s)
    };
    text_semibold(sentence_case(&replaced), 12.5, t.text_dim)
}

/// "YOUR FRIEND CODE" -> "Your friend code". Text with any lowercase letter
/// is left alone, so names and mixed-case labels keep their spelling.
pub fn sentence_case(s: &str) -> String {
    if s.chars().any(char::is_lowercase) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut first = true;
    for c in s.chars() {
        if first && c.is_alphabetic() {
            out.push(c);
            first = false;
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

pub fn stat(ui: &mut Ui, t: &Theme, label: &str, value: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(text_medium(label, 12.0, t.text_faint));
        ui.label(text_semibold(value, 15.0, t.text));
    });
}

pub fn loading(ui: &mut Ui, t: &Theme, label: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(60.0);
        ui.add(egui::Spinner::new().size(28.0).color(t.accent));
        ui.add_space(10.0);
        ui.label(text(label, 14.0, t.text_dim));
    });
}

pub fn empty(ui: &mut Ui, t: &Theme, icon: &str, title: &str, body: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(70.0);
        ui.label(text(icon, 44.0, t.text_faint));
        ui.add_space(8.0);
        ui.label(text_semibold(title, 18.0, t.text));
        ui.label(text(body, 14.0, t.text_dim));
    });
}

/// Thin progress bar.
pub fn progress(ui: &mut Ui, t: &Theme, value: f32, width: f32) {
    // Never negative or non-finite: egui aborts on negative/NaN sizes.
    let width = finite_non_neg(width);
    let fraction = finite_fraction(value);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(3), t.raised);
    let fill = Rect::from_min_size(rect.min, vec2(rect.width() * fraction, rect.height()));
    ui.painter().rect_filled(fill, CornerRadius::same(3), t.accent);
}

/// The Aurora mark, tinted with the theme's text color.
pub fn logo(ui: &mut Ui, t: &Theme, size: f32) -> Response {
    let size = finite_non_neg(size);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    egui::Image::from_bytes(crate::brand::LOGO_URI, crate::brand::LOGO_SVG).tint(t.text).paint_at(ui, rect);
    resp
}

// ---------- choices ----------

/// Indicator + label row shared by [`radio`] and [`check`].
fn choice_row(ui: &mut Ui, label: impl Into<egui::WidgetText>, paint: impl FnOnce(&egui::Painter, Rect, f32)) -> Response {
    let galley = label.into().into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body);
    let size = vec2(18.0 + 10.0 + galley.size().x, galley.size().y.max(18.0) + 6.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    let mark = Rect::from_center_size(egui::pos2(rect.left() + 9.0, rect.center().y), Vec2::splat(18.0));
    paint(ui.painter(), mark, hover);
    let color = ui.visuals().text_color();
    ui.painter().galley(egui::pos2(mark.right() + 10.0, rect.center().y - galley.size().y / 2.0), galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A clearly visible radio button.
pub fn radio(ui: &mut Ui, t: &Theme, selected: bool, label: impl Into<egui::WidgetText>) -> Response {
    choice_row(ui, label, |p, r, hover| {
        let ring = if selected { t.accent } else { mix(t.text_faint, t.text_dim, hover) };
        p.circle_filled(r.center(), 9.0, t.raised);
        p.circle_stroke(r.center(), 8.5, Stroke::new(1.6, ring));
        if selected {
            p.circle_filled(r.center(), 4.5, t.accent);
        }
    })
}

/// Radio button that sets `current` to `value` when clicked.
pub fn radio_value<V: PartialEq>(ui: &mut Ui, t: &Theme, current: &mut V, value: V, label: impl Into<egui::WidgetText>) -> Response {
    let mut r = radio(ui, t, *current == value, label);
    if r.clicked() && *current != value {
        *current = value;
        r.mark_changed();
    }
    r
}

/// A clearly visible checkbox.
pub fn check(ui: &mut Ui, t: &Theme, on: &mut bool, label: impl Into<egui::WidgetText>) -> Response {
    let state = *on;
    let mut r = choice_row(ui, label, |p, r, hover| {
        let rr = CornerRadius::same(4);
        if state {
            p.rect_filled(r, rr, t.accent);
            let s = Stroke::new(2.0, t.on_accent);
            let a = egui::pos2(r.left() + 4.5, r.center().y + 0.5);
            let b = egui::pos2(r.left() + 7.8, r.bottom() - 5.0);
            let c = egui::pos2(r.right() - 4.0, r.top() + 5.0);
            p.line_segment([a, b], s);
            p.line_segment([b, c], s);
        } else {
            p.rect_filled(r, rr, t.raised);
            p.rect_stroke(r, rr, Stroke::new(1.6, mix(t.text_faint, t.text_dim, hover)), StrokeKind::Inside);
        }
    });
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r
}

/// A chip with a small picture (a game icon, an avatar) before the label.
pub fn image_chip(ui: &mut Ui, t: &Theme, image: Option<&str>, label: &str, selected: bool) -> Response {
    // A 38 px control with a 28 px picture: big enough to tell games apart.
    let galley = ui.painter().layout_no_wrap(label.to_string(), font_medium(13.5), Color32::PLACEHOLDER);
    let (h, pic) = (38.0, 28.0);
    let lead = if image.is_some() { 5.0 + pic + 10.0 } else { 14.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(lead + galley.size().x + 14.0, h), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let r = t.corner_small();
    let p = ui.painter();
    let fill = if selected { active_fill(t) } else { mix(t.raised, t.surface_hover, hover) };
    p.rect_filled(rect, r, fill);
    if let Some(url) = image {
        let img = Rect::from_min_size(egui::pos2(rect.left() + 5.0, rect.center().y - pic / 2.0), Vec2::splat(pic));
        let ir = CornerRadius::same(r.nw.saturating_sub(2).max(3));
        if !paint_cover(ui, img, url, ir) {
            skeleton(ui, t, img, ir);
        }
    }
    let color = if selected { if t.widget_style == WidgetStyle::Adwaita { t.text } else { t.accent_text() } } else { mix(t.text_dim, t.text, hover) };
    ui.painter().galley(egui::pos2(rect.left() + lead, rect.center().y - galley.size().y / 2.0), galley, color);
    focus_ring(ui, t, &resp, rect);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ---------- Steam markup ----------

/// Lay out Steam's mix of BBCode and simple HTML (item descriptions, bios):
/// `[color=#ff9800]…[/color]`, `[b]`, `[i]`, `[u]`, `[url=…]…[/url]`,
/// `<br>`, `<font color="…">`. Unknown tags are dropped, text is kept.
pub fn markup(text: &str, size: f32, color: Color32, wrap_width: f32) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap_width;
    let mut colors: Vec<Color32> = vec![color];
    let (mut bold_on, mut italic, mut underline) = (0u32, 0u32, 0u32);
    let parse_color = |v: &str| -> Option<Color32> {
        let v = v.trim().trim_matches(|c| c == '"' || c == '\'').trim_start_matches('#');
        let n = u32::from_str_radix(v.get(..6)?, 16).ok()?;
        Some(Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
    };
    let push = |job: &mut LayoutJob, s: &str, colors: &[Color32], b: u32, i: u32, u: u32| {
        if s.is_empty() {
            return;
        }
        let c = *colors.last().unwrap_or(&color);
        let mut f = TextFormat { font_id: if b > 0 { font_semibold(size) } else { font(size) }, color: c, italics: i > 0, ..Default::default() };
        if u > 0 {
            f.underline = Stroke::new(1.0, c);
        }
        job.append(&decode_entities(s), 0.0, f);
    };
    let mut rest = text;
    while !rest.is_empty() {
        let next = rest.find(['[', '<']);
        let Some(at) = next else {
            push(&mut job, rest, &colors, bold_on, italic, underline);
            break;
        };
        push(&mut job, &rest[..at], &colors, bold_on, italic, underline);
        let close_ch = if rest[at..].starts_with('[') { ']' } else { '>' };
        let Some(end) = rest[at..].find(close_ch) else {
            push(&mut job, &rest[at..], &colors, bold_on, italic, underline);
            break;
        };
        let tag = &rest[at + 1..at + end];
        let lower = tag.to_ascii_lowercase();
        let name = lower.trim_start_matches('/').split(['=', ' ']).next().unwrap_or_default().to_string();
        let closing = lower.starts_with('/');
        let known = matches!(name.as_str(), "color" | "font" | "b" | "strong" | "i" | "em" | "u" | "url" | "a" | "br" | "p" | "h1" | "h2" | "h3" | "list" | "li" | "*" | "span" | "div" | "img" | "noparse" | "hr" | "strike" | "spoiler" | "quote" | "code");
        if !known {
            // Not a tag: keep the bracket as text.
            push(&mut job, &rest[at..at + 1], &colors, bold_on, italic, underline);
            rest = &rest[at + 1..];
            continue;
        }
        match (name.as_str(), closing) {
            ("color" | "font", false) => {
                let value = tag.split_once('=').map(|x| x.1).unwrap_or_default();
                let value = value.trim_start_matches("color=").trim_start_matches("\"").to_string();
                colors.push(parse_color(&value).unwrap_or(*colors.last().unwrap_or(&color)));
            }
            ("color" | "font", true) => {
                if colors.len() > 1 {
                    colors.pop();
                }
            }
            ("b" | "strong" | "h1" | "h2" | "h3", false) => bold_on += 1,
            ("b" | "strong", true) => bold_on = bold_on.saturating_sub(1),
            ("h1" | "h2" | "h3", true) => {
                bold_on = bold_on.saturating_sub(1);
                push(&mut job, "\n", &colors, 0, 0, 0);
            }
            ("i" | "em", false) => italic += 1,
            ("i" | "em", true) => italic = italic.saturating_sub(1),
            ("u", false) => underline += 1,
            ("u", true) => underline = underline.saturating_sub(1),
            ("br" | "p" | "li" | "*" | "hr", _) | ("div", true) => push(&mut job, "\n", &colors, 0, 0, 0),
            _ => {}
        }
        rest = &rest[at + end + 1..];
    }
    job
}

fn decode_entities(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    Cow::Owned(
        s.replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&apos;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&nbsp;", " ")
            .replace("&amp;", "&"),
    )
}

/// Show Steam markup as a wrapped label.
pub fn markup_label(ui: &mut Ui, text: &str, size: f32, color: Color32) -> Response {
    let job = markup(text, size, color, ui.available_width());
    ui.label(job)
}

#[cfg(test)]
mod markup_tests {

    #[test]
    fn animation_decoder_slots_are_bounded_and_reusable() {
        let mut slots: Vec<_> = (0..4).map(|_| super::AnimationDecodeSlot::acquire(1).unwrap()).collect();
        assert!(super::AnimationDecodeSlot::acquire(1).is_none());
        drop(slots.pop());
        assert!(super::AnimationDecodeSlot::acquire(1).is_some());
        drop(slots);
        assert!(super::AnimationDecodeSlot::acquire(super::MAX_ANIMATION_SOURCE + 1).is_none());
        let a = super::AnimationDecodeSlot::acquire(super::MAX_ANIMATION_SOURCE).unwrap();
        let b = super::AnimationDecodeSlot::acquire(super::MAX_ANIMATION_SOURCE).unwrap();
        assert!(super::AnimationDecodeSlot::acquire(1).is_none());
        drop((a, b));
        assert!(super::AnimationDecodeSlot::acquire(1).is_some());
    }

    #[test]
    fn animation_decodes_lossy_webp_frames() {
        // Two 8x8 frames, red and blue, encoded as VP8 chunks.
        let bytes = b"\
            \x52\x49\x46\x46\xc0\x00\x00\x00\x57\x45\x42\x50\x56\x50\x38\x58\
            \x0a\x00\x00\x00\x02\x00\x00\x00\x07\x00\x00\x07\x00\x00\x41\x4e\
            \x49\x4d\x06\x00\x00\x00\xff\xff\xff\xff\x00\x00\x41\x4e\x4d\x46\
            \x48\x00\x00\x00\x00\x00\x00\x00\x00\x00\x07\x00\x00\x07\x00\x00\
            \x64\x00\x00\x02\x56\x50\x38\x20\x30\x00\x00\x00\xd0\x01\x00\x9d\
            \x01\x2a\x08\x00\x08\x00\x02\x00\x34\x25\xa0\x02\x74\xba\x01\xf8\
            \x00\x03\xb0\x00\xfe\xf0\xe8\xf7\xff\x20\xb9\x61\x75\xc8\xd7\xff\
            \x20\x3f\xe4\x07\xfc\x80\xff\xf8\xf2\x00\x00\x00\x41\x4e\x4d\x46\
            \x44\x00\x00\x00\x00\x00\x00\x00\x00\x00\x07\x00\x00\x07\x00\x00\
            \x64\x00\x00\x00\x56\x50\x38\x20\x2c\x00\x00\x00\x94\x01\x00\x9d\
            \x01\x2a\x08\x00\x08\x00\x00\x00\x34\x25\xa0\x02\x74\xba\x00\x03\
            \x98\x00\xfe\xf9\x93\x6f\xff\x90\x1f\xff\x90\x1f\xff\x90\x1f\xff\
            \x20\x3f\xe2\x17\x7b\x20\x30\x00";
        assert!(super::is_animation(bytes));
        let (frames, delays) = super::decode_apng(bytes).unwrap();
        assert_eq!(delays, [100, 100]);
        assert!(frames[0].pixels[0].r() > 200);
        assert!(frames[1].pixels[0].b() > 200);
    }

    #[test]
    fn animation_rejects_oversized_canvas() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            let image = image::RgbaImage::from_pixel(4097, 1, image::Rgba([0, 0, 0, 255]));
            encoder.encode_frame(image::Frame::new(image)).unwrap();
        }
        assert!(super::decode_apng(&bytes).is_none());
    }
    /// Deterministic stand-in for a worker's publish boundary: use decoded
    /// images and the exact generation mailbox, never fabricated texture IDs.
    fn seed_animation(ctx: &egui::Context, url: &str, body: super::Apng) -> std::sync::Weak<super::AnimationMailbox> {
        let cache = super::animation_cache(ctx);
        let entry = super::AnimationEntry::default();
        let ticket = std::sync::Arc::downgrade(&entry.mailbox);
        assert!(super::publish_animation(&ticket, body));
        cache.0.lock().unwrap().entries.insert((ctx.viewport_id(), url.into()), entry);
        ticket
    }

    #[test]
    fn animation_state_repaints_and_loops_after_completion() {
        let ctx = egui::Context::default();
        let mut frame_textures = crate::test_textures::FrameTextures::default();
        let url = "test-animation-loop-state";
        let images: Vec<_> = [egui::Color32::RED, egui::Color32::BLUE].into_iter()
            .map(|color| egui::ColorImage::filled([2, 2], color)).collect();
        let textures: Vec<_> = images.iter().map(|image| {
            ctx.load_texture("loop-frame", image.clone(), egui::TextureOptions::LINEAR)
        }).collect();
        let ids: Vec<_> = textures.iter().map(|t| t.id()).collect();
        let cache = super::animation_cache(&ctx);
        let frames = textures.into_iter().enumerate().map(|(index, texture)| super::AnimationFrame {
            index, texture, used_frame: 0,
        }).collect();
        cache.0.lock().unwrap().entries.insert((ctx.viewport_id(), url.into()), super::AnimationEntry {
            body: super::Apng::Decoded(images, vec![100, 100], true),
            frames, ..Default::default()
        });
        let mut seen = Vec::new();
        for time in [0.0, 0.1, 0.2, 0.3] {
            let input = egui::RawInput { time: Some(time), ..Default::default() };
            let mut output = ctx.run_ui(input, |_ui| {
                let Ok(egui::load::TexturePoll::Ready { texture }) = super::animation_texture(&ctx, url, egui::load::Bytes::Static(&[]), true, 240.0) else {
                    panic!("expected a ready animation frame");
                };
                seen.push(texture.id);
            });
            frame_textures.with_frame(&mut output, |frame, output| {
                assert!(output.viewport_output[&egui::ViewportId::ROOT].repaint_delay <= std::time::Duration::from_millis(100));
                let id = *seen.last().expect("real animation texture");
                let color = if id == ids[0] { egui::Color32::RED } else { egui::Color32::BLUE };
                let image = frame.image(id).expect("loop texture resident");
                assert_eq!(image.size, [2, 2]);
                assert_eq!(image.pixels.as_slice(), &[color; 4]);
            });
        }
        assert_eq!(seen, [ids[0], ids[1], ids[0], ids[1]]);
        ctx.forget_image(url);
        assert!(cache.0.lock().unwrap().entries.is_empty());
        let mut output = ctx.run_ui(Default::default(), |_| {});
        frame_textures.with_frame(&mut output, |frame, output| {
            for id in &ids {
                assert!(output.textures_delta.free.contains(id));
                assert!(frame.image(*id).is_some());
            }
        });
        assert!(ids.iter().all(|&id| frame_textures.image(id).is_none()));
    }

    #[test]
    fn avatar_animation_context_trim_and_frame_budget() {
        use egui::{Color32, TextureId, load::{Bytes, TexturePoll}};
        let a = egui::Context::default();
        let b = egui::Context::default();
        let url = "bytes://avatar-same-url.gif";
        // Decoder exercises a long timeline of full-size animated frames;
        // these synthetic colors do not use any account's cached bytes.
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            for i in 0..80 {
                let image = image::RgbaImage::from_pixel(256, 256, image::Rgba([i as u8 * 3, 20, 50, 255]));
                encoder.encode_frame(image::Frame::from_parts(image, 0, 0, image::Delay::from_numer_denom_ms(30, 1))).unwrap();
            }
        }
        let (images, delays) = super::decode_apng(&gif).expect("valid long GIF");
        assert_eq!(delays.iter().sum::<u32>(), 2400);
        assert!(images.len() < 80 && images.len() > 1);
        assert!(images.iter().map(super::animation_image_bytes).sum::<usize>() <= super::ANIMATION_DECODED_BYTES);
        // Distinct independently published decoded pixels for the same URL;
        // two fresh egui managers may use exactly the same numeric id.
        let other_images: Vec<_> = images.iter()
            .map(|image| egui::ColorImage::filled(image.size, Color32::from_rgb(255, 0, 255))).collect();
        let expected_a = images[0].clone();
        let expected_b = other_images[0].clone();
        assert_ne!(expected_a.pixels, expected_b.pixels);
        let other = seed_animation(&b, url, super::Apng::Decoded(other_images, delays.clone(), true));
        let old = seed_animation(&a, url, super::Apng::Decoded(images, delays, true));
        a.include_bytes(url, gif.clone());
        b.include_bytes(url, gif.clone());
        let ca = super::animation_cache(&a);
        let cb = super::animation_cache(&b);
        assert!(!std::sync::Arc::ptr_eq(&ca, &cb));
        let mut a_textures = crate::test_textures::FrameTextures::default();
        let mut b_textures = crate::test_textures::FrameTextures::default();
        let mut saved = Vec::new();
        for (ctx, cache, textures, expected) in [(&a, &ca, &mut a_textures, &expected_a),
            (&b, &cb, &mut b_textures, &expected_b)] {
            let mut output = ctx.run_ui(egui::RawInput { time: Some(0.0), ..Default::default() }, |ui| {
                let rect = egui::Rect::from_min_size(ui.min_rect().min, egui::vec2(32.0, 32.0));
                assert!(super::paint_cover_animated(ui, rect, url, egui::CornerRadius::ZERO, 24.0));
                let state = cache.0.lock().unwrap();
                let entry = &state.entries[&(egui::ViewportId::ROOT, url.into())];
                assert_eq!(entry.frames.len(), 1, "never upload the entire decoded animation");
                saved.push(entry.frames[0].texture.id());
                assert!(state.gpu_bytes() <= super::ANIMATION_FRAME_BYTES);
            });
            textures.with_frame(&mut output, |frame, output| {
                let id = *saved.last().unwrap();
                assert!(output.textures_delta.set.contains_key(&id));
                let image = frame.image(id).expect("actual animation upload");
                assert_eq!(image.size, expected.size);
                assert_eq!(image.pixels, expected.pixels);
                assert!(ctx.tessellate(output.shapes.clone(), output.pixels_per_point).iter().any(|p|
                    matches!(&p.primitive, egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == id)));
            });
        }
        // Both fresh managers allocate the same actual numeric id in this fixture.
        // Distinct resident pixels and separate retirement, not ids, prove isolation.
        assert_eq!(saved[0], saved[1], "fixture deliberately exercises colliding manager-local ids");
        // No numeric-id inequality: the actual resident bytes and distinct
        // caches are the isolation proof, including coincident Managed ids.
        assert!(a.tex_manager().read().meta(saved[0]).is_some());
        assert!(b.tex_manager().read().meta(saved[1]).is_some());
        assert_eq!(a_textures.image(saved[0]).unwrap().pixels, expected_a.pixels);
        assert_eq!(b_textures.image(saved[1]).unwrap().pixels, expected_b.pixels);

        for time in [0.1, 0.2, 0.4, 0.6, 0.8, 1.0] {
            let mut output = a.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| {
                let rect = egui::Rect::from_min_size(ui.min_rect().min, egui::vec2(32.0, 32.0));
                assert!(super::paint_cover_animated(ui, rect, url, egui::CornerRadius::ZERO, 24.0));
                let state = ca.0.lock().unwrap();
                assert!(state.gpu_bytes() <= 2 * super::ANIMATION_FRAME_BYTES);
                assert!(state.uploads[&egui::ViewportId::ROOT].count <= 1);
            });
            a_textures.with_frame(&mut output, |frame, output| {
                let state = ca.0.lock().unwrap();
                // HashMap::keys yields &TextureId; filter receives &&TextureId.
                let animation_updates = output.textures_delta.set.keys()
                    .filter(|&&id| state.entries.values().any(|entry| entry.frames.iter().any(|f| f.texture.id() == id)))
                    .count();
                assert!(animation_updates <= 1);
                for entry in state.entries.values() {
                    let super::Apng::Decoded(images, ..) = &entry.body else {continue};
                    for resident in &entry.frames {
                        let image = frame.image(resident.texture.id()).expect("live cached animation frame");
                        assert_eq!(image.size, images[resident.index].size);
                        assert_eq!(image.pixels, images[resident.index].pixels);
                    }
                }
            });
            assert_eq!(b_textures.image(saved[1]).unwrap().pixels, expected_b.pixels);
        }

        // Retire A while a worker has already upgraded its old weak ticket.
        // The delayed publication can write only the orphan; B remains live.
        let orphan = old.upgrade().unwrap();
        a.forget_all_images();
        assert!(ca.0.lock().unwrap().entries.is_empty());
        assert!(super::publish_animation(&old, super::Apng::Decoded(
            vec![egui::ColorImage::filled([1, 1], Color32::RED)], vec![100], true,
        )));
        let fresh = seed_animation(&a, url, super::Apng::Decoded(
            vec![egui::ColorImage::filled([256, 256], Color32::GREEN)], vec![100], true,
        ));
        assert!(!std::sync::Weak::ptr_eq(&old, &fresh));
        drop(orphan);
        assert!(old.upgrade().is_none());
        assert!(other.upgrade().is_some());
        assert!(a.tex_manager().read().meta(saved[0]).is_none());

        // Simultaneously request six maximum-size synthetic frames during
        // each real run_ui frame, including repeated polls in the same frame.
        let urls = ["bytes://budget1", "bytes://budget2", "bytes://budget3",
                    "bytes://budget4", "bytes://budget5", url];
        for u in urls.iter().copied().filter(|u| *u != url) {
            seed_animation(&a, u, super::Apng::Decoded(
                vec![egui::ColorImage::filled([256, 256], Color32::YELLOW)], vec![100], true,
            ));
        }
        let mut uploaded: std::collections::HashSet<TextureId> = Default::default();
        for time in [1.1, 1.2, 1.3] {
            let mut output = a.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |_ui| {
                for _ in 0..2 {
                    for u in urls {
                        if let Ok(TexturePoll::Ready { texture }) = super::animation_texture(&a, u, Bytes::Static(&[]), true, 24.0) {
                            uploaded.insert(texture.id);
                        }
                    }
                    let state = ca.0.lock().unwrap();
                    let budget = &state.uploads[&egui::ViewportId::ROOT];
                    assert!(budget.count <= super::ANIMATION_UPLOAD_COUNT);
                    assert!(budget.bytes <= super::ANIMATION_UPLOAD_BYTES);
                    assert!(state.cpu_bytes() <= super::ANIMATION_RESIDENT_CPU_BYTES);
                    assert!(state.gpu_bytes() <= super::ANIMATION_RESIDENT_GPU_BYTES);
                }
            });
            a_textures.with_frame(&mut output, |frame, output| {
                if time == 1.1 {
                    assert_eq!(uploaded.len(), super::ANIMATION_UPLOAD_COUNT);
                    assert!(output.textures_delta.free.contains(&saved[0]));
                    assert!(frame.image(saved[0]).is_some(), "old upload exists until this frame's free");
                }
                for &id in &uploaded {
                    let image = frame.image(id).expect("actually uploaded budgeted frame");
                    assert_eq!(image.size, [256, 256]);
                    assert!(image.pixels.iter().all(|p| *p == Color32::YELLOW || *p == Color32::GREEN));
                }
            });
            assert!(a_textures.image(saved[0]).is_none());
            assert_eq!(b_textures.image(saved[1]).unwrap().pixels, expected_b.pixels);
        }
        assert_eq!(uploaded.len(), urls.len(), "FIFO must eventually serve the later consumers");
        // Offscreen/replaced view, no paint of the old consumer: end-pass
        // removes tickets and textures immediately (without a further load).
        let mut output = a.run_ui(Default::default(), |_ui| {});
        a_textures.with_frame(&mut output, |frame, output| {
            assert!(ca.0.lock().unwrap().entries.is_empty());
            assert!(fresh.upgrade().is_none());
            assert!(uploaded.iter().all(|id| output.textures_delta.free.contains(id)));
            assert!(uploaded.iter().all(|&id| frame.image(id).is_some()));
        });
        assert!(uploaded.iter().all(|&id| a_textures.image(id).is_none()));
        assert!(other.upgrade().is_some());
        assert_eq!(b_textures.image(saved[1]).unwrap().pixels, expected_b.pixels);
        b.forget_image(url);
        assert!(cb.0.lock().unwrap().entries.is_empty());
        assert!(other.upgrade().is_none());
        assert!(b.tex_manager().read().meta(saved[1]).is_none());
        let mut output = b.run_ui(Default::default(), |_| {});
        b_textures.with_frame(&mut output, |frame, output| {
            assert!(output.textures_delta.free.contains(&saved[1]));
            assert_eq!(frame.image(saved[1]).unwrap().pixels, expected_b.pixels);
        });
        assert!(b_textures.image(saved[1]).is_none());
    }

    #[test]
    fn avatar_animation_worker_generation_cancel_and_reenter() {
        fn gif(color: [u8; 4]) -> Vec<u8> {
            let mut bytes = Vec::new();
            {
                let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
                for _ in 0..2 {
                    encoder.encode_frame(image::Frame::from_parts(
                        image::RgbaImage::from_pixel(4, 4, image::Rgba(color)), 0, 0,
                        image::Delay::from_numer_denom_ms(100, 1),
                    )).unwrap();
                }
            }
            bytes
        }
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cache = super::animation_cache(&ctx);
        let url = "bytes://avatar-worker-generation.gif";
        let key = (egui::ViewportId::ROOT, url.to_owned());
        ctx.include_bytes(url, gif([255, 0, 0, 255]));
        let start = std::time::Instant::now();
        let ticket = loop {
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let rect = egui::Rect::from_min_size(ui.min_rect().min, egui::vec2(32.0, 32.0));
                super::paint_cover_animated(ui, rect, url, egui::CornerRadius::ZERO, 24.0);
            });
            textures.finish(&mut output);
            let state = cache.0.lock().unwrap();
            if let Some(entry) = state.entries.get(&key) {
                break std::sync::Arc::downgrade(&entry.mailbox);
            }
            drop(state);
            assert!(start.elapsed() < std::time::Duration::from_secs(3), "worker admission timed out");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let mut output = ctx.run_ui(Default::default(), |_ui| {});
        textures.finish(&mut output);
        assert!(cache.0.lock().unwrap().entries.is_empty(), "unmount retires in-flight generations");
        // A worker can have briefly upgraded the old weak mailbox just before
        // retirement. Once that publication leaves, no later reply may attach.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while ticket.strong_count() != 0 {
            assert!(std::time::Instant::now() < deadline, "retired mailbox kept alive");
            std::thread::yield_now();
        }
        assert!(!super::publish_animation(&ticket, super::Apng::Failed));
        ctx.forget_image(url);
        ctx.include_bytes(url, gif([0, 0, 255, 255]));
        let start = std::time::Instant::now();
        loop {
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let rect = egui::Rect::from_min_size(ui.min_rect().min, egui::vec2(32.0, 32.0));
                super::paint_cover_animated(ui, rect, url, egui::CornerRadius::ZERO, 24.0);
            });
            let ready = textures.with_frame(&mut output, |frame, _| {
                let state = cache.0.lock().unwrap();
                if let Some(entry) = state.entries.get(&key) {
                    assert!(!std::sync::Weak::ptr_eq(&ticket, &std::sync::Arc::downgrade(&entry.mailbox)));
                    assert!(!super::publish_animation(&ticket, super::Apng::Failed), "stale worker cannot affect the re-entry");
                    if let super::Apng::Decoded(images, _, true) = &entry.body {
                        assert!(images.iter().all(|image| image.pixels[0] == egui::Color32::BLUE));
                        assert!(!entry.frames.is_empty());
                        for resident in &entry.frames {
                            let image = frame.image(resident.texture.id()).expect("fresh animation frame must be uploaded");
                            assert_eq!(image.pixels, images[resident.index].pixels, "resident texture must match this generation");
                        }
                        return true;
                    }
                }
                false
            });
            if ready { break; }
            assert!(start.elapsed() < std::time::Duration::from_secs(3), "fresh local worker did not publish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        ctx.forget_all_images();
        assert!(cache.0.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn animation_keeps_valid_frames_before_a_damaged_trailer() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for i in 0..10 {
                let image = image::RgbaImage::from_pixel(4, 4, image::Rgba([i * 20, 0, 0, 255]));
                encoder.encode_frame(image::Frame::from_parts(image, 0, 0, image::Delay::from_numer_denom_ms(30, 1))).unwrap();
            }
        }
        bytes.truncate(bytes.len() - 5);
        let (images, delays) = super::decode_apng(&bytes).expect("valid earlier frames should survive");
        assert!(images.len() >= 8);
        assert!(delays.iter().sum::<u32>() >= 240);
    }

    #[test]
    fn animation_loops_only_after_full_duration() {
        let delays = [100, 200, 300];
        assert_eq!(super::frame_at(&delays, 0.0).0, 0);
        assert_eq!(super::frame_at(&delays, 0.15).0, 1);
        assert_eq!(super::frame_at(&delays, 0.599).0, 2);
        assert_eq!(super::frame_at(&delays, 0.6).0, 0);
        assert_eq!(super::frame_at(&delays, 0.75).0, 1);
    }

    #[test]
    fn long_gif_preserves_full_duration() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for i in 0..320 {
                let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([i as u8, 0, 0, 255]));
                encoder.encode_frame(image::Frame::from_parts(image, 0, 0, image::Delay::from_numer_denom_ms(10, 1))).unwrap();
            }
        }
        let mut preview_frames = 0;
        let (frames, delays) = super::decode_animation(&bytes, |frames, _| preview_frames = frames.len()).unwrap();
        assert_eq!(preview_frames, 156);
        assert!(frames.len() <= super::APNG_MAX_FRAMES);
        assert_eq!(delays.iter().sum::<u32>(), 3200);
        assert!(frames.last().unwrap().pixels[0].r() > 40);
    }

    #[test]
    fn workshop_gif_decodes_bounded_animated_frames() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                let image = image::RgbaImage::from_pixel(300, 400, image::Rgba(color));
                encoder.encode_frame(image::Frame::from_parts(image, 0, 0, image::Delay::from_numer_denom_ms(100, 1))).unwrap();
            }
        }
        let (frames, delays) = super::decode_apng(&bytes).unwrap();
        assert_eq!(frames.len(), 2);
        assert_ne!(frames[0].pixels[0], frames[1].pixels[0]);
        assert!(frames[0].size[0].max(frames[0].size[1]) <= super::APNG_MAX_SIDE as usize);
        assert_eq!(delays, [100, 100]);
    }

    #[test]
    fn mix_preserves_translucent_endpoints_and_premultiplied_midpoint() {
        let a = egui::Color32::from_rgba_premultiplied(20, 40, 60, 80);
        let b = egui::Color32::from_rgba_premultiplied(100, 120, 140, 160);
        assert_eq!(super::mix(a, b, 0.0), a);
        assert_eq!(super::mix(a, b, 1.0), b);
        assert_eq!(super::mix(a, b, 0.5), egui::Color32::from_rgba_premultiplied(60, 80, 100, 120));
        assert_eq!(super::mix(egui::Color32::from_rgb(20, 40, 60), egui::Color32::from_rgb(100, 120, 140), 0.5), egui::Color32::from_rgb(60, 80, 100));
    }

    #[test]
    fn adwaita_notification_badge_uses_destructive_fill() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::install_fonts(&ctx);
        let theme = crate::Theme::adwaita(true);
        theme.apply(&ctx);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            super::icon_button(ui, &theme, crate::icons::CHECK, "Notifications", false, 1);
        });
        textures.finish(&mut output);
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect.height() == 16.0 && rect.fill == egui::Color32::from_rgb(0xc0, 0x1c, 0x28))));
    }

    #[test]
    fn adwaita_shared_controls_have_native_minimum_height() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::install_fonts(&ctx);
        let theme = crate::Theme::adwaita(false);
        theme.apply(&ctx);
        let mut value = String::new();
        let mut enabled = false;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            assert_eq!(super::button(ui, &theme, None, "OK", super::Kind::Secondary, super::Size::Sm).rect.height(), 34.0);
            assert_eq!(super::icon_button(ui, &theme, crate::icons::CHECK, "OK", false, 0).rect.height(), 34.0);
            assert_eq!(super::toggle_chip(ui, &theme, "Enabled", &mut enabled).rect.height(), 34.0);
            assert_eq!(super::search(ui, &theme, &mut value, "Search", 200.0).rect.height(), 34.0);
        });
        textures.finish(&mut output);
    }

    #[test]
    fn reads_steam_markup() {
        let job = super::markup("Skin for [color=#ffdba5]Jacket[/color]. [b]Breaks[/b] into 1 x Cloth<br>Tradable", 12.0, egui::Color32::WHITE, 300.0);
        assert_eq!(job.text, "Skin for Jacket. Breaks into 1 x Cloth\nTradable");
        assert!(job.sections.iter().any(|s| s.format.color == egui::Color32::from_rgb(0xff, 0xdb, 0xa5)));
        // Brackets that aren't tags stay.
        assert_eq!(super::markup("[x] and [y]", 12.0, egui::Color32::WHITE, 100.0).text, "[x] and [y]");
    }

    #[test]
    fn finite_fraction_and_dimension_guards_clamp_non_finite_values() {
        assert_eq!(super::finite_fraction(f32::NAN), 0.0);
        assert_eq!(super::finite_fraction(f32::INFINITY), 0.0);
        assert_eq!(super::finite_fraction(f32::NEG_INFINITY), 0.0);
        assert_eq!(super::finite_fraction(-0.5), 0.0);
        assert_eq!(super::finite_fraction(0.42), 0.42);
        assert_eq!(super::finite_fraction(1.8), 1.0);

        assert_eq!(super::finite_non_neg(f32::NAN), 0.0);
        assert_eq!(super::finite_non_neg(f32::INFINITY), 0.0);
        assert_eq!(super::finite_non_neg(f32::NEG_INFINITY), 0.0);
        assert_eq!(super::finite_non_neg(-12.0), 0.0);
        assert_eq!(super::finite_non_neg(44.0), 44.0);

        let a = egui::Color32::from_rgb(10, 20, 30);
        let b = egui::Color32::from_rgb(100, 120, 140);
        assert_eq!(super::mix(a, b, f32::NAN), a);
        assert_eq!(super::mix(a, b, f32::INFINITY), a);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::install_fonts(&ctx);
        let theme = crate::Theme::default();
        theme.apply(&ctx);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            super::progress(ui, &theme, f32::NAN, 120.0);
            super::progress(ui, &theme, f32::INFINITY, f32::NAN);
            super::progress(ui, &theme, 0.5, f32::INFINITY);
        });
        textures.finish(&mut output);
        for shape in &output.shapes {
            if let egui::Shape::Rect(rect) = &shape.shape {
                assert!(rect.rect.width().is_finite() && rect.rect.width() >= 0.0);
                assert!(rect.rect.height().is_finite() && rect.rect.height() >= 0.0);
            }
        }
    }

    #[test]
    fn decode_entities_borrows_plain_text_without_allocating() {
        assert!(matches!(super::decode_entities("plain text"), std::borrow::Cow::Borrowed("plain text")));
        assert_eq!(super::decode_entities("A &amp; B &lt;3"), "A & B <3");
    }
}

/// Right-click menu for text fields, like Steam's: Cut, Copy, Paste.
/// They act on the field through egui's own clipboard commands, so
/// selections and the cursor behave exactly as with Ctrl+X/C/V.
pub trait EditMenu {
    fn with_edit_menu(self) -> Self;
}

impl EditMenu for Response {
    fn with_edit_menu(self) -> Self {
        if self.secondary_clicked() {
            // The commands go to the focused field: this one.
            self.request_focus();
        }
        self.context_menu(|ui| {
            ui.set_min_width(160.0);
            let mut cmd = None;
            if ui.button(i18n::tr("Cut")).clicked() {
                cmd = Some(egui::ViewportCommand::RequestCut);
            }
            if ui.button(i18n::tr("Copy")).clicked() {
                cmd = Some(egui::ViewportCommand::RequestCopy);
            }
            if ui.button(i18n::tr("Paste")).clicked() {
                cmd = Some(egui::ViewportCommand::RequestPaste);
            }
            if let Some(c) = cmd {
                self.request_focus();
                ui.ctx().send_viewport_cmd(c);
                ui.close();
            }
        });
        self
    }
}

/// Reserve space for a fixed-height row outside the viewport and its
/// one-screen prefetch margin.
pub fn skip_offscreen_row(ui: &mut Ui, height: f32) -> bool {
    let height = finite_non_neg(height);
    let clip = ui.clip_rect();
    let y = ui.next_widget_position().y;
    if y > clip.bottom() + clip.height() || y + height < clip.top() - clip.height() {
        ui.allocate_space(egui::vec2(ui.available_width(), height));
        true
    } else {
        false
    }
}

#[cfg(test)]
mod m48a_image_theme_tests {
    use super::*;

    fn raw(dpr: f32, events: Vec<egui::Event>) -> egui::RawInput {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(650.0, 540.0))),
            events,
            ..Default::default()
        };
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
        input
    }

    fn pointer(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn enter() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn check_focus(tile: bool) {
        for dpr in [1.42, 1.0] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            let theme = Theme::adwaita(true);
            theme.apply(&ctx);
            ctx.set_zoom_factor(1.25);
            let mut id = None;
            let mut target = Rect::NOTHING;
            for (index, events) in [vec![], vec![], vec![enter()]].into_iter().enumerate() {
                let mut output = ctx.run_ui(raw(dpr, events), |ui| {
                    let text = "A long installed collection title — director's edition";
                    let resp = if tile {
                        game_tile(ui, &theme, "", "", text, false, vec2(170.0, 230.0))
                    } else {
                        image_chip(ui, &theme, Some(""), text, false)
                    };
                    if index == 0 {
                        id = Some(resp.id);
                        resp.request_focus();
                    } else {
                        assert_eq!(Some(resp.id), id);
                        assert!(resp.has_focus());
                        assert!((ui.ctx().pixels_per_point() - dpr * 1.25).abs() < 0.01);
                        assert!(ui.clip_rect().contains_rect(resp.interact_rect));
                        assert_eq!(resp.rect, resp.interact_rect);
                        assert_eq!(resp.clicked(), index == 2);
                    }
                    target = resp.rect;
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                if index > 0 {
                    assert!(output.shapes.iter().any(|shape| matches!(
                        &shape.shape, egui::Shape::Rect(r) if r.rect == target.expand(2.0)
                            && r.stroke == Stroke::new(2.0, theme.accent)
                            && r.stroke_kind == StrokeKind::Outside
                    )), "no focus stroke for tile={tile} at DPR {dpr}");
                }
            }
        }
    }

    #[test]
    fn adwaita_image_chip_shows_focused_target_after_scaling() {
        check_focus(false);
    }

    #[test]
    fn adwaita_game_tile_shows_focused_target_after_scaling() {
        check_focus(true);
    }

    #[test]
    fn scaled_long_toggle_hit_matches_fill_and_disabled_icon_never_clicks() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let theme = Theme::adwaita(true);
        theme.apply(&ctx);
        ctx.set_zoom_factor(1.25);
        let mut is_on = false;
        let mut toggle = Rect::NOTHING;
        let mut disabled = Rect::NOTHING;
        for frame in 0..=7 {
            let events = match frame {
                2 | 3 => pointer(pos2(toggle.right() + 12.0, toggle.center().y), frame == 2),
                4 | 5 => pointer(pos2(toggle.right() - 2.0, toggle.center().y), frame == 4),
                6 | 7 => pointer(disabled.center(), frame == 6),
                _ => vec![],
            };
            let mut output = ctx.run_ui(raw(1.42, events), |ui| {
                let response = toggle_chip(ui, &theme, "Include all localized community item categories", &mut is_on);
                toggle = response.rect;
                assert_eq!(response.rect, response.interact_rect);
                assert_eq!(response.changed(), frame == 5, "toggle frame {frame}");
                let off = ui.add_enabled_ui(false, |ui| {
                    icon_button_sized(ui, &theme, crate::icons::CHECK, "Unavailable", false, 0, 38.0)
                }).inner;
                disabled = off.rect;
                assert!(!off.enabled() && !off.clicked());
                assert_eq!(disabled, off.interact_rect);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Rect(r) if r.rect == toggle && r.fill != Color32::TRANSPARENT
            )));
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text)
                    if text.galley.text() == crate::icons::CHECK
                    && disabled.contains_rect(text.galley.rect.translate(text.pos.to_vec2()))
            )), "disabled icon glyph must stay in its interaction allocation");
            assert_eq!(is_on, frame >= 5);
        }
    }
}
