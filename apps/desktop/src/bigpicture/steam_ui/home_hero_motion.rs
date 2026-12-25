//! Home's three BigArt nodes. Texture readiness, not repeated focus polling,
//! starts the cross-fade. The hidden preload node never adds a shape.
use super::{HomeCarouselCard, gap15, home_hero_uri, home_scene_paint, primitives};
use egui::{
    Color32, Context, Id, Mesh, Rect, TextureHandle, Ui,
    load::{SizedTexture, TexturePoll},
    vec2,
};
use model::AppId;
use std::time::Duration;

#[path = "home_hero_custom.rs"]
mod custom;

const PERIOD: f64 = 25.0;
const FADE: f64 = 0.42;
const FRAME: Duration = Duration::from_millis(33);

#[derive(Clone)]
struct Art {
    app: AppId,
    uri: String,
    texture: SizedTexture,
    // The shared still-image loader owns its own cache. Custom frames can
    // outlive their cache entry while a delayed new app is becoming ready.
    _owner: Option<TextureHandle>,
}

#[derive(Clone, Default)]
struct Scene {
    scope: Option<Id>,
    selection: Option<(AppId, usize)>,
    direction: i8,
    focused_at: f64,
    active: Option<Art>,
    inactive: Option<Art>,
    transition_at: f64,
    previous_zoom: f32,
    preloaded: Option<String>,
}
fn key() -> Id {
    Id::unique("steam-home-bigart-motion")
}

pub(super) fn clear(ctx: &Context) {
    custom::clear(ctx);
    let state = ctx.data_mut(|d| d.remove_temp::<Scene>(key()));
    if let Some(uri) = state.and_then(|s| s.preloaded) {
        ctx.forget_image(&uri);
    }
}

// CSS ease is x(t)=Bezier(.25,.25), y(t)=Bezier(.1,1).
fn ease(t: f32) -> f32 {
    if t <= 0.0 || t >= 1.0 {
        return t.clamp(0.0, 1.0);
    }
    let cubic = |s: f32, a, b| {
        3.0 * (1.0 - s) * (1.0 - s) * s * a + 3.0 * (1.0 - s) * s * s * b + s * s * s
    };
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..16 {
        let m = (lo + hi) * 0.5;
        if cubic(m, 0.25, 0.25) < t {
            lo = m
        } else {
            hi = m
        }
    }
    cubic((lo + hi) * 0.5, 0.1, 1.0)
}

fn zoom(t: f64) -> f32 {
    let phase = if t < PERIOD {
        t.max(0.0) / PERIOD
    } else {
        (2.0 - t / PERIOD).max(0.0)
    };
    1.0 + 0.1 * ease(phase as f32)
}
fn art_mesh(
    art: &Art,
    rect: Rect,
    clip: Rect,
    zoom: f32,
    scale: f32,
    x: f32,
    alpha: f32,
) -> Option<Mesh> {
    if alpha <= 0.0 {
        return None;
    }
    let size = rect.size() * zoom;
    let anchored = Rect::from_min_size(rect.left_bottom() - vec2(0.0, size.y), size);
    let transformed =
        Rect::from_center_size(anchored.center() + vec2(x, 0.0), anchored.size() * scale);
    let mut mesh =
        home_scene_paint::big_art_mesh(art.texture.id, art.texture.size, transformed, rect, clip)?;
    if alpha < 1.0 {
        for v in &mut mesh.vertices {
            v.color = Color32::from_white_alpha((v.color.a() as f32 * alpha).round() as u8);
        }
    }
    Some(mesh)
}

impl Scene {
    fn select(&mut self, id: AppId, index: usize, now: f64) {
        if self.selection.is_some_and(|(app, _)| app == id) {
            self.selection = Some((id, index));
            return;
        }
        self.previous_zoom = zoom(now - self.focused_at);
        self.direction = if self.selection.is_some_and(|(_, old)| index < old) {
            -1
        } else {
            1
        };
        self.focused_at = now;
        self.selection = Some((id, index));
    }

    fn present(&mut self, next: Option<Art>, pending: bool, now: f64, moving: bool) {
        if !moving {
            self.inactive = None;
        }
        if let Some(next) = next {
            if self.active.as_ref().is_some_and(|old| old.app != next.app) {
                self.inactive = if moving { self.active.take() } else { None };
                self.transition_at = now;
            }
            self.active = Some(next);
        } else if !pending
            || (!moving
                && self.active.as_ref().map(|a| a.app) != self.selection.map(|(app, _)| app))
        {
            self.active = None;
            self.inactive = None;
        }
        if now - self.transition_at >= FADE {
            self.inactive = None;
        }
    }
}

fn poll(
    ui: &Ui,
    rect: Rect,
    art: Option<gap15::PortraitArt<'_>>,
    app: AppId,
    elapsed: f64,
    animate: bool,
) -> (Option<Art>, Option<String>, bool) {
    match custom::frame(ui.ctx(), art, app, elapsed, animate) {
        Ok(Some((uri, handle))) => {
            let tex = SizedTexture::from_handle(&handle);
            return (
                Some(Art {
                    app,
                    uri: uri.clone(),
                    texture: tex,
                    _owner: Some(handle),
                }),
                Some(uri),
                false,
            );
        }
        Err(()) => return (None, None, true),
        Ok(None) => {}
    }
    let urls = gap15::hero_urls(ui, art.map(|(root, rt, _)| (root, rt)), app);

    let (texture, uri, pending) = poll_urls(ui, rect, &urls);
    let ready = texture.zip(uri.as_ref()).map(|(texture, uri)| Art {
        app,
        uri: uri.clone(),
        texture,
        _owner: None,
    });
    (ready, uri, pending)
}

// Both the live motion renderer and the static mask test harness use the
// same candidate-probe order and texture validation.
pub(super) fn poll_urls(
    ui: &Ui,
    rect: Rect,
    urls: &[String],
) -> (Option<SizedTexture>, Option<String>, bool) {
    if !primitives::rect_is_finite(rect.intersect(ui.clip_rect())) {
        return (None, None, false);
    }
    for url in urls {
        let uri = home_hero_uri(url, rect.size(), ui.ctx().pixels_per_point());
        match ui
            .ctx()
            .try_load_texture(&uri, egui::TextureOptions::LINEAR, Default::default())
        {
            Ok(TexturePoll::Ready { texture })
                if texture.size.is_finite()
                    && texture.size.x > texture.size.y
                    && texture.size.y > 0.0 =>
            {
                return (Some(texture), Some(uri), false);
            }
            Ok(TexturePoll::Pending { .. }) => return (None, Some(uri), true),
            _ => {}
        }
    }
    (None, None, urls.is_empty())
}

pub(super) fn power_saver() -> bool {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        use crate::bigpicture::system::armada_power::{ArmadaPowerProfile, last_requested_profile};
        if last_requested_profile() == Some(ArmadaPowerProfile::Eco) {
            return true;
        }
    }
    // Software GL fallback must not continuously upload/pan Hero textures.
    static SOFTWARE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SOFTWARE.get_or_init(|| {
        std::env::var("LIBGL_ALWAYS_SOFTWARE")
            .ok()
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            || std::env::var("GALLIUM_DRIVER")
                .ok()
                .is_some_and(|s| matches!(s.as_str(), "llvmpipe" | "softpipe"))
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint(
    ui: &Ui,
    rect: Rect,
    cards: &[HomeCarouselCard],
    index: usize,
    sources: Option<gap15::PortraitArt<'_>>,
    now: f64,
    css: f32,
    moving: bool,
    fresh: bool,
    shapes: &mut Vec<egui::Shape>,
) -> Option<String> {
    let clip = ui.clip_rect();
    if !primitives::rect_is_finite(rect.intersect(clip)) {
        clear(ui.ctx());
        return None;
    }
    let app = cards.get(index)?.app_id;
    let scope = Id::new(sources.map(|(root, _, account)| (root, account)));
    let mut scene = ui
        .ctx()
        .data_mut(|d| d.remove_temp::<Scene>(key()))
        .unwrap_or_default();
    if scene.scope != Some(scope) || fresh && scene.active.is_some() {
        if let Some(uri) = scene.preloaded.take() {
            ui.ctx().forget_image(&uri);
        }
        scene = Scene {
            scope: Some(scope),
            ..Default::default()
        };
    }
    let now = if now.is_finite() { now } else { 0.0 };
    scene.select(app, index, now);
    let elapsed = (now - scene.focused_at).max(0.0);
    let (current, picked, pending) = poll(
        ui,
        rect,
        sources,
        app,
        elapsed.min(2.0 * PERIOD),
        moving && elapsed < 2.0 * PERIOD,
    );
    scene.present(current, pending, now, moving);
    let mut p = 1.0;
    if let Some(old) = scene.inactive.as_ref() {
        p = crate::bigpicture::ui_motion::cubic_bezier_steam_focus(
            ((now - scene.transition_at) / FADE).clamp(0.0, 1.0) as f32,
        );
        let dx = 32.0 * css * f32::from(scene.direction);
        if let Some(mesh) = art_mesh(
            old,
            rect,
            clip,
            scene.previous_zoom,
            1.0 + 0.08 * p,
            -dx * p,
            1.0 - p,
        ) {
            shapes.push(egui::Shape::mesh(mesh));
        }
    }
    if let Some(active) = scene.active.as_ref() {
        let z = if !moving {
            1.0
        } else if active.app != app {
            scene.previous_zoom
        } else {
            zoom(elapsed)
        };
        let dx = 32.0 * css * f32::from(scene.direction);
        if let Some(mesh) = art_mesh(
            active,
            rect,
            clip,
            z,
            1.0 + 0.03 * (1.0 - p),
            dx * (1.0 - p),
            p,
        ) {
            shapes.push(egui::Shape::mesh(mesh));
            if crate::bigpicture::paint::qa_paint_enabled() && css.is_finite() && css > 0.0 {
                crate::bigpicture::qa_cover::hero(
                    active.app, scene.inactive.as_ref().map(|old| old.app), z,
                    scene.direction, p, dx * (1.0 - p) / css,
                );
            }
        }
        if moving && ((active.app == app && elapsed < 2.0 * PERIOD) || scene.inactive.is_some()) {
            ui.ctx().request_repaint_after(FRAME);
        }
    }
    let neighbor = moving
        .then(|| index.checked_add_signed(isize::from(scene.direction)))
        .flatten()
        .and_then(|i| cards.get(i))
        .map(|c| c.app_id)
        .filter(|&n| n != 0 && n != app);
    let preload = neighbor.and_then(|id| poll(ui, rect, sources, id, 0.0, false).1);
    if scene.preloaded != preload {
        if let Some(old) = scene.preloaded.take().filter(|u| {
            picked.as_ref() != Some(u)
                && !scene.active.as_ref().is_some_and(|a| a.uri == *u)
                && !scene.inactive.as_ref().is_some_and(|a| a.uri == *u)
        }) {
            ui.ctx().forget_image(&old);
        }
        scene.preloaded = preload;
    }
    let uri = picked.or_else(|| scene.active.as_ref().map(|a| a.uri.clone()));
    ui.ctx().data_mut(|d| d.insert_temp(key(), scene));
    uri
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w112_hero_stops_after_two_cycles_and_keeps_bottom_left_anchor() {
        assert_eq!(zoom(0.0), 1.0);
        assert!(zoom(8.0) > 1.03);
        assert!((zoom(25.0) - 1.1).abs() < 0.00001);
        assert!((zoom(42.0) - zoom(8.0)).abs() < 0.00001);
        assert_eq!(zoom(50.0), 1.0);
        assert_eq!(zoom(600.0), 1.0);
        let stage = Rect::from_min_size(egui::pos2(100.0, 30.0), vec2(500.0, 250.0));
        let art = Art {
            app: 1,
            uri: "mock".into(),
            texture: SizedTexture {
                id: egui::TextureId::User(100),
                size: stage.size(),
            },
            _owner: None,
        };
        let a = art_mesh(&art, stage, stage, 1.0, 1.0, 0.0, 1.0).unwrap();
        let b = art_mesh(&art, stage, stage, zoom(8.0), 1.0, 0.0, 1.0).unwrap();
        assert_eq!(a.vertices.len(), b.vertices.len());
        for (a, b) in a.vertices.iter().zip(&b.vertices) {
            assert_eq!(a.pos, b.pos, "fixed viewport mask");
            assert_eq!(a.color, b.color);
            if a.pos == stage.left_bottom() {
                assert!((a.uv - b.uv).length() < 0.0001);
            }
        }
        assert!(
            b.vertices
                .iter()
                .any(|v| v.pos.y == stage.top() && v.uv.y > 0.01)
        );
    }
}
