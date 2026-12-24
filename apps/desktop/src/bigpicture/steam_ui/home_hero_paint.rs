//! Render-only adapter to the production Home BigArt material.
use crate::home_scene_paint;
use egui::{Mesh, Rect};

pub(super) fn home_hero_bounds(screen: Rect, css: f32) -> Rect {
    home_scene_paint::big_art_stage(screen, screen.top(), screen.height(), css)
}

/// Only the caller's explicitly focus-bound Hero is accepted. No legacy
/// crop, luminance ramp or fallback wallpaper is defined here.
pub(super) fn focused_hero_mesh(
    texture: egui::load::SizedTexture, art: Rect, stage: Rect, clip: Rect,
) -> Option<Mesh> {
    home_scene_paint::big_art_mesh(texture.id, texture.size, art, stage, clip)
}
