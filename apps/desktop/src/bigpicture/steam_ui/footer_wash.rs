// Shared by the live SteamOS Home footer and the windowless smoke scene.
use egui::{Color32, Painter, Rect, pos2};

pub(crate) fn paint_home_footer_wash(p: &Painter, rect: Rect) {
    let mut mesh = egui::Mesh::default();
    let edge = Color32::TRANSPARENT;
    let top = Color32::from_rgba_unmultiplied(44, 60, 69, 136);
    let bottom = Color32::from_rgba_unmultiplied(60, 79, 89, 162);
    let x = rect.center().x;
    mesh.colored_vertex(rect.left_top(), edge);
    mesh.colored_vertex(pos2(x, rect.top()), top);
    mesh.colored_vertex(rect.right_top(), edge);
    mesh.colored_vertex(rect.left_bottom(), edge);
    mesh.colored_vertex(pos2(x, rect.bottom()), bottom);
    mesh.colored_vertex(rect.right_bottom(), edge);
    mesh.add_triangle(0, 1, 4);
    mesh.add_triangle(0, 4, 3);
    mesh.add_triangle(1, 2, 5);
    mesh.add_triangle(1, 5, 4);
    p.add(mesh);
}
