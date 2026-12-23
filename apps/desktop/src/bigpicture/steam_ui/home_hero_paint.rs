//! Home's production hero projection, shared with render-only QA.
use super::primitives;
use egui::{Color32, Mesh, Pos2, Rect, pos2, vec2};

pub(super) fn home_hero_bounds(view: Rect, full_top: f32, s: f32) -> Rect {
    let hero_h = (view.height() * 0.62).max(340.0 * s);
    Rect::from_min_size(pos2(view.left(), full_top), vec2(view.width(), hero_h))
}

/// Broad, top-anchored real landscape Hero with the production luminance ramp.
pub(super) fn gap5_hero_mesh(
    texture: egui::load::SizedTexture,
    hero: Rect,
    clip: Rect,
    u: f32,
) -> Option<Mesh> {
    let tex = texture.size;
    if !primitives::rect_is_finite(hero)
        || !u.is_finite()
        || u <= 0.0
        || !tex.x.is_finite()
        || !tex.y.is_finite()
        || tex.y <= 0.0
        || !(2.4..=3.8).contains(&(tex.x / tex.y))
    {
        return None;
    }
    let width = hero.width() * 1.60;
    let height = width * tex.y / tex.x;
    let origin = pos2(hero.center().x - width * 0.5, hero.top() - 4.0 * u);
    let region = Rect::from_min_size(hero.min, vec2(hero.width(), (495.0 * u).min(hero.height())));
    let visible = region.intersect(clip);
    if !primitives::rect_is_finite(visible) {
        return None;
    }
    let mut mesh = Mesh::with_texture(texture.id);
    let uv = |p: Pos2| {
        pos2(
            ((p.x - origin.x) / width).clamp(0.0, 1.0),
            ((p.y - origin.y) / height).clamp(0.0, 1.0),
        )
    };
    for (y0, y1) in [
        (region.top(), region.top() + 240.0 * u),
        (region.top() + 240.0 * u, region.bottom()),
    ] {
        let band = Rect::from_min_max(pos2(region.left(), y0), pos2(region.right(), y1))
            .intersect(visible);
        if !band.is_positive() {
            continue;
        }
        let start = mesh.vertices.len();
        mesh.add_rect_with_uv(
            band,
            Rect::from_min_max(uv(band.min), uv(band.max)),
            Color32::WHITE,
        );
        for v in &mut mesh.vertices[start..] {
            let phase = ((v.pos.y - region.top()) / (240.0 * u)).clamp(0.0, 1.0);
            v.color = Color32::from_gray((185.0 + 70.0 * phase).round() as u8);
        }
    }
    (!mesh.vertices.is_empty()).then_some(mesh)
}
