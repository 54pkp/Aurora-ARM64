//! Vulkan swapchain overlay renderer for `libVkLayer_aurora_overlay.so`.
//! Draws egui meshes and texture atlases directly onto a game's swapchain image
//! inside `vkQueuePresentKHR` using semaphore chaining.

use crate::net::{Frame, TexOp};
use crate::spv::{FS_SPV, VS_SPV};
use crate::vk_abi::*;
use crate::wire::VERTEX_SIZE;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Weak};

/// Pixel layout of a Vulkan swapchain image for F12 screenshots.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PixelKind {
    Rgba8,
    Bgra8,
    Rgb10a2,
    Bgr10a2,
    Half,
}

pub fn vk_pixel_kind(fmt: i32) -> Option<PixelKind> {
    Some(match fmt {
        VK_FORMAT_R8G8B8A8_UNORM | VK_FORMAT_R8G8B8A8_SRGB => PixelKind::Rgba8,
        VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_B8G8R8A8_SRGB => PixelKind::Bgra8,
        VK_FORMAT_A2B10G10R10_UNORM_PACK32 => PixelKind::Rgb10a2,
        VK_FORMAT_A2R10G10B10_UNORM_PACK32 => PixelKind::Bgr10a2,
        VK_FORMAT_R16G16B16A16_SFLOAT => PixelKind::Half,
        _ => return None,
    })
}

fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1F) as i32;
    let frac = (h & 0x3FF) as f32;
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 if frac != 0.0 => f32::NAN,
        31 => f32::INFINITY,
        _ => (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

fn linear_to_srgb8(v: f32) -> u8 {
    let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    let s = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5) as u8
}

/// Maximum time `OverlayRenderer::destroy` waits for in-flight swapchain fences
/// before falling back to draining the queues that used the image-local semaphores.
const DESTROY_FENCE_WAIT_NS: u64 = 2_000_000_000;
const VK_TIMEOUT: VkResult = 2;
const VK_ERROR_DEVICE_LOST: VkResult = -4;

/// Convert packed swapchain pixels (`raw` must fit `width * height * bpp`) into tightly packed RGB.
pub fn vk_pixels_to_rgb(kind: PixelKind, raw: &[u8], width: u32, height: u32) -> Vec<u8> {
    let bpp = if kind == PixelKind::Half { 8 } else { 4 };
    let px = (width as usize).saturating_mul(height as usize);
    let len = px.saturating_mul(bpp).min(raw.len());
    let src = &raw[..len];
    let actual_px = len / bpp;
    let mut out = Vec::with_capacity(actual_px.saturating_mul(3));
    match kind {
        PixelKind::Rgba8 => src.chunks_exact(4).for_each(|p| out.extend_from_slice(&p[..3])),
        PixelKind::Bgra8 => src.chunks_exact(4).for_each(|p| out.extend_from_slice(&[p[2], p[1], p[0]])),
        PixelKind::Rgb10a2 => src.chunks_exact(4).for_each(|p| {
            let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            out.extend_from_slice(&[((v & 0x3FF) >> 2) as u8, (((v >> 10) & 0x3FF) >> 2) as u8, (((v >> 20) & 0x3FF) >> 2) as u8]);
        }),
        PixelKind::Bgr10a2 => src.chunks_exact(4).for_each(|p| {
            let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            out.extend_from_slice(&[(((v >> 20) & 0x3FF) >> 2) as u8, (((v >> 10) & 0x3FF) >> 2) as u8, ((v & 0x3FF) >> 2) as u8]);
        }),
        PixelKind::Half => src.chunks_exact(8).for_each(|p| {
            for c in 0..3 {
                out.push(linear_to_srgb8(half_to_f32(u16::from_le_bytes([p[c * 2], p[c * 2 + 1]]))));
            }
        }),
    }
    out
}

struct GpuBuf {
    buf: VkBuffer,
    mem: VkDeviceMemory,
    cap: usize,
}

struct Texture {
    image: VkImage,
    mem: VkDeviceMemory,
    view: VkImageView,
    set: VkDescriptorSet,
    width: u32,
    height: u32,
    linear: bool,
}

struct FrameSlot {
    image: VkImage,
    view: VkImageView,
    fb: VkFramebuffer,
    cmd: VkCommandBuffer,
    fence: VkFence,
    fence_pending: bool,
    last_submit_gen: u64,
    done_sem: VkSemaphore,
    // The semaphore is image-local. Acquiring this image again releases its previous present wait.
    last_present_queue: VkQueue,
    vb: Option<GpuBuf>,
    ib: Option<GpuBuf>,
    uploaded: Option<Arc<Frame>>,
    staging: Vec<GpuBuf>,
}

pub struct OverlayRenderer {
    pub queue_family: u32,
    device: VkDevice,
    dd: DeviceDispatch,
    mem_props: VkPhysicalDeviceMemoryProperties,
    format: i32,
    can_copy_src: bool,
    width: u32,
    height: u32,
    linear_out: bool,
    cmd_pool: VkCommandPool,
    render_pass: VkRenderPass,
    ds_layout: VkDescriptorSetLayout,
    ds_pool: VkDescriptorPool,
    sampler_linear: VkSampler,
    sampler_nearest: VkSampler,
    pipe_layout: VkPipelineLayout,
    pipeline: VkPipeline,
    slots: Vec<FrameSlot>,
    textures: HashMap<u64, Texture>,
    submit_gen: u64,
    submitted_overlay_draw: bool,
    retired_tex: Vec<(u64, Texture)>,
    native_mesh_proof: NativeMeshProof,
}

// Only immutable CPU mesh data belongs in this proof, never texture
// residency, a viewport/clip decision, a GPU buffer or a submitted draw.
// A weak reference pins the allocation identity (no address reuse while
// cached) without keeping an obsolete frame's potentially large vectors alive.
#[derive(Default)]
struct NativeMeshProof {
    last: Option<(Weak<Frame>, Option<(usize, usize)>)>,
    #[cfg(test)]
    full_validations: usize,
}

impl NativeMeshProof {
    fn totals(&mut self, frame: &Arc<Frame>) -> Option<(usize, usize)> {
        if let Some((key, result)) = &self.last
            && std::ptr::eq(key.as_ptr(), Arc::as_ptr(frame))
        {
            return *result;
        }
        #[cfg(test)]
        { self.full_validations += 1; }
        let result = validate_mesh_totals(frame);
        self.last = Some((Arc::downgrade(frame), result));
        result
    }

    fn clear(&mut self) {
        self.last = None;
    }
}

// Identical arithmetic/index checks for uncached legacy/public routes and
// each new native allocation. Aggregate i32/u32 bounds justify later
// draw-offset casts/additions, not just per-mesh index validation.
fn validate_mesh_totals(frame: &Frame) -> Option<(usize, usize)> {
    let mut tv = 0usize;
    let mut ti = 0usize;
    let mut total_verts = 0usize;
    let mut total_indices = 0usize;
    for m in &frame.meshes {
        if m.vertices.len() % VERTEX_SIZE != 0 {
            return None;
        }
        let vcount = m.vertices.len() / VERTEX_SIZE;
        let vcount_u32 = u32::try_from(vcount).ok()?;
        if m.indices.iter().any(|&idx| idx >= vcount_u32) {
            return None;
        }
        let ib = m.indices.len().checked_mul(4)?;
        tv = tv.checked_add(m.vertices.len())?;
        ti = ti.checked_add(ib)?;
        total_verts = total_verts.checked_add(vcount)?;
        total_indices = total_indices.checked_add(m.indices.len())?;
    }
    i32::try_from(total_verts).ok()?;
    u32::try_from(total_indices).ok()?;
    Some((tv, ti))
}

// A new VkSwapchainKHR has its own immutable extent and image handles. Build only
// from a complete enumeration; never reuse images from the old chain or a partial fill.
fn enumerate_images(mut query: impl FnMut(&mut u32, *mut VkImage) -> VkResult) -> Option<Vec<VkImage>> {
    const INCOMPLETE: VkResult = 5;
    for _ in 0..3 {
        let mut count = 0;
        if query(&mut count, ptr::null_mut()) != VK_SUCCESS || !(1..=1024).contains(&count) { return None; }
        let mut images = vec![0; count as usize];
        match query(&mut count, images.as_mut_ptr()) {
            INCOMPLETE => continue,
            VK_SUCCESS if count != 0 && count as usize <= images.len() => {
                images.truncate(count as usize);
                return (!images.contains(&0)).then_some(images);
            }
            _ => return None,
        }
    }
    None
}

// Geometry is in points. Cull against the *current swapchain* pixel extent, using
// the same scissor for the decision to submit and for the draw itself.
fn visible_scissor(clip: [f32; 4], scale: f32, width: u32, height: u32) -> Option<VkRect2D> {
    if !scale.is_finite() || scale <= 0.0 || !clip.iter().all(|v| v.is_finite())
        || clip[0] >= clip[2] || clip[1] >= clip[3] { return None; }
    let scale = scale.max(0.1);
    let left = (clip[0] * scale).floor().clamp(0.0, width as f32) as i32;
    let top = (clip[1] * scale).floor().clamp(0.0, height as f32) as i32;
    let right = (clip[2] * scale).ceil().clamp(0.0, width as f32) as i32;
    let bottom = (clip[3] * scale).ceil().clamp(0.0, height as f32) as i32;
    (left < right && top < bottom).then_some(VkRect2D {
        offset: VkOffset2D { x: left, y: top },
        extent: VkExtent2D { width: right.saturating_sub(left) as u32, height: bottom.saturating_sub(top) as u32 },
    })
}

fn frame_visible(frame: &Frame, width: u32, height: u32, has_texture: impl Fn(u64) -> bool) -> bool {
    frame.meshes.iter().any(|mesh| mesh.vertices.len() >= VERTEX_SIZE * 3 && mesh.indices.len() >= 3
        && has_texture(mesh.texture) && visible_scissor(mesh.clip, frame.pixels_per_point, width, height).is_some())
}

const PUBLIC_SHOT_MAX_PIXELS: usize = 3840 * 2160;

fn public_shot_bytes(kind: PixelKind, width: u32, height: u32) -> Option<usize> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    if pixels == 0 || pixels > PUBLIC_SHOT_MAX_PIXELS { return None; }
    pixels.checked_mul(if kind == PixelKind::Half { 8 } else { 4 })
}

// The public request is a full, singular HUD frame, never a texture-delta
// replay over an ordinary (potentially private) overlay atlas.
fn public_frame_complete(
    frame: &Frame, width: u32, height: u32, has_texture: impl Fn(u64) -> bool,
) -> bool {
    if !frame.pixels_per_point.is_finite() || frame.pixels_per_point <= 0.0 { return false; }
    let mut visible = false;
    for mesh in &frame.meshes {
        if mesh.vertices.is_empty() && mesh.indices.is_empty() { continue; }
        if mesh.vertices.len() % VERTEX_SIZE != 0 || mesh.vertices.len() < VERTEX_SIZE * 3
            || mesh.indices.len() < 3 || mesh.indices.len() % 3 != 0
            || !mesh.clip.iter().all(|v| v.is_finite())
            || mesh.clip[0] >= mesh.clip[2] || mesh.clip[1] >= mesh.clip[3]
        { return false; }
        let Ok(vertices) = u32::try_from(mesh.vertices.len() / VERTEX_SIZE) else { return false; };
        if mesh.indices.iter().any(|&i| i >= vertices) { return false; }
        if visible_scissor(mesh.clip, frame.pixels_per_point, width, height).is_some() {
            if !has_texture(mesh.texture) { return false; }
            visible = true;
        }
    }
    visible
}

fn public_full_sets(ops: &[TexOp]) -> Option<HashSet<u64>> {
    let mut ids = HashSet::new();
    for op in ops {
        match op {
            TexOp::Set(set) => {
                let expected = (set.size[0] as usize).checked_mul(set.size[1] as usize)?.checked_mul(4)?;
                if set.pos.is_some() || expected == 0 || set.rgba.len() != expected
                    || !ids.insert(set.id) { return None; }
            }
            // An egui free is after use. The entire isolated namespace is
            // retired after this request, so no Free may erase its draw inputs.
            TexOp::Free(_) => {}
            TexOp::ClearAll => return None,
        }
    }
    Some(ids)
}

// Vulkan 1.0 ABI of VkBufferMemoryBarrier, local because the shared dispatch
// already accepts an opaque buffer-barrier pointer. Host coherent memory
// still needs the TRANSFER_WRITE -> HOST_READ memory dependency before
// waiting on the submission fence and reading the buffer.
const VK_STRUCTURE_TYPE_PUBLIC_SHOT_BUFFER_BARRIER: i32 = 44; // VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER
const VK_PIPELINE_STAGE_PUBLIC_SHOT_HOST_BIT: VkFlags = 0x0000_4000;
const VK_ACCESS_PUBLIC_SHOT_HOST_READ_BIT: VkFlags = 0x0000_2000;
#[repr(C)]
struct PublicShotBufferBarrier {
    sType: i32,
    pNext: *const c_void,
    srcAccessMask: VkFlags,
    dstAccessMask: VkFlags,
    srcQueueFamilyIndex: u32,
    dstQueueFamilyIndex: u32,
    buffer: VkBuffer,
    offset: VkDeviceSize,
    size: VkDeviceSize,
}

// Restore the ordinary namespace even if recording unwinds. Only completed
// GPU submissions may retain public textures, with the same image's submit
// generation fenced by the existing retirement machinery.
struct PublicTextureScope<'a> {
    renderer: &'a mut OverlayRenderer,
    ordinary: HashMap<u64, Texture>,
    start_gen: u64,
    slot: usize,
}

impl<'a> PublicTextureScope<'a> {
    fn new(renderer: &'a mut OverlayRenderer, slot: usize) -> Self {
        let ordinary = std::mem::take(&mut renderer.textures);
        let start_gen = renderer.submit_gen;
        renderer.slots[slot].uploaded = None;
        Self { renderer, ordinary, start_gen, slot }
    }
}
impl Drop for PublicTextureScope<'_> {
    fn drop(&mut self) {
        let temporary = std::mem::replace(&mut self.renderer.textures, std::mem::take(&mut self.ordinary));
        self.renderer.slots[self.slot].uploaded = None;
        if self.renderer.submit_gen != self.start_gen {
            let generation = self.renderer.submit_gen;
            self.renderer.retired_tex.extend(temporary.into_values().map(|tex| (generation, tex)));
        } else {
            // No new submission consumed these resources. Retire the recorded
            // but unsubmitted textures/staging; never touch an older pending slot.
            for tex in temporary.into_values() {
                unsafe { self.renderer.destroy_tex(tex) };
            }
            if !self.renderer.slots[self.slot].fence_pending {
                let staging = std::mem::take(&mut self.renderer.slots[self.slot].staging);
                for buffer in staging { unsafe { self.renderer.destroy_buf(buffer) }; }
            }
        }
    }
}

/// Render-pass subpass dependencies for blending the overlay onto a swapchain
/// image in `PRESENT_SRC_KHR` with `LOAD_OP_LOAD`:
/// - Entry (`VK_SUBPASS_EXTERNAL -> 0`): flush all prior game writes (color,
///   `TRANSFER` blit/copy, `COMPUTE` storage writes, and Adreno 830 Turnip
///   CCU/UBWC metadata) before `LOAD_OP_LOAD`.
/// - Exit (`0 -> VK_SUBPASS_EXTERNAL`): make overlay color writes available and
///   flush CCU/UBWC caches before the final transition to `PRESENT_SRC_KHR`.
pub(crate) fn overlay_subpass_dependencies() -> [VkSubpassDependency; 2] {
    [
        VkSubpassDependency {
            srcSubpass: VK_SUBPASS_EXTERNAL,
            dstSubpass: 0,
            srcStageMask: VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
            dstStageMask: VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
            srcAccessMask: VK_ACCESS_MEMORY_WRITE_BIT,
            dstAccessMask: VK_ACCESS_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
            dependencyFlags: 0,
        },
        VkSubpassDependency {
            srcSubpass: 0,
            dstSubpass: VK_SUBPASS_EXTERNAL,
            srcStageMask: VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
            dstStageMask: VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
            srcAccessMask: VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
            dstAccessMask: 0,
            dependencyFlags: 0,
        },
    ]
}

/// Source/destination pipeline stages for transitioning the swapchain image
/// from `PRESENT_SRC_KHR` to `TRANSFER_SRC_OPTIMAL` before an F12 screenshot.
pub(crate) const SCREENSHOT_TO_SRC_SRC_STAGE: VkFlags = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;
pub(crate) const SCREENSHOT_TO_SRC_DST_STAGE: VkFlags = VK_PIPELINE_STAGE_TRANSFER_BIT;

/// Image memory barrier flushing all prior writes (including Turnip CCU/UBWC)
/// before copying a swapchain image for an F12 screenshot.
pub(crate) fn screenshot_to_src_barrier(
    image: VkImage,
    subresource_range: VkImageSubresourceRange,
) -> VkImageMemoryBarrier {
    VkImageMemoryBarrier {
        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        pNext: ptr::null(),
        srcAccessMask: VK_ACCESS_MEMORY_WRITE_BIT,
        dstAccessMask: VK_ACCESS_TRANSFER_READ_BIT,
        oldLayout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
        newLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        image,
        subresourceRange: subresource_range,
    }
}

/// Wait stage mask for chaining the application's present wait semaphores into
/// the overlay command buffer submission. Covers all commands (`TRANSFER`,
/// `COMPUTE`, `COLOR_ATTACHMENT_OUTPUT`, and barriers).
pub(crate) const SUBMIT_WAIT_STAGE_MASK: VkFlags = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;

impl OverlayRenderer {
    pub unsafe fn new(
        device: VkDevice,
        dd: DeviceDispatch,
        mem_props: VkPhysicalDeviceMemoryProperties,
        queue_family: u32,
        swapchain: VkSwapchainKHR,
        format: i32,
        can_copy_src: bool,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        if width == 0 || height == 0 || swapchain == 0 { return None; }
        let get_images = dd.get_swapchain_images?;
        let images = enumerate_images(|n, out| unsafe { get_images(device, swapchain, n, out) })?;

        // Command pool
        let cp_ci = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queueFamilyIndex: queue_family,
        };
        let mut cmd_pool = 0u64;
        if unsafe { (dd.create_command_pool)(device, &cp_ci, ptr::null(), &mut cmd_pool) } != VK_SUCCESS {
            return None;
        }

        // Render pass: LOAD existing game frame in PRESENT_SRC_KHR, blend overlay, leave in PRESENT_SRC_KHR.
        let att = VkAttachmentDescription {
            flags: 0,
            format,
            samples: VK_SAMPLE_COUNT_1_BIT,
            loadOp: VK_ATTACHMENT_LOAD_OP_LOAD,
            storeOp: VK_ATTACHMENT_STORE_OP_STORE,
            stencilLoadOp: VK_ATTACHMENT_LOAD_OP_DONT_CARE,
            stencilStoreOp: VK_ATTACHMENT_STORE_OP_DONT_CARE,
            initialLayout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
            finalLayout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
        };
        let att_ref = VkAttachmentReference {
            attachment: 0,
            layout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
        };
        let subpass = VkSubpassDescription {
            flags: 0,
            pipelineBindPoint: VK_PIPELINE_BIND_POINT_GRAPHICS,
            inputAttachmentCount: 0,
            pInputAttachments: ptr::null(),
            colorAttachmentCount: 1,
            pColorAttachments: &att_ref,
            pResolveAttachments: ptr::null(),
            pDepthStencilAttachment: ptr::null(),
            preserveAttachmentCount: 0,
            pPreserveAttachments: ptr::null(),
        };
        let deps = overlay_subpass_dependencies();
        let rp_ci = VkRenderPassCreateInfo {
            sType: VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            attachmentCount: 1,
            pAttachments: &att,
            subpassCount: 1,
            pSubpasses: &subpass,
            dependencyCount: deps.len() as u32,
            pDependencies: deps.as_ptr(),
        };
        let mut render_pass = 0u64;
        if unsafe { (dd.create_render_pass)(device, &rp_ci, ptr::null(), &mut render_pass) } != VK_SUCCESS {
            unsafe { (dd.destroy_command_pool)(device, cmd_pool, ptr::null()) };
            return None;
        }

        // Descriptor set layout (binding 0 = combined image sampler in fragment shader)
        let binding = VkDescriptorSetLayoutBinding {
            binding: 0,
            descriptorType: VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
            descriptorCount: 1,
            stageFlags: VK_SHADER_STAGE_FRAGMENT_BIT,
            pImmutableSamplers: ptr::null(),
        };
        let dsl_ci = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            bindingCount: 1,
            pBindings: &binding,
        };
        let mut ds_layout = 0u64;
        if unsafe { (dd.create_descriptor_set_layout)(device, &dsl_ci, ptr::null(), &mut ds_layout) } != VK_SUCCESS {
            unsafe {
                (dd.destroy_render_pass)(device, render_pass, ptr::null());
                (dd.destroy_command_pool)(device, cmd_pool, ptr::null());
            }
            return None;
        }

        // Descriptor pool
        let pool_size = VkDescriptorPoolSize {
            ty: VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
            descriptorCount: 512,
        };
        let dp_ci = VkDescriptorPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            pNext: ptr::null(),
            flags: VK_DESCRIPTOR_POOL_CREATE_FREE_DESCRIPTOR_SET_BIT,
            maxSets: 512,
            poolSizeCount: 1,
            pPoolSizes: &pool_size,
        };
        let mut ds_pool = 0u64;
        if unsafe { (dd.create_descriptor_pool)(device, &dp_ci, ptr::null(), &mut ds_pool) } != VK_SUCCESS {
            unsafe {
                (dd.destroy_descriptor_set_layout)(device, ds_layout, ptr::null());
                (dd.destroy_render_pass)(device, render_pass, ptr::null());
                (dd.destroy_command_pool)(device, cmd_pool, ptr::null());
            }
            return None;
        }

        // Samplers
        let make_sampler = |filter: i32| -> Option<VkSampler> {
            let ci = VkSamplerCreateInfo {
                sType: VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                magFilter: filter,
                minFilter: filter,
                mipmapMode: filter,
                addressModeU: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                addressModeV: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                addressModeW: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                mipLodBias: 0.0,
                anisotropyEnable: VK_FALSE,
                maxAnisotropy: 1.0,
                compareEnable: VK_FALSE,
                compareOp: 0,
                minLod: 0.0,
                maxLod: 0.0,
                borderColor: 0,
                unnormalizedCoordinates: VK_FALSE,
            };
            let mut s = 0u64;
            if unsafe { (dd.create_sampler)(device, &ci, ptr::null(), &mut s) } == VK_SUCCESS {
                Some(s)
            } else {
                None
            }
        };
        let Some(sampler_linear) = make_sampler(VK_FILTER_LINEAR) else {
            unsafe {
                (dd.destroy_descriptor_pool)(device, ds_pool, ptr::null());
                (dd.destroy_descriptor_set_layout)(device, ds_layout, ptr::null());
                (dd.destroy_render_pass)(device, render_pass, ptr::null());
                (dd.destroy_command_pool)(device, cmd_pool, ptr::null());
            }
            return None;
        };
        let Some(sampler_nearest) = make_sampler(VK_FILTER_NEAREST) else {
            unsafe {
                (dd.destroy_sampler)(device, sampler_linear, ptr::null());
                (dd.destroy_descriptor_pool)(device, ds_pool, ptr::null());
                (dd.destroy_descriptor_set_layout)(device, ds_layout, ptr::null());
                (dd.destroy_render_pass)(device, render_pass, ptr::null());
                (dd.destroy_command_pool)(device, cmd_pool, ptr::null());
            }
            return None;
        };

        // Pipeline layout: 12-byte push constant range (vec2 screen + float linear_out)
        let pc_range = VkPushConstantRange {
            stageFlags: VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT,
            offset: 0,
            size: 12,
        };
        let pl_ci = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            setLayoutCount: 1,
            pSetLayouts: &ds_layout,
            pushConstantRangeCount: 1,
            pPushConstantRanges: &pc_range,
        };
        let mut pipe_layout = 0u64;
        if unsafe { (dd.create_pipeline_layout)(device, &pl_ci, ptr::null(), &mut pipe_layout) } != VK_SUCCESS {
            unsafe {
                (dd.destroy_sampler)(device, sampler_nearest, ptr::null());
                (dd.destroy_sampler)(device, sampler_linear, ptr::null());
                (dd.destroy_descriptor_pool)(device, ds_pool, ptr::null());
                (dd.destroy_descriptor_set_layout)(device, ds_layout, ptr::null());
                (dd.destroy_render_pass)(device, render_pass, ptr::null());
                (dd.destroy_command_pool)(device, cmd_pool, ptr::null());
            }
            return None;
        }

        // Shader modules
        let vs_ci = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            codeSize: VS_SPV.len() * 4,
            pCode: VS_SPV.as_ptr(),
        };
        let fs_ci = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            codeSize: FS_SPV.len() * 4,
            pCode: FS_SPV.as_ptr(),
        };
        let mut vs_mod = 0u64;
        let mut fs_mod = 0u64;
        let ok_vs = unsafe { (dd.create_shader_module)(device, &vs_ci, ptr::null(), &mut vs_mod) } == VK_SUCCESS;
        let ok_fs = ok_vs && unsafe { (dd.create_shader_module)(device, &fs_ci, ptr::null(), &mut fs_mod) } == VK_SUCCESS;
        if !ok_fs {
            unsafe {
                if vs_mod != 0 { (dd.destroy_shader_module)(device, vs_mod, ptr::null()); }
                (dd.destroy_pipeline_layout)(device, pipe_layout, ptr::null());
                (dd.destroy_sampler)(device, sampler_nearest, ptr::null());
                (dd.destroy_sampler)(device, sampler_linear, ptr::null());
                (dd.destroy_descriptor_pool)(device, ds_pool, ptr::null());
                (dd.destroy_descriptor_set_layout)(device, ds_layout, ptr::null());
                (dd.destroy_render_pass)(device, render_pass, ptr::null());
                (dd.destroy_command_pool)(device, cmd_pool, ptr::null());
            }
            return None;
        }

        let stages = [
            VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                stage: VK_SHADER_STAGE_VERTEX_BIT,
                module: vs_mod,
                pName: c"main".as_ptr(),
                pSpecializationInfo: ptr::null(),
            },
            VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                stage: VK_SHADER_STAGE_FRAGMENT_BIT,
                module: fs_mod,
                pName: c"main".as_ptr(),
                pSpecializationInfo: ptr::null(),
            },
        ];
        let vbind = VkVertexInputBindingDescription {
            binding: 0,
            stride: VERTEX_SIZE as u32,
            inputRate: 0,
        };
        let vattrs = [
            VkVertexInputAttributeDescription { location: 0, binding: 0, format: VK_FORMAT_R32G32_SFLOAT, offset: 0 },
            VkVertexInputAttributeDescription { location: 1, binding: 0, format: VK_FORMAT_R32G32_SFLOAT, offset: 8 },
            VkVertexInputAttributeDescription { location: 2, binding: 0, format: VK_FORMAT_R8G8B8A8_UNORM, offset: 16 },
        ];
        let vi = VkPipelineVertexInputStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            vertexBindingDescriptionCount: 1,
            pVertexBindingDescriptions: &vbind,
            vertexAttributeDescriptionCount: vattrs.len() as u32,
            pVertexAttributeDescriptions: vattrs.as_ptr(),
        };
        let ia = VkPipelineInputAssemblyStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            topology: VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            primitiveRestartEnable: VK_FALSE,
        };
        let vp_state = VkPipelineViewportStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            viewportCount: 1,
            pViewports: ptr::null(),
            scissorCount: 1,
            pScissors: ptr::null(),
        };
        let rs = VkPipelineRasterizationStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            depthClampEnable: VK_FALSE,
            rasterizerDiscardEnable: VK_FALSE,
            polygonMode: VK_POLYGON_MODE_FILL,
            cullMode: VK_CULL_MODE_NONE,
            frontFace: VK_FRONT_FACE_COUNTER_CLOCKWISE,
            depthBiasEnable: VK_FALSE,
            depthBiasConstantFactor: 0.0,
            depthBiasClamp: 0.0,
            depthBiasSlopeFactor: 0.0,
            lineWidth: 1.0,
        };
        let ms = VkPipelineMultisampleStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            rasterizationSamples: VK_SAMPLE_COUNT_1_BIT,
            sampleShadingEnable: VK_FALSE,
            minSampleShading: 0.0,
            pSampleMask: ptr::null(),
            alphaToCoverageEnable: VK_FALSE,
            alphaToOneEnable: VK_FALSE,
        };
        // Premultiplied alpha blending (egui outputs premultiplied sRGBA).
        let blend_att = VkPipelineColorBlendAttachmentState {
            blendEnable: VK_TRUE,
            srcColorBlendFactor: VK_BLEND_FACTOR_ONE,
            dstColorBlendFactor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            colorBlendOp: VK_BLEND_OP_ADD,
            srcAlphaBlendFactor: VK_BLEND_FACTOR_ONE,
            dstAlphaBlendFactor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            alphaBlendOp: VK_BLEND_OP_ADD,
            colorWriteMask: VK_COLOR_COMPONENT_RGBA,
        };
        let cb = VkPipelineColorBlendStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            logicOpEnable: VK_FALSE,
            logicOp: 0,
            attachmentCount: 1,
            pAttachments: &blend_att,
            blendConstants: [0.0; 4],
        };
        let dyn_states = [VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR];
        let ds = VkPipelineDynamicStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            dynamicStateCount: dyn_states.len() as u32,
            pDynamicStates: dyn_states.as_ptr(),
        };
        let gp_ci = VkGraphicsPipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            stageCount: stages.len() as u32,
            pStages: stages.as_ptr(),
            pVertexInputState: &vi,
            pInputAssemblyState: &ia,
            pTessellationState: ptr::null(),
            pViewportState: &vp_state,
            pRasterizationState: &rs,
            pMultisampleState: &ms,
            pDepthStencilState: ptr::null(),
            pColorBlendState: &cb,
            pDynamicState: &ds,
            layout: pipe_layout,
            renderPass: render_pass,
            subpass: 0,
            basePipelineHandle: 0,
            basePipelineIndex: -1,
        };
        let mut pipeline = 0u64;
        let pipe_ok = unsafe { (dd.create_graphics_pipelines)(device, 0, 1, &gp_ci, ptr::null(), &mut pipeline) } == VK_SUCCESS;
        unsafe {
            (dd.destroy_shader_module)(device, fs_mod, ptr::null());
            (dd.destroy_shader_module)(device, vs_mod, ptr::null());
        }
        if !pipe_ok {
            unsafe {
                (dd.destroy_pipeline_layout)(device, pipe_layout, ptr::null());
                (dd.destroy_sampler)(device, sampler_nearest, ptr::null());
                (dd.destroy_sampler)(device, sampler_linear, ptr::null());
                (dd.destroy_descriptor_pool)(device, ds_pool, ptr::null());
                (dd.destroy_descriptor_set_layout)(device, ds_layout, ptr::null());
                (dd.destroy_render_pass)(device, render_pass, ptr::null());
                (dd.destroy_command_pool)(device, cmd_pool, ptr::null());
            }
            return None;
        }

        // Per-swapchain-image slots
        let mut cmds = vec![ptr::null_mut(); images.len()];
        let alloc_ci = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: ptr::null(),
            commandPool: cmd_pool,
            level: 0,
            commandBufferCount: images.len() as u32,
        };
        if unsafe { (dd.allocate_command_buffers)(device, &alloc_ci, cmds.as_mut_ptr()) } != VK_SUCCESS {
            let mut r = Self {
                device, dd, mem_props, queue_family, format, can_copy_src, width, height, linear_out: is_linear_output_format(format),
                cmd_pool, render_pass, ds_layout, ds_pool, sampler_linear, sampler_nearest,
                pipe_layout, pipeline, slots: Vec::new(), textures: HashMap::new(),
                submit_gen: 0, submitted_overlay_draw: false, retired_tex: Vec::new(),
                native_mesh_proof: NativeMeshProof::default(),
            };
            r.destroy();
            return None;
        }

        let mut slots = Vec::with_capacity(images.len());
        let sem_ci = VkSemaphoreCreateInfo { sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, pNext: ptr::null(), flags: 0 };
        let fence_ci = VkFenceCreateInfo { sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, pNext: ptr::null(), flags: 0 };
        for (&img, &cmd) in images.iter().zip(cmds.iter()) {
            let iv_ci = VkImageViewCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                image: img,
                viewType: 1, // 2D
                format,
                components: VkComponentMapping::default(),
                subresourceRange: VkImageSubresourceRange {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    baseMipLevel: 0,
                    levelCount: 1,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
            };
            let mut view = 0u64;
            let mut fb = 0u64;
            let mut fence = 0u64;
            let mut done_sem = 0u64;
            let ok = unsafe {
                (dd.create_image_view)(device, &iv_ci, ptr::null(), &mut view) == VK_SUCCESS
                    && {
                        let fb_ci = VkFramebufferCreateInfo {
                            sType: VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                            pNext: ptr::null(),
                            flags: 0,
                            renderPass: render_pass,
                            attachmentCount: 1,
                            pAttachments: &view,
                            width,
                            height,
                            layers: 1,
                        };
                        (dd.create_framebuffer)(device, &fb_ci, ptr::null(), &mut fb) == VK_SUCCESS
                    }
                    && (dd.create_fence)(device, &fence_ci, ptr::null(), &mut fence) == VK_SUCCESS
                    && (dd.create_semaphore)(device, &sem_ci, ptr::null(), &mut done_sem) == VK_SUCCESS
            };
            if !ok {
                unsafe {
                    if done_sem != 0 { (dd.destroy_semaphore)(device, done_sem, ptr::null()); }
                    if fence != 0 { (dd.destroy_fence)(device, fence, ptr::null()); }
                    if fb != 0 { (dd.destroy_framebuffer)(device, fb, ptr::null()); }
                    if view != 0 { (dd.destroy_image_view)(device, view, ptr::null()); }
                }
                let mut r = Self {
                    device, dd, mem_props, queue_family, format, can_copy_src, width, height, linear_out: is_linear_output_format(format),
                    cmd_pool, render_pass, ds_layout, ds_pool, sampler_linear, sampler_nearest,
                    pipe_layout, pipeline, slots, textures: HashMap::new(),
                    submit_gen: 0, submitted_overlay_draw: false, retired_tex: Vec::new(),
                    native_mesh_proof: NativeMeshProof::default(),
                };
                r.destroy();
                return None;
            }
            slots.push(FrameSlot {
                image: img,
                view,
                fb,
                cmd,
                fence,
                fence_pending: false,
                last_submit_gen: 0,
                done_sem,
                last_present_queue: ptr::null_mut(),
                vb: None,
                ib: None,
                uploaded: None,
                staging: Vec::new(),
            });
        }

        Some(Self {
            queue_family,
            device,
            dd,
            mem_props,
            format,
            can_copy_src,
            width,
            height,
            linear_out: is_linear_output_format(format),
            cmd_pool,
            render_pass,
            ds_layout,
            ds_pool,
            sampler_linear,
            sampler_nearest,
            pipe_layout,
            pipeline,
            slots,
            textures: HashMap::new(),
            submit_gen: 0,
            submitted_overlay_draw: false,
            retired_tex: Vec::new(),
            native_mesh_proof: NativeMeshProof::default(),
        })
    }

    fn find_memory_type(&self, type_bits: u32, req_flags: VkFlags) -> Option<u32> {
        let count = (self.mem_props.memoryTypeCount as usize).min(32);
        for i in 0..count {
            if (type_bits & (1u32 << i)) != 0 && (self.mem_props.memoryTypes[i].propertyFlags & req_flags) == req_flags {
                return Some(i as u32);
            }
        }
        None
    }

    unsafe fn create_host_buf(&self, size: usize, usage: VkFlags) -> Option<GpuBuf> {
        let alloc_size = size.max(256) as VkDeviceSize;
        let ci = VkBufferCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            size: alloc_size,
            usage,
            sharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: ptr::null(),
        };
        let mut buf = 0u64;
        if unsafe { (self.dd.create_buffer)(self.device, &ci, ptr::null(), &mut buf) } != VK_SUCCESS {
            return None;
        }
        let mut req = VkMemoryRequirements::default();
        unsafe { (self.dd.get_buffer_memory_requirements)(self.device, buf, &mut req) };
        let Some(mem_ty) = self.find_memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) else {
            unsafe { (self.dd.destroy_buffer)(self.device, buf, ptr::null()) };
            return None;
        };
        let ai = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: ptr::null(),
            allocationSize: req.size,
            memoryTypeIndex: mem_ty,
        };
        let mut mem = 0u64;
        if unsafe { (self.dd.allocate_memory)(self.device, &ai, ptr::null(), &mut mem) } != VK_SUCCESS {
            unsafe { (self.dd.destroy_buffer)(self.device, buf, ptr::null()) };
            return None;
        }
        if unsafe { (self.dd.bind_buffer_memory)(self.device, buf, mem, 0) } != VK_SUCCESS {
            unsafe {
                (self.dd.free_memory)(self.device, mem, ptr::null());
                (self.dd.destroy_buffer)(self.device, buf, ptr::null());
            }
            return None;
        }
        Some(GpuBuf { buf, mem, cap: alloc_size as usize })
    }

    unsafe fn destroy_buf(&self, b: GpuBuf) {
        unsafe {
            if b.buf != 0 {
                (self.dd.destroy_buffer)(self.device, b.buf, ptr::null());
            }
            if b.mem != 0 {
                (self.dd.free_memory)(self.device, b.mem, ptr::null());
            }
        }
    }

    unsafe fn destroy_tex(&self, t: Texture) {
        unsafe {
            if self.ds_pool != 0 && t.set != 0 {
                let _ = (self.dd.free_descriptor_sets)(self.device, self.ds_pool, 1, &t.set);
            }
            if t.view != 0 {
                (self.dd.destroy_image_view)(self.device, t.view, ptr::null());
            }
            if t.image != 0 {
                (self.dd.destroy_image)(self.device, t.image, ptr::null());
            }
            if t.mem != 0 {
                (self.dd.free_memory)(self.device, t.mem, ptr::null());
            }
        }
    }

    unsafe fn create_texture(&self, w: u32, h: u32, linear: bool) -> Option<Texture> {
        let img_ci = VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            imageType: 1, // 2D
            format: VK_FORMAT_R8G8B8A8_UNORM,
            extent: VkExtent3D { width: w, height: h, depth: 1 },
            mipLevels: 1,
            arrayLayers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            tiling: 0, // OPTIMAL
            usage: VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_SAMPLED_BIT,
            sharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: ptr::null(),
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
        };
        let mut image = 0u64;
        if unsafe { (self.dd.create_image)(self.device, &img_ci, ptr::null(), &mut image) } != VK_SUCCESS {
            return None;
        }
        let mut req = VkMemoryRequirements::default();
        unsafe { (self.dd.get_image_memory_requirements)(self.device, image, &mut req) };
        let mem_ty = self
            .find_memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)
            .or_else(|| self.find_memory_type(req.memoryTypeBits, 0));
        let Some(mem_ty) = mem_ty else {
            unsafe { (self.dd.destroy_image)(self.device, image, ptr::null()) };
            return None;
        };
        let ai = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: ptr::null(),
            allocationSize: req.size,
            memoryTypeIndex: mem_ty,
        };
        let mut mem = 0u64;
        if unsafe { (self.dd.allocate_memory)(self.device, &ai, ptr::null(), &mut mem) } != VK_SUCCESS {
            unsafe { (self.dd.destroy_image)(self.device, image, ptr::null()) };
            return None;
        }
        if unsafe { (self.dd.bind_image_memory)(self.device, image, mem, 0) } != VK_SUCCESS {
            unsafe {
                (self.dd.destroy_image)(self.device, image, ptr::null());
                (self.dd.free_memory)(self.device, mem, ptr::null());
            }
            return None;
        }
        let iv_ci = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            image,
            viewType: 1,
            format: VK_FORMAT_R8G8B8A8_UNORM,
            components: VkComponentMapping::default(),
            subresourceRange: VkImageSubresourceRange {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                baseMipLevel: 0,
                levelCount: 1,
                baseArrayLayer: 0,
                layerCount: 1,
            },
        };
        let mut view = 0u64;
        if unsafe { (self.dd.create_image_view)(self.device, &iv_ci, ptr::null(), &mut view) } != VK_SUCCESS {
            unsafe {
                (self.dd.destroy_image)(self.device, image, ptr::null());
                (self.dd.free_memory)(self.device, mem, ptr::null());
            }
            return None;
        }
        let ds_ai = VkDescriptorSetAllocateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
            pNext: ptr::null(),
            descriptorPool: self.ds_pool,
            descriptorSetCount: 1,
            pSetLayouts: &self.ds_layout,
        };
        let mut set = 0u64;
        if unsafe { (self.dd.allocate_descriptor_sets)(self.device, &ds_ai, &mut set) } != VK_SUCCESS {
            unsafe {
                (self.dd.destroy_image_view)(self.device, view, ptr::null());
                (self.dd.destroy_image)(self.device, image, ptr::null());
                (self.dd.free_memory)(self.device, mem, ptr::null());
            }
            return None;
        }
        let info = VkDescriptorImageInfo {
            sampler: if linear { self.sampler_linear } else { self.sampler_nearest },
            imageView: view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let write = VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: ptr::null(),
            dstSet: set,
            dstBinding: 0,
            dstArrayElement: 0,
            descriptorCount: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
            pImageInfo: &info,
            pBufferInfo: ptr::null(),
            pTexelBufferView: ptr::null(),
        };
        unsafe { (self.dd.update_descriptor_sets)(self.device, 1, &write, 0, ptr::null()) };
        Some(Texture { image, mem, view, set, width: w, height: h, linear })
    }

    /// A real indexed draw accepted by queue_submit, not an upload or copy.
    pub(crate) fn submitted_overlay_draw(&self) -> bool {
        self.submitted_overlay_draw
    }

    pub unsafe fn process_present(
        &mut self,
        queue: VkQueue,
        image_index: u32,
        wait_sems: &[VkSemaphore],
        frame: Option<&Arc<Frame>>,
        tex_ops: Vec<TexOp>,
        take_shot: bool,
    ) -> (Option<VkSemaphore>, Option<Result<(u32, u32, Vec<u8>), ()>>) {
        unsafe { self.process_present_inner(queue, image_index, wait_sems, frame, tex_ops, take_shot, None, false) }
    }

    /// Only the present hook's exact SurfaceKind::Wayland route may reuse an
    /// immutable CPU mesh proof. GPU work, descriptor lookup and clipping are
    /// still evaluated by the same present implementation on every call.
    pub(crate) unsafe fn process_native_present(
        &mut self,
        queue: VkQueue,
        image_index: u32,
        wait_sems: &[VkSemaphore],
        frame: Option<&Arc<Frame>>,
        tex_ops: Vec<TexOp>,
        take_shot: bool,
    ) -> (Option<VkSemaphore>, Option<Result<(u32, u32, Vec<u8>), ()>>) {
        unsafe { self.process_present_inner(queue, image_index, wait_sems, frame, tex_ops, take_shot, None, true) }
    }

    /// ONLY for a caller that has already verified the live managed game and
    /// parent_screenshot_allowed(), consumed a fresh explicit single-use
    /// request and authenticated its independent public-performance-HUD frame.
    /// Never pass the ordinary Frame/atlas, desktop or private overlay, or
    /// retry with the pre-overlay capture. This method grants no authorization.
    /// A returned semaphore is authoritative even when readback fails: present
    /// must wait on it rather than consume the original wait_sems a second time.
    pub unsafe fn process_public_shot_present(
        &mut self,
        queue: VkQueue,
        image_index: u32,
        wait_sems: &[VkSemaphore],
        frame: Option<&Arc<Frame>>,
        tex_ops: Vec<TexOp>,
    ) -> (Option<VkSemaphore>, Option<Result<(u32, u32, Vec<u8>), ()>>) {
        self.submitted_overlay_draw = false;
        let slot = image_index as usize;
        if slot >= self.slots.len() || !self.can_copy_src || self.dd.cmd_copy_image_to_buffer.is_none() {
            return (None, Some(Err(())));
        }
        let Some(kind) = vk_pixel_kind(self.format) else { return (None, Some(Err(()))); };
        let Some(byte_len) = public_shot_bytes(kind, self.width, self.height) else { return (None, Some(Err(()))); };
        let Some(frame) = frame else { return (None, Some(Err(()))); };
        let Some(ids) = public_full_sets(&tex_ops) else { return (None, Some(Err(()))); };
        if !public_frame_complete(frame, self.width, self.height, |id| ids.contains(&id)) {
            return (None, Some(Err(())));
        }
        // Full sets only, never a shared atlas. All of this ticket's frees
        // are handled together after the same image's fence.
        let full_sets = tex_ops.into_iter().filter(|op| matches!(op, TexOp::Set(_))).collect();
        let scope = PublicTextureScope::new(self, slot);
        unsafe {
            scope.renderer.process_present_inner(
                queue, image_index, wait_sems, Some(frame), full_sets, true, Some((kind, byte_len)), false,
            )
        }
    }

    // Only after the actual public render pass is closed (its finalLayout is
    // PRESENT_SRC_KHR), copy the same swapchain image, return to PRESENT, and
    // publish the actual written readback buffer to the host. No second submit.
    unsafe fn record_public_shot_copy(
        &self, cmd: VkCommandBuffer, image: VkImage, bytes: usize,
    ) -> Option<GpuBuf> {
        let copy = self.dd.cmd_copy_image_to_buffer?;
        let buf = unsafe { self.create_host_buf(bytes, VK_BUFFER_USAGE_TRANSFER_DST_BIT) }?;
        let subrange = VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, baseMipLevel: 0, levelCount: 1,
            baseArrayLayer: 0, layerCount: 1,
        };
        let to_src = screenshot_to_src_barrier(image, subrange);
        unsafe {
            (self.dd.cmd_pipeline_barrier)(cmd, SCREENSHOT_TO_SRC_SRC_STAGE, SCREENSHOT_TO_SRC_DST_STAGE,
                0, 0, ptr::null(), 0, ptr::null(), 1, &to_src);
        }
        let region = VkBufferImageCopy {
            bufferOffset: 0, bufferRowLength: 0, bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D { width: self.width, height: self.height, depth: 1 },
        };
        unsafe { copy(cmd, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buf.buf, 1, &region) };
        let to_present = VkImageMemoryBarrier {
            sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, pNext: ptr::null(),
            srcAccessMask: VK_ACCESS_TRANSFER_READ_BIT, dstAccessMask: 0,
            oldLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, newLayout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
            srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED, dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
            image, subresourceRange: subrange,
        };
        let host = PublicShotBufferBarrier {
            sType: VK_STRUCTURE_TYPE_PUBLIC_SHOT_BUFFER_BARRIER, pNext: ptr::null(),
            srcAccessMask: VK_ACCESS_TRANSFER_WRITE_BIT, dstAccessMask: VK_ACCESS_PUBLIC_SHOT_HOST_READ_BIT,
            srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED, dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
            buffer: buf.buf, offset: 0, size: bytes as VkDeviceSize,
        };
        unsafe {
            (self.dd.cmd_pipeline_barrier)(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT | VK_PIPELINE_STAGE_PUBLIC_SHOT_HOST_BIT,
                0, 0, ptr::null(), 1, ptr::from_ref(&host).cast(), 1, &to_present);
        }
        Some(buf)
    }

    unsafe fn process_present_inner(
        &mut self,
        queue: VkQueue,
        image_index: u32,
        wait_sems: &[VkSemaphore],
        frame: Option<&Arc<Frame>>,
        tex_ops: Vec<TexOp>,
        take_shot: bool,
        public_after: Option<(PixelKind, usize)>,
        native_mesh_cache: bool,
    ) -> (Option<VkSemaphore>, Option<Result<(u32, u32, Vec<u8>), ()>>) {
        self.submitted_overlay_draw = false;
        let mut recorded_overlay_draw = false;
        let idx = image_index as usize;
        if idx >= self.slots.len() {
            return (None, take_shot.then_some(Err(())));
        }
        // A present with no drawable triangle must not wait/reset fences, re-record the
        // command buffer or consume the application's semaphores just to issue an empty pass.
        let frame = frame.filter(|f| frame_visible(f, self.width, self.height,
            |id| !tex_ops.is_empty() || self.textures.contains_key(&id)));
        let has_meshes = frame.is_some();
        if !has_meshes && tex_ops.is_empty() && !take_shot {
            return (None, None);
        }

        let fence = self.slots[idx].fence;
        let cmd = self.slots[idx].cmd;
        let fb = self.slots[idx].fb;
        let sw_image = self.slots[idx].image;
        let done_sem = self.slots[idx].done_sem;

        // Wait & reset only if a previous submit actually used this slot's fence.
        if self.slots[idx].fence_pending {
            if unsafe { (self.dd.wait_for_fences)(self.device, 1, &fence, VK_TRUE, 2_000_000_000) } != VK_SUCCESS {
                if native_mesh_cache { self.native_mesh_proof.clear(); }
                return (None, take_shot.then_some(Err(())));
            }
            if unsafe { (self.dd.reset_fences)(self.device, 1, &fence) } != VK_SUCCESS {
                if native_mesh_cache { self.native_mesh_proof.clear(); }
                return (None, take_shot.then_some(Err(())));
            }
            self.slots[idx].fence_pending = false;
        }

        // Reclaim staging buffers from this slot's completed frame and retired
        // textures once all pending slots referencing them have finished.
        let old_staging = std::mem::take(&mut self.slots[idx].staging);
        for b in old_staging {
            unsafe { self.destroy_buf(b) };
        }
        let min_pending = self
            .slots
            .iter()
            .filter(|s| s.fence_pending)
            .map(|s| s.last_submit_gen)
            .min_by(|a, b| (a.wrapping_sub(*b) as i64).cmp(&0));
        let mut ri = 0;
        while ri < self.retired_tex.len() {
            let safe = match min_pending {
                None => true,
                Some(min_gen) => (min_gen.wrapping_sub(self.retired_tex[ri].0) as i64) > 0,
            };
            if safe {
                let (_, t) = self.retired_tex.swap_remove(ri);
                unsafe { self.destroy_tex(t) };
            } else {
                ri += 1;
            }
        }

        if unsafe { (self.dd.reset_command_buffer)(cmd, 0) } != VK_SUCCESS {
            if native_mesh_cache { self.native_mesh_proof.clear(); }
            return (None, take_shot.then_some(Err(())));
        }
        let bi = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: ptr::null(),
        };
        if unsafe { (self.dd.begin_command_buffer)(cmd, &bi) } != VK_SUCCESS {
            if native_mesh_cache { self.native_mesh_proof.clear(); }
            return (None, take_shot.then_some(Err(())));
        }

        // 0. Capture swapchain image BEFORE drawing the overlay if requested.
        let mut capture: Option<(GpuBuf, PixelKind)> = None;
        let mut shot_early_err = false;
        if take_shot && public_after.is_none() {
            if let (true, Some(copy_fn), Some(kind)) = (self.can_copy_src, self.dd.cmd_copy_image_to_buffer, vk_pixel_kind(self.format)) {
                let bpp = if kind == PixelKind::Half { 8usize } else { 4usize };
                let byte_len = (self.width as usize).saturating_mul(self.height as usize).saturating_mul(bpp);
                if byte_len > 0 {
                    if let Some(buf) = unsafe { self.create_host_buf(byte_len, VK_BUFFER_USAGE_TRANSFER_DST_BIT) } {
                        let subrange = VkImageSubresourceRange {
                            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                            baseMipLevel: 0,
                            levelCount: 1,
                            baseArrayLayer: 0,
                            layerCount: 1,
                        };
                        let to_src = screenshot_to_src_barrier(sw_image, subrange);
                        unsafe {
                            (self.dd.cmd_pipeline_barrier)(
                                cmd,
                                SCREENSHOT_TO_SRC_SRC_STAGE,
                                SCREENSHOT_TO_SRC_DST_STAGE,
                                0,
                                0,
                                ptr::null(),
                                0,
                                ptr::null(),
                                1,
                                &to_src,
                            );
                        }
                        let region = VkBufferImageCopy {
                            bufferOffset: 0,
                            bufferRowLength: 0,
                            bufferImageHeight: 0,
                            imageSubresource: VkImageSubresourceLayers {
                                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                                mipLevel: 0,
                                baseArrayLayer: 0,
                                layerCount: 1,
                            },
                            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                            imageExtent: VkExtent3D { width: self.width, height: self.height, depth: 1 },
                        };
                        unsafe { copy_fn(cmd, sw_image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buf.buf, 1, &region) };
                        let to_present = VkImageMemoryBarrier {
                            sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                            pNext: ptr::null(),
                            srcAccessMask: VK_ACCESS_TRANSFER_READ_BIT,
                            dstAccessMask: VK_ACCESS_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
                            oldLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                            newLayout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                            srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                            dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                            image: sw_image,
                            subresourceRange: subrange,
                        };
                        unsafe {
                            (self.dd.cmd_pipeline_barrier)(
                                cmd,
                                VK_PIPELINE_STAGE_TRANSFER_BIT,
                                VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
                                0,
                                0,
                                ptr::null(),
                                0,
                                ptr::null(),
                                1,
                                &to_present,
                            );
                        }
                        capture = Some((buf, kind));
                    } else {
                        shot_early_err = true;
                    }
                } else {
                    shot_early_err = true;
                }
            } else {
                shot_early_err = true;
            }
        }

        // If capture failed and nothing else needs rendering, abort cleanly without submitting.
        if capture.is_none() && !has_meshes && tex_ops.is_empty() {
            let _ = unsafe { (self.dd.end_command_buffer)(cmd) };
            return (None, take_shot.then_some(Err(())));
        }

        // 1. Apply texture updates / frees
        let mut new_staging = Vec::new();
        let retire_gen = self.submit_gen.wrapping_add(1);
        for op in tex_ops {
            match op {
                TexOp::ClearAll => {
                    for (_, t) in self.textures.drain() {
                        self.retired_tex.push((retire_gen, t));
                    }
                }
                TexOp::Free(id) => {
                    if let Some(t) = self.textures.remove(&id) {
                        self.retired_tex.push((retire_gen, t));
                    }
                }
                TexOp::Set(ts) => {
                    let Some(expected) = (ts.size[0] as usize)
                        .checked_mul(ts.size[1] as usize)
                        .and_then(|px| px.checked_mul(4))
                    else {
                        continue;
                    };
                    if ts.size[0] == 0 || ts.size[1] == 0 || ts.rgba.len() != expected {
                        continue;
                    }
                    // Validate sub-rectangle bounds and prepare staging buffer
                    // BEFORE creating or replacing `self.textures` so a staging
                    // allocation/map failure never leaves an UNDEFINED texture.
                    if let Some([px, py]) = ts.pos {
                        let Some(existing) = self.textures.get(&ts.id) else { continue };
                        if !px.checked_add(ts.size[0]).is_some_and(|r| r <= existing.width)
                            || !py.checked_add(ts.size[1]).is_some_and(|b| b <= existing.height)
                        {
                            continue;
                        }
                    }
                    let Some(stg) = (unsafe { self.create_host_buf(ts.rgba.len(), VK_BUFFER_USAGE_TRANSFER_SRC_BIT) }) else {
                        continue;
                    };
                    let mut mapped: *mut c_void = ptr::null_mut();
                    let mapped_ok = unsafe { (self.dd.map_memory)(self.device, stg.mem, 0, ts.rgba.len() as VkDeviceSize, 0, &mut mapped) } == VK_SUCCESS;
                    if !mapped_ok || mapped.is_null() {
                        if mapped_ok { unsafe { (self.dd.unmap_memory)(self.device, stg.mem) }; }
                        unsafe { self.destroy_buf(stg) };
                        continue;
                    }
                    unsafe {
                        ptr::copy_nonoverlapping(ts.rgba.as_ptr(), mapped.cast::<u8>(), ts.rgba.len());
                        (self.dd.unmap_memory)(self.device, stg.mem);
                    }

                    let (old_layout, target_img) = match ts.pos {
                        Some(_) => (VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, self.textures[&ts.id].image),
                        None => {
                            let reuse = self.textures.get(&ts.id).is_some_and(|e| {
                                e.width == ts.size[0] && e.height == ts.size[1] && e.linear == ts.linear
                            });
                            if reuse {
                                (VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, self.textures[&ts.id].image)
                            } else {
                                let Some(tex) = (unsafe { self.create_texture(ts.size[0], ts.size[1], ts.linear) }) else {
                                    unsafe { self.destroy_buf(stg) };
                                    continue;
                                };
                                let img = tex.image;
                                if let Some(old) = self.textures.insert(ts.id, tex) {
                                    self.retired_tex.push((retire_gen, old));
                                }
                                (VK_IMAGE_LAYOUT_UNDEFINED, img)
                            }
                        }
                    };

                    let subrange = VkImageSubresourceRange {
                        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                        baseMipLevel: 0,
                        levelCount: 1,
                        baseArrayLayer: 0,
                        layerCount: 1,
                    };
                    let to_dst = VkImageMemoryBarrier {
                        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                        pNext: ptr::null(),
                        srcAccessMask: if old_layout == VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL {
                            VK_ACCESS_SHADER_READ_BIT
                        } else {
                            0
                        },
                        dstAccessMask: VK_ACCESS_TRANSFER_WRITE_BIT,
                        oldLayout: old_layout,
                        newLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                        srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                        dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                        image: target_img,
                        subresourceRange: subrange,
                    };
                    let src_stage = if old_layout == VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL {
                        VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT
                    } else {
                        VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT
                    };
                    unsafe {
                        (self.dd.cmd_pipeline_barrier)(
                            cmd,
                            src_stage,
                            VK_PIPELINE_STAGE_TRANSFER_BIT,
                            0,
                            0,
                            ptr::null(),
                            0,
                            ptr::null(),
                            1,
                            &to_dst,
                        );
                    }
                    let [ox, oy] = ts.pos.unwrap_or([0, 0]);
                    let region = VkBufferImageCopy {
                        bufferOffset: 0,
                        bufferRowLength: 0,
                        bufferImageHeight: 0,
                        imageSubresource: VkImageSubresourceLayers {
                            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                            mipLevel: 0,
                            baseArrayLayer: 0,
                            layerCount: 1,
                        },
                        imageOffset: VkOffset3D { x: ox as i32, y: oy as i32, z: 0 },
                        imageExtent: VkExtent3D { width: ts.size[0], height: ts.size[1], depth: 1 },
                    };
                    unsafe {
                        (self.dd.cmd_copy_buffer_to_image)(
                            cmd,
                            stg.buf,
                            target_img,
                            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                            1,
                            &region,
                        );
                    }
                    let to_read = VkImageMemoryBarrier {
                        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                        pNext: ptr::null(),
                        srcAccessMask: VK_ACCESS_TRANSFER_WRITE_BIT,
                        dstAccessMask: VK_ACCESS_SHADER_READ_BIT,
                        oldLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                        newLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                        srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                        dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                        image: target_img,
                        subresourceRange: subrange,
                    };
                    unsafe {
                        (self.dd.cmd_pipeline_barrier)(
                            cmd,
                            VK_PIPELINE_STAGE_TRANSFER_BIT,
                            VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
                            0,
                            0,
                            ptr::null(),
                            0,
                            ptr::null(),
                            1,
                            &to_read,
                        );
                    }
                    new_staging.push(stg);
                }
            }
        }
        self.slots[idx].staging = new_staging;

        // 2. Upload (only when frame changed) & draw meshes
        if let Some(frame) = frame.filter(|f| {
            let has = |id| self.textures.contains_key(&id);
            if public_after.is_some() {
                // A failed staging/texture allocation cannot silently capture
                // a subset of the requested public HUD.
                public_frame_complete(f, self.width, self.height, has)
            } else {
                frame_visible(f, self.width, self.height, has)
            }
        }) {
            let mesh_totals = if native_mesh_cache && public_after.is_none() {
                self.native_mesh_proof.totals(frame)
            } else {
                validate_mesh_totals(frame)
            };
            if let Some((total_vbytes, total_ibytes)) = mesh_totals
                && total_vbytes > 0
                && total_ibytes > 0
            {
                let mut vb_opt = self.slots[idx].vb.take();
                let mut ib_opt = self.slots[idx].ib.take();

                let mut grew = false;
                if vb_opt.as_ref().is_none_or(|b| b.cap < total_vbytes) {
                    if let Some(cap) = total_vbytes.checked_next_power_of_two() {
                        if let Some(old) = vb_opt.take() {
                            unsafe { self.destroy_buf(old) };
                        }
                        vb_opt = unsafe { self.create_host_buf(cap, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT) };
                        grew = true;
                    } else {
                        vb_opt = None;
                    }
                }
                if ib_opt.as_ref().is_none_or(|b| b.cap < total_ibytes) {
                    if let Some(cap) = total_ibytes.checked_next_power_of_two() {
                        if let Some(old) = ib_opt.take() {
                            unsafe { self.destroy_buf(old) };
                        }
                        ib_opt = unsafe { self.create_host_buf(cap, VK_BUFFER_USAGE_INDEX_BUFFER_BIT) };
                        grew = true;
                    } else {
                        ib_opt = None;
                    }
                }

                if let (Some(vb), Some(ib)) = (vb_opt.as_ref(), ib_opt.as_ref()) {
                    let same = !grew && self.slots[idx].uploaded.as_ref().is_some_and(|u| Arc::ptr_eq(u, frame));
                    let mut ready = same;
                    if !same {
                        let mut vmap: *mut c_void = ptr::null_mut();
                        let mut imap: *mut c_void = ptr::null_mut();
                        let v_ok = unsafe { (self.dd.map_memory)(self.device, vb.mem, 0, total_vbytes as VkDeviceSize, 0, &mut vmap) } == VK_SUCCESS;
                        let i_ok = v_ok && !vmap.is_null() && unsafe {
                            (self.dd.map_memory)(self.device, ib.mem, 0, total_ibytes as VkDeviceSize, 0, &mut imap) == VK_SUCCESS
                        };
                        if v_ok && i_ok && !vmap.is_null() && !imap.is_null() {
                            let mut voff = 0usize;
                            let mut ioff = 0usize;
                            for m in &frame.meshes {
                                if !m.vertices.is_empty() {
                                    unsafe { ptr::copy_nonoverlapping(m.vertices.as_ptr(), vmap.cast::<u8>().add(voff), m.vertices.len()) };
                                    voff += m.vertices.len();
                                }
                                if !m.indices.is_empty() {
                                    let bytes = m.indices.len() * 4;
                                    unsafe { ptr::copy_nonoverlapping(m.indices.as_ptr().cast::<u8>(), imap.cast::<u8>().add(ioff), bytes) };
                                    ioff += bytes;
                                }
                            }
                            unsafe {
                                (self.dd.unmap_memory)(self.device, vb.mem);
                                (self.dd.unmap_memory)(self.device, ib.mem);
                            }
                            self.slots[idx].uploaded = Some(Arc::clone(frame));
                            ready = true;
                        } else {
                            if v_ok { unsafe { (self.dd.unmap_memory)(self.device, vb.mem) }; }
                            if i_ok { unsafe { (self.dd.unmap_memory)(self.device, ib.mem) }; }
                            self.slots[idx].uploaded = None;
                            if native_mesh_cache { self.native_mesh_proof.clear(); }
                        }
                    }

                    if ready {
                        let rp_bi = VkRenderPassBeginInfo {
                            sType: VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                            pNext: ptr::null(),
                            renderPass: self.render_pass,
                            framebuffer: fb,
                            renderArea: VkRect2D {
                                offset: VkOffset2D { x: 0, y: 0 },
                                extent: VkExtent2D { width: self.width, height: self.height },
                            },
                            clearValueCount: 0,
                            pClearValues: ptr::null(),
                        };
                        let vp = VkViewport {
                            x: 0.0,
                            y: 0.0,
                            width: self.width as f32,
                            height: self.height as f32,
                            minDepth: 0.0,
                            maxDepth: 1.0,
                        };
                        let ppp = frame.pixels_per_point.max(0.1);
                        let pc = [
                            self.width as f32 / ppp,
                            self.height as f32 / ppp,
                            if self.linear_out { 1.0f32 } else { 0.0f32 },
                        ];
                        let zero_off: VkDeviceSize = 0;

                        unsafe {
                            (self.dd.cmd_begin_render_pass)(cmd, &rp_bi, VK_SUBPASS_CONTENTS_INLINE);
                            (self.dd.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, self.pipeline);
                            (self.dd.cmd_set_viewport)(cmd, 0, 1, &vp);
                            (self.dd.cmd_push_constants)(
                                cmd,
                                self.pipe_layout,
                                VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT,
                                0,
                                12,
                                pc.as_ptr().cast(),
                            );
                            (self.dd.cmd_bind_vertex_buffers)(cmd, 0, 1, &vb.buf, &zero_off);
                            (self.dd.cmd_bind_index_buffer)(cmd, ib.buf, 0, VK_INDEX_TYPE_UINT32);
                        }

                        let mut vtx_base = 0i32;
                        let mut idx_base = 0u32;
                        for m in &frame.meshes {
                            let vcount = (m.vertices.len() / VERTEX_SIZE) as i32;
                            let icount = m.indices.len() as u32;
                            if vcount > 0 && icount > 0 {
                                if let Some(tex) = self.textures.get(&m.texture) {
                                    if let Some(sc) = visible_scissor(m.clip, frame.pixels_per_point, self.width, self.height) {
                                        unsafe {
                                            (self.dd.cmd_set_scissor)(cmd, 0, 1, &sc);
                                            (self.dd.cmd_bind_descriptor_sets)(
                                                cmd,
                                                VK_PIPELINE_BIND_POINT_GRAPHICS,
                                                self.pipe_layout,
                                                0,
                                                1,
                                                &tex.set,
                                                0,
                                                ptr::null(),
                                            );
                                            (self.dd.cmd_draw_indexed)(cmd, icount, 1, idx_base, vtx_base, 0);
                                            recorded_overlay_draw = true;
                                        }
                                    }
                                }
                            }
                            vtx_base += vcount;
                            idx_base += icount;
                        }
                        unsafe { (self.dd.cmd_end_render_pass)(cmd) };
                    }
                }
                self.slots[idx].vb = vb_opt;
                self.slots[idx].ib = ib_opt;
            }
        }

        if let Some((kind, bytes)) = public_after {
            if !recorded_overlay_draw {
                // Texture work or a begun-but-empty render pass is not a
                // public HUD draw. Discard this unsubmitted command buffer.
                let _ = unsafe { (self.dd.end_command_buffer)(cmd) };
                return (None, Some(Err(())));
            }
            if let Some(buf) = unsafe { self.record_public_shot_copy(cmd, sw_image, bytes) } {
                capture = Some((buf, kind));
            } else {
                // A real draw is still presented with a chained semaphore,
                // but there is no capture or fallback success.
                shot_early_err = true;
            }
        }

        if unsafe { (self.dd.end_command_buffer)(cmd) } != VK_SUCCESS {
            if native_mesh_cache { self.native_mesh_proof.clear(); }
            if let Some((buf, _)) = capture {
                unsafe { self.destroy_buf(buf) };
            }
            return (None, take_shot.then_some(Err(())));
        }

        const STAGE_MASK: VkFlags = SUBMIT_WAIT_STAGE_MASK;
        let wait_stages_stack = [STAGE_MASK; 8];
        let wait_stages_heap: Vec<VkFlags>;
        let wait_stages_ptr = if wait_sems.is_empty() {
            ptr::null()
        } else if wait_sems.len() <= wait_stages_stack.len() {
            wait_stages_stack.as_ptr()
        } else {
            wait_stages_heap = vec![STAGE_MASK; wait_sems.len()];
            wait_stages_heap.as_ptr()
        };
        let submit = VkSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO,
            pNext: ptr::null(),
            waitSemaphoreCount: wait_sems.len() as u32,
            pWaitSemaphores: if wait_sems.is_empty() { ptr::null() } else { wait_sems.as_ptr() },
            pWaitDstStageMask: wait_stages_ptr,
            commandBufferCount: 1,
            pCommandBuffers: &cmd,
            signalSemaphoreCount: 1,
            pSignalSemaphores: &done_sem,
        };
        if unsafe { (self.dd.queue_submit)(queue, 1, &submit, fence) } != VK_SUCCESS {
            if native_mesh_cache { self.native_mesh_proof.clear(); }
            if let Some((buf, _)) = capture {
                unsafe { self.destroy_buf(buf) };
            }
            return (None, take_shot.then_some(Err(())));
        }
        self.submitted_overlay_draw = recorded_overlay_draw;
        self.submit_gen = self.submit_gen.wrapping_add(1);
        self.slots[idx].last_submit_gen = self.submit_gen;
        self.slots[idx].fence_pending = true;
        // The hook forwards this semaphore to present on this same queue under the entry lock.
        self.slots[idx].last_present_queue = queue;

        let shot_res = if let Some((buf, kind)) = capture {
            let mut rgb_res = Err(());
            if unsafe { (self.dd.wait_for_fences)(self.device, 1, &fence, VK_TRUE, 2_000_000_000) } == VK_SUCCESS {
                let mut mapped: *mut c_void = ptr::null_mut();
                let read_len = public_after.map_or(buf.cap, |(_, bytes)| bytes);
                let map_ok = read_len <= buf.cap && unsafe {
                    (self.dd.map_memory)(self.device, buf.mem, 0, read_len as VkDeviceSize, 0, &mut mapped) == VK_SUCCESS
                };
                if map_ok && !mapped.is_null() {
                    let slice = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), read_len) };
                    let rgb = vk_pixels_to_rgb(kind, slice, self.width, self.height);
                    if public_after.is_none() || (recorded_overlay_draw &&
                        (self.width as usize).checked_mul(self.height as usize).and_then(|n| n.checked_mul(3)) == Some(rgb.len()))
                    {
                        rgb_res = Ok((self.width, self.height, rgb));
                    }
                }
                if map_ok { unsafe { (self.dd.unmap_memory)(self.device, buf.mem) }; }
                unsafe { self.destroy_buf(buf) };
            } else {
                // Fence timed out or failed: GPU copy may still be in flight,
                // so keep `buf` alive until this slot's fence signals.
                if native_mesh_cache { self.native_mesh_proof.clear(); }
                self.slots[idx].staging.push(buf);
            }
            Some(rgb_res)
        } else if shot_early_err {
            Some(Err(()))
        } else {
            None
        };

        (Some(done_sem), shot_res)
    }

    pub fn destroy(&mut self) {
        self.native_mesh_proof.clear();
        unsafe {
            // A submit fence covers command buffers, not a later present's wait on done_sem.
            // Drain the exact queues that used these slots; do not idle the whole device.
            let pending_fences: Vec<VkFence> = self
                .slots
                .iter()
                .filter(|s| s.fence_pending && s.fence != 0)
                .map(|s| s.fence)
                .collect();
            if !pending_fences.is_empty() {
                let wait_res = (self.dd.wait_for_fences)(
                    self.device,
                    pending_fences.len() as u32,
                    pending_fences.as_ptr(),
                    VK_TRUE,
                    DESTROY_FENCE_WAIT_NS,
                );
                if wait_res != VK_SUCCESS && wait_res != VK_TIMEOUT && wait_res != VK_ERROR_DEVICE_LOST {
                    // Still drain all known queues before attempting to release handles.
                    eprintln!("Aurora overlay: wait for teardown fences returned {wait_res}");
                }
            }
            let mut queues = Vec::new();
            for slot in &self.slots {
                let queue = slot.last_present_queue;
                if !queue.is_null() && !queues.contains(&queue) {
                    queues.push(queue);
                }
            }
            for queue in queues {
                let res = super::layer::with_queue(queue, || (self.dd.queue_wait_idle)(queue));
                if res != VK_SUCCESS && res != VK_ERROR_DEVICE_LOST {
                    // No proof the semaphore is idle. Prefer leaving Vulkan children to device
                    // destruction over freeing an in-use object on an exceptional driver error.
                    eprintln!("Aurora overlay: cannot drain present queue ({res}); retaining handles");
                    return;
                }
            }
            let slots = std::mem::take(&mut self.slots);
            for mut slot in slots {
                for b in slot.staging {
                    self.destroy_buf(b);
                }
                if let Some(b) = slot.vb {
                    self.destroy_buf(b);
                }
                if let Some(b) = slot.ib {
                    self.destroy_buf(b);
                }
                let done_sem = std::mem::take(&mut slot.done_sem);
                if done_sem != 0 {
                    (self.dd.destroy_semaphore)(self.device, done_sem, ptr::null());
                }
                let fence = std::mem::take(&mut slot.fence);
                if fence != 0 {
                    (self.dd.destroy_fence)(self.device, fence, ptr::null());
                }
                let fb = std::mem::take(&mut slot.fb);
                if fb != 0 {
                    (self.dd.destroy_framebuffer)(self.device, fb, ptr::null());
                }
                let view = std::mem::take(&mut slot.view);
                if view != 0 {
                    (self.dd.destroy_image_view)(self.device, view, ptr::null());
                }
            }
            let textures = std::mem::take(&mut self.textures);
            for (_, t) in textures {
                self.destroy_tex(t);
            }
            let retired = std::mem::take(&mut self.retired_tex);
            for (_, t) in retired {
                self.destroy_tex(t);
            }
            if self.pipeline != 0 {
                (self.dd.destroy_pipeline)(self.device, self.pipeline, ptr::null());
                self.pipeline = 0;
            }
            if self.pipe_layout != 0 {
                (self.dd.destroy_pipeline_layout)(self.device, self.pipe_layout, ptr::null());
                self.pipe_layout = 0;
            }
            if self.sampler_nearest != 0 {
                (self.dd.destroy_sampler)(self.device, self.sampler_nearest, ptr::null());
                self.sampler_nearest = 0;
            }
            if self.sampler_linear != 0 {
                (self.dd.destroy_sampler)(self.device, self.sampler_linear, ptr::null());
                self.sampler_linear = 0;
            }
            if self.ds_pool != 0 {
                (self.dd.destroy_descriptor_pool)(self.device, self.ds_pool, ptr::null());
                self.ds_pool = 0;
            }
            if self.ds_layout != 0 {
                (self.dd.destroy_descriptor_set_layout)(self.device, self.ds_layout, ptr::null());
                self.ds_layout = 0;
            }
            if self.render_pass != 0 {
                (self.dd.destroy_render_pass)(self.device, self.render_pass, ptr::null());
                self.render_pass = 0;
            }
            if self.cmd_pool != 0 {
                (self.dd.destroy_command_pool)(self.device, self.cmd_pool, ptr::null());
                self.cmd_pool = 0;
            }
        }
    }
}

impl Drop for OverlayRenderer {
    fn drop(&mut self) {
        self.destroy();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::ffi::c_char;
    use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

    pub(crate) struct MockCounters {
        wait_result: AtomicI32,
        wait_calls: AtomicU32,
        last_wait_timeout: AtomicU64,
        pub(crate) queue_waits: AtomicU32,
        freed_before_idle: AtomicU32,
        pub(crate) destroy_calls: AtomicU32,
        free_ds_calls: AtomicU32,
    }

    impl MockCounters {
        pub(crate) fn new(wait_result: VkResult) -> Self {
            Self {
                wait_result: AtomicI32::new(wait_result),
                wait_calls: AtomicU32::new(0),
                last_wait_timeout: AtomicU64::new(0),
                queue_waits: AtomicU32::new(0),
                freed_before_idle: AtomicU32::new(0),
                destroy_calls: AtomicU32::new(0),
                free_ds_calls: AtomicU32::new(0),
            }
        }
    }

    unsafe fn counters(dev: VkDevice) -> &'static MockCounters {
        unsafe { &*(dev as *const MockCounters) }
    }

    unsafe extern "C" fn stub_gdpa(_: VkDevice, _: *const c_char) -> PFN_vkVoidFunction { None }
    unsafe extern "C" fn stub_destroy_dev(_: VkDevice, _: *const c_void) {}
    unsafe extern "C" fn stub_get_queue(_: VkDevice, _: u32, _: u32, _: *mut VkQueue) {}
    unsafe extern "C" fn stub_queue_submit(_: VkQueue, _: u32, _: *const VkSubmitInfo, _: VkFence) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_dev_wait_idle(_: VkDevice) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_u64_cp(_: VkDevice, _: *const VkCommandPoolCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_alloc_cb(_: VkDevice, _: *const VkCommandBufferAllocateInfo, _: *mut VkCommandBuffer) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_begin_cb(_: VkCommandBuffer, _: *const VkCommandBufferBeginInfo) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_end_cb(_: VkCommandBuffer) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_reset_cb(_: VkCommandBuffer, _: VkFlags) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_sem(_: VkDevice, _: *const VkSemaphoreCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_fence(_: VkDevice, _: *const VkFenceCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_reset_fences(_: VkDevice, _: u32, _: *const VkFence) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_img(_: VkDevice, _: *const VkImageCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_mem_req(_: VkDevice, _: u64, _: *mut VkMemoryRequirements) {}
    unsafe extern "C" fn stub_bind_mem(_: VkDevice, _: u64, _: VkDeviceMemory, _: VkDeviceSize) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_iv(_: VkDevice, _: *const VkImageViewCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_buf(_: VkDevice, _: *const VkBufferCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_alloc_mem(_: VkDevice, _: *const VkMemoryAllocateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_map_mem(_: VkDevice, _: VkDeviceMemory, _: VkDeviceSize, _: VkDeviceSize, _: VkFlags, _: *mut *mut c_void) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_unmap_mem(_: VkDevice, _: VkDeviceMemory) {}
    unsafe extern "C" fn stub_create_sm(_: VkDevice, _: *const VkShaderModuleCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_rp(_: VkDevice, _: *const VkRenderPassCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_fb(_: VkDevice, _: *const VkFramebufferCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_dsl(_: VkDevice, _: *const VkDescriptorSetLayoutCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_dp(_: VkDevice, _: *const VkDescriptorPoolCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_alloc_ds(_: VkDevice, _: *const VkDescriptorSetAllocateInfo, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_update_ds(_: VkDevice, _: u32, _: *const VkWriteDescriptorSet, _: u32, _: *const c_void) {}
    unsafe extern "C" fn stub_create_sampler(_: VkDevice, _: *const VkSamplerCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_pl(_: VkDevice, _: *const VkPipelineLayoutCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_create_gp(_: VkDevice, _: u64, _: u32, _: *const VkGraphicsPipelineCreateInfo, _: *const c_void, _: *mut u64) -> VkResult { VK_SUCCESS }
    unsafe extern "C" fn stub_barrier(_: VkCommandBuffer, _: VkFlags, _: VkFlags, _: VkFlags, _: u32, _: *const c_void, _: u32, _: *const c_void, _: u32, _: *const VkImageMemoryBarrier) {}
    unsafe extern "C" fn stub_copy_b2i(_: VkCommandBuffer, _: VkBuffer, _: VkImage, _: i32, _: u32, _: *const VkBufferImageCopy) {}
    unsafe extern "C" fn stub_begin_rp(_: VkCommandBuffer, _: *const VkRenderPassBeginInfo, _: i32) {}
    unsafe extern "C" fn stub_end_rp(_: VkCommandBuffer) {}
    unsafe extern "C" fn stub_bind_pipe(_: VkCommandBuffer, _: i32, _: VkPipeline) {}
    unsafe extern "C" fn stub_set_vp(_: VkCommandBuffer, _: u32, _: u32, _: *const VkViewport) {}
    unsafe extern "C" fn stub_set_sc(_: VkCommandBuffer, _: u32, _: u32, _: *const VkRect2D) {}
    unsafe extern "C" fn stub_push_const(_: VkCommandBuffer, _: VkPipelineLayout, _: VkFlags, _: u32, _: u32, _: *const c_void) {}
    unsafe extern "C" fn stub_bind_vb(_: VkCommandBuffer, _: u32, _: u32, _: *const VkBuffer, _: *const VkDeviceSize) {}
    unsafe extern "C" fn stub_bind_ib(_: VkCommandBuffer, _: VkBuffer, _: VkDeviceSize, _: i32) {}
    unsafe extern "C" fn stub_bind_ds(_: VkCommandBuffer, _: i32, _: VkPipelineLayout, _: u32, _: u32, _: *const VkDescriptorSet, _: u32, _: *const u32) {}
    unsafe extern "C" fn stub_draw_idx(_: VkCommandBuffer, _: u32, _: u32, _: u32, _: i32, _: u32) {}

    unsafe extern "C" fn mock_wait_fences(dev: VkDevice, _count: u32, _fences: *const VkFence, _wait_all: VkBool32, timeout: u64) -> VkResult {
        let c = unsafe { counters(dev) };
        c.wait_calls.fetch_add(1, Ordering::Relaxed);
        c.last_wait_timeout.store(timeout, Ordering::Relaxed);
        c.wait_result.load(Ordering::Relaxed)
    }

    unsafe extern "C" fn mock_queue_wait_idle(q: VkQueue) -> VkResult {
        let c = unsafe { counters(q) };
        c.queue_waits.fetch_add(1, Ordering::Relaxed);
        if c.wait_result.load(Ordering::Relaxed) == VK_ERROR_DEVICE_LOST { VK_ERROR_DEVICE_LOST } else { VK_SUCCESS }
    }

    unsafe extern "C" fn mock_destroy_handle(dev: VkDevice, handle: u64, _: *const c_void) {
        assert_ne!(handle, 0, "must never destroy a zeroed handle");
        let c = unsafe { counters(dev) };
        if c.queue_waits.load(Ordering::Relaxed) == 0 {
            c.freed_before_idle.fetch_add(1, Ordering::Relaxed);
        }
        c.destroy_calls.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn mock_free_ds(dev: VkDevice, pool: VkDescriptorPool, count: u32, _sets: *const VkDescriptorSet) -> VkResult {
        assert_ne!(pool, 0, "must never free descriptor sets from a zeroed pool");
        let c = unsafe { counters(dev) };
        c.free_ds_calls.fetch_add(count, Ordering::Relaxed);
        VK_SUCCESS
    }

    pub(crate) fn mock_dispatch() -> DeviceDispatch {
        DeviceDispatch {
            get_device_proc_addr: stub_gdpa,
            destroy_device: stub_destroy_dev,
            get_device_queue: stub_get_queue,
            get_device_queue2: None,
            create_swapchain: None,
            destroy_swapchain: None,
            get_swapchain_images: None,
            queue_present: None,
            queue_submit: stub_queue_submit,
            queue_wait_idle: mock_queue_wait_idle,
            device_wait_idle: stub_dev_wait_idle,
            create_command_pool: stub_create_u64_cp,
            destroy_command_pool: mock_destroy_handle,
            allocate_command_buffers: stub_alloc_cb,
            begin_command_buffer: stub_begin_cb,
            end_command_buffer: stub_end_cb,
            reset_command_buffer: stub_reset_cb,
            create_semaphore: stub_create_sem,
            destroy_semaphore: mock_destroy_handle,
            create_fence: stub_create_fence,
            destroy_fence: mock_destroy_handle,
            wait_for_fences: mock_wait_fences,
            reset_fences: stub_reset_fences,
            create_image: stub_create_img,
            destroy_image: mock_destroy_handle,
            get_image_memory_requirements: stub_mem_req,
            bind_image_memory: stub_bind_mem,
            create_image_view: stub_create_iv,
            destroy_image_view: mock_destroy_handle,
            create_buffer: stub_create_buf,
            destroy_buffer: mock_destroy_handle,
            get_buffer_memory_requirements: stub_mem_req,
            bind_buffer_memory: stub_bind_mem,
            allocate_memory: stub_alloc_mem,
            free_memory: mock_destroy_handle,
            map_memory: stub_map_mem,
            unmap_memory: stub_unmap_mem,
            create_shader_module: stub_create_sm,
            destroy_shader_module: mock_destroy_handle,
            create_render_pass: stub_create_rp,
            destroy_render_pass: mock_destroy_handle,
            create_framebuffer: stub_create_fb,
            destroy_framebuffer: mock_destroy_handle,
            create_descriptor_set_layout: stub_create_dsl,
            destroy_descriptor_set_layout: mock_destroy_handle,
            create_descriptor_pool: stub_create_dp,
            destroy_descriptor_pool: mock_destroy_handle,
            allocate_descriptor_sets: stub_alloc_ds,
            free_descriptor_sets: mock_free_ds,
            update_descriptor_sets: stub_update_ds,
            create_sampler: stub_create_sampler,
            destroy_sampler: mock_destroy_handle,
            create_pipeline_layout: stub_create_pl,
            destroy_pipeline_layout: mock_destroy_handle,
            create_graphics_pipelines: stub_create_gp,
            destroy_pipeline: mock_destroy_handle,
            cmd_pipeline_barrier: stub_barrier,
            cmd_copy_buffer_to_image: stub_copy_b2i,
            cmd_copy_image_to_buffer: None,
            cmd_begin_render_pass: stub_begin_rp,
            cmd_end_render_pass: stub_end_rp,
            cmd_bind_pipeline: stub_bind_pipe,
            cmd_set_viewport: stub_set_vp,
            cmd_set_scissor: stub_set_sc,
            cmd_push_constants: stub_push_const,
            cmd_bind_vertex_buffers: stub_bind_vb,
            cmd_bind_index_buffer: stub_bind_ib,
            cmd_bind_descriptor_sets: stub_bind_ds,
            cmd_draw_indexed: stub_draw_idx,
        }
    }

    pub(crate) fn mock_renderer(c: &MockCounters) -> OverlayRenderer {
        let mut textures = HashMap::new();
        textures.insert(
            0,
            Texture { image: 101, mem: 102, view: 103, set: 104, width: 16, height: 16, linear: true },
        );
        OverlayRenderer {
            queue_family: 0,
            device: (c as *const MockCounters) as VkDevice,
            dd: mock_dispatch(),
            mem_props: VkPhysicalDeviceMemoryProperties::default(),
            format: VK_FORMAT_B8G8R8A8_SRGB,
            can_copy_src: true,
            width: 1280,
            height: 720,
            linear_out: true,
            cmd_pool: 1,
            render_pass: 2,
            ds_layout: 3,
            ds_pool: 4,
            sampler_linear: 5,
            sampler_nearest: 6,
            pipe_layout: 7,
            pipeline: 8,
            slots: vec![FrameSlot {
                image: 20,
                view: 21,
                fb: 22,
                cmd: ptr::null_mut(),
                fence: 23,
                fence_pending: true,
                last_submit_gen: 1,
                done_sem: 24,
                last_present_queue: (c as *const MockCounters) as VkQueue,
                vb: Some(GpuBuf { buf: 25, mem: 26, cap: 256 }),
                ib: None,
                uploaded: None,
                staging: vec![GpuBuf { buf: 27, mem: 28, cap: 256 }],
            }],
            textures,
            submit_gen: 1,
            submitted_overlay_draw: false,
            native_mesh_proof: NativeMeshProof::default(),
            retired_tex: vec![(
                1,
                Texture { image: 201, mem: 202, view: 203, set: 204, width: 8, height: 8, linear: false },
            )],
        }
    }

    #[test]
    fn w31a_rebuild_never_publishes_a_partial_image_list() {
        let mut fills = 0;
        let images = enumerate_images(|n, dst| {
            if dst.is_null() { *n = if fills == 0 { 1 } else { 2 }; return VK_SUCCESS; }
            fills += 1;
            if fills == 1 { unsafe { dst.write(11) }; return 5; }
            unsafe { dst.write(21); dst.add(1).write(22); }
            VK_SUCCESS
        });
        assert_eq!(images, Some(vec![21, 22]));
        assert!(enumerate_images(|_, _| VK_ERROR_OUT_OF_DATE_KHR).is_none());
        assert!(enumerate_images(|n, p| { *n = 1; if p.is_null() { VK_SUCCESS } else { 5 } }).is_none());
        assert!(enumerate_images(|n, _| { *n = 0; VK_SUCCESS }).is_none());
    }

    #[test]
    fn w31a_idle_clipped_and_missing_texture_frames_bypass_gpu_work() {
        let c = MockCounters::new(VK_SUCCESS);
        let mut r = mock_renderer(&c);
        let make = |clip, scale, tex| Arc::new(Frame {
            pixels_per_point: scale,
            meshes: vec![crate::wire::Mesh { clip, texture: tex, vertices: vec![0; VERTEX_SIZE * 3], indices: vec![0, 1, 2] }],
        });
        for frame in [
            make([0.0, 0.0, 0.0, 1.0], 1.0, 0), make([1280.0, 720.0, 1400.0, 800.0], 1.0, 0),
            make([1.0, 1.0, 2.0, 2.0], f32::NAN, 0), make([0.0, 0.0, 8.0, 8.0], 1.5, 99),
        ] {
            assert_eq!(unsafe { r.process_present(ptr::null_mut(), 0, &[], Some(&frame), vec![], false) }, (None, None));
        }
        assert_eq!(c.wait_calls.load(Ordering::Relaxed), 0);
        let clip = [600.0, 0.0, 800.0, 100.0];
        let sc = visible_scissor(clip, 1.5, 1000, 720).unwrap();
        assert_eq!((sc.offset.x, sc.extent.width), (900, 100));
        assert!(visible_scissor(clip, 1.5, 800, 720).is_none());
        assert!(visible_scissor(clip, 1.0, 800, 720).is_some());
    }

    #[test]
    fn w33_int05_only_accepted_indexed_submit_reports_overlay_draw() {
        unsafe extern "C" fn reject_submit(
            _: VkQueue,
            _: u32,
            _: *const VkSubmitInfo,
            _: VkFence,
        ) -> VkResult {
            VK_ERROR_DEVICE_LOST
        }

        let counters = MockCounters::new(VK_SUCCESS);
        let mut renderer = mock_renderer(&counters);
        let queue = (&counters as *const MockCounters) as VkQueue;
        let frame = Arc::new(Frame {
            pixels_per_point: 1.0,
            meshes: vec![crate::wire::Mesh {
                clip: [0.0, 0.0, 8.0, 8.0],
                texture: 0,
                vertices: vec![0; VERTEX_SIZE * 3],
                indices: vec![0, 1, 2],
            }],
        });
        // Seed the already-uploaded synthetic mesh; no real Vulkan memory is mapped.
        renderer.slots[0].uploaded = Some(Arc::clone(&frame));
        renderer.slots[0].ib = Some(GpuBuf { buf: 29, mem: 30, cap: 256 });
        assert!(!renderer.submitted_overlay_draw());

        let (done, _) = unsafe { renderer.process_present(queue, 0, &[], Some(&frame), vec![], false) };
        assert_eq!(done, Some(24));
        assert!(renderer.submitted_overlay_draw());

        renderer.dd.queue_submit = reject_submit;
        assert_eq!(
            unsafe { renderer.process_present(queue, 0, &[], Some(&frame), vec![], false) },
            (None, None),
        );
        assert!(!renderer.submitted_overlay_draw());

        renderer.dd.queue_submit = stub_queue_submit;
        let (done, _) = unsafe { renderer.process_present(queue, 0, &[], Some(&frame), vec![], false) };
        assert_eq!(done, Some(24));
        assert!(renderer.submitted_overlay_draw());
        assert_eq!(
            unsafe { renderer.process_present(queue, 0, &[], None, vec![], false) },
            (None, None),
        );
        assert!(!renderer.submitted_overlay_draw());
    }


    fn m29i_mesh_frame(indices: Vec<u32>) -> Arc<Frame> {
        Arc::new(Frame {
            pixels_per_point: 1.0,
            meshes: vec![crate::wire::Mesh {
                clip: [10.0, 10.0, 20.0, 20.0], texture: 0,
                vertices: vec![0; VERTEX_SIZE * 3], indices,
            }],
        })
    }

    fn m29i_seed_mesh_slot(r: &mut OverlayRenderer, f: &Arc<Frame>) {
        r.slots[0].uploaded = Some(Arc::clone(f));
        r.slots[0].ib = Some(GpuBuf { buf: 29, mem: 30, cap: 256 });
    }

    #[test]
    fn w53_m29i_native_arc_mesh_proof_once_across_present_images_and_rejects_new_bad_indices() {
        let c = MockCounters::new(VK_SUCCESS);
        let q = (&c as *const MockCounters) as VkQueue;
        let mut r = mock_renderer(&c);
        let f = m29i_mesh_frame(vec![0, 1, 2, 2, 1, 0, 0, 2, 1]);
        m29i_seed_mesh_slot(&mut r, &f);
        // Different image-local uploads and semaphores share only the proof.
        r.slots.push(FrameSlot {
            image: 31, view: 32, fb: 33, cmd: ptr::null_mut(), fence: 34,
            fence_pending: false, last_submit_gen: 0, done_sem: 35,
            last_present_queue: ptr::null_mut(),
            vb: Some(GpuBuf { buf: 36, mem: 37, cap: 256 }),
            ib: Some(GpuBuf { buf: 38, mem: 39, cap: 256 }),
            uploaded: Some(Arc::clone(&f)), staging: Vec::new(),
        });
        for image in [0u32, 1, 0, 1] {
            let identical = Arc::clone(&f);
            let (done, shot) = unsafe { r.process_native_present(q, image, &[], Some(&identical), vec![], false) };
            assert_eq!(done, Some(if image == 0 { 24 } else { 35 }));
            assert!(shot.is_none() && r.submitted_overlay_draw());
        }
        assert_eq!(r.native_mesh_proof.full_validations, 1);
        assert_eq!(r.native_mesh_proof.last.as_ref().unwrap().1, Some((VERTEX_SIZE * 3, 36)));

        // Equal lengths do not prove index validity. The bad allocation
        // preserves the pre-existing no-draw submit, but never an indexed draw.
        let bad = m29i_mesh_frame(vec![0, 1, 2, 2, 1, 0, 0, 2, 3]);
        assert!(!Arc::ptr_eq(&bad, &f));
        assert_eq!(bad.meshes[0].indices.len(), f.meshes[0].indices.len());
        for _ in 0..2 {
            let (done, shot) = unsafe { r.process_native_present(q, 0, &[], Some(&bad), vec![], false) };
            assert_eq!(done, Some(24));
            assert!(shot.is_none() && !r.submitted_overlay_draw());
        }
        assert_eq!(r.native_mesh_proof.full_validations, 2);
        assert_eq!(r.native_mesh_proof.last.as_ref().unwrap().1, None);
        assert!(Arc::ptr_eq(r.slots[0].uploaded.as_ref().unwrap(), &f));
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }.0, Some(24));
        assert!(r.submitted_overlay_draw());
        assert_eq!(r.native_mesh_proof.full_validations, 3);

        let mut proof = NativeMeshProof::default();
        let ephemeral = m29i_mesh_frame(vec![0, 1, 2]);
        assert_eq!(proof.totals(&ephemeral), Some((VERTEX_SIZE * 3, 12)));
        assert_eq!(Arc::strong_count(&ephemeral), 1);
        drop(ephemeral);
        assert!(proof.last.as_ref().unwrap().0.upgrade().is_none());
        let next = m29i_mesh_frame(vec![0, 1, 3]);
        assert_eq!(proof.totals(&next), None);
        assert_eq!(proof.full_validations, 2);
        let malformed = Arc::new(Frame {
            pixels_per_point: 1.0,
            meshes: vec![crate::wire::Mesh {
                clip: [10.0, 10.0, 20.0, 20.0], texture: 0,
                vertices: vec![0; VERTEX_SIZE * 3 + 1], indices: vec![0, 1, 2],
            }],
        });
        assert_eq!(proof.totals(&malformed), None);
        assert_eq!(proof.full_validations, 3);
    }

    #[test]
    fn w53_m29i_native_cached_mesh_rechecks_live_clip_texture_and_empty_submit() {
        let c = MockCounters::new(VK_SUCCESS);
        let q = (&c as *const MockCounters) as VkQueue;
        let mut r = mock_renderer(&c);
        let f = m29i_mesh_frame(vec![0, 1, 2]);
        m29i_seed_mesh_slot(&mut r, &f);
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }.0, Some(24));
        assert!(r.submitted_overlay_draw());
        let waits = c.wait_calls.load(Ordering::Relaxed);
        r.width = 5; r.height = 5;
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }, (None, None));
        assert_eq!(c.wait_calls.load(Ordering::Relaxed), waits);
        assert!(!r.submitted_overlay_draw());

        r.width = 1280; r.height = 720;
        // Existing texture-only submission still occurs; cached geometry
        // cannot invent a resident descriptor.
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![TexOp::Free(0)], false) }.0, Some(24));
        assert!(!r.submitted_overlay_draw());
        assert!(!r.textures.contains_key(&0));
        let waits = c.wait_calls.load(Ordering::Relaxed);
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }, (None, None));
        assert_eq!(c.wait_calls.load(Ordering::Relaxed), waits);

        r.textures.insert(0, Texture { image: 401, mem: 402, view: 403, set: 404,
                                      width: 16, height: 16, linear: true });
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }.0, Some(24));
        assert!(r.submitted_overlay_draw());
        let waits = c.wait_calls.load(Ordering::Relaxed);
        let empty = Arc::new(Frame { pixels_per_point: 1.0, meshes: vec![] });
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&empty), vec![], false) }, (None, None));
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], None, vec![], false) }, (None, None));
        assert_eq!(c.wait_calls.load(Ordering::Relaxed), waits);
        assert!(!r.submitted_overlay_draw());
        // Even a texture-only operation accompanying an empty frame keeps
        // the original submit behavior without reporting an overlay draw.
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&empty), vec![TexOp::Free(999)], false) }.0, Some(24));
        assert!(!r.submitted_overlay_draw());
        assert_eq!(r.native_mesh_proof.full_validations, 1);
    }

    #[test]
    fn w53_m29i_native_mesh_proof_cannot_bypass_device_errors_legacy_or_public_checks() {
        unsafe extern "C" fn reject_submit(_: VkQueue, _: u32, _: *const VkSubmitInfo, _: VkFence) -> VkResult {
            VK_ERROR_DEVICE_LOST
        }
        unsafe extern "C" fn mock_copy(_: VkCommandBuffer, _: VkImage, _: i32, _: VkBuffer, _: u32, _: *const VkBufferImageCopy) {}
        let c = MockCounters::new(VK_SUCCESS);
        let q = (&c as *const MockCounters) as VkQueue;
        let mut r = mock_renderer(&c);
        let f = m29i_mesh_frame(vec![0, 1, 2]);
        m29i_seed_mesh_slot(&mut r, &f);
        assert_eq!(unsafe { r.process_present(q, 0, &[], Some(&f), vec![], false) }.0, Some(24));
        assert!(r.submitted_overlay_draw());
        assert!(r.native_mesh_proof.last.is_none());
        // Enable the synthetic copy function and verify all preceding public
        // preconditions, so this fails at the isolated-texture proof rather
        // than an earlier unsupported-copy or invisible-frame veto.
        r.dd.cmd_copy_image_to_buffer = Some(mock_copy);
        assert!(r.can_copy_src && public_shot_bytes(vk_pixel_kind(r.format).unwrap(), r.width, r.height).is_some());
        assert!(frame_visible(&f, r.width, r.height, |id| r.textures.contains_key(&id)));
        assert_eq!(public_full_sets(&[]), Some(HashSet::new()));
        let waits = c.wait_calls.load(Ordering::Relaxed);
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[], Some(&f), vec![]) }, (None, Some(Err(()))));
        assert_eq!(c.wait_calls.load(Ordering::Relaxed), waits);
        assert!(r.native_mesh_proof.last.is_none());

        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }.0, Some(24));
        assert_eq!(r.native_mesh_proof.full_validations, 1);
        r.dd.queue_submit = reject_submit;
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }, (None, None));
        assert!(!r.submitted_overlay_draw() && r.native_mesh_proof.last.is_none());
        r.dd.queue_submit = stub_queue_submit;
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }.0, Some(24));
        assert!(r.submitted_overlay_draw());
        assert_eq!(r.native_mesh_proof.full_validations, 2);

        c.wait_result.store(VK_ERROR_DEVICE_LOST, Ordering::Relaxed);
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }, (None, None));
        assert!(!r.submitted_overlay_draw() && r.native_mesh_proof.last.is_none());
        c.wait_result.store(VK_SUCCESS, Ordering::Relaxed);
        assert_eq!(unsafe { r.process_native_present(q, 0, &[], Some(&f), vec![], false) }.0, Some(24));
        assert!(r.submitted_overlay_draw());
        assert_eq!(r.native_mesh_proof.full_validations, 3);
        r.destroy();
        assert!(r.native_mesh_proof.last.is_none());
    }

    #[test]
    fn destroy_is_idempotent_zeroes_handles_and_uses_bounded_fence_wait() {
        let c = MockCounters::new(VK_SUCCESS);
        let mut r = mock_renderer(&c);
        r.destroy();

        assert_eq!(c.wait_calls.load(Ordering::Relaxed), 1);
        assert_eq!(c.last_wait_timeout.load(Ordering::Relaxed), DESTROY_FENCE_WAIT_NS);
        assert_ne!(c.last_wait_timeout.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(c.free_ds_calls.load(Ordering::Relaxed), 2);
        assert!(r.slots.is_empty());
        assert!(r.textures.is_empty());
        assert!(r.retired_tex.is_empty());
        assert_eq!(r.pipeline, 0);
        assert_eq!(r.pipe_layout, 0);
        assert_eq!(r.sampler_nearest, 0);
        assert_eq!(r.sampler_linear, 0);
        assert_eq!(r.ds_pool, 0);
        assert_eq!(r.ds_layout, 0);
        assert_eq!(r.render_pass, 0);
        assert_eq!(r.cmd_pool, 0);

        let after_first = c.destroy_calls.load(Ordering::Relaxed);
        assert!(after_first > 0);

        // Second destroy() and Drop must issue zero additional Vulkan calls.
        r.destroy();
        drop(r);
        assert_eq!(c.wait_calls.load(Ordering::Relaxed), 1);
        assert_eq!(c.destroy_calls.load(Ordering::Relaxed), after_first);
        assert_eq!(c.free_ds_calls.load(Ordering::Relaxed), 2);
        assert_eq!(c.queue_waits.load(Ordering::Relaxed), 1);
        assert_eq!(c.freed_before_idle.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn destroy_recovers_cleanly_on_timeout_and_device_lost() {
        for status in [VK_TIMEOUT, VK_ERROR_DEVICE_LOST] {
            let c = MockCounters::new(status);
            let mut r = mock_renderer(&c);
            r.destroy();
            assert_eq!(c.wait_calls.load(Ordering::Relaxed), 1);
            assert_eq!(r.pipeline, 0);
            assert_eq!(r.cmd_pool, 0);
            assert!(r.slots.is_empty());
            assert_eq!(c.queue_waits.load(Ordering::Relaxed), 1);
            assert_eq!(c.freed_before_idle.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn vk_half_rgb_distinguishes_nan_infinity_and_ignores_alpha() {
        // Both NaN signs (quiet and signaling) are invalid color, unlike positive infinity.
        // Finite values cover the linear toe, gamma branch, and negative/HDR clipping.
        let raw: Vec<u8> = [
            [0x7e00_u16, 0x7c00, 0xfc00, 0x0000],
            [0xfe00, 0x7c01, 0xfc01, 0x3c00],
            [0x1800, 0x3400, 0x3800, 0x7e00],
            [0x8000, 0xbc00, 0x4000, 0x0000],
        ]
        .into_iter()
        .flatten()
        .flat_map(u16::to_le_bytes)
        .collect();
        assert_eq!(
            vk_pixels_to_rgb(PixelKind::Half, &raw, 2, 2),
            [0, 255, 0, 0, 0, 0, 6, 137, 188, 0, 0, 255]
        );
    }

    #[test]
    fn vk_rgb_keeps_complete_pixels_in_a_partial_final_row() {
        // A complete first row, one complete pixel on row two, and a partial pixel.
        let rgba = [10, 20, 30, 0, 40, 50, 60, 255, 70, 80, 90, 0, 99, 88, 77];
        assert_eq!(
            vk_pixels_to_rgb(PixelKind::Rgba8, &rgba, 2, 2),
            [10, 20, 30, 40, 50, 60, 70, 80, 90]
        );
        assert_eq!(
            vk_pixels_to_rgb(PixelKind::Bgra8, &rgba, 2, 2),
            [30, 20, 10, 60, 50, 40, 90, 80, 70]
        );
        assert_eq!(
            vk_pixels_to_rgb(PixelKind::Rgba8, &rgba, 2, 1),
            [10, 20, 30, 40, 50, 60]
        );
        let half: Vec<u8> = [
            [0x3800_u16, 0x3400, 0x3c00, 0x0000],
            [0x3c00, 0x3800, 0x3400, 0x3c00],
            [0x3400, 0x3c00, 0x3800, 0x0000],
        ]
        .into_iter()
        .flatten()
        .flat_map(u16::to_le_bytes)
        .chain([255; 7])
        .collect();
        assert_eq!(
            vk_pixels_to_rgb(PixelKind::Half, &half, 2, 2),
            [188, 137, 255, 255, 188, 137, 137, 255, 188]
        );
    }

    #[test]
    fn vk_pixels_to_rgb_bounds_safety() {
        // Zero dimensions produce empty output without panicking.
        assert!(vk_pixels_to_rgb(PixelKind::Rgba8, &[1, 2, 3, 4], 0, 10).is_empty());
        assert!(vk_pixels_to_rgb(PixelKind::Half, &[0; 16], 10, 0).is_empty());

        // Truncated raw slice only converts complete pixels.
        assert_eq!(vk_pixels_to_rgb(PixelKind::Rgba8, &[10, 20, 30, 255, 99, 88], 2, 2), vec![10, 20, 30]);
        assert!(vk_pixels_to_rgb(PixelKind::Half, &[0; 7], 1, 1).is_empty());

        // Huge overflowing dimensions with small raw buffer must not panic or OOM.
        assert_eq!(
            vk_pixels_to_rgb(PixelKind::Bgra8, &[30, 20, 10, 255], u32::MAX, u32::MAX),
            vec![10, 20, 30]
        );
    }

    #[test]
    fn vulkan_sync_abi_bitmasks_match_spec() {
        assert_eq!(VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0x0000_2000);
        assert_eq!(VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0x0001_0000);
        assert_eq!(VK_ACCESS_MEMORY_WRITE_BIT, 0x0001_0000);
    }

    #[test]
    fn render_pass_subpass_dependencies_flush_all_commands_and_exit_to_present() {
        use std::cell::RefCell;

        thread_local! {
            static CAPTURED_DEPS: RefCell<Vec<VkSubpassDependency>> = const { RefCell::new(Vec::new()) };
        }

        unsafe extern "C" fn mock_get_images(
            _: VkDevice,
            _: VkSwapchainKHR,
            count: *mut u32,
            out: *mut VkImage,
        ) -> VkResult {
            unsafe {
                if out.is_null() {
                    *count = 1;
                } else {
                    *count = 1;
                    *out = 42;
                }
            }
            VK_SUCCESS
        }

        unsafe extern "C" fn mock_create_sm(
            _: VkDevice,
            _: *const VkShaderModuleCreateInfo,
            _: *const c_void,
            out: *mut u64,
        ) -> VkResult {
            unsafe { *out = 77 };
            VK_SUCCESS
        }

        unsafe extern "C" fn mock_create_rp_capture(
            _: VkDevice,
            ci: *const VkRenderPassCreateInfo,
            _: *const c_void,
            out: *mut u64,
        ) -> VkResult {
            let ci = unsafe { &*ci };
            let slice = if ci.dependencyCount == 0 || ci.pDependencies.is_null() {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(ci.pDependencies, ci.dependencyCount as usize) }
            };
            CAPTURED_DEPS.with(|c| *c.borrow_mut() = slice.to_vec());
            unsafe { *out = 100 };
            VK_SUCCESS
        }

        let expected = overlay_subpass_dependencies();
        assert_eq!(expected.len(), 2);
        assert_eq!(expected[0].srcSubpass, VK_SUBPASS_EXTERNAL);
        assert_eq!(expected[0].dstSubpass, 0);
        assert_eq!(expected[0].srcStageMask, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT);
        assert_eq!(expected[0].srcAccessMask, VK_ACCESS_MEMORY_WRITE_BIT);
        assert_eq!(expected[0].dstStageMask, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT);
        assert_eq!(
            expected[0].dstAccessMask,
            VK_ACCESS_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT
        );

        assert_eq!(expected[1].srcSubpass, 0);
        assert_eq!(expected[1].dstSubpass, VK_SUBPASS_EXTERNAL);
        assert_eq!(expected[1].srcStageMask, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT);
        assert_eq!(expected[1].srcAccessMask, VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT);
        assert_eq!(expected[1].dstStageMask, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT);
        assert_eq!(expected[1].dstAccessMask, 0);

        let c = MockCounters::new(VK_SUCCESS);
        let mut dd = mock_dispatch();
        dd.get_swapchain_images = Some(mock_get_images);
        dd.create_render_pass = mock_create_rp_capture;
        dd.create_shader_module = mock_create_sm;

        CAPTURED_DEPS.with(|v| v.borrow_mut().clear());
        let renderer = unsafe {
            OverlayRenderer::new(
                (&c as *const MockCounters) as VkDevice,
                dd,
                VkPhysicalDeviceMemoryProperties::default(),
                0,
                99,
                VK_FORMAT_B8G8R8A8_UNORM,
                true,
                1920,
                1080,
            )
        };
        assert!(renderer.is_some());
        let captured = CAPTURED_DEPS.with(|v| v.borrow().clone());
        assert_eq!(captured.as_slice(), &expected);
        drop(renderer);
    }

    #[test]
    fn screenshot_to_src_barrier_and_queue_submit_stage_mask_cover_all_commands() {
        use std::cell::RefCell;

        #[derive(Clone, Debug, PartialEq, Eq)]
        struct RecordedBarrier {
            src_stage: VkFlags,
            dst_stage: VkFlags,
            src_access: VkFlags,
            dst_access: VkFlags,
            old_layout: i32,
            new_layout: i32,
            image: VkImage,
        }

        thread_local! {
            static BARRIERS: RefCell<Vec<RecordedBarrier>> = const { RefCell::new(Vec::new()) };
            static WAIT_STAGES: RefCell<Vec<Vec<VkFlags>>> = const { RefCell::new(Vec::new()) };
            static SHOT_MEM: RefCell<[u8; 256]> = const { RefCell::new([0u8; 256]) };
        }

        unsafe extern "C" fn mock_create_buf(
            _: VkDevice,
            _: *const VkBufferCreateInfo,
            _: *const c_void,
            out: *mut u64,
        ) -> VkResult {
            unsafe { *out = 501 };
            VK_SUCCESS
        }

        unsafe extern "C" fn mock_buf_mem_req(_: VkDevice, _: u64, req: *mut VkMemoryRequirements) {
            unsafe {
                (*req).size = 256;
                (*req).alignment = 16;
                (*req).memoryTypeBits = 1;
            }
        }

        unsafe extern "C" fn mock_alloc_mem(
            _: VkDevice,
            _: *const VkMemoryAllocateInfo,
            _: *const c_void,
            out: *mut u64,
        ) -> VkResult {
            unsafe { *out = 601 };
            VK_SUCCESS
        }

        unsafe extern "C" fn mock_map_mem(
            _: VkDevice,
            _: VkDeviceMemory,
            _: VkDeviceSize,
            _: VkDeviceSize,
            _: VkFlags,
            out: *mut *mut c_void,
        ) -> VkResult {
            SHOT_MEM.with(|buf| {
                let mut b = buf.borrow_mut();
                for px in b.chunks_exact_mut(4) {
                    px.copy_from_slice(&[10, 20, 30, 255]);
                }
                unsafe { *out = b.as_mut_ptr().cast() };
            });
            VK_SUCCESS
        }

        unsafe extern "C" fn mock_copy_i2b(
            _: VkCommandBuffer,
            _: VkImage,
            _: i32,
            _: VkBuffer,
            _: u32,
            _: *const VkBufferImageCopy,
        ) {
        }

        unsafe extern "C" fn record_barrier(
            _: VkCommandBuffer,
            src_stage: VkFlags,
            dst_stage: VkFlags,
            _: VkFlags,
            _: u32,
            _: *const c_void,
            _: u32,
            _: *const c_void,
            img_count: u32,
            img_barriers: *const VkImageMemoryBarrier,
        ) {
            let slice = if img_count == 0 || img_barriers.is_null() {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(img_barriers, img_count as usize) }
            };
            BARRIERS.with(|b| {
                let mut list = b.borrow_mut();
                for ib in slice {
                    list.push(RecordedBarrier {
                        src_stage,
                        dst_stage,
                        src_access: ib.srcAccessMask,
                        dst_access: ib.dstAccessMask,
                        old_layout: ib.oldLayout,
                        new_layout: ib.newLayout,
                        image: ib.image,
                    });
                }
            });
        }

        unsafe extern "C" fn record_submit(
            _: VkQueue,
            count: u32,
            submits: *const VkSubmitInfo,
            _: VkFence,
        ) -> VkResult {
            let slice = if count == 0 || submits.is_null() {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(submits, count as usize) }
            };
            WAIT_STAGES.with(|w| {
                let mut list = w.borrow_mut();
                for s in slice {
                    let stages = if s.waitSemaphoreCount == 0 || s.pWaitDstStageMask.is_null() {
                        Vec::new()
                    } else {
                        unsafe {
                            std::slice::from_raw_parts(
                                s.pWaitDstStageMask,
                                s.waitSemaphoreCount as usize,
                            )
                            .to_vec()
                        }
                    };
                    list.push(stages);
                }
            });
            VK_SUCCESS
        }

        // Verify pure constants/helpers first.
        assert_eq!(SCREENSHOT_TO_SRC_SRC_STAGE, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT);
        assert_eq!(SCREENSHOT_TO_SRC_DST_STAGE, VK_PIPELINE_STAGE_TRANSFER_BIT);
        assert_eq!(SUBMIT_WAIT_STAGE_MASK, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT);
        let subrange = VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        };
        let helper_b = screenshot_to_src_barrier(20, subrange);
        assert_eq!(helper_b.srcAccessMask, VK_ACCESS_MEMORY_WRITE_BIT);
        assert_eq!(helper_b.dstAccessMask, VK_ACCESS_TRANSFER_READ_BIT);
        assert_eq!(helper_b.oldLayout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        assert_eq!(helper_b.newLayout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);

        // End-to-end verification through process_present (both <=8 stack and >8 heap wait_sems).
        let c = MockCounters::new(VK_SUCCESS);
        let mut r = mock_renderer(&c);
        r.width = 2;
        r.height = 2;
        r.format = VK_FORMAT_R8G8B8A8_UNORM;
        r.slots[0].fence_pending = false;
        r.mem_props.memoryTypeCount = 1;
        r.mem_props.memoryTypes[0].propertyFlags =
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        r.dd.create_buffer = mock_create_buf;
        r.dd.get_buffer_memory_requirements = mock_buf_mem_req;
        r.dd.allocate_memory = mock_alloc_mem;
        r.dd.map_memory = mock_map_mem;
        r.dd.cmd_copy_image_to_buffer = Some(mock_copy_i2b);
        r.dd.cmd_pipeline_barrier = record_barrier;
        r.dd.queue_submit = record_submit;

        let q = (&c as *const MockCounters) as VkQueue;
        for wait_sems in [&[101u64, 102u64][..], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10][..]] {
            BARRIERS.with(|b| b.borrow_mut().clear());
            WAIT_STAGES.with(|w| w.borrow_mut().clear());

            let (done_sem, shot_res) =
                unsafe { r.process_present(q, 0, wait_sems, None, vec![], true) };
            assert_eq!(done_sem, Some(24));
            assert!(!r.submitted_overlay_draw(), "screenshot-only submit is not an overlay draw");
            let Ok((w, h, rgb)) = shot_res.expect("screenshot result") else {
                panic!("screenshot capture should succeed");
            };
            assert_eq!((w, h), (2, 2));
            assert_eq!(rgb, vec![10, 20, 30, 10, 20, 30, 10, 20, 30, 10, 20, 30]);

            let barriers = BARRIERS.with(|b| b.borrow().clone());
            assert_eq!(barriers.len(), 2);
            assert_eq!(
                barriers[0],
                RecordedBarrier {
                    src_stage: VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
                    dst_stage: VK_PIPELINE_STAGE_TRANSFER_BIT,
                    src_access: VK_ACCESS_MEMORY_WRITE_BIT,
                    dst_access: VK_ACCESS_TRANSFER_READ_BIT,
                    old_layout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                    new_layout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    image: 20,
                }
            );
            assert_eq!(
                barriers[1],
                RecordedBarrier {
                    src_stage: VK_PIPELINE_STAGE_TRANSFER_BIT,
                    dst_stage: VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
                    src_access: VK_ACCESS_TRANSFER_READ_BIT,
                    dst_access: VK_ACCESS_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
                    old_layout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    new_layout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                    image: 20,
                }
            );

            let submits = WAIT_STAGES.with(|w| w.borrow().clone());
            assert_eq!(submits.len(), 1);
            assert_eq!(submits[0], vec![VK_PIPELINE_STAGE_ALL_COMMANDS_BIT; wait_sems.len()]);
        }
        r.destroy();
    }

    #[test]
    fn w50_public_shot_one_submit_post_draw_full_atlas_and_fail_closed_edges() {
        use std::cell::{Cell, RefCell};
        use crate::wire::{Mesh, TexSet};

        #[derive(Clone, Debug, PartialEq, Eq)]
        enum Call {
            Begin(VkFramebuffer),
            Bind(VkDescriptorSet),
            Draw(u32),
            End,
            ToSrc(VkImage, VkFlags, VkFlags, VkFlags),
            Copy(VkImage, i32, u32, u32),
            ToPresent(VkImage, VkFlags, VkFlags, VkFlags, Option<(i32, VkFlags, VkFlags, VkDeviceSize)>),
            Submit(u32, Vec<VkSemaphore>, Vec<VkFlags>, Vec<VkSemaphore>),
            Read(VkDeviceSize),
        }
        thread_local! {
            static CALLS: RefCell<Vec<Call>> = const { RefCell::new(Vec::new()) };
            static HANDLE: Cell<u64> = const { Cell::new(500) };
            static MEM: RefCell<HashMap<u64, Box<[u8; 256]>>> = RefCell::new(HashMap::new());
            static FAIL_IMAGE: Cell<bool> = const { Cell::new(false) };
            static FAIL_CAPTURE_ALLOC: Cell<bool> = const { Cell::new(false) };
            static FAIL_READ: Cell<bool> = const { Cell::new(false) };
            static FAIL_SUBMIT: Cell<bool> = const { Cell::new(false) };
        }
        fn event(call: Call) { CALLS.with(|events| events.borrow_mut().push(call)); }
        fn calls() -> Vec<Call> { CALLS.with(|events| events.borrow().clone()) }
        fn clear_calls() { CALLS.with(|events| events.borrow_mut().clear()); }
        unsafe fn handle(out: *mut u64) {
            HANDLE.with(|next| { let h = next.get(); next.set(h + 1); unsafe { *out = h }; });
        }
        unsafe extern "C" fn create_buf(_: VkDevice, ci: *const VkBufferCreateInfo, _: *const c_void, out: *mut u64) -> VkResult {
            if unsafe { (*ci).usage } == VK_BUFFER_USAGE_TRANSFER_DST_BIT && FAIL_CAPTURE_ALLOC.with(Cell::get) {
                return VK_ERROR_DEVICE_LOST;
            }
            unsafe { handle(out) }; VK_SUCCESS
        }
        unsafe extern "C" fn create_img(_: VkDevice, _: *const VkImageCreateInfo, _: *const c_void, out: *mut u64) -> VkResult {
            if FAIL_IMAGE.with(Cell::get) { return VK_ERROR_DEVICE_LOST; }
            unsafe { handle(out) }; VK_SUCCESS
        }
        unsafe extern "C" fn mem_req(_: VkDevice, _: u64, req: *mut VkMemoryRequirements) {
            unsafe { (*req).size = 256; (*req).alignment = 16; (*req).memoryTypeBits = 1; }
        }
        unsafe extern "C" fn alloc(_: VkDevice, _: *const VkMemoryAllocateInfo, _: *const c_void, out: *mut u64) -> VkResult {
            unsafe { handle(out) }; VK_SUCCESS
        }
        unsafe extern "C" fn create_view(_: VkDevice, _: *const VkImageViewCreateInfo, _: *const c_void, out: *mut u64) -> VkResult {
            unsafe { handle(out) }; VK_SUCCESS
        }
        unsafe extern "C" fn alloc_ds(_: VkDevice, _: *const VkDescriptorSetAllocateInfo, out: *mut u64) -> VkResult {
            unsafe { handle(out) }; VK_SUCCESS
        }
        unsafe extern "C" fn map(_: VkDevice, mem: VkDeviceMemory, _: VkDeviceSize, size: VkDeviceSize, _: VkFlags, out: *mut *mut c_void) -> VkResult {
            if size == 16 {
                event(Call::Read(size)); // exact public 2x2 RGBA byte count, not padded capacity
                if FAIL_READ.with(Cell::get) { return VK_ERROR_DEVICE_LOST; }
            }
            if size > 256 { return VK_ERROR_DEVICE_LOST; }
            MEM.with(|all| {
                let mut all = all.borrow_mut();
                let bytes = all.entry(mem).or_insert_with(|| Box::new([0; 256]));
                if size == 16 || size == 256 {
                    for px in bytes.chunks_exact_mut(4) { px.copy_from_slice(&[10, 20, 30, 255]); }
                }
                unsafe { *out = bytes.as_mut_ptr().cast() };
            });
            VK_SUCCESS
        }
        unsafe extern "C" fn begin(_: VkCommandBuffer, info: *const VkRenderPassBeginInfo, _: i32) {
            event(Call::Begin(unsafe { (*info).framebuffer }));
        }
        unsafe extern "C" fn bind(_: VkCommandBuffer, _: i32, _: VkPipelineLayout, _: u32, _: u32, set: *const VkDescriptorSet, _: u32, _: *const u32) {
            event(Call::Bind(unsafe { *set }));
        }
        unsafe extern "C" fn draw(_: VkCommandBuffer, count: u32, _: u32, _: u32, _: i32, _: u32) { event(Call::Draw(count)); }
        unsafe extern "C" fn end(_: VkCommandBuffer) { event(Call::End); }
        unsafe extern "C" fn copy(_: VkCommandBuffer, img: VkImage, layout: i32, _: VkBuffer, _: u32, region: *const VkBufferImageCopy) {
            let extent = unsafe { (*region).imageExtent };
            event(Call::Copy(img, layout, extent.width, extent.height));
        }
        unsafe extern "C" fn barrier(_: VkCommandBuffer, src: VkFlags, dst: VkFlags, _: VkFlags, _: u32, _: *const c_void,
            buffer_count: u32, buffer_barriers: *const c_void, n: u32, images: *const VkImageMemoryBarrier)
        {
            if n == 0 || images.is_null() { return; }
            for img in unsafe { std::slice::from_raw_parts(images, n as usize) } {
                if img.image != 20 { continue; }
                if img.newLayout == VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL {
                    event(Call::ToSrc(img.image, src, dst, img.srcAccessMask));
                } else if img.newLayout == VK_IMAGE_LAYOUT_PRESENT_SRC_KHR {
                    let host = if buffer_count == 1 && !buffer_barriers.is_null() {
                        let host = unsafe { &*buffer_barriers.cast::<PublicShotBufferBarrier>() };
                        Some((host.sType, host.srcAccessMask, host.dstAccessMask, host.size))
                    } else { None };
                    event(Call::ToPresent(img.image, src, dst, img.dstAccessMask, host));
                }
            }
        }
        unsafe extern "C" fn submit(_: VkQueue, count: u32, info: *const VkSubmitInfo, _: VkFence) -> VkResult {
            if count != 1 || info.is_null() { return VK_ERROR_DEVICE_LOST; }
            let s = unsafe { &*info };
            let n = s.waitSemaphoreCount as usize;
            let waits = if n == 0 { vec![] } else { unsafe { std::slice::from_raw_parts(s.pWaitSemaphores, n).to_vec() } };
            let stages = if n == 0 { vec![] } else { unsafe { std::slice::from_raw_parts(s.pWaitDstStageMask, n).to_vec() } };
            let signals = if s.signalSemaphoreCount == 0 { vec![] } else {
                unsafe { std::slice::from_raw_parts(s.pSignalSemaphores, s.signalSemaphoreCount as usize).to_vec() }
            };
            event(Call::Submit(s.commandBufferCount, waits, stages, signals));
            if FAIL_SUBMIT.with(Cell::get) { VK_ERROR_DEVICE_LOST } else { VK_SUCCESS }
        }
        fn renderer(c: &MockCounters) -> OverlayRenderer {
            let mut r = mock_renderer(c);
            r.width = 2; r.height = 2; r.format = VK_FORMAT_R8G8B8A8_UNORM;
            r.slots[0].fence_pending = false;
            r.mem_props.memoryTypeCount = 1;
            r.mem_props.memoryTypes[0].propertyFlags = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                VK_MEMORY_PROPERTY_HOST_COHERENT_BIT | VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
            r.dd.create_buffer = create_buf; r.dd.get_buffer_memory_requirements = mem_req;
            r.dd.create_image = create_img; r.dd.get_image_memory_requirements = mem_req;
            r.dd.allocate_memory = alloc; r.dd.create_image_view = create_view;
            r.dd.allocate_descriptor_sets = alloc_ds; r.dd.map_memory = map;
            r.dd.cmd_begin_render_pass = begin; r.dd.cmd_bind_descriptor_sets = bind;
            r.dd.cmd_draw_indexed = draw; r.dd.cmd_end_render_pass = end;
            r.dd.cmd_copy_image_to_buffer = Some(copy); r.dd.cmd_pipeline_barrier = barrier;
            r.dd.queue_submit = submit;
            r
        }
        fn frame(clip: [f32; 4]) -> Arc<Frame> {
            let mut vertices = Vec::new();
            for (x, y) in [(0.0_f32, 0.0_f32), (1.0, 0.0), (0.0, 1.0)] {
                for value in [x, y, x, y] { vertices.extend_from_slice(&value.to_le_bytes()); }
                vertices.extend_from_slice(&[255; 4]);
            }
            Arc::new(Frame { pixels_per_point: 1.0, meshes: vec![Mesh {
                clip, texture: 0, vertices, indices: vec![0, 1, 2],
            }] })
        }
        fn set(pos: Option<[u32; 2]>) -> TexOp {
            TexOp::Set(TexSet { id: 0, pos, size: [1, 1], linear: true, rgba: vec![255; 4] })
        }
        fn full() -> Vec<TexOp> { vec![set(None), TexOp::Free(0)] }

        let c = MockCounters::new(VK_SUCCESS);
        let q = (&c as *const MockCounters) as VkQueue;
        let mut r = renderer(&c);
        let f = frame([0.0, 0.0, 2.0, 2.0]);
        let off = frame([4.0, 4.0, 5.0, 5.0]);
        let error = (None, Some(Err(())));
        // Same ID exists in the ordinary namespace, but missing/full-delta/
        // ambiguous public sets, no frame, offscreen frame and copy veto all
        // reject without consuming even one present wait.
        for (candidate, ops) in [
            (Some(&f), vec![]), (Some(&f), vec![set(Some([0, 0]))]),
            (Some(&f), vec![set(None), set(None)]), (None, full()), (Some(&off), full()),
        ] {
            assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11, 12], candidate, ops) }, error);
        }
        r.can_copy_src = false;
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11], Some(&f), full()) }, error);
        r.can_copy_src = true;
        r.format = -1;
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11], Some(&f), full()) }, error);
        r.format = VK_FORMAT_R8G8B8A8_UNORM;
        r.width = 3841; r.height = 2160;
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11], Some(&f), full()) }, error);
        assert!(calls().is_empty());
        assert_eq!(r.textures[&0].set, 104);
        assert_eq!(public_shot_bytes(PixelKind::Half, 3840, 2160), Some(3840 * 2160 * 8));
        assert!(public_shot_bytes(PixelKind::Rgba8, 0, 5).is_none());
        r.width = 2; r.height = 2;

        // Failed public texture allocation must not draw with the old ordinary
        // descriptor or emit the game-only capture as a public success.
        FAIL_IMAGE.with(|v| v.set(true));
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11], Some(&f), full()) }, error);
        FAIL_IMAGE.with(|v| v.set(false));
        assert!(calls().is_empty());
        assert_eq!(r.textures[&0].set, 104);

        let (done, result) = unsafe { r.process_public_shot_present(q, 0, &[11, 12], Some(&f), full()) };
        assert_eq!(done, Some(24));
        assert_eq!(result, Some(Ok((2, 2, vec![10, 20, 30].repeat(4)))));
        assert!(r.submitted_overlay_draw());
        let trace = calls();
        let Call::Bind(public_set) = trace[1] else { panic!("public descriptor"); };
        assert_ne!(public_set, 104);
        assert_eq!(trace, vec![
            Call::Begin(22), Call::Bind(public_set), Call::Draw(3), Call::End,
            Call::ToSrc(20, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_ACCESS_MEMORY_WRITE_BIT),
            Call::Copy(20, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, 2, 2),
            Call::ToPresent(20, VK_PIPELINE_STAGE_TRANSFER_BIT,
                VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT | VK_PIPELINE_STAGE_PUBLIC_SHOT_HOST_BIT, 0,
                Some((44, VK_ACCESS_TRANSFER_WRITE_BIT, VK_ACCESS_PUBLIC_SHOT_HOST_READ_BIT, 16))),
            Call::Submit(1, vec![11, 12], vec![VK_PIPELINE_STAGE_ALL_COMMANDS_BIT; 2], vec![24]), Call::Read(16),
        ]);
        assert_eq!(r.textures[&0].set, 104);
        assert!(r.slots[0].uploaded.is_none());
        assert!(r.retired_tex.iter().any(|(submission_generation, tex)| *submission_generation == r.submit_gen && tex.set == public_set));

        // Original F12 and ordinary overlay draw still use the real old
        // descriptor, and copy BEFORE the actual render pass.
        clear_calls();
        let (done, result) = unsafe { r.process_present(q, 0, &[11], Some(&f), vec![], true) };
        assert_eq!(done, Some(24)); assert!(matches!(result, Some(Ok(_))));
        let trace = calls();
        assert!(matches!(trace[0], Call::ToSrc(..)));
        assert!(matches!(trace[1], Call::Copy(..)));
        assert!(trace.contains(&Call::Bind(104)));
        assert_eq!(trace.iter().filter(|c| matches!(c, Call::Submit(..))).count(), 1);

        // Actual submit rejection never reads back; capture allocation or
        // post-submit mapping failure cannot discard an already-consumed wait.
        clear_calls();
        FAIL_SUBMIT.with(|v| v.set(true));
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11], Some(&f), full()) }, error);
        FAIL_SUBMIT.with(|v| v.set(false));
        assert!(!r.submitted_overlay_draw());
        assert!(!calls().iter().any(|c| matches!(c, Call::Read(..))));
        assert_eq!(calls().iter().filter(|c| matches!(c, Call::Submit(..))).count(), 1);
        clear_calls();
        FAIL_CAPTURE_ALLOC.with(|v| v.set(true));
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11], Some(&f), full()) }, (Some(24), Some(Err(()))));
        FAIL_CAPTURE_ALLOC.with(|v| v.set(false));
        assert!(r.submitted_overlay_draw());
        assert!(!calls().iter().any(|c| matches!(c, Call::Copy(..) | Call::Read(..))));
        assert_eq!(calls().iter().filter(|c| matches!(c, Call::Submit(..))).count(), 1);
        clear_calls();
        FAIL_READ.with(|v| v.set(true));
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11], Some(&f), full()) }, (Some(24), Some(Err(()))));
        FAIL_READ.with(|v| v.set(false));
        assert_eq!(calls().iter().filter(|c| matches!(c, Call::Submit(..))).count(), 1);
        assert_eq!(r.textures[&0].set, 104);
        r.destroy();

        // The copy may still be in flight on a fence timeout. Keep both
        // its staging and the public textures alive; forward the semaphore.
        clear_calls();
        let c = MockCounters::new(VK_TIMEOUT);
        let q = (&c as *const MockCounters) as VkQueue;
        let mut r = renderer(&c);
        assert_eq!(unsafe { r.process_public_shot_present(q, 0, &[11], Some(&f), full()) }, (Some(24), Some(Err(()))));
        assert!(r.slots[0].fence_pending && r.slots[0].staging.len() >= 2);
        assert!(r.retired_tex.iter().any(|(submission_generation, tex)| *submission_generation == r.submit_gen && tex.set != 104));
        assert_eq!(r.textures[&0].set, 104);
        assert!(!calls().iter().any(|c| matches!(c, Call::Read(..))));
        r.destroy();
    }
}
