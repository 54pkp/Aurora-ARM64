//! Production main-menu row and backdrop pixels, without input registration.
use super::{SpMetrics, SpPalette, SpTypography, icons, paint, primitives, w};
use super::glyphs::{SteamSvg, SteamSvgPath, paint_steam_svg_mask};
use egui::{Align2, Color32, CornerRadius, Painter, Rect, Vec2, pos2, vec2};
#[cfg(test)]
use egui::Shape;
#[cfg(test)]
use super::glyphs::{parse_steam_svg_edges, rasterize_steam_svg_mask};

/// SteamOS D02 `BackgroundGlass` `darkblur` constants (`sp.css` mod 136):
/// `rgba(0, 0, 0, 0.70)` dim paired with `8 CSS px` (`σ ≈ 11.36px` at `1.42×`)
/// right-hand Gaussian backdrop blur matching `home.steam-menu.{home,settings}.png`.
pub(crate) use super::modal_backdrop_paint::{
    BACKGROUND_GLASS_DIM as LAUNCHER_BACKDROP_DIM,
    BACKGROUND_GLASS_BLUR_CSS_PX as LAUNCHER_BACKDROP_BLUR_CSS_PX,
};

/// Exposed right-hand launcher canvas to the right of the sliding Left Menu panel.
pub(crate) fn launcher_exposed_backdrop_rect(bounds: Rect, panel_right: f32) -> Rect {
    if !primitives::rect_is_finite(bounds) || !panel_right.is_finite() {
        return Rect::NOTHING;
    }
    let left = panel_right.clamp(bounds.left(), bounds.right());
    Rect::from_min_max(pos2(left, bounds.top()), bounds.max)
}

/// Tint layer for the launcher's darkblur appearance (`rgba(0, 0, 0, 0.70)`).
/// When the host renderer submits a same-frame Gaussian backdrop pass before this
/// tint, the exposed canvas composites blurred + dimmed; otherwise this preserves
/// the deterministic 70% dim fallback.
pub(super) fn paint_launcher_dark_tint(p: &Painter, bounds: Rect, extent: f32) {
    if !bounds.is_finite() || !bounds.is_positive() || !extent.is_finite() {
        return;
    }
    let clip = p.clip_rect().intersect(bounds);
    let alpha = (255.0 * LAUNCHER_BACKDROP_DIM * extent.clamp(0.0, 1.0)).round() as u8;
    if alpha > 0 && clip.is_positive() {
        p.with_clip_rect(clip)
            .rect_filled(bounds, 0, Color32::from_black_alpha(alpha));
    }
}

pub(crate) fn compute_main_menu_width(screen: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let preferred = SpMetrics::MAIN_MENU_WIDTH * s;
    if screen.width().is_finite() && screen.width() > 0.0 {
        preferred.min(screen.width() * 0.92)
    } else {
        preferred
    }
}

#[derive(Clone, Copy)]
pub(super) enum MenuPane {
    Root,
    RunningControls,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuTitle {
    Ordinary,
    SteamGame,
    Shortcut,
}

// Preserve the existing standalone headless caller's Steam/ordinary contract.
impl From<bool> for MenuTitle {
    fn from(running_title: bool) -> Self {
        if running_title { Self::SteamGame } else { Self::Ordinary }
    }
}

impl MenuPane {
    fn row_insets(self, width: f32, scale: f32) -> (f32, f32) {
        match self {
            // home.steam-menu.default.layout.json: padding 0 16px 0 24px
            // (icon at x=24..44, 16px gap, label at x=60).
            // Collapse gutters only when an unusually narrow drawer would crowd the icon/label.
            Self::Root => {
                let unit = scale.min((width - 64.0 * scale).max(0.0) / 80.0);
                (24.0 * unit, 16.0 * unit)
            }
            // AppRunningControls is a separate panel, not a mod 64617 root row.
            Self::RunningControls => (20.0 * scale, 16.0 * scale),
        }
    }
}

/// The two-pane drawer can allocate substantially less than the preferred
/// 240 CSS px to a row at large accessibility scale. Collapse the decorative
/// column geometry first, not the row/hit target or its requested font scale.
/// At the reference width this returns exactly the original scale.
fn menu_content_geometry_scale(width: f32, scale: f32) -> f32 {
    scale.min(width.max(0.0) / 144.0)
}

pub(super) fn menu_trailing_inset(room: f32, measured: f32, preferred: f32, minimum: f32) -> f32 {
    (room - measured).clamp(minimum.min(preferred), preferred)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn menu_label_top(top: f32, height: f32, measured_h: f32) -> f32 {
    top + ((height - measured_h) * 0.5).max(0.0)
}

fn menu_label_gap(pane: MenuPane, geometry_s: f32, focus_t: f32) -> f32 {
    if matches!(pane, MenuPane::Root) {
        36.0 * geometry_s + 3.4 * geometry_s * focus_t
    } else {
        30.0 * geometry_s
    }
}

fn disclosure_width(p: &Painter, row_width: f32, geometry_s: f32, mark: &str) -> f32 {
    paint::text_width(p, mark, w::font_medium(SpTypography::ACTIVITY_META * geometry_s))
        .min(row_width * 0.28)
}

fn menu_label_fit(
    room: f32, measured: f32, size: f32, right_pad: f32, geometry_s: f32,
    compressed_title: bool,
) -> (f32, f32) {
    let pad = menu_trailing_inset(room, measured, right_pad, 6.0 * geometry_s);
    let width = (room - pad).max(1.0);
    let fitted = size * (width / measured.max(1.0)).clamp(0.84, 1.0);
    // A very narrow title column still needs a glyph plus the ellipsis.
    let fitted = if compressed_title { fitted.min((width / 1.5).max(1.0)) } else { fitted };
    (width, fitted)
}

fn shortcut_title_galley(
    p: &Painter, label: &str, width: f32, size: f32, rows: usize, color: Color32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(label.to_owned(), w::font(size), color, width);
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    p.layout_job(job)
}

/// The owning shortcut can occupy two title lines. Reserve the height before
/// registering hit targets, at the largest focus transform, never from an
/// animated font size or from the length in bytes. Keep the ordinary slot if
/// a very short viewport cannot show the two lines together.
pub(super) fn shortcut_title_row_height(
    p: &Painter, width: f32, s: f32, label: &str, mark: &str, base: f32, view: f32,
) -> f32 {
    let g = menu_content_geometry_scale(width, s);
    let (left, right) = MenuPane::Root.row_insets(width, g);
    let mark_w = disclosure_width(p, width, g, mark);
    let mark_gap = if mark_w > 0.0 { 8.0 * g } else { 0.0 };
    let (room, trailing_pad) = if mark_w > 0.0 {
        (width - right - mark_w - mark_gap - (left + menu_label_gap(MenuPane::Root, g, 1.0)), 0.0)
    } else {
        (width - (left + menu_label_gap(MenuPane::Root, g, 1.0)), right)
    };
    let size = SpTypography::MENU_ITEM * s * 1.1;
    let measured = paint::text_width(p, label, w::font(size));
    let (width, fitted) = menu_label_fit(room, measured, size, trailing_pad, g, g < s);
    // Galley advances are remeasured at the fitted size and current DPI.
    // The proportional estimate can claim that a rounded glyph still fits,
    // or miss a second source line entirely.
    if !paint::layout_line(p, label, w::font(fitted), Color32::PLACEHOLDER, width).elided {
        return base;
    }
    let text = shortcut_title_galley(p, label, width, fitted, 2, Color32::PLACEHOLDER);
    let needed = text.size().y + 8.0 * s;
    if text.rows.len() == 2 && needed <= view.max(base) {
        base.max(needed)
    } else {
        base
    }
}

// Measure the actual medium-weight controls text at the largest focused
// transform. Keep row bounds stable while focus animation runs, and retain the
// reference 48css/44pt baseline for labels that fit. For a narrow/short viewport,
// use at most three lines and ellipsis rather than reducing the text indefinitely.
fn running_control_label_width(p:&Painter,width:f32,s:f32,label:&str,content_scale:f32)->(f32,f32,bool) {
    let geometry_s=menu_content_geometry_scale(width,s);
    let (left,right)=MenuPane::RunningControls.row_insets(width,geometry_s);
    let size=SpTypography::MENU_ITEM*s*content_scale;
    let measured=paint::text_width(p,label,w::font_medium(size));
    let room=width-left-30.0*geometry_s;
    let width=(room-menu_trailing_inset(room,measured,right,6.0*geometry_s)).max(1.0);
    let fitted=size*(width/measured.max(1.0)).clamp(0.84,1.0);
    let single = !paint::layout_line(p, label, w::font_medium(fitted), Color32::PLACEHOLDER, width).elided;
    (width, fitted, single)
}
fn running_control_galley(p:&Painter,label:&str,width:f32,size:f32,max_rows:usize,color:Color32)->std::sync::Arc<egui::Galley> {
    let mut job=egui::text::LayoutJob::simple(label.to_owned(),w::font_medium(size),color,width.max(1.0));
    job.wrap.max_rows=max_rows;
    job.wrap.break_anywhere=true;
    job.wrap.overflow_character=Some('\u{2026}');
    p.layout_job(job)
}
pub(super) fn running_control_row_height(p:&Painter,width:f32,s:f32,label:&str,base:f32,view:f32)->f32 {
    let (width,size,single)=running_control_label_width(p,width,s,label,1.1);
    if single {return base;}
    let text=running_control_galley(p,label,width,size,3,Color32::PLACEHOLDER);
    base.max((text.size().y+8.0*s).min(view.max(base)))
}
fn fitted_running_control_galley(p:&Painter,label:&str,width:f32,size:f32,height:f32,s:f32,color:Color32)->std::sync::Arc<egui::Galley> {
    let allowed=(height-8.0*s).max(1.0);
    for lines in (2..=3).rev(){
        let g=running_control_galley(p,label,width,size,lines,color);
        if g.size().y<=allowed{return g;}
    }
    running_control_galley(p,label,width,size,1,color)
}

// Exact, locally captured inline icon art from Steam UI module 69385. The
// MainTabs call sites select Home, Library, Store, Friends, MediaGallery,
// Download, Settings and Power respectively. Source SHA-256 (sp.js):
// 692083495994d2b2cf686effd89c11fa987aefa45787cbfa212627c37eda9c7a
// Preserve each path's fill rule and its original viewBox; the MediaGallery
// (18 x 14) is centered in the 20-CSS-pixel square via SVG meet semantics.
fn menu_svg(icon: &str) -> Option<SteamSvg> {
    Some(match icon {
        icons::HOUSE => SteamSvg { name: "Home", view: [36.0, 36.0], paths: &[
            SteamSvgPath { d: "M32 15V32H22V22H14V32H4V15L18 3L32 15Z", even_odd: true },
        ] },
        icons::BOOKS => SteamSvg { name: "Library", view: [36.0, 36.0], paths: &[
            SteamSvgPath { d: "M16 4H4V16H16V4Z", even_odd: false },
            SteamSvgPath { d: "M16 20H4V32H16V20Z", even_odd: false },
            SteamSvgPath { d: "M32 4H20V16H32V4Z", even_odd: false },
            SteamSvgPath { d: "M32 20H20V32H32V20Z", even_odd: false },
        ] },
        icons::STORE => SteamSvg { name: "Store", view: [36.0, 36.0], paths: &[
            SteamSvgPath { d: "M33.78 19.22L19.22 33.78L4 18.56V4H18.56L33.78 19.22Z", even_odd: true },
        ] },
        icons::USERS => SteamSvg { name: "Friends", view: [36.0, 36.0], paths: &[
            SteamSvgPath { d: "M18 26V31H2V26C2 23.8783 2.84285 21.8434 4.34315 20.3431C5.84344 18.8429 7.87827 18 10 18C12.1217 18 14.1566 18.8429 15.6569 20.3431C17.1571 21.8434 18 23.8783 18 26ZM10 15C10.89 15 11.76 14.7361 12.5001 14.2416C13.2401 13.7471 13.8169 13.0443 14.1575 12.2221C14.4981 11.3998 14.5872 10.495 14.4135 9.6221C14.2399 8.74918 13.8113 7.94736 13.182 7.31802C12.5526 6.68868 11.7508 6.2601 10.8779 6.08647C10.005 5.91283 9.10019 6.00195 8.27792 6.34254C7.45566 6.68314 6.75285 7.25991 6.25839 7.99994C5.76392 8.73996 5.5 9.60999 5.5 10.5C5.49868 11.0913 5.61418 11.6771 5.83986 12.2236C6.06554 12.7702 6.39695 13.2668 6.81508 13.6849C7.23321 14.103 7.72981 14.4345 8.27637 14.6601C8.82293 14.8858 9.40868 15.0013 10 15ZM31.66 18.34C30.8643 17.5434 29.9094 16.9238 28.8578 16.5216C27.8062 16.1194 26.6815 15.9437 25.5574 16.006C24.4332 16.0683 23.3348 16.3672 22.3341 16.8831C21.3334 17.399 20.4528 18.1204 19.75 19C21.2201 21.0373 22.0077 23.4877 22 26V29H34V24C34.0008 22.9491 33.7946 21.9084 33.3931 20.9372C32.9916 19.966 32.4027 19.0835 31.66 18.34ZM26 13C26.89 13 27.76 12.7361 28.5001 12.2416C29.2401 11.7471 29.8169 11.0443 30.1575 10.2221C30.4981 9.39981 30.5872 8.49501 30.4135 7.6221C30.2399 6.74918 29.8113 5.94736 29.182 5.31802C28.5526 4.68868 27.7508 4.2601 26.8779 4.08647C26.005 3.91283 25.1002 4.00195 24.2779 4.34254C23.4557 4.68314 22.7529 5.25991 22.2584 5.99994C21.7639 6.73996 21.5 7.60999 21.5 8.5C21.4987 9.09132 21.6142 9.67708 21.8399 10.2236C22.0655 10.7702 22.397 11.2668 22.8151 11.6849C23.2332 12.103 23.7298 12.4345 24.2764 12.6601C24.8229 12.8858 25.4087 13.0013 26 13Z", even_odd: false },
        ] },
        icons::IMAGE => SteamSvg { name: "MediaGallery", view: [18.0, 14.0], paths: &[
            SteamSvgPath { d: "M0.111115 0.361084V13.6944H17.8889V0.361084H0.111115ZM12.8889 2.58331C13.2185 2.58331 13.5408 2.68105 13.8148 2.86419C14.0889 3.04733 14.3025 3.30762 14.4287 3.61217C14.5548 3.91671 14.5878 4.25182 14.5235 4.57512C14.4592 4.89843 14.3005 5.1954 14.0674 5.42848C13.8343 5.66157 13.5373 5.82031 13.214 5.88462C12.8907 5.94892 12.5556 5.91592 12.2511 5.78977C11.9465 5.66363 11.6862 5.45001 11.5031 5.17592C11.32 4.90184 11.2222 4.57961 11.2222 4.24997C11.2222 3.80795 11.3978 3.38402 11.7104 3.07146C12.0229 2.7589 12.4469 2.58331 12.8889 2.58331V2.58331ZM11.7778 11.4722H2.33334L7.05556 5.36108L9.77778 8.88331L11.2222 7.02775L14.6778 11.4722H11.7778Z", even_odd: false },
        ] },
        icons::DOWNLOAD => SteamSvg { name: "Download", view: [36.0, 36.0], paths: &[
            SteamSvgPath { d: "M29 23V27H7V23H2V32H34V23H29Z", even_odd: true },
            SteamSvgPath { d: "M20 14.1716L24.5858 9.58578L27.4142 12.4142L18 21.8284L8.58582 12.4142L11.4142 9.58578L16 14.1715V2H20V14.1716Z", even_odd: false },
        ] },
        icons::GEAR => SteamSvg { name: "Settings", view: [36.0, 36.0], paths: &[
            SteamSvgPath { d: "M33 20.38V15.62L29.07 14.9C28.8121 14.015 28.453 13.1628 28 12.36L30.27 9.08L26.92 5.71L23.64 8C22.8372 7.54696 21.985 7.18793 21.1 6.93L20.38 3H15.62L14.9 6.93C14.015 7.18793 13.1628 7.54696 12.36 8L9.08 5.71L5.71 9.08L8 12.36C7.54696 13.1628 7.18793 14.015 6.93 14.9L3 15.62V20.38L6.93 21.1C7.18793 21.985 7.54696 22.8372 8 23.64L5.71 26.92L9.08 30.29L12.36 28C13.1637 28.4461 14.0159 28.7984 14.9 29.05L15.62 33H20.38L21.1 29.07C21.985 28.8121 22.8372 28.453 23.64 28L26.92 30.27L30.29 26.9L28 23.64C28.4461 22.8363 28.7984 21.9841 29.05 21.1L33 20.38ZM18 23C17.0111 23 16.0444 22.7068 15.2221 22.1573C14.3999 21.6079 13.759 20.827 13.3806 19.9134C13.0022 18.9998 12.9031 17.9945 13.0961 17.0245C13.289 16.0546 13.7652 15.1637 14.4645 14.4645C15.1637 13.7652 16.0546 13.289 17.0245 13.0961C17.9945 12.9031 18.9998 13.0022 19.9134 13.3806C20.827 13.759 21.6079 14.3999 22.1573 15.2221C22.7068 16.0444 23 17.0111 23 18C23 18.6566 22.8707 19.3068 22.6194 19.9134C22.3681 20.52 21.9998 21.0712 21.5355 21.5355C21.0712 21.9998 20.52 22.3681 19.9134 22.6194C19.3068 22.8707 18.6566 23 18 23Z", even_odd: false },
        ] },
        icons::POWER => SteamSvg { name: "Power", view: [36.0, 36.0], paths: &[
            SteamSvgPath { d: "M33 18C33.0014 20.7047 32.2715 23.3594 30.8875 25.6832C29.5035 28.0069 27.517 29.9133 25.1382 31.2004C22.7594 32.4875 20.0769 33.1075 17.3746 32.9947C14.6722 32.8819 12.0507 32.0406 9.7874 30.5597C7.52413 29.0789 5.70334 27.0137 4.5178 24.5827C3.33226 22.1517 2.82607 19.4454 3.05281 16.7502C3.27955 14.0551 4.2308 11.4714 5.80584 9.2726C7.38089 7.07385 9.52113 5.34187 12 4.26V8.79C10.0125 10.0834 8.49624 11.9845 7.67712 14.2098C6.85801 16.4351 6.77992 18.8655 7.45451 21.1388C8.12909 23.4121 9.52023 25.4066 11.4206 26.8249C13.3209 28.2433 15.6287 29.0095 18 29.0095C20.3713 29.0095 22.6791 28.2433 24.5794 26.8249C26.4798 25.4066 27.8709 23.4121 28.5455 21.1388C29.2201 18.8655 29.142 16.4351 28.3229 14.2098C27.5038 11.9845 25.9875 10.0834 24 8.79V4.26C26.6738 5.42694 28.9493 7.34824 30.5478 9.78866C32.1463 12.2291 32.9985 15.0827 33 18ZM20 1H16V15H20V1Z", even_odd: false },
        ] },
        _ => return None,
    })
}


fn paint_steam_main_menu_icon(p: &Painter, rect: Rect, icon: &str, fg: Color32) -> bool {
    let side = rect.width().min(rect.height());
    if !rect.is_finite() || !side.is_finite() || side <= 1.0 {
        return false;
    }
    let Some(svg) = menu_svg(icon) else { return false; };
    let square = Rect::from_center_size(rect.center(), Vec2::splat(side));
    paint_steam_svg_mask(p, square, svg, fg)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_main_menu_row_face(
    p: &Painter,
    rect: Rect,
    pane: MenuPane,
    s: f32,
    label: &str,
    end_mark: &str,
    icon: &str,
    danger: bool,
    active_route: bool,
    title: impl Into<MenuTitle>,
    focused: bool,
    glow: f32,
    high_contrast: bool,
    content_scale: f32,
    paint_icon: impl FnOnce(Rect) -> bool,
) {
    if !primitives::rect_is_finite(rect) || !rect.is_positive() { return; }
    // Official SteamOS Left Main Menu rows are sharp full-width bands (border-radius: 0px).
    let focus_radius = match pane {
        MenuPane::Root => CornerRadius::ZERO,
        MenuPane::RunningControls => primitives::corner_radius((8.0 * s).min(rect.height() * 0.25)),
    };

    // Row focus / hover surface:
    // - Active route + focused: rgba(255, 255, 255, 0.20) (#3E4349 on #0E141B)
    // - Inactive route + focused: rgba(255, 255, 255, 0.10) (#272C32 on #0E141B)
    // - High-contrast: solid #ffffff; Destructive: #de3618.
    let base_bg = SpPalette::GREYNEUTRAL_2;
    let (row_fill, _cutout_bg) = if focused {
        if high_contrast {
            (Some(SpPalette::FOCUS_BG), SpPalette::FOCUS_BG)
        } else if danger {
            (Some(SpPalette::DESTRUCTIVE_RED), SpPalette::DESTRUCTIVE_RED)
        } else if active_route {
            (
                Some(SpPalette::SURFACE_TRANSLUCENT_20),
                w::mix(base_bg, Color32::WHITE, 0.20),
            )
        } else {
            (
                Some(Color32::from_rgba_unmultiplied(255, 255, 255, 26)),
                w::mix(base_bg, Color32::WHITE, 0.10),
            )
        }
    } else if glow > 0.01 {
        let g = glow.clamp(0.0, 1.0);
        if danger {
            (
                Some(SpPalette::DESTRUCTIVE_RED.gamma_multiply(0.35 * g)),
                w::mix(base_bg, SpPalette::DESTRUCTIVE_RED, 0.35 * g),
            )
        } else {
            let alpha = if active_route { 0.20 * g } else { 0.10 * g };
            (
                Some(Color32::from_rgba_unmultiplied(
                    255,
                    255,
                    255,
                    (alpha * 255.0).round() as u8,
                )),
                w::mix(base_bg, Color32::WHITE, alpha),
            )
        }
    } else {
        (None, base_bg)
    };
    if matches!(pane, MenuPane::Root) {
        // Keep every root row's face flush `#0E141B` to the drawer edge before
        // compositing translucent focus bands (`rgba(255,255,255,0.20 / 0.10)`).
        p.rect_filled(rect, CornerRadius::ZERO, base_bg);
    }
    if let Some(bg) = row_fill {
        p.rect_filled(rect, focus_radius, bg);
    }

    let optical_cy = rect.center().y;

    // Active top-level route indicator (`.ActiveDot`: [-6, 200, 11, 26.5] with
    // `border-radius: 6px`, clipped at `x >= rect.left()` -> full semicircular right cap
    // `5x26.5 CSS px` flush left without epaint clamping radius to `5/2 = 2.5px`).
    if active_route {
        let visible_w = (5.0 * s).max(3.0);
        let full_w = visible_w + 6.0 * s;
        let pill_h = (26.5 * s).min(rect.height() * 0.72);
        let pill = Rect::from_min_size(
            pos2(rect.left() - (full_w - visible_w), optical_cy - pill_h * 0.5),
            vec2(full_w, pill_h),
        );
        let r = (SpMetrics::RADIUS_MD * s).clamp(0.0, 255.0).round() as u8;
        let pill_clip = p.clip_rect().intersect(rect);
        if pill_clip.is_positive() {
            p.with_clip_rect(pill_clip)
                .rect_filled(pill, CornerRadius::same(r), SpPalette::BLUE_8);
        }
    }

    let fg = if focused && high_contrast {
        SpPalette::FOCUS_INK
    } else if focused {
        SpPalette::HIGH_EMPHASIS
    } else if danger {
        SpPalette::DESTRUCTIVE_RED
    } else if active_route {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::GREYNEUTRAL_12
    };

    // Only a running-game disclosure caret or the verified Settings update
    // indicator is accepted at the shared desktop/headless paint boundary.
    let title = title.into();
    let running_title = title != MenuTitle::Ordinary;
    let settings_mark = matches!(pane, MenuPane::Root)
        && !running_title && icon == icons::GEAR && end_mark == "!";
    let disclosure = matches!(pane, MenuPane::Root)
        && running_title && end_mark.chars().count() == 1
        && end_mark.chars().all(|glyph| (0xe000..=0xf8ff).contains(&(glyph as u32)));

    let geometry_s = menu_content_geometry_scale(rect.width(), s);
    let compressed = geometry_s < s;
    let (pad_left, pad_right) = pane.row_insets(rect.width(), geometry_s);
    let cy = rect.center().y;

    let focus_t = if matches!(pane, MenuPane::Root) {
        ((content_scale - 1.0) / 0.10).clamp(0.0, 1.0)
    } else {
        0.0
    };
    // CSS `transform: scale(1.1); transform-origin: 12% 50%` shifts the icon center
    // by +0.5 CSS px (34.0 -> 34.5) and the label origin by +3.4 CSS px (60.0 -> 63.4).
    let icon_cx = rect.left() + pad_left + 10.0 * geometry_s + 0.5 * geometry_s * focus_t;
    let icon_size = SpMetrics::MAIN_MENU_ICON_SIZE * geometry_s * content_scale;
    let icon_rect = Rect::from_center_size(pos2(icon_cx, optical_cy), Vec2::splat(icon_size));
    if !paint_icon(icon_rect) && !paint_steam_main_menu_icon(p, icon_rect, icon, fg) {
        p.text(
            pos2(icon_cx, optical_cy),
            Align2::CENTER_CENTER,
            icon,
            w::font(icon_size),
            fg,
        );
    }

    let mark_font = w::font_medium(SpTypography::ACTIVITY_META * geometry_s);
    let mark_w = if disclosure {
        disclosure_width(p, rect.width(), geometry_s, end_mark)
    } else {
        0.0
    };
    let mark_gap = if mark_w > 0.0 { 8.0 * geometry_s } else { 0.0 };

    // Keep a single icon/label column through the focus animation (x=60 idle, x=63.4 at 1.1x).
    let label_x = rect.left() + pad_left + menu_label_gap(pane, geometry_s, focus_t);
    // Official SteamOS Left Main Menu (`Heading-small`) uses Regular 400 weight (`18px/22px`),
    // while RunningControls keeps medium emphasis.
    let label_font = |sz: f32| match pane {
        MenuPane::Root => w::font(sz),
        MenuPane::RunningControls => w::font_medium(sz),
    };
    let size = SpTypography::MENU_ITEM * s * content_scale;
    let measured = paint::text_width(p, label, label_font(size));
    let (room, trailing_pad) = if mark_w > 0.0 {
        // Reserve pad_right + caret + mark_gap upfront so a long running title
        // can never borrow from the caret's right gutter and overlap the glyph.
        (rect.right() - pad_right - mark_w - mark_gap - label_x, 0.0)
    } else {
        (rect.right() - label_x, pad_right)
    };
    let (width, fitted) = menu_label_fit(
        room, measured, size, trailing_pad, geometry_s, compressed && running_title,
    );
    let label_bounds = Rect::from_min_max(
        pos2(label_x, rect.top()),
        pos2(label_x + width, rect.bottom()),
    );
    let label_painter = p.with_clip_rect(label_bounds.intersect(p.clip_rect()));
    let label_cy = if matches!(pane, MenuPane::Root) {
        // Compensate for egui's font line-box descent bias at 1.0x vs 1.1x scale so
        // both idle and focused CJK/Latin visual ink centers sit on the exact row axis.
        cy - (1.65 - 1.15 * focus_t) * geometry_s
    } else {
        cy
    };
    let one_line = paint::layout_line(&label_painter, label, label_font(fitted), fg, width);
    let shortcut_wrap = if title == MenuTitle::Shortcut && one_line.elided {
        let g = shortcut_title_galley(p, label, width, fitted, 2, fg);
        (g.rows.len() == 2 && g.size().y <= (rect.height() - 8.0 * s).max(0.0) + 0.01)
            .then_some(g)
    } else {
        None
    };
    if let Some(galley) = shortcut_wrap {
        let y = menu_label_top(rect.top(), rect.height(), galley.size().y);
        label_painter.galley(pos2(label_x, y), galley, fg);
    } else if running_title || !one_line.elided {
        paint::line_galley(
            &label_painter,
            pos2(label_x, label_cy),
            Align2::LEFT_CENTER,
            label,
            one_line,
            fg,
        );
    } else if matches!(pane, MenuPane::RunningControls) {
        // The host reserved this real height prior to focus/scroll registration.
        // Never hide the bottom line by painting a larger unbounded galley.
        let galley=fitted_running_control_galley(p,label,width,fitted,rect.height(),s,fg);
        let y=menu_label_top(rect.top(),rect.height(),galley.size().y);
        label_painter.galley(pos2(label_x,y),galley,fg);
    } else {
        // Keep arbitrary game titles bounded; real route labels get two lines.
        // Center the actual wrapped galley rather than guessing two line heights.
        // The animated icon and caret keep their columns even for wider CJK labels.
        let mut text_size = fitted.min(rect.height() * 0.35);
        let floor = (9.0 * geometry_s).min(text_size);
        let galley = loop {
            let mut job = egui::text::LayoutJob::simple(
                label.to_owned(),
                label_font(text_size),
                fg,
                width,
            );
            // Normal-width localized root labels can be exceptionally long too.
            // Keep the official fixed grid and explicitly elide beyond two lines.
            job.wrap.max_rows = 2;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('…');
            let g = p.layout_job(job);
            if g.size().y <= rect.height() || text_size <= floor {
                break g;
            }
            text_size = (text_size - 1.0).max(floor);
        };
        let y = menu_label_top(rect.top(), rect.height(), galley.size().y);
        label_painter.galley(pos2(label_x, y), galley, fg);
    }

    if settings_mark {
        // The reference puts a tiny unboxed exclamation on the gear's
        // upper-right quadrant. Its box scales and moves with the gear,
        // not with the trailing edge or the width of the translated title.
        let q = |x: f32, y: f32| pos2(icon_rect.left() + x * icon_size, icon_rect.top() + y * icon_size);
        let badge = p.with_clip_rect(p.clip_rect().intersect(rect));
        badge.add(egui::Shape::convex_polygon(
            vec![q(0.774, 0.07), q(0.946, 0.07), q(0.908, 0.29), q(0.812, 0.29)],
            SpPalette::BATTERY_LOW_YELLOW,
            egui::Stroke::NONE,
        ));
        badge.circle_filled(q(0.86, 0.40), icon_size * 0.071, SpPalette::BATTERY_LOW_YELLOW);
    }
    if disclosure && mark_w > 0.0 {
        paint::line(
            p,
            pos2(rect.right() - pad_right, cy),
            Align2::RIGHT_CENTER,
            end_mark,
            mark_font,
            fg,
            mark_w,
        );
    }
}

/// Subtle upward bottom shadow above the 40–41.5 CSS px footer (`sp.css` mod 18831:
/// `box-shadow: 0px -4px 10px 0px rgba(0, 0, 0, 0.25)` on `.BottomMask`).
pub(super) fn paint_main_menu_bottom_shadow(p: &Painter, panel: Rect, s: f32) {
    if !primitives::rect_is_finite(panel) || !panel.is_positive() {
        return;
    }
    let shadow_h = (10.0 * primitives::sanitize_scale(s)).min(panel.height());
    if shadow_h <= 0.5 {
        return;
    }
    let band = Rect::from_min_max(pos2(panel.left(), panel.bottom() - shadow_h), panel.max);
    // Calibrated to empirical SteamOS `.BottomMask` edge darkening (`[14,20,27] -> [12,17,23]`).
    w::gradient(p, band, Color32::TRANSPARENT, Color32::from_black_alpha(40), false);
}

#[cfg(test)]
mod dark_tint_tests {
    use super::*;
    use crate::test_textures::FrameTextures;


    #[test]
    fn w53_compact_running_card_and_commands_keep_separate_ink() {
        let first = "超长前台游戏名称 Long foreground game ".repeat(24);
        let second = "Другой длинный заголовок Background becomes foreground ".repeat(24);
        for (dpr, s, pane_width) in [(1.0_f32, 1.0_f32, 230.0_f32), (1.42, 2.70, 158.0), (1.50, 2.85, 143.0)] {
            let ctx = egui::Context::default();
            super::super::install_main_menu_test_fonts(&ctx);
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(2.0 * pane_width + 24.0, 640.0));
            for (title, commands) in [
                (Some(first.as_str()), &["Resume game", "Exit game"][..]),
                (Some(second.as_str()), &["Resume game", "Exit game"][..]),
                (Some(second.as_str()), &["Exiting game..."][..]),
                (None, &[][..]),
            ] {
                let card = Rect::from_min_size(pos2(12.0, 36.0), vec2(pane_width, 48.0 * s));
                let mut control_rows = Vec::new();
                let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut output = ctx.run_ui(input, |ui| {
                    if let Some(title) = title {
                        paint_main_menu_row_face(
                            &ui.painter().with_clip_rect(card), card, MenuPane::Root, s,
                            title, icons::CARET_RIGHT, icons::PLAY, false, false, MenuTitle::SteamGame,
                            true, 1.0, false, 1.1, |_| true,
                        );
                    }
                    let mut y = card.top();
                    for label in commands {
                        let height = running_control_row_height(ui.painter(), pane_width, s, label, 48.0 * s, screen.height());
                        let rect = Rect::from_min_size(pos2(card.right(), y), vec2(pane_width, height));
                        control_rows.push(rect);
                        paint_main_menu_row_face(
                            &ui.painter().with_clip_rect(rect), rect, MenuPane::RunningControls, s,
                            label, "", icons::PLAY, *label == "Exit game", false, MenuTitle::Ordinary,
                            true, 1.0, false, 1.1, |_| true,
                        );
                        y += height;
                    }
                });
                textures.finish(&mut output);
                assert!((output.pixels_per_point - dpr).abs() < 0.001);
                let shape = |label: &str| output.shapes.iter().find_map(|sh| match &sh.shape {
                    Shape::Text(t) if t.galley.job.text == label => Some((sh.clip_rect, t)),
                    _ => None,
                });
                for old in [&first, &second] {
                    assert_eq!(shape(old).is_some(), title == Some(old.as_str()));
                }
                if let Some(title) = title {
                    let (clip, glyph) = shape(title).expect("current game title");
                    let (caret_clip, caret) = shape(icons::CARET_RIGHT).expect("current game disclosure");
                    assert!(glyph.galley.elided && glyph.galley.rows.len() == 1);
                    assert!(card.contains_rect(clip) && card.contains_rect(caret_clip));
                    assert!(clip.right() + 1.0 / dpr <= caret.pos.x);
                }
                for label in ["Resume game", "Exit game", "Exiting game..."] {
                    assert_eq!(shape(label).is_some(), commands.contains(&label));
                }
                for (&label, row) in commands.iter().zip(control_rows) {
                    let (clip, glyph) = shape(label).expect("current running control");
                    assert!(row.contains_rect(clip) && clip.left() >= card.right());
                    assert!(glyph.galley.size().y <= row.height() && glyph.galley.size().x > 0.0);
                }
            }
        }
    }

    #[test]
    fn w41_squeezed_running_title_keeps_icon_visible_text_and_caret() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let title="A very long synthetic running title ".repeat(32);
        let scale=2.85; // 1.9 baseline times 150% accessibility
        assert_eq!(menu_content_geometry_scale(240.0*scale,scale),scale);
        for width in [120.0,160.0,240.0*scale] {
            let rect=Rect::from_min_size(pos2(12.0,28.0),vec2(width,46.0*scale));
            let mut icon=None;
            let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
                paint_main_menu_row_face(&ui.painter().with_clip_rect(rect),rect,MenuPane::Root,scale,
                    &title,icons::CARET_RIGHT,icons::PLAY,false,true,true,true,1.0,false,1.1,
                    |r|{icon=Some(r);true});
            });
            textures.finish(&mut out);
            let icon=icon.expect("running icon");
            assert!(rect.contains_rect(icon));
            let mut title_clip=None;
            let mut caret_left=None;
            for sh in &out.shapes {
                if let Shape::Text(t)=&sh.shape {
                    if t.galley.job.text==title {
                        assert!(t.galley.elided && t.galley.rows.len()==1);
                        assert!(t.galley.size().x>0.0);
                        title_clip=Some(sh.clip_rect);
                    } else if t.galley.job.text==icons::CARET_RIGHT {
                        caret_left=Some(t.pos.x);
                    }
                }
            }
            let clip=title_clip.expect("one visible title galley");
            assert!(clip.width()>10.0 && clip.left()>=icon.right());
            assert!(rect.contains_rect(clip));
            assert!(clip.right()<=caret_left.expect("caret") + 0.01);
        }
    }

    #[test]
    fn m28c_long_running_title_preserves_gap_before_caret_at_142_and_150() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let title = "超长运行游戏名称 Super Long Running Game Title ".repeat(16);
        for s in [1.42_f32, 1.50_f32] {
            for title_kind in [MenuTitle::SteamGame, MenuTitle::Shortcut] {
                for width in [240.0 * s, 160.0 * s] {
                    let g = menu_content_geometry_scale(width, s);
                    let (_, pad_right) = MenuPane::Root.row_insets(width, g);
                    let rect = Rect::from_min_size(pos2(12.0, 28.0), vec2(width, 48.0 * s));
                    let mut icon = None;
                    let mut mark_w = 0.0;
                    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                        let p = ui.painter().with_clip_rect(rect);
                        mark_w = disclosure_width(&p, rect.width(), g, icons::CARET_RIGHT);
                        paint_main_menu_row_face(
                            &p, rect, MenuPane::Root, s, &title, icons::CARET_RIGHT,
                            icons::PLAY, false, true, title_kind, true, 1.0, false, 1.1,
                            |r| { icon = Some(r); true },
                        );
                    });
                    textures.finish(&mut out);
                    let icon = icon.expect("running icon");
                    let title_clip = out.shapes.iter().find_map(|sh| match &sh.shape {
                        Shape::Text(t) if t.galley.job.text == title => Some(sh.clip_rect),
                        _ => None,
                    }).expect("running title");
                    let caret_left = rect.right() - pad_right - mark_w;
                    let gap = 8.0 * g;
                    assert!(title_clip.left() >= icon.right(), "s={s} width={width}");
                    assert!(
                        title_clip.right() <= caret_left - gap + 0.01,
                        "s={s} width={width}: title_clip.right={} exceeded caret_left-gap={}",
                        title_clip.right(),
                        caret_left - gap
                    );
                }
            }
        }
    }

    #[test]
    fn w41_squeezed_running_controls_wrap_within_the_actual_row() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let title="Exceptionally long synthetic control label ".repeat(30);
        let scale=2.85;
        for width in [120.0,160.0] {
            let rect=Rect::from_min_size(pos2(12.0,24.0),vec2(width,46.0*scale));
            let mut icon=None;
            let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
                paint_main_menu_row_face(&ui.painter().with_clip_rect(rect),rect,MenuPane::RunningControls,scale,
                    &title,"",icons::GEAR,false,false,false,true,1.0,false,1.1,
                    |r|{icon=Some(r);true});
            });
            textures.finish(&mut out);
            let icon=icon.expect("control icon");
            assert!(rect.contains_rect(icon));
            let (text,clip)=out.shapes.iter().find_map(|sh|match &sh.shape {
                Shape::Text(t) if t.galley.job.text==title=>Some((t,sh.clip_rect)),_=>None,
            }).expect("real control label");
            assert!(clip.width()>10.0 && clip.left()>=icon.right());
            assert!(rect.contains_rect(clip));
            assert!(text.galley.rows.len()<=2 && text.galley.elided);
            assert!(text.pos.y>=rect.top()-0.01 && text.pos.y+text.galley.size().y<=rect.bottom()+0.01);
        }
    }

    #[test]
    fn m42m_measured_drawer_rows_keep_a_visible_second_line_and_original_marks() {
        let ctx = egui::Context::default();
        super::super::install_main_menu_test_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let label = "Northern Trek\nNightfall";
        for s in [1.0_f32, 1.42, 1.5] {
            let width = 240.0 * s;
            let base = 48.0 * s;
            for pane in [MenuPane::Root, MenuPane::RunningControls] {
                let (title, end_mark) = match pane {
                    MenuPane::Root => (MenuTitle::Shortcut, icons::CARET_RIGHT),
                    MenuPane::RunningControls => (MenuTitle::Ordinary, ""),
                };
                for content_scale in [1.0, 1.1] {
                    let mut icon = None;
                    let mut row = Rect::NOTHING;
                    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                        let p = ui.painter();
                        let height = match pane {
                            MenuPane::Root => shortcut_title_row_height(p, width, s, label, end_mark, base, 176.0 * s),
                            MenuPane::RunningControls => running_control_row_height(p, width, s, label, base, 176.0 * s),
                        };
                        row = Rect::from_min_size(pos2(10.0, 18.0), vec2(width, height));
                        paint_main_menu_row_face(
                            &p.with_clip_rect(row), row, pane, s, label, end_mark,
                            icons::PLAY, false, true, title, content_scale > 1.0, 0.0, false,
                            content_scale, |rect| { icon = Some(rect); true },
                        );
                    });
                    textures.finish(&mut out);
                    let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                        Shape::Text(text) if text.galley.job.text == label => Some((text, shape.clip_rect)),
                        _ => None,
                    }).expect("painted title and description");
                    assert_eq!(text.galley.rows.len(), 2);
                    assert!(!text.galley.elided, "scale={s} focus={content_scale} clip={clip:?}");
                    let glyphs = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    assert!(row.contains_rect(clip) && clip.expand(0.05).contains_rect(glyphs));
                    assert!(icon.expect("original leading icon").right() < clip.left());
                    if matches!(pane, MenuPane::Root) {
                        let caret = out.shapes.iter().find_map(|shape| match &shape.shape {
                            Shape::Text(text) if text.galley.job.text == end_mark => Some(text.pos.x),
                            _ => None,
                        }).expect("disclosure caret");
                        assert!(glyphs.right() < caret);
                    }
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, Shape::Rect(r)
                        if r.fill == SpPalette::BLUE_8 && (r.rect.right() - row.left() - 5.0 * s).abs() < 0.01)));
                }
            }
        }
    }

    #[test]
    fn official_main_menu_masks_are_nonempty_distinct_and_have_transparent_holes() {
        let all = [icons::HOUSE, icons::BOOKS, icons::STORE, icons::USERS,
            icons::IMAGE, icons::DOWNLOAD, icons::GEAR, icons::POWER];
        let mut masks = Vec::new();
        for icon in all {
            let svg = menu_svg(icon).unwrap();
            let img = rasterize_steam_svg_mask(svg, 96).unwrap();
            assert!(img.pixels.iter().any(|p| p.a() == 255));
            assert!(img.pixels.iter().any(|p| p.a() == 0));
            assert!(img.pixels.iter().any(|p| p.a() > 0 && p.a() < 255));
            assert!(masks.iter().all(|prior: &egui::ColorImage| prior.pixels != img.pixels));
            masks.push(img);
        }
        let alpha = |mask: &egui::ColorImage, x: usize, y: usize| mask.pixels[y * 96 + x].a();
        // The original Home path has an actual doorway, not painted-over
        // background. The exact gear has a transparent bore and solid housing.
        assert_eq!(alpha(&masks[0], 48, 76), 0);
        assert_eq!(alpha(&masks[0], 22, 76), 255);
        assert_eq!(alpha(&masks[6], 48, 48), 0);
        assert_eq!(alpha(&masks[6], 48, 24), 255);
        // MediaGallery's 18×14 aspect ratio is centered and its sun is a cutout.
        assert_eq!(alpha(&masks[4], 48, 2), 0);
        assert_eq!(alpha(&masks[4], 48, 93), 0);
        assert_eq!(alpha(&masks[4], 68, 33), 0);
        assert!(menu_svg("not-a-root-icon").is_none());
        assert!(parse_steam_svg_edges("M1 2 Q3 4 5 6").is_none());
    }

    #[test]
    fn official_main_menu_mask_reuses_cpu_cache_and_preserves_tint_and_placement() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let rect = Rect::from_center_size(pos2(40.0, 40.0), vec2(20.0, 30.0));
        let mut before = None;
        for fg in [Color32::WHITE, Color32::BLACK] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(paint_steam_main_menu_icon(ui.painter(), rect, icons::HOUSE, fg));
                let runs = super::super::glyphs::cached_steam_svg_mask(ui.ctx(), menu_svg(icons::HOUSE).unwrap()).unwrap();
                if let Some(old) = &before {
                    assert!(std::sync::Arc::ptr_eq(old, &runs));
                } else {
                    before = Some(runs);
                }
            });
            textures.finish(&mut out);
            let mesh = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Mesh(mesh) if mesh.vertices.iter().any(|v| v.color == fg) => Some(mesh),
                _ => None,
            }).expect("SVG coverage mesh");
            assert!(mesh.vertices.iter().all(|v| rect.contains(v.pos)));
            assert!(mesh.vertices.iter().all(|v| (30.0..=50.0).contains(&v.pos.y)));
            assert_eq!(mesh.texture_id, egui::TextureId::default());
        }
    }

    #[test]
    fn launcher_dark_tint_is_clipped_and_has_no_hidden_veil() {
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));
        let body = Rect::from_min_max(pos2(0.0, 40.0), pos2(800.0, 560.0));
        let ancestor = Rect::from_min_max(pos2(10.0, 30.0), pos2(790.0, 570.0));
        for (extent, alpha) in [(1.0, 179), (0.5, 89), (2.0, 179), (0.0, 0), (-1.0, 0), (f32::NAN, 0)] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(ancestor);
                paint_launcher_dark_tint(&p, body, extent);
                paint_launcher_dark_tint(&p, Rect::NOTHING, extent);
            });
            textures.finish(&mut output);
            let fills: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == body => Some((r.fill, s.clip_rect)),
                _ => None,
            }).collect();
            if alpha == 0 {
                assert!(fills.is_empty());
            } else {
                assert_eq!(fills, vec![(Color32::from_black_alpha(alpha), body.intersect(ancestor))]);
            }
        }
    }

    #[test]
    fn main_menu_row_never_paints_counts_and_only_settings_accepts_pending_mark() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let row = Rect::from_min_size(pos2(0.0, 100.0), vec2(240.0, 48.0) * 1.42);
        for (icon, mark, label, expected) in [
            (icons::USERS, "105", "Friends & Chat", false),
            (icons::DOWNLOAD, "7", "Downloads", false),
            (icons::USERS, "!", "Friends & Chat", false),
            (icons::GEAR, "", "Settings", false),
            (icons::GEAR, "!", "Settings", true),
        ] {
            let mut gear = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_main_menu_row_face(ui.painter(), row, MenuPane::Root, 1.42, label, mark,
                    icon, false, false, false, false, 0.0, false, 1.0, |rect| {
                        gear = Some(rect);
                        false
                    });
            });
            textures.finish(&mut out);
            let gear = gear.expect("icon layout");
            let upper_right = Rect::from_min_max(pos2(gear.center().x, gear.top()), pos2(gear.right(), gear.center().y));
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.job.text == label)));
            let yellow_dot = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Circle(c) if c.fill == SpPalette::BATTERY_LOW_YELLOW => Some(c),
                _ => None,
            });
            let yellow_stem = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Path(path) if path.fill == SpPalette::BATTERY_LOW_YELLOW => Some(path),
                _ => None,
            });
            assert_eq!(yellow_dot.is_some(), expected);
            assert_eq!(yellow_stem.is_some(), expected);
            if let (Some(dot), Some(stem)) = (yellow_dot, yellow_stem) {
                assert!(upper_right.contains(dot.center) && dot.radius < gear.width() * 0.1);
                assert_eq!(stem.points.len(), 4);
                assert!(stem.points.iter().all(|point| upper_right.contains(*point)));
            }
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.job.text == "!")));
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.job.text == "105" || t.galley.job.text == "7")));
        }
    }

    #[test]
    fn m25a_home_active_marker_does_not_follow_library_keyboard_or_touch_focus() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        for s in [1.0,1.42,1.5] {
            let home=Rect::from_min_size(pos2(10.0,20.0),vec2(240.0*s,48.0*s));
            let library=home.translate(vec2(0.0,home.height()));
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(500.0,400.0));
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                paint_main_menu_row_face(ui.painter(),home,MenuPane::Root,s,"Home","",icons::HOUSE,
                    false,true,false,false,0.0,false,1.1,|_|false);
                paint_main_menu_row_face(ui.painter(),library,MenuPane::Root,s,"Library","",icons::BOOKS,
                    false,false,false,true,0.0,false,1.1,|_|false);
            });
            textures.finish(&mut out);
            let marks:Vec<_>=out.shapes.iter().filter_map(|shape|match &shape.shape {
                Shape::Rect(r) if r.fill==SpPalette::BLUE_8=>Some(r.rect),_=>None,
            }).collect();
            assert_eq!(marks.len(),1);
            assert!((marks[0].center().y-home.center().y).abs()<0.01);
            assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,Shape::Rect(r)
                if r.rect==library&&r.fill==Color32::from_rgba_unmultiplied(255,255,255,26))));
        }
    }

    #[test]
    fn root_rows_use_sharp_focus_distinct_active_vs_inactive_surface_and_filled_icons() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let row = Rect::from_min_size(pos2(0.0, 200.0), vec2(240.0, 48.0));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        // 1. Active + focused row ("Home") uses sharp r=0 + 20% white + 5px blue pill + filled house.
        let mut active_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_main_menu_row_face(
                ui.painter(), row, MenuPane::Root, 1.0, "Home", "", icons::HOUSE,
                false, true, false, true, 0.0, false, 1.1, |_| false,
            );
        });
        textures.finish(&mut active_out);
        assert!(active_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == row && r.corner_radius == CornerRadius::ZERO
                && r.fill == SpPalette::SURFACE_TRANSLUCENT_20)));
        assert!(active_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.fill == SpPalette::BLUE_8
                && (r.rect.width() - 11.0).abs() < 0.01
                && (r.rect.right() - (row.left() + 5.0)).abs() < 0.01
                && (r.rect.height() - 26.5).abs() < 0.01
                && (r.rect.center().y - row.center().y).abs() < 0.01
                && r.corner_radius == CornerRadius::same(6)
                && (s.clip_rect.left() - row.left()).abs() < 0.01)));
        assert!(active_out.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(_))));
        assert!(!active_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Text(t) if t.galley.job.text == icons::HOUSE)));

        // 2. Inactive + focused row ("Settings") uses sharp r=0 + 10% white (#272C32 on #0E141B) + official gear SVG mask.
        let mut settings_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_main_menu_row_face(
                ui.painter(), row, MenuPane::Root, 1.0, "Settings", "", icons::GEAR,
                false, false, false, true, 0.0, false, 1.1, |_| false,
            );
        });
        textures.finish(&mut settings_out);
        assert!(settings_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == row && r.corner_radius == CornerRadius::ZERO
                && r.fill == Color32::from_rgba_unmultiplied(255, 255, 255, 26))));
        assert!(settings_out.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(_))));
        assert!(!settings_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Text(t) if t.galley.job.text == icons::GEAR)));

        // 3. All 8 permanent Left Main Menu icons render as cached SVG masks (zero Phosphor text fallback).
        let all_icons = [
            icons::HOUSE,
            icons::BOOKS,
            icons::STORE,
            icons::USERS,
            icons::IMAGE,
            icons::DOWNLOAD,
            icons::GEAR,
            icons::POWER,
        ];
        for (idx, glyph) in all_icons.into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_main_menu_row_face(
                    ui.painter(), row, MenuPane::Root, 1.0, "Item", "", glyph,
                    false, idx == 0, false, idx == 0, 0.0, false, if idx == 0 { 1.1 } else { 1.0 }, |_| false,
                );
            });
            textures.finish(&mut out);
            assert!(
                !out.shapes.iter().any(|s| matches!(&s.shape,
                    Shape::Text(t) if t.galley.job.text == glyph)),
                "icon {idx} unexpectedly fell back to Phosphor text glyph"
            );
            assert!(
                out.shapes.iter().any(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.rect == row && r.corner_radius == CornerRadius::ZERO
                        && r.fill == SpPalette::GREYNEUTRAL_2)),
                "root row {idx} must paint flush #0E141B base"
            );
        }

        // 4. RunningControls pane retains rounded focus highlight without flush Root base overwrite.
        let mut running_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_main_menu_row_face(
                ui.painter(), row, MenuPane::RunningControls, 1.0, "Resume", "", icons::HOUSE,
                false, false, false, true, 0.0, false, 1.0, |_| false,
            );
        });
        textures.finish(&mut running_out);
        assert!(running_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == row && r.corner_radius == CornerRadius::same(8))));
        assert!(!running_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == row && r.fill == SpPalette::GREYNEUTRAL_2)));

        // 5. Exposed backdrop rect helper clips strictly right of the panel.
        let bounds = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        assert_eq!(
            launcher_exposed_backdrop_rect(bounds, 341.0),
            Rect::from_min_max(pos2(341.0, 57.0), pos2(1920.0, 1021.0))
        );
        assert_eq!(launcher_exposed_backdrop_rect(bounds, f32::NAN), Rect::NOTHING);
    }
}
