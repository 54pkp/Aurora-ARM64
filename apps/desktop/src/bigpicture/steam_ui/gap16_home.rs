//! Layout rules for Home's ordinary populated news section, in design units.
//! There are no screenshot assets, account identifiers or fixed game/event names here.

#[derive(Clone, Copy, Debug)]
pub(crate) struct NewsBands {
    pub side: f32,
    pub width: f32,
    pub tab_h: f32,
    pub tab_gap: f32,
    pub banner_h: f32,
    pub story_gap: f32,
    pub story_w: f32,
    pub art_h: f32,
    pub meta_h: f32,
    pub date_h: f32,
    pub row_gap: f32,
}

impl NewsBands {
    /// Prefer the ordinary news feed if the tab, gap and banner cannot be
    /// revealed together. Text zoom, not native monitor DPI, sizes the bands.
    pub(crate) fn picture_unit(width: f32, height: f32, scale: f32) -> Option<f32> {
        if ![width, height, scale].into_iter().all(|v| v.is_finite() && v > 0.0) {
            return None;
        }
        let unit = (width / 1920.0).clamp(0.5 * scale, scale / 1.5);
        let g = Self::fit(width, unit)?;
        (g.tab_h + g.tab_gap + g.banner_h + 10.0 * unit <= height).then_some(unit)
    }

    pub(crate) fn fit(width: f32, unit: f32) -> Option<Self> {
        if !width.is_finite() || !unit.is_finite() || unit <= 0.0
            || width <= 0.0 {
            return None;
        }
        let side = (54.0 * unit).min(width * 0.08);
        let story_w = (570.0 * unit).min(width - 2.0*side);
        Some(Self {
            side, width: width - 2.0 * side, tab_h: 90.0 * unit, tab_gap: 25.0 * unit,
            banner_h: 410.0 * unit, story_gap: 22.0 * unit, story_w,
            art_h: story_w * (320.0 / 570.0), meta_h: 58.0 * unit, date_h: 38.0 * unit, row_gap: 45.0 * unit,
        })
    }
}

pub(crate) fn anchor(tab_top: f32, flow_top: f32, unit: f32) -> f32 {
    // The shelf starts just below the fixed system bar, not at a measured screen coordinate.
    (tab_top - flow_top - 10.0 * unit).max(0.0)
}

/// Optional heading accent on entry to the installed/recent shelf. Cover focus is independent.
pub(crate) fn installed_entry(unit: Option<f32>, screen_h: f32, shown_scroll: f32,
    installed_recent: bool, first_focused: bool, ordinary_text: bool) -> Option<f32> {
    unit.filter(|&u| installed_recent && first_focused && ordinary_text && u.is_finite()
        && u > 0.0 && shown_scroll.is_finite() && shown_scroll.abs() <= u
        && screen_h.is_finite() && screen_h > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w196_gap16_news_geometry_includes_banner_and_three_real_story_slots() {
        for u in [1.0_f32, 0.75, 0.5] {
            let g = NewsBands::fit(1920.0*u, u).unwrap();
            assert_eq!(2.0*g.side + g.width, 1920.0*u);
            let rail = 3.0*g.story_w + 2.0*g.story_gap;
            assert!(rail < g.width && rail + g.story_w > g.width);
            let banner_top = 76.0*u + 10.0*u + g.tab_h + g.tab_gap;
            assert_eq!(banner_top/u, 201.0);
            assert_eq!((banner_top+g.banner_h+g.row_gap+g.date_h)/u, 694.0);
            assert!(g.art_h+g.meta_h > g.art_h);
            assert_eq!(anchor(929.0*u, 76.0*u, u), 843.0*u);
            // Shifting the scrolling page must not change its absolute reveal target.
            assert_eq!(anchor(929.0*u-37.0, 76.0*u-37.0, u), 843.0*u);
        }
        assert!(NewsBands::fit(900.0, 1.0).is_some_and(|g| g.story_w <= g.width));
        assert!(NewsBands::fit(f32::NAN, 1.0).is_none());
    }
    #[test]
    fn dock_news_bands_fit_available_height_and_respect_zoom() {
        for (width,height) in [(1280.,720.),(1920.,1080.),(2560.,1440.),(3840.,2160.)] {
            for ppp in [1.,1.25,1.5,2.] {
                for zoom in [1.,1.25,1.5,1.75,2.] {
                    let (w,h,s) = (width/ppp,height/ppp,zoom/ppp);
                    let u = NewsBands::picture_unit(w,h,s).unwrap();
                    let g = NewsBands::fit(w,u).unwrap();
                    assert!(g.tab_h+g.tab_gap+g.banner_h <= h && g.story_w <= g.width);
                }
            }
        }
        assert!(NewsBands::picture_unit(3840.,2160.,1.) < NewsBands::picture_unit(3840.,2160.,2.));
        assert!(NewsBands::picture_unit(1920.,240.,2.).is_none());
    }

    #[test]
    fn installed_entry_accepts_responsive_height_and_rejects_invalid_or_other_focus() {
        assert_eq!(installed_entry(Some(0.5), 540.0, 0.0, true, true, true), Some(0.5));
        assert_eq!(installed_entry(Some(1.0), 800.0, 0.0, true, true, true), Some(1.0));
        for (u,h,y,recent,first,text) in [
            (None,1080.0,0.0,true,true,true),(Some(1.0),f32::NAN,0.0,true,true,true),
            (Some(1.0),1080.0,12.0,true,true,true),(Some(1.0),1080.0,0.0,false,true,true),
            (Some(1.0),1080.0,0.0,true,false,true),(Some(1.0),1080.0,0.0,true,true,false),
        ] { assert_eq!(installed_entry(u,h,y,recent,first,text),None); }
    }
    #[test]
    fn m56n_news_banner_reserve_boundary_at_multiple_text_scales() {
        for (w, s) in [(1280.0_f32, 1.0_f32), (1920.0, 1.5), (1920.0, 2.0)] {
            let u = NewsBands::picture_unit(w, 4096.0, s).unwrap();
            let bands = NewsBands::fit(w, u).unwrap();
            let limit = bands.tab_h + bands.tab_gap + bands.banner_h + 10.0 * u;
            assert_eq!(NewsBands::picture_unit(w, limit, s), Some(u));
            assert_eq!(NewsBands::picture_unit(w, limit - 1.0, s), None,
                "a short remaining body must use the ordinary news layout");
            assert!(bands.story_w <= bands.width);
        }
    }

}
