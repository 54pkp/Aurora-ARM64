//! Keep the current layer buffer attached when an idle egui wake produces
//! exactly the same scene. Do not suppress animations, texture operations,
//! custom callbacks, or the first buffer after a configure.
use egui::{ClippedPrimitive, TexturesDelta, epaint::Primitive};
use std::sync::Arc;

type Scene = Arc<[ClippedPrimitive]>;

const MAX_RETAINED_BYTES: usize = 2 * 1024 * 1024;
const MAX_COMPARABLE_TEXTURE_FREES: usize = 16;

// Match the native egui_glow scissor conversion: round in physical pixels,
// then clamp to the *same configured framebuffer* as the renderer. A clip
// going fully out of any edge can no longer keep an idle layer committing.
// Never infer visibility from alpha alone, UVs or callbacks. Unbounded
// clips must have the same saturating edge conversion as the painter: an
// infinite edge on one axis does not make the other axis visible. Only NaN
// remains unprovable using the existing exact-comparison fallback.
fn viewport_raster_clip(
    item: &ClippedPrimitive,
    ppp: f32,
    [w, h]: [i32; 2],
) -> Option<[i32; 4]> {
    if !ppp.is_finite() || ppp <= 0.0 {
        return None;
    }
    let r = item.clip_rect;
    let physical = [r.min.x, r.min.y, r.max.x, r.max.y].map(|v| v * ppp);
    if physical.iter().any(|v| v.is_nan()) {
        return None;
    }
    let [x0, y0, x1, y1] = physical.map(|v| v.round() as i32);
    let x0 = x0.clamp(0, w);
    let y0 = y0.clamp(0, h);
    Some([x0, y0, x1.clamp(x0, w), y1.clamp(y0, h)])
}

fn viewport_empty_mesh_scissor(item: &ClippedPrimitive, ppp: f32, bounds: [i32; 2]) -> bool {
    matches!(&item.primitive, Primitive::Mesh(_))
        && viewport_raster_clip(item, ppp, bounds)
            .is_some_and(|[x0, y0, x1, y1]| x1 == x0 || y1 == y0)
}

// In addition to a zero physical scissor, a managed mesh with no
// indices cannot issue a single GL_TRIANGLES primitive. The tessellator
// retains a mesh with orphan vertices (Mesh::is_empty requires both
// vectors empty), so scratch vertex churn can otherwise submit an
// identical visible scene at every idle wake. Keep unprovable clips,
// external textures and callbacks on the old conservative path.
fn viewport_nonpainting_mesh(item: &ClippedPrimitive, ppp: f32, bounds: [i32; 2]) -> bool {
    viewport_empty_mesh_scissor(item, ppp, bounds)
        || matches!(&item.primitive, Primitive::Mesh(mesh)
            if matches!(mesh.texture_id, egui::TextureId::Managed(_))
                && (mesh.indices.is_empty() || exact_zero_quad(mesh, ppp))
                && viewport_raster_clip(item, ppp, bounds).is_some())
}

// The native layer constructs egui_glow with dithering=false. Its regular
// premultiplied mesh fragment multiplies the vertex RGBA by the normalized
// managed texture; even its LCD dual-source color and blend coverage are
// exactly zero when every vertex is [0,0,0,0]. Alpha-zero *additive* colors
// are not zero. A near-zero QAM gamma fade can round an outgoing textured
// quad to exact transparent before removing the shape. Retain this narrow
// proof only for small, ordinary, finite in-range UV indexed quads; no scan
// of arbitrary geometry, no external textures or shader/callback inference.
fn exact_zero_quad(mesh: &egui::epaint::Mesh, ppp: f32) -> bool {
    // Preserve the standard atlas/color-mesh final-clear contract. Only
    // an independently uploaded managed image is this fade witness.
    matches!(mesh.texture_id, egui::TextureId::Managed(id) if id != 0)
        && mesh.vertices.len() == 4 && mesh.indices.len() == 6
        && (0.125..=16.0).contains(&ppp)
        && mesh.vertices.iter().all(|v| {
            v.color == egui::Color32::TRANSPARENT
                && v.pos.x.abs() <= 1_048_576.0 && v.pos.y.abs() <= 1_048_576.0
                && (0.0..=1.0).contains(&v.uv.x) && (0.0..=1.0).contains(&v.uv.y)
        })
        && mesh.indices.iter().all(|&i| i < 4)
}

#[cfg(test)]
fn raster_clip(item: &ClippedPrimitive, ppp: f32) -> Option<[i32; 4]> {
    viewport_raster_clip(item, ppp, [1920, 1080])
}

#[cfg(test)]
fn empty_mesh_scissor(item: &ClippedPrimitive, ppp: f32) -> bool {
    viewport_empty_mesh_scissor(item, ppp, [1920, 1080])
}


struct LastScene {
    scene: Scene,
    scale_bits: u32,
    bounds: [i32; 2],
    label: Option<&'static str>,
}

// This is an invalidation witness, not a frame/commit receipt. Keep it
// independent of the bounded mesh cache (large/callback scenes may not fit).
// All values come from the same existing current render projection.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct DrawerPresentation {
    ppp:Option<u32>,
    view:Option<u32>,
    reduced_motion:bool,
    high_contrast:bool,
    text_scale_pct:u8,
}

#[derive(Default)]
pub(super) struct Damage {
    last: Option<LastScene>,
    drawer_presentation: Option<DrawerPresentation>,
    #[cfg(test)]
    committed_frames: u64,
    #[cfg(test)]
    suppressed_frames: u64,
}

#[derive(Clone, Copy)]
enum MeshFootprint {
    Allocated,
    Live,
}

fn comparable<'a>(
    primitives: impl IntoIterator<Item = &'a ClippedPrimitive>,
    textures: &TexturesDelta,
) -> bool {
    comparable_with_footprint(primitives, textures, MeshFootprint::Allocated)
}

fn comparable_with_footprint<'a>(
    primitives: impl IntoIterator<Item = &'a ClippedPrimitive>,
    textures: &TexturesDelta,
    footprint: MeshFootprint,
) -> bool {
    let freed = &textures.free;
    // The painter draws before applying frees. It can keep this scene as a
    // reference only if none of its textures disappear after painting.
    // Bound the extra checks (including hash-table capacity), and don't
    // reason about user textures.
    let has_frees = !freed.is_empty();
    if has_frees
        && (freed.len() > MAX_COMPARABLE_TEXTURE_FREES
            || freed.capacity() > 4 * MAX_COMPARABLE_TEXTURE_FREES
            || freed.iter().any(|id| !matches!(id, egui::TextureId::Managed(_))))
    {
        return false;
    }
    // This is only a cache for small UI meshes. Avoid pinning large page
    // buffers or retaining arbitrary renderer callbacks after painting.
    let mut bytes = 0usize;
    for item in primitives {
        let Primitive::Mesh(mesh) = &item.primitive else {
            return false;
        };
        if has_frees
            && (!matches!(mesh.texture_id, egui::TextureId::Managed(_))
                || freed.contains(&mesh.texture_id))
        {
            return false;
        }
        let (vertices, indices) = match footprint {
            MeshFootprint::Allocated => (mesh.vertices.capacity(), mesh.indices.capacity()),
            MeshFootprint::Live => (mesh.vertices.len(), mesh.indices.len()),
        };
        bytes = bytes
            .saturating_add(size_of::<ClippedPrimitive>())
            .saturating_add(vertices * size_of::<egui::epaint::Vertex>())
            .saturating_add(indices * size_of::<u32>());
        if bytes > MAX_RETAINED_BYTES {
            return false;
        }
    }
    true
}

fn retain_scene(
    scene: &Scene,
    textures: &TexturesDelta,
    ppp: f32,
    bounds: [i32; 2],
) -> Option<Scene> {
    // Bound the primitive-table walk even if all meshes end up clipped out.
    if std::mem::size_of_val(scene.as_ref()) > MAX_RETAINED_BYTES {
        return None;
    }
    if comparable(scene.iter(), textures) {
        return Some(Arc::clone(scene));
    }

    // Rendering still receives the original scene. If it was not cacheable,
    // keep only the exact, bounded visible subsequence for the next idle wake.
    // This includes the final frame that removes an oversized overlay: its
    // remaining visible scene can be stable even while the clipped mesh churns.
    let visible = || {
        scene
            .iter()
            .filter(|item| !viewport_nonpainting_mesh(item, ppp, bounds))
    };
    // A small visible mesh can still own scratch capacity from a much
    // larger draw. Do not pin that allocation, or treat it as more pixels
    // and force the same static frame to be submitted on each logic wake.
    if !comparable_with_footprint(visible(), textures, MeshFootprint::Live) {
        return None;
    }
    let compact: Scene = visible().cloned().collect();
    comparable(compact.iter(), textures).then_some(compact)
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

// Compare only meshes that can cover physical pixels. Keep the prior
// bit-exact vertex/UV/index/color proof and fail closed for callbacks.
fn equal(
    a: &[ClippedPrimitive],
    b: &[ClippedPrimitive],
    ppp: f32,
    bounds: [i32; 2],
) -> bool {
    let in_view = |item: &&ClippedPrimitive| !viewport_nonpainting_mesh(item, ppp, bounds);
    let mut a = a.iter().filter(in_view);
    let mut b = b.iter().filter(in_view);
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) => {
                let same_clip = match (viewport_raster_clip(a, ppp, bounds), viewport_raster_clip(b, ppp, bounds)) {
                    (Some(x), Some(y)) => x == y,
                    (None, None) => same_point(a.clip_rect.min, b.clip_rect.min)
                        && same_point(a.clip_rect.max, b.clip_rect.max),
                    _ => false,
                };
                let (Primitive::Mesh(a), Primitive::Mesh(b)) = (&a.primitive, &b.primitive) else {
                    return false;
                };
                if !same_clip || a.texture_id != b.texture_id || a.vertices.len() != b.vertices.len()
                    || a.indices != b.indices || !a.vertices.iter().zip(&b.vertices).all(|(a,b)|
                        a.color == b.color && same_point(a.pos,b.pos) && same_point(a.uv,b.uv))
                { return false; }
            }
            _ => return false,
        }
    }
}

impl Damage {
    pub(super) fn reset(&mut self) {
        self.last = None;
    }

    /// Observe the actual parent DPI/loaded preference mirror before checking
    /// dirtiness or acquiring a slot. One change invalidates the cached scene
    /// and marks the caller dirty; stable later logic wakes do not manufacture
    /// a repaint. The caller retains dirty through compositor backpressure.
    pub(super) fn observe_drawer_presentation(&mut self,ppp:f32,view:f32,
        reduced_motion:bool,high_contrast:bool,text_scale_pct:u8)->bool{
        let bits=|v:f32|(v.is_finite() && v>0.0).then_some(v.to_bits());
        let next=DrawerPresentation{ppp:bits(ppp),view:bits(view),reduced_motion,high_contrast,text_scale_pct};
        let changed=self.drawer_presentation.replace(next)!=Some(next);
        if changed {self.reset();}
        changed
    }

    /// Closing before submission means the painter never received this
    /// frame's ordered set/free delta. Keeping a warm context with that
    /// renderer would cross two different atlas generations. Retire the
    /// pair on a nonempty delta; a clean close may keep the warm pair.
    /// Consume the abandoned CPU delta exactly once without sending a
    /// hidden/closing frame or freeing textures still owned by the renderer.
    pub(super) fn discard_unsubmitted_close(&mut self,textures:&mut TexturesDelta)->bool{
        let can_keep_pair=textures.is_empty();
        textures.clear();
        self.reset();
        can_keep_pair
    }

    // Redraw is the worker's negative receipt, not a Wayland frame callback.
    // A queued scene was cached before submit, but never attached. Invalidate
    // comparison and keep the returned slot for the first identical retry.
    pub(super) fn retry_rejected(&mut self, slot: &mut bool, dirty: &mut bool) {
        self.reset();
        *slot = true;
        *dirty = true;
    }

    #[cfg(test)]
    fn prepare(
        &mut self,
        primitives: Vec<ClippedPrimitive>,
        ppp: f32,
        textures: &TexturesDelta,
        label: Option<&'static str>,
        idle: bool,
    ) -> Option<Scene> {
        self.prepare_sized(primitives, ppp, [1920, 1080], textures, label, idle)
    }

    pub(super) fn prepare_sized(
        &mut self,
        primitives: Vec<ClippedPrimitive>,
        ppp: f32,
        size: [u32; 2],
        textures: &TexturesDelta,
        label: Option<&'static str>,
        idle: bool,
    ) -> Option<Scene> {
        let bounds = match size.map(i32::try_from) {
            [Ok(w), Ok(h)] if w > 0 && h > 0 => Some([w, h]),
            _ => None,
        };
        // Retention and comparison have different budgets. An oversized
        // mesh clipped to zero pixels cannot affect an idle buffer and need
        // not fit the retention budget. The primitive table is still capped
        // before walking it, and exact mesh comparisons are bounded by the
        // already-retained scene. Active frames bypass this proof.
        let scale_bits = ppp.to_bits();
        let valid_scale = ppp.is_finite() && ppp > 0.0;
        if idle
            && valid_scale
            && std::mem::size_of_val(primitives.as_slice()) <= MAX_RETAINED_BYTES
            && textures.is_empty()
            && let Some(bounds) = bounds
            && let Some(last) = &self.last
            && last.scale_bits == scale_bits
            && last.bounds == bounds
            && last.label == label
            && equal(&last.scene, &primitives, ppp, bounds)
        {
            #[cfg(test)]
            { self.suppressed_frames = self.suppressed_frames.saturating_add(1); }
            return None;
        }
        let scene: Scene = primitives.into();
        #[cfg(test)]
        { self.committed_frames = self.committed_frames.saturating_add(1); }
        self.last = bounds.filter(|_| valid_scale).and_then(|bounds| {
            let reference = retain_scene(&scene, textures, ppp, bounds)?;
            Some(LastScene {
                scene: reference,
                scale_bits,
                bounds,
                label,
            })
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
    fn w52_private_drawer_mirror_delta_marks_dirty_once_and_holds_latest_through_backpressure(){
        let mut damage=Damage::default();
        let textures=TexturesDelta::default();
        let mut dirty=damage.observe_drawer_presentation(1.42,1.0,false,false,100);
        let mut slot=true;
        let mut submitted=0;
        let mut draw=|d:&mut Damage,dirty:&mut bool,slot:&mut bool,ppp:f32,label|{
            if *dirty && *slot {
                *dirty=false;
                if d.prepare(square(),ppp,&textures,label,true).is_some(){
                    submitted+=1;
                    *slot=false;
                }
            }
        };
        draw(&mut damage,&mut dirty,&mut slot,1.42,Some("system"));
        assert!(!slot && !dirty);
        slot=true; // actual Ready for that frame
        for _ in 0..120{
            dirty|=damage.observe_drawer_presentation(1.42,1.0,false,false,100);
            draw(&mut damage,&mut dirty,&mut slot,1.42,Some("system"));
        }
        assert!(slot && !dirty);
        // Two distinct mirror changes arrive while the renderer owns its
        // existing slot. The newest current values are rendered once on Ready.
        slot=false;
        dirty|=damage.observe_drawer_presentation(1.5,1.25,false,false,125);
        draw(&mut damage,&mut dirty,&mut slot,1.5,Some("system"));
        assert!(dirty && !slot);
        dirty|=damage.observe_drawer_presentation(1.5,1.25,true,true,150);
        draw(&mut damage,&mut dirty,&mut slot,1.5,Some("system"));
        assert!(dirty && !slot);
        slot=true;
        dirty|=damage.observe_drawer_presentation(1.5,1.25,true,true,150);
        draw(&mut damage,&mut dirty,&mut slot,1.5,Some("system"));
        assert!(!dirty && !slot);
        slot=true;
        for _ in 0..120{
            dirty|=damage.observe_drawer_presentation(1.5,1.25,true,true,150);
            draw(&mut damage,&mut dirty,&mut slot,1.5,Some("system"));
        }
        assert!(slot && !dirty);
        assert_eq!(submitted,2);
        assert_eq!((damage.committed_frames,damage.suppressed_frames),(2,0));
        // Unknown geometry never supplies a cached comparison, and an
        // identical unknown observation is not a new 120 Hz wake source.
        assert!(damage.observe_drawer_presentation(f32::NAN,1.25,true,true,150));
        assert!(!damage.observe_drawer_presentation(f32::NAN,1.25,true,true,150));
        assert!(damage.last.is_none());
    }

    #[test]
    fn w52_drawer_close_with_unsubmitted_texture_delta_retires_warm_pair_once(){
        let mut damage=Damage::default();
        let mut delta=TexturesDelta::default();
        let layer=Some("guide");
        assert!(damage.prepare(square(),1.5,&delta,layer,true).is_some());
        assert!(damage.prepare(square(),1.5,&delta,layer,true).is_none());
        // With no pending modifications the exact warm context/renderer
        // may survive; compare state still retires for the next visit.
        assert!(damage.discard_unsubmitted_close(&mut delta));
        assert!(damage.last.is_none());
        assert!(damage.prepare(square(),1.5,&delta,Some("system"),true).is_some());
        for (set,free) in [(true,false),(false,true),(true,true)] {
            if set {
                delta.push(TextureId::Managed(7),egui::epaint::ImageDelta::full(
                    egui::ColorImage::filled([1,1],Color32::WHITE),egui::TextureOptions::NEAREST));
            }
            if free {delta.free(TextureId::Managed(7));}
            assert!(!damage.discard_unsubmitted_close(&mut delta));
            assert!(delta.is_empty() && damage.last.is_none());
            // No commit was counted for the closing frame. Next new pair
            // necessarily draws even if its scene matches the old pixels.
            assert!(damage.prepare(square(),1.5,&delta,layer,true).is_some());
            assert!(damage.prepare(square(),1.5,&delta,layer,true).is_none());
        }
        assert_eq!((damage.committed_frames,damage.suppressed_frames),(5,4));
    }

    fn upload_pixel(output: &mut egui::FullOutput, id: TextureId, pixel: Color32) {
        output.textures_delta.push(
            id,
            egui::epaint::ImageDelta::full(
                egui::ColorImage::filled([1, 1], pixel),
                egui::TextureOptions::NEAREST,
            ),
        );
    }

    #[test]
    fn texture_operations_and_callbacks_always_reach_renderer() {
        let mut d = Damage::default();
        let clean = TexturesDelta::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = egui::FullOutput::default();
        let id = TextureId::default();

        assert!(d.prepare(square(), 1., &clean, None, true).is_some());
        upload_pixel(&mut output, id, Color32::WHITE);
        textures.with_frame(&mut output, |frame, out| {
            assert!(d.prepare(square(), 1., &out.textures_delta, None, true).is_some());
            assert_eq!(frame.image(id).unwrap().pixels.as_slice(), &[Color32::WHITE]);
        });
        output.textures_delta.free(id);
        textures.with_frame(&mut output, |frame, out| {
            assert!(d.prepare(square(), 1., &out.textures_delta, None, true).is_some());
            assert_eq!(frame.image(id).unwrap().pixels.as_slice(), &[Color32::WHITE]);
        });
        assert!(textures.image(id).is_none());

        assert!(d.prepare(square(), 1., &clean, None, true).is_some());
        let mut cb = square();
        cb[0].primitive = Primitive::Callback(egui::PaintCallback {
            rect: cb[0].clip_rect,
            callback: Arc::new(()),
        });
        assert!(d.prepare(cb.clone(), 1., &clean, None, true).is_some());
        assert!(d.prepare(cb, 1., &clean, None, true).is_some());
        assert!(d.last.is_none());
    }

    #[test]
    fn w52_idle_scene_does_not_resubmit_after_unpainted_art_is_freed() {
        let mut d = Damage::default();
        let clean = TexturesDelta::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = egui::FullOutput::default();
        let label = Some("library");
        let viewed = |right: f32| {
            let mut scene = square();
            scene[0].clip_rect.max.x = right;
            scene
        };
        let referenced = TextureId::default();
        let offscreen = [TextureId::Managed(42), TextureId::Managed(43)];
        upload_pixel(&mut output, referenced, Color32::WHITE);
        upload_pixel(&mut output, offscreen[0], Color32::RED);
        upload_pixel(&mut output, offscreen[1], Color32::BLUE);
        textures.finish(&mut output);
        assert!(d.prepare(viewed(32.0), 1.5, &clean, label, true).is_some());

        // A scroll tail and expiry of an offscreen managed image share the
        // submission. Its free must reach the painter even if the geometry
        // doesn't change, but must not force another idle buffer afterwards.
        for (id, pixel) in offscreen.into_iter().zip([Color32::RED, Color32::BLUE]) {
            output.textures_delta.free(id);
            textures.with_frame(&mut output, |frame, out| {
                assert!(d.prepare(viewed(31.0), 1.5, &out.textures_delta, label, true).is_some());
                assert_eq!(frame.image(id).unwrap().pixels.as_slice(), &[pixel]);
                assert_eq!(frame.image(referenced).unwrap().pixels.as_slice(), &[Color32::WHITE]);
            });
            assert!(textures.image(id).is_none());
            assert!(d.prepare(viewed(31.0), 1.5, &clean, label, true).is_none());
        }

        // When the painter frees a referenced texture, the next identical
        // mesh no longer draws it; clearing the old pixels needs a buffer.
        output.textures_delta.free(referenced);
        textures.with_frame(&mut output, |frame, out| {
            assert!(d.prepare(viewed(31.0), 1.5, &out.textures_delta, label, true).is_some());
            assert_eq!(frame.image(referenced).unwrap().pixels.as_slice(), &[Color32::WHITE]);
        });
        assert!(textures.image(referenced).is_none());
        assert!(d.prepare(viewed(31.0), 1.5, &clean, label, true).is_some());
        assert!(d.prepare(viewed(30.0), 1.5, &clean, label, true).is_some());

        // Still preserve active frames and the first retry after rejection.
        assert!(d.prepare(viewed(30.0), 1.5, &clean, label, false).is_some());
        let (mut slot, mut dirty) = (false, false);
        d.retry_rejected(&mut slot, &mut dirty);
        assert!(slot && dirty);
        assert!(d.prepare(viewed(30.0), 1.5, &clean, label, true).is_some());
        assert!(d.prepare(viewed(30.0), 1.5, &clean, label, true).is_none());
        assert_eq!((d.committed_frames, d.suppressed_frames), (8, 3));
    }

    #[test]
    fn w52_texture_free_retention_proof_is_bounded_and_managed_only() {
        let scene = square();
        let mut textures = crate::test_textures::FrameTextures::default();
        let extra = TextureId::Managed(42);
        let external = TextureId::User(42);

        // Prepare the actual resident pixels in a distinct upload frame; the
        // comparisons must receive the original free-only batches.
        let mut upload = egui::FullOutput::default();
        upload_pixel(&mut upload, TextureId::Managed(1), Color32::RED);
        upload_pixel(&mut upload, extra, Color32::BLUE);
        upload_pixel(&mut upload, external, Color32::GREEN);
        textures.finish(&mut upload);
        let mut bounded = egui::FullOutput::default();
        for id in (1..=MAX_COMPARABLE_TEXTURE_FREES as u64).map(TextureId::Managed) {
            bounded.textures_delta.free(id);
        }
        textures.with_frame(&mut bounded, |frame, out| {
            assert_eq!(out.textures_delta.free.len(), MAX_COMPARABLE_TEXTURE_FREES);
            assert!(comparable(&scene, &out.textures_delta));
            assert_eq!(frame.image(TextureId::Managed(1)).unwrap().pixels.as_slice(), &[Color32::RED]);
        });
        assert!(textures.image(TextureId::Managed(1)).is_none());
        let mut too_many = egui::FullOutput::default();
        for id in (1..=MAX_COMPARABLE_TEXTURE_FREES as u64).map(TextureId::Managed) {
            too_many.textures_delta.free(id);
        }
        too_many.textures_delta.free(extra);
        textures.with_frame(&mut too_many, |frame, out| {
            assert_eq!(out.textures_delta.free.len(), MAX_COMPARABLE_TEXTURE_FREES + 1);
            assert!(!comparable(&scene, &out.textures_delta));
            assert_eq!(frame.image(extra).unwrap().pixels.as_slice(), &[Color32::BLUE]);
        });
        assert!(textures.image(extra).is_none());

        let mut external_free = egui::FullOutput::default();
        external_free.textures_delta.free(external);
        textures.with_frame(&mut external_free, |frame, out| {
            assert!(!comparable(&scene, &out.textures_delta));
            assert_eq!(frame.image(external).unwrap().pixels.as_slice(), &[Color32::GREEN]);
        });
        assert!(textures.image(external).is_none());

        let mut sparse = egui::FullOutput::default();
        sparse.textures_delta.free.reserve(128);
        sparse.textures_delta.free(extra);
        textures.with_frame(&mut sparse, |_, out| {
            assert_eq!(out.textures_delta.free.len(), 1);
            assert!(out.textures_delta.free.capacity() > 4 * MAX_COMPARABLE_TEXTURE_FREES);
            assert!(!comparable(&scene, &out.textures_delta));
        });

        // Use a fresh small delta to isolate the external-mesh check.
        let mut externally_owned = scene;
        let Primitive::Mesh(mesh) = &mut externally_owned[0].primitive else {
            unreachable!()
        };
        mesh.texture_id = TextureId::User(7);
        let mut external_mesh = egui::FullOutput::default();
        external_mesh.textures_delta.free(extra);
        textures.with_frame(&mut external_mesh, |_, out| {
            assert!(out.textures_delta.free.capacity() <= 4 * MAX_COMPARABLE_TEXTURE_FREES);
            assert!(!comparable(&externally_owned, &out.textures_delta));
        });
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
    fn m27v_final_drawer_pixel_then_covered_root_and_first_return_input() {
        use crate::bigpicture::frame_pacer::{
            FramePacerState, RepaintPlan, RepaintReason, background_root_plan,
            root_return_requires_repaint,
        };
        // Right-hand QAM, then left-hand Guide, with probe labels disabled.
        for (moving, terminal) in [([16.0, 32.0], [31.0, 32.0]), ([0.0, 16.0], [0.0, 1.0])] {
            let mut damage = Damage::default();
            let mut textures = TexturesDelta::default();
            let size = [32, 16];
            let prepare = |d: &mut Damage, [left, right]: [f32; 2], idle| {
                let mut scene = square();
                scene[0].clip_rect.min.x = left;
                scene[0].clip_rect.max.x = right;
                d.prepare_sized(scene, 1.0, size, &textures, None, idle).is_some()
            };
            // A delayed Ready can skip all intermediate positions. The last
            // one-pixel strip is still different even with no next paint.
            assert!(prepare(&mut damage, moving, false));
            assert!(prepare(&mut damage, terminal, true));
            assert!(!prepare(&mut damage, terminal, true));
            assert!(damage.discard_unsubmitted_close(&mut textures));
            let mut root = FramePacerState::new();
            assert_eq!(background_root_plan(true, true, true, false), Some(RepaintPlan::WaitForEvent));
            assert!(!root_return_requires_repaint(true, false, true, false, Some(false), Some(true)));
            // Viewport focus can be the first signal after a long covered
            // interval; actual input must not wait for a stale drawer timer.
            assert!(root_return_requires_repaint(true, false, true, false, Some(true), Some(false)));
            assert_eq!(root.plan_repaint_for(&[RepaintReason::UserInput], 90_000), RepaintPlan::ImmediateNextFrame);
            assert_eq!(root.plan_repaint_for(&[], 90_008), RepaintPlan::WaitForEvent);
        }
    }

    #[test]
    fn w52_held_navigation_reverse_short_pause_keeps_terminal_scene_and_one_retry() {
        use crate::bigpicture::frame_pacer::{FramePacerState, RepaintPlan, RepaintReason};
        use crate::bigpicture::ui_motion::FocusRectSpring;

        let mut pacer = FramePacerState::new();
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        let dt = 1.0_f32 / 120.0;
        let start = Rect::from_min_size(Pos2::new(8.0, 8.0), egui::vec2(32.0, 16.0));
        let target = start.translate(egui::vec2(120.0, 0.0));
        let make_scene = |rect| {
            let mut scene = square();
            let Primitive::Mesh(mesh) = &mut scene[0].primitive else { unreachable!() };
            *mesh = Mesh::default();
            mesh.add_colored_rect(rect, Color32::WHITE);
            scene[0].clip_rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(256.0, 128.0));
            scene
        };
        let mut spring = FocusRectSpring::new();
        spring.set_target(start, false);
        assert!(damage.prepare(make_scene(start), 1.5, &textures, Some("guide"), true).is_some());

        // Long navigation hold stays responsive even after the first glide settles.
        spring.set_target(target, false);
        for tick in 1..=120 {
            let rect = spring.advance_frame(dt, dt, false).unwrap();
            let plan = pacer.plan_repaint_for(&[RepaintReason::UserInput], tick * 8);
            assert_eq!(plan, RepaintPlan::ImmediateNextFrame);
            assert!(damage.prepare(make_scene(rect), 1.5, &textures, Some("guide"), false).is_some());
        }
        assert_eq!(spring.rect(), Some(target));
        assert!(!spring.is_animating());

        // Reversal opens a fresh timeline. A short stall on its second
        // pass accounts for five refresh intervals, not one predicted step.
        spring.set_target(start, false);
        let mut samples = 0u64;
        loop {
            let actual_dt = if samples == 1 { dt * 5.0 } else { dt };
            let rect = spring.advance_frame(dt, actual_dt, false).unwrap();
            samples += 1;
            let reasons = if spring.is_animating() { &[RepaintReason::ActiveAnimation][..] } else { &[][..] };
            let plan = pacer.plan_repaint_for(reasons, 1000 + samples * 8);
            let terminal = !spring.is_animating();
            assert_eq!(plan, if terminal { RepaintPlan::WaitForEvent } else { RepaintPlan::ImmediateNextFrame });
            // Even on the first idle plan the changed terminal scene must be
            // offered to the worker. This is a preparation, not a Presented receipt.
            assert!(damage.prepare(make_scene(rect), 1.5, &textures, Some("guide"), terminal).is_some());
            if terminal {
                assert_eq!(rect, start);
                break;
            }
            assert!(samples < 17);
        }
        assert_eq!(samples, 13, "four predicted-only repaint steps removed at 120 Hz");

        // Simulate an explicit worker rejection, not a fake Wayland present.
        // A returned slot and dirty signal force the exact final scene once.
        let (mut slot, mut dirty) = (false, false);
        damage.retry_rejected(&mut slot, &mut dirty);
        assert!(slot && dirty);
        assert!(damage.prepare(make_scene(start), 1.5, &textures, Some("guide"), true).is_some());
        let submitted = damage.committed_frames;
        for tick in 0..120 {
            assert_eq!(pacer.plan_repaint_for(&[], 1200 + tick * 8), RepaintPlan::WaitForEvent);
            assert!(damage.prepare(make_scene(start), 1.5, &textures, Some("guide"), true).is_none());
        }
        assert_eq!(damage.committed_frames, submitted);
        assert_eq!(damage.suppressed_frames, 120);
        // An independent visible producer still changes the submitted scene.
        assert!(damage.prepare(make_scene(target), 1.5, &textures, Some("guide"), true).is_some());
    }

    #[test]
    fn m26c_static_drawer_keeps_compact_damage_across_game_menu_game() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        let size = [40, 24];
        // Fullscreen native clips and real indexed triangles. Only spare
        // storage differs; the worker must still receive its full original.
        let frame = |right: bool, reserve: bool| {
            let mut scene = square();
            let clip = scene[0].clip_rect;
            let Primitive::Mesh(mesh) = &mut scene[0].primitive else { unreachable!() };
            if reserve {
                // epaint::Mesh::clear keeps its high-water index allocation.
                mesh.reserve_triangles(MAX_RETAINED_BYTES / (3 * size_of::<u32>()) + 1);
                mesh.clear();
                mesh.add_colored_rect(clip, Color32::WHITE);
            }
            if right {
                for v in &mut mesh.vertices { v.pos.x += 4.; }
            }
            scene
        };
        let ppp = 1.25;
        let prepare = |d: &mut Damage, scene, idle| {
            d.prepare_sized(scene, ppp, size, &textures, None, idle)
        };

        assert!(prepare(&mut damage, vec![], true).unwrap().is_empty());
        let first = prepare(&mut damage, frame(false, true), false).unwrap();
        for slot in 0..120 {
            assert!(prepare(&mut damage, frame(false, slot == 0), true).is_none(),
                "settled Guide submitted again at idle slot {slot}");
        }
        let reference = &damage.last.as_ref().expect("compact Guide reference").scene;
        assert!(!Arc::ptr_eq(&first, reference));
        let Primitive::Mesh(original) = &first[0].primitive else { unreachable!() };
        let Primitive::Mesh(cached) = &reference[0].primitive else { unreachable!() };
        assert!(original.indices.capacity() * size_of::<u32>() > MAX_RETAINED_BYTES);
        assert_eq!(cached.indices, original.indices);
        assert!(cached.indices.capacity() * size_of::<u32>() < MAX_RETAINED_BYTES);
        // The first QAM geometry and an explicitly active pass still draw.
        assert!(prepare(&mut damage, frame(true, true), true).is_some());
        assert!(prepare(&mut damage, frame(true, false), false).is_some());
        assert!(prepare(&mut damage, frame(true, false), true).is_none());
        // A rejected worker submission is never credited as an attachment.
        let (mut slot, mut dirty) = (false, false);
        damage.retry_rejected(&mut slot, &mut dirty);
        assert!(slot && dirty);
        assert!(prepare(&mut damage, frame(true, true), true).is_some());
        assert!(prepare(&mut damage, vec![], true).unwrap().is_empty());
        assert!(prepare(&mut damage, vec![], true).is_none());
        assert_eq!((damage.committed_frames, damage.suppressed_frames), (6, 122));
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
    fn w52_large_zero_pixel_overlay_keeps_idle_slot_and_visible_tail() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        let ppp = 1.5;
        let layer = Some("guide");
        let frame = |edge: f32, step: u8| {
            let mut scene = square();
            let mut overlay = square().pop().unwrap();
            overlay.clip_rect.max.x = edge / ppp;
            let Primitive::Mesh(mesh) = &mut overlay.primitive else {
                unreachable!();
            };
            // A valid mesh beyond the retention budget. Geometry remains
            // subject to the native physical-pixel scissor.
            mesh.indices.resize(600_000, 0);
            mesh.indices[..6].copy_from_slice(&[0, 1, 2, 2, 1, 3]);
            mesh.vertices[0].color = Color32::from_rgb(step, 64, 128);
            scene.push(overlay);
            scene
        };

        assert!(damage.prepare(square(), ppp, &textures, layer, true).is_some());
        for tick in 1..=3 {
            let invisible = frame(0.49, tick);
            assert!(empty_mesh_scissor(&invisible[1], ppp));
            assert!(!comparable(&invisible, &textures));
            assert!(damage.prepare(invisible, ppp, &textures, layer, true).is_none());
        }
        assert!(damage.last.is_some());

        // Do not suppress the first or last covered pixel, even if this
        // is the final turn of the animation and it no longer wakes itself.
        let visible = frame(0.51, 4);
        assert!(!empty_mesh_scissor(&visible[1], ppp));
        assert!(damage.prepare(visible, ppp, &textures, layer, true).is_some());
        assert!(damage.last.is_none());
        assert!(damage.prepare(square(), ppp, &textures, layer, true).is_some());
        assert!(damage.prepare(square(), ppp, &textures, layer, true).is_none());

        // An active frame is never elided, and a worker rejection still
        // clears the retained proof and forces the identical retry.
        assert!(damage.prepare(frame(0.49, 5), ppp, &textures, layer, false).is_some());
        let (mut slot, mut dirty) = (false, false);
        damage.retry_rejected(&mut slot, &mut dirty);
        assert!(slot && dirty);
        assert!(damage.prepare(square(), ppp, &textures, layer, true).is_some());
        assert_eq!((damage.committed_frames, damage.suppressed_frames), (5, 4));
    }

    #[test]
    fn w52_right_and_bottom_scissor_wakes_keep_the_previous_visible_tail() {
        let textures = TexturesDelta::default();
        let size = [32, 16];
        let layer = Some("guide");
        for ppp in [1.0_f32, 1.25, 1.42, 1.5] {
            for axis in 0..2 {
                let mut damage = Damage::default();
                let frame = |delta: f32, color: u8| {
                    let mut scene = square();
                    let clip = Rect::from_min_max(Pos2::ZERO, Pos2::new(64.0, 64.0));
                    let mut mesh = Mesh::default();
                    mesh.add_colored_rect(clip, Color32::from_rgb(color, 64, 128));
                    let mut overlay = ClippedPrimitive {
                        clip_rect: clip,
                        primitive: Primitive::Mesh(mesh),
                    };
                    let edge = (size[axis] as f32 + delta) / ppp;
                    if axis == 0 {
                        overlay.clip_rect.min.x = edge;
                    } else {
                        overlay.clip_rect.min.y = edge;
                    }
                    scene.push(overlay);
                    scene
                };
                let now = frame(0.10, 0);
                assert!(viewport_empty_mesh_scissor(&now[1], ppp, [32, 16]));
                assert!(damage.prepare_sized(now, ppp, size, &textures, layer, true).is_some());
                for tick in 1..=120_u8 {
                    let outside = frame(f32::from(tick % 4) + 0.10, tick);
                    assert!(
                        damage.prepare_sized(outside, ppp, size, &textures, layer, true).is_none(),
                        "axis {axis}, scale {ppp}, synthetic tick {} ns",
                        u64::from(tick) * 8_333_333,
                    );
                }

                // Show precisely one physical row/column, then remove it:
                // the disappearance must repaint even without another wake.
                let visible = frame(-0.51, 121);
                assert!(!viewport_empty_mesh_scissor(&visible[1], ppp, [32, 16]));
                assert!(damage.prepare_sized(visible, ppp, size, &textures, layer, true).is_some());
                let tail = frame(-0.49, 122);
                assert!(viewport_empty_mesh_scissor(&tail[1], ppp, [32, 16]));
                assert!(damage.prepare_sized(tail.clone(), ppp, size, &textures, layer, true).is_some());
                assert!(damage.prepare_sized(tail.clone(), ppp, size, &textures, layer, true).is_none());

                // Same logical scene but updated configured size. The
                // cached old clipping proof cannot suppress the new buffer.
                let mut bigger = size;
                bigger[axis] += 1;
                assert!(!viewport_empty_mesh_scissor(&tail[1], ppp, bigger.map(|v| v as i32)));
                assert!(damage.prepare_sized(tail.clone(), ppp, bigger, &textures, layer, true).is_some());
                assert!(damage.prepare_sized(tail, ppp, bigger, &textures, layer, true).is_none());
            }
        }
    }

    #[test]
    fn w52_idle_reuses_visible_tail_after_oversized_native_overlay() {
        use crate::bigpicture::frame_pacer::{
            FramePacerState, NATIVE_120HZ_INTERVAL, RepaintPlan, RepaintReason,
        };

        let mut damage = Damage::default();
        let mut pacer = FramePacerState::new();
        let textures = TexturesDelta::default();
        let ppp = 1.5;
        let size = [32, 16];
        let label = Some("guide");
        let frame = |focused: bool, right: f32, overlay_edge: f32, tick: u32| {
            let mut scene = square();
            scene[0].clip_rect.max.x = right;
            let Primitive::Mesh(focus_ring) = &mut scene[0].primitive else {
                unreachable!()
            };
            focus_ring.vertices[0].color = if focused {
                Color32::WHITE
            } else {
                Color32::GRAY
            };

            let mut overlay = square().pop().unwrap();
            overlay.clip_rect.min.x = (size[0] as f32 + overlay_edge) / ppp;
            let Primitive::Mesh(mesh) = &mut overlay.primitive else {
                unreachable!()
            };
            mesh.indices.resize(600_000, 0);
            mesh.vertices[0].color = Color32::from_rgb(tick as u8, 64, 128);
            scene.push(overlay);
            scene
        };

        // Focus can change with no next-frame request. Held inputs still
        // repaint on each active step; only the visually unchanged idle
        // wakes after the focus/scroll/animation edges are elided.
        let wakes = [
            ("idle bootstrap", None, false, 8.0, -0.49, true),
            ("empty overlay churn", None, false, 8.0, 0.20, false),
            ("first focus pixels", None, true, 8.0, 0.20, true),
            ("stable focus", None, true, 8.0, 0.20, false),
            ("first animation pixel", Some(RepaintReason::ActiveAnimation), true, 8.0, -0.51, true),
            ("held scroll step", Some(RepaintReason::UserInput), true, 10.0, -0.51, true),
            ("held scroll step", Some(RepaintReason::UserInput), true, 12.0, -0.51, true),
            ("last overlay pixel clears", None, true, 14.0, -0.49, true),
            ("settled overlay", None, true, 14.0, -0.49, false),
            ("second settled wake", None, true, 14.0, 0.20, false),
        ];
        for (tick, (name, reason, focused, right, overlay_edge, submitted)) in
            wakes.into_iter().enumerate()
        {
            let tick = tick as u32;
            let elapsed = NATIVE_120HZ_INTERVAL * tick;
            let plan = pacer.plan_repaint_for(reason.as_slice(), elapsed.as_millis() as u64);
            let scene = damage.prepare_sized(
                frame(focused, right, overlay_edge, tick),
                ppp,
                size,
                &textures,
                label,
                plan == RepaintPlan::WaitForEvent,
            );
            assert_eq!(scene.is_some(), submitted, "{name} at {elapsed:?}");
            if let Some(scene) = scene {
                assert_eq!(scene.len(), 2, "painter still receives the full scene");
            }
            assert_eq!(
                damage.last.as_ref().map(|last| last.scene.len()),
                (overlay_edge > -0.5).then_some(1),
                "{name}: only keep a provable visible reference"
            );
        }
        assert_eq!((damage.committed_frames, damage.suppressed_frames), (6, 4));
    }

    #[test]
    fn w53_fractional_corner_focus_reversal_clears_old_edges_only_once() {
        let size = [32_u32, 16];
        let bounds = [32, 16];
        let widths = [size[0] as f32, size[1] as f32];
        let textures = TexturesDelta::default();
        let layer = Some("guide");
        for ppp in [1.25_f32, 1.42, 1.5] {
            let mut damage = Damage::default();
            // A corner contributes one physical pixel only when both of
            // its axes cross the native half-pixel scissor threshold.
            let frame = |reach: [[bool; 2]; 4], hidden_tint: u8| {
                reach.into_iter().enumerate().map(|(corner, [x, y])| {
                    let span = |positive: bool, reaches: bool, limit: f32| {
                        let near = if reaches { 0.625 } else { 0.375 };
                        if positive { [limit - near, limit + 1.25] }
                        else { [-1.25, near] }
                    };
                    let [x0, x1] = span(corner & 1 != 0, x, widths[0]);
                    let [y0, y1] = span(corner & 2 != 0, y, widths[1]);
                    let clip_rect = Rect::from_min_max(
                        Pos2::new(x0 / ppp, y0 / ppp),
                        Pos2::new(x1 / ppp, y1 / ppp),
                    );
                    let mut mesh = Mesh::default();
                    mesh.add_colored_rect(
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(32.0 / ppp, 16.0 / ppp)),
                        if x && y { Color32::WHITE }
                        else { Color32::from_rgb(hidden_tint, 20, 40) },
                    );
                    ClippedPrimitive { clip_rect, primitive: Primitive::Mesh(mesh) }
                }).collect::<Vec<_>>()
            };
            let absent = [[true, false], [false, true], [true, false], [false, true]];
            let diagonal_a = [[true, true], absent[1], absent[2], [true, true]];
            let diagonal_b = [absent[0], [true, true], [true, true], absent[3]];
            let pixels = [[0, 0, 1, 1], [31, 0, 32, 1], [0, 15, 1, 16], [31, 15, 32, 16]];
            for (reach, must_prepare) in [
                (absent, true), (absent, false), (diagonal_a, true), (diagonal_a, false),
                (diagonal_b, true), (diagonal_a, true), (absent, true), (absent, false),
            ] {
                let scene = frame(reach, (damage.committed_frames + damage.suppressed_frames) as u8);
                for (corner, item) in scene.iter().enumerate() {
                    if reach[corner].into_iter().all(|axis| axis) {
                        assert_eq!(viewport_raster_clip(item, ppp, bounds), Some(pixels[corner]));
                    } else {
                        assert!(viewport_empty_mesh_scissor(item, ppp, bounds));
                    }
                }
                // The EGL painter receives the complete draw and clears the
                // old buffer before painting. Reversal must not reuse the
                // prior attachment merely because its visible area matches.
                let prepared = damage.prepare_sized(scene, ppp, size, &textures, layer, true);
                assert_eq!(prepared.is_some(), must_prepare, "scale {ppp}, reach {reach:?}");
                if let Some(prepared) = prepared {
                    assert_eq!(prepared.len(), 4, "send the original scene, not a scissor subset");
                }
            }
            assert!(damage.prepare_sized(Vec::new(), ppp, size, &textures, layer, true).is_none());
            assert_eq!((damage.committed_frames, damage.suppressed_frames), (5, 4));
        }
    }


    #[test]
    fn w52_two_edge_regions_retire_their_last_pixels_in_one_wake() {
        let size = [96_u32, 64];
        let bounds = size.map(|v| v as i32);
        let textures = TexturesDelta::default();
        let label = Some("guide");

        for ppp in [1.0_f32, 1.25, 1.42, 1.5] {
            let mut damage = Damage::default();
            let frame = |left: [f32; 3], bottom: [f32; 2], tint| {
                [
                    ([f32::NEG_INFINITY, left[0], left[1], left[2]], Color32::WHITE),
                    ([bottom[0], bottom[1], f32::INFINITY, f32::INFINITY], Color32::from_rgb(tint, 64, 128)),
                ]
                .into_iter()
                .map(|([x0, y0, x1, y1], color)| {
                    let mut mesh = Mesh::default();
                    mesh.add_colored_rect(
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(96.0, 64.0)),
                        color,
                    );
                    ClippedPrimitive {
                        clip_rect: Rect::from_min_max(
                            Pos2::new(x0 / ppp, y0 / ppp),
                            Pos2::new(x1 / ppp, y1 / ppp),
                        ),
                        primitive: Primitive::Mesh(mesh),
                    }
                })
                .collect::<Vec<_>>()
            };

            // Each tick is an 8.333 ms synthetic wake, including the terminal
            // updates when no next animation frame is requested. A real
            // submit clears the old buffer and paints this whole new scene.
            let wakes = [
                ([4.12, 3.49, 12.0], [70.25, 62.49], [[0, 4, 3, 12], [70, 62, 96, 64]], true),
                ([6.13, 7.49, 13.1], [70.20, 63.51], [[0, 6, 7, 13], [70, 64, 96, 64]], true),
                ([6.20, 7.35, 13.2], [73.00, 64.01], [[0, 6, 7, 13], [73, 64, 96, 64]], false),
                ([6.20, 0.49, 13.2], [72.20, 63.49], [[0, 6, 0, 13], [72, 63, 96, 64]], true),
                ([7.20, 0.51, 13.2], [72.20, 63.49], [[0, 7, 1, 13], [72, 63, 96, 64]], true),
                // Both last physical edges vanish in this same terminal wake.
                ([6.20, 0.48, 13.2], [72.20, 63.51], [[0, 6, 0, 13], [72, 64, 96, 64]], true),
            ];
            for (tick, (left, bottom, clips, submit)) in wakes.into_iter().enumerate() {
                let scene = frame(left, bottom, tick as u8);
                for (item, clip) in scene.iter().zip(clips) {
                    assert_eq!(viewport_raster_clip(item, ppp, bounds), Some(clip));
                }
                let prepared = damage.prepare_sized(scene, ppp, size, &textures, label, true);
                assert_eq!(prepared.is_some(), submit, "scale {ppp}, tick {tick}");
                if let Some(scene) = prepared {
                    assert_eq!(scene.len(), 2, "send the original scene, not the comparison subset");
                }
            }
            // Both regions are now outside the physical scissor. Their
            // clipped geometry and color can churn without another clear/swap.
            for tick in 1..=120_u8 {
                let scene = frame([8.0, 0.49, 15.0], [70.0 + f32::from(tick % 4), 64.2], tick);
                assert!(damage.prepare_sized(scene, ppp, size, &textures, label, true).is_none());
            }
            assert!(damage.prepare_sized(Vec::new(), ppp, size, &textures, label, true).is_none());
            assert_eq!((damage.committed_frames, damage.suppressed_frames), (5, 122));
        }
    }

    #[test]
    fn m28w_native_notice_tail_and_focus_exit_have_one_timer_and_one_clear() {
        use crate::bigpicture::{focus::{Focus, Place}, odin::{
            native_notice_wait, paint_ingame_toasts_scoped, visible_notices,
        }, system::notif_rules::ToastCorner};
        use std::time::Duration;

        for (steam, text_scale_pct) in [(false, 100), (true, 100), (false, 150), (true, 150)] {
            let ctx = egui::Context::default();
            // A bundled synthetic font is sufficient for the two test labels.
            let mut fonts = egui::FontDefinitions::default();
            let faces = fonts.families[&egui::FontFamily::Proportional].clone();
            fonts.families.insert(ui::widgets::font_semibold(15.0).family, faces);
            ctx.set_fonts(fonts);
            let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 480.0));
            let row = Rect::from_min_size(egui::pos2(30.0, 60.0), egui::vec2(120.0, 48.0));
            let key = egui::Id::new("m28w-synthetic-row");
            let theme = ui::Theme::default();
            let mut focus = Focus::default();
            focus.current = Some(key);
            let notices = [crate::app::Toast::feedback_for_test("Saved", "Local fixture", 10.0)];
            let mut damage = Damage::default();
            let idle_cutoff = Duration::from_millis(40); // Drawer's production idle gate.
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut frame = |now, row_active| {
                let visible: Vec<_> = visible_notices(&notices, now, false).collect();
                let host_wait = native_notice_wait(&visible, steam, false, true);
                let blocked_wait = native_notice_wait(&visible, steam, false, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), ..Default::default()
                }, |ui| {
                    if row_active {
                        focus.begin(ui, None, false);
                        focus.item(ui, key, row, screen, Place::Page);
                    } else {
                        focus.pause_frame();
                    }
                    focus.paint_ring(ui, &theme, 1.0, 6.0, screen);
                    let _ = paint_ingame_toasts_scoped(ui, screen, &visible, &theme, true, 0.0,
                        ToastCorner::TopRight, None, None, steam, false, text_scale_pct);
                });
                let (prepared, egui_wait) = textures.with_frame(&mut out, |_, output| {
                    let egui_wait = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
                    let ppp = output.pixels_per_point;
                    let primitives = ctx.tessellate(output.shapes.clone(), ppp);
                    let prepared = damage
                        .prepare_sized(
                            primitives,
                            ppp,
                            [800, 480],
                            &output.textures_delta,
                            None,
                            egui_wait >= idle_cutoff,
                        )
                        .is_some();
                    (prepared, egui_wait)
                });
                (prepared, host_wait, blocked_wait, egui_wait)
            };

            // Warm the UI/font atlas, then leave the focused row while the toast stays.
            frame(8.0, true);
            frame(8.5, true);
            frame(9.0, false);
            frame(9.5, false);
            let (changed, slot_wait, blocked_wait, egui_wait) = frame(9.875, false);
            assert!(changed, "a genuinely different fade sample reaches the painter");
            assert!(slot_wait.is_some_and(|d| !d.is_zero() && d < idle_cutoff));
            assert_eq!(blocked_wait, Some(Duration::from_millis(125)));
            assert!(egui_wait >= idle_cutoff, "the card did not arm a second fast draw");

            // The next drawable callback is late. Clear the last real pixels once;
            // a missed sample does not buy another scheduled event or an extra buffer.
            let (clear, host, blocked, _) = frame(10.03125, false);
            assert!(clear);
            assert_eq!((host, blocked), (None, None));
            for now in [10.0625, 10.25, 18.0] {
                let (prepared, host, blocked, _) = frame(now, false);
                assert!(!prepared);
                assert_eq!((host, blocked), (None, None));
            }
            assert!(frame(18.125, true).0, "first returning focus pixels are not parked");
        }
    }

    #[test]
    fn m25l_two_notices_hud_shrink_and_late_final_clear_share_one_slot() {
        use crate::bigpicture::{frame_pacer::native_notice_phase_wait, steam_skin_overlay::toast_opacity};
        use std::time::Duration;

        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        let life = 5_000;
        let rect = |x: f32, w: f32, color| {
            let rect = Rect::from_min_size(Pos2::new(x, 0.0), egui::vec2(w, 8.0));
            let mut mesh = Mesh::default();
            mesh.add_colored_rect(rect, color);
            ClippedPrimitive { clip_rect: rect, primitive: Primitive::Mesh(mesh) }
        };

        // Two notices were born 4.750s apart. The older one's expiry is
        // also the younger one's entry endpoint while the HUD shrinks.
        // In-flight backpressure can coalesce either or both boundaries
        // into one later drawable frame; no old pixels should be restored.
        let frame = |age: u32, hud: f32| {
            let mut scene = Vec::new();
            let mut wake = None;
            if hud > 0.0 {
                scene.push(rect(0.0, hud, Color32::WHITE));
            }
            for (a, x) in [(Some(age), 8.0), (age.checked_sub(4_750), 13.0)] {
                let Some(a) = a else { continue; };
                if let Some(wait) = native_notice_phase_wait(a, life, false, false) {
                    let alpha = toast_opacity(a, life);
                    scene.push(rect(x, 4.0, Color32::WHITE.gamma_multiply(alpha)));
                    wake = Some(wake.map_or(wait, |old: Duration| old.min(wait)));
                }
            }
            (scene, wake)
        };
        let mut draw = |age, hud, expected: Option<usize>| {
            let (primitives, wake) = frame(age, hud);
            let prepared = damage.prepare_sized(primitives, 1.25, [32, 16], &textures, None, true);
            assert_eq!(prepared.as_ref().map(|s| s.len()), expected);
            wake
        };
        assert_eq!(draw(4_999, 12.0, Some(3)), Some(Duration::from_millis(1)));
        assert_eq!(draw(5_008, 3.0, Some(2)), Some(Duration::from_millis(4_342)));
        assert_eq!(draw(5_009, 3.0, None), Some(Duration::from_millis(4_341)));
        assert_eq!(draw(9_749, 0.0, Some(1)), Some(Duration::from_millis(1)));
        assert_eq!(draw(9_762, 0.0, Some(0)), None); // late final drawable slot
        for age in [9_763, 9_771, 9_784, 10_000, 69_762] {
            assert_eq!(draw(age, 0.0, None), None);
        }
        assert_eq!((damage.committed_frames, damage.suppressed_frames), (4, 6));
    }

    #[test]
    fn m24t_combined_drawers_hud_notice_configure_and_game_return() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        let old_size = [12, 8];
        let new_size = [10, 8];
        let clip = |[x0, y0, x1, y1]: [f32; 4]| {
            let rect = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1));
            let mut mesh = Mesh::default();
            mesh.add_colored_rect(rect, Color32::WHITE);
            ClippedPrimitive { clip_rect: rect, primitive: Primitive::Mesh(mesh) }
        };
        let left = || clip([0., 0., 6., 8.]);
        let right = || clip([9., 0., 12., 8.]);
        let large_hud = || clip([0., 5., 6., 8.]);
        let small_hud = || clip([0., 7., 2., 8.]);
        let notice = || clip([8., 0., 12., 2.]);

        assert!(damage.prepare_sized(vec![left(), large_hud(), notice()], 1., old_size,
            &textures, None, false).is_some());
        assert!(damage.prepare_sized(vec![right(), large_hud(), notice()], 1., old_size,
            &textures, None, false).is_some());
        assert!(damage.prepare_sized(vec![right(), large_hud(), notice()], 1., old_size,
            &textures, None, true).is_none());

        // The configure and HUD shrink occur on the same wake. The new
        // right-hand strip still includes its last visible physical column.
        let new = damage.prepare_sized(vec![right(), small_hud(), notice()], 1., new_size,
            &textures, None, true).unwrap();
        assert_eq!(viewport_raster_clip(&new[0], 1., [10, 8]), Some([9, 0, 10, 8]));
        assert_eq!(viewport_raster_clip(&new[1], 1., [10, 8]), Some([0, 7, 2, 8]));

        // Closing the drawer and expiring the toast must paint the entire
        // remaining scene, then the HUD expiry commits exactly one clear.
        let only_hud = damage.prepare_sized(vec![small_hud()], 1., new_size,
            &textures, None, true).unwrap();
        assert_eq!(only_hud.len(), 1);
        assert_eq!(viewport_raster_clip(&only_hud[0], 1., [10, 8]), Some([0, 7, 2, 8]));
        assert!(damage.prepare_sized(Vec::new(), 1., new_size, &textures, None, true).unwrap().is_empty());
        assert!(damage.prepare_sized(Vec::new(), 1., new_size, &textures, None, true).is_none());

        // A new layer cannot reuse the previous physical attachment after
        // game return, even if its first scene is identical and empty.
        damage.reset();
        assert!(damage.prepare_sized(Vec::new(), 1., new_size, &textures, None, true).is_some());
        assert!(damage.prepare_sized(Vec::new(), 1., new_size, &textures, None, true).is_none());
        assert_eq!((damage.committed_frames, damage.suppressed_frames), (6, 3));
    }

    #[test]
    fn w52_hud_large_small_off_on_retires_full_scene_and_scale() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        let size = [96, 64];
        let frame = |w, h| {
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(w, h));
            let mut mesh = Mesh::default();
            mesh.add_colored_rect(rect, Color32::WHITE);
            vec![ClippedPrimitive { clip_rect: rect, primitive: Primitive::Mesh(mesh) }]
        };
        assert!(damage.prepare_sized(frame(64., 48.), 1., size, &textures, None, true).is_some());
        assert!(damage.prepare_sized(frame(64., 48.), 1., size, &textures, None, true).is_none());
        let small = damage.prepare_sized(frame(16., 8.), 1.5, size, &textures, None, true).unwrap();
        assert_eq!(small.len(), 1);
        assert_eq!(viewport_raster_clip(&small[0], 1.5, [96, 64]), Some([0, 0, 24, 12]));
        let off = damage.prepare_sized(Vec::new(), 1.5, size, &textures, None, true).unwrap();
        assert!(off.is_empty());
        assert!(damage.prepare_sized(Vec::new(), 1.5, size, &textures, None, true).is_none());
        assert!(damage.prepare_sized(frame(64., 48.), 1., size, &textures, None, true).is_some());
        damage.reset();
        assert!(damage.prepare_sized(frame(64., 48.), 1., size, &textures, None, true).is_some());
    }

    #[test]
    fn w52_unbounded_and_finite_viewport_clips_compare_without_eliding_nan() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        let size = [32, 16];
        let finite = square();
        let mut unbounded = finite.clone();
        unbounded[0].clip_rect = Rect::EVERYTHING;
        assert_eq!(viewport_raster_clip(&unbounded[0], 1.0, [32, 16]), Some([0, 0, 32, 16]));
        assert!(damage.prepare_sized(finite, 1.0, size, &textures, None, true).is_some());
        assert!(damage.prepare_sized(unbounded.clone(), 1.0, size, &textures, None, true).is_none());

        unbounded[0].clip_rect.max.x = f32::NAN;
        assert!(viewport_raster_clip(&unbounded[0], 1.0, [32, 16]).is_none());
        for _ in 0..2 {
            assert!(damage.prepare_sized(unbounded.clone(), 1.0, size, &textures, None, true).is_some());
        }
    }

    #[test]
    fn w52_unrepresentable_framebuffer_never_supplies_an_idle_proof() {
        let mut damage = Damage::default();
        let textures = TexturesDelta::default();
        for size in [[0, 16], [32, 0], [u32::MAX, 16]] {
            assert!(damage.prepare_sized(square(), 1.0, size, &textures, None, true).is_some());
            assert!(damage.prepare_sized(square(), 1.0, size, &textures, None, true).is_some());
            assert!(damage.last.is_none());
        }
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
    fn w51_negative_scissor_churn_skips_idle_but_keeps_first_and_last_pixel() {
        let textures = TexturesDelta::default();
        for ppp in [1.0_f32, 1.25, 1.5] {
            for horizontal in [false, true] {
                let mut damage = Damage::default();
                let frame = |min: f32, edge: f32, color: u8| {
                    let mut scene = square();
                    // A partially visible clip slides to/along the origin, but
                    // all its negative minima clamp to the same physical zero.
                    if horizontal { scene[0].clip_rect.min.x = min; }
                    else { scene[0].clip_rect.min.y = min; }
                    let mut mask = square().pop().unwrap();
                    if horizontal {
                        mask.clip_rect.min.x = min;
                        mask.clip_rect.max.x = edge;
                    } else {
                        mask.clip_rect.min.y = min;
                        mask.clip_rect.max.y = edge;
                    }
                    let Primitive::Mesh(mesh) = &mut mask.primitive else { unreachable!() };
                    mesh.vertices[0].color = Color32::from_rgb(color, 64, 128);
                    scene.push(mask);
                    scene
                };
                let first = frame(-16.0, -1.0, 0);
                assert!(first[1].clip_rect.is_positive());
                assert!(empty_mesh_scissor(&first[1], ppp));
                assert!(damage.prepare(first, ppp, &textures, Some("guide"), true).is_some());
                // Synthetic 120Hz-equivalent idle wakes: neither the visible
                // lower-clamped edge nor the wholly outside mask has changed
                // raster coverage. No actual FPS/device measurement implied.
                for tick in 1..=120_u8 {
                    let f = frame(-16.0 - f32::from(tick % 4),
                                  -1.0 - f32::from(tick % 3), tick);
                    assert!(empty_mesh_scissor(&f[1], ppp));
                    assert!(damage.prepare(f, ppp, &textures, Some("guide"), true).is_none(),
                        "idle tick {} us", u64::from(tick) * 8_333);
                }
                assert_eq!((damage.committed_frames, damage.suppressed_frames), (1, 120));

                // The first physical pixel enters at the real rounded 0.5
                // boundary. Its terminal appearance must reach the worker.
                let visible = frame(-16.0, 0.51 / ppp, 121);
                assert!(!empty_mesh_scissor(&visible[1], ppp));
                assert!(damage.prepare(visible.clone(), ppp, &textures, Some("guide"), true).is_some());
                assert!(damage.prepare(visible.clone(), ppp, &textures, Some("guide"), true).is_none());
                // Active animation still submits even with identical pixels.
                assert!(damage.prepare(visible, ppp, &textures, Some("guide"), false).is_some());
                // Last pixel disappears: the existing buffer must be replaced.
                assert!(damage.prepare(frame(-16.0, 0.49 / ppp, 122), ppp, &textures, Some("guide"), true).is_some());
                assert!(damage.prepare(frame(-19.0, -2.0, 123), ppp, &textures, Some("guide"), true).is_none());

                // Worker rejection / Configure still force a genuine retry;
                // never treat callbacks as invisible merely from scissor.
                let (mut slot, mut dirty) = (false, false);
                damage.retry_rejected(&mut slot, &mut dirty);
                assert!(slot && dirty);
                assert!(damage.prepare(frame(-19.0, -2.0, 123), ppp, &textures, Some("guide"), true).is_some());
                let mut callback = frame(-19.0, -2.0, 123);
                callback[1].primitive = Primitive::Callback(egui::PaintCallback {
                    rect: callback[1].clip_rect, callback: Arc::new(()),
                });
                assert!(!empty_mesh_scissor(&callback[1], ppp));
                assert!(damage.prepare(callback.clone(), ppp, &textures, Some("guide"), true).is_some());
                assert!(damage.prepare(callback, ppp, &textures, Some("guide"), true).is_some());
                assert!(damage.last.is_none());
            }
        }
    }

    #[test]
    fn m48v_tessellated_orphan_vertices_cannot_spend_idle_layer_slot() {
        for ppp in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut renderer = crate::test_textures::FrameTextures::default();
            let mut damage = Damage::default();
            let size = [96, 64];
            let logical = egui::vec2(size[0] as f32 / ppp, size[1] as f32 / ppp);
            let screen = Rect::from_min_size(Pos2::ZERO, logical);
            let overlay_clip = Rect::from_min_max(
                Pos2::new(logical.x - 1.0 / ppp, logical.y - 1.0 / ppp), screen.max);
            let mut frame = |indexed: bool, tint: u8, idle: bool, add_overlay: bool| {
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                };
                raw.viewports.entry(raw.viewport_id).or_default().native_pixels_per_point = Some(ppp);
                let mut out = ctx.run_ui(raw, |ui| {
                    ui.painter().with_clip_rect(screen).rect_filled(
                        Rect::from_min_size(Pos2::ZERO, egui::vec2(16.0, 8.0)), 0.0, Color32::WHITE);
                    if add_overlay {
                        let mut mesh = Mesh::default();
                        mesh.add_colored_rect(overlay_clip, Color32::from_rgb(tint, 60, 120));
                        if !indexed { mesh.indices.clear(); }
                        ui.painter().with_clip_rect(overlay_clip).add(egui::Shape::mesh(mesh));
                    }
                });
                // Exercise actual epaint tessellation, not a hand-crafted
                // promise of what the renderer might receive.
                let scene = ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
                let mut result = None;
                renderer.with_frame(&mut out, |_, frame_out| {
                    assert_eq!(frame_out.pixels_per_point, ppp);
                    if add_overlay {
                        assert!(scene.iter().any(|item| matches!(&item.primitive,
                            Primitive::Mesh(mesh) if !mesh.vertices.is_empty()
                                && mesh.indices.is_empty() != indexed
                                && viewport_raster_clip(item, ppp, [96, 64]) == Some([95, 63, 96, 64]))),
                            "ppp={ppp} tint={tint} indexed={indexed}, requested clip={overlay_clip:?}, actual {:?}",
                            scene.iter().map(|item| (item.clip_rect, match &item.primitive {
                                Primitive::Mesh(mesh) => (mesh.vertices.len(), mesh.indices.len()),
                                _ => (0,0),
                            })).collect::<Vec<_>>());
                    }
                    result = Some(damage.prepare_sized(scene, ppp, size, &frame_out.textures_delta,
                        Some("guide"), idle));
                });
                result.unwrap()
            };

            assert!(frame(false, 1, true, true).is_some()); // first attachment/atlas
            assert!(frame(false, 2, true, true).is_none()); // no indices, positive clip
            assert!(frame(true, 3, true, true).is_some()); // first indexed pixel
            assert!(frame(true, 3, true, true).is_none());
            let terminal = frame(false, 4, true, true).unwrap(); // last pixel removed once
            assert!(terminal.iter().any(|item| matches!(&item.primitive,
                Primitive::Mesh(mesh) if mesh.indices.is_empty() && !mesh.vertices.is_empty())),
                "submission must still return the original complete scene");
            assert!(frame(false, 5, true, true).is_none());
            assert!(frame(false, 0, true, false).is_none());
            assert!(frame(false, 6, false, true).is_some()); // active frame not elided
        }
    }

    #[test]
    fn m48v_zero_index_safety_fallback_and_texture_delta() {
        let mut d = Damage::default();
        let mut scene = square();
        let Primitive::Mesh(mesh) = &mut scene[0].primitive else { unreachable!() };
        mesh.indices.clear();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = egui::FullOutput::default();
        upload_pixel(&mut output, TextureId::default(), Color32::WHITE);
        textures.with_frame(&mut output, |_, frame| {
            assert!(d.prepare(scene.clone(), 1.0, &frame.textures_delta, None, true).is_some());
        });
        let clean = TexturesDelta::default();
        assert!(d.prepare(Vec::new(), 1.0, &clean, None, true).is_none());
        output.textures_delta.free(TextureId::default());
        textures.with_frame(&mut output, |_, frame| {
            assert!(d.prepare(scene.clone(), 1.0, &frame.textures_delta, None, true).is_some());
        });
        assert!(d.prepare(Vec::new(), 1.0, &clean, None, true).is_none());

        // Unknown clip is not an authorized no-draw witness, even for
        // orphan vertices. External texture and callback behavior is unchanged.
        scene[0].clip_rect.max.x = f32::NAN;
        assert!(d.prepare(scene.clone(), 1.0, &clean, None, true).is_some());
        assert!(d.prepare(scene.clone(), 1.0, &clean, None, true).is_some());
        scene[0].clip_rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(32.,16.));
        let Primitive::Mesh(mesh) = &mut scene[0].primitive else { unreachable!() };
        mesh.texture_id = TextureId::User(7);
        assert!(d.prepare(scene.clone(), 1.0, &clean, None, true).is_some());
        assert!(d.prepare(Vec::new(), 1.0, &clean, None, true).is_some());
        scene[0].primitive = Primitive::Callback(egui::PaintCallback {
            rect: scene[0].clip_rect, callback: Arc::new(()),
        });
        assert!(d.prepare(scene.clone(), 1.0, &clean, None, true).is_some());
        assert!(d.prepare(scene, 1.0, &clean, None, true).is_some());
    }

    #[test]
    fn m49s_capped_drawer_terminal_and_first_resumed_frame_survive_damage() {
        use crate::bigpicture::{
            frame_pacer::{
                FramePacerState, NATIVE_120HZ_INTERVAL, RepaintReason,
                cap_fps_wait, enter_frame_cap_wait_at,
            },
            odin::NativeRepaintState,
        };
        use std::time::{Duration, Instant};

        let size = [96, 64];
        let bounds = [96, 64];
        let start = Instant::now();
        let cap = Duration::from_nanos(16_666_667);
        let cost = Duration::from_millis(4);
        let exact_wait = cap - cost;
        for ppp in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let root = egui::ViewportId::ROOT;
            let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(96.0 / ppp, 64.0 / ppp));
            let mut renderer = crate::test_textures::FrameTextures::default();
            let mut pacer = FramePacerState::new();
            let mut render = |damage: &mut Damage, elapsed: Duration, edge_px, animating| {
                let at = start + elapsed;
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), time: Some(elapsed.as_secs_f64()),
                    predicted_dt: NATIVE_120HZ_INTERVAL.as_secs_f32(), ..Default::default()
                };
                raw.viewports.entry(root).or_default().native_pixels_per_point = Some(ppp);
                let mut out = ctx.run_ui(raw, |ui| {
                    let painter = ui.painter().with_clip_rect(screen);
                    let bar = Rect::from_min_max(Pos2::ZERO, Pos2::new(16.0 / ppp, 8.0 / ppp));
                    painter.with_clip_rect(bar).rect_filled(bar, 0.0, Color32::WHITE);
                    let edge = Rect::from_min_max(
                        Pos2::new((96.0 - edge_px) / ppp, 16.0 / ppp),
                        Pos2::new(98.0 / ppp, 48.0 / ppp),
                    );
                    painter.with_clip_rect(edge).rect_filled(edge, 0.0, Color32::BLUE);

                    let _budget = enter_frame_cap_wait_at(Some(ui.ctx()), cap_fps_wait(true, None), at);
                    let reasons = if animating { &[RepaintReason::ActiveAnimation][..] } else { &[] };
                    let plan = pacer.plan_repaint_for(reasons, elapsed.as_millis() as u64);
                    plan.apply_root_backdrop_at(ui.ctx(), at + cost, false);
                });
                renderer.with_frame(&mut out, |_, out| {
                    assert_eq!(out.pixels_per_point, ppp);
                    let delay = out.viewport_output[&root].repaint_delay;
                    let scene = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                    assert!(scene.iter().any(|item| viewport_raster_clip(item, ppp, bounds)
                        == Some([0, 0, 16, 8])));
                    let on_edge = matches!(edge_px, 0.625_f32 | 12.0_f32);
                    let visible_edge = scene.iter().any(|item| {
                        viewport_raster_clip(item, ppp, bounds).is_some_and(|[x0, y0, x1, y1]|
                            y0 == 16 && y1 == 48 && x1 == 96 && x0 < x1)
                    });
                    assert_eq!(visible_edge, on_edge, "raster edge {edge_px}, DPR {ppp}");
                    let idle = delay >= Duration::from_millis(40);
                    let prepared = damage.prepare_sized(scene, ppp, size, &out.textures_delta, None, idle);
                    (prepared.is_some(), delay)
                })
            };
            let ms = Duration::from_millis;
            let mut damage = Damage::default();
            // Warm all egui bootstrap work before looking for pacing or attachment.
            for tick in 0..4 { render(&mut damage, ms(tick * 17), 0.375, false); }
            assert_eq!(render(&mut damage, ms(80), 0.375, false), (false, Duration::MAX));

            let mut timer = NativeRepaintState::default();
            timer.reset(true);
            timer.begin_frame();
            assert_eq!(render(&mut damage, ms(100), 0.625, true), (true, exact_wait));
            timer.finish_frame(start + ms(100) + cost, Some(exact_wait), false);
            assert!(timer.due(start + ms(100) + cap));
            assert_eq!(timer.wake_ticket(), None, "an in-flight frame cannot poll for Ready");

            // A late Ready skips intermediate samples; the first complete
            // opening pixels must still submit with no follow-up deadline.
            timer.slot = true;
            timer.begin_frame();
            assert_eq!(render(&mut damage, ms(500), 12.0, false), (true, Duration::MAX));
            timer.finish_frame(start + ms(500) + cost, None, false);
            timer.slot = true;
            assert_eq!(render(&mut damage, ms(520), 12.0, false), (false, Duration::MAX));
            assert_eq!(timer.wake_ticket(), None);

            timer.begin_frame();
            assert_eq!(render(&mut damage, ms(600), 0.625, true), (true, exact_wait));
            timer.finish_frame(start + ms(600) + cost, Some(exact_wait), false);
            let resumed_at = Duration::from_secs(93);
            assert!(timer.due(start + resumed_at));
            assert_eq!(timer.wake_ticket(), None, "suspend gap must not budget a burst");
            timer.slot = true;
            let old_ticket = timer.wake_ticket().expect("Ready returns the expired slot");
            assert!(timer.fire(old_ticket, start + resumed_at));
            assert!(!timer.fire(old_ticket, start + resumed_at));
            timer.begin_frame();
            assert_eq!(render(&mut damage, resumed_at, 0.375, false), (true, Duration::MAX),
                "first drawable frame must erase the last visible pixel after the gap");
            timer.finish_frame(start + resumed_at + cost, None, false);
            let (mut slot, mut dirty) = (false, false);
            damage.retry_rejected(&mut slot, &mut dirty);
            assert!(slot && dirty);
            assert_eq!(render(&mut damage, resumed_at + ms(17), 0.375, false), (true, Duration::MAX));
            assert_eq!(render(&mut damage, resumed_at + ms(34), 0.375, false), (false, Duration::MAX));
            assert_eq!(timer.wake_ticket(), None);
            assert!(!timer.due(start + resumed_at + ms(34)));

            // Close and reopen a private presentation whose remaining scene
            // is pixel-identical. The pooled egui atlas does not preserve
            // the old native attachment or its wake ticket.
            timer.reset(false);
            damage.reset();
            timer.reset(true);
            timer.slot = true;
            assert!(!timer.fire(old_ticket, start + resumed_at + ms(51)));
            assert_eq!(render(&mut damage, resumed_at + ms(51), 0.375, false), (true, Duration::MAX));
            for tick in 4..=7 {
                assert_eq!(render(&mut damage, resumed_at + ms(tick * 17), 0.375, false),
                    (false, Duration::MAX), "unchanged idle must not request another callback");
            }
        }
    }

    #[test]
    fn m52t_real_texture_update_clip_dpr_and_transparent_exit_only_submit_actual_changes() {
        let ctx=egui::Context::default();
        let mut renderer=crate::test_textures::FrameTextures::default();
        let mut damage=Damage::default();
        let size=[96,64];
        let mut texture=ctx.load_texture("synthetic-anim-pixel",
            egui::ColorImage::filled([2,2],Color32::RED),egui::TextureOptions::NEAREST);
        let id=texture.id();
        let mut tick=0u32;
        let mut render=|damage:&mut Damage,renderer:&mut crate::test_textures::FrameTextures,
            ppp:f32,edge_px:f32,overlay:Option<Color32>,idle:bool,expected_pixel:Option<Color32>| {
            tick+=1;
            let screen=Rect::from_min_max(Pos2::ZERO,Pos2::new(96./ppp,64./ppp));
            let clip=Rect::from_min_max(Pos2::new((96.-edge_px)/ppp,16./ppp),screen.max);
            let image=Rect::from_min_max(Pos2::new(80./ppp,16./ppp),Pos2::new(98./ppp,64./ppp));
            let mut raw=egui::RawInput{screen_rect:Some(screen),time:Some(f64::from(tick)/120.),
                predicted_dt:1./120.,..Default::default()};
            raw.viewports.entry(raw.viewport_id).or_default().native_pixels_per_point=Some(ppp);
            let mut out=ctx.run_ui(raw,|ui|{
                ui.painter().with_clip_rect(screen).rect_filled(
                    Rect::from_min_size(Pos2::ZERO,egui::vec2(18./ppp,9./ppp)),0.,Color32::WHITE);
                if let Some(color)=overlay{
                    // Real epaint textured outgoing mesh, which a near-zero
                    // QAM gamma-multiplied fade can quantize to all zero.
                    let mut mesh=Mesh::with_texture(id);
                    mesh.add_rect_with_uv(image,Rect::from_min_max(Pos2::ZERO,Pos2::new(1.,1.)),color);
                    ui.painter().with_clip_rect(clip).add(egui::Shape::mesh(mesh));
                }
            });
            let scene=ctx.tessellate(std::mem::take(&mut out.shapes),out.pixels_per_point);
            let (submitted,set_count,free_count)=renderer.with_frame(&mut out,|resident,out|{
                assert_eq!(out.pixels_per_point,ppp);
                let actual=scene.iter().find(|p|matches!(&p.primitive,Primitive::Mesh(mesh) if mesh.texture_id==id));
                if let Some(color)=overlay {
                    let actual=actual.expect("actual painter and tessellator retained the textured quad");
                    let Primitive::Mesh(mesh)=&actual.primitive else{unreachable!()};
                    assert_eq!(mesh.indices.len(),6);
                    assert_eq!(mesh.vertices.len(),4);
                    assert!(mesh.vertices.iter().all(|v|v.color==color));
                    assert_eq!(viewport_raster_clip(actual,ppp,[96,64]),
                        Some([(96.-edge_px).round().clamp(0.,96.) as i32,16,96,64]));
                }else{assert!(actual.is_none());}
                if let Some(pixel)=expected_pixel{
                    assert_eq!(resident.image(id).unwrap().pixels.as_slice(),&[pixel;4]);
                }
                let set_count=out.textures_delta.set.iter().filter(|(key,_)|**key==id).count();
                let free_count=out.textures_delta.free.iter().filter(|key|**key==id).count();
                let prepared=damage.prepare_sized(scene,ppp,size,&out.textures_delta,Some("guide"),idle);
                if let Some(scene)=prepared.as_ref() {
                    assert_eq!(scene.iter().any(|p|matches!(&p.primitive,Primitive::Mesh(mesh) if mesh.texture_id==id)),
                        overlay.is_some(),"the original full scene still reaches the painter");
                }
                (prepared.is_some(),set_count,free_count)
            });
            (submitted,set_count,free_count)
        };
        // Real image upload and steady idle, then a same-ID same-size actual
        // image change with an otherwise byte-identical mesh.
        assert_eq!(render(&mut damage,&mut renderer,1.5,8.,Some(Color32::WHITE),true,Some(Color32::RED)),(true,1,0));
        for _ in 0..3{render(&mut damage,&mut renderer,1.5,8.,Some(Color32::WHITE),true,Some(Color32::RED));}
        assert_eq!(render(&mut damage,&mut renderer,1.5,8.,Some(Color32::WHITE),true,Some(Color32::RED)),(false,0,0));
        texture.set(egui::ColorImage::filled([2,2],Color32::BLUE),egui::TextureOptions::NEAREST);
        assert_eq!(texture.id(),id);
        assert_eq!(render(&mut damage,&mut renderer,1.5,8.,Some(Color32::WHITE),true,Some(Color32::BLUE)),(true,1,0));
        assert_eq!(render(&mut damage,&mut renderer,1.5,8.,Some(Color32::WHITE),true,Some(Color32::BLUE)),(false,0,0));
        // First and last raster column change at the actual rounded edge.
        assert!(render(&mut damage,&mut renderer,1.5,0.51,Some(Color32::WHITE),true,Some(Color32::BLUE)).0);
        assert!(render(&mut damage,&mut renderer,1.5,0.49,Some(Color32::WHITE),true,Some(Color32::BLUE)).0);
        assert!(!render(&mut damage,&mut renderer,1.5,0.40,Some(Color32::WHITE),true,Some(Color32::BLUE)).0);
        assert!(render(&mut damage,&mut renderer,1.5,8.,Some(Color32::WHITE.gamma_multiply(0.2)),false,Some(Color32::BLUE)).0);
        let transparent=Color32::WHITE.gamma_multiply(0.00001);
        assert_eq!(transparent,Color32::TRANSPARENT);
        // Last colored pixel is erased by exactly one original scene submission.
        assert!(render(&mut damage,&mut renderer,1.5,8.,Some(transparent),true,Some(Color32::BLUE)).0);
        let before=(damage.committed_frames,damage.suppressed_frames);
        let began=std::time::Instant::now();
        for n in 0..120 {
            // Distinct physical clips but no possible fragment contribution.
            // Do not interpret this logical 120Hz sequence as device FPS.
            assert!(!render(&mut damage,&mut renderer,1.5,4.+(n%9) as f32,Some(transparent),true,Some(Color32::BLUE)).0);
        }
        let elapsed=began.elapsed();
        assert_eq!((damage.committed_frames,damage.suppressed_frames),(before.0,before.1+120));
        eprintln!("120 synthetic idle CPU context/tessellation/texture/damage ticks: {elapsed:?}; zero additional submissions");
        assert!(render(&mut damage,&mut renderer,1.25,8.,Some(transparent),true,Some(Color32::BLUE)).0,
            "DPR is not an idle duplicate");
        assert!(!render(&mut damage,&mut renderer,1.25,7.,Some(transparent),true,Some(Color32::BLUE)).0);
        assert!(render(&mut damage,&mut renderer,1.25,7.,Some(transparent),false,Some(Color32::BLUE)).0,
            "active frames still submit");
        // Additive tint has alpha zero but nonzero RGB: must never be treated
        // as fully transparent. Real mesh with no texture change still draws.
        let additive=Color32::from_rgba_premultiplied(32,0,0,0);
        assert_ne!(additive,Color32::TRANSPARENT);
        assert!(render(&mut damage,&mut renderer,1.25,7.,Some(additive),true,Some(Color32::BLUE)).0);
        assert!(render(&mut damage,&mut renderer,1.25,6.,Some(additive),true,Some(Color32::BLUE)).0);
        assert!(render(&mut damage,&mut renderer,1.25,6.,Some(transparent),true,Some(Color32::BLUE)).0);
        drop(texture);
        assert_eq!(render(&mut damage,&mut renderer,1.25,4.,None,true,Some(Color32::BLUE)),(true,0,1));
        assert!(renderer.image(id).is_none());
        assert_eq!(render(&mut damage,&mut renderer,1.25,4.,None,true,None),(false,0,0));
    }
    #[test]
    fn m52t_zero_quad_proof_rejects_additive_bad_uv_external_and_non_quad_candidates(){
        let clean=TexturesDelta::default();
        let ppp=1.5;
        let base=square();
        let mut zero=Mesh::with_texture(TextureId::Managed(7));
        let rect=Rect::from_min_max(Pos2::new(1.,1.),Pos2::new(9.,9.));
        zero.add_rect_with_uv(rect,Rect::from_min_max(Pos2::ZERO,Pos2::new(1.,1.)),Color32::TRANSPARENT);
        for fault in ["additive","partially-alpha","external","nonfinite-position","nonfinite-uv","out-of-range-uv","bad-index","wrong-size"]{
            let mut mesh=zero.clone();
            match fault{
                "additive"=>mesh.vertices[0].color=Color32::from_rgba_premultiplied(10,0,0,0),
                "partially-alpha"=>mesh.vertices[1].color=Color32::from_rgba_premultiplied(0,0,0,1),
                "external"=>mesh.texture_id=TextureId::User(7),
                "nonfinite-position"=>mesh.vertices[0].pos.x=f32::NAN,
                "nonfinite-uv"=>mesh.vertices[0].uv.y=f32::INFINITY,
                "out-of-range-uv"=>mesh.vertices[1].uv.x=1.1,
                "bad-index"=>mesh.indices[2]=4,
                "wrong-size"=>mesh.vertices.push(mesh.vertices[0]),
                _=>unreachable!(),
            }
            let mut damage=Damage::default();
            assert!(damage.prepare(base.clone(),ppp,&clean,None,true).is_some());
            let mut altered=base.clone();
            altered.push(ClippedPrimitive{clip_rect:rect,primitive:Primitive::Mesh(mesh)});
            assert!(damage.prepare(altered,ppp,&clean,None,true).is_some(),
                "{fault}: no invisible-equivalence proof");
        }
        let mut damage=Damage::default();
        assert!(damage.prepare(base.clone(),ppp,&clean,None,true).is_some());
        let mut callback=base.clone();
        callback.push(ClippedPrimitive{clip_rect:rect,primitive:Primitive::Callback(egui::PaintCallback{
            rect,callback:Arc::new(()),
        })});
        assert!(damage.prepare(callback.clone(),ppp,&clean,None,true).is_some());
        assert!(damage.prepare(callback,ppp,&clean,None,true).is_some());
        assert!(damage.last.is_none());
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

    #[test]
    fn m56k_resize_and_translucent_removal_keep_ordered_overlap_and_idle() {
        fn tile(id: u64, rect: Rect, tint: Color32) -> ClippedPrimitive {
            let mut mesh = Mesh::with_texture(TextureId::Managed(id));
            mesh.add_rect_with_uv(
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)),
                tint,
            );
            ClippedPrimitive { clip_rect: rect, primitive: Primitive::Mesh(mesh) }
        }
        fn ids(scene: &[ClippedPrimitive]) -> Vec<TextureId> {
            scene.iter().map(|p| match &p.primitive {
                Primitive::Mesh(m) => m.texture_id,
                _ => panic!("fixture is all meshes"),
            }).collect()
        }

        // Distinct translucent pieces overlap; their ordering matters even
        // with identical extents. The tail lies outside the old viewport.
        let root = square().remove(0);
        let overlap = Rect::from_min_max(Pos2::new(10., 8.), Pos2::new(40., 42.));
        let back = tile(7, overlap, Color32::from_rgba_premultiplied(30, 0, 0, 90));
        let front = tile(8, overlap, Color32::from_rgba_premultiplied(0, 30, 0, 90));
        let popup = tile(
            9,
            Rect::from_min_max(Pos2::new(25., 12.), Pos2::new(60., 46.)),
            Color32::from_rgba_premultiplied(0, 0, 30, 90),
        );
        let tail = tile(
            10,
            Rect::from_min_max(Pos2::new(80., 14.), Pos2::new(88., 34.)),
            Color32::WHITE,
        );
        let ppp = 1.25;
        let old_size = [96, 64];
        let new_size = [120, 80];
        let clean = TexturesDelta::default();
        let mut d = Damage::default();
        assert!(viewport_empty_mesh_scissor(&tail, ppp, [96, 64]));
        assert!(!viewport_empty_mesh_scissor(&tail, ppp, [120, 80]));
        let old = vec![root.clone(), back.clone(), front.clone(), popup.clone(), tail.clone()];
        let draw = |d: &mut Damage, scene: &[ClippedPrimitive], size, idle| {
            d.prepare_sized(scene.to_vec(), ppp, size, &clean, Some("guide"), idle)
        };

        assert_eq!(ids(&draw(&mut d, &old, old_size, true).unwrap()), ids(&old));
        for _ in 0..120 {
            assert!(draw(&mut d, &old, old_size, true).is_none());
        }
        assert_eq!(ids(&draw(&mut d, &old, old_size, false).unwrap()), ids(&old));
        assert!(draw(&mut d, &old, old_size, true).is_none());

        let reversed = vec![root.clone(), front.clone(), back.clone(), popup, tail.clone()];
        assert_eq!(ids(&draw(&mut d, &reversed, old_size, true).unwrap()), ids(&reversed),
            "overlapping translucent meshes cannot be compared as an unordered set");

        // One frame both retires the popup and enlarges the viewport. The
        // retained overlap and newly visible tail must be present in the
        // returned *full* painter scene; partial submission is not this API.
        let resized = vec![root, front, back, tail];
        let submitted = draw(&mut d, &resized, new_size, true)
            .expect("same-frame resize and removal require a full fallback");
        assert_eq!(ids(&submitted), ids(&resized));
        assert!(!ids(&submitted).contains(&TextureId::Managed(9)));
        assert_eq!(d.last.as_ref().unwrap().bounds, [120, 80]);

        // Configure alone invalidates even a byte-identical next scene.
        // New dimensions deliberately leave every surviving clip unchanged.
        let larger = [128, 88];
        assert_eq!(ids(&draw(&mut d, &resized, larger, true).unwrap()), ids(&resized));
        let counts = (d.committed_frames, d.suppressed_frames);
        assert_eq!(counts, (5, 121));
        for _ in 0..120 {
            assert!(draw(&mut d, &resized, larger, true).is_none());
        }
        assert_eq!((d.committed_frames, d.suppressed_frames), (5, 241));
    }
}
