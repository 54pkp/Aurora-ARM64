//! Library's production gallery background and feathered tab seam.
use super::{SpPalette, primitives};
use egui::{Color32, CornerRadius, Painter, Rect, pos2};

pub(super) fn paint_library_backplate(
    p: &Painter,
    view: Rect,
    tabs: Rect,
    high_contrast: bool,
    scale: f32,
    header_h: f32,
) {
    if !primitives::rect_is_finite(view) || !primitives::rect_is_finite(tabs) {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let bounds = Rect::from_min_max(
        pos2(view.left(), view.top() - header_h),
        view.right_bottom(),
    );
    let clip = bounds.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    if high_contrast {
        p.rect_filled(bounds, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_1);
        return;
    }

    // Keep the body mesh independent of the dark overlay: tessellating both
    // into one mesh makes the gallery's interpolated colors drift as the
    // tab-edge vertices move, especially visible in a short window.
    let upper = [SpPalette::GREYNEUTRAL_1, Color32::from_rgb(11, 16, 22)];
    let lower = [Color32::from_rgb(13, 19, 25), SpPalette::GREYNEUTRAL_2];
    let mut gallery = egui::Mesh::default();
    add_backplate_mesh_row(&mut gallery, bounds, bounds.top(), upper);
    if view.top() > bounds.top() {
        add_backplate_mesh_row(&mut gallery, bounds, view.top(), upper);
    }
    add_backplate_mesh_row(&mut gallery, bounds, bounds.bottom(), lower);
    p.add(gallery);

    let seam = tabs.bottom() + 5.0 * s;
    let feather = (12.0 * s).min(view.height() * 0.25);
    if feather <= 0.0 || seam + feather <= bounds.top() {
        return;
    }
    let stop = |y: f32| y.clamp(bounds.top(), bounds.bottom());
    let stops = [
        bounds.top(),
        stop(seam),
        stop(seam + 0.5 * feather),
        stop(seam + feather),
    ];
    let mut tab_band = egui::Mesh::default();
    for (index, y) in stops.into_iter().enumerate() {
        if index > 0 && y == stops[index - 1] {
            continue;
        }
        let remaining = 1.0 - ((y - seam) / feather).clamp(0.0, 1.0);
        let alpha = (255.0 * remaining * remaining).round() as u8;
        add_backplate_mesh_row(
            &mut tab_band,
            bounds,
            y,
            [
                Color32::from_rgba_unmultiplied(3, 5, 7, alpha),
                Color32::from_rgba_unmultiplied(5, 8, 11, alpha),
            ],
        );
    }
    if !tab_band.indices.is_empty() {
        p.add(tab_band);
    }
}

fn add_backplate_mesh_row(mesh: &mut egui::Mesh, bounds: Rect, y: f32, ink: [Color32; 2]) {
    let index = mesh.vertices.len() as u32;
    mesh.colored_vertex(pos2(bounds.left(), y), ink[0]);
    mesh.colored_vertex(pos2(bounds.right(), y), ink[1]);
    if index >= 2 {
        mesh.add_triangle(index - 2, index - 1, index + 1);
        mesh.add_triangle(index - 2, index + 1, index);
    }
}
