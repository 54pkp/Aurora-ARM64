//! Keep the current layer buffer attached when an idle egui wake produces
//! exactly the same scene. Do not suppress animations, texture operations,
//! custom callbacks, or the first buffer after a configure.
use egui::{ClippedPrimitive, TexturesDelta, epaint::Primitive};
use std::sync::Arc;

type Scene = Arc<[ClippedPrimitive]>;

#[derive(Default)]
pub(super) struct Damage {
    last: Option<(Scene, f32, Option<&'static str>)>,
}

fn comparable(primitives: &[ClippedPrimitive]) -> bool {
    // This is only a cache for small UI meshes. Avoid pinning large page
    // buffers or retaining arbitrary renderer callbacks after painting.
    let mut bytes = std::mem::size_of_val(primitives);
    for item in primitives {
        let Primitive::Mesh(mesh) = &item.primitive else {
            return false;
        };
        bytes = bytes
            .saturating_add(mesh.vertices.capacity() * size_of::<egui::epaint::Vertex>())
            .saturating_add(mesh.indices.capacity() * size_of::<u32>());
        if bytes > 2 * 1024 * 1024 {
            return false;
        }
    }
    true
}

fn equal(a: &[ClippedPrimitive], b: &[ClippedPrimitive]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            a.clip_rect == b.clip_rect
                && matches!((&a.primitive, &b.primitive),
            (Primitive::Mesh(m), Primitive::Mesh(n)) if m == n)
        })
}

impl Damage {
    pub(super) fn prepare(
        &mut self,
        primitives: Vec<ClippedPrimitive>,
        ppp: f32,
        textures: &TexturesDelta,
        label: Option<&'static str>,
        idle: bool,
    ) -> Option<Scene> {
        if idle
            && textures.is_empty()
            && let Some((last, scale, old_label)) = &self.last
            && *scale == ppp
            && *old_label == label
            && equal(last, &primitives)
        {
            return None;
        }
        let scene: Scene = primitives.into();
        self.last = (textures.free.is_empty() && comparable(&scene)).then(|| (Arc::clone(&scene), ppp, label));
        Some(scene)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, Pos2, Rect, TextureId, epaint::Mesh};

    fn square() -> Vec<ClippedPrimitive> {
        let clip = Rect::from_min_max(Pos2::ZERO, Pos2::new(32., 16.));
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(clip, Color32::WHITE);
        vec![ClippedPrimitive {
            clip_rect: clip,
            primitive: Primitive::Mesh(mesh),
        }]
    }

    #[test]
    fn skip_only_equivalent_still_frames() {
        let mut d = Damage::default();
        let t = TexturesDelta::default();
        let guide = Some("guide");
        assert!(d.prepare(square(), 1., &t, guide, true).is_some());
        assert!(d.prepare(square(), 1., &t, guide, true).is_none());
        assert!(d.prepare(square(), 1., &t, guide, false).is_some());
        assert!(d.prepare(square(), 1., &t, Some("system"), true).is_some());
        assert!(d.prepare(square(), 2., &t, Some("system"), true).is_some());
        let mut altered = square();
        altered[0].clip_rect.max.x -= 1.;
        assert!(d.prepare(altered.clone(), 2., &t, Some("system"), true).is_some());
        let Primitive::Mesh(mesh) = &mut altered[0].primitive else {
            unreachable!()
        };
        mesh.vertices[0].color = Color32::BLACK;
        assert!(d.prepare(altered, 2., &t, Some("system"), true).is_some());
    }

    #[test]
    fn texture_operations_and_callbacks_always_reach_renderer() {
        let mut d = Damage::default();
        let mut t = TexturesDelta::default();
        assert!(d.prepare(square(), 1., &t, None, true).is_some());
        t.push(
            TextureId::default(),
            egui::epaint::ImageDelta::full(
                egui::ColorImage::filled([1, 1], Color32::WHITE),
                egui::TextureOptions::NEAREST,
            ),
        );
        assert!(d.prepare(square(), 1., &t, None, true).is_some());
        t.set.clear();
        t.free(TextureId::default());
        assert!(d.prepare(square(), 1., &t, None, true).is_some());
        t.free.clear();
        assert!(d.prepare(square(), 1., &t, None, true).is_some());
        let mut cb = square();
        cb[0].primitive = Primitive::Callback(egui::PaintCallback {
            rect: cb[0].clip_rect,
            callback: Arc::new(()),
        });
        assert!(d.prepare(cb.clone(), 1., &t, None, true).is_some());
        assert!(d.prepare(cb, 1., &t, None, true).is_some());
        assert!(d.last.is_none());
    }
}
