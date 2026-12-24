//! Resolve only preloaded fixture textures; all reusable body visual rules come
//! from the same production modules as Home, Library, Detail and Main Menu.
use super::{
    detail_body_paint, gap5_geometry, gap15_rules, glyphs::SteamGlyph, home_hero_paint, icons,
    image_cover, library_backplate_paint, main_menu_row_paint, paint, paint::GlyphFamily,
    primitives, tab_band_paint,
};
use crate::{
    FixtureTexture, fixture,
    steam_skin::{SpMetrics, SpPalette},
};
use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, load::SizedTexture, pos2, vec2};

// The manifest loader's legacy layout has six recent covers plus its three
// other resources. The optional scene-binding extension appends bound art.
const BOUND_HOME_HERO: usize = fixture::LOGO_INDEX + 1;
const BOUND_LIBRARY_START: usize = BOUND_HOME_HERO + 1;
const BOUND_LIBRARY_COUNT: usize = 12;
const BOUND_HOME_HEADER: usize = BOUND_LIBRARY_START + BOUND_LIBRARY_COUNT;

pub(super) fn home_featured_index(textures: &[FixtureTexture]) -> usize {
    if textures.get(BOUND_HOME_HEADER).is_some() {
        BOUND_HOME_HEADER
    } else {
        home_hero_index(textures)
    }
}

fn home_hero_index(textures: &[FixtureTexture]) -> usize {
    if textures.get(BOUND_HOME_HERO).is_some() {
        BOUND_HOME_HERO
    } else {
        fixture::HERO_INDEX
    }
}

fn sized(index: usize, texture: &FixtureTexture) -> SizedTexture {
    let [w, h] = texture.size();
    SizedTexture::new(fixture::id(index), vec2(w as f32, h as f32))
}

pub(super) fn paint_home_backdrop(
    p: &Painter,
    screen: Rect,
    body: Rect,
    scale: f32,
    textures: &[FixtureTexture],
) {
    let index = home_hero_index(textures);
    let Some(texture) = textures.get(index) else {
        return;
    };
    let hero = home_hero_paint::home_hero_bounds(body, screen.top(), scale);
    let Some(unit) =
        gap5_geometry::reference_unit(body.width(), body.height(), 1.0, scale, true, false)
    else {
        return;
    };
    if let Some(mesh) = home_hero_paint::gap5_hero_mesh(sized(index, texture), hero, screen, unit) {
        p.add(mesh);
    }
}

pub(super) fn paint_library(
    p: &Painter,
    body: Rect,
    header_h: f32,
    scale: f32,
    textures: &[FixtureTexture],
) {
    let Some(unit) =
        gap5_geometry::reference_unit(body.width(), body.height(), 1.0, scale, true, false)
    else {
        return;
    };
    let tab_h = (110.0 * unit).max(paint::MIN_HIT_TARGET_PX);
    let tabs = Rect::from_min_size(body.min, vec2(body.width(), tab_h));
    library_backplate_paint::paint_library_backplate(p, body, tabs, false, scale, header_h);

    let Some(gallery) = gap15_rules::Gallery::fit(body.width(), unit, false) else {
        return;
    };
    let (first, available) = if textures.len() >= BOUND_LIBRARY_START + BOUND_LIBRARY_COUNT {
        (BOUND_LIBRARY_START, BOUND_LIBRARY_COUNT)
    } else if textures.len() > fixture::LOGO_INDEX {
        (0, fixture::COVER_COUNT)
    } else {
        return;
    };
    // This snapshot proves only the labels/order and available cover art,
    // not full-library inventory counts or dated per-account play history.
    let category_tabs = fixture_tabs([
        "\u{517c}\u{5bb9} SteamOS",
        "\u{6240}\u{6709}\u{6e38}\u{620f}",
        "\u{5df2}\u{5b89}\u{88c5}",
        "\u{6536}\u{85cf}",
        "\u{5408}\u{96c6}",
        "\u{975e} Steam",
        "\u{539f}\u{58f0}\u{97f3}\u{8f68}",
    ]);
    let (left, width) = tab_band_paint::detail_tab_content_span(body, scale);
    let category = Rect::from_min_size(pos2(left, tabs.top()), vec2(width, tabs.height()));
    tab_band_paint::paint_tab_bar(
        &p.with_clip_rect(tabs),
        category,
        &category_tabs,
        2,
        GlyphFamily::Xbox,
        scale,
        None,
        tab_band_paint::SpTabStyle::Library,
        false,
        [SteamGlyph::Lb, SteamGlyph::Rb],
        |_, _, _| Default::default(),
    );
    let p = p.with_clip_rect(Rect::from_min_max(tabs.left_bottom(), body.max));
    for n in 0..available {
        let left = body.left() + gallery.edge + (n % 6) as f32 * (gallery.width + gallery.gap);
        let top = gallery.top(tabs.bottom()) + (n / 6) as f32 * gallery.pitch();
        let rect = Rect::from_min_size(pos2(left, top), vec2(gallery.width, gallery.height));
        image_cover(&p, rect, first + n, textures[first + n].size());
    }
}

fn fixture_tabs<const N: usize>(labels: [&str; N]) -> [tab_band_paint::SpTabItem<'_>; N] {
    labels.map(|label| tab_band_paint::SpTabItem {
        id: egui::Id::NULL,
        label,
        count: None,
        unread_dot: false,
    })
}

pub(super) fn paint_detail(
    p: &Painter,
    body: Rect,
    header_h: f32,
    scale: f32,
    textures: &[FixtureTexture],
) {
    let layout = detail_body_paint::detail_hero_layout_scoped(
        body,
        body.top(),
        header_h,
        false,
        false,
        scale,
        true,
        false,
    );
    let Some(hero) = textures.get(fixture::HERO_INDEX) else {
        return;
    };
    let texture = sized(fixture::HERO_INDEX, hero);
    if let Some(uv) = detail_body_paint::detail_cover_uv(texture.size, layout.hero_rect) {
        p.image(texture.id, layout.hero_rect, uv, Color32::WHITE);
        detail_body_paint::paint_detail_hero_veil(p, layout.hero_rect, layout.top_gradient_rect, true);
        let (edge, shade) = detail_body_paint::detail_hero_edge_shade(layout.hero_rect, true);
        primitives::sp_vertical_gradient(p, edge, Color32::TRANSPARENT, shade);
        let art = egui::ColorImage::new(hero.size(), hero.0.pixels.clone());
        if let Some(wash) = detail_body_paint::detail_sample_wash(&art, layout.hero_rect) {
            let band = Rect::from_min_size(
                layout.hero_rect.left_bottom(),
                vec2(layout.hero_rect.width(), 330.0 * scale),
            );
            detail_body_paint::paint_detail_sampled_wash(p, band, body, wash);
        }
    }
    if let Some(logo) = textures.get(fixture::LOGO_INDEX) {
        let texture = sized(fixture::LOGO_INDEX, logo);
        let slot = layout.logo_rect;
        let fit = slot.size() / texture.size;
        let logo_rect =
            Align2::LEFT_BOTTOM.align_size_within_rect(texture.size * fit.x.min(fit.y), slot);
        p.image(
            texture.id,
            logo_rect,
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }
    detail_body_paint::paint_detail_installed_play_face(
        p,
        layout.play_btn_rect,
        "\u{5f00}\u{59cb}\u{6e38}\u{620f}",
        scale,
        true,
        false,
    );
    let tabs = fixture_tabs([
        "\u{6d3b}\u{52a8}",
        "\u{60a8}\u{7684}\u{5185}\u{5bb9}",
        "\u{793e}\u{533a}",
        "\u{6e38}\u{620f}\u{4fe1}\u{606f}",
    ]);
    let (left, width) = tab_band_paint::detail_tab_content_span(body, scale);
    let strip = tab_band_paint::detail_tab_flow(
        left,
        layout.action_row_rect.bottom() + 4.0 * scale,
        width,
        scale,
    );
    tab_band_paint::paint_detail_tab_strip(
        p,
        strip,
        body,
        &tabs,
        0,
        GlyphFamily::Xbox,
        tab_band_paint::DetailTabStyle {
            scale,
            high_contrast: false,
            native_rail: true,
        },
        None,
        |_, _, _| Default::default(),
    );
}

pub(super) fn paint_main_menu(p: &Painter, body: Rect, scale: f32, zh: bool) {
    use main_menu_row_paint::{MenuPane, compute_main_menu_width, paint_main_menu_row_face};

    let s = primitives::sanitize_scale(scale);
    let panel = Rect::from_min_size(
        body.min,
        vec2(compute_main_menu_width(body, s), body.height()),
    );
    let p = p.with_clip_rect(body);
    main_menu_row_paint::paint_launcher_dark_tint(&p, body, 1.0);
    p.rect_filled(panel, 0, SpPalette::GREYNEUTRAL_2);
    let drawer = p.with_clip_rect(panel);
    drawer.vline(
        panel.right(),
        panel.y_range(),
        Stroke::new(1.0, SpPalette::GREYNEUTRAL_8),
    );
    let row_h = (SpMetrics::MAIN_MENU_ITEM_HEIGHT * s).max(paint::MIN_HIT_TARGET_PX);
    let pad_y = 12.0 * s;
    let row_count = 8;
    let stack = 2.0 * pad_y + row_count as f32 * row_h;
    let start = panel.top() + (((panel.height() - stack) * 0.5) + 2.0 * s / 1.9).max(0.0) + pad_y;
    let labels = if zh {
        [
            "\u{4e3b}\u{9875}",
            "\u{5e93}",
            "\u{5546}\u{5e97}",
            "\u{597d}\u{53cb}\u{4e0e}\u{804a}\u{5929}",
            "\u{5a92}\u{4f53}",
            "\u{4e0b}\u{8f7d}",
            "\u{8bbe}\u{7f6e}",
            "\u{7535}\u{6e90}",
        ]
    } else {
        [
            "Home",
            "Library",
            "Store",
            "Friends & Chat",
            "Media",
            "Downloads",
            "Settings",
            "Power",
        ]
    };
    let icons = [
        icons::HOUSE,
        icons::BOOKS,
        icons::STORE,
        icons::USERS,
        icons::IMAGE,
        icons::DOWNLOAD,
        icons::GEAR,
        icons::POWER,
    ];
    for (i, (label, icon)) in labels.into_iter().zip(icons).enumerate() {
        let row = Rect::from_min_size(
            pos2(panel.left(), start + row_h * i as f32),
            vec2(panel.width(), row_h),
        );
        let active = i == 0;
        paint_main_menu_row_face(
            &drawer,
            row,
            MenuPane::Root,
            s,
            label,
            "",
            icon,
            false,
            active,
            false,
            active,
            0.0,
            false,
            if active { 1.10 } else { 1.0 },
            |_| false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RenderOnly, Scene, WIDTH, atlas::TexturePixels};
    use std::ffi::OsStr;

    #[test]
    fn fixture_routes_real_category_and_detail_tab_ink_into_their_bands() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let textures = (0..=fixture::LOGO_INDEX)
            .map(|_| {
                FixtureTexture(TexturePixels {
                    size: [4, 6],
                    pixels: vec![Color32::from_rgb(14, 25, 45); 24],
                })
            })
            .collect::<Vec<_>>();
        let scale = 1.5;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(WIDTH as f32, crate::HEIGHT as f32));
        let h = super::super::header_height(screen, scale);
        let body = Rect::from_min_max(
            pos2(0.0, h),
            pos2(
                screen.right(),
                screen.bottom() - super::super::footer_height(screen, scale),
            ),
        );
        let unit =
            gap5_geometry::reference_unit(body.width(), body.height(), 1.0, scale, true, false)
                .unwrap();
        let hero = detail_body_paint::detail_hero_layout_scoped(
            body,
            body.top(),
            h,
            false,
            false,
            scale,
            true,
            false,
        );
        let (left, width) = tab_band_paint::detail_tab_content_span(body, scale);
        let bands = [
            (
                Scene::LibraryChrome,
                Rect::from_min_size(
                    pos2(left, h),
                    vec2(width, (110.0 * unit).max(paint::MIN_HIT_TARGET_PX)),
                ),
            ),
            (
                Scene::DetailChrome,
                tab_band_paint::detail_tab_flow(
                    left,
                    hero.action_row_rect.bottom() + 4.0 * scale,
                    width,
                    scale,
                ),
            ),
        ];
        for (scene, band) in bands {
            let frame = gate.capture_inner(scene, None, &textures, Default::default()).unwrap();
            let no_fixture = gate.capture(scene).unwrap();
            let count_ink = |rgba: &[u8]| {
                (band.top().ceil() as usize..band.bottom().floor() as usize)
                    .map(|y| {
                        (band.left().ceil() as usize..band.right().floor() as usize)
                            .filter(|x| {
                                rgba[(y * WIDTH + x) * 4..(y * WIDTH + x) * 4 + 3]
                                    .iter()
                                    .all(|channel| *channel >= 175)
                            })
                            .count()
                    })
                    .sum::<usize>()
            };
            assert_eq!(count_ink(&no_fixture.rgba), 0, "{scene:?}");
            assert!(count_ink(&frame.rgba) > 50, "{scene:?}");
        }
    }
}
