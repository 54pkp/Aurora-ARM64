//! Keep the current layer buffer attached when an idle egui wake produces
//! exactly the same scene. Do not suppress animations, texture operations,
//! custom callbacks, or the first buffer after a configure.
use egui::{ClippedPrimitive, TexturesDelta, epaint::Primitive};
use std::sync::Arc;

type Scene = Arc<[ClippedPrimitive]>;

const MAX_RETAINED_BYTES: usize = 2 * 1024 * 1024;

struct LastScene {
    scene: Scene,
    scale_bits: u32,
    label: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct Damage {
    last: Option<LastScene>,
    #[cfg(test)]
    committed_frames: u64,
    #[cfg(test)]
    suppressed_frames: u64,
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
        if bytes > MAX_RETAINED_BYTES {
            return false;
        }
    }
    true
}

// Match the former fingerprint and mesh equality without a full hash pass.
// Keep signed zero and non-finite input behavior: NaN is never equivalent;
// an infinite clip can still match the same infinite clip.
#[inline]
fn same_point(a: egui::Pos2, b: egui::Pos2) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && !a.x.is_nan()
        && !a.y.is_nan()
}

fn equal(a: &[ClippedPrimitive], b: &[ClippedPrimitive]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            if !same_point(a.clip_rect.min, b.clip_rect.min)
                || !same_point(a.clip_rect.max, b.clip_rect.max)
            {
                return false;
            }
            let (Primitive::Mesh(a), Primitive::Mesh(b)) = (&a.primitive, &b.primitive) else {
                return false;
            };
            a.texture_id == b.texture_id
                && a.vertices.len() == b.vertices.len()
                && a.indices == b.indices
                && a.vertices.iter().zip(&b.vertices).all(|(a, b)| {
                    a.color == b.color && same_point(a.pos, b.pos) && same_point(a.uv, b.uv)
                })
        })
}

impl Damage {
    pub(super) fn reset(&mut self) {
        self.last = None;
    }

    // Redraw is the worker's negative receipt, not a Wayland frame callback.
    // A queued scene was cached before submit, but never attached. Invalidate
    // comparison and keep the returned slot for the first identical retry.
    pub(super) fn retry_rejected(&mut self, slot: &mut bool, dirty: &mut bool) {
        self.reset();
        *slot = true;
        *dirty = true;
    }

    pub(super) fn prepare(
        &mut self,
        primitives: Vec<ClippedPrimitive>,
        ppp: f32,
        textures: &TexturesDelta,
        label: Option<&'static str>,
        idle: bool,
    ) -> Option<Scene> {
        // Only idle, texture-free candidates can be discarded. The prior
        // retained scene bounds an exact comparison. Active candidates never
        // scan vertex/index data here; idle ones can exit at first difference.
        let scale_bits = ppp.to_bits();
        if idle
            && textures.is_empty()
            && let Some(last) = &self.last
            && last.scale_bits == scale_bits
            && last.label == label
            && equal(&last.scene, &primitives)
        {
            #[cfg(test)]
            { self.suppressed_frames = self.suppressed_frames.saturating_add(1); }
            return None;
        }
        let retain = ppp.is_finite() && textures.free.is_empty() && comparable(&primitives);
        let scene: Scene = primitives.into();
        #[cfg(test)]
        { self.committed_frames = self.committed_frames.saturating_add(1); }
        self.last = retain.then(|| LastScene {
            scene: Arc::clone(&scene),
            scale_bits,
            label,
        });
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

    #[test]
    fn w40_rejected_layer_scene_resubmits_once_even_if_visually_identical() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        assert!(damage.prepare(square(), 1.5, &textures, None, true).is_some());
        assert!(damage.prepare(square(), 1.5, &textures, None, true).is_none());

        // Caller queued the candidate, but the compositor worker rejected its
        // configure epoch before ever attaching a buffer.
        let (mut slot, mut dirty) = (false, false);
        damage.retry_rejected(&mut slot, &mut dirty);
        assert!(slot && dirty);
        assert!(damage.prepare(square(), 1.5, &textures, None, true).is_some());
        assert!(damage.prepare(square(), 1.5, &textures, None, true).is_none());
    }

    #[test]
    fn w43_final_120hz_clip_frame_commits_once_then_stays_idle() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        // Synthetic 120 Hz ticks. The last visible rectangle changes even
        // though the animation has just stopped requesting another frame.
        for (tick, right, idle, commits) in [
            (0_u64, 8.0, false, true),
            (8_333, 16.0, false, true),
            (16_666, 16.0, false, true),
            (24_999, 32.0, true, true),
            (33_332, 32.0, true, false),
        ] {
            let mut scene = square();
            scene[0].clip_rect.max.x = right;
            assert_eq!(
                damage.prepare(scene, 1.5, &textures, Some("guide"), idle).is_some(),
                commits,
                "tick {tick} us",
            );
        }
    }

    #[test]
    fn w43_oversized_mesh_is_submitted_without_becoming_the_idle_reference() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        assert!(damage.prepare(square(), 1., &textures, None, true).is_some());
        let oversized = || {
            let mut scene = square();
            let Primitive::Mesh(mesh) = &mut scene[0].primitive else {
                unreachable!()
            };
            // Over 2 MiB of indices alone, complete triangles using valid
            // vertex indices. Old code hashed every index before this budget.
            mesh.indices.resize(600_000, 0);
            scene
        };
        assert!(damage.prepare(oversized(), 1., &textures, None, false).is_some());
        assert!(damage.last.is_none());
        assert!(damage.prepare(oversized(), 1., &textures, None, true).is_some());
        assert!(damage.last.is_none());
        assert!(damage.prepare(square(), 1., &textures, None, true).is_some());
        assert!(damage.prepare(square(), 1., &textures, None, true).is_none());
    }

    #[test]
    fn w43_exact_scene_equality_keeps_float_and_index_distinctions() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        let scene_with_x = |x| {
            let mut scene = square();
            let Primitive::Mesh(mesh) = &mut scene[0].primitive else {
                unreachable!()
            };
            mesh.vertices[0].pos.x = x;
            scene
        };
        assert!(damage.prepare(scene_with_x(0.0), 1., &textures, None, true).is_some());
        assert!(damage.prepare(scene_with_x(-0.0), 1., &textures, None, true).is_some());
        assert!(damage.prepare(scene_with_x(-0.0), 1., &textures, None, true).is_none());
        let mut changed_index = scene_with_x(-0.0);
        let Primitive::Mesh(mesh) = &mut changed_index[0].primitive else {
            unreachable!()
        };
        mesh.indices[0] = (mesh.indices[0] + 1) % mesh.vertices.len() as u32;
        assert!(damage.prepare(changed_index, 1., &textures, None, true).is_some());
        for _ in 0..2 {
            assert!(damage.prepare(scene_with_x(f32::NAN), 1., &textures, None, true).is_some());
        }
    }

    #[test]
    fn zero_commit_idle_frame_deduplication_checks_exact_mesh_and_texture_delta() {
        let mut d = Damage::default();
        let t = TexturesDelta::default();
        // First frame commits once.
        assert!(d.prepare(square(), 1.5, &t, Some("guide"), true).is_some());
        assert_eq!(d.committed_frames, 1);
        assert_eq!(d.suppressed_frames, 0);

        // 10 consecutive idle wakes with identical scene and empty TexturesDelta
        // commit 0 additional buffers (W15.03/W15.04).
        for _ in 0..10 {
            assert!(d.prepare(square(), 1.5, &t, Some("guide"), true).is_none());
        }
        assert_eq!(d.committed_frames, 1);
        assert_eq!(d.suppressed_frames, 10);

        // UV or texture identity changes force a commit.
        let mut uv_changed = square();
        let Primitive::Mesh(mesh) = &mut uv_changed[0].primitive else {
            unreachable!()
        };
        mesh.vertices[0].uv.x = 0.5;
        assert!(d.prepare(uv_changed, 1.5, &t, Some("guide"), true).is_some());
        assert_eq!(d.committed_frames, 2);

        // Non-finite scale never falsely suppresses.
        assert!(d.prepare(square(), f32::NAN, &t, Some("guide"), true).is_some());
        assert!(d.last.is_none());

        // Reset (e.g. after Configure or drawer hide) forces next frame to commit once.
        assert!(d.prepare(square(), 1.5, &t, Some("guide"), true).is_some());
        assert!(d.prepare(square(), 1.5, &t, Some("guide"), true).is_none());
        d.reset();
        assert!(d.prepare(square(), 1.5, &t, Some("guide"), true).is_some());
        assert!(d.prepare(square(), 1.5, &t, Some("guide"), true).is_none());
    }
}
