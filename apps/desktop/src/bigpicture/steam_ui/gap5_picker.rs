//! Measured centered option sheets for controller, compatibility and settings. IDs and labels come from
//! the live caller, not from a captured game, user or tool installation.
use std::sync::Arc;

use super::{
    gap5_geometry::{self, Menu},
    primitives::{self, SpDropdownOutcome},
};
use crate::bigpicture::{
    BigPicture,
    focus::{Focus, Place},
    paint,
};
use egui::{
    Align2, Color32, CornerRadius, FontId, Galley, Id, Painter, Pos2, Rect, Stroke, StrokeKind, Ui,
    text::LayoutJob, pos2, vec2,
};
use i18n::t;
use ui::{icons, widgets as w};

// This is also the legacy Library portrait admission gate, not the
// measure/fit policy of the option renderer. Keep that admission unchanged.
pub(crate) fn unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32) -> Option<f32> {
    if !bp.is_steam_skin() || bp.in_game() { return None; }
    let a = bp.settings.ensure_accessibility_loaded();
    super::settings_paint::publish_native_text_scale(ui.ctx(), a.ui_text_scale_pct);
    if a.high_contrast || a.ui_text_scale_pct > 100 { return None; }
    let u = super::gap14::reference(view, ui.ctx().pixels_per_point(), scale, true)?
        .min(view.width()/752.0).min(view.height()/178.0);
    (u*91.0 >= paint::MIN_HIT_TARGET_PX).then_some(u)
}

/// Layout unit for real option sheets, independent of the legacy portrait
/// and paired-board admission gates. The adaptive renderer owns the actual
/// clipping, minimum target height and scrolling at this scale.
pub(crate) fn adaptive_unit(view: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    if view.is_finite() && view.width() > 0.0 {
        (view.width() / 1920.0).clamp(0.5 * s, s / 1.5)
    } else {
        0.5 * s
    }
}

/// The legacy Gap4 board is not the scrollable option sheet.
pub(crate) fn gap4_unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32) -> Option<f32> {
    let u = unit(bp, ui, view, scale)?;
    let screen = ui.ctx().content_rect();
    let live_contrast = ui.ctx().data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    (!live_contrast && bp.settings.ensure_accessibility_loaded().ui_text_scale_pct == 100
        && screen.is_finite() && screen.width() >= 760.0*u && screen.height() >= 420.0*u).then_some(u)
}

#[derive(Clone, Copy, Debug)]
struct PickerAccess {
    contrast: bool,
    text_pct: u8,
}
impl PickerAccess {
    fn from_ui(ui: &Ui) -> Self {
        Self {
            contrast: ui.ctx().data(|d| d.get_temp(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)),
            // Native text T must not use the combined view/Decky scale.
            text_pct: super::settings_paint::native_text_scale_pct(ui.ctx()),
        }
    }
}

#[derive(Clone, Copy)]
struct ScrollDrag {
    start: Pos2,
    last_y: f32,
    dragging: bool,
}

#[derive(Clone, PartialEq)]
struct PickerGeometry {
    clip: Rect,
    body: Rect,
    row_heights: Vec<f32>,
    pixels_per_point: f32,
}

#[derive(Clone, Default)]
struct PickerState {
    active: Option<usize>,
    offset: f32,
    geometry: Option<PickerGeometry>,
    options: Option<Id>,
    frame: Option<u64>,
    reflow_frame: Option<u64>,
    retired_contact: Option<u64>,
    reveal: bool,
    drag: Option<ScrollDrag>,
}

impl PickerState {
    fn observe(
        &mut self, frame: u64, geometry: PickerGeometry, options: Id, contact: bool,
    ) -> (bool, bool, bool) {
        let first = self.frame.is_none_or(|last| frame.saturating_sub(last) > 1);
        let changed = self.geometry.as_ref().is_some_and(|old| old != &geometry)
            || self.options.is_some_and(|old| old != options);
        if changed || first {
            self.reflow_frame = Some(frame);
            self.drag = None;
        }
        let reflow = self.reflow_frame == Some(frame);
        if contact && (reflow || self.retired_contact.is_some()) {
            self.retired_contact = Some(frame);
        } else if !contact && self.retired_contact != Some(frame) {
            // Another layout pass may not replay the pointer edge. Demand a
            // distinct neutral frame before the next independent contact.
            self.retired_contact = None;
        }
        let new_frame = self.frame != Some(frame);
        self.frame = Some(frame);
        self.geometry = Some(geometry);
        self.options = Some(options);
        (new_frame, reflow, self.retired_contact.is_some())
    }

    /// Track the gesture only if it started in the scroll body. The release of
    /// a drag (including a release back over its starting row) is never a pick.
    fn drag_delta(
        &mut self, body: Rect, pos: Option<Pos2>, pressed: bool, down: bool, released: bool,
    ) -> (f32, bool) {
        if pressed {
            self.drag = pos.filter(|pt| body.contains(*pt)).map(|start| ScrollDrag {
                start,
                last_y: start.y,
                dragging: false,
            });
        }
        let mut delta = 0.0;
        let mut suppress = false;
        if let Some(drag) = &mut self.drag {
            if (down || released) && let Some(pt) = pos {
                drag.dragging |= (pt - drag.start).length() > 8.0;
                if drag.dragging {
                    delta = pt.y - drag.last_y;
                    drag.last_y = pt.y;
                }
            }
            suppress = drag.dragging;
        }
        if released || !down {
            self.drag = None;
        }
        (delta, suppress)
    }
}

#[derive(Clone, Copy)]
struct PickerColors {
    base: Color32,
    selected: Color32,
    focus: Color32,
    ink: Color32,
    focus_ink: Color32,
    edge: Color32,
}

impl PickerColors {
    fn new(high_contrast: bool) -> Self {
        if high_contrast {
            Self {
                base: Color32::BLACK,
                selected: Color32::from_rgb(25, 45, 72),
                focus: Color32::WHITE,
                ink: Color32::WHITE,
                focus_ink: Color32::BLACK,
                edge: Color32::WHITE,
            }
        } else {
            Self {
                base: Color32::from_rgb(35, 38, 46),
                selected: Color32::from_rgb(61, 68, 80),
                focus: Color32::WHITE,
                ink: Color32::from_rgb(220, 222, 223),
                focus_ink: Color32::from_rgb(14, 20, 27),
                edge: Color32::from_rgb(113, 120, 135),
            }
        }
    }
}

fn wrapped_label(p: &Painter, label: &str, font: FontId, width: f32, max_rows: usize) -> Arc<Galley> {
    let mut job = LayoutJob::simple(label.to_owned(), font, Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.max_rows = max_rows;
    job.wrap.overflow_character = Some('\u{2026}');
    p.layout_job(job)
}

struct OptionRow {
    galley: Arc<Galley>,
    left: f32,
    height: f32,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn show(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, menu: Menu, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32,
) -> SpDropdownOutcome {
    // Menu::Resolution also supplies row metrics for the right-trackpad picker.
    // Do not label that existing call as Resolution; its owner can name the
    // action explicitly via show_with_title.
    let title = match menu {
        Menu::Gyro => t!("Gyro behavior"),
        Menu::Proton => t!("Compatibility tool"),
        Menu::Language => t!("Language"),
        Menu::Resolution => t!("Options"),
    };
    show_with_title(ui, focus, screen, id, menu, options, selected, unit, scale, title)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn show_with_title(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, menu: Menu, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32, title: &str,
) -> SpDropdownOutcome {
    show_catalog(ui, focus, screen, id, menu, options, selected, unit, scale, title, None, None)
}

/// The actual parent catalogue distinguishes navigation and dismissal from
/// selectable values. Child catalogues pass neither row; generic callers keep
/// their established appearance and semantics through show_with_title.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_catalog(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, menu: Menu, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32, title: &str,
    submenu: Option<usize>, cancel: Option<usize>,
) -> SpDropdownOutcome {
    let state_key = id.with("picker-state");
    let terminal_key = id.with("picker-terminal-frame");
    let frame = ui.ctx().cumulative_frame_nr();
    if ui.ctx().data(|d| d.get_temp::<u64>(terminal_key)) == Some(frame) {
        // A repeated egui pass must not emit another Back/selection.
        focus.take_press();
        return SpDropdownOutcome::Open;
    }
    let finish = || ui.ctx().data_mut(|d| {
        d.remove::<PickerState>(state_key);
        d.insert_temp(terminal_key, frame);
    });
    let min_hit = paint::MIN_HIT_TARGET_PX;
    let screen = screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    let access = PickerAccess::from_ui(ui);
    let Some(metrics) = gap5_geometry::picker_metrics(
        menu, screen.width(), screen.height(), unit, access.text_pct, min_hit,
    ).filter(|_| !options.is_empty() && primitives::rect_is_finite(screen))
    else {
        focus.take_press();
        finish();
        return SpDropdownOutcome::Cancelled;
    };
    let colors = PickerColors::new(access.contrast);
    let n = options.len();
    let p = ui.painter();
    let pad = metrics.padding;
    let mut font = w::font_medium(metrics.font_size);
    let line_height = |font: &FontId| {
        p.layout_no_wrap("Mg".into(), font.clone(), Color32::WHITE).size().y.max(1.0)
    };
    if line_height(&font) + 2.0 > metrics.max_height {
        // Physical limit: reduce only when there isn't room for one line,
        // not merely because the sheet became narrow.
        font.size *= (metrics.max_height - 2.0) / line_height(&font);
    }
    let check_size = (24.0 * unit).max(14.0).min(metrics.width * 0.17);
    // The reference sheet has no extra heading. Adaptive/contrast variants
    // get a consistent, non-selectable title above the scrolling options.
    let title_galley = ((metrics.compact || access.contrast || access.text_pct > 100)
        && !title.is_empty()).then(|| {
        wrapped_label(p, title, font.clone(), metrics.width - 2.0 * pad, 1)
    });
    let line_h = line_height(&font);
    let title_galley = title_galley.filter(|g| {
        metrics.max_height - (g.size().y + pad) >= min_hit.max(line_h + 2.0)
    });
    let title_height = title_galley.as_ref().map_or(0.0, |g| g.size().y + pad);
    let max_view_height = metrics.max_height - title_height;
    let y_pad = (pad * 0.32).max(1.0).min(((max_view_height - line_h) * 0.5).max(1.0));
    // Use the actual vertical budget instead of truncating a real option
    // at four lines when a short list can show the rest of its identity.
    let max_lines = (((max_view_height - 2.0 * y_pad) / line_h).floor() as usize).max(1);
    let rows: Vec<_> = options.iter().enumerate().map(|(i, label)| {
        let left = if menu == Menu::Gyro && i > 0 && i + 1 < n {
            (99.0 * unit).min(metrics.width * 0.20).max(pad)
        } else { pad };
        let text_width = metrics.width - left - pad - check_size - pad * 0.4;
        let galley = wrapped_label(p, label, font.clone(), text_width, max_lines);
        OptionRow {
            height: gap5_geometry::picker_row_height(
                menu.height(i, n) * unit, galley.size().y, y_pad, min_hit, max_view_height,
            ),
            galley,
            left,
        }
    }).collect();

    let total: f32 = rows.iter().map(|row| row.height).sum();
    let view_height = total.min(max_view_height);
    let card = Rect::from_center_size(screen.center(), vec2(metrics.width, title_height + view_height));
    let body = Rect::from_min_max(pos2(card.left(), card.top() + title_height), card.max);
    let shell = primitives::sp_modal_shell(ui, screen, card, 1.0, None, scale);
    let chrome = p.with_clip_rect(card);
    chrome.rect_filled(card, CornerRadius::ZERO, colors.base);
    if let Some(galley) = title_galley {
        paint::line_galley(&chrome, pos2(card.left() + pad, card.top() + title_height * 0.5),
            Align2::LEFT_CENTER, title, galley, colors.ink);
        chrome.hline(card.x_range(), body.top(), Stroke::new(1.0, colors.edge));
        let title_rect = Rect::from_min_max(card.min, pos2(card.right(), body.top()));
        ui.interact(title_rect, id.with("title"), egui::Sense::hover()).widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), title)
        });
    }

    let row_id = |i: usize| id.with(i);
    let existing = focus.current.and_then(|cur| (0..n).find(|&i| row_id(i) == cur));
    let mut state: PickerState = existing.and_then(|_| ui.ctx().data(|d| d.get_temp(state_key)))
        .unwrap_or_default();
    let option_snapshot = Id::new((options, selected, submenu, cancel));
    let replaced = state.options.is_some_and(|old| old != option_snapshot);
    let active = existing.filter(|_| !replaced).or(selected.filter(|&i| i < n)).unwrap_or(0);
    focus.current = Some(row_id(active));
    if replaced {
        state.active = None;
        state.offset = 0.0;
        focus.by_pointer = false;
    }
    focus.hide_ring();
    let (wheel, position, pressed, down, released, contact, escape) = ui.input(|i| {
        let wheel = if i.pointer.hover_pos().is_some_and(|pt| body.contains(pt)) {
            i.smooth_scroll_delta.y
        } else { 0.0 };
        let pressed = i.pointer.primary_pressed();
        let down = i.pointer.primary_down();
        let released = i.pointer.primary_released();
        let contact = pressed || down || released
            || i.events.iter().any(|event| matches!(event, egui::Event::Touch { .. }));
        (wheel, i.pointer.interact_pos(), pressed, down, released, contact,
            i.key_pressed(egui::Key::Escape))
    });
    let geometry = PickerGeometry {
        clip: screen,
        body,
        row_heights: rows.iter().map(|row| row.height).collect(),
        pixels_per_point: ui.ctx().pixels_per_point(),
    };
    let (new_frame, reflow, retired) = state.observe(frame, geometry, option_snapshot, contact);
    let (drag, scrolling) = if new_frame && !retired {
        state.drag_delta(body, position, pressed, down, released)
    } else {
        (0.0, state.drag.is_some_and(|drag| drag.dragging))
    };
    if reflow || !new_frame || focus.moved || focus.last_dir.is_some() || escape {
        focus.take_press();
    }
    if reflow || retired || !new_frame || escape {
        // Keep today's geometry registered for the next genuine press, but
        // don't let a contact from a different rectangle move or choose focus.
        focus.retire_drawer_pointer_for_repaint();
    }
    let previous = Some((if !reflow && !state.reveal {
        state.active.unwrap_or(usize::MAX)
    } else { usize::MAX }, state.offset));
    let above = rows[..active].iter().map(|row| row.height).sum();
    let offset = gap5_geometry::scroll(previous, active, above, above + rows[active].height,
        body.height(), total, if new_frame && !reflow && !retired { wheel + drag } else { 0.0 });
    state.reveal = false;
    let p = p.with_clip_rect(body);
    let mut y = body.top() - offset;
    let mut picked = None;
    let mut rects = Vec::with_capacity(n);
    for (i, (label, row)) in options.iter().zip(&rows).enumerate() {
        let rect = Rect::from_min_size(pos2(body.left(), y), vec2(body.width(), row.height));
        rects.push(rect);
        y += row.height;
        let visible = rect.intersect(body);
        let target_fits = visible.is_positive() && visible.height() + 0.01 >= min_hit;
        // Keep all IDs in the controller's order, but give pointer input only
        // to a real-sized visible target, never to clipped slivers or drags.
        let hit = focus.item(ui, row_id(i), rect,
            if target_fits && !scrolling { body } else { Rect::NOTHING }, Place::Page);
        if let Some(response) = &hit.response {
            response.widget_info(|| egui::WidgetInfo::selected(
                if submenu == Some(i) || cancel == Some(i) { egui::WidgetType::Button }
                else { egui::WidgetType::RadioButton },
                ui.is_enabled(), selected == Some(i), *label,
            ));
        }
        if hit.activated && !scrolling {
            let pointer_pick = hit.response.as_ref().is_some_and(|response| response.clicked());
            let fully_revealed = rect.top() + 0.01 >= body.top()
                && rect.bottom() - 0.01 <= body.bottom();
            if target_fits && (pointer_pick || fully_revealed) {
                picked = Some(i);
            } else {
                // A partly visible multiline option can still expose a real
                // pointer target, but confirm must first reveal its full label.
                state.reveal = true;
                ui.ctx().request_repaint();
            }
        }
    }
    // A hover may move Focus while registering the rows. Paint only the
    // resolved focus ID so a pointer crossing cannot highlight two rows.
    for (i, ((label, row), rect)) in options.iter().zip(rows).zip(rects).enumerate() {
        let visible = rect.intersect(body);
        if !visible.is_positive() { continue; }
        let checked = selected == Some(i);
        let focused = focus.current == Some(row_id(i));
        let ink = if focused { colors.focus_ink } else { colors.ink };
        if focused {
            p.rect_filled(rect, 0, colors.focus);
        } else if checked {
            p.rect_filled(rect, 0, colors.selected);
        }
        let label_painter = p.with_clip_rect(visible);
        paint::line_galley(&label_painter, pos2(rect.left() + row.left, rect.center().y), Align2::LEFT_CENTER,
            label, row.galley, ink);
        if submenu == Some(i) {
            // Navigation-only, even when selectedWithin is true. Leave the
            // separate real value check to the chosen child entry.
            let center = pos2(rect.right() - pad - check_size * 0.25, rect.center().y);
            let half = check_size * 0.22;
            let tip = center + vec2(half, 0.0);
            let stroke = Stroke::new((unit * 2.5).max(1.0), ink);
            label_painter.line_segment([center + vec2(-half, -half), tip], stroke);
            label_painter.line_segment([tip, center + vec2(-half, half)], stroke);
        } else if checked {
            p.text(pos2(rect.right() - pad, rect.center().y), Align2::RIGHT_CENTER,
                icons::CHECK, w::font(check_size), ink);
        }
        if cancel == Some(i) {
            // The separator belongs to the root dismissal row, not an extra
            // focusable item. Use the same clipped row bounds as its hit.
            label_painter.hline(rect.x_range(), rect.top(),
                Stroke::new((unit * 3.0).max(1.0), if access.contrast { colors.edge } else { Color32::BLACK }));
        }
    }
    if total > body.height() + 0.5 {
        let h = (body.height() * body.height() / total).clamp(12.0_f32.min(body.height()), body.height());
        let top = body.top() + (body.height() - h) * offset / (total - body.height());
        let right = body.right() - 2.0;
        let thumb = Rect::from_min_size(pos2(right - 3.0, top), vec2(3.0, h));
        p.rect_filled(thumb, 1, colors.edge);
    }
    if access.contrast {
        chrome.rect_stroke(card, 0, Stroke::new(1.0, colors.edge), StrokeKind::Inside);
    }
    let closed = (new_frame && !reflow && !retired && !scrolling && shell.dismissed_outside)
        || (new_frame && escape);
    if closed || picked.is_some() {
        finish();
    } else {
        state.offset = offset;
        state.active = focus.current.and_then(|cur| (0..n).find(|&i| row_id(i) == cur));
        ui.ctx().data_mut(|d| d.insert_temp(state_key, state));
    }
    if closed { SpDropdownOutcome::Cancelled }
    else if let Some(i) = picked { SpDropdownOutcome::Selected(i) }
    else { SpDropdownOutcome::Open }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_medium(30.0).family, fallback);
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn w194_picker_opens_on_saved_tool_and_accepts_only_explicit_input() {
        let ctx=test_context();
        let mut focus=Focus::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1920.,1080.));
        let key=Id::unique(("fixture-picker",7u32));
        let rows=["Auto","Tool A","Tool B","Cancel"];
        let mut frame=|active:Option<usize>,press:bool,events:Vec<egui::Event>| {
            let mut result=SpDropdownOutcome::Open;
            let mut frame_output=ctx.run_ui(egui::RawInput { screen_rect:Some(screen),events,..Default::default() }, |ui| {
                if let Some(i)=active { focus.current=Some(key.with(i)); }
                focus.begin(ui,None,press);
                result=show(ui,&mut focus,screen,key,Menu::Proton,&rows,Some(1),1.,1.8);
            });
            frame_output.textures_delta.clear();
            (result,focus.current)
        };
        assert_eq!(frame(None,false,vec![]),(SpDropdownOutcome::Open,Some(key.with(1usize))));
        assert_eq!(frame(Some(2),true,vec![]).0,SpDropdownOutcome::Selected(2));
        let escape=egui::Event::Key {key:egui::Key::Escape,physical_key:None,pressed:true,
            repeat:false,modifiers:egui::Modifiers::NONE};
        assert_eq!(frame(None,false,vec![escape]).0,SpDropdownOutcome::Cancelled);
    }

    #[allow(clippy::too_many_arguments)]
    fn picker_frame(
        ctx: &egui::Context, focus: &mut Focus, screen: Rect, key: Id, menu: Menu, rows: &[&str],
        dir: Option<crate::bigpicture::focus::Dir>, a: bool, events: Vec<egui::Event>,
    ) -> SpDropdownOutcome {
        let mut result = SpDropdownOutcome::Cancelled;
        let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            focus.begin_drawer(ui, dir, a, |_| false, false);
            result = show(ui, focus, screen, key, menu, rows, Some(0), 1.0, 1.42);
        });
        // This fixture inspects the UI results, but has no texture renderer.
        frame_output.textures_delta.clear();
        result
    }

    #[test]
    fn w07_picker_large_contrast_wraps_labels_and_distinguishes_focus() {
        let ctx = egui::Context::default();
        ctx.data_mut(|data| {
            data.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true);
            data.insert_temp(Id::unique(super::super::settings_paint::NATIVE_TEXT_SCALE_KEY), 150u8);
        });
        let mut frame_output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let style = PickerAccess::from_ui(ui);
            let colors = PickerColors::new(style.contrast);
            let name = "A compatibility tool with a very long translated name";
            let font = FontId::proportional(27.0);
            let galley = wrapped_label(ui.painter(), name, font, 145.0, 4);
            assert_eq!(style.text_pct, 150);
            assert_ne!(colors.selected, colors.base);
            assert_ne!(colors.selected, colors.focus);
            assert_eq!((colors.ink, colors.focus_ink), (Color32::WHITE, Color32::BLACK));
            assert!(galley.rows.len() > 1);
            assert!(galley.size().x <= 146.0);
            assert!(galley.rows.len() <= 4);
        });
        frame_output.textures_delta.clear();
    }

    #[test]
    fn w07_picker_compact_controller_end_select_and_escape() {
        use crate::bigpicture::focus::Dir;
        let rows = ["Auto", "Game resolution one", "Tool two", "Tool three",
            "Tool four", "Tool five", "End option", "Cancel"];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(285.0, 198.0));
        for menu in [Menu::Gyro, Menu::Proton, Menu::Language, Menu::Resolution] {
            let ctx = test_context();
            super::super::settings_paint::publish_native_text_scale(&ctx, 150);
            let mut focus = Focus::default();
            let origin = Id::unique("source control");
            let key = origin.with("option sheet");
            focus.current = Some(origin);
            assert_eq!(picker_frame(&ctx, &mut focus, screen, key, menu, &rows, None, false, vec![]), SpDropdownOutcome::Open);
            assert_eq!(focus.current, Some(key.with(0usize)));
            for i in 1..rows.len() - 1 {
                assert_eq!(picker_frame(&ctx, &mut focus, screen, key, menu, &rows, Some(Dir::Down), false, vec![]), SpDropdownOutcome::Open);
                assert_eq!(focus.current, Some(key.with(i)));
            }
            let scrolled: PickerState = ctx.data(|d| d.get_temp(key.with("picker-state"))).unwrap();
            assert!(scrolled.offset > 0.0);
            assert_eq!(picker_frame(&ctx, &mut focus, screen, key, menu, &rows, None, true, vec![]),
                SpDropdownOutcome::Selected(rows.len() - 2));
            assert!(ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).is_none());
            // Parent routes restore the real row. Re-entering from that row
            // must not keep the prior menu focus or scroll offset.
            focus.current = Some(origin);
            assert_eq!(picker_frame(&ctx, &mut focus, screen, key, menu, &rows, None, false, vec![]), SpDropdownOutcome::Open);
            assert_eq!(focus.current, Some(key.with(0usize)));
            let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
            assert_eq!(picker_frame(&ctx, &mut focus, screen, key, menu, &rows, None, true, vec![escape]), SpDropdownOutcome::Cancelled);
        }
    }

    #[test]
    fn w52_picker_frames_retire_contacts_on_shift_and_equal_total_row_reflow() {
        let clip = Rect::from_min_size(pos2(35.0, 22.0), vec2(310.0, 185.0));
        let geometry = |clip: Rect, rows, ppp| PickerGeometry {
            clip,
            body: clip.shrink(4.0),
            row_heights: rows,
            pixels_per_point: ppp,
        };
        let stamp = Id::new("same native options");
        let mut state = PickerState::default();
        let first = geometry(clip, vec![78.0, 98.0], 1.0);
        assert_eq!(state.observe(0, first.clone(), stamp, false), (true, true, false));
        assert_eq!(state.observe(1, first, stamp, true), (true, false, false));
        let relocated = geometry(clip.translate(vec2(74.0, 0.0)), vec![78.0, 98.0], 1.0);
        assert_eq!(state.observe(2, relocated.clone(), stamp, true), (true, true, true));
        assert_eq!(state.observe(2, relocated.clone(), stamp, false), (false, true, true));
        assert_eq!(state.observe(3, relocated.clone(), stamp, true), (true, false, true));
        assert_eq!(state.observe(4, relocated.clone(), stamp, false), (true, false, false));
        let reversed = PickerGeometry { row_heights: vec![98.0, 78.0], ..relocated };
        assert_eq!(state.observe(5, reversed.clone(), stamp, false), (true, true, false));
        let physical_change = PickerGeometry { pixels_per_point: 1.42, ..reversed };
        assert_eq!(state.observe(6, physical_change, stamp, true), (true, true, true));
    }

    #[test]
    fn w52_picker_shifted_live_clip_drains_old_release_and_emits_one_escape() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = test_context();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(580.0, 410.0));
        let old = Rect::from_min_size(pos2(37.0, 29.0), vec2(295.0, 178.0));
        let shifted = old.translate(vec2(24.0, 0.0));
        let key = Id::unique("w52 picker clip owner");
        let rows = ["One", "Another option with a translated name", "Three", "Four", "Cancel"];
        let mut draw = |clip: Rect, inputs, duplicate| {
            let mut result = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events: inputs, ..Default::default()
            }, |ui| {
                super::super::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                ui.set_clip_rect(clip);
                focus.begin_drawer(ui, None, false, |_| false, false);
                result.push(show(ui, &mut focus, screen, key, Menu::Language, &rows, Some(0), 1.0, 1.42));
                if duplicate {
                    result.push(show(ui, &mut focus, screen, key, Menu::Language, &rows, Some(0), 1.0, 1.42));
                }
            });
            output.textures_delta.clear();
            result
        };
        assert_eq!(draw(old, vec![], false), vec![SpDropdownOutcome::Open]);
        let geometry = |ctx: &egui::Context| {
            ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).unwrap().geometry.unwrap()
        };
        let prior = geometry(&ctx);
        assert_eq!(prior.clip, old);
        assert!(old.contains_rect(prior.body));
        let point = pos2(prior.body.center().x, prior.body.top() + prior.row_heights[0] * 0.5);
        let edge = |pressed| Event::PointerButton {
            pos: point, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        assert_eq!(draw(old, vec![Event::PointerMoved(point), edge(true)], false),
            vec![SpDropdownOutcome::Open]);
        assert_eq!(draw(shifted, vec![edge(false)], false), vec![SpDropdownOutcome::Open]);
        let current = geometry(&ctx);
        assert_eq!(current.body, prior.body.translate(vec2(24.0, 0.0)));
        assert!(shifted.contains_rect(current.body));
        assert_eq!(draw(shifted, vec![], false), vec![SpDropdownOutcome::Open]);
        let escape = Event::Key { key: egui::Key::Escape, physical_key: None,
            pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert_eq!(draw(shifted, vec![escape], true),
            vec![SpDropdownOutcome::Cancelled, SpDropdownOutcome::Open]);
    }

    #[test]
    fn w07_picker_touch_drag_scrolls_without_picking() {
        use egui::{Event, Modifiers, PointerButton};
        let rows = ["One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight"];
        let ctx = test_context();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(280.0, 192.0));
        let key = Id::unique("touchable menu");
        let start = pos2(140.0, 150.0);
        let end = pos2(140.0, 81.0);
        let click = |pos, pressed| Event::PointerButton { pos, pressed, button: PointerButton::Primary,
            modifiers: Modifiers::NONE };
        let mut draw = |events| picker_frame(
            &ctx, &mut focus, screen, key, Menu::Language, &rows, None, false, events);
        assert_eq!(draw(vec![]), SpDropdownOutcome::Open);
        assert_eq!(draw(vec![Event::PointerMoved(start), click(start, true)]), SpDropdownOutcome::Open);
        assert_eq!(draw(vec![Event::PointerMoved(end)]), SpDropdownOutcome::Open);
        assert_eq!(draw(vec![click(end, false), Event::PointerGone]), SpDropdownOutcome::Open);
        let state: PickerState = ctx.data(|d| d.get_temp(key.with("picker-state"))).unwrap();
        assert!((state.offset - (start.y - end.y)).abs() < 0.1);
        assert!(state.drag.is_none());
    }

}
