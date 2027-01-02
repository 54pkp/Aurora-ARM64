//! Startup Movie artwork/geometry and managed cache status readout.
//! Existing C06 row identity, navigation, selection and preview dispatch
//! remain the sole action path.
use crate::bigpicture::startup_movie::owned_cache::{self, CacheStatus};
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Ui, Vec2, pos2, vec2};
use i18n::t;
use ui::icons;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MovieCard {
    Default,
    Owned(u64),
    OwnedCached(u64, CacheStatus, u64),
    Unavailable(u64),
    UnavailableCached(u64, u64),
}

impl MovieCard {
    pub(super) fn from_key(key: &str) -> Option<Self> {
        let suffix = row_suffix(key)?;
        if suffix == "default" {
            return Some(Self::Default);
        }
        let (verb, raw) = suffix.split_once('-')?;
        let id: u64 = raw.parse().ok()?;
        if id == 0 || raw != id.to_string() {
            return None;
        }
        match verb {
            "select" => {
                if let Some((status, hash)) = owned_cache::lookup_card_status(key) {
                    Some(Self::OwnedCached(id, status, hash))
                } else {
                    Some(Self::Owned(id))
                }
            }
            "unavailable" => match owned_cache::lookup_card_status(key) {
                Some((CacheStatus::CachedOnly, hash)) => Some(Self::UnavailableCached(id, hash)),
                _ => Some(Self::Unavailable(id)),
            },
            _ => None,
        }
    }

    pub(super) fn enabled(self) -> bool {
        !matches!(self, Self::Unavailable(_) | Self::UnavailableCached(..))
    }

    /// The optional current authenticated inventory must contain exactly this
    /// item and a sanctioned public thumbnail. Offline cached cards may use
    /// only their verified current-frame cached thumbnail receipt. Never
    /// resolve another account's inventory, a movie URL, or a network fetch.
    fn art(self, inventory: Option<&[model::ProfileItemChoice]>) -> Option<String> {
        let (id, offline_hash) = match self {
            Self::Default => return None,
            Self::Owned(id) | Self::Unavailable(id) => (id, None),
            Self::UnavailableCached(id, hash) => (id, Some(hash)),
            Self::OwnedCached(id, status, hash) => {
                (id, (status == CacheStatus::Downloaded).then_some(hash))
            }
        };
        let Some(inventory) = inventory else {
            let public = offline_hash.and_then(|hash| owned_cache::lookup_offline_thumbnail(id, hash))?;
            return Some(format!("{}{public}", crate::image_cache::CACHED_ART_PREFIX));
        };
        let mut matching = inventory.iter().filter(|item| item.id == id);
        let item = matching.next()?;
        if matching.next().is_some() { return None; }
        // This is the exact public poster from the live owned receipt. The
        // normal managed image loader probes its disk cache first, schedules
        // a bounded fetch on a cold miss, and memoizes pending/ready/failure.
        // Cache-only would strand a new item forever on a placeholder.
        crate::bigpicture::startup_movie::public_thumbnail(item)
    }

    pub(super) fn id(self) -> Option<u64> {
        match self {
            Self::Default => None,
            Self::Owned(id) | Self::OwnedCached(id, _, _)
            | Self::Unavailable(id) | Self::UnavailableCached(id, _) => Some(id),
        }
    }

    // The current exact cache row owns Cancel/Retry. A recent playback
    // failure is a separate runtime cooldown, not the status of a new
    // download attempt. Normalize only the presentation conflict; the
    // caller retains the original source and its expiry/repaint behavior.
    pub(super) fn presentation_source(self, source: crate::bigpicture::startup_movie::CardSourceStatus)
        -> crate::bigpicture::startup_movie::CardSourceStatus {
        use crate::bigpicture::startup_movie::CardSourceStatus;
        match (self, source) {
            (Self::OwnedCached(_, CacheStatus::Downloading | CacheStatus::Failed, _),
                CardSourceStatus::RecentFailure(_)) => CardSourceStatus::Unknown,
            (_, source) => source,
        }
    }

    pub(super) fn note(self, status: crate::bigpicture::startup_movie::CardSourceStatus) -> String {
        use crate::bigpicture::startup_movie::CardSourceStatus;
        if self == Self::Default {
            return t!("Default").into();
        }
        let cached_only = t!("Cached; this format isn't supported offline.");
        let status: String = match (self, self.presentation_source(status)) {
            (_, CardSourceStatus::RecentFailure(_)) => t!("Could not play startup movie.").into(),
            (Self::UnavailableCached(..), _)
            | (Self::OwnedCached(_, CacheStatus::CachedOnly, _), CardSourceStatus::Missing) => {
                cached_only.into()
            }
            (Self::Unavailable(_), _) | (_, CardSourceStatus::Missing) => t!("Unavailable: no verified playable startup movie.").into(),
            (Self::OwnedCached(_, cached, _), CardSourceStatus::Unknown) => match cached {
                CacheStatus::CachedOnly => cached_only.into(),
                CacheStatus::Downloaded => t!("Downloaded").into(),
                CacheStatus::Downloading => t!("Downloading").into(),
                CacheStatus::Failed => t!("Download failed").into(),
                CacheStatus::NotDownloaded => i18n::steam_loc_or("#Settings_Customization_StartupVideo_NotDownloaded", t!("Not downloaded")),
            },
            (_, CardSourceStatus::Unknown) => t!("Download status not confirmed").into(),
        };
        format!("{} · {}", i18n::steam_loc_or(
            "#Settings_Customization_StartupVideo_Type_PointsShop", "From Points Shop"), status)
    }
}

fn key_parts(key: &str) -> Option<(&str, &str)> {
    let (stamp, suffix) = key.strip_prefix("startup-movie-")?.split_once('-')?;
    (stamp.len() == 16 && stamp.bytes().all(|b| b.is_ascii_hexdigit())).then_some((stamp, suffix))
}

fn row_suffix(key: &str) -> Option<&str> { key_parts(key).map(|(_, suffix)| suffix) }

/// The existing explicit preview is not a movie-selection card. It retains
/// its C06 action and focus ID; only its right-side button face is changed.
pub(super) fn preview_key(key: &str) -> bool {
    row_suffix(key).and_then(|suffix| suffix.strip_prefix("preview-"))
        .is_some_and(|raw| raw.parse::<u64>().is_ok_and(|id| id != 0 && raw == id.to_string()))
}

/// Pair only an admitted adjacent select/preview for the same movie ID.
/// Their hashed witnesses deliberately differ (art versus exact source);
/// the original Act, fully scoped key and return token are never rewritten.
pub(super) fn paired_preview_key(select: &str, preview: &str) -> bool {
    let Some(raw) = row_suffix(select).and_then(|s| s.strip_prefix("select-")) else { return false; };
    preview_key(preview) && row_suffix(preview).and_then(|s| s.strip_prefix("preview-")) == Some(raw)
}

/// This is layout only. The existing selection and cache rows share the
/// owner/login/visit + exact movie/art witness; Preview deliberately does not.
pub(super) fn paired_cache_caption(select: &str, cache: &str) -> Option<&'static str> {
    let (stamp, select) = key_parts(select)?;
    let movie = select.strip_prefix("select-")?;
    let id: u64 = movie.parse().ok()?;
    let (other, suffix) = key_parts(cache)?;
    let (verb, item) = suffix.rsplit_once('-')?;
    if stamp != other || item != movie || id == 0 || movie != id.to_string() { return None; }
    match verb {
        "cache-download" => Some(t!("Download")),
        "cache-cancel" => Some(t!("Cancel")),
        "cache-retry" => Some(t!("Retry")),
        _ => None,
    }
}

pub(super) fn not_downloaded_heading(label: &str, value: &str) -> bool {
    value.is_empty() && label == i18n::steam_loc_or(
        "#Settings_Customization_StartupVideo_NotDownloaded", "Not Downloaded")
}

pub(super) fn fixed_toggle_key(key: &str) -> bool {
    matches!(row_suffix(key), Some("shuffle" | "resume"))
}

pub(super) fn intro_heading(label: &str) -> bool {
    label == i18n::steam_loc_or("#Settings_Customization_StartupVideo", "Startup Movie")
}

// Use the same measured scroll body as the real cards. Title and permanent
// help (plus any separate status line) never share a right-hand value lane.
pub(super) struct IntroLayout {
    title: std::sync::Arc<egui::Galley>,
    help: std::sync::Arc<egui::Galley>,
    inset: f32,
    gap: f32,
    pub(super) height: f32,
}

impl IntroLayout {
    pub(super) fn new(p: &Painter, width: f32, u: f32, title: &str, help: &str,
        title_font: FontId, help_font: FontId) -> Self {
        let u = if u.is_finite() && u > 0.0 { u } else { 1.0 };
        let inset = (4.0 * u).min(width.max(0.0) * 0.05);
        let gap = 4.0 * u;
        let room = (width - inset).max(1.0);
        let layout = |text: &str, font: FontId| {
            let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, Color32::PLACEHOLDER, room);
            job.wrap.break_anywhere = true;
            p.layout_job(job)
        };
        let title = layout(title, title_font);
        let help = layout(help, help_font);
        let height = 2.0 * inset + title.size().y + gap + help.size().y;
        Self { title, help, inset, gap, height }
    }

    pub(super) fn paint(self, p: &Painter, row: Rect, title_ink: Color32, help_ink: Color32) {
        let p = p.with_clip_rect(row.intersect(p.clip_rect()));
        if !p.clip_rect().is_positive() { return; }
        let at = row.min + vec2(0.0, self.inset);
        let help_at = at + vec2(0.0, self.title.size().y + self.gap);
        p.galley(at, self.title, title_ink);
        p.galley(help_at, self.help, help_ink);
    }
}

#[derive(Clone, Copy, Debug)]
struct Geometry {
    text_left: f32,
    text_width: f32,
    thumb_width: f32,
    thumb_height: f32,
    inset: f32,
    check: f32,
    scale: f32,
}
impl Geometry {
    fn new(width: f32, u: f32) -> Self {
        // The golden 92 CSS px field contains a 100×62.5 art rectangle,
        // 12px edge inset and 30px leading check/text separation. Retain the
        // text lane first at narrow/high-scale layouts, not an overflowing card.
        let scale = if u.is_finite() { u.max(0.01) } else { 1.0 };
        let inset = (12.0 * scale).min(width * 0.06);
        let check = (30.0 * scale).min(width * 0.12);
        let thumb_width = (100.0 * scale).min(width * 0.28);
        let thumb_height = thumb_width * 0.625;
        let text_left = inset + check;
        let text_width = (width - text_left - thumb_width - 2.0 * inset).max(1.0);
        Self { text_left, text_width, thumb_width, thumb_height, inset, check, scale }
    }

    fn art(self, row: Rect) -> Rect {
        // The image starts at the top of the 68px radio field (nodes
        // 097/098). Its shorter 62.5px art does not center in the row.
        Rect::from_min_size(pos2(row.right() - self.inset - self.thumb_width,
            row.top() + self.inset), vec2(self.thumb_width, self.thumb_height))
    }

    fn height(self, text: f32) -> f32 {
        (92.0*self.scale).max(text + 2.0*self.inset)
            .max(self.thumb_height + 2.0*self.inset)
    }
}

const CARD_TITLE_ROWS: usize = 2;
const CARD_NOTE_ROWS: usize = 2;

fn card_text_job(text: &str, font: FontId, width: f32, rows: usize) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, Color32::PLACEHOLDER, width);
    job.wrap.max_rows = rows;
    job.wrap.overflow_character = Some('…');
    job
}

/// One scroll extent; each original logical row gets its own hit target.
/// Preview and an optional cache face are stacked for vertical navigation.
#[derive(Clone, Copy, Debug)]
pub(super) struct InlinePreview {
    pub(super) height: f32,
    primary_height: f32,
    left: f32,
    button_width: f32,
    button_height: f32,
    cache_height: Option<f32>,
    gap: f32,
}

impl InlinePreview {
    pub(super) fn primary(self, row: Rect) -> Rect {
        Rect::from_min_size(row.min, vec2(row.width(), self.primary_height))
    }

    fn face(self, origin: Pos2, height: f32) -> Rect {
        // Absolute scroll coordinates can straddle an f32 spacing boundary.
        // A 44-point span can then measure 43.999985 after Rect subtracts
        // its edges. Place the measured face on a representable endpoint
        // inside its gutter; don't pad it or create a different input rect.
        let place = |start: f32, span: f32| {
            let far = start + span;
            let min = crate::bigpicture::paint::MIN_HIT_TARGET_PX;
            if span >= min && far - start < min {
                far.next_up() - span
            } else {
                start
            }
        };
        let at = pos2(place(origin.x, self.button_width), place(origin.y, height));
        Rect::from_min_size(at, vec2(self.button_width, height))
    }

    pub(super) fn button(self, row: Rect) -> Rect {
        self.face(pos2(row.left() + self.left, row.top() + self.primary_height + self.gap),
            self.button_height)
    }

    pub(super) fn cache_button(self, row: Rect) -> Option<Rect> {
        let preview = self.button(row);
        Some(self.face(pos2(preview.left(), preview.bottom() + self.gap), self.cache_height?))
    }
}

pub(super) struct Layout {
    geo: Geometry,
    title: std::sync::Arc<egui::Galley>,
    note: std::sync::Arc<egui::Galley>,
    text_height: f32,
    pub(super) height: f32,
}
impl Layout {
    pub(super) fn new(p: &Painter, width: f32, u: f32, label: &str, note: String,
        title_font: FontId, note_font: FontId) -> Self {
        let geo = Geometry::new(width, u);
        // The native Settings body accepts a confirm only when this whole
        // semantic row is visible. An unbounded catalog name can make an
        // otherwise reachable card taller than the viewport. Bound the
        // painted text, not the row's full accessibility label or identity.
        let make_title = |rows| p.layout_job(card_text_job(label, title_font.clone(), geo.text_width, rows));
        let make_note = |rows| {
            let full = p.layout_job(card_text_job(&note, note_font.clone(), geo.text_width, rows));
            // A truncated source caption must not hide the current playback
            // failure. Keep the complete note for wider cards and for the
            // caller's reader label; only compact paint drops the provenance.
            if full.elided
                && let Some((_, status)) = note.split_once(" · ")
                && status == t!("Could not play startup movie.")
            {
                let mut job = card_text_job(status, note_font.clone(), geo.text_width, rows);
                job.wrap.break_anywhere = true;
                // One extra line is still bounded; for short viewports the
                // existing one-row pass below remains the final limit.
                if rows == CARD_NOTE_ROWS {
                    job.wrap.max_rows += 1;
                }
                return p.layout_job(job);
            }
            full
        };
        let content_height = |title: &egui::Galley, note: &egui::Galley| {
            title.size().y + 4.0 * geo.scale + note.size().y
        };
        let mut title = make_title(CARD_TITLE_ROWS);
        let mut note = make_note(CARD_NOTE_ROWS);
        let clip_height = p.clip_rect().height();
        if clip_height.is_finite() && clip_height > 0.0
            && geo.height(content_height(&title, &note)) > clip_height
        {
            if title.rows.len() > 1 {
                title = make_title(1);
            }
            if note.rows.len() > 1 && geo.height(content_height(&title, &note)) > clip_height {
                note = make_note(1);
            }
        }
        let text_height = content_height(&title, &note);
        Self { geo, title, note, text_height, height: geo.height(text_height) }
    }

    pub(super) fn inline_preview(&self, p: &Painter, width: f32, font: FontId) -> Option<InlinePreview> {
        let g = self.geo;
        let min = crate::bigpicture::paint::MIN_HIT_TARGET_PX;
        let button_width = g.text_width.min(160.0*g.scale);
        if button_width < min { return None; } // preserve the ordinary accessible action at extreme widths
        let button_height = self.face_height(p, button_width, font, t!("Preview"));
        // Preview/cache keep their own rows, but the full painted poster or
        // placeholder belongs to the existing selection radio.
        let primary_height = min.max(self.text_height + 2.0*g.inset)
            .max(g.thumb_height + 2.0*g.inset);
        let gap = 3.0*g.scale;
        let height = self.height.max(primary_height+gap+button_height+g.inset);
        // Align the button near the primary's horizontal centre for vertical
        // controller traversal, keeping its entire face out of the art lane.
        let left = (width*0.5-button_width*0.5)
            .clamp(g.text_left, (g.text_left+g.text_width-button_width).max(g.text_left));
        Some(InlinePreview { height, primary_height, left, button_width, button_height, cache_height: None, gap })
    }

    fn face_height(&self, p: &Painter, width: f32, font: FontId, caption: &str) -> f32 {
        let u = self.geo.scale;
        let mut job = card_text_job(caption, font, (width - 12.0*u).max(1.0), 2);
        job.wrap.break_anywhere = true;
        crate::bigpicture::paint::MIN_HIT_TARGET_PX.max(30.0*u).max(p.layout_job(job).size().y + 8.0*u)
    }

    pub(super) fn inline_actions(&self, p: &Painter, width: f32, font: FontId,
        cache: Option<&str>) -> Option<InlinePreview> {
        // If even Preview cannot fit, leave both original ordinary rows intact.
        let mut g = self.inline_preview(p, width, font.clone())?;
        if let Some(caption) = cache {
            let h = self.face_height(p, g.button_width, font, caption);
            g.cache_height = Some(h);
            g.height = g.height.max(g.primary_height + g.gap + g.button_height + g.gap + h + self.geo.inset);
        }
        Some(g)
    }

    pub(super) fn paint(self, child: &Ui, p: &Painter, row: Rect, card: MovieCard,
        checked: bool, focused: bool, inventory: Option<&[model::ProfileItemChoice]>) {
        self.paint_with_primary(child, p, row, row, card, checked, focused, inventory);
    }

    pub(super) fn paint_with_primary(self, child: &Ui, p: &Painter, row: Rect, primary: Rect,
        card: MovieCard, checked: bool, focused: bool, inventory: Option<&[model::ProfileItemChoice]>) {
        let p = p.with_clip_rect(row.intersect(p.clip_rect()));
        if !p.clip_rect().is_positive() { return; }
        let g = self.geo;
        let art = g.art(row);
        let text_top = primary.center().y - self.text_height*0.5;
        let text_at = pos2(row.left()+g.text_left,text_top);
        let text_p = p.with_clip_rect(Rect::from_min_size(
            pos2(text_at.x,row.top()), vec2(g.text_width,row.height())).intersect(p.clip_rect()));
        let ink = if !card.enabled() { Color32::from_rgb(184,188,191) }
            else if focused { Color32::WHITE }
            else { Color32::from_rgb(220,222,223) };
        let sub = if card.enabled() && focused { Color32::from_rgb(220,222,223) }
            else { Color32::from_rgb(184,188,191) };
        text_p.galley(text_at,self.title.clone(),ink);
        text_p.galley(text_at+vec2(0.0,self.title.size().y+4.0*g.scale),self.note,sub);
        if checked && card.enabled() {
            p.text(pos2(row.left()+g.inset+g.check*0.32,primary.center().y),Align2::CENTER_CENTER,
                icons::CHECK,ui::widgets::font(20.0*g.scale),Color32::from_rgb(89,191,64));
        }
        let art_p = p.with_clip_rect(art.intersect(p.clip_rect()));
        if !art_p.clip_rect().is_positive() { return; }
        let ctx = child.ctx();
        if card == MovieCard::Default {
            ctx.include_bytes(ui::brand::LOGO_URI, ui::brand::LOGO_SVG);
        }
        paint_thumbnail(&art_p, art, g.scale, card, inventory, |uri| {
            Thumbnail::from_poll(ctx.try_load_texture(
                uri, egui::TextureOptions::LINEAR, Default::default(),
            ))
        });
    }
}

#[derive(Clone, Copy)]
enum Thumbnail {
    Pending,
    Ready(egui::load::SizedTexture),
    Missing,
}

impl Thumbnail {
    fn from_poll(poll: egui::load::TextureLoadResult) -> Self {
        match poll {
            Ok(egui::load::TexturePoll::Ready { texture }) => Self::Ready(texture),
            Ok(egui::load::TexturePoll::Pending { .. }) => Self::Pending,
            Err(_) => Self::Missing,
        }
    }

    fn texture(self) -> Option<egui::load::SizedTexture> {
        match self {
            Self::Ready(texture) => Some(texture),
            _ => None,
        }
    }
}

/// Only the admitted public poster URI is polled through the existing managed
/// cache. It owns disk-first prewarming, retries and repaint; never do I/O in
/// this painter or borrow a prior row's texture.
fn paint_thumbnail(
    p: &Painter,
    art: Rect,
    scale: f32,
    card: MovieCard,
    inventory: Option<&[model::ProfileItemChoice]>,
    mut load: impl FnMut(&str) -> Thumbnail,
) {
    if card == MovieCard::Default {
        // A still of our own visual language: the same bundled mark and
        // soft glow as Aurora's built-in intro. Never read or play a movie.
        p.rect_filled(art, 0, Color32::from_rgb(19, 26, 37));
        crate::bigpicture::paint::glow(
            p, art.center(), art.width() * 0.61, Color32::from_rgb(43, 84, 116),
        );
        let mark = Rect::from_center_size(art.center(), Vec2::splat(art.height() * 0.62));
        if !paint_fitted(p, mark, load(ui::brand::LOGO_URI).texture()) {
            // The bundled texture is optional on surfaces without a decoder.
            p.text(art.center(), Align2::CENTER_CENTER, "Aurora",
                ui::widgets::font((14.0 * scale).min(art.width() * 0.23)),
                Color32::from_rgb(224, 231, 239));
        }
        return;
    }

    p.rect_filled(art, 0, Color32::from_rgb(16, 18, 22));
    // Recheck the current owned inventory on every paint. Never fall back to
    // another item's image, a movie URL, or the built-in Default thumbnail.
    let thumbnail = card.art(inventory).map_or(Thumbnail::Missing, |uri| load(&uri));
    let dim = Color32::from_rgb(139, 146, 154);
    if matches!(thumbnail, Thumbnail::Pending) {
        // A static waiting mark also honors reduced motion. No old frame,
        // animated spinner or texture is substituted before a current receipt.
        let radius = (1.5 * scale).min(art.height() * 0.08);
        for dx in [-4.0 * radius, 0.0, 4.0 * radius] {
            p.circle_filled(art.center() + vec2(dx, 0.0), radius, dim);
        }
    } else if !paint_fitted(p, art, thumbnail.texture()) {
        p.text(art.center(), Align2::CENTER_CENTER, icons::IMAGE,
            ui::widgets::font(23.0 * scale), dim);
    }
}

fn paint_fitted(p: &Painter, bounds: Rect, tex: Option<egui::load::SizedTexture>) -> bool {
    let Some(tex) = tex.filter(|t| t.size.x.is_finite() && t.size.y.is_finite()
        && t.size.x > 0.0 && t.size.y > 0.0) else { return false; };
    let ratio = (bounds.width() / tex.size.x).min(bounds.height() / tex.size.y);
    let dst = Rect::from_center_size(bounds.center(), tex.size * ratio);
    if !dst.is_positive() || !dst.is_finite() { return false; }
    p.image(tex.id, dst, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn m47f_missing_movie_poster_uses_the_same_radio_when_title_rows_change() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1440.0, 1000.0));
        let long = "Synthetic film \u{7535}\u{5f71} multilingual title ".repeat(12);
        let card = MovieCard::Owned(701);
        let mut saw_single = false;
        let mut saw_wrapped = false;
        for scale in [1.0, 1.42, 1.5] {
            for width in [32.0, 140.0, 300.0, 700.0] {
                for title in ["Film", long.as_str()] {
                    for cache in [None, Some("Download")] {
                        let mut measured = None;
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                let p = ui.painter();
                                let font = FontId::proportional(16.0*scale);
                                let layout = Layout::new(p, width, scale, title, "Available".into(),
                                    font.clone(), FontId::proportional(12.0*scale));
                                let title_rows = layout.title.rows.len();
                                let title_matches = layout.title.job.text.as_str() == title;
                                let inline = layout.inline_actions(p, width, font, cache);
                                let row = Rect::from_min_size(pos2(80.25,90.25),
                                    vec2(width,inline.map_or(layout.height, |g| g.height)));
                                let primary = inline.map_or(row, |g| g.primary(row));
                                let art = layout.geo.art(row);
                                layout.paint_with_primary(ui, p, row, primary, card, false, true, Some(&[]));
                                measured = Some((row, primary, art, title_rows, title_matches,
                                    inline.map(|g| g.button(row)), inline.and_then(|g| g.cache_button(row))));
                            },
                        );
                        textures.finish(&mut out);
                        let (row,primary,art,rows,title_matches,preview,cache_face) = measured.unwrap();
                        saw_single |= rows == 1;
                        saw_wrapped |= rows == 2;
                        assert!((1..=2).contains(&rows) && title_matches);
                        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(rect)
                            if rect.rect == art && rect.fill == Color32::from_rgb(16,18,22))));
                        assert!(primary.contains_rect(art) && row.contains_rect(primary),
                            "scale={scale} width={width} rows={rows} radio={primary:?} art={art:?}");
                        assert!(primary.contains(pos2(art.center().x, art.bottom()-0.5)));
                        assert_eq!(preview.is_none(), width == 32.0);
                        for face in [preview, cache_face].into_iter().flatten() {
                            assert!(row.contains_rect(face) && !primary.intersects(face) && !art.intersects(face));
                            assert!(face.width() >= crate::bigpicture::paint::MIN_HIT_TARGET_PX);
                            assert!(face.height() >= crate::bigpicture::paint::MIN_HIT_TARGET_PX);
                        }
                        assert_eq!(cache_face.is_some(), preview.is_some() && cache.is_some());
                    }
                }
            }
        }
        assert!(saw_single && saw_wrapped);
        assert_eq!(card.id(), Some(701));
    }

    #[test]
    fn m33g_inline_preview_targets_share_one_card_at_supported_scales() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        assert!(paired_preview_key("startup-movie-0123456789abcdef-select-7",
            "startup-movie-1234567890abcdef-preview-7"));
        assert!(!paired_preview_key("startup-movie-0123456789abcdef-select-8",
            "startup-movie-1234567890abcdef-preview-7"));
        assert!(!paired_preview_key("startup-movie-0123456789abcdef-unavailable-7",
            "startup-movie-1234567890abcdef-preview-7"));
        let label = "Synthetic multilingual title 长影片 название vidéo película";
        for scale in [1.0f32, 1.42, 1.5] {
            for width in [300.0f32, 700.0, 1100.0] {
                let mut geometry = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter();
                    let font = FontId::proportional(16.0*scale);
                    let layout = Layout::new(p, width, scale, label,
                        t!("Download status not confirmed").to_owned(), font.clone(), FontId::proportional(12.0*scale));
                    if let Some(inline) = layout.inline_preview(p, width, font) {
                        let row = Rect::from_min_size(pos2(64.0, 64.0), vec2(width, inline.height));
                        let primary = inline.primary(row);
                        let preview = inline.button(row);
                        let art = layout.geo.art(row);
                        layout.paint_with_primary(ui, p, row, primary, MovieCard::Owned(7), true, false, Some(&[]));
                        geometry = Some((row, primary, preview, art));
                    }
                });
                textures.finish(&mut out);
                let (row, primary, preview, art) = geometry.expect("in-card Preview at supported width");
                assert!(row.contains_rect(primary) && row.contains_rect(preview) && row.contains_rect(art));
                assert!(!primary.intersects(preview) && !art.intersects(preview));
                assert!(preview.center().y > primary.bottom());
                assert!(preview.height() >= crate::bigpicture::paint::MIN_HIT_TARGET_PX);
                assert!(preview.width() >= crate::bigpicture::paint::MIN_HIT_TARGET_PX);
            }
        }
    }

    // Keep the test's caption identity explicit. The production row mapper
    // reads CURRENT exactly once; another test can change it at any time.
    // Only the receipt/verb is under test here, not the ambient locale.
    const CACHE_CAPTION_VERBS: [&str; 3] = ["cache-download", "cache-cancel", "cache-retry"];

    fn fixture_cache_caption(lang: i18n::Lang, verb: &str) -> Option<&'static str> {
        match verb {
            "cache-download" => Some(t!("Download", @lang lang)),
            "cache-cancel" => Some(t!("Cancel", @lang lang)),
            "cache-retry" => Some(t!("Retry", @lang lang)),
            _ => None,
        }
    }

    fn fixture_cache_caption_matches(verb: &str, actual: Option<&str>) -> bool {
        actual.is_some_and(|actual| i18n::Lang::ALL.into_iter()
            .any(|lang| fixture_cache_caption(lang, verb) == Some(actual)))
    }

    #[test]
    fn m40c_explicit_caption_verbs_remain_distinct_across_locales() {
        // Deterministic counterexample to the old expectation: two explicit
        // languages can describe the same valid receipt. Do not mutate CURRENT
        // to provoke that race in the real parallel test process.
        for verb in CACHE_CAPTION_VERBS {
            let en = fixture_cache_caption(i18n::Lang::English, verb).unwrap();
            let zh = fixture_cache_caption(i18n::Lang::SimplifiedChinese, verb).unwrap();
            assert_ne!(en, zh, "the same verb can have a different caption");
            assert!(fixture_cache_caption_matches(verb, Some(en)));
            assert!(fixture_cache_caption_matches(verb, Some(zh)));
            assert!(!fixture_cache_caption_matches(verb, None));
            for lang in i18n::Lang::ALL {
                let caption = fixture_cache_caption(lang, verb).unwrap();
                assert!(!caption.trim().is_empty());
                for expected in CACHE_CAPTION_VERBS {
                    assert_eq!(fixture_cache_caption_matches(expected, Some(caption)), expected == verb,
                        "explicit {lang:?} {verb} caption must not admit the other verb {expected}");
                }
            }
        }
        assert!(!fixture_cache_caption_matches("preview", Some("Preview")));
    }

    #[test]
    fn m36h_cache_faces_match_exact_receipts_and_fit_the_painted_card() {
        let select = "startup-movie-0123456789abcdef-select-7";
        let cache = |stamp: &str, verb: &str, movie: &str| format!("startup-movie-{stamp}-{verb}-{movie}");
        let stamp = "0123456789abcdef";
        for verb in CACHE_CAPTION_VERBS {
            // Assert the actual production receipt mapping once. A caption
            // in another supported locale for this exact verb is not a wrong
            // movie/receipt/verb; the separate matrix proves verb sets disjoint.
            let actual = paired_cache_caption(select, &cache(stamp, verb, "7"));
            assert!(fixture_cache_caption_matches(verb, actual),
                "valid same-stamp movie seven / {verb} must return its exact translated caption: {actual:?}");
            for wrong in [cache("1234567890abcdef", verb, "7"), cache(stamp, verb, "8"),
                          cache(stamp, verb, "07"), cache("bad", verb, "7")] {
                assert_eq!(paired_cache_caption(select, &wrong), None);
            }
            assert_eq!(paired_cache_caption("startup-movie-0123456789abcdef-unavailable-7",
                &cache(stamp, verb, "7")), None);
        }
        assert_eq!(paired_cache_caption(select, &cache(stamp, "preview", "7")), None);
        assert_eq!(paired_cache_caption(select, &cache(stamp, "cache-unknown", "7")), None);
        assert_eq!(paired_cache_caption("startup-movie-0123456789abcdef-select-07",
            &cache(stamp, "cache-download", "07")), None);
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        for lang in i18n::Lang::ALL {
            let captions = [
                None,
                fixture_cache_caption(lang, "cache-download"),
                fixture_cache_caption(lang, "cache-cancel"),
                fixture_cache_caption(lang, "cache-retry"),
            ];
            assert!(captions[1..].iter().all(Option::is_some));
            for scale in [1.0, 1.42, 1.5] {
                for width in [32.0, 300.0, 600.0] {
                    for cache in captions {
                        let mut actual = None;
                        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                            let font = FontId::proportional(16.0*scale);
                            let layout = Layout::new(ui.painter(), width, scale, "Synthetic movie — 影片",
                                "A long localized status ".repeat(12), font.clone(), FontId::proportional(12.0*scale));
                            if let Some(g) = layout.inline_actions(ui.painter(), width, font, cache) {
                                let row = Rect::from_min_size(pos2(20.0, 20.0), vec2(width, g.height));
                                actual = Some((row, layout.geo.art(row), g.primary(row), g.button(row), g.cache_button(row)));
                            }
                        });
                        textures.finish(&mut out);
                        if width == 32.0 { assert!(actual.is_none()); continue; }
                        let (row, art, radio, preview, button) = actual.expect("regular card fits");
                        assert!(row.contains_rect(preview) && !radio.intersects(preview));
                        assert_eq!(button.is_some(), cache.is_some());
                        if let Some(button) = button {
                            let min = crate::bigpicture::paint::MIN_HIT_TARGET_PX;
                            assert!(row.contains_rect(button) && button.width() >= min && button.height() >= min);
                            assert!(!radio.intersects(button) && !art.intersects(button));
                            assert!(button.top() > preview.bottom() && button.center().x == preview.center().x);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn m40e_fractional_scroll_keeps_preview_and_cache_targets_inside_the_card() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let min = crate::bigpicture::paint::MIN_HIT_TARGET_PX;
        for (scale, dpr) in [(1.0, 1.0), (1.42, 1.0), (1.42, 1.42), (1.5, 1.5)] {
            // The two adjacent narrow widths straddle admission of a 44-point
            // text lane; rounding an origin must never admit a too-small face.
            for (width, fits) in [(32.0, false), (104.75, false), (104.762, true),
                                  (300.0, true), (600.0, true)] {
                let mut observed = Vec::new();
                let mut raw = egui::RawInput::default();
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
                let mut actual_dpr = None;
                let mut output = ctx.run_ui(raw, |ui| {
                    actual_dpr = Some(ui.ctx().pixels_per_point());
                    let font = FontId::proportional(16.0 * scale);
                    let layout = Layout::new(ui.painter(), width, scale, "Synthetic movie — 影片",
                        "A long localized status ".repeat(12), font.clone(), FontId::proportional(12.0 * scale));
                    if let Some(g) = layout.inline_actions(ui.painter(), width, font, Some("Download")) {
                        for origin in [pos2(20.0, 20.0), pos2(20.0, -32.0),
                                       pos2(100.00001, -31.99999), pos2(212.00002, 128.00002)] {
                            let row = Rect::from_min_size(origin, vec2(width, g.height));
                            observed.push((row, layout.geo.art(row), g.primary(row),
                                g.button(row), g.cache_button(row)));
                        }
                    }
                });
                textures.finish(&mut output);
                assert_eq!(actual_dpr, Some(dpr));
                assert_eq!(observed.len(), if fits { 4 } else { 0 }, "width={width}, scale={scale}");
                for (row, art, primary, preview, cache) in observed {
                    let cache = cache.expect("admitted cache face");
                    assert!(row.contains_rect(primary));
                    for face in [preview, cache] {
                        assert!(row.contains_rect(face) && face.width() >= min && face.height() >= min,
                            "width={width}, scale={scale}, origin={:?}, span={:?}", row.min, face.size());
                        assert!(!art.intersects(face) && !primary.intersects(face));
                    }
                    assert!(preview.bottom() < cache.top());
                    assert_eq!(preview.center().x, cache.center().x);
                }
            }
        }
    }

    #[test]
    fn w52_m27q_movie_cards_reflect_real_cache_states_and_offline_cached_art() {
        owned_cache::clear_card_readouts();
        let key = "startup-movie-0123456789abcdef-select-7";
        let other_key = "startup-movie-fedcba9876543210-select-7";
        let thumb = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/42/poster.png";

        // Without a published readout, status remains honestly unknown.
        let unknown = MovieCard::from_key(key).unwrap();
        assert_eq!(unknown, MovieCard::Owned(7));
        assert!(unknown.note(crate::bigpicture::startup_movie::CardSourceStatus::Unknown).contains(t!("Download status not confirmed")));
        assert!(unknown.art(None).is_none());

        for (status, expected_fragment) in [
            (
                CacheStatus::NotDownloaded,
                i18n::steam_loc_or(
                    "#Settings_Customization_StartupVideo_NotDownloaded",
                    t!("Not downloaded"),
                ),
            ),
            (CacheStatus::Downloading, t!("Downloading").to_owned()),
            (CacheStatus::Downloaded, t!("Downloaded").to_owned()),
            (CacheStatus::Failed, t!("Download failed").to_owned()),
        ] {
            owned_cache::clear_card_readouts();
            owned_cache::publish_card_readout(
                key.to_owned(),
                7,
                status,
                (status == CacheStatus::Downloaded).then(|| thumb.to_owned()),
            );
            let card = MovieCard::from_key(key).unwrap();
            assert!(card.enabled());
            use crate::bigpicture::startup_movie::CardSourceStatus as Source;
            assert!(card.note(Source::Unknown).contains(expected_fragment.as_str()));
            let recent=Source::RecentFailure(std::time::Duration::from_secs(2));
            if matches!(status,CacheStatus::Downloading|CacheStatus::Failed) {
                assert_eq!(card.note(recent),card.note(Source::Unknown));
                assert!(card.note(recent).contains(expected_fragment.as_str()));
            } else {
                assert!(card.note(recent).contains(t!("Could not play startup movie.")));
            }
            let other=MovieCard::from_key(other_key).unwrap();
            assert_eq!(other, MovieCard::Owned(7));
            assert!(other.note(Source::Unknown).contains(t!("Download status not confirmed")));
            assert!(other.note(recent).contains(t!("Could not play startup movie.")));
            if status == CacheStatus::Downloaded {
                let offline_art = card.art(None).expect("cached offline poster");
                assert!(offline_art.starts_with(crate::image_cache::CACHED_ART_PREFIX));
                assert!(offline_art.ends_with("/items/42/poster.png"));
            } else {
                assert!(card.art(None).is_none());
            }
        }
        owned_cache::clear_card_readouts();
        assert_eq!(MovieCard::from_key(key), Some(MovieCard::Owned(7)));
    }

    #[test]
    fn m32i_cached_without_decoder_is_passive_but_keeps_verified_offline_poster() {
        use crate::bigpicture::startup_movie::CardSourceStatus;
        let key = "startup-movie-0123456789abcdef-unavailable-7";
        let select = "startup-movie-0123456789abcdef-select-7";
        let another = "startup-movie-1111111111111111-unavailable-7";
        let thumb = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/42/poster.png";
        owned_cache::clear_card_readouts();
        owned_cache::publish_card_readout(key.to_owned(), 7, CacheStatus::CachedOnly,
            Some(thumb.to_owned()));
        owned_cache::publish_card_readout(select.to_owned(), 7, CacheStatus::CachedOnly, None);

        let card = MovieCard::from_key(key).unwrap();
        assert!(!card.enabled());
        assert_eq!(card.id(), Some(7));
        assert_eq!(card.art(None).as_deref(),
            Some(format!("{}{thumb}", crate::image_cache::CACHED_ART_PREFIX).as_str()));
        let note = card.note(CardSourceStatus::Missing);
        assert!(note.contains(t!("Cached; this format isn't supported offline.")));
        assert!(!note.contains(t!("Downloaded")));
        assert!(MovieCard::from_key(select).unwrap().note(CardSourceStatus::Unknown)
            .contains(t!("Cached; this format isn't supported offline.")));
        assert!(MovieCard::from_key(another).unwrap().art(None).is_none());
        owned_cache::clear_card_readouts();
        assert_eq!(MovieCard::from_key(key), Some(MovieCard::Unavailable(7)));
        assert!(MovieCard::from_key(key).unwrap().art(None).is_none());
    }

    #[test]
    fn w52_m27i_intro_paints_title_help_and_status_in_separate_measured_lanes() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let title = "Startup Movie";
        let help = "Choose a custom movie when Steam starts.\nLoading inventory…";
        let mut output = ctx.run_ui(Default::default(), |ui| {
            for (width, scale) in [(520.0, 1.0), (220.0, 1.5)] {
                let layout = IntroLayout::new(ui.painter(), width, scale, title, help,
                    FontId::proportional(18.0 * scale), FontId::proportional(14.0 * scale));
                assert_eq!(layout.title.job.text, title);
                assert_eq!(layout.help.job.text, help);
                assert!(layout.height >= layout.title.size().y + layout.help.size().y + layout.gap);
                assert!(layout.help.size().x <= width);
                let r = Rect::from_min_size(ui.min_rect().min, vec2(width, layout.height));
                layout.paint(ui.painter(), r, Color32::WHITE, Color32::GRAY);
            }
        });
        textures.finish(&mut output);
        let painted = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text),
            _ => None,
        }).collect::<Vec<_>>();
        let titles = painted.iter().filter(|text| text.galley.job.text == title).collect::<Vec<_>>();
        let notes = painted.iter().filter(|text| text.galley.job.text == help).collect::<Vec<_>>();
        assert_eq!(titles.len(), 2);
        assert_eq!(notes.len(), 2);
        for (title, note) in titles.into_iter().zip(notes) {
            assert!(title.pos.y + title.galley.size().y < note.pos.y);
        }
    }

    #[test]
    fn w52_startup_thumbnail_tracks_exact_local_art_and_stays_fixed_after_failure() {
        use egui::{RawInput, Shape, TextureId, load::SizedTexture};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let item = model::ProfileItemChoice { id: 7, app_id: 42,
            image: "items/42/poster.png".into(), ..Default::default() };
        let inventory = [item];
        let cached = MovieCard::Owned(7).art(Some(&inventory)).unwrap();
        let art = Geometry::new(280.0, 1.5).art(Rect::from_min_size(
            Pos2::ZERO, vec2(280.0, 140.0)));
        let logo = TextureId::User(11);
        let poster = TextureId::User(12);
        let other_poster = TextureId::User(13);
        let ready = |id, size| Thumbnail::from_poll(Ok(egui::load::TexturePoll::Ready {
            texture: SizedTexture { id, size },
        }));
        let pending = Thumbnail::from_poll(Ok(egui::load::TexturePoll::Pending { size: None }));
        let mut frame = |card, inventory: Option<&[model::ProfileItemChoice]>,
                     expected_uri: Option<&str>, response: Thumbnail,
                     expected_texture: Option<TextureId>, has_brand: bool| {
            let mut requested = false;
            let mut out = ctx.run_ui(RawInput::default(), |screen| {
                let p = screen.painter().with_clip_rect(art);
                paint_thumbnail(&p, art, 1.5, card, inventory, |uri| {
                    assert!(!requested);
                    assert_eq!(Some(uri), expected_uri);
                    requested = true;
                    response
                });
            });
            textures.finish(&mut out);
            assert_eq!(requested, expected_uri.is_some());
            let mut painted = Vec::new();
            let mut bg = None;
            let mut pending_dots = 0;
            for clipped in out.shapes {
                match clipped.shape {
                    Shape::Rect(r) if r.rect == art => bg = Some(r.fill),
                    Shape::Circle(c) if art.contains(c.center) => pending_dots += 1,
                    Shape::Mesh(m) if [logo, poster, other_poster].contains(&m.texture_id) => {
                        assert_eq!(clipped.clip_rect, art);
                        assert!(m.vertices.iter().all(|v| art.expand(0.01).contains(v.pos)));
                        painted.push(m.texture_id);
                    }
                    _ => (),
                }
            }
            assert_eq!(painted, expected_texture.into_iter().collect::<Vec<_>>());
            if !has_brand {
                assert_eq!(pending_dots, if matches!(response, Thumbnail::Pending) { 3 } else { 0 });
            }
            assert_eq!(bg, Some(if has_brand { Color32::from_rgb(19, 26, 37) }
                else { Color32::from_rgb(16, 18, 22) }));
        };

        // Default artwork is wholly local with or without an SVG decoder.
        frame(MovieCard::Default, Some(&inventory), Some(ui::brand::LOGO_URI), Thumbnail::Missing, None, true);
        frame(MovieCard::Default, None, Some(ui::brand::LOGO_URI),
            ready(logo, vec2(64.0, 64.0)), Some(logo), true);
        // A real current receipt may show only its own managed public still.
        frame(MovieCard::Owned(7), Some(&inventory), Some(&cached),
            ready(poster, vec2(640.0, 360.0)), Some(poster), false);
        frame(MovieCard::Owned(7), Some(&inventory), Some(&cached), Thumbnail::Missing, None, false);
        frame(MovieCard::Owned(7), Some(&inventory), Some(&cached), pending, None, false);
        // Once the managed retry delivers valid art, only the matching receipt paints.
        frame(MovieCard::Owned(7), Some(&inventory), Some(&cached),
            ready(poster, vec2(640.0, 360.0)), Some(poster), false);
        frame(MovieCard::Owned(7), Some(&inventory), Some(&cached),
            ready(poster, vec2(f32::NAN, 360.0)), None, false);
        frame(MovieCard::Owned(7), Some(&[]), None, Thumbnail::Missing, None, false);

        // Selecting another owned card must not borrow the old still while
        // its own cache entry is pending, even at the same screen geometry.
        let switched = [model::ProfileItemChoice { id: 8, app_id: 42,
            image: "items/42/other.png".into(), ..Default::default() }];
        let other_cached = MovieCard::Owned(8).art(Some(&switched)).unwrap();
        assert_ne!(other_cached, cached);
        frame(MovieCard::Owned(8), Some(&switched), Some(&other_cached), pending, None, false);
        frame(MovieCard::Owned(8), Some(&switched), Some(&other_cached),
            ready(other_poster, vec2(640.0, 360.0)), Some(other_poster), false);
    }

    #[test]
    fn m29u_owned_poster_real_layout_managed_route_cold_ready_and_scope_switch() {
        use crate::test_textures::FrameTextures;
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::{Arc, Mutex, atomic::{AtomicU8, Ordering}};
        use crate::bigpicture::startup_movie::CardSourceStatus;

        const ONE: &str = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/42/one.png";
        const TWO: &str = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/43/two.png";
        struct OfflinePoster {
            phase: AtomicU8,
            requests: Mutex<Vec<String>>,
            first: SizedTexture,
            second: SizedTexture,
        }
        impl TextureLoader for OfflinePoster {
            fn id(&self) -> &str { "m29u-offline-managed-poster" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.requests.lock().unwrap().push(uri.into());
                let texture = match uri {
                    ONE => self.first,
                    TWO => self.second,
                    _ => return Err(LoadError::NotSupported),
                };
                // Simulate the managed loader's admission and eventual
                // completion. No file/network access or real poster material.
                match self.phase.load(Ordering::Relaxed) {
                    0 => Ok(TexturePoll::Pending { size: None }),
                    1 => Ok(TexturePoll::Ready { texture }),
                    _ => Err(LoadError::Loading("synthetic miss".into())),
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let first = ctx.load_texture("m29u-one", egui::ColorImage::filled([8, 5], Color32::RED), egui::TextureOptions::LINEAR);
        let second = ctx.load_texture("m29u-two", egui::ColorImage::filled([8, 5], Color32::BLUE), egui::TextureOptions::LINEAR);
        let loader = Arc::new(OfflinePoster {
            phase: AtomicU8::new(0), requests: Mutex::new(Vec::new()),
            first: SizedTexture::new(first.id(), vec2(8.0, 5.0)),
            second: SizedTexture::new(second.id(), vec2(8.0, 5.0)),
        });
        ctx.add_texture_loader(loader.clone());
        let old = [model::ProfileItemChoice { id: 7, app_id: 42, image: "items/42/one.png".into(),
            movie: "items/42/movie.mp4".into(), ..Default::default() }];
        let swapped = [model::ProfileItemChoice { id: 8, app_id: 43, image: "".into(),
            large: "items/43/two.png".into(), movie: "items/43/movie.mp4".into(), ..Default::default() }];
        let replaced = [model::ProfileItemChoice { id: 7, ..swapped[0].clone() }];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 500.0));
        let mut frame = |card: MovieCard, inventory: Option<&[model::ProfileItemChoice]>,
            phase, expected_uri: Option<&str>, expected: Option<(egui::TextureId, Color32)>| {
            loader.phase.store(phase, Ordering::Relaxed);
            loader.requests.lock().unwrap().clear();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let layout = Layout::new(ui.painter(), 560.0, 1.5, "Synthetic startup movie",
                    card.note(CardSourceStatus::Unknown), FontId::proportional(20.0), FontId::proportional(16.0));
                let r = Rect::from_min_size(pos2(20.0, 20.0), vec2(560.0, layout.height));
                layout.paint(ui, ui.painter(), r, card, false, false, inventory);
            });
            textures.with_frame(&mut output, |resident, output| {
                let seen = output.shapes.iter().filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Mesh(mesh) if [first.id(), second.id()].contains(&mesh.texture_id) => Some(mesh.texture_id),
                    egui::Shape::Rect(rect) => rect.brush.as_ref().map(|b| b.fill_texture_id)
                        .filter(|id| [first.id(), second.id()].contains(id)),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(seen, expected.map(|(id, _)| id).into_iter().collect::<Vec<_>>());
                if let Some((id, color)) = expected {
                    assert_eq!(resident.image(id).expect("real synthetic upload").pixels[0], color);
                }
            });
            let requests = loader.requests.lock().unwrap();
            assert_eq!(requests.as_slice(), expected_uri.into_iter().map(str::to_owned).collect::<Vec<_>>().as_slice());
        };
        frame(MovieCard::Owned(7), Some(&old), 0, Some(ONE), None);
        frame(MovieCard::Owned(7), Some(&old), 1, Some(ONE), Some((first.id(), Color32::RED)));
        frame(MovieCard::Owned(7), None, 1, None, None); // sign-out
        frame(MovieCard::Owned(7), Some(&swapped), 1, None, None); // another owner/item
        frame(MovieCard::Owned(8), Some(&swapped), 0, Some(TWO), None);
        frame(MovieCard::Owned(8), Some(&swapped), 1, Some(TWO), Some((second.id(), Color32::BLUE)));
        frame(MovieCard::Owned(7), Some(&replaced), 0, Some(TWO), None); // reused id, new source
        frame(MovieCard::Owned(7), Some(&replaced), 2, Some(TWO), None);
    }

    #[test]
    fn w49_movie_cards_have_one_exact_semantic_row() {
        let prefix = "startup-movie-0123456789abcdef-";
        let key = |suffix: &str| MovieCard::from_key(&format!("{prefix}{suffix}"));
        assert_eq!(key("default"), Some(MovieCard::Default));
        assert_eq!(key("select-7"), Some(MovieCard::Owned(7)));
        assert_eq!(key("unavailable-7"), Some(MovieCard::Unavailable(7)));
        assert!(!key("unavailable-7").unwrap().enabled());
        for bad in ["preview-7","retry","select-0","select-07","select-7-extra","shop"] {
            assert_eq!(key(bad),None);
        }
        assert!(MovieCard::from_key("startup-movie-invalid-select-7").is_none());
        assert!(preview_key(&format!("{prefix}preview-7")));
        assert!(!preview_key(&format!("{prefix}select-7")));
        assert!(!preview_key(&format!("{prefix}preview-0")));
        assert!(!preview_key("startup-movie-invalid-preview-7"));
    }

    #[test]
    fn w49_movie_art_only_uses_unique_current_owned_public_thumbnail() {
        let item = model::ProfileItemChoice { id:7, app_id:42,
            image:"items/42/poster.png".into(), ..Default::default() };
        let uri = MovieCard::Owned(7).art(Some(&[item.clone()])).unwrap();
        assert_eq!(uri, "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/42/poster.png");
        assert!(uri.ends_with("/items/42/poster.png"));
        assert!(MovieCard::Owned(7).art(None).is_none());
        assert!(MovieCard::Owned(8).art(Some(&[item.clone()])).is_none());
        assert!(MovieCard::Owned(7).art(Some(&[item.clone(),item.clone()])).is_none());
        assert!(MovieCard::Default.art(Some(&[item.clone()])).is_none());
        let mut bad=item;
        bad.image="https://fixture.invalid/items/42/poster.png".into();
        assert!(MovieCard::Owned(7).art(Some(&[bad.clone()])).is_none());
        bad.large = "items/42/large-poster.jpg".into();
        assert_eq!(MovieCard::Owned(7).art(Some(&[bad.clone()])).as_deref(),
            Some("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/42/large-poster.jpg"));
        bad.large = "items/43/foreign-poster.jpg".into();
        assert!(MovieCard::Owned(7).art(Some(&[bad.clone()])).is_none());
        bad.large = "items/42/clip.webm".into();
        assert!(MovieCard::Owned(7).art(Some(&[bad])).is_none());
    }

    #[test]
    fn w52_movie_card_wrap_caps_only_the_painted_text() {
        let title = "中英 mixed 🎞 synthetic name ".repeat(40);
        let note = "Synthetic availability note with a long translation ".repeat(24);
        for u in [1.0, 1.15, 1.30, 1.42, 1.50] {
            for width in [132.0, 280.0, 560.0, 1007.0] {
                let geo = Geometry::new(width, u);
                for (input, size, rows) in [
                    (&title, 16.0, CARD_TITLE_ROWS), (&note, 12.0, CARD_NOTE_ROWS),
                    (&title, 16.0, 1), (&note, 12.0, 1),
                ] {
                    let job = card_text_job(input, FontId::proportional(size * u), geo.text_width, rows);
                    assert_eq!(job.text.as_str(), input.as_str());
                    assert_eq!(job.wrap.max_width, geo.text_width);
                    assert_eq!(job.wrap.max_rows, rows);
                    assert_eq!(job.wrap.overflow_character, Some('…'));
                }
            }
        }
    }

    #[test]
    fn w49_movie_cards_match_official_geometry_and_keep_narrow_text_art_separate() {
        let golden=Geometry::new(1007.0,1.0);
        assert_eq!(golden.height(40.0),92.0);
        assert_eq!(golden.thumb_width,100.0);
        assert_eq!(golden.thumb_height,62.5);
        assert_eq!(golden.text_left,42.0);
        let row=Rect::from_min_size(pos2(308.5,300.0),vec2(1007.0,92.0));
        assert_eq!(golden.art(row).min,pos2(1203.5,312.0));
        for u in [1.0,1.15,1.3,1.42,1.5] {
            for w in [280.0,560.0,1430.0] {
                let g=Geometry::new(w,u);
                let r=Rect::from_min_size(Pos2::ZERO,vec2(w,g.height(72.0*u)));
                let a=g.art(r);
                assert!(r.contains_rect(a));
                assert!(g.text_left+g.text_width <= a.left()-g.inset+0.01);
                assert!(g.text_width>0.0);
            }
        }
    }

    #[test]
    fn m29l_intro_and_movie_cards_stay_compact_and_non_overlapping_across_scales_and_states() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let title = "Startup Movie";
        let ready_help = "Choose a custom movie to play when Steam starts.";
        let loading_help = format!("{ready_help}\n{}", t!("Loading…"));
        let long_name = "中英 mixed 🎞 Synthetic Long Startup Movie Name ".repeat(6);
        let inventory = [
            model::ProfileItemChoice {
                id: 7,
                app_id: 42,
                name: long_name.clone(),
                image: "items/42/poster.png".into(),
                movie: "items/42/movie.mp4".into(),
                ..Default::default()
            },
            model::ProfileItemChoice {
                id: 8,
                app_id: 42,
                name: "Unavailable Synthetic".into(),
                image: "items/42/unavail.png".into(),
                ..Default::default()
            },
        ];

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1200.0));
        for scale in [1.0f32, 1.25, 1.42, 1.5] {
            for width in [220.0f32, 520.0, 1007.0] {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        let painter = ui.painter().with_clip_rect(screen);
                        let tf = FontId::proportional(16.0 * scale);
                        let hf = FontId::proportional(12.0 * scale);
                        let ready = IntroLayout::new(&painter, width, scale, title, ready_help, tf.clone(), hf.clone());
                        let loading = IntroLayout::new(&painter, width, scale, title, &loading_help, tf.clone(), hf.clone());
                        assert!(ready.height.is_finite() && ready.height > 0.0);
                        assert!(ready.height < loading.height);
                        assert!(ready.help.size().x <= width);
                        assert!(loading.help.size().x <= width);
                        let origin = pos2(308.5, 102.0);
                        let ready_rect = Rect::from_min_size(origin, vec2(width, ready.height));
                        ready.paint(&painter, ready_rect, Color32::WHITE, Color32::GRAY);

                        // Non-finite scales fall back cleanly without NaN/Inf bounds.
                        for bad in [f32::NAN, f32::INFINITY, -1.0] {
                            let safe_intro = IntroLayout::new(&painter, width, bad, title, ready_help, tf.clone(), hf.clone());
                            assert!(safe_intro.height.is_finite() && safe_intro.height > 0.0);
                            let safe_geo = Geometry::new(width, bad);
                            assert!(safe_geo.height(32.0).is_finite() && safe_geo.text_width > 0.0);
                        }

                        // Multi-card layout across Default, Owned (focused+checked), and Unavailable.
                        let cards = [
                            (MovieCard::Default, "Startup", true, false),
                            (MovieCard::Owned(7), long_name.as_str(), true, true),
                            (MovieCard::Unavailable(8), "Unavailable Synthetic", true, true),
                        ];
                        let mut y = ready_rect.bottom() + 8.0;
                        for (card, label, checked, focused) in cards {
                            let status = card.id().map_or(crate::bigpicture::startup_movie::CardSourceStatus::Unknown, |id| crate::bigpicture::startup_movie::Runtime::default().card_source_status(7, 1, id, Some(&inventory), std::time::Instant::now()));
                            let layout = Layout::new(&painter, width, scale, label, card.note(status), tf.clone(), hf.clone());
                            let row = Rect::from_min_size(pos2(origin.x, y), vec2(width, layout.height));
                            let art = layout.geo.art(row);
                            assert!(row.contains_rect(art));
                            assert!(layout.geo.text_left + layout.geo.text_width <= art.left() - row.left() - layout.geo.inset + 0.01);
                            layout.paint(ui, &painter, row, card, checked, focused, Some(&inventory));
                            y = row.bottom() + 6.0;
                        }
                        // No actual media/source lookup: these synthetic current
                        // cache attempts have only an ordinary placeholder.
                        let prior=crate::bigpicture::startup_movie::CardSourceStatus::RecentFailure(
                            std::time::Duration::from_secs(2));
                        for (id,cache) in [(71,CacheStatus::Downloading),(72,CacheStatus::Failed)] {
                            let card=MovieCard::OwnedCached(id,cache,91);
                            let layout=Layout::new(&painter,width,scale,&long_name,card.note(prior),
                                tf.clone(),hf.clone());
                            let row=Rect::from_min_size(pos2(origin.x,y),vec2(width,layout.height));
                            let art=layout.geo.art(row);
                            assert!(row.contains_rect(art));
                            assert!(layout.geo.text_left+layout.geo.text_width <=
                                art.left()-row.left()-layout.geo.inset+0.01);
                            layout.paint(ui,&painter,row,card,false,false,None);
                            y=row.bottom()+6.0;
                        }
                    },
                );
                textures.finish(&mut out);

                for (id,cache) in [(71,CacheStatus::Downloading),(72,CacheStatus::Failed)] {
                    let expected=MovieCard::OwnedCached(id,cache,91)
                        .note(crate::bigpicture::startup_movie::CardSourceStatus::Unknown);
                    assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,
                        egui::Shape::Text(text) if text.galley.job.text==expected)));
                }

                // Ready intro aligns flush-left with the column origin.
                let intro_title = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(text) if text.galley.job.text == title => Some(text),
                    _ => None,
                }).expect("intro title painted");
                assert!((intro_title.pos.x - 308.5).abs() < 0.01);

                // Only Default and Owned(7) paint checkmarks; Unavailable(8) never does.
                let checks = out.shapes.iter().filter(|s| matches!(
                    &s.shape,
                    egui::Shape::Text(text) if text.galley.job.text == icons::CHECK
                )).count();
                assert_eq!(checks, 2);

                // Focused Owned(7) lifts title ink to crisp white.
                let owned_title = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(text) if text.galley.job.text == long_name => Some(text),
                    _ => None,
                }).expect("owned title painted");
                let color = owned_title.override_text_color.unwrap_or_else(|| {
                    let c = owned_title.galley.job.sections[0].format.color;
                    if c == Color32::PLACEHOLDER { owned_title.fallback_color } else { c }
                });
                assert_eq!(color, Color32::WHITE);
            }
        }
    }

    #[test]
    fn m55q_compact_selected_movie_status_keeps_meaning_before_provenance() {
        use crate::bigpicture::startup_movie::CardSourceStatus;
        let title = "Synthetic bilingual long movie title and credits ".repeat(8);
        let card = MovieCard::OwnedCached(7, CacheStatus::Downloaded, 91);
        let fail = CardSourceStatus::RecentFailure(std::time::Duration::from_secs(2));
        let full_note = card.note(fail);
        let expected = full_note.split_once(" · ").unwrap().1;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(840.0, 420.0));
        for width in [220.0, 560.0, 220.0] {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let painter = ui.painter().with_clip_rect(screen);
                let layout = Layout::new(&painter, width, 1.5, &title, full_note.clone(),
                    FontId::proportional(24.0), FontId::proportional(18.0));
                let origin = pos2(15.0, 19.25);
                let inline = layout.inline_actions(&painter, width, FontId::proportional(24.0), None)
                    .expect("original Preview action fits");
                let row = Rect::from_min_size(origin, vec2(width, inline.height));
                let primary = inline.primary(row);
                assert!(primary.contains_rect(layout.geo.art(row)));
                assert!(!primary.intersects(inline.button(row)));
                let expected = if width <= 220.0 { expected } else { full_note.as_str() };
                assert!(!layout.note.elided, "current playback status must be legible: width={width}, note={:?}", layout.note.job.text);
                assert_eq!(layout.note.job.text, expected);
                assert_eq!(layout.title.job.text, title);
                assert_eq!(card.id(), Some(7));
                layout.paint_with_primary(ui, &painter, row, primary, card, true, true, None);
            });
            textures.with_frame(&mut output, |_, frame| {
                let visible = if width <= 220.0 { expected } else { full_note.as_str() };
                assert!(frame.shapes.iter().any(|s| matches!(
                    &s.shape, egui::Shape::Text(t) if t.galley.job.text == visible && !t.galley.elided
                )), "current failure text must reach the real paint output");
                assert_eq!(frame.shapes.iter().filter(|s| matches!(
                    &s.shape, egui::Shape::Text(t) if t.galley.job.text == icons::CHECK
                )).count(), 1);
            });
        }
    }

}
