//! Renderer-side texture lifetime for headless egui tests, one cache per Context.
//!
//! Real uploads are applied in the order emitted by epaint. Shape-only tests
//! use finish; visual/upload assertions use with_frame before frees are applied.
//! Never discard a FullOutput with a pending TexturesDelta (epaint asserts on Drop).

use egui::{ColorImage, FullOutput, ImageData, TextureId, TextureOptions};
use std::{collections::HashMap, mem, sync::Arc};

struct ResidentTexture {
    image: Arc<ColorImage>,
    options: TextureOptions,
}

/// The textures that would be resident in one test renderer. Do not share a
/// cache between distinct egui contexts; their managed texture ids may collide.
#[derive(Default)]
pub(crate) struct FrameTextures {
    resident: HashMap<TextureId, ResidentTexture>,
}

/// Test-only cache stored in the current Context's temporary, type-keyed data.
/// The private newtype avoids collisions with other helpers storing a mutex
/// at the same Id. Context clones share the entry, distinct contexts do not.
#[derive(Clone, Default)]
struct ContextFrameTextures(Arc<std::sync::Mutex<FrameTextures>>);

fn context_texture_cache_id() -> egui::Id {
    egui::Id::unique("aurora::test_textures::context_frame_textures")
}

fn context_frame_textures(ctx: &egui::Context) -> ContextFrameTextures {
    // Only clone the handle while holding egui's data lock. Never validate
    // deltas or acquire the cache lock inside data_mut (nested locks).
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<ContextFrameTextures>(context_texture_cache_id())
            .clone()
    })
}

/// Consume real texture deltas for a shape/input-only test frame. All frames
/// of one Context (including clones and sizing passes) must use this same
/// consumer. Pixel/texture assertions should instead use one explicit
/// FrameTextures with with_frame throughout that Context's lifetime.
pub(crate) fn finish_frame(ctx: &egui::Context, output: &mut FullOutput) {
    let cache = context_frame_textures(ctx);
    let mut textures = cache
        .0
        .lock()
        // An invalid batch propagates its original panic after FrameGuard
        // rejects and drains it. A subsequent frame may use the intact cache.
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    textures.finish(output);
}

/// Inspect the widget registered by the last completed pass of this viewport.
/// Call after run_ui and texture consumption, before starting another frame.
/// At end_pass egui swaps the pass buffers. Its read_response may still find
/// the older buffer first for a reused id, even if this pass removed the row.
/// For a widget in a pass still being drawn, capture this_pass inside run_ui.
pub(crate) fn last_pass_widget(ctx: &egui::Context, id: egui::Id) -> Option<egui::WidgetRect> {
    ctx.viewport(|v| v.prev_pass.widgets.get(id).copied())
}

/// Read a detached snapshot of an already resident image for assertions after
/// finish_frame. This never initializes another cache or exposes its mutex.
/// The egui data lock is released before the cache lock is acquired.
pub(crate) fn context_resident_image(ctx: &egui::Context, id: TextureId) -> Option<ColorImage> {
    let cache = ctx.data(|data| data.get_temp::<ContextFrameTextures>(context_texture_cache_id()))?;
    let textures = cache
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    textures.image(id).cloned()
}

impl FrameTextures {
    /// Apply all real image updates, then retire any textures freed this frame.
    /// The output's nontexture fields remain available for later assertions.
    pub(crate) fn finish(&mut self, output: &mut FullOutput) {
        self.with_frame(output, |_, _| ());
    }

    /// Observe the real post-upload, pre-free frame, including textures first
    /// uploaded or freed in this very frame. The original texture delta is
    /// available for upload assertions inside the callback; it is consumed
    /// before this returns, along with any scheduled frees. A callback panic
    /// is preserved and frees still retire, without epaint's Drop assertion.
    ///
    /// Borrow the output (or clone only shapes) for tessellation; cloning the
    /// entire nonempty TexturesDelta would create another unconsumed command list.
    pub(crate) fn with_frame<R>(
        &mut self,
        output: &mut FullOutput,
        inspect: impl FnOnce(&Self, &FullOutput) -> R,
    ) -> R {
        // Install the cleanup guard BEFORE validation or any caller code can
        // panic. Both epaint containers will be moved out on every exit.
        let mut frame = FrameGuard {
            textures: self,
            output,
            applied: false,
        };
        frame.validate();
        frame.apply();
        frame.applied = true;
        inspect(&*frame.textures, &*frame.output)
    }

    /// The exact resident RGBA image (including source_size), not a placeholder
    /// or sample-dependent substitute. Inside with_frame, frees have not run.
    pub(crate) fn image(&self, id: TextureId) -> Option<&ColorImage> {
        self.resident.get(&id).map(|texture| texture.image.as_ref())
    }

    /// Options follow the last actual ImageDelta, including a partial update.
    pub(crate) fn options(&self, id: TextureId) -> Option<TextureOptions> {
        self.resident.get(&id).map(|texture| texture.options)
    }
}

struct FrameGuard<'a> {
    textures: &'a mut FrameTextures,
    output: &'a mut FullOutput,
    applied: bool,
}

impl FrameGuard<'_> {
    /// Validate the whole batch first without modifying the resident images.
    /// Per-id deltas form an ordered list; a whole replacement changes the
    /// size against which every later patch must be checked.
    fn validate(&self) {
        for (&id, deltas) in &self.output.textures_delta.set {
            let mut size = self.textures.image(id).map(|image| image.size);
            for delta in deltas {
                let ImageData::Color(image) = &delta.image;
                let [w, h] = image.size;
                let area = w
                    .checked_mul(h)
                    .unwrap_or_else(|| panic!("texture {id:?}: image size overflow ({w} x {h})"));
                assert!(
                    w > 0 && h > 0,
                    "texture {id:?}: empty image size ({w} x {h})"
                );
                assert!(
                    area.checked_mul(mem::size_of::<egui::Color32>())
                        .is_some_and(|bytes| bytes <= isize::MAX as usize),
                    "texture {id:?}: image byte size overflow"
                );
                assert_eq!(
                    area,
                    image.pixels.len(),
                    "texture {id:?}: image size does not match pixel count"
                );

                if let Some([x, y]) = delta.pos {
                    let [dst_w, dst_h] = size.unwrap_or_else(|| {
                        panic!("texture {id:?}: partial update before full upload")
                    });
                    let right = x
                        .checked_add(w)
                        .unwrap_or_else(|| panic!("texture {id:?}: partial x offset overflow"));
                    let bottom = y
                        .checked_add(h)
                        .unwrap_or_else(|| panic!("texture {id:?}: partial y offset overflow"));
                    assert!(
                        right <= dst_w && bottom <= dst_h,
                        "texture {id:?}: partial update outside resident image: [{x}, {y}] + [{w}, {h}] exceeds [{dst_w}, {dst_h}]"
                    );
                } else {
                    size = Some(image.size);
                }
            }
        }
    }

    fn apply(&mut self) {
        for (&id, deltas) in &self.output.textures_delta.set {
            // The vendored TexturesDelta uses a HashMap of SmallVecs; order
            // between different IDs is immaterial, but order within one ID
            // is exactly the native painter's upload order.
            for delta in deltas {
                let ImageData::Color(image) = &delta.image;
                if let Some([x, y]) = delta.pos {
                    let target = self
                        .textures
                        .resident
                        .get_mut(&id)
                        .expect("validated texture missing from resident cache");
                    // Whole images retain the original Arc without copying
                    // a font atlas. Across frames, an unshared Arc patches
                    // in place; shared snapshots use normal copy-on-write.
                    let dst = Arc::make_mut(&mut target.image);
                    let [w, h] = image.size;
                    let stride = dst.size[0];
                    for row in 0..h {
                        // validate() checked image area and the entire region.
                        let src_offset = row * w;
                        let dst_offset = (y + row) * stride + x;
                        dst.pixels[dst_offset..dst_offset + w]
                            .copy_from_slice(&image.pixels[src_offset..src_offset + w]);
                    }
                    target.options = delta.options;
                } else {
                    self.textures.resident.insert(
                        id,
                        ResidentTexture {
                            image: Arc::clone(image),
                            options: delta.options,
                        },
                    );
                }
            }
        }
    }
}

impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        // A valid batch has actually uploaded all sets; a validation failure
        // rejects the whole batch (no resident mutation). Detach both owned
        // containers before dropping anything, because epaint's own Drop
        // rejects a nonempty TexturesDelta even during an existing panic.
        // Do not call TexturesDelta::clear or assert in this unwind path.
        let _sets = mem::take(&mut self.output.textures_delta.set);
        let frees = mem::take(&mut self.output.textures_delta.free);
        if self.applied {
            // Exactly as the native free_texture: a free for an unresident
            // texture is harmless. TexturesDelta::append can cancel an upload
            // from an earlier pass when a newer pass frees its id.
            for id in frees {
                self.textures.resident.remove(&id);
            }
        }
        // If validation rejected the frame, its frees are rejected too.
        // The diagnostic panic is never caught, replaced, or suppressed.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{ImageDelta, Primitive};
    use egui::{Color32, Context, RawInput, Rect, Vec2, pos2, vec2};
    use std::panic::{AssertUnwindSafe, catch_unwind};

    fn color(size: [usize; 2], value: Color32) -> ColorImage {
        ColorImage::filled(size, value)
    }

    fn raw_input() -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(400., 240.))),
            ..Default::default()
        }
    }

    #[test]
    fn last_pass_widget_tracks_reused_ids_and_drops_missing_rows_immediately() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let id = egui::Id::unique("last-pass-action");
        let mut paint = |row: Option<(f32, bool)>| {
            let mut output = ctx.run_ui(raw_input(), |ui| {
                if let Some((height, enabled)) = row {
                    if !enabled {
                        ui.disable();
                    }
                    let rect = Rect::from_min_size(pos2(16., 16.), vec2(120., height));
                    let _ = ui.interact(rect, id, egui::Sense::click());
                }
            });
            textures.finish(&mut output);
            last_pass_widget(&ctx, id).map(|w| (w.rect.height(), w.interact_rect.height(), w.enabled))
        };

        assert_eq!(paint(Some((96., false))), Some((96., 96., false)));
        assert_eq!(paint(Some((44., true))), Some((44., 44., true)));
        assert_eq!(paint(None), None);
        assert_eq!(paint(Some((72., true))), Some((72., 72., true)));
        assert_eq!(paint(Some((36., false))), Some((36., 36., false)));
    }

    fn paint_generated(ui: &mut egui::Ui, id: TextureId) {
        ui.label("Frame texture atlas");
        let (rect, _) = ui.allocate_exact_size(vec2(32., 24.), egui::Sense::hover());
        ui.painter().image(
            id,
            rect,
            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
            Color32::WHITE,
        );
    }

    #[test]
    fn m28lm_real_run_ui_atlas_generated_image_and_free() {
        let ctx = Context::default();
        let mut cache = FrameTextures::default();
        let mut expected = ColorImage::new(
            [3, 2],
            vec![
                Color32::RED,
                Color32::GREEN,
                Color32::BLUE,
                Color32::WHITE,
                Color32::BLACK,
                Color32::YELLOW,
            ],
        );
        let mut handle =
            ctx.load_texture("m28lm generated", expected.clone(), TextureOptions::NEAREST);
        let id = handle.id();
        let atlas_id = TextureId::default();
        let mut first = ctx.run_ui(raw_input(), |ui| paint_generated(ui, id));
        let outcome = cache.with_frame(&mut first, |frame, output| {
            assert_ne!(id, atlas_id);
            assert!(output.textures_delta.set.contains_key(&id));
            assert!(output.textures_delta.set.contains_key(&atlas_id));
            assert_eq!(frame.image(id), Some(&expected));
            assert_eq!(frame.options(id), Some(TextureOptions::NEAREST));
            let atlas = frame.image(atlas_id).expect("real font atlas");
            assert!(atlas.size.iter().all(|&n| n > 0));
            assert_eq!(atlas.pixels.len(), atlas.size[0] * atlas.size[1]);
            let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
            let ids: Vec<_> = meshes
                .into_iter()
                .filter_map(|p| match p.primitive {
                    Primitive::Mesh(mesh) => Some(mesh.texture_id),
                    Primitive::Callback(_) => None,
                })
                .collect();
            assert!(ids.contains(&atlas_id), "font text produced no atlas mesh");
            assert!(ids.contains(&id), "generated image produced no mesh");
            assert!(
                ids.into_iter().all(|id| frame.image(id).is_some()),
                "unresident mesh"
            );
            17
        });
        assert_eq!(outcome, 17);
        assert!(first.textures_delta.is_empty());
        assert!(!first.shapes.is_empty());

        // Two overlapping actual TextureHandle patches must be applied in
        // emission order, without replacing the full image or its source size.
        handle.set_partial(
            [1, 0],
            color([2, 1], Color32::BLACK),
            TextureOptions::LINEAR,
        );
        handle.set_partial(
            [2, 0],
            color([1, 2], Color32::WHITE),
            TextureOptions::NEAREST_REPEAT,
        );
        expected.pixels[1] = Color32::BLACK;
        expected.pixels[2] = Color32::WHITE;
        expected.pixels[5] = Color32::WHITE;
        let mut patched = ctx.run_ui(raw_input(), |ui| paint_generated(ui, id));
        cache.with_frame(&mut patched, |frame, output| {
            let updates = &output.textures_delta.set[&id];
            assert_eq!(updates.len(), 2);
            assert_eq!(updates[0].pos, Some([1, 0]));
            assert_eq!(updates[1].pos, Some([2, 0]));
            assert_eq!(frame.image(id), Some(&expected));
            assert_eq!(frame.options(id), Some(TextureOptions::NEAREST_REPEAT));
        });
        assert!(patched.textures_delta.is_empty());
        drop(handle);
        let mut release = ctx.run_ui(raw_input(), |_| {});
        cache.with_frame(&mut release, |frame, output| {
            assert!(output.textures_delta.free.contains(&id));
            assert_eq!(frame.image(id), Some(&expected));
        });
        assert!(release.textures_delta.is_empty());
        assert!(cache.image(id).is_none());
        let mut empty = ctx.run_ui(raw_input(), |_| {});
        cache.finish(&mut empty);
        assert!(empty.textures_delta.is_empty());
        assert!(cache.image(id).is_none());
    }

    #[test]
    fn m28lm_full_replacement_order_options_and_same_frame_free() {
        let mut cache = FrameTextures::default();
        let id = TextureId::Managed(73);
        let other = TextureId::User(91);
        let mut out = FullOutput::default();
        let mut original = color([4, 3], Color32::BLUE);
        original.source_size = Vec2::new(40., 30.);
        out.textures_delta.push(
            id,
            ImageDelta::full(original.clone(), TextureOptions::NEAREST),
        );
        out.textures_delta.push(
            other,
            ImageDelta::full(color([1, 1], Color32::GRAY), TextureOptions::LINEAR),
        );
        cache.finish(&mut out);
        assert_eq!(cache.image(id), Some(&original));

        let mut out = FullOutput::default();
        out.textures_delta.push(
            id,
            ImageDelta::partial([2, 2], color([1, 1], Color32::RED), TextureOptions::LINEAR),
        );
        // This whole replacement supersedes the preceding deltas in
        // TexturesDelta::push itself; later partials apply to its new size.
        let mut replacement = color([2, 2], Color32::GREEN);
        replacement.source_size = Vec2::new(5., 7.);
        out.textures_delta.push(
            id,
            ImageDelta::full(replacement.clone(), TextureOptions::LINEAR),
        );
        out.textures_delta.push(
            id,
            ImageDelta::partial(
                [0, 1],
                color([2, 1], Color32::YELLOW),
                TextureOptions::NEAREST,
            ),
        );
        out.textures_delta.push(
            id,
            ImageDelta::partial(
                [1, 1],
                color([1, 1], Color32::WHITE),
                TextureOptions::LINEAR_REPEAT,
            ),
        );
        replacement.pixels[2] = Color32::YELLOW;
        replacement.pixels[3] = Color32::WHITE;
        out.textures_delta.free(id);
        cache.with_frame(&mut out, |frame, output| {
            assert_eq!(output.textures_delta.set[&id].len(), 3);
            assert!(output.textures_delta.free.contains(&id));
            assert_eq!(frame.image(id), Some(&replacement));
            assert_eq!(frame.options(id), Some(TextureOptions::LINEAR_REPEAT));
            assert_eq!(frame.image(other).unwrap().pixels, vec![Color32::GRAY]);
        });
        assert!(out.textures_delta.is_empty());
        assert!(cache.image(id).is_none());
        assert!(cache.options(id).is_none());
        // A fresh full upload and free in one frame is also visible to the
        // painter; its next frame cannot see that id.
        let mut fresh = FullOutput::default();
        fresh.textures_delta.push(
            id,
            ImageDelta::full(color([1, 1], Color32::RED), TextureOptions::LINEAR),
        );
        fresh.textures_delta.free(id);
        cache.with_frame(&mut fresh, |frame, _| {
            assert_eq!(frame.image(id).unwrap().pixels, vec![Color32::RED]);
        });
        cache.with_frame(&mut FullOutput::default(), |frame, output| {
            assert!(output.textures_delta.is_empty());
            assert!(frame.image(id).is_none());
            assert!(frame.image(other).is_some());
        });
    }

    #[test]
    fn m28lm_append_cancelled_upload_unknown_free_matches_native() {
        let id = TextureId::Managed(25);
        let mut old = FullOutput::default();
        old.textures_delta.push(
            id,
            ImageDelta::full(color([1, 1], Color32::RED), TextureOptions::NEAREST),
        );
        let mut new = FullOutput::default();
        new.textures_delta.free(id);
        // epaint append discards the obsolete upload and keeps the free.
        old.textures_delta
            .append(mem::take(&mut new.textures_delta));
        let mut cache = FrameTextures::default();
        cache.with_frame(&mut old, |frame, output| {
            assert!(!output.textures_delta.set.contains_key(&id));
            assert!(output.textures_delta.free.contains(&id));
            assert!(frame.image(id).is_none());
        });
        assert!(old.textures_delta.is_empty());
        assert!(new.textures_delta.is_empty());
    }

    fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
        payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&'static str>().copied())
            .expect("expected original diagnostic")
    }

    #[test]
    fn m28lm_invalid_batch_preserves_original_panic_and_rejects_all_changes() {
        let resident = TextureId::Managed(4);
        let unknown = TextureId::Managed(5);
        let original = color([2, 2], Color32::BLUE);
        let mut cache = FrameTextures::default();
        let mut setup = FullOutput::default();
        setup.textures_delta.push(
            resident,
            ImageDelta::full(original.clone(), TextureOptions::NEAREST),
        );
        cache.finish(&mut setup);
        for (bad_id, delta, message) in [
            (
                unknown,
                ImageDelta::partial([0, 0], color([1, 1], Color32::RED), TextureOptions::LINEAR),
                "partial update before full upload",
            ),
            (
                resident,
                ImageDelta::partial([1, 1], color([2, 1], Color32::RED), TextureOptions::LINEAR),
                "partial update outside resident image",
            ),
            (
                resident,
                ImageDelta::partial(
                    [usize::MAX, 0],
                    color([1, 1], Color32::RED),
                    TextureOptions::LINEAR,
                ),
                "partial x offset overflow",
            ),
            (
                resident,
                ImageDelta::partial(
                    [0, usize::MAX],
                    color([1, 1], Color32::RED),
                    TextureOptions::LINEAR,
                ),
                "partial y offset overflow",
            ),
            (
                resident,
                ImageDelta::full(
                    ColorImage {
                        size: [usize::MAX, 2],
                        source_size: Vec2::ZERO,
                        pixels: vec![],
                    },
                    TextureOptions::LINEAR,
                ),
                "image size overflow",
            ),
            (
                resident,
                ImageDelta::full(
                    ColorImage {
                        size: [usize::MAX / 2, 1],
                        source_size: Vec2::ZERO,
                        pixels: vec![],
                    },
                    TextureOptions::LINEAR,
                ),
                "image byte size overflow",
            ),
            (
                resident,
                ImageDelta::full(
                    ColorImage {
                        size: [2, 2],
                        source_size: Vec2::ZERO,
                        pixels: vec![Color32::RED],
                    },
                    TextureOptions::LINEAR,
                ),
                "image size does not match pixel count",
            ),
            (
                resident,
                ImageDelta::full(
                    ColorImage {
                        size: [0, 2],
                        source_size: Vec2::ZERO,
                        pixels: vec![],
                    },
                    TextureOptions::LINEAR,
                ),
                "empty image size",
            ),
        ] {
            let mut out = FullOutput::default();
            let extra = TextureId::Managed(6);
            out.textures_delta.push(
                extra,
                ImageDelta::full(color([1, 1], Color32::WHITE), TextureOptions::LINEAR),
            );
            out.textures_delta.push(bad_id, delta);
            out.textures_delta.free(resident);
            let panic = catch_unwind(AssertUnwindSafe(|| {
                cache.with_frame(&mut out, |_, _| panic!("invalid batch must not paint"));
            }))
            .expect_err("invalid delta should fail");
            assert!(
                panic_message(&*panic).contains(message),
                "wrong panic: {}",
                panic_message(&*panic)
            );
            assert!(out.textures_delta.is_empty(), "no second epaint Drop panic");
            assert_eq!(cache.image(resident), Some(&original));
            assert_eq!(cache.options(resident), Some(TextureOptions::NEAREST));
            assert!(cache.image(unknown).is_none());
            assert!(cache.image(extra).is_none());
        }
        // Validate a partial against the immediately preceding replacement,
        // not the older resident image, and preserve the original diagnostic
        // even when FullOutput itself is dropped on the unwinding stack.
        let error = catch_unwind(AssertUnwindSafe(|| {
            let mut out = FullOutput::default();
            out.textures_delta.push(
                resident,
                ImageDelta::full(color([1, 1], Color32::WHITE), TextureOptions::LINEAR),
            );
            out.textures_delta.push(
                resident,
                ImageDelta::partial([1, 0], color([1, 1], Color32::RED), TextureOptions::LINEAR),
            );
            out.textures_delta.free(resident);
            cache.finish(&mut out);
        }))
        .expect_err("replacement shrinks valid partial bounds");
        assert!(panic_message(&*error).contains("partial update outside resident image"));
        assert_eq!(cache.image(resident), Some(&original));
        assert_eq!(cache.options(resident), Some(TextureOptions::NEAREST));
    }

    #[test]
    fn m28lm_callback_assertion_unwinds_without_masking_or_leaking_frees() {
        let id = TextureId::Managed(51);
        let retained = TextureId::Managed(52);
        let mut cache = FrameTextures::default();
        let mut out = FullOutput::default();
        out.textures_delta.push(
            id,
            ImageDelta::full(color([2, 1], Color32::RED), TextureOptions::LINEAR),
        );
        out.textures_delta.push(
            retained,
            ImageDelta::full(color([1, 1], Color32::GREEN), TextureOptions::NEAREST),
        );
        out.textures_delta.free(id);
        let panic = catch_unwind(AssertUnwindSafe(|| {
            // Moving this output into the unwinding scope tests the actual
            // epaint destructor: it would double-panic if still nonempty.
            let mut out = out;
            cache.with_frame(&mut out, |frame, _| {
                assert!(frame.image(id).is_some());
                assert_eq!(
                    frame.image(id).unwrap().pixels[0],
                    Color32::BLUE,
                    "original pixel assertion"
                );
            });
        }))
        .expect_err("assertion should propagate");
        assert!(panic_message(&*panic).contains("original pixel assertion"));
        assert!(cache.image(id).is_none(), "free must retire on unwind");
        assert_eq!(cache.image(retained).unwrap().pixels, vec![Color32::GREEN]);
        let mut next = FullOutput::default();
        cache.finish(&mut next);
        assert!(next.textures_delta.is_empty());
    }

    // Test-only observation after the helper has released both locks; the
    // production-facing shape-only helper doesn't expose its resident state.
    fn context_image(ctx: &Context, id: TextureId) -> Option<ColorImage> {
        let cache = context_frame_textures(ctx);
        let textures = cache
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        textures.image(id).cloned()
    }

    #[test]
    fn m28lv_finish_frame_preserves_real_partial_across_context_clones() {
        let ctx = Context::default();
        let clone = ctx.clone();
        let mut handle = ctx.load_texture(
            "m28lv generated",
            color([3, 2], Color32::RED),
            TextureOptions::NEAREST,
        );
        let id = handle.id();
        let mut first = ctx.run_ui(raw_input(), |ui| paint_generated(ui, id));
        let actual_full = first.textures_delta.set.contains_key(&id);
        finish_frame(&ctx, &mut first);
        assert!(actual_full);
        assert!(first.textures_delta.is_empty());
        assert!(!first.shapes.is_empty());
        assert_eq!(context_image(&clone, id), Some(color([3, 2], Color32::RED)));

        handle.set_partial(
            [1, 0],
            color([1, 2], Color32::GREEN),
            TextureOptions::LINEAR,
        );
        let mut next = clone.run_ui(raw_input(), |ui| paint_generated(ui, id));
        let actual_partial = next
            .textures_delta
            .set
            .get(&id)
            .is_some_and(|deltas| deltas.iter().any(|d| d.pos == Some([1, 0])));
        finish_frame(&clone, &mut next);
        assert!(actual_partial);
        assert!(next.textures_delta.is_empty());
        let mut expected = color([3, 2], Color32::RED);
        expected.pixels[1] = Color32::GREEN;
        expected.pixels[4] = Color32::GREEN;
        assert_eq!(context_image(&ctx, id), Some(expected.clone()));
        assert_eq!(context_image(&clone, id), Some(expected));

        // A real released handle retires its resident image. After release,
        // inject a malformed late partial into a real UI frame to ensure
        // the helper rejects it rather than creating a placeholder.
        drop(handle);
        let mut release = clone.run_ui(raw_input(), |_| {});
        let actual_free = release.textures_delta.free.contains(&id);
        finish_frame(&clone, &mut release);
        assert!(actual_free);
        assert!(release.textures_delta.is_empty());
        assert!(context_image(&ctx, id).is_none());

        let mut late = ctx.run_ui(raw_input(), |_| {});
        late.textures_delta.push(
            id,
            ImageDelta::partial(
                [0, 0],
                color([1, 1], Color32::BLACK),
                TextureOptions::LINEAR,
            ),
        );
        let panic = catch_unwind(AssertUnwindSafe(|| {
            finish_frame(&clone, &mut late);
        }))
        .expect_err("late partial after free must fail");
        assert!(panic_message(&*panic).contains("partial update before full upload"));
        assert!(
            late.textures_delta.is_empty(),
            "no second epaint Drop panic"
        );
        assert!(context_image(&clone, id).is_none());

        // A caught validation failure must not corrupt the context cache or
        // turn later valid updates into poisoned-lock panics.
        let replacement = ctx.load_texture(
            "m28lv new generated",
            color([2, 1], Color32::BLUE),
            TextureOptions::NEAREST,
        );
        let fresh_id = replacement.id();
        let mut fresh = clone.run_ui(raw_input(), |ui| paint_generated(ui, fresh_id));
        finish_frame(&ctx, &mut fresh);
        assert!(fresh.textures_delta.is_empty());
        assert_eq!(
            context_image(&clone, fresh_id),
            Some(color([2, 1], Color32::BLUE))
        );
    }

    #[test]
    fn m28lv_finish_frame_isolates_same_managed_id_and_context_lifetime() {
        let first_ctx = Context::default();
        let second_ctx = Context::default();
        let mut first_handle = first_ctx.load_texture(
            "m28lv first",
            color([2, 2], Color32::RED),
            TextureOptions::NEAREST,
        );
        let mut second_handle = second_ctx.load_texture(
            "m28lv second",
            color([2, 2], Color32::BLUE),
            TextureOptions::NEAREST,
        );
        let first_id = first_handle.id();
        let second_id = second_handle.id();
        let mut first = first_ctx.run_ui(raw_input(), |ui| paint_generated(ui, first_id));
        finish_frame(&first_ctx, &mut first);
        let mut second = second_ctx.run_ui(raw_input(), |ui| paint_generated(ui, second_id));
        finish_frame(&second_ctx, &mut second);
        assert_eq!(
            first_id, second_id,
            "independent contexts allocate the same managed id"
        );
        assert!(first.textures_delta.is_empty() && second.textures_delta.is_empty());
        assert_eq!(
            context_image(&first_ctx, first_id),
            Some(color([2, 2], Color32::RED))
        );
        assert_eq!(
            context_image(&second_ctx, second_id),
            Some(color([2, 2], Color32::BLUE))
        );

        first_handle.set_partial(
            [0, 0],
            color([1, 1], Color32::GREEN),
            TextureOptions::NEAREST,
        );
        second_handle.set_partial(
            [1, 1],
            color([1, 1], Color32::WHITE),
            TextureOptions::NEAREST,
        );
        let mut first_patch = first_ctx.run_ui(raw_input(), |ui| paint_generated(ui, first_id));
        finish_frame(&first_ctx, &mut first_patch);
        let mut second_patch = second_ctx.run_ui(raw_input(), |ui| paint_generated(ui, second_id));
        finish_frame(&second_ctx, &mut second_patch);
        let mut first_expected = color([2, 2], Color32::RED);
        first_expected.pixels[0] = Color32::GREEN;
        let mut second_expected = color([2, 2], Color32::BLUE);
        second_expected.pixels[3] = Color32::WHITE;
        assert_eq!(context_image(&first_ctx, first_id), Some(first_expected));
        assert_eq!(
            context_image(&second_ctx, second_id),
            Some(second_expected.clone())
        );

        // No global registry retains the renderer. It survives a Context
        // clone and is freed when that Context's last owner is dropped.
        let clone = first_ctx.clone();
        let weak = Arc::downgrade(&context_frame_textures(&first_ctx).0);
        drop(first_handle);
        let mut release = clone.run_ui(raw_input(), |_| {});
        finish_frame(&clone, &mut release);
        assert!(context_image(&clone, first_id).is_none());
        assert_eq!(context_image(&second_ctx, second_id), Some(second_expected));
        drop(first_ctx);
        assert!(weak.upgrade().is_some());
        drop(clone);
        assert!(weak.upgrade().is_none());
    }
}
