//! Startup Movie artwork/geometry only. Existing C06 row identity, navigation,
//! selection and preview dispatch remain the sole action path.
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Ui, Vec2, pos2, vec2};
use i18n::t;
use ui::icons;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MovieCard {
    Default,
    Owned(u64),
    Unavailable(u64),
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
            "select" => Some(Self::Owned(id)),
            "unavailable" => Some(Self::Unavailable(id)),
            _ => None,
        }
    }

    pub(super) fn enabled(self) -> bool { !matches!(self, Self::Unavailable(_)) }

    /// The optional current authenticated inventory must contain exactly this
    /// item and a sanctioned public thumbnail. Never resolve another account's
    /// inventory, a name, app-wide artwork, movie URL or a synthesized asset.
    fn art(self, inventory: Option<&[model::ProfileItemChoice]>) -> Option<String> {
        let id = match self {
            Self::Default => return None,
            Self::Owned(id) | Self::Unavailable(id) => id,
        };
        let mut matching = inventory?.iter().filter(|item| item.id == id);
        let item = matching.next()?;
        if matching.next().is_some() { return None; }
        let public = model::art::startup_movie_art_url(item.app_id, &item.image)?;
        // Cache misses are terminal, never emitted as network requests.
        Some(format!("{}{public}", crate::image_cache::CACHED_ART_PREFIX))
    }

    pub(super) fn note(self) -> String {
        match self {
            Self::Default => t!("Default").into(),
            Self::Owned(_) => format!("{} · {}", i18n::steam_loc_or(
                "#Settings_Customization_StartupVideo_Type_PointsShop", "From Points Shop"),
                t!("Download status unknown")),
            Self::Unavailable(_) => t!("Unavailable: no verified playable startup movie.").into(),
        }
    }
}

fn row_suffix(key: &str) -> Option<&str> {
    let (stamp, suffix) = key.strip_prefix("startup-movie-")?.split_once('-')?;
    (stamp.len() == 16 && stamp.bytes().all(|b| b.is_ascii_hexdigit())).then_some(suffix)
}

/// The existing explicit preview is not a movie-selection card. It retains
/// its C06 action and focus ID; only its right-side button face is changed.
pub(super) fn preview_key(key: &str) -> bool {
    row_suffix(key).and_then(|suffix| suffix.strip_prefix("preview-"))
        .is_some_and(|raw| raw.parse::<u64>().is_ok_and(|id| id != 0 && raw == id.to_string()))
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
        let scale = u.max(0.01);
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
        let make_note = |rows| p.layout_job(card_text_job(&note, note_font.clone(), geo.text_width, rows));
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

    pub(super) fn paint(self, child: &Ui, p: &Painter, row: Rect, card: MovieCard,
        checked: bool, focused: bool, inventory: Option<&[model::ProfileItemChoice]>) {
        let p = p.with_clip_rect(row.intersect(p.clip_rect()));
        if !p.clip_rect().is_positive() { return; }
        let g = self.geo;
        let art = g.art(row);
        let text_top = row.center().y - self.text_height*0.5;
        let text_at = pos2(row.left()+g.text_left,text_top);
        let text_p = p.with_clip_rect(Rect::from_min_size(
            pos2(text_at.x,row.top()), vec2(g.text_width,row.height())).intersect(p.clip_rect()));
        let ink = if card.enabled() { Color32::from_rgb(220,222,223) }
            else { Color32::from_rgb(184,188,191) };
        let sub = if focused { ink } else { Color32::from_rgb(184,188,191) };
        text_p.galley(text_at,self.title.clone(),ink);
        text_p.galley(text_at+vec2(0.0,self.title.size().y+4.0*g.scale),self.note,sub);
        if checked && card.enabled() {
            p.text(pos2(row.left()+g.inset+g.check*0.32,row.center().y),Align2::CENTER_CENTER,
                icons::CHECK,ui::widgets::font(20.0*g.scale),Color32::from_rgb(89,191,64));
        }
        let art_p = p.with_clip_rect(art.intersect(p.clip_rect()));
        if !art_p.clip_rect().is_positive() { return; }
        art_p.rect_filled(art,0,Color32::from_rgb(16,18,22));
        let ready = card.art(inventory).and_then(|uri| match child.ctx().try_load_texture(
            &uri,egui::TextureOptions::LINEAR,Default::default()) {
            Ok(egui::load::TexturePoll::Ready{texture}) => Some(texture),
            _=>None
        });
        if let Some(tex) = ready.filter(|t| t.size.x.is_finite() && t.size.y.is_finite()
            && t.size.x>0.0 && t.size.y>0.0) {
            // Fit, not a fabricated crop or substitute artwork. No texture is
            // retained by this row across an owner/catalog change.
            let ratio = (art.width()/tex.size.x).min(art.height()/tex.size.y);
            let dst = Rect::from_center_size(art.center(),tex.size*ratio);
            art_p.image(tex.id,dst,Rect::from_min_max(Pos2::ZERO,pos2(1.0,1.0)),Color32::WHITE);
        } else {
            // Missing/unknown cached art is visibly neutral, not fake movie
            // cover or a download/availability checkmark.
            let glyph = if card == MovieCard::Default { icons::PLAY } else { icons::IMAGE };
            art_p.text(art.center(),Align2::CENTER_CENTER,glyph,
                ui::widgets::font(23.0*g.scale),Color32::from_rgb(139,146,154));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(uri.starts_with(crate::image_cache::CACHED_ART_PREFIX));
        assert!(uri.ends_with("/items/42/poster.png"));
        assert!(MovieCard::Owned(7).art(None).is_none());
        assert!(MovieCard::Owned(8).art(Some(&[item.clone()])).is_none());
        assert!(MovieCard::Owned(7).art(Some(&[item.clone(),item.clone()])).is_none());
        assert!(MovieCard::Default.art(Some(&[item.clone()])).is_none());
        let mut bad=item;
        bad.image="https://fixture.invalid/items/42/poster.png".into();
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
}
