#![allow(non_snake_case)]
//! Linux Vulkan implicit layer (`libVkLayer_aurora_overlay.so`) for Aurora's
//! in-game overlay.
//!
//! Runs purely in Linux userspace inside the standard Vulkan loader
//! (`VK_ADD_IMPLICIT_LAYER_PATH` + `AURORA_VK_OVERLAY=1`), below Wine/Proton
//! and any Windows anti-cheat (e.g. GameGuard / EAC / BattlEye). Works on
//! anti-cheat Proton games (DXVK / vkd3d-proton) as well as native Linux Vulkan
//! games.

#[cfg(any(target_os = "linux", test))]
#[path = "../../steamclient/src/overlay/wire.rs"]
pub mod wire;

#[cfg(target_os = "linux")]
mod input;
#[cfg(all(test, not(target_os = "linux")))]
mod input {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum SurfaceKind {
        X11(u64),
        Wayland,
    }
    pub fn set_surface(_kind: Option<SurfaceKind>) {}
    pub fn ensure_started() {}
}
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod net;
#[cfg(any(target_os = "linux", test))]
mod renderer;
#[cfg(any(target_os = "linux", test))]
mod spv;
#[cfg(any(target_os = "linux", test))]
mod vk_abi;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod half_rate;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod frame_pacing;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod wayland_tearing;

#[cfg(any(target_os = "linux", test))]
mod layer {
    use crate::frame_pacing;
    use crate::wayland_tearing;
    use crate::half_rate;
    use crate::input::{self, SurfaceKind};
    use crate::net;
    use crate::renderer::OverlayRenderer;
    use crate::vk_abi::*;
    use crate::wire::FromGame;
    use std::collections::HashMap;
    use std::ffi::{CStr, c_char, c_void};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Instant;

    // WSI handles are scoped to their VkInstance, not the process.
    type SurfaceKey = (usize, VkSurfaceKHR);

    struct QueueInfo {
        gate: Arc<Mutex<()>>,
        family: u32,
        device_key: usize,
    }

    struct DeviceState {
        device: VkDevice,
        dd: DeviceDispatch,
        phys: VkPhysicalDevice,
        inst_key: usize,
        mem_props: VkPhysicalDeviceMemoryProperties,
        graphics_families: Vec<bool>,
    }
    unsafe impl Send for DeviceState {}

    struct SwapchainState {
        device: VkDevice,
        device_key: usize,
        format: i32,
        can_copy_src: bool,
        width: u32,
        height: u32,
        renderer: Option<OverlayRenderer>,
        ordinary_seed_pending: bool,
        init_failed: bool,
    }
    unsafe impl Send for SwapchainState {}

    type ChainKey = (usize, VkSwapchainKHR);
    struct Entry {
        surface: SurfaceKey,
        present_source: u64,
        public_source: bool,
        fixed_mode: wayland_tearing::FixedMode,
        last_tear_local: AtomicU64,
        retired: AtomicBool,
        state: Mutex<SwapchainState>,
    }

    // A single lock covers both sets, so moving to retired is atomic with respect
    // to explicit destroy. No driver calls or entry locks while holding this lock.
    #[derive(Default)]
    struct Swapchains {
        live: HashMap<ChainKey, Arc<Entry>>,
        retired: HashMap<ChainKey, Arc<Entry>>,
        input_owner: Option<ChainKey>,
    }

    impl Swapchains {
        fn unique_public_entry(&self,key:ChainKey,entry:&Arc<Entry>)->bool{
            self.live.len()==1 && entry.public_source && !entry.retired.load(Ordering::Acquire)
                && self.live.get(&key).is_some_and(|current|Arc::ptr_eq(current,entry))
        }

        fn release_input(&mut self, key: ChainKey) {
            if self.input_owner == Some(key) {
                self.input_owner = None;
                input::set_surface(None);
            }
        }

        fn publish_input(&mut self, key: ChainKey, entry: &Arc<Entry>, target: SurfaceKind) {
            // A present may have cloned the entry just before retirement.
            // Never republish it, even if the driver has recycled its handle.
            if self.input_owner != Some(key)
                && self.live.get(&key).is_some_and(|live| Arc::ptr_eq(live, entry))
            {
                let same_surface = self.input_owner.and_then(|old| self.live.get(&old))
                    .is_some_and(|old| old.surface == entry.surface);
                self.input_owner = Some(key);
                if !same_surface { input::set_surface(Some(target)); }
            }
        }

        fn retire(&mut self, key: ChainKey) -> Option<Arc<Entry>> {
            self.release_input(key);
            let entry = self.live.remove(&key)?;
            entry.retired.store(true, Ordering::Release);
            // An owned candidate or in-flight public ticket never crosses a
            // retired native chain. This only invalidates the new lane.
            if entry.public_source {net::shared().invalidate_public_shot();}
            frame_pacing::retire(entry.present_source);
            wayland_tearing::retire_chain(entry.present_source);
            self.retired.insert(key, Arc::clone(&entry));
            Some(entry)
        }

        fn take(&mut self, key: ChainKey) -> Option<Arc<Entry>> {
            self.release_input(key);
            let entry = self.live.remove(&key).or_else(|| self.retired.remove(&key))?;
            entry.retired.store(true, Ordering::Release);
            // An owned candidate or in-flight public ticket never crosses a
            // retired native chain. This only invalidates the new lane.
            if entry.public_source {net::shared().invalidate_public_shot();}
            frame_pacing::retire(entry.present_source);
            wayland_tearing::retire_chain(entry.present_source);
            Some(entry)
        }

        fn retire_surface(&mut self, surface: SurfaceKey) -> Vec<Arc<Entry>> {
            let keys: Vec<_> = self.live.iter().filter_map(|(&k, e)| (e.surface == surface).then_some(k)).collect();
            keys.into_iter().filter_map(|key| self.retire(key)).collect()
        }

        fn take_device(&mut self, dev_key: usize) -> Vec<Arc<Entry>> {
            let keys: Vec<_> = self.live.keys().chain(self.retired.keys()).copied()
                .filter(|&(d, _)| d == dev_key).collect();
            keys.into_iter().filter_map(|key| self.take(key)).collect()
        }
    }

    fn retire_tearing_control(entry: &Entry) {
        // Never call the control ingress under a registry, queue, or entry lock.
        // Drain an in-flight WSI observer before extracting the exact generation.
        let local = {
            let _drained = entry.state.lock().unwrap_or_else(|e| e.into_inner());
            entry.last_tear_local.swap(0, Ordering::AcqRel)
        };
        if local != 0 {
            // No native hint was issued on this borrowed surface: never fabricate restoration.
            net::shared().retire_wayland_tearing(local, entry.present_source, || false);
        }
    }

    fn teardown(entry: Arc<Entry>) {
        retire_tearing_control(&entry);
        // Wait for any layer submission + present, then release the entry lock before
        // the driver idle wait. Retirement alone never releases a renderer.
        let renderer = entry.state.lock().unwrap_or_else(|e| e.into_inner()).renderer.take();
        drop(renderer);
    }

    pub(super) fn with_queue<R>(queue: VkQueue, f: impl FnOnce() -> R) -> R {
        let gate = QUEUES.lock().unwrap_or_else(|e| e.into_inner()).get(&(queue as usize))
            .map(|q| q.gate.clone());
        let _guard = gate.as_ref().map(|g| g.lock().unwrap_or_else(|e| e.into_inner()));
        f()
    }

    struct FpsTracker {
        frames: u32,
        since: Instant,
    }

    static INSTANCES: LazyLock<Mutex<HashMap<usize, InstanceDispatch>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    static DEVICES: LazyLock<Mutex<HashMap<usize, DeviceState>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    static QUEUES: LazyLock<Mutex<HashMap<usize, QueueInfo>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    static SURFACES: LazyLock<Mutex<HashMap<SurfaceKey, SurfaceKind>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    static SWAPCHAINS: LazyLock<Mutex<Swapchains>> = LazyLock::new(|| Mutex::new(Swapchains::default()));
    static FPS: LazyLock<Mutex<Option<FpsTracker>>> = LazyLock::new(|| Mutex::new(None));
    static NEXT_PRESENT_SOURCE: AtomicU64 = AtomicU64::new(1);

    unsafe fn load_inst_fn<T>(gipa: PFN_vkGetInstanceProcAddr, inst: VkInstance, name: &CStr) -> Option<T> {
        let p = unsafe { gipa(inst, name.as_ptr()) }?;
        Some(unsafe { std::mem::transmute_copy(&p) })
    }

    unsafe fn load_dev_fn<T>(gdpa: PFN_vkGetDeviceProcAddr, dev: VkDevice, name: &CStr) -> Option<T> {
        let p = unsafe { gdpa(dev, name.as_ptr()) }?;
        Some(unsafe { std::mem::transmute_copy(&p) })
    }

    fn find_layer_inst_link(p_create_info: *const c_void) -> *mut VkLayerInstanceCreateInfo {
        let mut cur = p_create_info as *const VkBaseInStructure;
        while !cur.is_null() {
            unsafe {
                if (*cur).sType == VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO {
                    let info = cur as *mut VkLayerInstanceCreateInfo;
                    if (*info).function == VK_LAYER_LINK_INFO {
                        return info;
                    }
                }
                cur = (*cur).pNext;
            }
        }
        ptr::null_mut()
    }

    fn find_layer_dev_link(p_create_info: *const VkDeviceCreateInfo) -> *mut VkLayerDeviceCreateInfo {
        let mut cur = p_create_info as *const VkBaseInStructure;
        while !cur.is_null() {
            unsafe {
                if (*cur).sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO {
                    let info = cur as *mut VkLayerDeviceCreateInfo;
                    if (*info).function == VK_LAYER_LINK_INFO {
                        return info;
                    }
                }
                cur = (*cur).pNext;
            }
        }
        ptr::null_mut()
    }

    // ---- Intercepted Vulkan functions --------------------------------------

    unsafe extern "C" fn hooked_create_instance(
        p_create_info: *const c_void,
        p_allocator: *const c_void,
        p_instance: *mut VkInstance,
    ) -> VkResult {
        let link_ci = find_layer_inst_link(p_create_info);
        if link_ci.is_null() {
            return -3; // VK_ERROR_INITIALIZATION_FAILED
        }
        let link = unsafe { (*link_ci).pLayerInfo };
        if link.is_null() {
            return -3;
        }
        let next_gipa = unsafe { (*link).pfnNextGetInstanceProcAddr };
        unsafe { (*link_ci).pLayerInfo = (*link).pNext };

        let Some(next_create): Option<PFN_vkCreateInstance> = (unsafe { load_inst_fn(next_gipa, ptr::null_mut(), c"vkCreateInstance") }) else {
            return -3;
        };
        let res = unsafe { next_create(p_create_info, p_allocator, p_instance) };
        if res != VK_SUCCESS || p_instance.is_null() {
            return res;
        }
        let inst = unsafe { *p_instance };
        let key = unsafe { dispatch_key(inst) };
        if let Some(destroy_instance) = unsafe { load_inst_fn::<PFN_vkDestroyInstance>(next_gipa, inst, c"vkDestroyInstance") } {
            let id = InstanceDispatch {
                get_instance_proc_addr: next_gipa,
                destroy_instance,
                create_xlib_surface: unsafe { load_inst_fn(next_gipa, inst, c"vkCreateXlibSurfaceKHR") },
                create_xcb_surface: unsafe { load_inst_fn(next_gipa, inst, c"vkCreateXcbSurfaceKHR") },
                create_wayland_surface: unsafe { load_inst_fn(next_gipa, inst, c"vkCreateWaylandSurfaceKHR") },
                destroy_surface: unsafe { load_inst_fn(next_gipa, inst, c"vkDestroySurfaceKHR") },
                queue_family_properties: unsafe { load_inst_fn(next_gipa, inst, c"vkGetPhysicalDeviceQueueFamilyProperties") },
                get_physical_device_memory_properties: unsafe { load_inst_fn(next_gipa, inst, c"vkGetPhysicalDeviceMemoryProperties") },
                get_physical_device_surface_capabilities: unsafe { load_inst_fn(next_gipa, inst, c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR") },
            };
            INSTANCES.lock().unwrap_or_else(|e| e.into_inner()).insert(key, id);
            half_rate::instance_created(key, inst);
        }
        res
    }

    unsafe extern "C" fn hooked_destroy_instance(instance: VkInstance, p_allocator: *const c_void) {
        let key = unsafe { dispatch_key(instance) };
        let (id, empty) = {
            let mut g = INSTANCES.lock().unwrap_or_else(|e| e.into_inner());
            (g.remove(&key), g.is_empty())
        };
        half_rate::instance_destroyed(key);
        frame_pacing::instance_destroyed(key);
        wayland_tearing::retire_instance(key);
        if empty {
            net::shared().shutdown();
        }
        if let Some(id) = id {
            unsafe { (id.destroy_instance)(instance, p_allocator) };
        }
    }

    unsafe extern "C" fn hooked_create_xlib_surface(
        instance: VkInstance,
        p_create_info: *const VkXlibSurfaceCreateInfoKHR,
        p_allocator: *const c_void,
        p_surface: *mut VkSurfaceKHR,
    ) -> VkResult {
        let key = unsafe { dispatch_key(instance) };
        let f = INSTANCES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).and_then(|d| d.create_xlib_surface);
        let Some(f) = f else { return -3 };
        let res = unsafe { f(instance, p_create_info, p_allocator, p_surface) };
        if res == VK_SUCCESS && !p_create_info.is_null() && !p_surface.is_null() {
            let win = unsafe { (*p_create_info).window as u64 };
            let surf = unsafe { *p_surface };
            SURFACES.lock().unwrap_or_else(|e| e.into_inner()).insert((key, surf), SurfaceKind::X11(win));
        }
        res
    }

    unsafe extern "C" fn hooked_create_xcb_surface(
        instance: VkInstance,
        p_create_info: *const VkXcbSurfaceCreateInfoKHR,
        p_allocator: *const c_void,
        p_surface: *mut VkSurfaceKHR,
    ) -> VkResult {
        let key = unsafe { dispatch_key(instance) };
        let f = INSTANCES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).and_then(|d| d.create_xcb_surface);
        let Some(f) = f else { return -3 };
        let res = unsafe { f(instance, p_create_info, p_allocator, p_surface) };
        if res == VK_SUCCESS && !p_create_info.is_null() && !p_surface.is_null() {
            let win = unsafe { (*p_create_info).window as u64 };
            let surf = unsafe { *p_surface };
            SURFACES.lock().unwrap_or_else(|e| e.into_inner()).insert((key, surf), SurfaceKind::X11(win));
        }
        res
    }

    unsafe extern "C" fn hooked_create_wayland_surface(
        instance: VkInstance,
        p_create_info: *const VkWaylandSurfaceCreateInfoKHR,
        p_allocator: *const c_void,
        p_surface: *mut VkSurfaceKHR,
    ) -> VkResult {
        let key = unsafe { dispatch_key(instance) };
        let f = INSTANCES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).and_then(|d| d.create_wayland_surface);
        let Some(f) = f else { return -3 };
        let res = unsafe { f(instance, p_create_info, p_allocator, p_surface) };
        if res == VK_SUCCESS && !p_create_info.is_null() && !p_surface.is_null() {
            let surf = unsafe { *p_surface };
            let ci = unsafe { &*p_create_info };
            if surf != 0 && !ci.display.is_null() && !ci.surface.is_null() {
                // The app owns both Wayland pointers. Record only the WSI kind.
                SURFACES.lock().unwrap_or_else(|e| e.into_inner()).insert((key, surf), SurfaceKind::Wayland);
            }
        }
        res
    }

    unsafe extern "C" fn hooked_destroy_surface(
        instance: VkInstance,
        surface: VkSurfaceKHR,
        p_allocator: *const c_void,
    ) {
        let key = unsafe { dispatch_key(instance) };
        let surface_key = (key, surface);
        half_rate::surface_destroyed(surface_key);
        let retired = SWAPCHAINS.lock().unwrap_or_else(|e| e.into_inner()).retire_surface(surface_key);
        for entry in retired { retire_tearing_control(&entry); }
        SURFACES.lock().unwrap_or_else(|e| e.into_inner()).remove(&surface_key);
        let f = INSTANCES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).and_then(|d| d.destroy_surface);
        if let Some(f) = f {
            unsafe { f(instance, surface, p_allocator) };
        }
    }

    unsafe extern "C" fn hooked_create_device(
        physical_device: VkPhysicalDevice,
        p_create_info: *const VkDeviceCreateInfo,
        p_allocator: *const c_void,
        p_device: *mut VkDevice,
    ) -> VkResult {
        let link_ci = find_layer_dev_link(p_create_info);
        if link_ci.is_null() {
            return -3;
        }
        let link = unsafe { (*link_ci).pLayerInfo };
        if link.is_null() {
            return -3;
        }
        let next_gipa = unsafe { (*link).pfnNextGetInstanceProcAddr };
        let next_gdpa = unsafe { (*link).pfnNextGetDeviceProcAddr };
        unsafe { (*link_ci).pLayerInfo = (*link).pNext };

        let Some(next_create): Option<PFN_vkCreateDevice> = (unsafe { load_inst_fn(next_gipa, ptr::null_mut(), c"vkCreateDevice") }) else {
            return -3;
        };
        let res = unsafe { next_create(physical_device, p_create_info, p_allocator, p_device) };
        if res != VK_SUCCESS || p_device.is_null() {
            return res;
        }

        let dev = unsafe { *p_device };
        let dev_key = unsafe { dispatch_key(dev) };
        let inst_key = unsafe { dispatch_key(physical_device) };
        unsafe { half_rate::device_created(dev_key, inst_key, physical_device, p_create_info, next_gipa) };

        let mut mem_props = VkPhysicalDeviceMemoryProperties::default();
        if let Some(get_mem) = INSTANCES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&inst_key)
            .and_then(|d| d.get_physical_device_memory_properties)
        {
            unsafe { get_mem(physical_device, &mut mem_props) };
        }

        let mut graphics_families = Vec::new();
        if let Some(query) = INSTANCES.lock().unwrap_or_else(|e| e.into_inner()).get(&inst_key).and_then(|d| d.queue_family_properties) {
            let mut count = 0;
            unsafe { query(physical_device, &mut count, ptr::null_mut()) };
            let mut props = vec![VkQueueFamilyProperties::default(); count as usize];
            unsafe { query(physical_device, &mut count, props.as_mut_ptr()) };
            graphics_families.extend(props.iter().take(count as usize).map(|p| p.queueFlags & 1 != 0));
        }

        if let Some(dd) = unsafe { load_device_dispatch(next_gdpa, dev) } {
            DEVICES.lock().unwrap_or_else(|e| e.into_inner()).insert(
                dev_key,
                DeviceState {
                    device: dev,
                    dd,
                    phys: physical_device,
                    inst_key,
                    mem_props,
                    graphics_families,
                },
            );
        }
        res
    }

    unsafe fn load_device_dispatch(gdpa: PFN_vkGetDeviceProcAddr, dev: VkDevice) -> Option<DeviceDispatch> {
        unsafe {
            Some(DeviceDispatch {
                get_device_proc_addr: gdpa,
                destroy_device: load_dev_fn(gdpa, dev, c"vkDestroyDevice")?,
                get_device_queue: load_dev_fn(gdpa, dev, c"vkGetDeviceQueue")?,
                get_device_queue2: load_dev_fn(gdpa, dev, c"vkGetDeviceQueue2"),
                create_swapchain: load_dev_fn(gdpa, dev, c"vkCreateSwapchainKHR"),
                destroy_swapchain: load_dev_fn(gdpa, dev, c"vkDestroySwapchainKHR"),
                get_swapchain_images: load_dev_fn(gdpa, dev, c"vkGetSwapchainImagesKHR"),
                queue_present: load_dev_fn(gdpa, dev, c"vkQueuePresentKHR"),
                queue_submit: load_dev_fn(gdpa, dev, c"vkQueueSubmit")?,
                queue_wait_idle: load_dev_fn(gdpa, dev, c"vkQueueWaitIdle")?,
                device_wait_idle: load_dev_fn(gdpa, dev, c"vkDeviceWaitIdle")?,

                create_command_pool: load_dev_fn(gdpa, dev, c"vkCreateCommandPool")?,
                destroy_command_pool: load_dev_fn(gdpa, dev, c"vkDestroyCommandPool")?,
                allocate_command_buffers: load_dev_fn(gdpa, dev, c"vkAllocateCommandBuffers")?,
                begin_command_buffer: load_dev_fn(gdpa, dev, c"vkBeginCommandBuffer")?,
                end_command_buffer: load_dev_fn(gdpa, dev, c"vkEndCommandBuffer")?,
                reset_command_buffer: load_dev_fn(gdpa, dev, c"vkResetCommandBuffer")?,

                create_semaphore: load_dev_fn(gdpa, dev, c"vkCreateSemaphore")?,
                destroy_semaphore: load_dev_fn(gdpa, dev, c"vkDestroySemaphore")?,
                create_fence: load_dev_fn(gdpa, dev, c"vkCreateFence")?,
                destroy_fence: load_dev_fn(gdpa, dev, c"vkDestroyFence")?,
                wait_for_fences: load_dev_fn(gdpa, dev, c"vkWaitForFences")?,
                reset_fences: load_dev_fn(gdpa, dev, c"vkResetFences")?,

                create_image: load_dev_fn(gdpa, dev, c"vkCreateImage")?,
                destroy_image: load_dev_fn(gdpa, dev, c"vkDestroyImage")?,
                get_image_memory_requirements: load_dev_fn(gdpa, dev, c"vkGetImageMemoryRequirements")?,
                bind_image_memory: load_dev_fn(gdpa, dev, c"vkBindImageMemory")?,
                create_image_view: load_dev_fn(gdpa, dev, c"vkCreateImageView")?,
                destroy_image_view: load_dev_fn(gdpa, dev, c"vkDestroyImageView")?,

                create_buffer: load_dev_fn(gdpa, dev, c"vkCreateBuffer")?,
                destroy_buffer: load_dev_fn(gdpa, dev, c"vkDestroyBuffer")?,
                get_buffer_memory_requirements: load_dev_fn(gdpa, dev, c"vkGetBufferMemoryRequirements")?,
                bind_buffer_memory: load_dev_fn(gdpa, dev, c"vkBindBufferMemory")?,
                allocate_memory: load_dev_fn(gdpa, dev, c"vkAllocateMemory")?,
                free_memory: load_dev_fn(gdpa, dev, c"vkFreeMemory")?,
                map_memory: load_dev_fn(gdpa, dev, c"vkMapMemory")?,
                unmap_memory: load_dev_fn(gdpa, dev, c"vkUnmapMemory")?,

                create_shader_module: load_dev_fn(gdpa, dev, c"vkCreateShaderModule")?,
                destroy_shader_module: load_dev_fn(gdpa, dev, c"vkDestroyShaderModule")?,
                create_render_pass: load_dev_fn(gdpa, dev, c"vkCreateRenderPass")?,
                destroy_render_pass: load_dev_fn(gdpa, dev, c"vkDestroyRenderPass")?,
                create_framebuffer: load_dev_fn(gdpa, dev, c"vkCreateFramebuffer")?,
                destroy_framebuffer: load_dev_fn(gdpa, dev, c"vkDestroyFramebuffer")?,
                create_descriptor_set_layout: load_dev_fn(gdpa, dev, c"vkCreateDescriptorSetLayout")?,
                destroy_descriptor_set_layout: load_dev_fn(gdpa, dev, c"vkDestroyDescriptorSetLayout")?,
                create_descriptor_pool: load_dev_fn(gdpa, dev, c"vkCreateDescriptorPool")?,
                destroy_descriptor_pool: load_dev_fn(gdpa, dev, c"vkDestroyDescriptorPool")?,
                allocate_descriptor_sets: load_dev_fn(gdpa, dev, c"vkAllocateDescriptorSets")?,
                free_descriptor_sets: load_dev_fn(gdpa, dev, c"vkFreeDescriptorSets")?,
                update_descriptor_sets: load_dev_fn(gdpa, dev, c"vkUpdateDescriptorSets")?,
                create_sampler: load_dev_fn(gdpa, dev, c"vkCreateSampler")?,
                destroy_sampler: load_dev_fn(gdpa, dev, c"vkDestroySampler")?,
                create_pipeline_layout: load_dev_fn(gdpa, dev, c"vkCreatePipelineLayout")?,
                destroy_pipeline_layout: load_dev_fn(gdpa, dev, c"vkDestroyPipelineLayout")?,
                create_graphics_pipelines: load_dev_fn(gdpa, dev, c"vkCreateGraphicsPipelines")?,
                destroy_pipeline: load_dev_fn(gdpa, dev, c"vkDestroyPipeline")?,

                cmd_pipeline_barrier: load_dev_fn(gdpa, dev, c"vkCmdPipelineBarrier")?,
                cmd_copy_buffer_to_image: load_dev_fn(gdpa, dev, c"vkCmdCopyBufferToImage")?,
                cmd_copy_image_to_buffer: load_dev_fn(gdpa, dev, c"vkCmdCopyImageToBuffer"),
                cmd_begin_render_pass: load_dev_fn(gdpa, dev, c"vkCmdBeginRenderPass")?,
                cmd_end_render_pass: load_dev_fn(gdpa, dev, c"vkCmdEndRenderPass")?,
                cmd_bind_pipeline: load_dev_fn(gdpa, dev, c"vkCmdBindPipeline")?,
                cmd_set_viewport: load_dev_fn(gdpa, dev, c"vkCmdSetViewport")?,
                cmd_set_scissor: load_dev_fn(gdpa, dev, c"vkCmdSetScissor")?,
                cmd_push_constants: load_dev_fn(gdpa, dev, c"vkCmdPushConstants")?,
                cmd_bind_vertex_buffers: load_dev_fn(gdpa, dev, c"vkCmdBindVertexBuffers")?,
                cmd_bind_index_buffer: load_dev_fn(gdpa, dev, c"vkCmdBindIndexBuffer")?,
                cmd_bind_descriptor_sets: load_dev_fn(gdpa, dev, c"vkCmdBindDescriptorSets")?,
                cmd_draw_indexed: load_dev_fn(gdpa, dev, c"vkCmdDrawIndexed")?,
            })
        }
    }

    unsafe extern "C" fn hooked_destroy_device(device: VkDevice, p_allocator: *const c_void) {
        if device.is_null() {
            return;
        }
        let key = unsafe { dispatch_key(device) };
        // Remove matching swapchains under the map lock, then destroy their renderers outside it.
        wayland_tearing::retire_device(key);
        let removed = SWAPCHAINS.lock().unwrap_or_else(|e| e.into_inner()).take_device(key);
        for entry in removed { teardown(entry); }
        let state = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        if let Some(state) = state {
            // Renderer teardown above may wait on an individual queue. Do not
            // acquire all its gates until those renderer drops have completed.
            with_device_queues(key, || {
                // Remove old gates before the downstream driver recycles any handles.
                QUEUES.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, info| info.device_key != key);
                unsafe { half_rate::device_destroyed(key, device, state.dd.get_device_proc_addr) };
                unsafe { (state.dd.destroy_device)(device, p_allocator) }
            });
        }
    }

    unsafe extern "C" fn hooked_get_device_queue(
        device: VkDevice,
        queue_family_index: u32,
        queue_index: u32,
        p_queue: *mut VkQueue,
    ) {
        let key = unsafe { dispatch_key(device) };
        let f = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).map(|s| s.dd.get_device_queue);
        if let Some(f) = f {
            unsafe { f(device, queue_family_index, queue_index, p_queue) };
            if !p_queue.is_null() {
                let q = unsafe { *p_queue } as usize;
                if q == 0 { return; }
                QUEUES.lock().unwrap_or_else(|e| e.into_inner()).entry(q).or_insert_with(|| QueueInfo { gate: Arc::default(), family: queue_family_index, device_key: key });
            }
        }
    }

    unsafe extern "C" fn hooked_get_device_queue2(
        device: VkDevice,
        p_queue_info: *const VkDeviceQueueInfo2,
        p_queue: *mut VkQueue,
    ) {
        let key = unsafe { dispatch_key(device) };
        let f = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).and_then(|s| s.dd.get_device_queue2);
        if let Some(f) = f {
            unsafe { f(device, p_queue_info, p_queue) };
            if !p_queue.is_null() && !p_queue_info.is_null() {
                let q = unsafe { *p_queue } as usize;
                if q == 0 { return; }
                let fam = unsafe { (*p_queue_info).queueFamilyIndex };
                QUEUES.lock().unwrap_or_else(|e| e.into_inner()).entry(q).or_insert_with(|| QueueInfo { gate: Arc::default(), family: fam, device_key: key });
            }
        }
    }

    /// Usage flags the overlay layer requests on top of the game's swapchain:
    /// `COLOR_ATTACHMENT_BIT` for overlay drawing and `TRANSFER_SRC_BIT` for F12 screenshots.
    const OVERLAY_SWAPCHAIN_USAGE_BITS: VkFlags =
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;

    /// Attach only the missing overlay usage bits explicitly advertised by
    /// `VkSurfaceCapabilitiesKHR::supportedUsageFlags`.
    fn augment_swapchain_usage(orig_usage: VkFlags, supported_usage_flags: VkFlags) -> VkFlags {
        let missing = OVERLAY_SWAPCHAIN_USAGE_BITS & !orig_usage;
        orig_usage | (supported_usage_flags & missing)
    }

    unsafe extern "C" fn hooked_create_swapchain(
        device: VkDevice,
        p_create_info: *const VkSwapchainCreateInfoKHR,
        p_allocator: *const c_void,
        p_swapchain: *mut VkSwapchainKHR,
    ) -> VkResult {
        let dev_key = unsafe { dispatch_key(device) };
        let (create_fn, phys, inst_key) = {
            let g = DEVICES.lock().unwrap_or_else(|e| e.into_inner());
            let Some(st) = g.get(&dev_key) else { return -3 };
            (st.dd.create_swapchain, st.phys, st.inst_key)
        };
        let Some(create_fn) = create_fn else { return -3 };
        // When the overlay is disabled, forward swapchain creation verbatim with
        // zero mutation of imageUsage, surface capability queries, or state tracking.
        if !net::is_enabled() {
            return unsafe { create_fn(device, p_create_info, p_allocator, p_swapchain) };
        }
        if p_create_info.is_null() {
            return unsafe { create_fn(device, p_create_info, p_allocator, p_swapchain) };
        }

        let mut ci = unsafe { *p_create_info };
        let orig_usage = ci.imageUsage;
        // Only attach COLOR_ATTACHMENT_BIT / TRANSFER_SRC_BIT when supported by
        // surface capabilities.
        if (orig_usage & OVERLAY_SWAPCHAIN_USAGE_BITS) != OVERLAY_SWAPCHAIN_USAGE_BITS {
            let caps_fn = INSTANCES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&inst_key)
                .and_then(|d| d.get_physical_device_surface_capabilities);
            if let Some(caps_fn) = caps_fn {
                let mut caps: VkSurfaceCapabilitiesKHR = unsafe { std::mem::zeroed() };
                if unsafe { caps_fn(phys, ci.surface, &mut caps) } == VK_SUCCESS {
                    ci.imageUsage = augment_swapchain_usage(orig_usage, caps.supportedUsageFlags);
                }
            }
        }
        let mutated_usage = ci.imageUsage != orig_usage;

        // Retire at the creation attempt, including when the downstream creation fails.
        // Already-acquired images are still passed through until the application destroys it.
        if ci.oldSwapchain != 0 {
            half_rate::chain_retired(dev_key, ci.oldSwapchain);
            let old = SWAPCHAINS.lock().unwrap_or_else(|e| e.into_inner()).retire((dev_key, ci.oldSwapchain));
            if let Some(old) = old { retire_tearing_control(&old); }
        }
        let mut res = if mutated_usage {
            unsafe { create_fn(device, &ci, p_allocator, p_swapchain) }
        } else {
            unsafe { create_fn(device, p_create_info, p_allocator, p_swapchain) }
        };
        if res != VK_SUCCESS && mutated_usage {
            // If adding TRANSFER_SRC_BIT / COLOR_ATTACHMENT_BIT caused swapchain
            // creation to fail, retry once with the caller's original create info.
            ci.imageUsage = orig_usage;
            res = unsafe { create_fn(device, p_create_info, p_allocator, p_swapchain) };
        }
        half_rate::device_result(dev_key, res);
        record_pacing_device_result(dev_key, res);
        if res == VK_SUCCESS && !p_swapchain.is_null() {
            let sw = unsafe { *p_swapchain };
            if sw != 0 {
                let can_color_att = (ci.imageUsage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT) != 0;
                let surface = (inst_key, ci.surface);
                let present_source = NEXT_PRESENT_SOURCE.fetch_add(1, Ordering::Relaxed);
                let native = SURFACES.lock().unwrap_or_else(|e| e.into_inner())
                    .get(&surface).is_some_and(|kind| matches!(kind, SurfaceKind::Wayland));
                {
                    let mut chains = SWAPCHAINS.lock().unwrap_or_else(|e| e.into_inner());
                    // This may be a second live window. Invalidate before making
                    // it visible to concurrent present selection.
                    net::shared().invalidate_public_shot();
                    chains.live.insert((dev_key, sw), Arc::new(Entry {
                        surface,
                        present_source,
                        // Known single-layer native game color surface only.
                        // Protected/extension/unknown swapchains stay on their
                        // existing legacy path; never guess readback support.
                        public_source: native && ci.flags == 0 && ci.pNext.is_null()
                            && ci.imageArrayLayers == 1
                            && orig_usage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT != 0,
                        fixed_mode: wayland_tearing::FixedMode::new(ci.presentMode, native && ci.pNext.is_null()
                            && ci.imageExtent.width >= 128 && ci.imageExtent.height >= 128),
                        last_tear_local: AtomicU64::new(0),
                        retired: AtomicBool::new(false),
                        state: Mutex::new(SwapchainState {
                            device, device_key: dev_key, format: ci.imageFormat,
                            can_copy_src: (ci.imageUsage & VK_IMAGE_USAGE_TRANSFER_SRC_BIT) != 0,
                            width: ci.imageExtent.width, height: ci.imageExtent.height,
                            renderer: None, ordinary_seed_pending: true, init_failed: !can_color_att,
                        }),
                    }));
                    // Pacing is independent of overlay rendering usage, the
                    // graphics queue family, and whether the app uses VRS.
                    // A splash/helper chain is not a gameplay authority.
                    if native && ci.imageExtent.width >= 128 && ci.imageExtent.height >= 128 {
                        frame_pacing::register(dev_key, inst_key, present_source);
                    }
                }
                // Inspect only original native color targets, not transfers
                // or attachment usage the HUD layer added on the app's behalf.
                if native && ci.imageArrayLayers == 1
                    && orig_usage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT != 0
                {
                    unsafe {
                        half_rate::chain_created(device, dev_key, sw, present_source, surface, ci.imageFormat);
                    }
                }
            }
        }
        res
    }

    unsafe extern "C" fn hooked_destroy_swapchain(
        device: VkDevice,
        swapchain: VkSwapchainKHR,
        p_allocator: *const c_void,
    ) {
        if swapchain == 0 {
            return;
        }
        let dev_key = unsafe { dispatch_key(device) };
        half_rate::chain_retired(dev_key, swapchain);
        let removed = SWAPCHAINS.lock().unwrap_or_else(|e| e.into_inner()).take((dev_key, swapchain));
        if let Some(entry) = removed { teardown(entry); }
        let f = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&dev_key).and_then(|s| s.dd.destroy_swapchain);
        if let Some(f) = f {
            unsafe { f(device, swapchain, p_allocator) };
        }
    }

    fn record_pacing_device_result(dev_key: usize, result: VkResult) {
        if result == VK_VRS_DEVICE_LOST {
            frame_pacing::device_lost(dev_key);
            wayland_tearing::retire_device(dev_key);
        }
    }

    fn accepted_present(result: VkResult, per_chain: Option<VkResult>) -> bool {
        matches!(result, VK_SUCCESS | VK_SUBOPTIMAL_KHR)
            && per_chain.is_none_or(|r| matches!(r, VK_SUCCESS | VK_SUBOPTIMAL_KHR))
    }

    unsafe extern "C" fn hooked_queue_present(
        queue: VkQueue,
        p_present_info: *const VkPresentInfoKHR,
    ) -> VkResult {
        let dev_key = unsafe { dispatch_key(queue) };
        let present_fn = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&dev_key).and_then(|s| s.dd.queue_present);
        let Some(present_fn) = present_fn else { return -3 };

        if queue.is_null() || p_present_info.is_null() { return -3; }

        let pi = unsafe { *p_present_info };
        if pi.swapchainCount == 0 || pi.pSwapchains.is_null() || pi.pImageIndices.is_null() {
            return -3;
        }
        let sw_handle = unsafe { *pi.pSwapchains };
        let img_idx = unsafe { *pi.pImageIndices };

        let record_result = |result| {
            record_pacing_device_result(dev_key, result);
            if matches!(result, VK_ERROR_OUT_OF_DATE_KHR | VK_ERROR_SURFACE_LOST_KHR) {
                let mut retired = Vec::new();
                let mut chains = SWAPCHAINS.lock().unwrap_or_else(|e| e.into_inner());
                for i in 0..pi.swapchainCount as usize {
                    // Preserve healthy siblings when the caller requested per-chain results.
                    let item = if pi.pResults.is_null() { result } else { unsafe { *pi.pResults.add(i) } };
                    if matches!(item, VK_ERROR_OUT_OF_DATE_KHR | VK_ERROR_SURFACE_LOST_KHR) {
                        let sw = unsafe { *pi.pSwapchains.add(i) };
                        half_rate::chain_retired(dev_key, sw);
                        if let Some(entry) = chains.retire((dev_key, sw)) { retired.push(entry); }
                    }
                }
                drop(chains);
                for entry in retired { retire_tearing_control(&entry); }
            }
            result
        };
        let observed_mode = std::cell::Cell::new(None);
        let forward = |provided, direct, pace: Option<(&Entry, Option<frame_pacing::Waited>)>, local: Option<u64>| with_queue(queue, || unsafe {
            let call = pace.and_then(|(entry, waited)| {
                frame_pacing::before_present(entry.present_source, waited, || !entry.retired.load(Ordering::Acquire))
            });
            let wsi = net::is_enabled().then(|| {
                let source = local.and_then(|local| {
                    let (entry, _) = pace?;
                    if entry.retired.load(Ordering::Acquire) { return None; }
                    Some(wayland_tearing::Source {
                        local, chain: entry.present_source, device: dev_key,
                        instance: entry.surface.0, mode: entry.fixed_mode.get()?,
                    })
                });
                wayland_tearing::begin(source)
            });
            let half_mark = net::is_enabled().then(|| half_rate::frame_mark(dev_key)).flatten();
            let r = present_fn(queue, provided);
            if let Some(wsi) = wsi {
                // The driver need not initialize pResults on aggregate failure.
                let ok = local.is_some() && pi.swapchainCount == 1 && accepted_present(r, None)
                    && accepted_present(r, (!pi.pResults.is_null()).then(|| *pi.pResults))
                    && pace.is_some_and(|(e, _)| !e.retired.load(Ordering::Acquire) && e.fixed_mode.get().is_some());
                observed_mode.set(wsi.finish(ok, if ok { net::shared().connection_generation() } else { 0 }));
            }
            if let (Some(call), Some((entry, _))) = (call, pace) {
                let after = Instant::now();
                // A failed aggregate operation need not populate every item.
                // With a single chain and no pResults, aggregate is its result.
                let per_chain = (accepted_present(r, None) && !pi.pResults.is_null()).then(|| *pi.pResults);
                frame_pacing::after_present(call, after, r, per_chain, || !entry.retired.load(Ordering::Acquire));
            }
            if net::is_enabled() {
                half_rate::presented(dev_key, queue, &pi, r, direct, half_mark);
            }
            r
        });
        let passthrough = || record_result(forward(p_present_info, true, None, None));
        if !net::is_enabled() { return passthrough(); }
        let (entry, _mixed) = {
            let chains = SWAPCHAINS.lock().unwrap_or_else(|e| e.into_inner());
            if !pi.pNext.is_null() {
                // Do not parse or mutate a foreign extension list. An application may
                // select another mode persistently, including in a multi-chain call.
                for i in 0..pi.swapchainCount as usize {
                    let handle = unsafe { *pi.pSwapchains.add(i) };
                    if let Some(e) = chains.live.get(&(dev_key, handle)) {
                        e.fixed_mode.note_extended_present();
                        wayland_tearing::retire_chain(e.present_source);
                    }
                }
            }
            let mixed = (pi.swapchainCount > 1).then(|| {
                // Keep the affected sources unattributable until this whole
                // mixed call has returned, even on a different queue.
                frame_pacing::ambiguous((0..pi.swapchainCount as usize).filter_map(|i| {
                    let handle = unsafe { *pi.pSwapchains.add(i) };
                    chains.live.get(&(dev_key, handle)).map(|entry| entry.present_source)
                }))
            });
            (chains.live.get(&(dev_key, sw_handle)).cloned(), mixed)
        };
        let Some(sw_entry) = entry else {
            net::shared().invalidate_public_shot();
            return passthrough();
        };
        let native_pacing = pi.swapchainCount == 1
            && SURFACES.lock().unwrap_or_else(|e| e.into_inner())
                .get(&sw_entry.surface).is_some_and(|kind| matches!(kind, SurfaceKind::Wayland))
            && QUEUES.lock().unwrap_or_else(|e| e.into_inner())
                .get(&(queue as usize)).is_some_and(|q| q.device_key == dev_key);
        // This proof is rechecked under the actual registry lock immediately
        // before a single-use public dispatch, and again after native Present.
        let public_candidate = || {
            if !native_pacing || !sw_entry.public_source || !pi.pNext.is_null()
                || (pi.waitSemaphoreCount != 0 && pi.pWaitSemaphores.is_null())
                || sw_entry.retired.load(Ordering::Acquire)
            { return None; }
            let chains=SWAPCHAINS.lock().ok()?;
            if !chains.unique_public_entry((dev_key,sw_handle),&sw_entry) { return None; }
            Some(net::shared().public_present_epoch())
        };
        if public_candidate().is_none() {net::shared().invalidate_public_shot();}
        let _unattributed = (!native_pacing && pi.swapchainCount == 1)
            .then(|| frame_pacing::ambiguous([sw_entry.present_source]));
        let pace = native_pacing.then(|| {
            // The wait can be revoked, and neither the queue nor swapchain
            // nor device-state mutex is held while the thread is sleeping.
            let waited = frame_pacing::wait(sw_entry.present_source, || !sw_entry.retired.load(Ordering::Acquire));
            (sw_entry.as_ref(), waited)
        });

        // Keep the per-swapchain lock held across `present_fn` whenever we
        // chain `done_sem` so concurrent `vkDestroySwapchainKHR` /
        // `vkDestroyDevice` cannot destroy `slot.done_sem` mid-present.
        let mut sw = sw_entry.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut native_present = None;
        let mut drew_overlay = false;
        let mut public_present = None;
        let mut public_ticket = None;
        let mut public_result = None;
        let done_sem = catch_unwind(AssertUnwindSafe(|| unsafe {
            if sw_entry.retired.load(Ordering::Acquire) {
                return None;
            }

            let wait_sems: &[VkSemaphore] = if pi.waitSemaphoreCount > 0 && !pi.pWaitSemaphores.is_null() {
                std::slice::from_raw_parts(pi.pWaitSemaphores, pi.waitSemaphoreCount as usize)
            } else {
                &[]
            };

            let queue_family = QUEUES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(queue as usize))
                .filter(|i| i.device_key == dev_key)
                .map(|i| i.family)?;

            if sw.device_key != dev_key || sw.renderer.as_ref().is_some_and(|r| r.queue_family != queue_family)
                || !DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&dev_key)?
                    .graphics_families.get(queue_family as usize).copied().unwrap_or(false)
            { return None; }

            // Ignore tiny helper/dummy swapchains (e.g. launcher splash windows).
            if sw.width < 128 || sw.height < 128 {
                return None;
            }

            let target = SURFACES.lock().unwrap_or_else(|e| e.into_inner()).get(&sw_entry.surface).copied();
            if let Some(target) = target {
                SWAPCHAINS.lock().unwrap_or_else(|e| e.into_inner())
                    .publish_input((dev_key, sw_handle), &sw_entry, target);
            }
            input::ensure_started();
            net::shared().update_size(sw.width, sw.height);

            // Leave the legacy non-Wayland timing path unchanged. Native
            // Wayland only observes the selected, accepted real present below.
            if matches!(target, Some(SurfaceKind::Wayland)) {
                if pi.swapchainCount == 1 {
                    native_present = Some(net::shared().connection_generation());
                }
            } else if let Ok(mut g) = FPS.lock() {
                let st = g.get_or_insert_with(|| FpsTracker { frames: 0, since: Instant::now() });
                st.frames += 1;
                let elapsed = st.since.elapsed().as_secs_f32();
                if elapsed >= 1.0 {
                    let fps = (st.frames as f32 / elapsed).round() as u32;
                    net::shared().send(FromGame::Fps(fps));
                    st.frames = 0;
                    st.since = Instant::now();
                }
            }

            // Capture eligibility follows the real game image, not the most
            // recent ordinary overlay frame or any terminal's last receipt.
            if let Some(epoch)=public_candidate() {
                if sw.can_copy_src && !sw.init_failed
                    && crate::renderer::vk_pixel_kind(sw.format).is_some()
                    && sw.width<=3840 && sw.height<=2160
                {
                    public_present=native_present.map(|local|(local,(sw.width,sw.height),epoch));
                } else {
                    net::shared().invalidate_public_shot();
                }
            }
            let take_shot = net::shared().take_screenshot_request();
            // Keep legacy F12 untouched and never consume the same waits twice.
            // A simultaneous legacy request takes its normal path; the scoped
            // public ticket may only use a later eligible, still-live present.
            let public=(!take_shot).then(||{
                let (local,size,epoch)=public_present?;
                if epoch!=net::shared().public_present_epoch(){return None;}
                net::shared().take_public_shot(local,sw_entry.present_source,size)
            }).flatten();
            if let Some(public)=public {
                let ticket=public.ticket;
                public_ticket=Some(ticket);
                if !net::shared().public_shot_current(ticket) {
                    public_result=Some(Err(()));
                    return None;
                }
                if sw.renderer.is_none() && !sw.init_failed {
                    let dev_info={
                        let g=DEVICES.lock().unwrap_or_else(|e|e.into_inner());
                        g.get(&sw.device_key).map(|d|(d.dd.clone(),d.mem_props))
                    };
                    if let Some((dd,mem_props))=dev_info {
                        sw.renderer=OverlayRenderer::new(sw.device,dd,mem_props,queue_family,
                            sw_handle,sw.format,sw.can_copy_src,sw.width,sw.height);
                        if sw.renderer.is_none(){ sw.init_failed=true; }
                    }
                }
                let Some(renderer)=sw.renderer.as_mut() else {
                    public_result=Some(Err(()));
                    return None;
                };
                // No ordinary atlas seed/drain, private Frame, cursor or legacy
                // screenshot is passed into the signed isolated renderer.
                // It consumes these waits at most once and owns fence cleanup.
                let (sem,result)=with_queue(queue,||{
                    if !net::shared().public_shot_current(ticket) {
                        return (None,Some(Err(())));
                    }
                    renderer.process_public_shot_present(queue,img_idx,wait_sems,
                        Some(&public.frame),public.tex_ops)
                });
                drew_overlay=sem.is_some() && renderer.submitted_overlay_draw();
                public_result=Some(if drew_overlay {result.unwrap_or(Err(()))} else {Err(())});
                // Even a failed readback may have submitted and consumed waits.
                // Always honor the returned semaphore, never retry old waits.
                return sem;
            }

            let frame = net::shared().current_frame();
            let mut tex_ops = net::shared().drain_tex_ops();
            if frame.is_none() && tex_ops.is_empty() && !take_shot {
                return None;
            }

            if sw.renderer.is_none() && !sw.init_failed {
                let dev_info = {
                    let g = DEVICES.lock().unwrap_or_else(|e| e.into_inner());
                    g.get(&sw.device_key).map(|d| (d.dd.clone(), d.mem_props))
                };
                if let Some((dd, mem_props)) = dev_info {
                    sw.renderer = OverlayRenderer::new(sw.device, dd, mem_props, queue_family, sw_handle, sw.format, sw.can_copy_src, sw.width, sw.height);
                    if sw.renderer.is_none() {
                        sw.init_failed = true;
                    }
                }
            }

            if sw.renderer.is_some() && sw.ordinary_seed_pending {
                // The renderer may first have been created for an isolated
                // public frame. Its normal namespace still needs the exact
                // ordinary texture snapshot on the next ordinary render.
                let mut seeded=net::shared().snapshot_tex_ops();
                seeded.append(&mut tex_ops);
                tex_ops=seeded;
                sw.ordinary_seed_pending=false;
            }
            let Some(renderer) = sw.renderer.as_mut() else {
                if take_shot {
                    net::shared().send(FromGame::Screenshot(false));
                }
                return None;
            };
            let (done_sem, shot_res) = with_queue(queue, || {
                if matches!(target, Some(SurfaceKind::Wayland)) {
                    renderer.process_native_present(queue, img_idx, wait_sems, frame.as_ref(), tex_ops, take_shot)
                } else {
                    renderer.process_present(queue, img_idx, wait_sems, frame.as_ref(), tex_ops, take_shot)
                }
            });
            drew_overlay = done_sem.is_some() && renderer.submitted_overlay_draw();
            match shot_res {
                Some(Ok((w, h, rgb))) => net::shared().send_screenshot_rgb(w, h, rgb),
                Some(Err(())) => net::shared().send(FromGame::Screenshot(false)),
                None => {}
            }
            done_sem
        }))
        .ok()
        .flatten();

        let res = if let Some(done_sem) = done_sem {
            let mut modified_pi = pi;
            modified_pi.waitSemaphoreCount = 1;
            modified_pi.pWaitSemaphores = &done_sem;
            forward(&modified_pi, false, pace, native_present)
        } else {
            forward(p_present_info, true, pace, native_present)
        };
        let mut accepted_native=false;
        if let Some(generation) = native_present && accepted_present(res, None)
            && !sw_entry.retired.load(Ordering::Acquire)
        {
            let per_chain = (!pi.pResults.is_null()).then(|| unsafe { *pi.pResults });
            if accepted_present(res, per_chain) {
                accepted_native=true;
                net::shared().accepted_wayland_present(generation, sw_entry.present_source,
                    done_sem.is_some() && drew_overlay);
            }
        }
        let observed_mode = observed_mode.get();
        if let Some(proof) = observed_mode {
            sw_entry.last_tear_local.store(proof.local, Ordering::Release);
        }
        drop(sw);
        // Do not publish while entry/queue/registry locks or Vulkan waits are
        // held. A different/failed Present, new chain or resize retires this
        // exact epoch and cannot produce even a scoped success receipt.
        let public_accepted=public_present.filter(|&(local,_,epoch)|accepted_native
            && local!=0 && local==net::shared().connection_generation()
            && public_candidate()==Some(epoch));
        if let Some((local,size,epoch))=public_accepted {
            net::shared().observe_public_present(local,sw_entry.present_source,size,epoch);
        } else {
            net::shared().invalidate_public_shot();
        }
        if let Some(ticket)=public_ticket {
            if public_accepted.is_some() {
                net::shared().finish_public_shot(ticket,public_result.unwrap_or(Err(())));
            } else {
                net::shared().retire_public_ticket(ticket);
            }
        }
        if let Some(proof) = observed_mode
            && !sw_entry.retired.load(Ordering::Acquire)
            && wayland_tearing::native_mode_readback(proof.local, proof.chain) == Some(proof)
        {
            // W35-C30: this is an application-owned WSI surface, NOT an owned
            // wp_tearing_control_v1. Even a verified immediate-mode present cannot
            // acknowledge changing a user's profile, restoring a hint, or scanout.
            net::shared().wayland_tearing_submit(proof.local, proof.chain,
                proof.submit_sequence, false, |_| false);
        }
        record_result(res)
    }

    #[cfg(test)]
    #[test]
    fn uiw15_present_evidence_needs_driver_and_chain_success() {
        assert!(accepted_present(VK_SUCCESS, None));
        assert!(accepted_present(VK_SUBOPTIMAL_KHR, Some(VK_SUCCESS)));
        assert!(!accepted_present(VK_ERROR_OUT_OF_DATE_KHR, Some(VK_SUCCESS)));
        assert!(!accepted_present(VK_SUCCESS, Some(VK_ERROR_SURFACE_LOST_KHR)));
    }

    #[cfg(test)]
    mod lifecycle_tests {
        use super::*;
        use crate::renderer::tests::{mock_dispatch, mock_renderer, MockCounters};
        use std::sync::atomic::{AtomicU32, AtomicU64};

        #[repr(C)]
        struct FakeDriver {
            dispatch_key: usize,
            next_chain: AtomicU64,
            presents: AtomicU32,
            destroys: AtomicU32,
        }
        unsafe extern "C" fn create(dev: VkDevice, ci: *const VkSwapchainCreateInfoKHR,
                _: *const c_void, out: *mut VkSwapchainKHR) -> VkResult {
            if unsafe { (*ci).minImageCount } == u32::MAX { return VK_ERROR_SURFACE_LOST_KHR; }
            let d = unsafe { &*dev.cast::<FakeDriver>() };
            unsafe { *out = d.next_chain.fetch_add(1, Ordering::Relaxed); }
            VK_SUCCESS
        }
        unsafe extern "C" fn destroy(dev: VkDevice, _: VkSwapchainKHR, _: *const c_void) {
            unsafe { &*dev.cast::<FakeDriver>() }.destroys.fetch_add(1, Ordering::Relaxed);
        }
        unsafe extern "C" fn present(queue: VkQueue, p: *const VkPresentInfoKHR) -> VkResult {
            unsafe { &*queue.cast::<FakeDriver>() }.presents.fetch_add(1, Ordering::Relaxed);
            let p = unsafe { &*p };
            if p.waitSemaphoreCount != 1 || p.pWaitSemaphores.is_null()
                || unsafe { *p.pWaitSemaphores } != 24 { return -3; }
            if p.swapchainCount == 2 && !p.pResults.is_null() {
                unsafe { *p.pResults = VK_ERROR_OUT_OF_DATE_KHR; *p.pResults.add(1) = VK_SUCCESS; }
                VK_ERROR_OUT_OF_DATE_KHR
            } else { VK_SUCCESS }
        }

        #[test]
        fn device_idle_gates_are_ordered_unique_and_exclude_other_devices() {
            let a: Arc<Mutex<()>> = Arc::default();
            let b: Arc<Mutex<()>> = Arc::default();
            let other: Arc<Mutex<()>> = Arc::default();
            let mut queues = HashMap::new();
            for (raw, dev, gate) in [(8, 1, &a), (2, 2, &other), (4, 1, &b), (9, 1, &a)] {
                queues.insert(raw, QueueInfo { family: 0, device_key: dev, gate: gate.clone() });
            }
            let gates = device_gates(&queues, 1);
            assert_eq!(gates.len(), 2);
            assert!(Arc::as_ptr(&gates[0]) < Arc::as_ptr(&gates[1]));
            assert!(gates.iter().all(|g| !Arc::ptr_eq(g, &other)));
        }

        #[test]
        fn w50_public_shot_selection_requires_one_exact_live_native_entry(){
            let mut chains=Swapchains::default();
            let make=|public_source|Arc::new(Entry{
                surface:(1,99),retired:AtomicBool::new(false),
                last_tear_local:AtomicU64::new(0),
                fixed_mode:wayland_tearing::FixedMode::new(-1,false),
                present_source:11,public_source,
                state:Mutex::new(SwapchainState{
                    device:ptr::null_mut(),device_key:7,format:0,can_copy_src:false,
                    width:0,height:0,renderer:None,ordinary_seed_pending:true,init_failed:false,
                }),
            });
            let a=make(true);
            let foreign=make(false);
            let recycled=make(true);
            chains.live.insert((7,10),a.clone());
            assert!(chains.unique_public_entry((7,10),&a));
            assert!(!chains.unique_public_entry((7,10),&recycled),"same numeric handle is not the same entry");
            chains.live.insert((8,10),foreign.clone());
            assert!(!chains.unique_public_entry((7,10),&a),"second live chain must not capture");
            chains.live.remove(&(8,10));
            a.retired.store(true,Ordering::Release);
            assert!(!chains.unique_public_entry((7,10),&a));
            chains.live.insert((7,10),foreign.clone());
            assert!(!chains.unique_public_entry((7,10),&foreign));
            assert!(!accepted_present(VK_SUCCESS,Some(VK_ERROR_SURFACE_LOST_KHR)));
            assert!(!accepted_present(VK_ERROR_OUT_OF_DATE_KHR,None));
        }

        #[test]
        fn surface_retirement_is_instance_scoped_and_device_drain_is_idempotent() {
            let mut chains = Swapchains::default();
            let make = |instance| Arc::new(Entry {
                surface: (instance, 99), retired: AtomicBool::new(false),
                last_tear_local: AtomicU64::new(0),
                fixed_mode: wayland_tearing::FixedMode::new(-1, false),
                present_source: NEXT_PRESENT_SOURCE.fetch_add(1, Ordering::Relaxed),
                public_source: false,
                state: Mutex::new(SwapchainState {
                    device: ptr::null_mut(), device_key: 7, format: 0, can_copy_src: false,
                    width: 0, height: 0, renderer: None, ordinary_seed_pending: true, init_failed: false,
                }),
            });
            let a = make(1);
            let b = make(2);
            chains.live.insert((7, 10), a.clone());
            chains.live.insert((8, 10), b.clone());
            assert_eq!(chains.retire_surface((1, 99)).len(), 1);
            assert!(chains.retire_surface((1, 99)).is_empty());
            assert!(a.retired.load(Ordering::Acquire));
            assert!(!b.retired.load(Ordering::Acquire));
            assert_eq!(chains.take_device(7).len(), 1);
            assert!(chains.take_device(7).is_empty());
            assert!(chains.take((8, 10)).is_some());
        }

        #[test]
        fn w17_09_mock_180_presents_recreate_then_destroy() {
            let _enabled = net::set_enabled_for_test(true);
            let mut d = FakeDriver {
                dispatch_key: 0, next_chain: AtomicU64::new(1),
                presents: AtomicU32::new(0), destroys: AtomicU32::new(0),
            };
            let dev = (&mut d as *mut FakeDriver).cast::<c_void>();
            let key = dev as usize;
            d.dispatch_key = key;
            let mut dd = mock_dispatch();
            dd.create_swapchain = Some(create);
            dd.destroy_swapchain = Some(destroy);
            dd.queue_present = Some(present);
            DEVICES.lock().unwrap().insert(key, DeviceState {
                device: dev, dd, phys: ptr::null_mut(), inst_key: 0,
                mem_props: Default::default(), graphics_families: Vec::new(),
            });
            let counts = MockCounters::new(VK_SUCCESS);
            let fallback = MockCounters::new(VK_SUCCESS);
            unsafe {
                let mut ci: VkSwapchainCreateInfoKHR = std::mem::zeroed();
                ci.surface = key as u64;
                ci.imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
                let mut old = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut old), VK_SUCCESS);
                let entry = SWAPCHAINS.lock().unwrap().live[&(key, old)].clone();
                // Mock one outstanding overlay submit/present. The renderer has real owned
                // test handles, but its APIs and the application's WSI are entirely mocked.
                entry.state.lock().unwrap().renderer = Some(mock_renderer(&counts));
                let mut pi: VkPresentInfoKHR = std::mem::zeroed();
                let indices = [0u32; 2];
                pi.swapchainCount = 1;
                pi.pImageIndices = indices.as_ptr();
                pi.pSwapchains = &old;
                let done_sem: VkSemaphore = 24; // waited on by the mock WSI
                pi.waitSemaphoreCount = 1;
                pi.pWaitSemaphores = &done_sem;
                for _ in 0..180 { assert_eq!(hooked_queue_present(dev, &pi), VK_SUCCESS); }
                assert_eq!(d.presents.load(Ordering::Relaxed), 180);

                ci.oldSwapchain = old;
                let mut new = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut new), VK_SUCCESS);
                assert!(entry.retired.load(Ordering::Acquire));
                assert!(entry.state.lock().unwrap().renderer.is_some());
                assert_eq!(counts.queue_waits.load(Ordering::Relaxed), 0);
                assert_eq!(counts.destroy_calls.load(Ordering::Relaxed), 0);
                assert_eq!(hooked_queue_present(dev, &pi), VK_SUCCESS); // acquired before retirement
                hooked_destroy_swapchain(dev, old, ptr::null());
                assert!(entry.state.lock().unwrap().renderer.is_none());
                assert_eq!(counts.queue_waits.load(Ordering::Relaxed), 1);
                let freed = counts.destroy_calls.load(Ordering::Relaxed);
                assert!(freed > 0);
                assert_eq!(d.destroys.load(Ordering::Relaxed), 1);

                ci.oldSwapchain = 0;
                let mut sibling = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sibling), VK_SUCCESS);
                let pair = [new, sibling];
                let mut results = [VK_SUCCESS; 2];
                pi.swapchainCount = 2;
                pi.pSwapchains = pair.as_ptr();
                pi.pResults = results.as_mut_ptr();
                assert_eq!(hooked_queue_present(dev, &pi), VK_ERROR_OUT_OF_DATE_KHR);
                {
                    let chains = SWAPCHAINS.lock().unwrap();
                    assert!(chains.retired.contains_key(&(key, new)));
                    assert!(chains.live.contains_key(&(key, sibling)));
                }
                let pending = SWAPCHAINS.lock().unwrap().retired[&(key, new)].clone();
                pending.state.lock().unwrap().renderer = Some(mock_renderer(&fallback));
                // A failed attempt also retires its old handle, never immediately frees it.
                ci.oldSwapchain = sibling;
                ci.minImageCount = u32::MAX;
                let mut failed = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut failed), VK_ERROR_SURFACE_LOST_KHR);
                assert!(SWAPCHAINS.lock().unwrap().retired.contains_key(&(key, sibling)));
                ci.oldSwapchain = 0;
                ci.minImageCount = 2;
                let mut surface_only = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut surface_only), VK_SUCCESS);
                hooked_destroy_surface(ptr::null_mut(), ci.surface, ptr::null());
                assert!(SWAPCHAINS.lock().unwrap().retired.contains_key(&(key, surface_only)));
                assert!(SWAPCHAINS.lock().unwrap().retired.contains_key(&(key, sibling)));
                hooked_destroy_device(dev, ptr::null());
                assert!(pending.state.lock().unwrap().renderer.is_none());
                assert_eq!(fallback.queue_waits.load(Ordering::Relaxed), 1);
                assert_eq!(counts.destroy_calls.load(Ordering::Relaxed), freed);
            }
        }

        #[test]
        fn create_swapchain_disabled_is_zero_mutation_passthrough() {
            use std::sync::atomic::AtomicUsize;

            #[repr(C)]
            struct PassthroughDriver {
                dispatch_key: usize,
                create_calls: AtomicU32,
                caps_calls: AtomicU32,
                last_ci_ptr: AtomicUsize,
                last_usage: AtomicU32,
                fail_next: AtomicBool,
            }

            unsafe extern "C" fn stub_gipa(_: VkInstance, _: *const c_char) -> PFN_vkVoidFunction { None }
            unsafe extern "C" fn stub_destroy_inst(_: VkInstance, _: *const c_void) {}
            unsafe extern "C" fn mock_caps(
                phys: VkPhysicalDevice,
                _: VkSurfaceKHR,
                out: *mut VkSurfaceCapabilitiesKHR,
            ) -> VkResult {
                let d = unsafe { &*phys.cast::<PassthroughDriver>() };
                d.caps_calls.fetch_add(1, Ordering::Relaxed);
                unsafe {
                    (*out).supportedUsageFlags =
                        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
                }
                VK_SUCCESS
            }
            unsafe extern "C" fn mock_create(
                dev: VkDevice,
                ci: *const VkSwapchainCreateInfoKHR,
                _: *const c_void,
                out: *mut VkSwapchainKHR,
            ) -> VkResult {
                let d = unsafe { &*dev.cast::<PassthroughDriver>() };
                d.create_calls.fetch_add(1, Ordering::Relaxed);
                d.last_ci_ptr.store(ci as usize, Ordering::Relaxed);
                d.last_usage.store(unsafe { (*ci).imageUsage }, Ordering::Relaxed);
                if d.fail_next.load(Ordering::Relaxed) {
                    return VK_ERROR_OUT_OF_DATE_KHR;
                }
                unsafe { *out = 4001 };
                VK_SUCCESS
            }

            let _disabled = net::set_enabled_for_test(false);
            let mut drv = PassthroughDriver {
                dispatch_key: 0,
                create_calls: AtomicU32::new(0),
                caps_calls: AtomicU32::new(0),
                last_ci_ptr: AtomicUsize::new(0),
                last_usage: AtomicU32::new(0),
                fail_next: AtomicBool::new(false),
            };
            let dev = (&mut drv as *mut PassthroughDriver).cast::<c_void>();
            let key = dev as usize;
            drv.dispatch_key = key;

            INSTANCES.lock().unwrap().insert(key, InstanceDispatch {
                get_instance_proc_addr: stub_gipa,
                destroy_instance: stub_destroy_inst,
                create_xlib_surface: None,
                create_xcb_surface: None,
                create_wayland_surface: None,
                destroy_surface: None,
                queue_family_properties: None,
                get_physical_device_memory_properties: None,
                get_physical_device_surface_capabilities: Some(mock_caps),
            });
            let mut dd = mock_dispatch();
            dd.create_swapchain = Some(mock_create);
            DEVICES.lock().unwrap().insert(key, DeviceState {
                device: dev,
                dd,
                phys: dev,
                inst_key: key,
                mem_props: Default::default(),
                graphics_families: Vec::new(),
            });

            unsafe {
                let mut ci: VkSwapchainCreateInfoKHR = std::mem::zeroed();
                ci.surface = key as u64;
                ci.imageUsage = VK_IMAGE_USAGE_TRANSFER_DST_BIT;
                let mut sw = 0;
                let res = hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw);
                assert_eq!(res, VK_SUCCESS);
                assert_eq!(sw, 4001);
                assert_eq!(drv.create_calls.load(Ordering::Relaxed), 1);
                assert_eq!(drv.caps_calls.load(Ordering::Relaxed), 0);
                assert_eq!(drv.last_ci_ptr.load(Ordering::Relaxed), (&ci as *const VkSwapchainCreateInfoKHR) as usize);
                assert_eq!(drv.last_usage.load(Ordering::Relaxed), VK_IMAGE_USAGE_TRANSFER_DST_BIT);
                assert!(!SWAPCHAINS.lock().unwrap().live.contains_key(&(key, sw)));

                // Errors while disabled also pass straight through with zero retries.
                drv.fail_next.store(true, Ordering::Relaxed);
                let mut sw2 = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw2), VK_ERROR_OUT_OF_DATE_KHR);
                assert_eq!(drv.create_calls.load(Ordering::Relaxed), 2);
                assert_eq!(drv.caps_calls.load(Ordering::Relaxed), 0);
            }

            DEVICES.lock().unwrap().remove(&key);
            INSTANCES.lock().unwrap().remove(&key);
        }

        #[test]
        fn create_swapchain_attaches_only_supported_usage_bits() {
            #[repr(C)]
            struct CapsDriver {
                dispatch_key: usize,
                supported_usage: AtomicU32,
                caps_result: std::sync::atomic::AtomicI32,
                last_usage: AtomicU32,
                create_calls: AtomicU32,
                next_sw: AtomicU64,
            }

            unsafe extern "C" fn stub_gipa(_: VkInstance, _: *const c_char) -> PFN_vkVoidFunction { None }
            unsafe extern "C" fn stub_destroy_inst(_: VkInstance, _: *const c_void) {}
            unsafe extern "C" fn mock_caps(
                phys: VkPhysicalDevice,
                _: VkSurfaceKHR,
                out: *mut VkSurfaceCapabilitiesKHR,
            ) -> VkResult {
                let d = unsafe { &*phys.cast::<CapsDriver>() };
                let res = d.caps_result.load(Ordering::Relaxed);
                if res == VK_SUCCESS {
                    unsafe { (*out).supportedUsageFlags = d.supported_usage.load(Ordering::Relaxed) };
                }
                res
            }
            unsafe extern "C" fn mock_create(
                dev: VkDevice,
                ci: *const VkSwapchainCreateInfoKHR,
                _: *const c_void,
                out: *mut VkSwapchainKHR,
            ) -> VkResult {
                let d = unsafe { &*dev.cast::<CapsDriver>() };
                d.create_calls.fetch_add(1, Ordering::Relaxed);
                d.last_usage.store(unsafe { (*ci).imageUsage }, Ordering::Relaxed);
                unsafe { *out = d.next_sw.fetch_add(1, Ordering::Relaxed) };
                VK_SUCCESS
            }

            // Pure helper checks.
            assert_eq!(
                augment_swapchain_usage(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT),
                VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
            );
            assert_eq!(
                augment_swapchain_usage(
                    VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                ),
                VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
            );
            assert_eq!(
                augment_swapchain_usage(VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_USAGE_SAMPLED_BIT),
                VK_IMAGE_USAGE_TRANSFER_DST_BIT
            );

            let _enabled = net::set_enabled_for_test(true);
            let mut drv = CapsDriver {
                dispatch_key: 0,
                supported_usage: AtomicU32::new(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT),
                caps_result: std::sync::atomic::AtomicI32::new(VK_SUCCESS),
                last_usage: AtomicU32::new(0),
                create_calls: AtomicU32::new(0),
                next_sw: AtomicU64::new(5001),
            };
            let dev = (&mut drv as *mut CapsDriver).cast::<c_void>();
            let key = dev as usize;
            drv.dispatch_key = key;

            INSTANCES.lock().unwrap().insert(key, InstanceDispatch {
                get_instance_proc_addr: stub_gipa,
                destroy_instance: stub_destroy_inst,
                create_xlib_surface: None,
                create_xcb_surface: None,
                create_wayland_surface: None,
                destroy_surface: None,
                queue_family_properties: None,
                get_physical_device_memory_properties: None,
                get_physical_device_surface_capabilities: Some(mock_caps),
            });
            let mut dd = mock_dispatch();
            dd.create_swapchain = Some(mock_create);
            DEVICES.lock().unwrap().insert(key, DeviceState {
                device: dev,
                dd,
                phys: dev,
                inst_key: key,
                mem_props: Default::default(),
                graphics_families: Vec::new(),
            });

            unsafe {
                let mut ci: VkSwapchainCreateInfoKHR = std::mem::zeroed();
                ci.surface = key as u64;

                // Surface lacks TRANSFER_SRC_BIT: must not force it.
                ci.imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
                let mut sw1 = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw1), VK_SUCCESS);
                assert_eq!(drv.last_usage.load(Ordering::Relaxed), VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT);
                {
                    let chains = SWAPCHAINS.lock().unwrap();
                    let st = chains.live[&(key, sw1)].state.lock().unwrap();
                    assert!(!st.can_copy_src);
                    assert!(!st.init_failed);
                }

                // Surface supports both: attaches TRANSFER_SRC_BIT and marks can_copy_src.
                drv.supported_usage.store(
                    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                    Ordering::Relaxed,
                );
                let mut sw2 = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw2), VK_SUCCESS);
                assert_eq!(
                    drv.last_usage.load(Ordering::Relaxed),
                    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                );
                {
                    let chains = SWAPCHAINS.lock().unwrap();
                    let st = chains.live[&(key, sw2)].state.lock().unwrap();
                    assert!(st.can_copy_src);
                    assert!(!st.init_failed);
                }

                // Surface supports neither COLOR_ATTACHMENT nor TRANSFER_SRC: keep caller usage
                // and mark init_failed so overlay never binds a non-color-attachment framebuffer.
                drv.supported_usage.store(VK_IMAGE_USAGE_TRANSFER_DST_BIT, Ordering::Relaxed);
                ci.imageUsage = VK_IMAGE_USAGE_TRANSFER_DST_BIT;
                let mut sw3 = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw3), VK_SUCCESS);
                assert_eq!(drv.last_usage.load(Ordering::Relaxed), VK_IMAGE_USAGE_TRANSFER_DST_BIT);
                {
                    let chains = SWAPCHAINS.lock().unwrap();
                    let st = chains.live[&(key, sw3)].state.lock().unwrap();
                    assert!(!st.can_copy_src);
                    assert!(st.init_failed);
                }

                // Surface capability query error: leave caller usage untouched.
                drv.caps_result.store(-3, Ordering::Relaxed);
                ci.imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
                let mut sw4 = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw4), VK_SUCCESS);
                assert_eq!(drv.last_usage.load(Ordering::Relaxed), VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT);
                {
                    let chains = SWAPCHAINS.lock().unwrap();
                    let st = chains.live[&(key, sw4)].state.lock().unwrap();
                    assert!(!st.can_copy_src);
                    assert!(!st.init_failed);
                }
            }

            SWAPCHAINS.lock().unwrap().take_device(key);
            DEVICES.lock().unwrap().remove(&key);
            INSTANCES.lock().unwrap().remove(&key);
        }

        #[test]
        fn create_swapchain_retries_once_with_original_usage_when_added_transfer_src_fails() {
            #[repr(C)]
            struct RetryDriver {
                dispatch_key: usize,
                usages: Mutex<Vec<VkFlags>>,
                ptrs: Mutex<Vec<usize>>,
                always_fail: AtomicBool,
                next_sw: AtomicU64,
            }

            unsafe extern "C" fn stub_gipa(_: VkInstance, _: *const c_char) -> PFN_vkVoidFunction { None }
            unsafe extern "C" fn stub_destroy_inst(_: VkInstance, _: *const c_void) {}
            unsafe extern "C" fn mock_caps(
                _: VkPhysicalDevice,
                _: VkSurfaceKHR,
                out: *mut VkSurfaceCapabilitiesKHR,
            ) -> VkResult {
                unsafe {
                    (*out).supportedUsageFlags =
                        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
                }
                VK_SUCCESS
            }
            unsafe extern "C" fn mock_create(
                dev: VkDevice,
                ci: *const VkSwapchainCreateInfoKHR,
                _: *const c_void,
                out: *mut VkSwapchainKHR,
            ) -> VkResult {
                let d = unsafe { &*dev.cast::<RetryDriver>() };
                let usage = unsafe { (*ci).imageUsage };
                d.usages.lock().unwrap().push(usage);
                d.ptrs.lock().unwrap().push(ci as usize);
                if d.always_fail.load(Ordering::Relaxed)
                    || (usage & VK_IMAGE_USAGE_TRANSFER_SRC_BIT) != 0
                {
                    return -11; // VK_ERROR_FORMAT_NOT_SUPPORTED
                }
                unsafe { *out = d.next_sw.fetch_add(1, Ordering::Relaxed) };
                VK_SUCCESS
            }

            let _enabled = net::set_enabled_for_test(true);
            let mut drv = RetryDriver {
                dispatch_key: 0,
                usages: Mutex::new(Vec::new()),
                ptrs: Mutex::new(Vec::new()),
                always_fail: AtomicBool::new(false),
                next_sw: AtomicU64::new(6001),
            };
            let dev = (&mut drv as *mut RetryDriver).cast::<c_void>();
            let key = dev as usize;
            drv.dispatch_key = key;

            INSTANCES.lock().unwrap().insert(key, InstanceDispatch {
                get_instance_proc_addr: stub_gipa,
                destroy_instance: stub_destroy_inst,
                create_xlib_surface: None,
                create_xcb_surface: None,
                create_wayland_surface: None,
                destroy_surface: None,
                queue_family_properties: None,
                get_physical_device_memory_properties: None,
                get_physical_device_surface_capabilities: Some(mock_caps),
            });
            let mut dd = mock_dispatch();
            dd.create_swapchain = Some(mock_create);
            DEVICES.lock().unwrap().insert(key, DeviceState {
                device: dev,
                dd,
                phys: dev,
                inst_key: key,
                mem_props: Default::default(),
                graphics_families: Vec::new(),
            });

            unsafe {
                let mut ci: VkSwapchainCreateInfoKHR = std::mem::zeroed();
                ci.surface = key as u64;
                ci.imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;

                // Driver rejects added TRANSFER_SRC_BIT -> retries once with original usage and succeeds.
                let mut sw1 = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw1), VK_SUCCESS);
                assert_eq!(sw1, 6001);
                assert_eq!(
                    *drv.usages.lock().unwrap(),
                    vec![
                        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                    ]
                );
                assert_eq!(drv.ptrs.lock().unwrap()[1], (&ci as *const VkSwapchainCreateInfoKHR) as usize);
                {
                    let chains = SWAPCHAINS.lock().unwrap();
                    let st = chains.live[&(key, sw1)].state.lock().unwrap();
                    assert!(!st.can_copy_src);
                    assert!(!st.init_failed);
                }

                // Driver rejects both attempts -> stops after exactly 1 retry and returns error.
                drv.usages.lock().unwrap().clear();
                drv.ptrs.lock().unwrap().clear();
                drv.always_fail.store(true, Ordering::Relaxed);
                let mut sw2 = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw2), -11);
                assert_eq!(
                    *drv.usages.lock().unwrap(),
                    vec![
                        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                    ]
                );
                assert_eq!(drv.ptrs.lock().unwrap()[1], (&ci as *const VkSwapchainCreateInfoKHR) as usize);

                // Caller already requested both bits (no mutation) -> zero retries on failure.
                drv.usages.lock().unwrap().clear();
                drv.ptrs.lock().unwrap().clear();
                ci.imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
                let mut sw3 = 0;
                assert_eq!(hooked_create_swapchain(dev, &ci, ptr::null(), &mut sw3), -11);
                assert_eq!(
                    *drv.usages.lock().unwrap(),
                    vec![VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT]
                );
                assert_eq!(drv.ptrs.lock().unwrap()[0], (&ci as *const VkSwapchainCreateInfoKHR) as usize);
            }

            SWAPCHAINS.lock().unwrap().take_device(key);
            DEVICES.lock().unwrap().remove(&key);
            INSTANCES.lock().unwrap().remove(&key);
        }
    }

    // vkQueueWaitIdle is externally synchronized on its queue. A teardown may be
    // initiated by a different thread than Wine's queue submissions; join host
    // submits, sparse binds and other queue calls on the same gate, not a global
    // device-wide lock (an unrelated queue may need to signal a timeline semaphore).
    macro_rules! queue_forward {
        ($hook:ident, $name:expr, ($($arg:ident: $ty:ty),*), $ret:ty, $missing:expr) => {
            unsafe extern "C" fn $hook(queue: VkQueue, $($arg: $ty),*) -> $ret {
                let key = unsafe { dispatch_key(queue) };
                let next = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
                    .map(|s| (s.device, s.dd.get_device_proc_addr));
                let Some((dev, gdpa)) = next else { return $missing };
                type Next = unsafe extern "C" fn(VkQueue, $($ty),*) -> $ret;
                let Some(f): Option<Next> = (unsafe { load_dev_fn(gdpa, dev, $name) }) else { return $missing };
                with_queue(queue, || unsafe { f(queue, $($arg),*) })
            }
        };
    }
    pub(super) unsafe fn half_rate_next<T>(handle: *mut c_void, name: &CStr) -> Option<(usize, T)> {
        if handle.is_null() {
            return None;
        }
        let key = unsafe { dispatch_key(handle) };
        let (device, gdpa) = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
            .map(|s| (s.device, s.dd.get_device_proc_addr))?;
        Some((key, unsafe { load_dev_fn(gdpa, device, name) }?))
    }

    unsafe extern "C" fn guarded_submit(queue: VkQueue, n: u32, p: *const VkSubmitInfo, fence: VkFence) -> VkResult {
        let Some((key, f)) = (unsafe { half_rate_next::<PFN_vkQueueSubmit>(queue, c"vkQueueSubmit") }) else { return -3 };
        with_queue(queue, || unsafe {
            let half_mark = net::is_enabled().then(|| half_rate::frame_mark(key)).flatten();
            let result = f(queue, n, p, fence);
            record_pacing_device_result(key, result);
            if net::is_enabled() {
                half_rate::submitted(key, queue, n, p, result, half_mark);
            }
            result
        })
    }

    unsafe fn forward_submit2(queue: VkQueue, n: u32, p: *const VkSubmitInfo2, fence: VkFence, name: &CStr) -> VkResult {
        type Submit = unsafe extern "C" fn(VkQueue, u32, *const VkSubmitInfo2, VkFence) -> VkResult;
        let Some((key, f)) = (unsafe { half_rate_next::<Submit>(queue, name) }) else { return -3 };
        with_queue(queue, || unsafe {
            let half_mark = net::is_enabled().then(|| half_rate::frame_mark(key)).flatten();
            let result = f(queue, n, p, fence);
            record_pacing_device_result(key, result);
            if net::is_enabled() {
                half_rate::submitted2(key, queue, n, p, result, half_mark);
            }
            result
        })
    }

    unsafe extern "C" fn guarded_submit2(queue: VkQueue, n: u32, p: *const VkSubmitInfo2, fence: VkFence) -> VkResult {
        unsafe { forward_submit2(queue, n, p, fence, c"vkQueueSubmit2") }
    }

    unsafe extern "C" fn guarded_submit2_khr(queue: VkQueue, n: u32, p: *const VkSubmitInfo2, fence: VkFence) -> VkResult {
        unsafe { forward_submit2(queue, n, p, fence, c"vkQueueSubmit2KHR") }
    }

    unsafe extern "C" fn guarded_sparse(queue: VkQueue, n: u32, p: *const c_void, fence: VkFence) -> VkResult {
        type Sparse = unsafe extern "C" fn(VkQueue, u32, *const c_void, VkFence) -> VkResult;
        let Some((key, f)) = (unsafe { half_rate_next::<Sparse>(queue, c"vkQueueBindSparse") }) else { return -3 };
        with_queue(queue, || unsafe {
            let result = f(queue, n, p, fence);
            record_pacing_device_result(key, result);
            if net::is_enabled() {
                half_rate::forget_signals(key, result);
            }
            result
        })
    }

    unsafe extern "C" fn guarded_queue_idle(queue: VkQueue) -> VkResult {
        let Some((key, f)) = (unsafe { half_rate_next::<PFN_vkQueueWaitIdle>(queue, c"vkQueueWaitIdle") }) else { return -3 };
        with_queue(queue, || unsafe {
            let result = f(queue);
            record_pacing_device_result(key, result);
            if net::is_enabled() {
                half_rate::device_result(key, result);
            }
            result
        })
    }
    queue_forward!(guarded_begin_label, c"vkQueueBeginDebugUtilsLabelEXT", (p: *const c_void), (), ());
    queue_forward!(guarded_end_label, c"vkQueueEndDebugUtilsLabelEXT", (), (), ());
    queue_forward!(guarded_insert_label, c"vkQueueInsertDebugUtilsLabelEXT", (p: *const c_void), (), ());
    queue_forward!(guarded_perf_config, c"vkQueueSetPerformanceConfigurationINTEL", (config: u64), VkResult, -3);
    queue_forward!(guarded_oob, c"vkQueueNotifyOutOfBandNV", (p: *const c_void), VkResult, -3);

    unsafe extern "C" fn guarded_device_idle(device: VkDevice) -> VkResult {
        let key = unsafe { dispatch_key(device) };
        let f = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).map(|s| s.dd.device_wait_idle);
        let Some(f) = f else { return -3 };
        with_device_queues(key, || unsafe {
            let result = f(device);
            record_pacing_device_result(key, result);
            if net::is_enabled() {
                half_rate::device_result(key, result);
            }
            result
        })
    }

    // Snapshot before blocking. No driver or entry teardown runs under the queue
    // registry lock, and overlapping idle/destroy operations take gates in one order.
    fn with_device_queues<T>(key: usize, f: impl FnOnce() -> T) -> T {
        let gates = device_gates(&QUEUES.lock().unwrap_or_else(|e| e.into_inner()), key);
        let _guards: Vec<_> = gates.iter().map(|gate| gate.lock().unwrap_or_else(|e| e.into_inner())).collect();
        f()
    }

    fn device_gates(queues: &HashMap<usize, QueueInfo>, key: usize) -> Vec<Arc<Mutex<()>>> {
        let mut gates: Vec<_> = queues.values().filter(|q| q.device_key == key).map(|q| q.gate.clone()).collect();
        gates.sort_unstable_by_key(|gate| Arc::as_ptr(gate) as usize);
        gates.dedup_by(|a, b| Arc::ptr_eq(a, b));
        gates
    }

    fn queue_proc(name: &[u8]) -> Option<*const ()> {
        Some(match name {
            b"vkQueueSubmit" => guarded_submit as *const (),
            b"vkQueueSubmit2" => guarded_submit2 as *const (),
            b"vkQueueSubmit2KHR" => guarded_submit2_khr as *const (),
            b"vkQueueBindSparse" => guarded_sparse as *const (),
            b"vkQueueWaitIdle" => guarded_queue_idle as *const (),
            b"vkDeviceWaitIdle" => guarded_device_idle as *const (),
            b"vkQueueBeginDebugUtilsLabelEXT" => guarded_begin_label as *const (),
            b"vkQueueEndDebugUtilsLabelEXT" => guarded_end_label as *const (),
            b"vkQueueInsertDebugUtilsLabelEXT" => guarded_insert_label as *const (),
            b"vkQueueSetPerformanceConfigurationINTEL" => guarded_perf_config as *const (),
            b"vkQueueNotifyOutOfBandNV" => guarded_oob as *const (),
            _ => return None,
        })
    }

    // ---- Khronos Loader Layer Interface v2 Entry Points --------------------

    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    pub unsafe extern "C" fn vkGetInstanceProcAddr(
        instance: VkInstance,
        p_name: *const c_char,
    ) -> PFN_vkVoidFunction {
        if p_name.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr(p_name) }.to_bytes();
        let intercepted: Option<*const ()> = match name {
            b"vkGetInstanceProcAddr" => Some(vkGetInstanceProcAddr as *const ()),
            b"vkCreateInstance" => Some(hooked_create_instance as *const ()),
            b"vkDestroyInstance" => Some(hooked_destroy_instance as *const ()),
            b"vkCreateXlibSurfaceKHR" => Some(hooked_create_xlib_surface as *const ()),
            b"vkCreateXcbSurfaceKHR" => Some(hooked_create_xcb_surface as *const ()),
            b"vkCreateWaylandSurfaceKHR" => Some(hooked_create_wayland_surface as *const ()),
            b"vkDestroySurfaceKHR" => Some(hooked_destroy_surface as *const ()),
            b"vkCreateDevice" => Some(hooked_create_device as *const ()),
            b"vkGetDeviceProcAddr" => Some(vkGetDeviceProcAddr as *const ()),
            b"vkDestroyDevice" => Some(hooked_destroy_device as *const ()),
            b"vkGetDeviceQueue" => Some(hooked_get_device_queue as *const ()),
            b"vkGetDeviceQueue2" => Some(hooked_get_device_queue2 as *const ()),
            b"vkCreateSwapchainKHR" => Some(hooked_create_swapchain as *const ()),
            b"vkDestroySwapchainKHR" => Some(hooked_destroy_swapchain as *const ()),
            b"vkQueuePresentKHR" => Some(hooked_queue_present as *const ()),
            _ => None,
        };
        if let Some(p) = intercepted {
            return Some(unsafe { std::mem::transmute::<*const (), unsafe extern "C" fn()>(p) });
        }
        if instance.is_null() {
            return None;
        }
        let key = unsafe { dispatch_key(instance) };
        let next = INSTANCES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).map(|d| d.get_instance_proc_addr);
        let next = next.and_then(|f| unsafe { f(instance, p_name) })?;
        Some(if let Some(p) = queue_proc(name).or_else(|| {
            if net::is_enabled() { half_rate::proc(name) } else { None }
        }) {
            unsafe { std::mem::transmute::<*const (), unsafe extern "C" fn()>(p) }
        } else { next })
    }

    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    pub unsafe extern "C" fn vkGetDeviceProcAddr(
        device: VkDevice,
        p_name: *const c_char,
    ) -> PFN_vkVoidFunction {
        if p_name.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr(p_name) }.to_bytes();
        let intercepted: Option<*const ()> = match name {
            b"vkGetDeviceProcAddr" => Some(vkGetDeviceProcAddr as *const ()),
            b"vkDestroyDevice" => Some(hooked_destroy_device as *const ()),
            b"vkGetDeviceQueue" => Some(hooked_get_device_queue as *const ()),
            b"vkGetDeviceQueue2" => Some(hooked_get_device_queue2 as *const ()),
            b"vkCreateSwapchainKHR" => Some(hooked_create_swapchain as *const ()),
            b"vkDestroySwapchainKHR" => Some(hooked_destroy_swapchain as *const ()),
            b"vkQueuePresentKHR" => Some(hooked_queue_present as *const ()),
            _ => None,
        };
        if let Some(p) = intercepted {
            return Some(unsafe { std::mem::transmute::<*const (), unsafe extern "C" fn()>(p) });
        }
        if device.is_null() {
            return None;
        }
        let key = unsafe { dispatch_key(device) };
        let next = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).get(&key).map(|s| s.dd.get_device_proc_addr);
        let next = next.and_then(|f| unsafe { f(device, p_name) })?;
        Some(if let Some(p) = queue_proc(name).or_else(|| {
            if net::is_enabled() { half_rate::proc(name) } else { None }
        }) {
            unsafe { std::mem::transmute::<*const (), unsafe extern "C" fn()>(p) }
        } else { next })
    }

    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    pub unsafe extern "C" fn vkNegotiateLoaderLayerInterfaceVersion(
        p_version_struct: *mut VkNegotiateLayerInterface,
    ) -> VkResult {
        if p_version_struct.is_null() {
            return -1;
        }
        let v = unsafe { &mut *p_version_struct };
        if v.sType != LAYER_NEGOTIATE_INTERFACE_STRUCT {
            return -1;
        }
        if v.loaderLayerInterfaceVersion > CURRENT_LOADER_LAYER_INTERFACE_VERSION {
            v.loaderLayerInterfaceVersion = CURRENT_LOADER_LAYER_INTERFACE_VERSION;
        }
        v.pfnGetInstanceProcAddr = Some(vkGetInstanceProcAddr);
        v.pfnGetDeviceProcAddr = Some(vkGetDeviceProcAddr);
        v.pfnGetPhysicalDeviceProcAddr = ptr::null();
        VK_SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spirv_magic_valid() {
        assert_eq!(spv::VS_SPV[0], 0x0723_0203);
        assert_eq!(spv::FS_SPV[0], 0x0723_0203);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn keysym_mapping_covers_nav_and_alnum() {
        assert_eq!(input::keysym_to_vk(0xff1b), Some(0x1B)); // Esc
        assert_eq!(input::keysym_to_vk(0xff09), Some(0x09)); // Tab
        assert_eq!(input::keysym_to_vk(0xff0d), Some(0x0D)); // Enter
        assert_eq!(input::keysym_to_vk(b'a' as u64), Some(b'A' as u32));
        assert_eq!(input::keysym_to_vk(b'5' as u64), Some(b'5' as u32));
        for vk in [0x09, 0x1B, 0x20, 0x70, 0x7B, b'A' as u32, b'Z' as u32, b'0' as u32, 0xC0] {
            let sym = input::vk_to_keysym(vk).expect("vk_to_keysym");
            assert_eq!(input::keysym_to_vk(sym), Some(vk));
        }
    }

    #[test]
    fn converts_vulkan_swapchain_pixels_to_rgb() {
        use renderer::{PixelKind, vk_pixel_kind, vk_pixels_to_rgb};
        assert_eq!(vk_pixel_kind(vk_abi::VK_FORMAT_B8G8R8A8_SRGB), Some(PixelKind::Bgra8));
        assert_eq!(vk_pixel_kind(vk_abi::VK_FORMAT_R8G8B8A8_UNORM), Some(PixelKind::Rgba8));
        assert_eq!(vk_pixel_kind(vk_abi::VK_FORMAT_A2B10G10R10_UNORM_PACK32), Some(PixelKind::Rgb10a2));
        assert_eq!(vk_pixel_kind(vk_abi::VK_FORMAT_A2R10G10B10_UNORM_PACK32), Some(PixelKind::Bgr10a2));
        assert_eq!(vk_pixel_kind(vk_abi::VK_FORMAT_R16G16B16A16_SFLOAT), Some(PixelKind::Half));

        assert_eq!(vk_pixels_to_rgb(PixelKind::Rgba8, &[10, 20, 30, 255], 1, 1), vec![10, 20, 30]);
        assert_eq!(vk_pixels_to_rgb(PixelKind::Bgra8, &[10, 20, 30, 255], 1, 1), vec![30, 20, 10]);
        assert_eq!(vk_pixels_to_rgb(PixelKind::Rgb10a2, &(1023u32 | (512 << 20)).to_le_bytes(), 1, 1), vec![255, 0, 128]);
        assert_eq!(vk_pixels_to_rgb(PixelKind::Bgr10a2, &(1023u32 | (512 << 20)).to_le_bytes(), 1, 1), vec![128, 0, 255]);
        assert_eq!(vk_pixels_to_rgb(PixelKind::Half, &[0x00, 0x3C, 0x00, 0x00, 0x00, 0x38, 0x00, 0x3C], 1, 1), vec![255, 0, 188]);
    }

    #[test]
    fn hotkey_env_parsing_and_proc_interception() {
        assert_eq!(net::parse_hotkey_env(Some("2:120"), (1, 9)), (2, 120));
        assert_eq!(net::parse_hotkey_env(Some("bad"), (1, 9)), (1, 9));
        assert_eq!(net::parse_hotkey_env(Some("1:0"), (1, 9)), (1, 9));

        unsafe {
            assert!(layer::vkGetInstanceProcAddr(std::ptr::null_mut(), c"vkQueuePresentKHR".as_ptr()).is_some());
            assert!(layer::vkGetInstanceProcAddr(std::ptr::null_mut(), c"vkCreateSwapchainKHR".as_ptr()).is_some());
            assert!(layer::vkGetInstanceProcAddr(std::ptr::null_mut(), c"vkCreateWaylandSurfaceKHR".as_ptr()).is_some());
            assert!(layer::vkGetDeviceProcAddr(std::ptr::null_mut(), c"vkQueuePresentKHR".as_ptr()).is_some());
        }
    }

    #[test]
    fn negotiate_interface_v2() {
        let mut info = vk_abi::VkNegotiateLayerInterface {
            sType: vk_abi::LAYER_NEGOTIATE_INTERFACE_STRUCT,
            pNext: std::ptr::null_mut(),
            loaderLayerInterfaceVersion: 2,
            pfnGetInstanceProcAddr: None,
            pfnGetDeviceProcAddr: None,
            pfnGetPhysicalDeviceProcAddr: std::ptr::null(),
        };
        let res = unsafe { layer::vkNegotiateLoaderLayerInterfaceVersion(&mut info) };
        assert_eq!(res, vk_abi::VK_SUCCESS);
        assert!(info.pfnGetInstanceProcAddr.is_some());
        assert!(info.pfnGetDeviceProcAddr.is_some());
    }
}
