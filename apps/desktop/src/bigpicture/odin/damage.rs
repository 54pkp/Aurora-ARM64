//! Keep the current layer buffer attached when an idle egui wake produces
//! exactly the same scene. Do not suppress animations, texture operations,
//! custom callbacks, or the first buffer after a configure.
use egui::{ClippedPrimitive, TextureId, TexturesDelta, epaint::Primitive};
use std::sync::Arc;

type Scene = Arc<[ClippedPrimitive]>;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv_write(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

// Match the native egui_glow scissor conversion (round in physical pixels,
// then clamp to the framebuffer). Equal *unclamped* integer bounds remain
// equal for every framebuffer size. A non-positive rounded span is empty
// after clamping too. Never infer visibility from vertex alpha, UVs, or an
// unverified callback. Invalid/nonfinite coordinates use exact comparison.
fn raster_clip(item: &ClippedPrimitive, ppp: f32) -> Option<[i32; 4]> {
    if !ppp.is_finite() || ppp <= 0.0 { return None; }
    let r = item.clip_rect;
    let physical = [r.min.x, r.min.y, r.max.x, r.max.y].map(|v| v * ppp);
    physical.iter().all(|v| v.is_finite())
        .then(|| physical.map(|v| v.round() as i32))
}

fn empty_mesh_scissor(item: &ClippedPrimitive, ppp: f32) -> bool {
    matches!(&item.primitive, Primitive::Mesh(_))
        && raster_clip(item, ppp).is_some_and(|[x0, y0, x1, y1]| x1 <= x0 || y1 <= y0)
}

fn scene_hash(primitives: &[ClippedPrimitive], ppp: f32, label: Option<&'static str>) -> Option<u64> {
    if !ppp.is_finite() || ppp <= 0.0 {
        return None;
    }
    let mut hash = FNV_OFFSET_BASIS;
    fnv_write(&mut hash, &ppp.to_bits().to_le_bytes());
    match label {
        Some(text) => {
            fnv_write(&mut hash, &[1]);
            fnv_write(&mut hash, &(text.len() as u64).to_le_bytes());
            fnv_write(&mut hash, text.as_bytes());
        }
        None => fnv_write(&mut hash, &[0]),
    }
    let mut count = 0u64;
    for item in primitives {
        // A subpixel trailing mask may have different egui geometry but no
        // scissor pixels. Ignore it only in the comparison, not in the
        // returned frame; active presentation and texture operations remain.
        if empty_mesh_scissor(item, ppp) { continue; }
        let Primitive::Mesh(mesh) = &item.primitive else {
            return None;
        };
        count += 1;
        if let Some(clip) = raster_clip(item, ppp) {
            fnv_write(&mut hash, &[1]);
            for v in clip { fnv_write(&mut hash, &v.to_le_bytes()); }
        } else {
            fnv_write(&mut hash, &[0]);
            for v in [item.clip_rect.min.x, item.clip_rect.min.y,
                      item.clip_rect.max.x, item.clip_rect.max.y] {
                fnv_write(&mut hash, &v.to_bits().to_le_bytes());
            }
        }
        match mesh.texture_id {
            TextureId::Managed(id) => {
                fnv_write(&mut hash, &[0]);
                fnv_write(&mut hash, &id.to_le_bytes());
            }
            TextureId::User(id) => {
                fnv_write(&mut hash, &[1]);
                fnv_write(&mut hash, &id.to_le_bytes());
            }
        }
        fnv_write(&mut hash, &(mesh.indices.len() as u64).to_le_bytes());
        for &idx in &mesh.indices {
            fnv_write(&mut hash, &idx.to_le_bytes());
        }
        fnv_write(&mut hash, &(mesh.vertices.len() as u64).to_le_bytes());
        for v in &mesh.vertices {
            fnv_write(&mut hash, &v.pos.x.to_bits().to_le_bytes());
            fnv_write(&mut hash, &v.pos.y.to_bits().to_le_bytes());
            fnv_write(&mut hash, &v.uv.x.to_bits().to_le_bytes());
            fnv_write(&mut hash, &v.uv.y.to_bits().to_le_bytes());
            fnv_write(&mut hash, &[v.color.r(), v.color.g(), v.color.b(), v.color.a()]);
        }
    }
    fnv_write(&mut hash, &count.to_le_bytes());
    Some(hash)
}

struct LastScene {
    scene: Scene,
    hash: u64,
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
        if bytes > 2 * 1024 * 1024 {
            return false;
        }
    }
    true
}

fn equal(a: &[ClippedPrimitive], b: &[ClippedPrimitive], ppp: f32) -> bool {
    let mut a = a.iter().filter(|item| !empty_mesh_scissor(item, ppp));
    let mut b = b.iter().filter(|item| !empty_mesh_scissor(item, ppp));
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) => {
                let same_clip = match (raster_clip(a, ppp), raster_clip(b, ppp)) {
                    (Some(x), Some(y)) => x == y,
                    (None, None) => a.clip_rect == b.clip_rect,
                    _ => false,
                };
                if !same_clip || !matches!((&a.primitive, &b.primitive),
                    (Primitive::Mesh(m), Primitive::Mesh(n)) if m == n) {
                    return false;
                }
            }
            _ => return false,
        }
    }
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
        // Large/non-mesh frames cannot be cached. Do not walk their entire
        // vertex/index payload at every 120 Hz frame just to discard the hash.
        // A freed texture also invalidates the comparison as before.
        let hash = (textures.free.is_empty() && comparable(&primitives))
            .then(|| scene_hash(&primitives, ppp, label)).flatten();
        if idle
            && textures.is_empty()
            && let (Some(hash), Some(last)) = (hash, &self.last)
            && last.hash == hash
            && last.scale_bits == ppp.to_bits()
            && last.label == label
            && equal(&last.scene, &primitives, ppp)
        {
            #[cfg(test)]
            { self.suppressed_frames = self.suppressed_frames.saturating_add(1); }
            return None;
        }
        let scene: Scene = primitives.into();
        #[cfg(test)]
        { self.committed_frames = self.committed_frames.saturating_add(1); }
        self.last = match hash {
            Some(hash) => Some(LastScene {
                scene: Arc::clone(&scene),
                hash,
                scale_bits: ppp.to_bits(),
                label,
            }),
            _ => None,
        };
        Some(scene)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, Pos2, Rect, epaint::Mesh};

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
    fn w47_idle_subpixel_mask_churn_keeps_last_visible_pixel_and_active_frames() {
        let mut d = Damage::default();
        let t = TexturesDelta::default();
        let ppp = 1.5;
        // Native scissor rounds x0/x1 to the same pixel (15). The mask has
        // real mesh vertices and a positive egui clip, but covers no pixels.
        let frame = |edge: f32, step: u8| {
            let mut scene = square();
            let mut mask = square().pop().unwrap();
            mask.clip_rect = Rect::from_min_max(Pos2::new(10.05, 0.0), Pos2::new(edge, 16.0));
            let Primitive::Mesh(mesh) = &mut mask.primitive else { unreachable!() };
            mesh.vertices[0].color = Color32::from_rgb(step, 64, 128);
            scene.push(mask);
            scene
        };
        let first = frame(10.15, 0);
        assert!(first[1].clip_rect.is_positive());
        assert!(empty_mesh_scissor(&first[1], ppp));
        assert!(d.prepare(first, ppp, &t, Some("system"), true).is_some());
        for tick in 1..=120 {
            let f = frame(10.15 + f32::from(tick % 4) * 0.01, tick);
            assert!(empty_mesh_scissor(&f[1], ppp));
            assert!(d.prepare(f, ppp, &t, Some("system"), true).is_none());
        }
        assert_eq!((d.committed_frames, d.suppressed_frames), (1, 120));

        // The first physical column appears and must be attached, even in
        // an otherwise idle/terminal frame. Returning to zero removes it.
        let visible = frame(10.51, 121);
        assert!(!empty_mesh_scissor(&visible[1], ppp));
        assert!(d.prepare(visible.clone(), ppp, &t, Some("system"), true).is_some());
        assert!(d.prepare(visible, ppp, &t, Some("system"), true).is_none());
        assert!(d.prepare(frame(10.15, 122), ppp, &t, Some("system"), true).is_some());
        assert!(d.prepare(frame(10.18, 123), ppp, &t, Some("system"), true).is_none());

        // Do not suppress actual animations, worker retry, or a configured
        // first frame even when the visible pixels are unchanged.
        assert!(d.prepare(frame(10.15, 124), ppp, &t, Some("system"), false).is_some());
        d.reset();
        assert!(d.prepare(frame(10.15, 125), ppp, &t, Some("system"), true).is_some());
        assert_eq!(d.committed_frames, 5);
    }

    #[test]
    fn w47_visible_clip_rounding_is_exact_and_non_mesh_is_never_hidden() {
        let mut d = Damage::default();
        let t = TexturesDelta::default();
        let mut a = square();
        a[0].clip_rect.max.x = 31.99;
        let mut b = a.clone();
        b[0].clip_rect.max.x = 31.95;
        assert_eq!(raster_clip(&a[0], 1.5), raster_clip(&b[0], 1.5));
        assert!(d.prepare(a, 1.5, &t, None, true).is_some());
        assert!(d.prepare(b.clone(), 1.5, &t, None, true).is_none());
        b[0].clip_rect.max.x = 31.50;
        assert!(d.prepare(b, 1.5, &t, None, true).is_some());
        let mut cb = square();
        cb[0].clip_rect.max.x = cb[0].clip_rect.min.x;
        cb[0].primitive = Primitive::Callback(egui::PaintCallback {
            rect: cb[0].clip_rect, callback: Arc::new(()),
        });
        assert!(!empty_mesh_scissor(&cb[0], 1.5));
        assert!(d.prepare(cb.clone(), 1.5, &t, None, true).is_some());
        assert!(d.prepare(cb, 1.5, &t, None, true).is_some());
    }

    #[test]
    fn zero_commit_idle_frame_deduplication_tracks_hash_and_texture_delta() {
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

        // UV or texture_id mutation changes hash and forces a commit.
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
