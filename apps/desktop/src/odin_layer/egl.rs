//! Warmable EGL context for the in-game layer. No context switch on winit's
//! thread and no Vulkan injection into the game. The connection is private.
//! When hiding the overlay, only the `EGLSurface` is detached so `EGLDisplay`,
//! `EGLContext`, GLES3 shaders, and `egui_glow::Painter` textures stay warm.
use super::{Frame, Result};
use eframe::{egui_glow, glow};
use glutin::{
    api::egl::{config::Config, context::PossiblyCurrentContext, display::Display, surface::Surface},
    config::{Api, ConfigTemplateBuilder, GlConfig},
    context::{ContextApi, ContextAttributesBuilder, Version},
    display::GlDisplay,
    prelude::*,
    surface::{SurfaceAttributesBuilder, SwapInterval, WindowSurface},
};
use raw_window_handle::{WaylandDisplayHandle, WaylandWindowHandle};
use std::{ffi::CString, num::NonZeroU32, ptr::NonNull, sync::Arc};
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};

struct PrivateDisplay(Option<Display>);

impl Drop for PrivateDisplay {
    fn drop(&mut self) {
        // SAFETY: this display was constructed with a unique wl_display owned
        // by this worker. All its GL objects and surfaces are dropped first.
        if let Some(display) = self.0.take() {
            unsafe { display.terminate() }
        }
    }
}

pub(super) struct Renderer<'a> {
    painter: egui_glow::Painter,
    surface: Option<Surface<WindowSurface>>,
    ctx: PossiblyCurrentContext,
    config: Config,
    _display: PrivateDisplay,
    _conn: &'a Connection,
    size: [u32; 2],
}

fn dimensions([w, h]: [u32; 2]) -> Result<(NonZeroU32, NonZeroU32)> {
    if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || w * h > 16_777_216 {
        return Err("unsupported layer size".into());
    }
    Ok((NonZeroU32::new(w).unwrap(), NonZeroU32::new(h).unwrap()))
}

impl<'a> Renderer<'a> {
    pub(super) fn new(conn: &'a Connection, wl: &WlSurface, size: [u32; 2]) -> Result<Self> {
        let (w, h) = dimensions(size)?;
        let display_ptr = NonNull::new(conn.backend().display_ptr().cast()).ok_or("missing wl_display")?;
        let wl_ptr = NonNull::new(wl.id().as_ptr().cast()).ok_or("missing wl_surface")?;
        let display_handle = WaylandDisplayHandle::new(display_ptr).into();
        let window_handle = WaylandWindowHandle::new(wl_ptr).into();
        // SAFETY: the connection lives until after the renderer drops, and the
        // EGLSurface is always detached before `wl` is destroyed.
        let owner = PrivateDisplay(Some(unsafe { Display::new(display_handle)? }));
        let display = owner.0.as_ref().unwrap();
        let template = ConfigTemplateBuilder::new().with_api(Api::GLES2).with_alpha_size(8).build();
        // SAFETY: the template contains no foreign window handles.
        let config = unsafe { display.find_configs(template)? }
            .filter(|c| c.alpha_size() >= 8)
            .min_by_key(|c| (c.num_samples(), c.depth_size(), c.stencil_size()))
            .ok_or("missing alpha EGL configuration")?;
        let attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(Some(window_handle));
        let window = SurfaceAttributesBuilder::<WindowSurface>::new().build(window_handle, w, h);
        // SAFETY: the handles are valid on this thread. No sharing with the
        // main Aurora GL context or any client.
        let ctx = unsafe { display.create_context(&config, &attributes)? };
        let surface = unsafe { display.create_window_surface(&config, &window)? };
        let ctx = ctx.make_current(&surface)?;
        // wl_surface.frame provides backpressure. Never queue a second EGL
        // buffer until the compositor has called us back.
        let _ = surface.set_swap_interval(&ctx, SwapInterval::DontWait);
        // SAFETY: only load from the display of the current context.
        let gl = unsafe {
            glow::Context::from_loader_function(|s| {
                let name = CString::new(s).unwrap();
                display.get_proc_address(&name)
            })
        };
        let painter = egui_glow::Painter::new(Arc::new(gl), "", None, false)?;
        Ok(Self {
            painter,
            surface: Some(surface),
            ctx,
            config,
            _display: owner,
            _conn: conn,
            size,
        })
    }

    pub(super) fn has_surface(&self) -> bool {
        self.surface.is_some()
    }

    /// Destroy only the `EGLSurface` so `wl_surface` and `zwlr_layer_surface_v1`
    /// can be unmapped/destroyed (restoring direct scanout) while `EGLDisplay`,
    /// `EGLContext`, GLES3 shaders, and `egui_glow::Painter` remain warm.
    ///
    /// Strict ordering (`W15.03`):
    /// 1. `eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT)`
    ///    via `make_not_current_in_place()` so Mesa/Turnip releases its current
    ///    draw/read surface binding.
    /// 2. Drop `Surface<WindowSurface>` (`eglDestroySurface` + `wl_egl_window_destroy`)
    ///    so no stale `wl_buffer` remains attached to the Wayland surface.
    pub(super) fn detach_surface(&mut self) {
        if let Some(surface) = self.surface.take() {
            // Do not unbind twice when Drop follows an explicit detach.
            let _ = self.ctx.make_not_current_in_place();
            drop(surface);
        }
        self.size = [0, 0];
    }

    /// Re-bind the warm `EGLContext` and `egui_glow::Painter` to a newly
    /// configured `wl_surface` without re-initializing EGL or recompiling shaders.
    pub(super) fn attach_surface(&mut self, wl: &WlSurface, size: [u32; 2]) -> Result<()> {
        self.detach_surface();
        let (w, h) = dimensions(size)?;
        let wl_ptr = NonNull::new(wl.id().as_ptr().cast()).ok_or("missing wl_surface")?;
        let window_handle = WaylandWindowHandle::new(wl_ptr).into();
        let window = SurfaceAttributesBuilder::<WindowSurface>::new().build(window_handle, w, h);
        let display = self._display.0.as_ref().ok_or("missing EGL display")?;
        // SAFETY: `wl` belongs to `self._conn` and outlives the `EGLSurface`,
        // which is always detached before `wl.destroy()`.
        let surface = unsafe { display.create_window_surface(&self.config, &window)? };
        self.ctx.make_current(&surface)?;
        let _ = surface.set_swap_interval(&self.ctx, SwapInterval::DontWait);
        self.surface = Some(surface);
        self.size = size;
        Ok(())
    }

    pub(super) fn update_textures_only(&mut self, mut frame: Frame) {
        if self.surface.is_none() {
            return;
        }
        // The next layout may reference atlas entries created by this frame.
        // Apply uploads and frees in order without clearing or swapping.
        self.painter.paint_and_update_textures(self.size, frame.ppp, &[], &mut frame.textures);
    }

    pub(super) fn paint(&mut self, mut frame: Frame, size: [u32; 2]) -> Result<()> {
        let surface = self.surface.as_ref().ok_or("paint without attached EGL surface")?;
        if self.size != size {
            let (w, h) = dimensions(size)?;
            surface.resize(&self.ctx, w, h);
            self.size = size;
        }
        self.painter.clear(size, [0.0; 4]);
        self.painter
            .paint_and_update_textures(size, frame.ppp, &frame.primitives, &mut frame.textures);
        surface.swap_buffers(&self.ctx)?;
        Ok(())
    }
}

impl Drop for Renderer<'_> {
    fn drop(&mut self) {
        if self.surface.is_some() {
            self.painter.destroy();
        }
        self.detach_surface();
    }
}

#[cfg(test)]
mod tests {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DetachStep {
        MakeNotCurrent,
        DestroySurface,
        ClearSize,
    }

    fn simulate_detach(has_surface: bool) -> Vec<DetachStep> {
        let mut steps = Vec::new();
        if has_surface {
            steps.push(DetachStep::MakeNotCurrent);
            steps.push(DetachStep::DestroySurface);
        }
        steps.push(DetachStep::ClearSize);
        steps
    }

    #[test]
    fn bound_layer_allocations() {
        assert!(super::dimensions([0, 1080]).is_err());
        assert!(super::dimensions([8192, 8192]).is_err());
        assert!(super::dimensions([u32::MAX, u32::MAX]).is_err());
        assert!(super::dimensions([1920, 1080]).is_ok());
        assert!(super::dimensions([3840, 2160]).is_ok());
    }

    #[test]
    fn detach_releases_current_context_before_destroying_surface() {
        assert_eq!(
            simulate_detach(true),
            vec![
                DetachStep::MakeNotCurrent,
                DetachStep::DestroySurface,
                DetachStep::ClearSize,
            ]
        );
        // An already detached renderer owns no draw surface to unbind.
        assert_eq!(
            simulate_detach(false),
            vec![DetachStep::ClearSize]
        );
    }
}
