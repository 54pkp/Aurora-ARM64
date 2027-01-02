//! SteamOS / Steam Deck Game Mode in-game non-web UI skin:
//! 1. Left slide-in Steam Overlay drawer (`InGameOverlaySpec` & `paint_ingame_overlay_drawer`)
//! 2. Corner-anchored non-focus-stealing SteamOS toasts (`SteamToastSpec`, `compute_toast_rect`, `paint_steam_toast`)
//! 3. Hold-Guide shortcut chord cheat-sheet overlay (`ChordSheetLayout` & `paint_chord_sheet`)
//!
//! All painters operate purely on `&egui::Painter` and never allocate focusable
//! widgets, ensuring toasts and overlays never steal input focus from a running game.

use egui::epaint::Shadow;
use egui::{Align2, Color32, CornerRadius, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use ui::{icons, widgets as w};

use super::paint;
use super::steam_skin::SpPalette;

/// Minimum accessible touch/controller target height in logical px.
pub(crate) const MIN_DRAWER_ITEM_HEIGHT: f32 = 44.0;

#[cfg(test)]
#[inline]
fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

#[inline]
fn sanitize_viewport(viewport: Rect) -> Rect {
    let min_x = if viewport.min.x.is_finite() { viewport.min.x } else { 0.0 };
    let min_y = if viewport.min.y.is_finite() { viewport.min.y } else { 0.0 };
    let max_x = if viewport.max.x.is_finite() { viewport.max.x.max(min_x) } else { min_x };
    let max_y = if viewport.max.y.is_finite() { viewport.max.y.max(min_y) } else { min_y };
    Rect::from_min_max(pos2(min_x, min_y), pos2(max_x, max_y))
}

// ---------------------------------------------------------------------------
// SteamOS Game Mode Palette (Single-Source from `steam_skin::SpPalette`)
// ---------------------------------------------------------------------------

/// Translucent dark scrim (`#0e141b`, `sp.css` `--color-greyneutral-2`).
pub(crate) const COLOR_SCRIM_BASE: Color32 = SpPalette::GREYNEUTRAL_2;
/// SteamOS drawer & card surface (`#23262e`, `sp.css` `--color-greyneutral-6`).
pub(crate) const COLOR_PANEL_BG: Color32 = SpPalette::GREYNEUTRAL_6;
/// Elevated row / card fill (`#2d323d`, `sp.css` `--color-greyneutral-7`).
pub(crate) const COLOR_SURFACE_ELEVATED: Color32 = SpPalette::GREYNEUTRAL_7;
/// SteamOS primary accent blue (`#1a9fff`, `sp.css` `--color-blue-8`).
pub(crate) const COLOR_STEAM_BLUE: Color32 = SpPalette::BLUE_8;
/// Focused crisp white fill/text (`#ffffff`).
pub(crate) const COLOR_FOCUS_WHITE: Color32 = SpPalette::FOCUS_BG;
/// Dark text on bright focused surface (`#0e141b`).
pub(crate) const COLOR_TEXT_ON_FOCUS: Color32 = SpPalette::FOCUS_INK;
/// Primary light text (`#ffffff`, `SpPalette::HIGH_EMPHASIS`).
pub(crate) const COLOR_TEXT_PRIMARY: Color32 = SpPalette::HIGH_EMPHASIS;
/// Secondary muted text (`#b8bcbf`, `sp.css` `--color-greyneutral-12`).
pub(crate) const COLOR_TEXT_SECONDARY: Color32 = SpPalette::GREYNEUTRAL_12;
/// Danger cue for Exit Game hover/focus (`SpPalette::DANGER`).
pub(crate) const COLOR_DANGER: Color32 = SpPalette::DANGER;
/// Rare achievement gold glow (`SpPalette::AMBER_BRIGHT`).
pub(crate) const COLOR_RARE_GOLD: Color32 = SpPalette::AMBER_BRIGHT;
/// Subtle panel border (`#3d4450`, `sp.css` `--color-greyneutral-8`).
pub(crate) const COLOR_BORDER_SUBTLE: Color32 = SpPalette::GREYNEUTRAL_8;

// ---------------------------------------------------------------------------
// 1. In-Game Left Steam Overlay Drawer
// ---------------------------------------------------------------------------

/// Nominal logical width of the SteamOS left in-game overlay drawer.
pub(crate) const DRAWER_WIDTH: f32 = 320.0;

/// Exact SteamOS in-game menu entries below the primary "Return to game" button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum OverlayMenuItem {
    Overview,
    Achievements,
    Guides,
    Notes,
    Timer,
    Friends,
    ControllerSettings,
    Screenshots,
    GameRecording,
    ExitGame,
}

impl OverlayMenuItem {
    pub(crate) const ALL: [Self; 10] = [
        Self::Overview,
        Self::Achievements,
        Self::Guides,
        Self::Notes,
        Self::Timer,
        Self::Friends,
        Self::ControllerSettings,
        Self::Screenshots,
        Self::GameRecording,
        Self::ExitGame,
    ];

    /// Localized menu label via `i18n::t!()` (Contract B).
    pub(crate) fn localized_label(self) -> &'static str {
        match self {
            Self::Overview => i18n::t!("Overview"),
            Self::Achievements => i18n::t!("Achievements"),
            Self::Guides => i18n::t!("Guides"),
            Self::Notes => i18n::t!("Notes"),
            Self::Timer => i18n::t!("Timer & Clock"),
            Self::Friends => i18n::t!("Friends"),
            Self::ControllerSettings => i18n::t!("Controller settings"),
            Self::Screenshots => i18n::t!("Screenshots"),
            Self::GameRecording => i18n::t!("Game Recording"),
            Self::ExitGame => i18n::t!("Stop game"),
        }
    }

    /// Bundled Phosphor icon glyph from `ui::icons::*` — zero tofu / emoji risk (Contract B).
    pub(crate) const fn icon_glyph(self) -> &'static str {
        match self {
            Self::Overview => icons::INFO,
            Self::Achievements => icons::TROPHY,
            Self::Guides => icons::BOOKS,
            Self::Notes => icons::NOTE,
            Self::Timer => icons::CLOCK,
            Self::Friends => icons::USERS,
            Self::ControllerSettings => icons::CONTROLLER,
            Self::Screenshots => icons::CAMERA,
            Self::GameRecording => icons::CIRCLE,
            Self::ExitGame => icons::POWER,
        }
    }

    pub(crate) const fn is_danger(self) -> bool {
        matches!(self, Self::ExitGame)
    }
}

/// Focus target inside the in-game left Steam overlay drawer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum OverlayFocusTarget {
    #[default]
    ResumeGame,
    MenuItem(OverlayMenuItem),
}

impl OverlayFocusTarget {
    /// Total focusable targets in the drawer (`ResumeGame` + 10 `OverlayMenuItem` entries).
    pub(crate) const COUNT: usize = 1 + OverlayMenuItem::ALL.len();

    /// Step focus forward/backward by `delta`, wrapping cleanly between
    /// `ResumeGame` and `OverlayMenuItem::ALL[0..10]` (Contract B).
    pub(crate) fn step(self, delta: isize) -> Self {
        let cur: isize = match self {
            Self::ResumeGame => 0,
            Self::MenuItem(item) => {
                let pos = OverlayMenuItem::ALL
                    .iter()
                    .position(|&candidate| candidate == item)
                    .unwrap_or(0);
                (pos + 1) as isize
            }
        };
        let len = Self::COUNT as isize;
        let next = (cur + delta.rem_euclid(len)).rem_euclid(len) as usize;
        if next == 0 {
            Self::ResumeGame
        } else {
            Self::MenuItem(OverlayMenuItem::ALL[next - 1])
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfirmStopChoice {
    Cancel,
    Stop,
}

/// The modal inherits the selected overlay theme (SteamGameMode or Aurora).
/// The state owner handles keys; only a direct primary click/tap is returned.
pub(crate) fn draw_confirm_stop(
    ctx: &egui::Context,
    theme: &ui::Theme,
    focus: ConfirmStopChoice,
    move_focus: bool,
) -> Option<ConfirmStopChoice> {
    draw_confirm_stop_for_language(ctx, theme, focus, move_focus, i18n::language())
}

fn draw_confirm_stop_for_language(
    ctx: &egui::Context,
    theme: &ui::Theme,
    focus: ConfirmStopChoice,
    move_focus: bool,
    lang: i18n::Lang,
) -> Option<ConfirmStopChoice> {
    let viewport = ctx.content_rect();
    let outer = (viewport.width() * 0.90).clamp(1.0, 480.0);
    let pad = (outer * 0.055).min(20.0).round() as i8;
    let width = (outer - 2.0 * (f32::from(pad) + 1.0)).max(1.0);
    let height = (viewport.height() * 0.14).clamp(24.0, 48.0);
    egui::Modal::new(egui::Id::unique("ingame-confirm-stop"))
        .backdrop_color(Color32::from_black_alpha(155))
        .frame(egui::Frame::new().fill(theme.surface)
            .stroke(Stroke::new(1.0, theme.border))
            .corner_radius(theme.corner_small())
            .inner_margin(egui::Margin::same(pad)))
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.add(egui::Label::new(w::text_bold(i18n::t!("Stop this game?", @lang lang), 21.0, theme.text)).wrap());
            ui.add_space(6.0);
            ui.add(egui::Label::new(w::text(i18n::t!("Unsaved game progress may be lost.", @lang lang), 15.0, theme.text_dim)).wrap());
            ui.add_space(12.0);
            let gap = width.min(64.0) * 0.125;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let size = vec2(((width - gap) * 0.5).max(1.0), height);
                let mut clicked = None;
                for (choice, label) in [(ConfirmStopChoice::Cancel, i18n::t!("Cancel", @lang lang)),
                    (ConfirmStopChoice::Stop, i18n::t!("Stop game", @lang lang))] {
                    let danger = choice == ConfirmStopChoice::Stop;
                    let ink = if danger { theme.danger } else { theme.text };
                    let outline = if choice == focus { Stroke::new(2.0, theme.accent) }
                        else { Stroke::new(1.0, theme.border) };
                    let response = ui.add_sized(size, egui::Button::new(w::text_semibold(label, 15.0, ink))
                        .wrap().fill(theme.raised).stroke(outline).corner_radius(theme.corner_small()));
                    if move_focus && choice == focus { response.request_focus(); }
                    if response.clicked_by(egui::PointerButton::Primary) { clicked = Some(choice); }
                }
                clicked
            }).inner
        }).inner
}

#[cfg(test)]
mod stop_dialog_tests {
    use super::*;

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        for (family, data) in [
            (egui::FontFamily::Proportional, include_bytes!("../../../../crates/ui/assets/fonts/Inter-Regular.ttf").as_slice()),
            (ui::theme::semibold(), include_bytes!("../../../../crates/ui/assets/fonts/Inter-SemiBold.ttf").as_slice()),
            (ui::theme::bold(), include_bytes!("../../../../crates/ui/assets/fonts/Inter-Bold.ttf").as_slice()),
        ] {
            let name = format!("stop-dialog-{family:?}");
            fonts.font_data.insert(name.clone(), egui::FontData::from_static(data).into());
            fonts.families.entry(family).or_default().insert(0, name);
        }
        ctx.set_fonts(fonts);
        ctx.set_zoom_factor(1.5);
        ctx
    }

    fn frame(
        ctx: &egui::Context,
        viewport: Rect,
        focus: ConfirmStopChoice,
        move_focus: bool,
        events: Vec<egui::Event>,
    ) -> (Option<ConfirmStopChoice>, Vec<egui::epaint::ClippedShape>) {
        let mut raw = egui::RawInput { screen_rect: Some(viewport), events, ..Default::default() };
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.42);
        let mut choice = None;
        let mut out = ctx.run_ui(raw, |ui| {
            choice = draw_confirm_stop_for_language(
                ui.ctx(), &ui::Theme::aurora(), focus, move_focus, i18n::Lang::Russian,
            );
        });
        crate::test_textures::finish_frame(ctx, &mut out);
        (choice, out.shapes)
    }

    fn text_bounds(shapes: &[egui::epaint::ClippedShape], key: &'static str, viewport: Rect) -> Rect {
        let label = i18n::tr_for_language(i18n::Lang::Russian, key);
        fn find(shape: &egui::Shape, label: &str) -> Option<(Rect, bool)> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some((text.galley.rect.translate(text.pos.to_vec2()), text.galley.elided))
                }
                egui::Shape::Vec(children) => children.iter().find_map(|shape| find(shape, label)),
                _ => None,
            }
        }
        let (rect, clip, elided) = shapes.iter().find_map(|shape| {
            find(&shape.shape, label).map(|(rect, elided)| (rect, shape.clip_rect, elided))
        }).unwrap_or_else(|| panic!("missing painted label: {label}"));
        assert!(!elided && clip.contains_rect(rect) && viewport.contains_rect(rect), "clipped label: {label}");
        rect
    }

    #[test]
    fn localized_stop_dialog_preserves_warning_and_actions_at_manual_zoom() {
        for size in [vec2(224.0, 240.0), vec2(480.0, 360.0)] {
            let ctx = context();
            let viewport = Rect::from_min_size(egui::Pos2::ZERO, size);
            let _ = frame(&ctx, viewport, ConfirmStopChoice::Cancel, true, vec![]);
            let _ = frame(&ctx, viewport, ConfirmStopChoice::Cancel, true, vec![]);
            let (choice, shapes) = frame(&ctx, viewport, ConfirmStopChoice::Cancel, false, vec![]);
            assert_eq!(choice, None);
            assert!((ctx.pixels_per_point() - 2.13).abs() < 0.001);
            let title = text_bounds(&shapes, "Stop this game?", viewport);
            let warning = text_bounds(&shapes, "Unsaved game progress may be lost.", viewport);
            let cancel = text_bounds(&shapes, "Cancel", viewport);
            let stop = text_bounds(&shapes, "Stop game", viewport);
            assert!(title.bottom() < warning.top());
            assert!(warning.bottom() < cancel.top().min(stop.top()));
            assert!(cancel.right() < stop.left());
        }
    }

    #[test]
    fn localized_stop_dialog_focus_does_not_redirect_pointer_selection() {
        let ctx = context();
        let viewport = Rect::from_min_size(egui::Pos2::ZERO, vec2(224.0, 240.0));
        let cancel = ConfirmStopChoice::Cancel;
        let stop = ConfirmStopChoice::Stop;
        let _ = frame(&ctx, viewport, cancel, true, vec![]);
        let _ = frame(&ctx, viewport, cancel, true, vec![]);
        let cancel_id = ctx.memory(|m| m.focused()).expect("Cancel receives initial focus");
        let (choice, shapes) = frame(&ctx, viewport, stop, true, vec![]);
        assert_eq!(choice, None);
        let stop_id = ctx.memory(|m| m.focused()).expect("Stop receives moved focus");
        assert_ne!(cancel_id, stop_id);
        let cancel_pos = text_bounds(&shapes, "Cancel", viewport).center();
        let stop_pos = text_bounds(&shapes, "Stop game", viewport).center();

        for (pos, focus, button, want) in [
            (cancel_pos, stop, egui::PointerButton::Primary, Some(cancel)),
            (stop_pos, cancel, egui::PointerButton::Secondary, None),
            (stop_pos, cancel, egui::PointerButton::Primary, Some(stop)),
        ] {
            let event = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE };
            assert_eq!(frame(&ctx, viewport, focus, true, vec![egui::Event::PointerMoved(pos)]).0, None);
            assert_eq!(frame(&ctx, viewport, focus, true, vec![event(true)]).0, None);
            assert_eq!(frame(&ctx, viewport, focus, false, vec![event(false)]).0, want);
            assert_eq!(frame(&ctx, viewport, focus, false, vec![]).0, None);
        }
    }
}


/// Specification for rendering the SteamOS in-game left overlay drawer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InGameOverlaySpec {
    /// Running game title shown in the drawer header.
    pub game_title: String,
    /// Formatted session elapsed time (e.g. `"已游玩 01:24"`).
    pub session_elapsed: String,
    /// Currently focused entry (gamepad / keyboard navigation).
    pub focused: OverlayFocusTarget,
    /// Optional pointer-hovered entry.
    pub hovered: Option<OverlayFocusTarget>,
    /// Slide-in animation progress in `0.0..=1.0` (`0.0` hidden, `1.0` open).
    pub slide_progress: f32,
}

impl InGameOverlaySpec {
    pub(crate) fn new(game_title: impl Into<String>, session_elapsed: impl Into<String>) -> Self {
        Self {
            game_title: game_title.into(),
            session_elapsed: session_elapsed.into(),
            focused: OverlayFocusTarget::ResumeGame,
            hovered: None,
            slide_progress: 1.0,
        }
    }
}

/// Computed, non-overlapping layout rectangles for the in-game left drawer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InGameOverlayLayout {
    pub scrim_rect: Rect,
    pub panel_rect: Rect,
    pub header_rect: Rect,
    pub resume_rect: Rect,
    pub divider_y: f32,
    pub item_rects: Vec<(OverlayMenuItem, Rect)>,
}

/// Compute deterministic, clamped, non-overlapping geometry for the 320px left drawer.
pub(crate) fn compute_ingame_overlay_layout(
    viewport: Rect,
    spec: &InGameOverlaySpec,
) -> InGameOverlayLayout {
    let viewport = sanitize_viewport(viewport);
    let vp_w = viewport.width().max(0.0);
    let vp_h = viewport.height().max(0.0);
    let progress = if spec.slide_progress.is_finite() {
        spec.slide_progress.clamp(0.0, 1.0)
    } else {
        1.0
    };

    let panel_w = DRAWER_WIDTH.min(vp_w);
    // Slide smoothly from `-panel_w` to `0.0` relative to `viewport.left()`.
    let slide_x = viewport.left() - panel_w * (1.0 - progress);
    let panel_rect = Rect::from_min_size(pos2(slide_x, viewport.top()), vec2(panel_w, vp_h));

    let pad_x = (20.0_f32).min(panel_w * 0.12);
    let inner_w = (panel_w - 2.0 * pad_x).max(0.0);
    let inner_left = panel_rect.left() + pad_x;

    // Distribute vertical budget safely so header, resume button, divider, and 8 menu items
    // never overlap even on very short viewports.
    let pad_top = (24.0_f32).min(vp_h * 0.06);
    let pad_bottom = (20.0_f32).min(vp_h * 0.05);
    let usable_h = (vp_h - pad_top - pad_bottom).max(0.0);

    // Nominal heights: header 76, gap 14, resume 48, divider_gap 18,
    // 10 items * 44 + 9 * 6 gap = 494. Total nominal = 650.
    let nominal_total = 650.0_f32;
    let v_scale = if usable_h < nominal_total && nominal_total > 0.0 {
        (usable_h / nominal_total).clamp(0.0, 1.0)
    } else {
        1.0
    };

    let header_h = 76.0 * v_scale;
    let gap_after_header = 14.0 * v_scale;
    let resume_h = 48.0 * v_scale;
    let divider_pad = 9.0 * v_scale;
    let item_h = (MIN_DRAWER_ITEM_HEIGHT * v_scale).max(MIN_DRAWER_ITEM_HEIGHT);
    let item_gap = 6.0 * v_scale;

    let mut y = panel_rect.top() + pad_top;

    let header_rect = Rect::from_min_size(pos2(inner_left, y), vec2(inner_w, header_h));
    y = header_rect.bottom() + gap_after_header;

    let resume_rect = Rect::from_min_size(pos2(inner_left, y), vec2(inner_w, resume_h));
    let divider_y = resume_rect.bottom() + divider_pad;
    y = divider_y + divider_pad;

    let mut item_rects = Vec::with_capacity(OverlayMenuItem::ALL.len());
    for (idx, item) in OverlayMenuItem::ALL.iter().copied().enumerate() {
        let remaining = (panel_rect.bottom() - pad_bottom - y).max(0.0);
        let h = item_h.min(remaining);
        let rect = Rect::from_min_size(pos2(inner_left, y), vec2(inner_w, h));
        item_rects.push((item, rect));
        y = rect.bottom();
        if idx + 1 < OverlayMenuItem::ALL.len() {
            y = (y + item_gap).min(panel_rect.bottom() - pad_bottom);
        }
    }

    InGameOverlayLayout {
        scrim_rect: viewport,
        panel_rect,
        header_rect,
        resume_rect,
        divider_y,
        item_rects,
    }
}

/// Paint the SteamOS 320px left in-game overlay drawer onto `painter`.
pub(crate) fn paint_ingame_overlay_drawer(
    painter: &Painter,
    viewport: Rect,
    spec: &InGameOverlaySpec,
) -> InGameOverlayLayout {
    let viewport = sanitize_viewport(viewport);
    let layout = compute_ingame_overlay_layout(viewport, spec);
    let progress = if spec.slide_progress.is_finite() {
        spec.slide_progress.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if progress <= 0.001 || !viewport.is_positive() {
        return layout;
    }

    let vp_painter = painter.with_clip_rect(viewport.intersect(painter.clip_rect()));

    // 1. Translucent #0e141b scrim covering the game viewport.
    let scrim_alpha = (0.68 * progress * 255.0).round().clamp(0.0, 255.0) as u8;
    vp_painter.rect_filled(
        layout.scrim_rect,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(
            COLOR_SCRIM_BASE.r(),
            COLOR_SCRIM_BASE.g(),
            COLOR_SCRIM_BASE.b(),
            scrim_alpha,
        ),
    );

    // 2. Soft right-edge drop shadow behind the #1b2838 drawer panel.
    let shadow = Shadow {
        offset: [8, 0],
        blur: 32,
        spread: 0,
        color: Color32::from_black_alpha((150.0 * progress) as u8),
    };
    vp_painter.add(shadow.as_shape(layout.panel_rect, CornerRadius::ZERO));

    // 3. #1b2838 panel fill + subtle right border highlight.
    vp_painter.rect_filled(layout.panel_rect, CornerRadius::ZERO, COLOR_PANEL_BG);
    vp_painter.line_segment(
        [layout.panel_rect.right_top(), layout.panel_rect.right_bottom()],
        Stroke::new(1.0, COLOR_BORDER_SUBTLE),
    );

    let panel_painter = vp_painter.with_clip_rect(layout.panel_rect.intersect(vp_painter.clip_rect()));

    // 4. Running game header (title + session elapsed time).
    if layout.header_rect.is_positive() {
        let pill_h = (20.0_f32).min(layout.header_rect.height() * 0.3);
        if pill_h >= 12.0 {
            let status_pos = pos2(layout.header_rect.left(), layout.header_rect.top() + pill_h * 0.5);
            panel_painter.circle_filled(pos2(status_pos.x + 4.0, status_pos.y), 3.5, COLOR_STEAM_BLUE);
            paint::line(
                &panel_painter,
                pos2(status_pos.x + 14.0, status_pos.y),
                Align2::LEFT_CENTER,
                i18n::t!("Running"),
                w::font_semibold((12.0_f32).min(pill_h * 0.72)),
                COLOR_STEAM_BLUE,
                (layout.header_rect.width() - 14.0).max(1.0),
            );
        }

        let title_y = layout.header_rect.top() + layout.header_rect.height() * 0.54;
        let title_size = (20.0_f32).min((layout.header_rect.height() * 0.30).max(10.0));
        paint::line(
            &panel_painter,
            pos2(layout.header_rect.left(), title_y),
            Align2::LEFT_CENTER,
            &spec.game_title,
            w::font_bold(title_size),
            COLOR_TEXT_PRIMARY,
            layout.header_rect.width().max(1.0),
        );

        let elapsed_y = layout.header_rect.bottom() - (layout.header_rect.height() * 0.14);
        let elapsed_size = (13.0_f32).min((layout.header_rect.height() * 0.20).max(9.0));
        paint::line(
            &panel_painter,
            pos2(layout.header_rect.left(), elapsed_y),
            Align2::LEFT_CENTER,
            &spec.session_elapsed,
            w::font(elapsed_size),
            COLOR_TEXT_SECONDARY,
            layout.header_rect.width().max(1.0),
        );
    }

    // 5. Primary "继续游戏" button (#1a9fff idle / crisp white on focus).
    if layout.resume_rect.is_positive() {
        let is_focused = spec.focused == OverlayFocusTarget::ResumeGame;
        let is_hovered = spec.hovered == Some(OverlayFocusTarget::ResumeGame);
        let (fill, fg) = if is_focused {
            (COLOR_FOCUS_WHITE, COLOR_TEXT_ON_FOCUS)
        } else if is_hovered {
            (w::mix(COLOR_STEAM_BLUE, COLOR_FOCUS_WHITE, 0.16), COLOR_FOCUS_WHITE)
        } else {
            (COLOR_STEAM_BLUE, COLOR_FOCUS_WHITE)
        };
        let corner = paint::radius(6.0);
        panel_painter.rect_filled(layout.resume_rect, corner, fill);
        if is_focused {
            panel_painter.rect_stroke(
                layout.resume_rect,
                corner,
                Stroke::new(2.0, COLOR_STEAM_BLUE),
                StrokeKind::Inside,
            );
        }
        let font_sz = (16.0_f32).min((layout.resume_rect.height() * 0.42).max(10.0));
        paint::line(
            &panel_painter,
            layout.resume_rect.center(),
            Align2::CENTER_CENTER,
            i18n::t!("Return to game"),
            w::font_bold(font_sz),
            fg,
            (layout.resume_rect.width() - 16.0).max(1.0),
        );
    }

    // Divider line between primary CTA and SteamOS menu list.
    panel_painter.line_segment(
        [
            pos2(layout.header_rect.left(), layout.divider_y),
            pos2(layout.header_rect.right(), layout.divider_y),
        ],
        Stroke::new(1.0, COLOR_BORDER_SUBTLE),
    );

    // 6. SteamOS in-game menu entries.
    for (item, rect) in &layout.item_rects {
        if !rect.is_positive() {
            continue;
        }
        let target = OverlayFocusTarget::MenuItem(*item);
        let is_focused = spec.focused == target;
        let is_hovered = spec.hovered == Some(target);
        let is_danger = item.is_danger();

        let (fill, fg, accent_bar) = match (is_danger, is_focused, is_hovered) {
            (true, true, _) => (COLOR_DANGER, COLOR_FOCUS_WHITE, Some(COLOR_FOCUS_WHITE)),
            (true, false, true) => (
                w::mix(COLOR_SURFACE_ELEVATED, COLOR_DANGER, 0.35),
                COLOR_FOCUS_WHITE,
                Some(COLOR_DANGER),
            ),
            (true, false, false) => (Color32::TRANSPARENT, COLOR_DANGER, None),
            (false, true, _) => (COLOR_FOCUS_WHITE, COLOR_TEXT_ON_FOCUS, Some(COLOR_STEAM_BLUE)),
            (false, false, true) => (COLOR_SURFACE_ELEVATED, COLOR_TEXT_PRIMARY, None),
            (false, false, false) => (Color32::TRANSPARENT, COLOR_TEXT_PRIMARY, None),
        };

        let corner = paint::radius(6.0);
        if fill != Color32::TRANSPARENT {
            panel_painter.rect_filled(*rect, corner, fill);
        }
        if is_focused {
            let border_col = if is_danger { COLOR_FOCUS_WHITE } else { COLOR_STEAM_BLUE };
            panel_painter.rect_stroke(
                *rect,
                corner,
                Stroke::new(1.5, border_col),
                StrokeKind::Inside,
            );
        }
        if let Some(bar_color) = accent_bar {
            let bar_rect = Rect::from_min_size(
                pos2(rect.left() + 3.0, rect.top() + rect.height() * 0.2),
                vec2(3.0, rect.height() * 0.6),
            );
            panel_painter.rect_filled(bar_rect, paint::radius(2.0), bar_color);
        }

        let font_sz = (15.0_f32).min((rect.height() * 0.42).max(10.0));
        let pad = (rect.height() * 0.25).min(rect.width() * 0.04);
        let glyph_w = (font_sz * 1.5).min(rect.width() * 0.2);
        let glyph_x = rect.left() + pad + glyph_w * 0.5;
        let label_x = rect.left() + pad * 2.0 + glyph_w;
        panel_painter.text(
            pos2(glyph_x, rect.center().y),
            Align2::CENTER_CENTER,
            item.icon_glyph(),
            w::font(font_sz),
            fg,
        );
        let label_band = Rect::from_min_max(
            pos2(label_x, rect.top()), pos2(rect.right() - pad, rect.bottom()),
        );
        super::steam_skin_views::fit_label(
            &panel_painter, label_band, Align2::LEFT_CENTER, item.localized_label(),
            if is_focused { w::font_bold(font_sz) } else { w::font_medium(font_sz) }, fg,
        );
    }

    layout
}

// ---------------------------------------------------------------------------
// 2. SteamOS Achievement Unlock & Screenshot Toasts
// ---------------------------------------------------------------------------

/// Nominal logical width of a SteamOS bottom-right toast card.
pub(crate) const TOAST_WIDTH: f32 = 340.0;
/// Nominal logical height of a SteamOS bottom-right toast card.
pub(crate) const TOAST_HEIGHT: f32 = 76.0;
/// Viewport safe margin for bottom-right toast placement.
pub(crate) const TOAST_MARGIN: f32 = 20.0;
/// SteamOS rare achievement threshold (`rare_percent <= 10.0%`).
pub(crate) const RARE_ACHIEVEMENT_THRESHOLD: f32 = 10.0;

/// Privacy redaction placeholders used when `hide_preview` is enabled on friend notifications.
#[cfg(test)]
pub(crate) const REDACTED_FRIEND_TITLE: &str = "Friend notification";
#[cfg(test)]
pub(crate) const REDACTED_FRIEND_BODY: &str = "Notification content hidden";

/// Toast notification variants matching SteamOS Game Mode.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SteamToastKind {
    AchievementUnlock {
        title: String,
        description: String,
        rare_percent: f32,
    },
    FriendStatus {
        display_name_redacted: String,
        status_text: String,
    },
    SystemFeedback {
        title: String,
        subtitle: String,
    },
}

/// Complete specification for a non-focus-stealing SteamOS toast.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SteamToastSpec {
    pub kind: SteamToastKind,
    /// Elapsed display time in milliseconds.
    pub elapsed_ms: u32,
    /// Total lifetime in milliseconds (e.g. `4000`).
    pub duration_ms: u32,
    /// When true, redacts sensitive friend notification preview text.
    pub hide_preview: bool,
}

impl SteamToastSpec {
    /// Returns true if this toast is an achievement unlock meeting the rare threshold (`<= 10.0%`).
    pub(crate) fn is_rare_achievement(&self) -> bool {
        match &self.kind {
            SteamToastKind::AchievementUnlock { rare_percent, .. } => {
                is_rare_achievement(*rare_percent)
            }
            SteamToastKind::FriendStatus { .. } | SteamToastKind::SystemFeedback { .. } => false,
        }
    }

    /// Resolve display `(header_tag, title, subtitle)` applying `hide_preview` privacy redaction.
    pub(crate) fn resolved_copy(&self) -> (&'static str, String, String) {
        match &self.kind {
            SteamToastKind::AchievementUnlock {
                title,
                description,
                rare_percent,
            } => {
                let tag = if is_rare_achievement(*rare_percent) {
                    i18n::t!("Rare achievement unlocked")
                } else {
                    i18n::t!("Achievement unlocked")
                };
                (tag, title.clone(), description.clone())
            }
            SteamToastKind::FriendStatus {
                display_name_redacted,
                status_text,
            } => {
                if self.hide_preview {
                    (
                        i18n::t!("Friends"),
                        i18n::t!("Friend notification").to_string(),
                        i18n::t!("Notification content hidden").to_string(),
                    )
                } else {
                    let name = if display_name_redacted.trim().is_empty() {
                        i18n::t!("Friend notification").to_string()
                    } else {
                        display_name_redacted.clone()
                    };
                    (i18n::t!("Friends"), name, status_text.clone())
                }
            }
            SteamToastKind::SystemFeedback { title, subtitle } => {
                let heading = if title.trim().is_empty() {
                    i18n::t!("Notifications").to_string()
                } else {
                    title.clone()
                };
                (i18n::t!("Notifications"), heading, subtitle.clone())
            }
        }
    }
}

/// Returns true iff `rare_percent` is finite and within `0.0..=10.0`.
pub(crate) fn is_rare_achievement(rare_percent: f32) -> bool {
    rare_percent.is_finite() && (0.0..=RARE_ACHIEVEMENT_THRESHOLD).contains(&rare_percent)
}

fn toast_fade_phases(duration_ms: u32) -> (u32, u32) {
    let max_phase = (duration_ms / 3).max(1);
    (250.min(max_phase), 400.min(max_phase))
}

/// Deterministic slide-in / hold / fade-out opacity curve in `0.0..=1.0`.
///
/// - `elapsed_ms == 0` or `elapsed_ms >= duration_ms` or `duration_ms == 0` -> `0.0`
/// - Fade-in: first `min(250, duration_ms / 3)` ms smoothly ramps `0.0 -> 1.0`
/// - Hold: steady `1.0`
/// - Fade-out: final `min(400, duration_ms / 3)` ms smoothly ramps `1.0 -> 0.0`
pub(crate) fn toast_opacity(elapsed_ms: u32, duration_ms: u32) -> f32 {
    if duration_ms == 0 || elapsed_ms == 0 || elapsed_ms >= duration_ms {
        return 0.0;
    }

    let (fade_in_ms, fade_out_ms) = toast_fade_phases(duration_ms);
    let fade_out_start = duration_ms.saturating_sub(fade_out_ms);

    if elapsed_ms < fade_in_ms {
        let t = (elapsed_ms as f32 / fade_in_ms as f32).clamp(0.0, 1.0);
        // Smooth ease-out cubic: monotonic 0 -> 1.
        1.0 - (1.0 - t).powi(3)
    } else if elapsed_ms <= fade_out_start {
        1.0
    } else {
        let remaining = duration_ms.saturating_sub(elapsed_ms);
        let t = (remaining as f32 / fade_out_ms as f32).clamp(0.0, 1.0);
        // Smooth ease-in cubic toward 0: monotonic 1 -> 0.
        t * t * (3.0 - 2.0 * t)
    }
}

/// All native and Steam cards schedule the same entry/exit samples. A fully
/// transparent first frame must still request the next frame.
pub(crate) fn toast_alpha_and_tick(ctx: &egui::Context, elapsed_ms: u32, duration_ms: u32) -> f32 {
    if elapsed_ms < duration_ms {
        let (fade_in, fade_out) = toast_fade_phases(duration_ms);
        let until_fade_out = duration_ms.saturating_sub(fade_out).saturating_sub(elapsed_ms);
        let next = if elapsed_ms < fade_in || until_fade_out == 0 { 16 } else { until_fade_out };
        ctx.request_repaint_after(std::time::Duration::from_millis(u64::from(next)));
    }
    toast_opacity(elapsed_ms, duration_ms)
}

/// Match Big Picture's merged preference, including in the renderer's independent context.
pub(crate) fn toast_reduced_motion(bp: &mut super::BigPicture, prefs: &crate::app::Prefs) -> bool {
    super::merged_decky_live_accessibility(prefs, bp.settings.ensure_accessibility_loaded()).0
}

/// Single setting-to-anchor conversion for achievements, ordinary cards and
/// the hardware HUD (including the independent game layer context).
pub(crate) fn policy_toast_anchor(corner: super::system::notif_rules::ToastCorner) -> Align2 {
    use super::system::notif_rules::ToastCorner::*;
    match corner {
        BottomRight => Align2::RIGHT_BOTTOM,
        TopRight => Align2::RIGHT_TOP,
        BottomLeft => Align2::LEFT_BOTTOM,
        TopLeft => Align2::LEFT_TOP,
    }
}

/// The legacy single-card layout.
pub(crate) fn compute_toast_rect(viewport: Rect) -> Rect {
    compute_toast_rect_in_corner(viewport, Align2::RIGHT_BOTTOM, 0.0)
}

/// Stack away from the selected edge. An extra card that cannot fit gets zero
/// height instead of being clamped back onto a previous card.
pub(crate) fn compute_toast_rect_in_corner(viewport: Rect, corner: Align2, stack_offset_y: f32) -> Rect {
    let vp = sanitize_viewport(viewport);
    let mut room = vp.shrink2(vec2(
        TOAST_MARGIN.min(vp.width() * 0.10),
        TOAST_MARGIN.min(vp.height() * 0.10),
    ));
    let full_height = room.height().max(0.0);
    let h = full_height.min(TOAST_HEIGHT);
    let dy = if stack_offset_y.is_finite() {
        stack_offset_y.clamp(0.0, full_height)
    } else {
        full_height
    };
    if corner.y() == egui::Align::Min {
        room.min.y = (room.min.y + dy).min(room.max.y);
    } else {
        room.max.y = (room.max.y - dy).max(room.min.y);
    }
    let size = vec2(room.width().clamp(0.0, TOAST_WIDTH), if room.height() >= h { h } else { 0.0 });
    corner.align_size_within_rect(size, room)
}

/// Resolve the toast border color (gold/blue rare glow for rare achievements `<= 10.0%`).
pub(crate) fn toast_border_color(spec: &SteamToastSpec) -> Color32 {
    match &spec.kind {
        SteamToastKind::AchievementUnlock { rare_percent, .. } => {
            if is_rare_achievement(*rare_percent) {
                COLOR_RARE_GOLD
            } else {
                COLOR_BORDER_SUBTLE
            }
        }
        SteamToastKind::FriendStatus { .. } | SteamToastKind::SystemFeedback { .. } => {
            COLOR_BORDER_SUBTLE
        }
    }
}

/// Paint a non-focus-stealing SteamOS bottom-right toast card onto `painter`.
/// Returns the painted rect (or `None` when fully transparent / expired).
pub(crate) fn paint_steam_toast(
    painter: &Painter,
    viewport: Rect,
    spec: &SteamToastSpec,
) -> Option<Rect> {
    paint_steam_toast_in_corner(painter, viewport, spec, Align2::RIGHT_BOTTOM, false)
}

pub(crate) fn paint_steam_toast_in_corner(
    painter: &Painter,
    viewport: Rect,
    spec: &SteamToastSpec,
    corner: Align2,
    reduced_motion: bool,
) -> Option<Rect> {
    let card = if corner == Align2::RIGHT_BOTTOM {
        compute_toast_rect(viewport)
    } else {
        compute_toast_rect_in_corner(viewport, corner, 0.0)
    };
    paint_steam_toast_at(painter, viewport, spec, corner, reduced_motion, card)
}

/// CSS cubic-bezier(0, .73, .48, 1): the input is time (x), not the curve parameter.
pub(super) fn steam_popup_curve(time: f64) -> f32 {
    if time <= 0.0 { return 0.0; }
    if time >= 1.0 { return 1.0; }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..18 {
        let u = (lo + hi) * 0.5;
        let x = u * u * (1.44 - 0.44 * u);
        if x < time { lo = u; } else { hi = u; }
    }
    let u = (lo + hi) * 0.5;
    let v = 1.0 - u;
    (3.0 * v * u * (v * 0.73 + u) + u * u * u) as f32
}

/// MT03 GamepadToastPopup: slide in on X, hold, then fade out in place.
pub(crate) struct SteamToastPose { pub dx: f32, pub alpha: f32, next_ms: u32 }

impl SteamToastPose {
    /// Signed outer edge of the entry-animation sweep.
    pub(crate) fn entry_dx(corner: Align2, reduced: bool) -> f32 {
        if reduced { 0.0 } else if corner.x() == egui::Align::Min { -300.0 } else { 300.0 }
    }

    pub(super) fn sample(elapsed: u32, duration: u32, corner: Align2, reduced: bool) -> Option<Self> {
        let remaining = duration.checked_sub(elapsed).filter(|&ms| ms > 0)?;
        let phase = 300.min(duration / 2);
        let exit = duration - phase;
        let (dx, alpha, next_ms) = if reduced || phase == 0 {
            (0.0, 1.0, remaining)
        } else if elapsed < phase {
            let t = steam_popup_curve(f64::from(elapsed) / f64::from(phase));
            (Self::entry_dx(corner,reduced) * (1.0 - t), 1.0, 16.min(phase - elapsed))
        } else if elapsed < exit {
            (0.0, 1.0, exit - elapsed)
        } else {
            (0.0, 1.0 - steam_popup_curve(f64::from(elapsed - exit) / f64::from(phase)), 16.min(remaining))
        };
        Some(Self { dx, alpha, next_ms })
    }

    pub(crate) fn for_frame(ctx: &egui::Context, elapsed: u32, duration: u32, corner: Align2, reduced: bool) -> Option<Self> {
        let pose = Self::sample(elapsed, duration, corner, reduced)?;
        ctx.request_repaint_after(std::time::Duration::from_millis(u64::from(pose.next_ms)));
        Some(pose)
    }
}

// ROOT's ordinary stack used the corner offset but did not bound the combined
// height of its wrapped cards. Leave the established routes and fitting stacks
// alone; only a stack that cannot fit uses this measured, paint-only fallback.
struct LauncherToastCopy {
    title: String,
    body: String,
    elapsed: u32,
}

struct LauncherToastCard {
    title: std::sync::Arc<egui::Galley>,
    body: Option<std::sync::Arc<egui::Galley>>,
    elapsed: u32,
    height: f32,
}

struct LauncherToastStack {
    viewport: Rect,
    width: f32,
    scale: f32,
    text: f32,
    corner: Align2,
}

impl LauncherToastStack {
    fn x(&self) -> f32 {
        if self.corner.x() == egui::Align::Min {
            self.viewport.left() + 20.0 * self.scale
        } else {
            self.viewport.right() - 20.0 * self.scale - self.width
        }
    }

    fn legacy_rect(&self, height: f32, bottom_inset: f32) -> Rect {
        let y = if self.corner.y() == egui::Align::Min {
            self.viewport.top() + 48.0 * self.scale
        } else {
            self.viewport.bottom() - (48.0 * self.scale).max(bottom_inset) - height
        };
        Rect::from_min_size(pos2(self.x(), y), vec2(self.width, height))
    }

    fn entry_sweep(&self, mut band: Rect) -> Rect {
        if self.corner.x() == egui::Align::Min { band.min.x = self.viewport.left(); }
        else { band.max.x = self.viewport.right(); }
        band
    }

    fn left_drawer_blocks_overflow(&self, ctx: &egui::Context, band: Rect) -> bool {
        band.is_positive() && crate::shell::painted_left_drawer_rect(ctx).is_some_and(|drawer| {
            drawer.expand(8.0 * self.scale).intersects(self.entry_sweep(band))
        })
    }

    fn band(&self, header: Rect, footer: Rect, bottom_inset: f32,
        focus: Option<Rect>, hud: Option<Rect>) -> Rect
    {
        let preferred = self.legacy_rect(0.0, bottom_inset);
        let top = (self.viewport.top() + 48.0 * self.scale).max(header.bottom() + 6.0 * self.scale);
        let bottom = (self.viewport.bottom() - (48.0 * self.scale).max(bottom_inset))
            .min(footer.top() - 8.0).max(top);
        let band = Rect::from_min_max(pos2(preferred.left(), top), pos2(preferred.right(), bottom));
        // Reserve the entry sweep as well as the final column. Subtract the
        // real same-pass hardware HUD and the focused target together; choosing
        // a clear band for one in isolation can still obscure the other.
        let sweep = self.entry_sweep(band);
        let mut bands = vec![(top, bottom)];
        for region in [focus, hud].into_iter().flatten()
            .filter(|r| r.is_finite() && r.is_positive())
            .map(|r| r.expand(8.0 * self.scale)).filter(|r| r.intersects(sweep))
        {
            let mut clear = Vec::with_capacity(bands.len() + 1);
            for (lo, hi) in bands {
                if region.bottom() <= lo || region.top() >= hi {
                    clear.push((lo, hi));
                } else {
                    if lo < region.top() { clear.push((lo, region.top().min(hi))); }
                    if region.bottom() < hi { clear.push((region.bottom().max(lo), hi)); }
                }
            }
            bands = clear;
        }
        // A temporary displacement never changes the saved corner. Prefer
        // the most room for a newest-first burst; ties stay near that edge.
        let (lo, hi) = bands.into_iter().max_by(|a,b| {
            (a.1-a.0).total_cmp(&(b.1-b.0)).then_with(|| {
                if self.corner.y() == egui::Align::Min { b.0.total_cmp(&a.0) }
                else { a.1.total_cmp(&b.1) }
            })
        }).unwrap_or((top, top));
        Rect::from_min_max(pos2(band.left(), lo), pos2(band.right(), hi))
    }

    fn library_band(&self, ctx: &egui::Context, band: Rect, cards: &[LauncherToastCard], reduced: bool) -> Rect {
        let shoulders = crate::shell::painted_library_shoulders(ctx);
        if shoulders.iter().all(Option::is_none) { return band; }
        let gap = 8.0 * self.scale;
        let height = cards.iter().map(|c| c.height).sum::<f32>() + gap * cards.len().saturating_sub(1) as f32;
        crate::shell::clear_library_toast_column(band, self.corner, SteamToastPose::entry_dx(self.corner, reduced),
            gap, height, shoulders.into_iter().flatten())
    }

    fn card(&self, ctx: &egui::Context, notice: &LauncherToastCopy, title_rows: usize, body_rows: usize) -> LauncherToastCard {
        let width = (self.width - (22.0 * self.scale).round() - (16.0 * self.scale).round() - 4.0).max(1.0);
        let measure = |copy: &str, font, rows| {
            let mut job = egui::text::LayoutJob::simple(copy.to_owned(), font, Color32::PLACEHOLDER, width);
            job.wrap.max_rows = rows;
            job.wrap.break_anywhere = rows == 1;
            ctx.fonts_mut(|fonts| {
                let galley = fonts.layout_job(job.clone());
                if !job.wrap.break_anywhere && galley.rect.union(galley.mesh_bounds).width() > width {
                    // Long unbroken titles may require character wrapping
                    // even when ordinary words fit the two-line budget.
                    job.wrap.break_anywhere = true;
                    fonts.layout_job(job)
                } else { galley }
            })
        };
        let title = measure(&notice.title, w::font_semibold(15.5 * self.scale * self.text), title_rows);
        let body = (body_rows != 0 && !notice.body.is_empty())
            .then(|| measure(&notice.body, w::font(14.0 * self.scale * self.text), body_rows));
        let height = 2.0 * (12.0 * self.scale).round() + 4.0 + title.size().y
            + body.as_ref().map_or(0.0, |g| g.size().y + 4.0);
        LauncherToastCard { title, body, elapsed: notice.elapsed, height }
    }

    fn bounded(&self, ctx: &egui::Context, notices: &[LauncherToastCopy], band: Rect) -> Vec<LauncherToastCard> {
        let mut remaining = band.height();
        let mut selected = Vec::new();
        // Keep a newest-first prefix. Never leapfrog a live newer card or
        // create a new timer for one that did not fit this pass.
        for notice in notices {
            let card = [(2, 2), (2, 1), (1, 1), (1, 0)].into_iter()
                .map(|(title, body)| self.card(ctx, notice, title, body))
                .find(|card| card.height <= remaining);
            let Some(card) = card else { break };
            remaining -= card.height + 8.0 * self.scale;
            selected.push(card);
        }
        selected
    }

    fn complete_or_bounded(&self, ctx: &egui::Context, notices: &[LauncherToastCopy],
        originals: Vec<LauncherToastCard>, band: Rect) -> Vec<LauncherToastCard>
    {
        let complete = originals.iter().all(|card| !card.title.elided
            && card.body.as_ref().is_none_or(|body| !body.elided));
        let used = originals.iter().map(|card| card.height).sum::<f32>()
            + 8.0 * self.scale * originals.len().saturating_sub(1) as f32;
        if complete && used <= band.height() { originals }
        else { self.bounded(ctx, notices, band) }
    }

    #[cfg(test)]
    fn paint(&self, ctx: &egui::Context, cards: Vec<LauncherToastCard>, band: Rect, reduced: bool) {
        self.paint_with_overflow(ctx, cards, band, reduced, 0);
    }

    fn paint_with_overflow(&self, ctx: &egui::Context, cards: Vec<LauncherToastCard>, band: Rect,
        reduced: bool, live_count: usize,
    ) {
        let gap = 8.0 * self.scale;
        let height = cards.iter().map(|card| card.height).sum::<f32>()
            + gap * cards.len().saturating_sub(1) as f32;
        let mut y = if self.corner.y() == egui::Align::Min { band.top() } else { band.bottom() - height };
        let clip = Rect::from_min_max(pos2(self.viewport.left(), band.top()), pos2(self.viewport.right(), band.bottom()))
            .intersect(self.viewport);
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground,
            egui::Id::unique(("w47-bounded-launcher-toasts", ctx.viewport_id())))).with_clip_rect(clip);
        let mut drawn = 0usize;
        let mut painted = Rect::NOTHING;
        for card in cards {
            let Some(pose) = SteamToastPose::for_frame(ctx, card.elapsed, crate::app::Toast::DURATION_MS,
                self.corner, reduced) else { break };
            let rect = Rect::from_min_size(pos2(band.left() + pose.dx, y), vec2(band.width(), card.height));
            let p = painter.with_clip_rect(clip.intersect(rect));
            let alpha = pose.alpha;
            if alpha > 0.0 && rect.intersect(clip).is_positive() {
                drawn += 1;
                painted = painted.union(rect.translate(vec2(-pose.dx, 0.0)));
            }
            let radius = paint::radius(4.0 * self.scale);
            painter.add(Shadow { offset: [0, (8.0 * self.scale).round() as i8],
                blur: (24.0 * self.scale).round() as u8, spread: 0,
                color: Color32::from_black_alpha((120.0 * alpha) as u8) }.as_shape(rect, radius));
            p.rect_filled(rect, radius, COLOR_PANEL_BG.gamma_multiply(alpha));
            p.rect_stroke(rect, radius, Stroke::new(self.scale.clamp(1.0, 2.0),
                SpPalette::GREYNEUTRAL_8.gamma_multiply(alpha)), StrokeKind::Inside);
            let bar_pos = pos2(rect.left() + 9.0 * self.scale, rect.top() + 10.0 * self.scale);
            p.rect_filled(Rect::from_min_size(bar_pos,
                vec2(3.0 * self.scale, (rect.height() - 20.0 * self.scale).max(0.0))),
                paint::radius(2.0 * self.scale), COLOR_STEAM_BLUE.gamma_multiply(alpha));
            let text_at = pos2(rect.left() + (22.0 * self.scale).round() + 2.0,
                rect.top() + (12.0 * self.scale).round() + 2.0);
            let body_at = text_at + vec2(0.0, card.title.size().y + 4.0);
            p.galley(text_at, card.title, SpPalette::HIGH_EMPHASIS.gamma_multiply(alpha));
            if let Some(body) = card.body {
                p.galley(body_at, body, SpPalette::GREYNEUTRAL_12.gamma_multiply(alpha));
            }
            y += card.height + gap;
        }
        crate::shell::paint_toast_overflow_count(&painter, live_count.saturating_sub(drawn),
            band, painted, self.corner, gap, 14.0 * self.scale * self.text,
            COLOR_PANEL_BG, SpPalette::HIGH_EMPHASIS, &[]);
    }
}

#[test]
fn m29l_left_drawer_exit_strip_routes_only_conflicting_overflow_to_shell() {
    for (width, corner, conflict) in [
        (1280.0, Align2::LEFT_TOP, true),
        (1280.0, Align2::RIGHT_BOTTOM, false),
        (360.0, Align2::RIGHT_BOTTOM, true),
    ] {
        let ctx = egui::Context::default();
        let viewport = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 540.0));
        let header = Rect::from_min_max(viewport.min, pos2(width, 48.0));
        let footer = Rect::from_min_max(pos2(0.0, 492.0), viewport.max);
        let stack = LauncherToastStack { viewport, width: 320.0, scale: 1.0, text: 1.0, corner };
        let band = stack.band(header, footer, 48.0, None, None);
        let closing = Rect::from_min_max(pos2(0.0, 48.0), pos2(120.0, 492.0));
        for (time, draw) in [(0.1, true), (0.2, false)] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport),
                time: Some(time),
                ..Default::default()
            }, |ui| {
                if draw { crate::shell::reserve_left_drawer_rect(ui.ctx(), closing); }
                assert_eq!(stack.left_drawer_blocks_overflow(ui.ctx(), band), draw && conflict);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }
}

fn request_launcher_toast_expiry(ctx: &egui::Context, toasts: &[crate::app::Toast], now: f64) {
    if let Some(until) = toasts.iter().map(|toast| toast.until)
        .filter(|until| until.is_finite() && *until > now).min_by(f64::total_cmp)
    {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((until - now).clamp(0.016, 60.0)));
    }
}

/// Return true only after handling overflow, or while the real modal owner
/// covers the stack. The standard shell still owns all other presentation.
pub(crate) fn handle_launcher_toast_overflow(
    app: &mut crate::app::SteamApp, ctx: &egui::Context, bottom_inset: f32, scale: f32,
) -> bool {
    use super::focus_arbitrator::ForegroundLayer;
    let now = ctx.input(|i| i.time);
    if app.toasts.is_empty() || ctx.viewport_id() != egui::ViewportId::ROOT { return false; }
    let bp = &app.bigpicture;
    let layer = bp.focus_arbitrator.active_layer();
    if layer == ForegroundLayer::ModalDialog {
        crate::shell::coalesce_feedback(&mut app.toasts, now);
        request_launcher_toast_expiry(ctx, &app.toasts, now);
        return true;
    }
    if layer != ForegroundLayer::LauncherBase || bp.in_game() || bp.osk_open()
        || crate::shell::toast_top_inset(ctx).is_some() || crate::shell::painted_keyboard_rect(ctx).is_some()
        // A B-close can restore the launcher focus layer before the drawer's
        // final visible animation strip is gone. Let shell own that exact slot.
        || crate::shell::painted_qam_panel_rect(ctx).is_some()
        || crate::shell::painted_controller_notice_row(ctx).is_some()
        || crate::shell::painted_controller_view_tabs(ctx).is_some()
        || crate::shell::painted_controller_view_empty(ctx).iter().any(Option::is_some)
    {
        return false;
    }
    let Some(header) = super::steam_ui::chrome::launcher_toast_header(ctx) else { return false };
    let Some(footer) = crate::shell::steam_footer_safe_rect(ctx) else { return false };
    let viewport = ctx.content_rect();
    if !(viewport.is_finite() && viewport.is_positive() && scale.is_finite() && bottom_inset.is_finite()) {
        return false;
    }
    let scale = scale.clamp(1.0, 2.2);
    let width = (320.0 * scale + (22.0 * scale).round() + (16.0 * scale).round() + 4.0)
        .min((viewport.width() - 40.0 * scale).max(0.0));
    let stack = LauncherToastStack {
        viewport, width, scale, text: crate::shell::steam_notice_text_factor(ctx),
        corner: policy_toast_anchor(super::system::notif_rules::live_policy().corner),
    };
    let focus = bp.focus.focused().map(|(rect, _)| rect);
    // The HUD has already painted in this ROOT pass. A stale timer or merely
    // requested hardware level is not an exclusion, only the actual slot.
    let hud = crate::shell::level_hud_exclusion(ctx);
    crate::shell::coalesce_feedback(&mut app.toasts, now);
    let copies = |app: &crate::app::SteamApp, count| {
        crate::shell::select_visible_toasts(&app.toasts, now, count, true).into_iter().filter_map(|toast| {
            let elapsed = crate::shell::steam_notice_elapsed_ms(toast, now)?;
            let (title, body) = toast.display_parts(app.prefs.hide_chat_previews);
            Some(LauncherToastCopy { title, body, elapsed })
        }).collect::<Vec<_>>()
    };
    let notices = copies(app, 4);
    if notices.is_empty() { return false; }
    let band = stack.band(header, footer, bottom_inset, focus, hud);
    let originals: Vec<_> = notices.iter().map(|notice| stack.card(ctx, notice, 8, 8)).collect();
    let complete = originals.iter().all(|card| !card.title.elided
        && card.body.as_ref().is_none_or(|body| !body.elided));
    let legacy_height = originals.iter().map(|card| card.height + 8.0 * scale + 4.0).sum();
    // Keep ordinary fitting shell rendering. With a live HUD use the actual
    // measured band this frame, not a cached Area size or shortened clip.
    if hud.is_none() && complete && band.contains_rect(stack.legacy_rect(legacy_height, bottom_inset)) {
        return false;
    }
    // Back may restore LauncherBase before the last painted left strip
    // retires. Only a conflicting overflow band must use the shell solver.
    if stack.left_drawer_blocks_overflow(ctx, band) { return false; }
    request_launcher_toast_expiry(ctx, &app.toasts, now);
    if band.is_positive() && width >= 80.0 * scale {
        let reduced = toast_reduced_motion(&mut app.bigpicture, &app.prefs);
        let band = stack.library_band(ctx, band, &originals, reduced);
        let mut cards = stack.complete_or_bounded(ctx, &notices, originals, band);
        if cards.len() < notices.len() {
            // When less room is actually available, select/measure for the
            // smaller budget rather than clipping the reserved sources out
            // of a preselected four-card stack.
            for count in (1..notices.len()).rev() {
                let fewer = copies(app, count);
                let originals = fewer.iter().map(|notice| stack.card(ctx, notice, 8, 8)).collect();
                let fitted = stack.complete_or_bounded(ctx, &fewer, originals, band);
                if fitted.len() == fewer.len() {
                    cards = fitted;
                    break;
                }
            }
        }
        stack.paint_with_overflow(ctx, cards, band, reduced, crate::shell::live_toast_count(&app.toasts, now));
    }
    true
}


/// Paint a pre-laid-out card, clipping animation to the space owned by this stack.
pub(crate) fn paint_steam_toast_at(
    painter: &Painter,
    viewport: Rect,
    spec: &SteamToastSpec,
    corner: Align2,
    reduced_motion: bool,
    base_rect: Rect,
) -> Option<Rect> {
    let viewport = sanitize_viewport(viewport);
    if !viewport.is_positive() || !base_rect.is_positive() || spec.elapsed_ms >= spec.duration_ms {
        return None;
    }
    let pose = SteamToastPose::for_frame(painter.ctx(), spec.elapsed_ms, spec.duration_ms, corner, reduced_motion)?;
    let alpha = pose.alpha;
    let rect = base_rect.translate(vec2(pose.dx, 0.0));
    let clip = viewport.intersect(painter.clip_rect());
    let visible = rect.intersect(clip);
    if !visible.is_positive() { return None; }

    let vp_painter = painter.with_clip_rect(clip);
    let corner = paint::radius(8.0);
    let is_rare = spec.is_rare_achievement();
    let border_col = toast_border_color(spec);

    // Drop shadow / rare achievement outer glow.
    let glow_color = if is_rare {
        w::mix(COLOR_RARE_GOLD, COLOR_STEAM_BLUE, 0.35).gamma_multiply(0.55 * alpha)
    } else {
        Color32::from_black_alpha((160.0 * alpha) as u8)
    };
    let shadow = Shadow {
        offset: [0, 4],
        blur: if is_rare { 22 } else { 16 },
        spread: if is_rare { 2 } else { 0 },
        color: glow_color,
    };
    vp_painter.add(shadow.as_shape(rect, corner));

    // Card background (#1b2838).
    let bg = COLOR_PANEL_BG.gamma_multiply(alpha);
    vp_painter.rect_filled(rect, corner, bg);

    // Rare achievement subtle gold-to-blue top accent bar.
    if is_rare {
        let strip = Rect::from_min_size(rect.min, vec2(rect.width(), 3.0_f32.min(rect.height())));
        w::gradient(
            &vp_painter.with_clip_rect(strip),
            strip,
            COLOR_RARE_GOLD.gamma_multiply(alpha),
            COLOR_STEAM_BLUE.gamma_multiply(alpha),
            true,
        );
    }

    // Card border stroke.
    let stroke_w = if is_rare { 2.0 } else { 1.0 };
    vp_painter.rect_stroke(
        rect,
        corner,
        Stroke::new(stroke_w, border_col.gamma_multiply(alpha)),
        StrokeKind::Inside,
    );

    let card_painter = vp_painter.with_clip_rect(rect.intersect(vp_painter.clip_rect()));

    // Left badge icon box.
    let icon_pad = (12.0_f32).min(rect.height() * 0.16);
    let icon_side = (rect.height() - 2.0 * icon_pad).clamp(0.0, 48.0).min(rect.width() * 0.25);
    let icon_rect = Rect::from_min_size(
        pos2(rect.left() + icon_pad, rect.center().y - icon_side * 0.5),
        vec2(icon_side, icon_side),
    );

    let (glyph, badge_bg, badge_fg) = match &spec.kind {
        SteamToastKind::AchievementUnlock { rare_percent, .. } => {
            if is_rare_achievement(*rare_percent) {
                (icons::TROPHY, w::mix(COLOR_RARE_GOLD, COLOR_PANEL_BG, 0.72), COLOR_RARE_GOLD)
            } else {
                (icons::TROPHY, COLOR_SURFACE_ELEVATED, COLOR_STEAM_BLUE)
            }
        }
        SteamToastKind::FriendStatus { .. } => (icons::USER, COLOR_SURFACE_ELEVATED, COLOR_STEAM_BLUE),
        SteamToastKind::SystemFeedback { .. } => {
            (icons::BELL, COLOR_SURFACE_ELEVATED, COLOR_STEAM_BLUE)
        }
    };

    if icon_rect.is_positive() {
        card_painter.rect_filled(icon_rect, paint::radius(6.0), badge_bg.gamma_multiply(alpha));
        card_painter.text(
            icon_rect.center(),
            Align2::CENTER_CENTER,
            glyph,
            w::font_bold((22.0_f32).min(icon_side * 0.6).max(10.0)),
            badge_fg.gamma_multiply(alpha),
        );
    }

    // Text column.
    let text_left = icon_rect.right() + (12.0_f32).min(rect.width() * 0.04);
    let text_w = (rect.right() - text_left - icon_pad).max(1.0);
    let (tag, title, subtitle) = spec.resolved_copy();

    let tag_color = if is_rare {
        COLOR_RARE_GOLD
    } else {
        COLOR_STEAM_BLUE
    };

    let h = rect.height();
    paint::line(
        &card_painter,
        pos2(text_left, rect.top() + h * 0.22),
        Align2::LEFT_CENTER,
        tag,
        w::font_semibold((11.0_f32).min(h * 0.18).max(8.0)),
        tag_color.gamma_multiply(alpha),
        text_w,
    );
    paint::line(
        &card_painter,
        pos2(text_left, rect.top() + h * 0.50),
        Align2::LEFT_CENTER,
        &title,
        w::font_bold((15.0_f32).min(h * 0.24).max(9.0)),
        COLOR_TEXT_PRIMARY.gamma_multiply(alpha),
        text_w,
    );
    paint::line(
        &card_painter,
        pos2(text_left, rect.top() + h * 0.78),
        Align2::LEFT_CENTER,
        &subtitle,
        w::font((12.0_f32).min(h * 0.19).max(8.0)),
        COLOR_TEXT_SECONDARY.gamma_multiply(alpha),
        text_w,
    );

    Some(visible)
}

// ---------------------------------------------------------------------------
// 3. Hold-Guide Shortcut Chord Cheat-Sheet Overlay
// ---------------------------------------------------------------------------

/// Screenshot disclosure on a covered cheat sheet. Neither variant admits a
/// capture; only ROOT's normal input and capture route can do that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuideScreenshotHint {
    Unavailable,
    #[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
    ReturnToGame,
}

const SCREENSHOT_CHORD_INDEX: usize = 2;

/// A single SteamOS Guide-chord shortcut entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChordEntry {
    pub key_glyph: &'static str,
    pub round_glyph: bool,
    pub action_label: &'static str,
}

/// Resolve hold-Guide shortcut chord entries adapted to `family`
/// (including `Guide + Select` -> `Save 30s clip` and face/shoulder glyph parity).
pub(crate) fn guide_chords_for_family(family: paint::GlyphFamily) -> [ChordEntry; 8] {
    let (confirm_glyph, confirm_round) = family.face_glyph(paint::FaceAction::Confirm);
    let (search_glyph, search_round) = family.face_glyph(paint::FaceAction::Search);
    let (lb, rb) = family.shoulder_glyphs();
    let hold_back = match family {
        paint::GlyphFamily::Nintendo => "Hold A",
        paint::GlyphFamily::PlayStation => "Hold ○",
        paint::GlyphFamily::Keyboard => "Hold Esc",
        paint::GlyphFamily::Xbox | paint::GlyphFamily::SteamDeck => "Hold B",
    };
    [
        ChordEntry {
            key_glyph: confirm_glyph,
            round_glyph: confirm_round,
            action_label: "Quick Access",
        },
        ChordEntry {
            key_glyph: search_glyph,
            round_glyph: search_round,
            action_label: "On-screen keyboard",
        },
        ChordEntry {
            key_glyph: rb,
            round_glyph: false,
            action_label: "Screenshot",
        },
        ChordEntry {
            key_glyph: family.select_glyph(),
            round_glyph: false,
            action_label: "Save 30s clip",
        },
        ChordEntry {
            key_glyph: lb,
            round_glyph: false,
            action_label: "Toggle magnifier",
        },
        ChordEntry {
            key_glyph: "D-pad",
            round_glyph: false,
            action_label: "Brightness / Quick navigation",
        },
        ChordEntry {
            key_glyph: family.start_glyph(),
            round_glyph: false,
            action_label: "Open in-game menu",
        },
        ChordEntry {
            key_glyph: hold_back,
            round_glyph: false,
            action_label: "Force quit current game",
        },
    ]
}

/// Hardware glyphs are stable; only descriptive keys have catalog entries.
fn localized_chord_key_for_lang(key_glyph: &'static str, lang: i18n::Lang) -> &'static str {
    use crate::bigpicture::system::accessibility::label_for;
    match key_glyph {
        "D-pad" => label_for!(lang, t!("D-pad")),
        "Hold B" => label_for!(lang, t!("Hold B")),
        "Hold A" => label_for!(lang, t!("Hold A")),
        "Hold ○" => label_for!(lang, t!("Hold ○")),
        "Hold ×" => match lang {
            i18n::Lang::SimplifiedChinese => "长按 ×",
            i18n::Lang::French => "Maintenir ×",
            i18n::Lang::Spanish => "Mantener ×",
            i18n::Lang::Russian => "Удерживать ×",
            i18n::Lang::English => "Hold ×",
        },
        "Hold Esc" => label_for!(lang, t!("Hold Esc")),
        "Select" => label_for!(lang, t!("Select|chord_key")),
        "View" => label_for!(lang, t!("View|chord_key")),
        "Share" => label_for!(lang, t!("Share|chord_key")),
        "Start" => label_for!(lang, t!("Start")),
        "Menu" => label_for!(lang, t!("Menu|chord_key")),
        "Options" => label_for!(lang, t!("Options|chord_key")),
        other => other,
    }
}

// Keep the original explicit EN/ZH fixture API independent of the process locale.
#[cfg(test)]
fn localized_chord_key(key_glyph: &'static str, zh_cn: bool) -> &'static str {
    let lang = if zh_cn { i18n::Lang::SimplifiedChinese } else { i18n::Lang::English };
    localized_chord_key_for_lang(key_glyph, lang)
}

fn localized_chord_copy(entry: &ChordEntry) -> (&'static str, &'static str) {
    let key = localized_chord_key_for_lang(entry.key_glyph, i18n::language());
    let action = match entry.action_label {
        "Quick Access" => i18n::t!("Quick Access"),
        "On-screen keyboard" => i18n::t!("On-screen keyboard"),
        "Screenshot" => i18n::t!("Screenshot"),
        "Save 30s clip" => i18n::t!("Save 30s clip"),
        "Toggle magnifier" => i18n::t!("Toggle magnifier"),
        "Brightness / Quick navigation" => i18n::t!("Brightness / Quick navigation"),
        "Brightness" => i18n::t!("Brightness"),
        "Open in-game menu" => i18n::t!("Open in-game menu"),
        "Force quit current game" => i18n::t!("Force quit current game"),
        other => other,
    };
    (key, action)
}

/// Positioned cell inside the chord cheat-sheet modal grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ChordCellLayout {
    pub entry: ChordEntry,
    pub rect: Rect,
}

/// Complete computed layout for the centered hold-Guide chord cheat-sheet overlay.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChordSheetLayout {
    pub scrim_rect: Rect,
    pub modal_rect: Rect,
    pub header_rect: Rect,
    pub cells: Vec<ChordCellLayout>,
    pub footer_rect: Rect,
    #[cfg(test)]
    pub columns: usize,
}

/// Compute centered, clamped, non-overlapping modal grid geometry for the chord cheat-sheet.
fn compute_chord_sheet_layout_with_entries(
    viewport: Rect,
    entries: &[ChordEntry],
) -> ChordSheetLayout {
    let viewport = sanitize_viewport(viewport);
    let vp_w = viewport.width().max(0.0);
    let vp_h = viewport.height().max(0.0);

    let outer_margin_x = (32.0_f32).min(vp_w * 0.08);
    let outer_margin_y = (28.0_f32).min(vp_h * 0.08);

    let max_modal_w = (vp_w - 2.0 * outer_margin_x).max(0.0);
    let max_modal_h = (vp_h - 2.0 * outer_margin_y).max(0.0);

    // 2 columns on standard Deck / 1080p viewports; collapse to 1 column on narrow viewports.
    let columns: usize = if max_modal_w >= 540.0 { 2 } else { 1 };
    let rows: usize = entries.len().div_ceil(columns);

    let desired_w: f32 = if columns == 2 { 760.0 } else { 420.0 };
    let desired_h: f32 = if columns == 2 { 410.0 } else { 480.0 };

    let modal_w = desired_w.min(max_modal_w);
    let modal_h = desired_h.min(max_modal_h);
    let modal_rect = Rect::from_center_size(viewport.center(), vec2(modal_w, modal_h));

    let pad_x = (24.0_f32).min(modal_w * 0.08);
    let pad_y = (20.0_f32).min(modal_h * 0.08);
    let inner_w = (modal_w - 2.0 * pad_x).max(0.0);
    let inner_h = (modal_h - 2.0 * pad_y).max(0.0);
    let inner_left = modal_rect.left() + pad_x;
    let inner_top = modal_rect.top() + pad_y;

    // Proportional vertical allocation guarantees zero overlap even on tiny viewports.
    let header_h = (52.0_f32).min(inner_h * 0.22);
    let footer_h = (28.0_f32).min(inner_h * 0.14);
    let gap_header = (12.0_f32).min(inner_h * 0.04);
    let gap_footer = (12.0_f32).min(inner_h * 0.04);

    let header_rect = Rect::from_min_size(pos2(inner_left, inner_top), vec2(inner_w, header_h));
    let footer_top = (modal_rect.bottom() - pad_y - footer_h).max(header_rect.bottom());
    let footer_rect = Rect::from_min_size(pos2(inner_left, footer_top), vec2(inner_w, footer_h));

    let grid_top = (header_rect.bottom() + gap_header).min(footer_rect.top());
    let grid_bottom = (footer_rect.top() - gap_footer).max(grid_top);
    let grid_h = (grid_bottom - grid_top).max(0.0);

    let col_gap = if columns > 1 { (14.0_f32).min(inner_w * 0.04) } else { 0.0 };
    let row_gap = if rows > 1 {
        (10.0_f32).min(grid_h / (rows as f32 * 4.0))
    } else {
        0.0
    };

    let cell_w = if columns > 0 {
        ((inner_w - col_gap * (columns.saturating_sub(1)) as f32) / columns as f32).max(0.0)
    } else {
        0.0
    };
    let cell_h = if rows > 0 {
        ((grid_h - row_gap * (rows.saturating_sub(1)) as f32) / rows as f32).max(0.0)
    } else {
        0.0
    };

    let mut cells = Vec::with_capacity(entries.len());
    for (idx, entry) in entries.iter().copied().enumerate() {
        let col = idx % columns;
        let row = idx / columns;
        let x = inner_left + col as f32 * (cell_w + col_gap);
        let y = grid_top + row as f32 * (cell_h + row_gap);
        let rect = Rect::from_min_size(pos2(x, y), vec2(cell_w, cell_h));
        cells.push(ChordCellLayout { entry, rect });
    }

    ChordSheetLayout {
        scrim_rect: viewport,
        modal_rect,
        header_rect,
        cells,
        footer_rect,
        #[cfg(test)]
        columns,
    }
}

fn chord_needs_caption_row(
    width: f32, height: f32, chord_width: f32, chord_height: f32, label_width: f32, em: f32,
) -> bool {
    chord_width + label_width > width && height >= chord_height + em * 1.25
}

/// Paint a crisp SteamOS button glyph pill or circle centered vertically at `(left_x, center_y)`.
/// Returns the painted glyph rect.
fn paint_chord_glyph(
    painter: &Painter,
    left_x: f32,
    center_y: f32,
    label: &str,
    round: bool,
    height: f32,
    alpha: f32,
    accent: bool,
) -> Rect {
    let h = height.max(12.0);
    let font = w::font_bold((h * 0.48).clamp(8.0, 15.0));
    let wdt = if round {
        h
    } else {
        (paint::text_width(painter, label, font.clone()) + h * 0.65).max(h)
    };
    let rect = Rect::from_min_size(pos2(left_x, center_y - h * 0.5), vec2(wdt, h));

    let fill = if accent {
        COLOR_STEAM_BLUE.gamma_multiply(alpha)
    } else {
        COLOR_SURFACE_ELEVATED.gamma_multiply(alpha)
    };
    let stroke = Stroke::new(
        1.0,
        if accent {
            COLOR_FOCUS_WHITE.gamma_multiply(0.55 * alpha)
        } else {
            COLOR_FOCUS_WHITE.gamma_multiply(0.42 * alpha)
        },
    );

    if round {
        painter.circle_filled(rect.center(), h * 0.5, fill);
        painter.circle_stroke(rect.center(), (h * 0.5 - 0.5).max(0.0), stroke);
    } else {
        let r = paint::radius(h * 0.28);
        painter.rect_filled(rect, r, fill);
        painter.rect_stroke(rect, r, stroke, StrokeKind::Inside);
    }

    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        COLOR_FOCUS_WHITE.gamma_multiply(alpha),
    );
    rect
}

fn displayed_guide_chords(
    family: paint::GlyphFamily,
    save30_available: bool,
    screenshot_hint: GuideScreenshotHint,
) -> [ChordEntry; 8] {
    let mut entries = guide_chords_for_family(family);
    if screenshot_hint == GuideScreenshotHint::Unavailable {
        entries[SCREENSHOT_CHORD_INDEX].key_glyph = "";
    }
    if !save30_available && let Some(replay) = entries.iter_mut().find(|entry| entry.action_label == "Save 30s clip") {
        *replay = ChordEntry { key_glyph: "", round_glyph: false, action_label: "" };
    }
    entries
}

/// Launcher Help and the held ROOT sheet share one physical and route
/// projection. The capture/replay rows keep their independent signed gates.
fn launcher_guide_entries(
    model: &super::steam_ui::qam::help::HelpModel, hint: GuideScreenshotHint,
) -> Vec<ChordEntry> {
    if model.family == paint::GlyphFamily::Keyboard { return Vec::new(); }
    let entries = displayed_guide_chords(model.family, model.save_clip, hint);
    let (confirm, back) = model.face_roles();
    entries.into_iter().enumerate().filter_map(|(i, mut entry)| {
        match i {
            0 => { entry.key_glyph = model.family.face_glyph(confirm).0; }
            1 if !model.keyboard => return None,
            4 if !model.magnifier => return None,
            5 if model.brightness => { entry.key_glyph = "L ↑/↓"; entry.action_label = "Brightness"; }
            5 | 6 => return None, // No Guide+D-pad brightness or special Guide+Start route.
            7 if !model.can_review_force_quit() => return None,
            7 => {
                entry.key_glyph = match model.family.face_glyph(back).0 {
                    "A" => "Hold A", "B" => "Hold B", "○" => "Hold ○",
                    "×" => "Hold ×", _ => return None,
                };
            }
            _ => {}
        }
        Some(entry)
    }).collect()
}

#[cfg(test)]
#[test]
fn m22_held_help_uses_physical_family_and_never_claims_absent_routes() {
    use super::steam_ui::qam::help::HelpModel;
    use paint::GlyphFamily::*;
    let mut m = HelpModel {
        family: Nintendo, swap_ab: true, physical_south_quick_access: true,
        keyboard: false, screenshot: false, save_clip: false, brightness: false,
        magnifier: false, open_game_menu: true,
    };
    let entries = launcher_guide_entries(&m, GuideScreenshotHint::Unavailable);
    assert_eq!(entries.len(), 3); // Quick Access plus two read-only capture status rows.
    assert_eq!((entries[0].key_glyph, entries[0].action_label), ("A", "Quick Access"));
    assert_eq!((entries[1].key_glyph, entries[1].action_label), ("", "Screenshot"));
    assert_eq!((entries[2].key_glyph, entries[2].action_label), ("", ""));
    m.family = PlayStation;
    m.physical_south_quick_access = false;
    m.brightness = true;
    m.save_clip = true;
    let entries = launcher_guide_entries(&m, GuideScreenshotHint::ReturnToGame);
    assert_eq!(entries[0].key_glyph, "○");
    assert!(entries.iter().any(|e| e.key_glyph == "Hold ×" && e.action_label == "Force quit current game"));
    assert!(entries.iter().any(|e| e.key_glyph == "L ↑/↓" && e.action_label == "Brightness"));
    assert!(entries.iter().any(|e| e.key_glyph == PlayStation.select_glyph() && e.action_label == "Save 30s clip"));
    assert!(entries.iter().all(|e| e.action_label != "Open in-game menu"));
    m.family = Keyboard;
    assert!(launcher_guide_entries(&m, GuideScreenshotHint::Unavailable).is_empty());
}

pub(super) fn paint_launcher_guide(
    painter: &Painter, viewport: Rect, opacity: f32,
    model: &super::steam_ui::qam::help::HelpModel, hint: GuideScreenshotHint,
) -> ChordSheetLayout {
    let entries = launcher_guide_entries(model, hint);
    paint_chord_entries(painter, viewport, opacity, model.family, hint, &entries)
}

/// Paint the centered semi-transparent `#0e141b` hold-Guide shortcut chord cheat-sheet overlay.
pub(crate) fn paint_chord_sheet(
    painter: &Painter,
    viewport: Rect,
    opacity: f32,
    screenshot_hint: GuideScreenshotHint,
) -> ChordSheetLayout {
    let family = paint::GlyphFamily::from_pad_mode(true, super::input::swapped_ab());
    // The overlay has no live ROOT replay admission witness.
    paint_chord_sheet_for_family(painter, viewport, opacity, family, false, screenshot_hint)
}

/// Paint the centered hold-Guide shortcut chord cheat-sheet overlay adapted to `family`.
pub(crate) fn paint_chord_sheet_for_family(
    painter: &Painter,
    viewport: Rect,
    opacity: f32,
    family: paint::GlyphFamily,
    save30_available: bool,
    screenshot_hint: GuideScreenshotHint,
) -> ChordSheetLayout {
    let entries = displayed_guide_chords(family, save30_available, screenshot_hint);
    paint_chord_entries(painter, viewport, opacity, family, screenshot_hint, &entries)
}

fn paint_chord_entries(
    painter: &Painter, viewport: Rect, opacity: f32, family: paint::GlyphFamily,
    screenshot_hint: GuideScreenshotHint, entries: &[ChordEntry],
) -> ChordSheetLayout {
    let viewport = sanitize_viewport(viewport);
    let layout = compute_chord_sheet_layout_with_entries(viewport, entries);
    let guide_label = family.guide_glyph();
    let alpha = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if alpha <= 0.001 || !viewport.is_positive() {
        return layout;
    }

    let vp_painter = painter.with_clip_rect(viewport.intersect(painter.clip_rect()));

    // Soft full-viewport backdrop.
    vp_painter.rect_filled(
        layout.scrim_rect,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(
            COLOR_SCRIM_BASE.r(),
            COLOR_SCRIM_BASE.g(),
            COLOR_SCRIM_BASE.b(),
            (0.45 * alpha * 255.0).round().clamp(0.0, 255.0) as u8,
        ),
    );

    if !layout.modal_rect.is_positive() {
        return layout;
    }

    let modal_corner = paint::radius(12.0);
    let shadow = Shadow {
        offset: [0, 8],
        blur: 36,
        spread: 0,
        color: Color32::from_black_alpha((180.0 * alpha) as u8),
    };
    vp_painter.add(shadow.as_shape(layout.modal_rect, modal_corner));

    // Centered semi-transparent #0e141b modal panel.
    vp_painter.rect_filled(
        layout.modal_rect,
        modal_corner,
        Color32::from_rgba_unmultiplied(
            COLOR_SCRIM_BASE.r(),
            COLOR_SCRIM_BASE.g(),
            COLOR_SCRIM_BASE.b(),
            (0.92 * alpha * 255.0).round().clamp(0.0, 255.0) as u8,
        ),
    );
    vp_painter.rect_stroke(
        layout.modal_rect,
        modal_corner,
        Stroke::new(1.5, COLOR_BORDER_SUBTLE.gamma_multiply(alpha)),
        StrokeKind::Inside,
    );

    let modal_painter = vp_painter.with_clip_rect(layout.modal_rect.intersect(vp_painter.clip_rect()));

    // Header.
    if layout.header_rect.is_positive() {
        let title_sz = (20.0_f32).min((layout.header_rect.height() * 0.48).max(10.0));
        let sub_sz = (12.0_f32).min((layout.header_rect.height() * 0.28).max(8.0));
        paint::line(
            &modal_painter,
            pos2(layout.header_rect.left(), layout.header_rect.top() + layout.header_rect.height() * 0.34),
            Align2::LEFT_CENTER,
            i18n::t!("STEAM Shortcuts"),
            w::font_bold(title_sz),
            COLOR_TEXT_PRIMARY.gamma_multiply(alpha),
            layout.header_rect.width().max(1.0),
        );
        paint::line(
            &modal_painter,
            pos2(layout.header_rect.left(), layout.header_rect.bottom() - layout.header_rect.height() * 0.18),
            Align2::LEFT_CENTER,
            if entries.is_empty() { i18n::t!("Unavailable") }
            else { i18n::t!("Hold STEAM / Guide and press a button") },
            w::font(sub_sz),
            COLOR_TEXT_SECONDARY.gamma_multiply(alpha),
            layout.header_rect.width().max(1.0),
        );
    }

    // Chord cells.
    for cell in &layout.cells {
        if !cell.rect.is_positive() {
            continue;
        }
        let cell_corner = paint::radius(8.0);
        modal_painter.rect_filled(
            cell.rect,
            cell_corner,
            Color32::from_rgba_unmultiplied(
                COLOR_PANEL_BG.r(),
                COLOR_PANEL_BG.g(),
                COLOR_PANEL_BG.b(),
                (0.88 * alpha * 255.0).round().clamp(0.0, 255.0) as u8,
            ),
        );
        modal_painter.rect_stroke(
            cell.rect,
            cell_corner,
            Stroke::new(1.0, COLOR_BORDER_SUBTLE.gamma_multiply(0.75 * alpha)),
            StrokeKind::Inside,
        );

        let cell_painter = modal_painter.with_clip_rect(cell.rect.intersect(modal_painter.clip_rect()));
        let pad = (12.0_f32).min(cell.rect.width() * 0.05);
        let screenshot = cell.entry.action_label == "Screenshot";
        if screenshot && screenshot_hint == GuideScreenshotHint::Unavailable {
            let band = cell.rect.shrink2(vec2(pad, 0.0));
            let caption = format!("{}: {}", i18n::t!("Screenshot"), i18n::t!("Unavailable"));
            super::steam_skin_views::fit_label(
                &cell_painter, band, Align2::CENTER_CENTER, &caption,
                w::font_medium((14.0_f32).min((cell.rect.height() * 0.36).max(9.0))),
                COLOR_TEXT_SECONDARY.gamma_multiply(alpha),
            );
            continue;
        }
        if cell.entry.key_glyph.is_empty() {
            // Retain this cell's geometry, but do not paint a chord or invite
            // input when the current replay admission cannot be confirmed.
            paint::line(
                &cell_painter, cell.rect.center(), Align2::CENTER_CENTER,
                &super::save30_unavailable_caption(),
                w::font_medium((14.0_f32).min((cell.rect.height() * 0.36).max(9.0))),
                COLOR_TEXT_SECONDARY.gamma_multiply(alpha),
                (cell.rect.width() - 2.0 * pad).max(1.0),
            );
            continue;
        }
        let glyph_h = (28.0_f32).min(cell.rect.height() * 0.62);
        let (key_glyph, action_label) = localized_chord_copy(&cell.entry);
        // Put the condition first so that even narrow layouts never present
        // the reference chord as an action available through this sheet.
        let reference_caption;
        let action_label = if screenshot {
            reference_caption = format!("{}: {}", i18n::t!("Return to game"), action_label);
            reference_caption.as_str()
        } else {
            action_label
        };
        let glyph_alpha = if screenshot { alpha * 0.72 } else { alpha };
        let action_ink = if screenshot { COLOR_TEXT_SECONDARY } else { COLOR_TEXT_PRIMARY };
        let action_font = w::font_medium((14.0_f32).min((cell.rect.height() * 0.36).max(9.0)));
        let cap_font = w::font_bold((glyph_h * 0.48).clamp(8.0, 15.0));
        let guide_width = (paint::text_width(&cell_painter, guide_label, cap_font.clone())
            + glyph_h * 0.65).max(glyph_h);
        let key_width = if cell.entry.round_glyph { glyph_h } else {
            (paint::text_width(&cell_painter, key_glyph, cap_font) + glyph_h * 0.65).max(glyph_h)
        };
        let label_width = paint::text_width(&cell_painter, action_label, action_font.clone());
        // Keep the chord together. If the action cannot fit beside it, give the
        // caption the entire next line; the two key caps still share a center.
        let stacked = chord_needs_caption_row(
            cell.rect.width() - 2.0 * pad, cell.rect.height(),
            guide_width + 16.0 + key_width + 12.0, glyph_h, label_width, action_font.size,
        );
        let cy = if stacked { cell.rect.top() + glyph_h * 0.5 } else { cell.rect.center().y };

        let steam_rect = paint_chord_glyph(
            &cell_painter,
            cell.rect.left() + pad,
            cy,
            guide_label,
            false,
            glyph_h,
            glyph_alpha,
            true,
        );

        let plus_x = steam_rect.right() + 8.0;
        cell_painter.text(
            pos2(plus_x, cy),
            Align2::CENTER_CENTER,
            "+",
            w::font_bold((14.0_f32).min(glyph_h * 0.55).max(8.0)),
            COLOR_TEXT_SECONDARY.gamma_multiply(glyph_alpha),
        );

        let key_rect = paint_chord_glyph(
            &cell_painter,
            plus_x + 8.0,
            cy,
            key_glyph,
            cell.entry.round_glyph,
            glyph_h,
            glyph_alpha,
            false,
        );

        let label_start = if stacked {
            pos2(cell.rect.left() + pad, key_rect.bottom())
        } else {
            pos2(key_rect.right() + 12.0, cell.rect.top())
        };
        let band = Rect::from_min_max(
            label_start, pos2(cell.rect.right() - pad, cell.rect.bottom()),
        );
        super::steam_skin_views::fit_label(
            &cell_painter, band, Align2::LEFT_CENTER, action_label,
            action_font, action_ink.gamma_multiply(alpha),
        );
    }

    // Footer hint.
    if layout.footer_rect.is_positive() {
        paint::line(
            &modal_painter,
            layout.footer_rect.center(),
            Align2::CENTER_CENTER,
            i18n::t!("Release STEAM to close"),
            w::font((12.0_f32).min((layout.footer_rect.height() * 0.55).max(8.0))),
            COLOR_TEXT_SECONDARY.gamma_multiply(alpha),
            layout.footer_rect.width().max(1.0),
        );
    }

    layout
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    fn viewport(w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h))
    }

    fn assert_non_negative(r: Rect, label: &str) {
        assert!(
            r.width() >= 0.0 && r.height() >= 0.0,
            "{label} has negative dimensions: {r:?}"
        );
    }

    fn rects_overlap_strict(a: Rect, b: Rect) -> bool {
        let inter = a.intersect(b);
        inter.width() > 0.01 && inter.height() > 0.01
    }

    fn assert_inside(inner: Rect, outer: Rect, label: &str) {
        assert!(
            inner.left() >= outer.left() - 0.01
                && inner.top() >= outer.top() - 0.01
                && inner.right() <= outer.right() + 0.01
                && inner.bottom() <= outer.bottom() + 0.01,
            "{label} ({inner:?}) escapes outer ({outer:?})"
        );
    }

    #[test]
    fn ingame_drawer_geometry_across_viewports() {
        // 1080p@150% (1280x720), 800p@100% (1280x800), and tiny viewports.
        let viewports = [
            ("1080p@150%", viewport(1280.0, 720.0)),
            ("800p@100%", viewport(1280.0, 800.0)),
            ("tiny-320x240", viewport(320.0, 240.0)),
            ("tiny-200x160", viewport(200.0, 160.0)),
            ("tiny-80x60", viewport(80.0, 60.0)),
        ];

        let spec = InGameOverlaySpec::new("Cyberpunk 2077", "已游玩 01:42");
        for (name, vp) in viewports {
            let layout = compute_ingame_overlay_layout(vp, &spec);
            assert_non_negative(layout.panel_rect, name);
            assert_inside(layout.panel_rect, vp, name);
            assert!((layout.panel_rect.width() - DRAWER_WIDTH.min(vp.width())).abs() < 0.01);

            assert_non_negative(layout.header_rect, name);
            assert_non_negative(layout.resume_rect, name);
            assert_inside(layout.header_rect, layout.panel_rect, name);
            assert_inside(layout.resume_rect, layout.panel_rect, name);

            assert_eq!(layout.item_rects.len(), 10);
            let mut all_rects = vec![layout.header_rect, layout.resume_rect];
            for (_, r) in &layout.item_rects {
                assert_non_negative(*r, name);
                assert_inside(*r, layout.panel_rect, name);
                all_rects.push(*r);
            }

            // Standard handheld viewports must keep every drawer item >= 44px.
            if vp.height() >= 700.0 {
                assert!(
                    layout.resume_rect.height() >= MIN_DRAWER_ITEM_HEIGHT,
                    "{name}: resume_rect height {} < 44px",
                    layout.resume_rect.height()
                );
                for (item, r) in &layout.item_rects {
                    assert!(
                        r.height() >= MIN_DRAWER_ITEM_HEIGHT,
                        "{name}: item {item:?} height {} < 44px",
                        r.height()
                    );
                }
            }

            // Ensure zero pairwise overlap among header, resume CTA, and all 8 menu items.
            for i in 0..all_rects.len() {
                for j in (i + 1)..all_rects.len() {
                    assert!(
                        !rects_overlap_strict(all_rects[i], all_rects[j]),
                        "{name}: rects {i} ({:?}) and {j} ({:?}) overlap",
                        all_rects[i],
                        all_rects[j]
                    );
                }
            }
        }
    }

    #[test]
    fn ingame_drawer_slide_progress_and_menu_entries() {
        let vp = viewport(1280.0, 720.0);
        let mut spec = InGameOverlaySpec::new("Elden Ring", "已游玩 00:35");

        spec.slide_progress = 0.0;
        let hidden = compute_ingame_overlay_layout(vp, &spec);
        assert!((hidden.panel_rect.right() - 0.0).abs() < 0.01);

        spec.slide_progress = 0.5;
        let mid = compute_ingame_overlay_layout(vp, &spec);
        assert!((mid.panel_rect.left() - (-160.0)).abs() < 0.01);

        spec.slide_progress = 1.0;
        let open = compute_ingame_overlay_layout(vp, &spec);
        assert!((open.panel_rect.left() - 0.0).abs() < 0.01);
        assert!((open.panel_rect.width() - 320.0).abs() < 0.01);

        assert_eq!(OverlayMenuItem::ALL.len(), 10);
        assert_eq!(OverlayFocusTarget::COUNT, 11);
        assert_eq!(
            OverlayMenuItem::ALL,
            [
                OverlayMenuItem::Overview,
                OverlayMenuItem::Achievements,
                OverlayMenuItem::Guides,
                OverlayMenuItem::Notes,
                OverlayMenuItem::Timer,
                OverlayMenuItem::Friends,
                OverlayMenuItem::ControllerSettings,
                OverlayMenuItem::Screenshots,
                OverlayMenuItem::GameRecording,
                OverlayMenuItem::ExitGame,
            ]
        );
        for item in OverlayMenuItem::ALL {
            assert!(!item.localized_label().is_empty(), "{item:?} label empty");
            assert!(!item.icon_glyph().is_empty(), "{item:?} icon empty");
            assert_eq!(item.is_danger(), item == OverlayMenuItem::ExitGame);
        }
    }

    #[test]
    fn overlay_focus_target_step_wraps_all_11_targets() {
        let mut cur = OverlayFocusTarget::ResumeGame;
        assert_eq!(cur.step(0), OverlayFocusTarget::ResumeGame);

        // Forward full cycle: ResumeGame -> Overview -> ... -> ExitGame -> ResumeGame.
        for &expected_item in &OverlayMenuItem::ALL {
            cur = cur.step(1);
            assert_eq!(cur, OverlayFocusTarget::MenuItem(expected_item));
        }
        cur = cur.step(1);
        assert_eq!(cur, OverlayFocusTarget::ResumeGame);

        // Backward wrap from ResumeGame lands on ExitGame.
        let prev = OverlayFocusTarget::ResumeGame.step(-1);
        assert_eq!(prev, OverlayFocusTarget::MenuItem(OverlayMenuItem::ExitGame));

        // Backward full cycle returns to ResumeGame.
        let mut back = OverlayFocusTarget::ResumeGame;
        for &expected_item in OverlayMenuItem::ALL.iter().rev() {
            back = back.step(-1);
            assert_eq!(back, OverlayFocusTarget::MenuItem(expected_item));
        }
        back = back.step(-1);
        assert_eq!(back, OverlayFocusTarget::ResumeGame);

        // Multi-step and extreme deltas never panic or leave valid target set.
        assert_eq!(
            OverlayFocusTarget::ResumeGame.step(OverlayFocusTarget::COUNT as isize),
            OverlayFocusTarget::ResumeGame
        );
        assert_eq!(
            OverlayFocusTarget::ResumeGame.step(-(OverlayFocusTarget::COUNT as isize)),
            OverlayFocusTarget::ResumeGame
        );
        let _ = OverlayFocusTarget::ResumeGame.step(isize::MAX);
        let _ = OverlayFocusTarget::ResumeGame.step(isize::MIN);
    }

    #[test]
    fn overlay_menu_icons_are_zero_tofu_phosphor_glyphs() {
        for item in OverlayMenuItem::ALL {
            let glyph = item.icon_glyph();
            assert!(!glyph.is_empty(), "{item:?} icon_glyph must not be empty");
            assert!(
                !glyph.contains('🎮')
                    && !glyph.contains('⏻')
                    && !glyph.contains('★')
                    && !glyph.contains('☰')
                    && !glyph.contains('✎')
                    && !glyph.contains('▣'),
                "{item:?} icon_glyph must not use tofu-prone emoji/symbols: {glyph:?}"
            );
            let mut chars = glyph.chars();
            let ch = chars.next().expect("non-empty icon");
            assert!(chars.next().is_none(), "{item:?} icon should be a single glyph");
            assert!(
                ('\u{E000}'..='\u{F8FF}').contains(&ch),
                "{item:?} icon should be a bundled Phosphor PUA codepoint, got U+{:04X}",
                ch as u32
            );
        }
    }

    #[test]
    fn overlay_layouts_resilient_to_nan_and_infinite_inputs() {
        let nan_vp = Rect::from_min_max(pos2(f32::NAN, f32::INFINITY), pos2(f32::NEG_INFINITY, f32::NAN));
        let mut spec = InGameOverlaySpec::new("Test", "00:10");
        spec.slide_progress = f32::NAN;
        let drawer = compute_ingame_overlay_layout(nan_vp, &spec);
        assert!(rect_is_finite(drawer.panel_rect));
        assert_non_negative(drawer.panel_rect, "nan drawer");
        for (_, r) in &drawer.item_rects {
            assert!(rect_is_finite(*r));
            assert_non_negative(*r, "nan drawer item");
        }

        let toast = compute_toast_rect(nan_vp);
        assert!(rect_is_finite(toast));
        assert_non_negative(toast, "nan toast");

        let xbox_chords = guide_chords_for_family(paint::GlyphFamily::Xbox);
        let chord = compute_chord_sheet_layout_with_entries(nan_vp, &xbox_chords);
        assert!(rect_is_finite(chord.modal_rect));
        assert_non_negative(chord.modal_rect, "nan chord modal");
    }

    #[test]
    fn w53_bounded_launcher_count_uses_only_the_room_left_after_cards() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 500.0));
        for (index, band_height, expected) in [(0, 90.0, false), (1, 170.0, true)] {
            let band = Rect::from_min_size(pos2(280.0, 80.0), vec2(410.0, band_height));
            let stack = LauncherToastStack { viewport, width: 410.0,
                scale: 1.5, text: 1.0, corner: Align2::RIGHT_TOP };
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport), time: Some(1.0 + f64::from(index)), ..Default::default()
            }, |ui| {
                let card = stack.card(ui.ctx(), &LauncherToastCopy {
                    title: "First receipt".into(), body: String::new(), elapsed: 800
                }, 2, 2);
                let room = Rect::from_min_size(band.min, vec2(band.width(),
                    if expected { band.height() } else { card.height + 12.0 }));
                stack.paint_with_overflow(ui.ctx(), vec![card], room, true, 5);
            });
            textures.with_frame(&mut out, |frame, out| {
                let texts: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if shape.clip_rect.is_positive() => Some(t),
                    _ => None,
                }).collect();
                assert!(texts.iter().any(|t| t.galley.job.text == "First receipt"));
                assert_eq!(texts.len(), if expected { 2 } else { 1 });
                assert!(texts.iter().all(|t| band.contains_rect(t.visual_bounding_rect())));
                assert!(ctx.tessellate(out.shapes.clone(), out.pixels_per_point).iter().any(|primitive|
                    matches!(&primitive.primitive, egui::epaint::Primitive::Mesh(mesh)
                        if !mesh.indices.is_empty() && frame.image(mesh.texture_id).is_some())));
            });
        }
    }

    #[test]
    fn m44m_only_entry_sweep_at_library_shoulder_preserves_the_clear_reduced_corner() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let vp = viewport(1353.5, 761.5);
        let stack = LauncherToastStack { viewport: vp, width: 362.0, scale: 1.0, text: 1.0, corner: Align2::RIGHT_TOP };
        let band = Rect::from_min_max(pos2(stack.x(), 48.0), pos2(stack.x() + stack.width, 700.0));
        let edge = Rect::from_min_size(pos2(vp.right() - 4.0, 64.0), vec2(3.0, 18.0));
        for (visible, reduced) in [(true, false), (true, true), (false, false)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() }, |ui| {
                if visible { crate::shell::publish_library_shoulders(ui.ctx(), [None, Some(edge)]); }
                let copies = (0..4).map(|n| LauncherToastCopy {
                    title: format!("M44M {n}"), body: String::new(), elapsed: 150,
                }).collect::<Vec<_>>();
                let cards = copies.iter().map(|copy| stack.card(ui.ctx(), copy, 8, 8)).collect::<Vec<_>>();
                let clear = stack.library_band(ui.ctx(), band, &cards, reduced);
                if visible && !reduced { assert!(clear.top() > edge.bottom()); }
                else { assert_eq!(clear, band); }
                stack.paint(ui.ctx(), cards, clear, reduced);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let faces: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == COLOR_PANEL_BG && (r.rect.width() - stack.width).abs() < 0.1 =>
                    Some(r.rect.intersect(s.clip_rect).intersect(vp)),
                _ => None,
            }).collect();
            assert_eq!(faces.len(), 4);
            assert!(faces.iter().all(|r| r.is_positive() && (!visible || !r.intersect(edge).is_positive())));
        }
    }

    #[test]
    fn w47_bounded_launcher_stack_keeps_wrapped_burst_out_of_same_frame_navigation() {
        let viewport = Rect::from_min_size(pos2(21.0, 27.0), vec2(740.0, 540.0));
        for text in [1.0, 1.25, 1.5] {
            for corner in [Align2::LEFT_TOP, Align2::RIGHT_TOP, Align2::LEFT_BOTTOM, Align2::RIGHT_BOTTOM] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let header = Rect::from_min_max(viewport.min, pos2(viewport.right(), viewport.top() + 78.0));
                let footer = Rect::from_min_max(pos2(viewport.left(), viewport.bottom() - 78.0), viewport.max);
                let stack = LauncherToastStack { viewport, width: 540.0, scale: 1.5, text, corner };
                let focus = Rect::from_min_size(
                    pos2(stack.x(), viewport.center().y + 62.0), vec2(24.0, 32.0),
                );
                let notices = ["Achievement", "Background download", "Saved replay", "Fourth notice"]
                    .into_iter().enumerate().map(|(i, label)| LauncherToastCopy {
                        title: format!("{label}: {}", "Офлайн 通知 délibérément très longue ".repeat(28)),
                        body: "Synthetic detail that wraps repeatedly. ".repeat(48),
                        elapsed: 500 + i as u32 * 100,
                    }).collect::<Vec<_>>();
                let band = stack.band(header, footer, 72.0, Some(focus), None);
                assert!(band.is_positive() && viewport.contains_rect(band));
                assert!(band.top() > header.bottom() && band.bottom() < footer.top());
                assert!(!band.intersects(focus));
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(viewport), time: Some(1.0), ..Default::default()
                }, |ui| {
                    let ordinary: f32 = notices.iter().map(|c| stack.card(ui.ctx(), c, 8, 8).height + 12.0).sum();
                    assert!(!band.contains_rect(stack.legacy_rect(ordinary, 72.0)));
                    let cards = stack.bounded(ui.ctx(), &notices, band);
                    assert!((1..4).contains(&cards.len()), "oldest cards wait for actual room");
                    assert!(cards.iter().all(|card| card.title.elided && card.title.rows.len() <= 2));
                    assert!(cards.iter().enumerate().all(|(index, card)| card.elapsed == notices[index].elapsed));
                    let used = cards.iter().map(|card| card.height).sum::<f32>()
                        + 12.0 * cards.len().saturating_sub(1) as f32;
                    assert!(used <= band.height() + 0.01);
                    let opener = ui.interact(focus, egui::Id::unique("w47-synthetic-dialog-opener"), egui::Sense::click());
                    opener.request_focus();
                    let focus_before = ui.ctx().memory(|memory| memory.focused());
                    stack.paint(ui.ctx(), cards, band, false);
                    assert_eq!(ui.ctx().memory(|memory| memory.focused()), focus_before);
                });
                textures.finish(&mut output);
                let painted: Vec<_> = output.shapes.iter().filter(|shape|
                    matches!(shape.shape, egui::Shape::Text(_)) && shape.clip_rect.is_positive()).collect();
                assert!(!painted.is_empty());
                assert!(painted.iter().all(|shape| band.expand(0.01).contains_rect(shape.clip_rect)));
            }
        }
    }

    #[test]
    fn w52_launcher_burst_respects_current_hud_focus_and_both_chrome_edges() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let notices = [
            LauncherToastCopy { title: "Controller connected".into(), body: "Synthetic input".into(), elapsed: 500 },
            LauncherToastCopy { title: "Recording saved".into(), body: "Synthetic clip".into(), elapsed: 600 },
            LauncherToastCopy { title: "Download complete".into(), body: "Synthetic transfer".into(), elapsed: 700 },
            LauncherToastCopy { title: "Long".repeat(100), body: "Synthetic long detail ".repeat(40), elapsed: 800 },
        ];
        for corner in [Align2::LEFT_TOP, Align2::RIGHT_TOP, Align2::LEFT_BOTTOM, Align2::RIGHT_BOTTOM] {
            for (scale, size, hud_active) in [
                (1.0, vec2(900.0, 620.0), true),
                (1.25, vec2(760.0, 600.0), true),
                (1.5, vec2(590.0, 630.0), true),
                (1.5, vec2(590.0, 630.0), false),
                (1.0, vec2(900.0, 620.0), false),
            ] {
                let viewport = Rect::from_min_size(pos2(17.0, 23.0), size);
                let header = Rect::from_min_max(viewport.min, pos2(viewport.right(), viewport.top()+55.0*scale));
                let footer = Rect::from_min_max(pos2(viewport.left(), viewport.bottom()-48.0*scale), viewport.max);
                let stack = LauncherToastStack { viewport,
                    width: (358.0 * scale + 4.0).min(size.x-40.0*scale), scale, text: scale, corner };
                let hud = hud_active.then(|| Rect::from_min_size(
                    pos2(viewport.center().x-110.0, header.bottom()+14.0), vec2(220.0,48.0)));
                let focus = Rect::from_min_size(pos2(stack.x()+15.0,footer.top()-50.0),vec2(42.0,30.0));
                let mut witness = None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport),
                    time: Some(1.0), ..Default::default() }, |ui| {
                    // Current receipt only; the next pass does not retain an old HUD.
                    assert!(crate::shell::level_hud_exclusion(ui.ctx()).is_none());
                    if let Some(hud) = hud { crate::shell::set_level_hud_exclusion(ui.ctx(), Some(hud)); }
                    let actual = crate::shell::level_hud_exclusion(ui.ctx());
                    assert_eq!(actual,hud);
                    let band = stack.band(header,footer,48.0*scale,Some(focus),actual);
                    assert!(band.is_positive() && viewport.contains_rect(band));
                    assert!(band.top()>header.bottom() && band.bottom()<footer.top());
                    assert!(!band.intersects(focus) && hud.is_none_or(|h| !band.intersects(h)));
                    if corner.x()==egui::Align::Min { assert_eq!(band.left(),viewport.left()+20.0*scale); }
                    else { assert!((band.right()-(viewport.right()-20.0*scale)).abs()<0.01); }
                    let original = notices.iter().map(|n| stack.card(ui.ctx(),n,8,8)).collect();
                    let cards = stack.complete_or_bounded(ui.ctx(),&notices,original,band);
                    assert!(!cards.is_empty());
                    assert!(cards.iter().enumerate().all(|(i,card)| card.elapsed==notices[i].elapsed));
                    let used=cards.iter().map(|c| c.height).sum::<f32>()
                        +8.0*scale*cards.len().saturating_sub(1) as f32;
                    assert!(used<=band.height()+0.01);
                    let opener=ui.interact(focus,egui::Id::unique("w52-burst-focus"),egui::Sense::click());
                    opener.request_focus();
                    let before=ui.ctx().memory(|m|m.focused());
                    witness=Some((band,cards.len()));
                    stack.paint(ui.ctx(),cards,band,true);
                    assert_eq!(ui.ctx().memory(|m|m.focused()),before);
                });
                textures.finish(&mut output);
                let (band,n)=witness.unwrap();
                let titles=["Controller connected","Recording saved","Download complete"];
                for title in titles.iter().take(n.min(3)) {
                    assert!(output.shapes.iter().any(|s| matches!(&s.shape,egui::Shape::Text(t)
                        if t.galley.text()==*title && !t.galley.elided
                        && band.expand(0.5).contains_rect(t.visual_bounding_rect()))));
                }
                for shape in output.shapes.iter().filter(|s| matches!(&s.shape,egui::Shape::Text(_))) {
                    assert!(band.expand(0.5).contains_rect(shape.clip_rect));
                    assert!(hud.is_none_or(|h| !shape.clip_rect.shrink(0.01).intersects(h)));
                }
            }
        }
    }

    #[test]
    fn toast_rect_across_viewports() {
        // Standard 1080p@150% and 800p@100%: exact 340x76 with 20px margin.
        for vp in [viewport(1280.0, 720.0), viewport(1280.0, 800.0)] {
            let r = compute_toast_rect(vp);
            assert!((r.width() - TOAST_WIDTH).abs() < 0.01);
            assert!((r.height() - TOAST_HEIGHT).abs() < 0.01);
            assert!((vp.right() - r.right() - TOAST_MARGIN).abs() < 0.01);
            assert!((vp.bottom() - r.bottom() - TOAST_MARGIN).abs() < 0.01);
            assert_inside(r, vp, "standard toast");
        }

        // Tiny viewports: safely clamped inside viewport with zero negative dimensions.
        for vp in [
            viewport(300.0, 120.0),
            viewport(180.0, 70.0),
            viewport(40.0, 20.0),
            viewport(0.0, 0.0),
        ] {
            let r = compute_toast_rect(vp);
            assert_non_negative(r, "tiny toast");
            assert_inside(r, vp, "tiny toast");
        }
    }

    #[test]
    fn four_corner_stack_stays_inside_and_reduced_motion_only_disables_travel() {
        // Check the actual clipped paint receipt, independently of the pose sampler.
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(57.0, 31.0), vec2(1280.0, 720.0));
        let entry = toast_opacity(100, 5000);
        assert!(0.0 < entry && entry < 1.0);
        for anchor in [Align2::LEFT_TOP, Align2::RIGHT_TOP, Align2::LEFT_BOTTOM, Align2::RIGHT_BOTTOM] {
            let first = compute_toast_rect_in_corner(screen, anchor, 0.0);
            let next = compute_toast_rect_in_corner(screen, anchor, TOAST_HEIGHT + 20.0);
            for (elapsed_ms, reduced) in [(100, false), (100, true), (300, false), (4999, true)] {
                let spec = SteamToastSpec {
                    kind: SteamToastKind::SystemFeedback { title: "HUD".into(), subtitle: String::new() },
                    elapsed_ms, duration_ms: 5000, hide_preview: false,
                };
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    let painter = ui.ctx().layer_painter(egui::LayerId::new(
                        egui::Order::Foreground, egui::Id::unique("four-corner-stack")));
                    let shown = paint_steam_toast_at(&painter, screen, &spec, anchor, reduced, next).unwrap();
                    assert_inside(shown, screen, "visible stacked toast");
                    assert!(!rects_overlap_strict(first, shown));
                    if reduced || elapsed_ms >= 300 {
                        assert_eq!(shown, next);
                    } else {
                        assert_ne!(shown, next);
                        assert_eq!(shown.top(), next.top());
                        assert_eq!(shown.left() < next.left(), anchor.x() == egui::Align::Min);
                    }
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn four_corner_stack_reserves_fixed_slots_and_never_moves_across_rows() {
        let origin = pos2(57.0, 31.0);
        let big = Rect::from_min_size(origin, vec2(1280.0, 720.0));
        let tiny = Rect::from_min_size(origin, vec2(32.0, 18.0));
        for anchor in [Align2::LEFT_TOP, Align2::RIGHT_TOP, Align2::LEFT_BOTTOM, Align2::RIGHT_BOTTOM] {
            let first = compute_toast_rect_in_corner(big, anchor, 0.0);
            let next = compute_toast_rect_in_corner(big, anchor, TOAST_HEIGHT + 20.0);
            let expected = big.shrink(TOAST_MARGIN);
            assert_eq!(anchor.pos_in_rect(&first), anchor.pos_in_rect(&expected));
            assert_inside(first, big, "first card");
            assert_inside(next, big, "second card");
            assert!(!rects_overlap_strict(first, next));
            let pose = SteamToastPose::sample(100, 5000, anchor, false).unwrap();
            let moving = next.translate(vec2(pose.dx, 0.0));
            assert_ne!(moving, next);
            assert_eq!(moving.top(), next.top());
            assert_inside(moving.intersect(big), big, "visible part of entering card");
            assert!(!rects_overlap_strict(first, moving));
            assert_eq!(SteamToastPose::sample(100, 5000, anchor, true).unwrap().dx, 0.0);
            assert_eq!(SteamToastPose::sample(300, 5000, anchor, false).unwrap().dx, 0.0);
            let small = compute_toast_rect_in_corner(tiny, anchor, 0.0);
            assert_inside(small, tiny, "small card");
            let full = compute_toast_rect_in_corner(tiny, anchor, TOAST_HEIGHT + 20.0);
            assert_inside(full, tiny, "exhausted stack");
            assert!(!full.is_positive());
        }
        assert_eq!(compute_toast_rect(big), compute_toast_rect_in_corner(big, Align2::RIGHT_BOTTOM, 0.0));
    }

    #[test]
    fn toast_opacity_curve_boundaries() {
        // Degenerate and boundary cases.
        assert_eq!(toast_opacity(0, 4000), 0.0);
        assert_eq!(toast_opacity(4000, 4000), 0.0);
        assert_eq!(toast_opacity(5000, 4000), 0.0);
        assert_eq!(toast_opacity(0, 0), 0.0);
        assert_eq!(toast_opacity(100, 0), 0.0);

        // Fade-in strictly increasing inside (0, 250).
        let a1 = toast_opacity(50, 4000);
        let a2 = toast_opacity(150, 4000);
        assert!(a1 > 0.0 && a1 < a2 && a2 < 1.0);

        // Hold plateau at 1.0.
        assert_eq!(toast_opacity(250, 4000), 1.0);
        assert_eq!(toast_opacity(2000, 4000), 1.0);
        assert_eq!(toast_opacity(3600, 4000), 1.0);

        // Fade-out strictly decreasing inside (3600, 4000).
        let b1 = toast_opacity(3700, 4000);
        let b2 = toast_opacity(3900, 4000);
        assert!(b1 < 1.0 && b1 > b2 && b2 > 0.0);

        // Short duration (< 750ms) stays bounded and smooth.
        let short_mid = toast_opacity(150, 300);
        assert_eq!(short_mid, 1.0);
        let short_in = toast_opacity(50, 300);
        let short_out = toast_opacity(250, 300);
        assert!(short_in > 0.0 && short_in < 1.0);
        assert!(short_out > 0.0 && short_out < 1.0);
    }

    #[test]
    fn w120_game_toast_draws_css_entry_then_only_fades_and_sleeps_during_hold() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let vp = viewport(1024.0, 576.0);
        let anchor = Align2::RIGHT_BOTTOM;
        let base = compute_toast_rect_in_corner(vp, anchor, 0.0);
        for (ms, reduced, dx, alpha, next_ms) in [
            (0, false, 300.0, 1.0, 16), (150, false, 30.4381, 1.0, 16),
            (300, false, 0.0, 1.0, 4400), (4700, false, 0.0, 1.0, 16),
            (4850, false, 0.0, 0.10146, 16), (150, true, 0.0, 1.0, 4850),
        ] {
            let pose = SteamToastPose::sample(ms, 5000, anchor, reduced).unwrap();
            assert_eq!(pose.next_ms, next_ms);
            assert!((pose.alpha - alpha).abs() < 0.0001);
            let expected = base.translate(vec2(dx, 0.0));
            let spec = SteamToastSpec {
                kind: SteamToastKind::SystemFeedback { title: "HUD".into(), subtitle: String::new() },
                elapsed_ms: ms, duration_ms: 5000, hide_preview: false,
            };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() }, |ui| {
                let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("w120-toast")));
                let visible = paint_steam_toast_at(&p, vp, &spec, anchor, reduced, base).unwrap();
                assert!((visible.left() - expected.intersect(vp).left()).abs() < 0.02);
                assert_eq!(visible.right(), expected.intersect(vp).right());
                assert_eq!(visible.top(), base.top());
            });
            textures.finish(&mut out);
            assert!(out.shapes.iter().any(|c| matches!(&c.shape, egui::Shape::Rect(r)
                if r.fill == COLOR_PANEL_BG.gamma_multiply(pose.alpha)
                && (r.rect.left() - expected.left()).abs() < 0.02 && r.rect.top() == base.top()
                && vp.contains_rect(c.clip_rect))));
        }
        assert!(SteamToastPose::sample(5000, 5000, anchor, false).is_none());
    }

    #[test]
    fn rare_achievement_threshold_and_border() {
        assert!(is_rare_achievement(0.0));
        assert!(is_rare_achievement(0.4));
        assert!(is_rare_achievement(9.99));
        assert!(is_rare_achievement(10.0));

        assert!(!is_rare_achievement(10.01));
        assert!(!is_rare_achievement(45.0));
        assert!(!is_rare_achievement(-0.1));
        assert!(!is_rare_achievement(f32::NAN));
        assert!(!is_rare_achievement(f32::INFINITY));

        let rare_toast = SteamToastSpec {
            kind: SteamToastKind::AchievementUnlock {
                title: "无伤通关".to_string(),
                description: "仅 2.3% 的玩家拥有".to_string(),
                rare_percent: 2.3,
            },
            elapsed_ms: 1000,
            duration_ms: 4000,
            hide_preview: false,
        };
        let common_toast = SteamToastSpec {
            kind: SteamToastKind::AchievementUnlock {
                title: "初入江湖".to_string(),
                description: "完成序章".to_string(),
                rare_percent: 62.5,
            },
            elapsed_ms: 1000,
            duration_ms: 4000,
            hide_preview: false,
        };

        assert!(rare_toast.is_rare_achievement());
        assert!(!common_toast.is_rare_achievement());
        assert_eq!(toast_border_color(&rare_toast), COLOR_RARE_GOLD);
        assert_eq!(toast_border_color(&common_toast), COLOR_BORDER_SUBTLE);
        assert_eq!(rare_toast.resolved_copy().0, i18n::t!("Rare achievement unlocked"));
        assert_eq!(common_toast.resolved_copy().0, i18n::t!("Achievement unlocked"));
    }

    #[test]
    fn friend_toast_privacy_redaction() {
        let mut toast = SteamToastSpec {
            kind: SteamToastKind::FriendStatus {
                display_name_redacted: "Alice_Secret".to_string(),
                status_text: "正在玩 秘密测试版".to_string(),
            },
            elapsed_ms: 1000,
            duration_ms: 4000,
            hide_preview: false,
        };

        let (_, title_visible, body_visible) = toast.resolved_copy();
        assert_eq!(title_visible, "Alice_Secret");
        assert_eq!(body_visible, "正在玩 秘密测试版");

        toast.hide_preview = true;
        let (_, title_hidden, body_hidden) = toast.resolved_copy();
        assert_eq!(title_hidden, i18n::t!("Friend notification"));
        assert_eq!(body_hidden, i18n::t!("Notification content hidden"));
        assert!(!REDACTED_FRIEND_TITLE.is_empty());
        assert!(!REDACTED_FRIEND_BODY.is_empty());
        assert!(!title_hidden.contains("Alice_Secret"));
        assert!(!body_hidden.contains("秘密测试版"));
    }

    #[test]
    fn system_feedback_toast_never_redacted_and_never_uses_friends_tag() {
        for hide_preview in [false, true] {
            let toast = SteamToastSpec {
                kind: SteamToastKind::SystemFeedback {
                    title: "Screenshot saved".to_string(),
                    subtitle: "TUNIC".to_string(),
                },
                elapsed_ms: 1000,
                duration_ms: 4000,
                hide_preview,
            };
            assert!(!toast.is_rare_achievement());
            assert_eq!(toast_border_color(&toast), COLOR_BORDER_SUBTLE);
            let (tag, title, subtitle) = toast.resolved_copy();
            assert_eq!(tag, i18n::t!("Notifications"));
            assert_ne!(tag, i18n::t!("Friends"));
            assert_ne!(tag, "好友");
            assert_eq!(title, "Screenshot saved");
            assert_eq!(subtitle, "TUNIC");
        }

        let empty_title = SteamToastSpec {
            kind: SteamToastKind::SystemFeedback {
                title: "   ".to_string(),
                subtitle: "Clip saved locally".to_string(),
            },
            elapsed_ms: 1000,
            duration_ms: 4000,
            hide_preview: true,
        };
        let (tag, title, subtitle) = empty_title.resolved_copy();
        assert_eq!(tag, i18n::t!("Notifications"));
        assert_eq!(title, i18n::t!("Notifications"));
        assert_eq!(subtitle, "Clip saved locally");

        // Exercise paint_steam_toast with SystemFeedback (icons::BELL badge).
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let vp = viewport(1280.0, 720.0);
        let raw = egui::RawInput {
            screen_rect: Some(vp),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let painted = paint_steam_toast(ui.painter(), vp, &empty_title);
            assert!(painted.is_some());
        });
        textures.finish(&mut out);
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn chord_captions_reflow_on_measured_content_not_viewport_ids() {
        assert!(!chord_needs_caption_row(300.0, 60.0, 100.0, 28.0, 80.0, 14.0));
        assert!(chord_needs_caption_row(300.0, 60.0, 100.0, 28.0, 240.0, 14.0));
        assert!(!chord_needs_caption_row(300.0, 36.0, 100.0, 28.0, 240.0, 14.0));
    }

    #[test]
    fn chord_sheet_geometry_across_viewports() {
        let viewports = [
            ("1080p@150%", viewport(1280.0, 720.0), 2usize),
            ("800p@100%", viewport(1280.0, 800.0), 2usize),
            ("tiny-360x280", viewport(360.0, 280.0), 1usize),
            ("tiny-200x160", viewport(200.0, 160.0), 1usize),
        ];

        let xbox_chords = guide_chords_for_family(paint::GlyphFamily::Xbox);
        for (name, vp, expected_cols) in viewports {
            let layout = compute_chord_sheet_layout_with_entries(vp, &xbox_chords);
            assert_eq!(layout.columns, expected_cols, "{name} column count");
            assert_non_negative(layout.modal_rect, name);
            assert_inside(layout.modal_rect, vp, name);
            assert!((layout.modal_rect.center().x - vp.center().x).abs() < 0.01);
            assert!((layout.modal_rect.center().y - vp.center().y).abs() < 0.01);

            assert_eq!(layout.cells.len(), 8);
            let mut all_rects = vec![layout.header_rect, layout.footer_rect];
            for cell in &layout.cells {
                assert_non_negative(cell.rect, name);
                assert_inside(cell.rect, layout.modal_rect, name);
                all_rects.push(cell.rect);
            }

            for i in 0..all_rects.len() {
                for j in (i + 1)..all_rects.len() {
                    assert!(
                        !rects_overlap_strict(all_rects[i], all_rects[j]),
                        "{name}: rects {i} ({:?}) and {j} ({:?}) overlap",
                        all_rects[i],
                        all_rects[j]
                    );
                }
            }
        }

        // Verify all required SteamOS hold-Guide chords are present.
        let keys: Vec<&str> = xbox_chords.iter().map(|c| c.key_glyph).collect();
        assert_eq!(keys, vec!["A", "X", "RB", "Select", "LB", "D-pad", "Start", "Hold B"]);
    }

    #[test]
    fn calibrated_sp_css_palette_tokens() {
        assert_eq!(COLOR_SCRIM_BASE, SpPalette::GREYNEUTRAL_2);
        assert_eq!(COLOR_PANEL_BG, SpPalette::GREYNEUTRAL_6);
        assert_eq!(COLOR_SURFACE_ELEVATED, SpPalette::GREYNEUTRAL_7);
        assert_eq!(COLOR_STEAM_BLUE, SpPalette::BLUE_8);
        assert_eq!(COLOR_FOCUS_WHITE, SpPalette::FOCUS_BG);
        assert_eq!(COLOR_TEXT_ON_FOCUS, SpPalette::FOCUS_INK);
        assert_eq!(COLOR_TEXT_PRIMARY, SpPalette::HIGH_EMPHASIS);
        assert_eq!(COLOR_TEXT_SECONDARY, SpPalette::GREYNEUTRAL_12);
        assert_eq!(COLOR_DANGER, SpPalette::DANGER);
        assert_eq!(COLOR_RARE_GOLD, SpPalette::AMBER_BRIGHT);
        assert_eq!(COLOR_BORDER_SUBTLE, SpPalette::GREYNEUTRAL_8);
    }

    #[test]
    fn w40_chord_sheet_without_live_replay_has_no_save_key() {
        let family = paint::GlyphFamily::Xbox;
        let unavailable = displayed_guide_chords(family, false, GuideScreenshotHint::Unavailable);
        let available = displayed_guide_chords(family, true, GuideScreenshotHint::Unavailable);
        assert!(unavailable.iter().all(|entry| entry.action_label != "Save 30s clip"));
        assert_eq!(unavailable[3].key_glyph, "");
        assert_eq!(available[3].key_glyph, family.select_glyph());
        assert_eq!(available[3].action_label, "Save 30s clip");
        for i in [0, 1, 2, 4, 5, 6, 7] {
            assert_eq!(unavailable[i], available[i]);
        }
    }

    #[test]
    fn w52_screenshot_disclosure_keeps_replay_independent_and_preserves_geometry() {
        for family in [
            paint::GlyphFamily::Xbox,
            paint::GlyphFamily::Nintendo,
            paint::GlyphFamily::PlayStation,
            paint::GlyphFamily::SteamDeck,
            paint::GlyphFamily::Keyboard,
        ] {
            let original = guide_chords_for_family(family);
            for replay in [false, true] {
                let blocked = displayed_guide_chords(family, replay, GuideScreenshotHint::Unavailable);
                let reference = displayed_guide_chords(family, replay, GuideScreenshotHint::ReturnToGame);
                assert_eq!(blocked[SCREENSHOT_CHORD_INDEX].key_glyph, "");
                assert_eq!(blocked[SCREENSHOT_CHORD_INDEX].action_label, "Screenshot");
                assert_eq!(reference[SCREENSHOT_CHORD_INDEX], original[SCREENSHOT_CHORD_INDEX]);
                assert_eq!(reference[3].key_glyph.is_empty(), !replay);
                for index in [0, 1, 3, 4, 5, 6, 7] {
                    assert_eq!(blocked[index], reference[index]);
                }
                for (width, height) in [(1280.0, 800.0), (800.0, 450.0), (640.0, 360.0)] {
                    for scale in [1.0, 1.25, 1.42, 1.5] {
                        let view = viewport(width / scale, height / scale);
                        let a = compute_chord_sheet_layout_with_entries(view, &blocked);
                        let b = compute_chord_sheet_layout_with_entries(view, &reference);
                        assert_eq!(a.cells.len(), b.cells.len());
                        for (hidden, shown) in a.cells.iter().zip(&b.cells) {
                            assert_eq!(hidden.rect, shown.rect);
                            assert!(view.contains_rect(hidden.rect));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w52_screenshot_painter_only_draws_a_chord_with_the_return_caption() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        // Register the painter's named weights without probing installed fonts.
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [ui::theme::medium(), ui::theme::bold()] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        let view = viewport(1280.0, 800.0);
        for hint in [GuideScreenshotHint::Unavailable, GuideScreenshotHint::ReturnToGame] {
            let mut rect = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                let focused = ui.ctx().memory(|m| m.focused());
                let layout = paint_chord_sheet_for_family(
                    ui.painter(), view, 1.0, paint::GlyphFamily::Xbox, true, hint,
                );
                rect = Some(layout.cells[SCREENSHOT_CHORD_INDEX].rect);
                assert_eq!(ui.ctx().memory(|m| m.focused()), focused);
            });
            textures.finish(&mut out);
            let rect = rect.expect("screenshot row painted");
            let texts: Vec<&str> = out.shapes.iter()
                .filter(|shape| rect.contains_rect(shape.clip_rect) && shape.clip_rect.is_positive())
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                }).collect();
            let (caption, glyph) = match hint {
                GuideScreenshotHint::Unavailable =>
                    (format!("{}: {}", i18n::t!("Screenshot"), i18n::t!("Unavailable")), false),
                GuideScreenshotHint::ReturnToGame =>
                    (format!("{}: {}", i18n::t!("Return to game"), i18n::t!("Screenshot")), true),
            };
            assert!(texts.contains(&caption.as_str()), "{texts:?}");
            assert_eq!(texts.contains(&paint::GlyphFamily::Xbox.shoulder_glyphs().1), glyph);
            assert_eq!(texts.contains(&"+"), glyph);
            assert!(!texts.contains(&i18n::t!("Screenshot")));
        }
    }

    #[test]
    fn guide_chords_for_family_adapts_save_clip_and_face_buttons() {
        let xbox = guide_chords_for_family(paint::GlyphFamily::Xbox);
        assert_eq!(xbox[0].key_glyph, "A");
        assert_eq!(xbox[3].key_glyph, "Select");
        assert_eq!(xbox[3].action_label, "Save 30s clip");

        let nintendo = guide_chords_for_family(paint::GlyphFamily::Nintendo);
        assert_eq!(nintendo[0].key_glyph, "B");
        assert_eq!(nintendo[1].key_glyph, "Y");
        assert_eq!(nintendo[2].key_glyph, "R");
        assert_eq!(nintendo[3].key_glyph, "-");
        assert_eq!(nintendo[3].action_label, "Save 30s clip");
        assert_eq!(nintendo[7].key_glyph, "Hold A");

        let ps = guide_chords_for_family(paint::GlyphFamily::PlayStation);
        assert_eq!(ps[0].key_glyph, "×");
        assert_eq!(ps[1].key_glyph, "□");
        assert_eq!(ps[2].key_glyph, "R1");
        assert_eq!(ps[3].key_glyph, "Share");
        assert_eq!(ps[3].action_label, "Save 30s clip");
        assert_eq!(ps[7].key_glyph, "Hold ○");
    }

    #[test]
    fn chord_keys_use_the_requested_locale_and_leave_glyphs_unchanged() {
        use i18n::Lang::*;
        for (lang, dpad, select, hold) in [
            (Spanish, "Cruceta", "Botón Seleccionar", "Mantener ○"),
            (French, "Croix directionnelle", "Touche de sélection", "Maintenir ○"),
            (Russian, "Крестовина", "Кнопка выбора", "Удерживать ○"),
        ] {
            assert_eq!(localized_chord_key_for_lang("D-pad", lang), dpad);
            assert_eq!(localized_chord_key_for_lang("Select", lang), select);
            assert_eq!(localized_chord_key_for_lang("Hold ○", lang), hold);
            assert_eq!(localized_chord_key_for_lang("R1", lang), "R1");
        }
    }

    #[test]
    fn localized_chord_copy_covers_all_families_in_en_and_zh() {
        let families = [
            (
                paint::GlyphFamily::Xbox,
                ["A", "X", "RB", "Select", "LB", "D-pad", "Start", "Hold B"],
                ["A", "X", "RB", "选择键", "LB", "十字键", "开始键", "长按 B"],
            ),
            (
                paint::GlyphFamily::SteamDeck,
                ["A", "X", "RB", "View", "LB", "D-pad", "Menu", "Hold B"],
                ["A", "X", "RB", "视图键", "LB", "十字键", "菜单键", "长按 B"],
            ),
            (
                paint::GlyphFamily::Nintendo,
                ["B", "Y", "R", "-", "L", "D-pad", "+", "Hold A"],
                ["B", "Y", "R", "-", "L", "十字键", "+", "长按 A"],
            ),
            (
                paint::GlyphFamily::PlayStation,
                ["×", "□", "R1", "Share", "L1", "D-pad", "Options", "Hold ○"],
                ["×", "□", "R1", "分享键", "L1", "十字键", "选项键", "长按 ○"],
            ),
            (
                paint::GlyphFamily::Keyboard,
                ["Enter", "/", "E", "Tab", "Q", "D-pad", "M", "Hold Esc"],
                ["Enter", "/", "E", "Tab", "Q", "十字键", "M", "长按 Esc"],
            ),
        ];

        for (family, expected_en, expected_zh) in families {
            let entries = guide_chords_for_family(family);
            for (idx, entry) in entries.iter().enumerate() {
                assert_eq!(entry.key_glyph, expected_en[idx], "{family:?} raw key[{idx}]");
                assert_eq!(
                    localized_chord_key(entry.key_glyph, true),
                    expected_zh[idx],
                    "{family:?} zh key[{idx}]"
                );
                let (key, action) = localized_chord_copy(entry);
                assert!(!key.is_empty(), "{family:?} localized key[{idx}]");
                assert!(!action.is_empty(), "{family:?} localized action[{idx}]");
            }
            // In EN mode (zh_cn = false), non-i18n family labels stay in English.
            for (idx, entry) in entries.iter().enumerate() {
                if !matches!(entry.key_glyph, "D-pad" | "Hold B") {
                    assert_eq!(
                        localized_chord_key(entry.key_glyph, false),
                        expected_en[idx],
                        "{family:?} en key[{idx}]"
                    );
                }
            }
        }
    }
}
