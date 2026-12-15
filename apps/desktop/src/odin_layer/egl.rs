//! An EGL context for one disposable layer. No context switch on winit's
//! thread and no Vulkan injection into the game. The connection is private.
use super::{Frame, Result};
use eframe::{egui_glow, glow};
use glutin::{
    api::egl::{context::PossiblyCurrentContext, display::Display, surface::Surface},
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
    surface: Surface<WindowSurface>,
    ctx: PossiblyCurrentContext,
    _display: PrivateDisplay,
    _wayland: (&'a Connection, &'a WlSurface),
    size: [u32; 2],
}

fn dimensions([w, h]: [u32; 2]) -> Result<(NonZeroU32, NonZeroU32)> {
    if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || w * h > 16_777_216 {
        return Err("unsupported layer size".into());
    }
    Ok((NonZeroU32::new(w).unwrap(), NonZeroU32::new(h).unwrap()))
}

impl<'a> Renderer<'a> {
    pub(super) fn new(conn: &'a Connection, wl: &'a WlSurface, size: [u32; 2]) -> Result<Self> {
        let (w, h) = dimensions(size)?;
        let display_ptr = NonNull::new(conn.backend().display_ptr().cast()).ok_or("missing wl_display")?;
        let wl_ptr = NonNull::new(wl.id().as_ptr().cast()).ok_or("missing wl_surface")?;
        let display_handle = WaylandDisplayHandle::new(display_ptr).into();
        let window_handle = WaylandWindowHandle::new(wl_ptr).into();
        // SAFETY: the connection and surface live until after the renderer
        // drops. Both originate from the same private libwayland connection.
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
            surface,
            ctx,
            _display: owner,
            _wayland: (conn, wl),
            size,
        })
    }

    pub(super) fn update_textures_only(&mut self, mut frame: Frame) {
        // The next layout may reference atlas entries created by this frame.
        // Apply uploads and frees in order without clearing or swapping.
        self.painter.paint_and_update_textures(self.size, frame.ppp, &[], &mut frame.textures);
    }

    pub(super) fn paint(&mut self, mut frame: Frame, size: [u32; 2]) -> Result<()> {
        if self.size != size {
            let (w, h) = dimensions(size)?;
            self.surface.resize(&self.ctx, w, h);
            self.size = size;
        }
        self.painter.clear(size, [0.0; 4]);
        self.painter
            .paint_and_update_textures(size, frame.ppp, &frame.primitives, &mut frame.textures);
        self.surface.swap_buffers(&self.ctx)?;
        Ok(())
    }
}

impl Drop for Renderer<'_> {
    fn drop(&mut self) {
        self.painter.destroy();
        let _ = self.ctx.make_not_current_in_place();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bound_layer_allocations() {
        assert!(super::dimensions([0, 1080]).is_err());
        assert!(super::dimensions([8192, 8192]).is_err());
        assert!(super::dimensions([u32::MAX, u32::MAX]).is_err());
        assert!(super::dimensions([1920, 1080]).is_ok());
        assert!(super::dimensions([3840, 2160]).is_ok());
    }
}
