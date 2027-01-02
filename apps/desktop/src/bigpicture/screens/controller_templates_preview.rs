//! The built-in template catalog is safe to preview without reading a store.
//! This surface intentionally has no Apply or Undo intent. The separate
//! Local layouts editor retains its existing behavior and storage ownership.
use super::{BigPicture, Frame, Page, paint};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use super::compact_row;
use crate::bigpicture::{Dir, Press, focus::{Hit, Place}, handoff, steam_ui::primitives};
use crate::bigpicture::steam_skin::{SpMetrics, SpPalette, SpTypography};
use crate::odin_resume::{Input, InputStamp};
use client::pads::templates::{ControllerTemplateId, InputBinding, InputSource};
use egui::{Context, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, SteamId};
use std::path::PathBuf;
use ui::{icons, widgets as w};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    owner: SteamId,
    ui_login: u64,
    actor_login: u64,
    game: AppId,
    opened: u64,
    root: PathBuf,
    wake: Option<InputStamp>,
    online: bool,
}

fn live_origin(bp: &BigPicture, ui: &Ui, f: &Frame, game: AppId) -> Option<Origin> {
    let owner = f.app.state.steam_id;
    if !bp.is_steam_skin() || bp.page() != Page::Controller(game)
        || f.app.demo || f.app.exiting || f.app.state.account == "demo"
        || owner == 0 || model::account_id(owner) == 0 || game == 0
        || f.app.state.phase != client::state::Phase::LoggedIn
    {
        return None;
    }
    let source = ui.ctx().data(|data| data.get_temp::<Input>(Id::NULL));
    let wake = source.as_ref().map(Input::stamp);
    if source.as_ref().zip(wake).is_some_and(|(source, current)| !source.accepts(current)) {
        return None;
    }
    Some(Origin {
        owner, ui_login: f.app.qam_identity_epochs().0,
        actor_login: if f.app.state.online() { f.app.state.launch_epoch } else { 0 }, game,
        opened: bp.page_since.to_bits(), root: f.app.local.steam_root.clone(),
        wake, online: f.app.state.online(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen { List, Preview(ControllerTemplateId) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Intent { Preview(ControllerTemplateId), Back }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewKind { BuiltIn, Unavailable }

impl PreviewKind {
    fn of(template: ControllerTemplateId) -> Self {
        // The native-default entry defers to the game. The catalog does not
        // prove that an official or current layout exists for this AppID.
        if template == ControllerTemplateId::OfficialGameDefault {
            Self::Unavailable
        } else {
            Self::BuiltIn
        }
    }

    fn badge(self) -> &'static str {
        match self {
            Self::BuiltIn => t!("Read-only"),
            Self::Unavailable => t!("Unavailable"),
        }
    }
}

struct Active {
    origin: Origin,
    panel_id: Id,
    screen: Screen,
    phase_frame: u64,
    context: Context,
    old_scroll: (f32, f32),
    list_scroll: (f32, f32),
    list_return_pending: bool,
    preferred: Id,
}

#[derive(Default)]
pub(in crate::bigpicture) struct State {
    active: Option<Active>,
    closed_frame: Option<u64>,
    closed_context: Option<Context>,
    return_to: Option<(Origin, (f32, f32))>,
}

fn opener_id(game: AppId) -> Id {
    Id::unique(("bp-controller-template-overview", game))
}

fn back_id(panel: Id, screen: Screen) -> Id {
    let phase = match screen {
        Screen::List => "list",
        Screen::Preview(template) => template.as_str(),
    };
    panel.with(("back", phase))
}

fn template_id(panel: Id, template: ControllerTemplateId) -> Id {
    panel.with(("choice", template.as_str()))
}

fn panel_id(origin: &Origin, opened_frame: u64) -> Id {
    // Even the same app/card reopened in the same visit is a new input owner.
    // Origin equality additionally fences the full wake stamp.
    Id::unique(("bp-controller-template-panel", origin.owner, origin.ui_login,
        origin.actor_login, origin.game, origin.opened, &origin.root, origin.online, opened_frame))
}

fn owner_in_front(bp: &BigPicture) -> bool {
    bp.menu.is_none() && bp.quick_access.is_none() && !bp.launch_dialog && !bp.osk_open()
        && !bp.pin_modal_open() && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
        && bp.shortcut_picker.is_none() && !bp.guide_chord_sheet
        && !bp.chat_input_blocked && !bp.is_lock_screen_active()
}

pub(in crate::bigpicture) fn is_open(bp: &BigPicture) -> bool {
    bp.settings.controller_templates.active.is_some()
}

// The ROOT clock fixture needs the real built-in preview lifetime without
// a logged-in app, local catalog read or production authority bypass.
#[cfg(test)]
pub(in crate::bigpicture) fn seed_clock_preview_for_test(bp: &mut BigPicture, ui: &Ui, game: AppId) -> bool {
    let mut origin = tests::origin(game);
    origin.opened = bp.page_since.to_bits();
    let rect = Rect::from_min_size(ui.clip_rect().min + vec2(20.0, 100.0), vec2(250.0, 44.0));
    open_from_hit(bp, ui, origin, rect, true)
        && update(bp, Intent::Preview(ControllerTemplateId::NintendoFaceLayout))
}

pub(in crate::bigpicture) fn transition_frame(bp: &BigPicture, ctx: &Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    bp.settings.controller_templates.closed_frame == Some(frame)
        || bp.settings.controller_templates.active.as_ref().is_some_and(|state| state.phase_frame == frame)
}

fn focus_row(bp: &mut BigPicture, id: Id) {
    bp.focus.current = Some(id);
    bp.focus.by_pointer = false;
    bp.preferred = Some(id);
}

fn set_scroll(bp: &mut BigPicture, positions: (f32, f32)) {
    let scroll = bp.scroller("page");
    scroll.pos = positions.0;
    scroll.target = positions.1;
}

fn get_scroll(bp: &mut BigPicture) -> (f32, f32) {
    let scroll = bp.scroller("page");
    (scroll.pos, scroll.target)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn open_from_hit(bp: &mut BigPicture, ui: &Ui, origin: Origin, rect: Rect, activated: bool) -> bool {
    let ctx = ui.ctx();
    let game = origin.game;
    if !activated || !ui.is_enabled() || !handoff::focused(ctx) || bp.focus.moved
        || !rect.is_positive() || !rect.is_finite() || !ui.clip_rect().contains_rect(rect)
        || ctx.current_pass_index() != 0 || ctx.will_discard()
        || !bp.is_steam_skin() || bp.page() != Page::Controller(game) || !owner_in_front(bp)
        || is_open(bp) || super::controller_view::is_open(bp)
        || transition_frame(bp, ctx) || super::controller_view::transition_frame(bp, ctx)
    {
        return false;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.settings.layout.is_open() {
        return false;
    }
    let panel = panel_id(&origin, ctx.cumulative_frame_nr());
    let back = back_id(panel, Screen::List);
    let old_scroll = get_scroll(bp);
    bp.settings.controller_templates = State {
        active: Some(Active {
            origin, panel_id: panel, screen: Screen::List, phase_frame: ctx.cumulative_frame_nr(), context: ctx.clone(),
            old_scroll, list_scroll: (0.0, 0.0), list_return_pending: false, preferred: back,
        }),
        ..State::default()
    };
    set_scroll(bp, (0.0, 0.0));
    focus_row(bp, back);
    ctx.request_repaint();
    true
}

fn update(bp: &mut BigPicture, intent: Intent) -> bool {
    let mut state = match bp.settings.controller_templates.active.take() {
        Some(value) => value,
        None => return false,
    };
    let panel = state.panel_id;
    let now = state.context.cumulative_frame_nr();
    match (state.screen, intent) {
        (Screen::List, Intent::Preview(template)) if ControllerTemplateId::ALL.contains(&template) => {
            state.list_scroll = get_scroll(bp);
            state.screen = Screen::Preview(template);
            state.phase_frame = now;
            state.preferred = back_id(panel, state.screen);
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            set_scroll(bp, (0.0, 0.0));
            focus_row(bp, state.preferred);
        }
        (Screen::Preview(template), Intent::Back) => {
            state.screen = Screen::List;
            state.phase_frame = now;
            state.preferred = template_id(panel, template);
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            // Input capture precedes identity checks in draw. Preserve the card
            // and position, but do not write them into an unverified visit.
            state.list_return_pending = true;
        }
        (Screen::List, Intent::Back) => {
            bp.settings.controller_templates.active = Some(state);
            return close(bp, true);
        }
        _ => {
            bp.settings.controller_templates.active = Some(state);
            return false;
        }
    }
    state.context.request_repaint();
    bp.settings.controller_templates.active = Some(state);
    true
}

pub(in crate::bigpicture) fn invalidate(bp: &mut BigPicture) -> bool {
    bp.settings.controller_templates.return_to = None;
    close(bp, false)
}

fn close(bp: &mut BigPicture, requested_back: bool) -> bool {
    let Some(state) = bp.settings.controller_templates.active.take() else { return false };
    bp.settings.controller_templates.closed_frame = Some(state.context.cumulative_frame_nr());
    bp.settings.controller_templates.closed_context = Some(state.context.clone());
    // Direct Back can arrive before this frame has sampled the login/visit.
    // Do not write the old page's focus or scroller until its own entry draws.
    bp.settings.controller_templates.return_to =
        (requested_back && bp.page() == Page::Controller(state.origin.game)
            && bp.root_return_frame != Some(state.context.cumulative_frame_nr()))
            .then_some((state.origin, state.old_scroll));
    state.context.request_repaint();
    true
}

pub(in crate::bigpicture) fn handle_direct_back(bp: &mut BigPicture) -> bool {
    let Page::Controller(game) = bp.page() else { return false; };
    if !owner_in_front(bp) { return false; }
    if bp.settings.controller_templates.active.as_ref()
        .is_some_and(|active| active.origin.game != game)
    {
        invalidate(bp);
        return false;
    }
    let state = &bp.settings.controller_templates;
    // Direct back can arrive in addition to the captured button in the same
    // frame. Consume the duplicate before it leaves the returned list or page.
    if state.active.as_ref().is_some_and(|active| active.phase_frame == active.context.cumulative_frame_nr())
        || state.closed_context.as_ref().is_some_and(|ctx| state.closed_frame == Some(ctx.cumulative_frame_nr()))
    {
        return true;
    }
    update(bp, Intent::Back)
}

pub(in crate::bigpicture) fn capture(
    bp: &mut BigPicture, ctx: &Context, presses: &mut Vec<(Press, bool)>, foreground: bool,
) -> bool {
    let Page::Controller(game) = bp.page() else {
        return false;
    };
    if !foreground || !owner_in_front(bp) || !handoff::focused(ctx) {
        invalidate(bp);
        return false; // the current overlay, not this retired pane, owns input
    }
    if bp.settings.controller_templates.active.as_ref()
        .is_some_and(|active| active.origin.game != game)
    {
        invalidate(bp);
        return false;
    }
    if transition_frame(bp, ctx) {
        presses.clear();
        return true;
    }
    if !is_open(bp) { return false }
    if ctx.input(|input| input.key_pressed(egui::Key::Escape))
        || presses.iter().any(|&(press, _)| press == Press::B)
    {
        update(bp, Intent::Back);
        presses.clear();
    } else {
        let preview = bp.settings.controller_templates.active.as_ref()
            .is_some_and(|active| matches!(active.screen, Screen::Preview(_)));
        if preview {
            // Preview details are text, not buttons. Use the existing page
            // scroller for direction keys rather than invent focus targets.
            for (press, _) in presses.iter_mut() {
                match *press {
                    Press::Move(Dir::Up) => *press = Press::Scroll(-1),
                    Press::Move(Dir::Down) => *press = Press::Scroll(1),
                    _ => {}
                }
            }
        }
        let scrolling = preview && presses.iter().any(|(press, _)| matches!(press, Press::Scroll(_)));
        presses.retain(|(press, _)| match press {
            // A concurrent scroll is not a deliberate confirmation of Back.
            Press::A => !scrolling,
            Press::Move(Dir::Up | Dir::Down) | Press::Scroll(_) => true,
            _ => false,
        });
    }
    true
}

fn restore_list(bp: &mut BigPicture, origin: Option<&Origin>) -> bool {
    let Some(state) = bp.settings.controller_templates.active.as_mut() else { return false; };
    if !state.list_return_pending || state.screen != Screen::List || origin != Some(&state.origin) {
        return false;
    }
    state.list_return_pending = false;
    let (scroll, card) = (state.list_scroll, state.preferred);
    set_scroll(bp, scroll);
    focus_row(bp, card);
    true
}

fn restore_opener(bp: &mut BigPicture, origin: &Origin) {
    // A deferred opener restore belongs to the original visit, not merely
    // another account/session that opens the same AppID before the next draw.
    if let Some((expected, scroll)) = bp.settings.controller_templates.return_to.take()
        && expected == *origin
    {
        set_scroll(bp, scroll);
        focus_row(bp, opener_id(origin.game));
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn entry(bp: &mut BigPicture, ui: &Ui, f: &Frame, game: AppId, rect: Rect) {
    let Some(origin) = live_origin(bp, ui, f, game) else {
        bp.settings.controller_templates.return_to = None;
        return;
    };
    if owner_in_front(bp) && ui.is_enabled() && handoff::focused(ui.ctx())
        && bp.root_return_frame != Some(ui.ctx().cumulative_frame_nr())
    {
        restore_opener(bp, &origin);
    } else {
        bp.settings.controller_templates.return_to = None;
    }
    let hit = compact_row(bp, ui, f, opener_id(game), rect, icons::CONTROLLER,
        t!("Templates"), t!("Read-only"));
    open_from_hit(bp, ui, origin, rect, hit.activated);
}

/// Use the intersection with the actual visible column, not the full
/// requested width measured from a clamped origin. Both read-only pages
/// must wrap their text and lay out focus targets against the same edges.
pub(super) fn preview_column(left: f32, width: f32, clip: Rect) -> Option<(f32, f32)> {
    if !left.is_finite() || !width.is_finite() || !clip.is_positive() {
        return None;
    }
    let x = left.max(clip.left());
    let w = (left + width).min(clip.right()) - x;
    (w.is_finite() && w > 0.0).then_some((x, w))
}

fn source_label(source: InputSource) -> &'static str {
    match source {
        InputSource::LeftStick => t!("Left Stick"),
        InputSource::RightStick => t!("Right Stick"),
        InputSource::LeftTrackpad => t!("Left Trackpad"),
        InputSource::RightTrackpad => t!("Right Trackpad"),
        InputSource::Dpad => t!("D-Pad"),
        InputSource::FaceButtons => t!("Face Buttons"),
        InputSource::Bumpers => t!("Bumpers (L1/R1)"),
        InputSource::Triggers => t!("Triggers (L2/R2)"),
        InputSource::BackGrip => t!("Back Grip Buttons"),
        InputSource::Gyro => t!("Gyroscope"),
        InputSource::MenuButtons => t!("Menu & View Buttons"),
    }
}
fn click_action_label(action: &str) -> &str {
    match action {
        "right_stick_click" => t!("Right Stick Click"),
        "mouse_left" => t!("Left mouse button"),
        "mouse_right" => t!("Right mouse button"),
        "camera_reset" => t!("Camera reset"),
        "left_shift" => t!("Left Shift"),
        "space_enter_esc_tab" => t!("Space / Enter / Esc / Tab"),
        "enter_back_tab_refresh" => t!("Enter / Back / Tab / Refresh"),
        _ => action, // preserve a new source value, never infer an assignment
    }
}
fn binding_detail(binding: &InputBinding) -> String {
    let mut fields = vec![source_label(binding.source).to_owned(),
        super::template_mode_label(binding.mode).to_owned()];
    if let Some(action) = binding.click_action.as_deref().filter(|action| !action.trim().is_empty()) {
        fields.push(t!("Click action: {action}", action = click_action_label(action)));
    }
    if let Some(percent) = binding.sensitivity_percent {
        fields.push(t!("Sensitivity: {percent}%", percent = percent));
    }
    fields.join(" · ")
}

fn preview_lines(template: ControllerTemplateId, game: AppId) -> Vec<String> {
    let title = format!("{} · #{}", i18n::tr(template.name_en()), game);
    let kind = PreviewKind::of(template);
    let mut lines = vec![title, i18n::tr(template.description_en()).to_owned(), kind.badge().to_owned()];
    if kind == PreviewKind::BuiltIn {
        let data = template.template();
        lines.push(format!("{}: {}", t!("Gyro"), if data.gyro_enabled { t!("On") } else { t!("Off") }));
        lines.push(format!("{}: {}", t!("Nintendo ABXY"), if data.nintendo_face_swap { t!("On") } else { t!("Off") }));
        for binding in &data.bindings {
            // Show only the built-in snapshot, never the effective layout.
            lines.push(binding_detail(binding));
        }
    }
    lines
}

// The shared action row is intentionally single-line. Keep it for normal
// widths, but let the read-only catalog's real long names grow the registered
// card at high scale instead of ellipsizing the selected layout identity.
fn template_option(
    bp: &mut BigPicture, ui: &Ui, id: Id, left: f32, top: f32, width: f32,
    hit_clip: Rect, title: &str, note: Option<&str>, s: f32,
) -> (Rect, bool) {
    let (rect, hit) = preview_action(bp, ui, id, left, top, width, hit_clip,
        icons::CONTROLLER, title, note, s);
    (rect, hit.activated)
}

/// The same measured rectangle owns text, focus and the original action
/// proof; the picker still decides whether a save is authorized.
pub(super) fn preview_action(
    bp: &mut BigPicture, ui: &Ui, id: Id, left: f32, top: f32, width: f32,
    hit_clip: Rect, icon_label: &str, title: &str, note: Option<&str>, scale: f32,
) -> (Rect, Hit) {
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter();
    let pad = (14.0 * s).min(width * 0.18);
    let icon = p.layout_no_wrap(icon_label.to_owned(),
        w::font(SpTypography::ACTIVITY_META * s), SpPalette::GREYNEUTRAL_11);
    let icon_w = icon.size().x.min((width - 2.0 * pad).max(0.0) * 0.45);
    let gap = (12.0 * s).min(width * 0.12);
    let label_w = (width - 2.0 * pad - icon_w - gap).max(1.0);
    let wrap = |label: &str, font, ink| {
        let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, ink, label_w);
        job.wrap.overflow_character = None;
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    };
    let title_g = wrap(title, w::font_medium(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL);
    let note_g = note.filter(|note| !note.is_empty()).map(|note|
        wrap(note, w::font(SpTypography::FIELD_DESC * s), SpPalette::GREYNEUTRAL_11));
    let line_gap = if note_g.is_some() { 2.0 * s } else { 0.0 };
    let content_h = title_g.size().y + line_gap + note_g.as_ref().map_or(0.0, |g| g.size().y);
    let normal_h = (53.0 * s).max(paint::MIN_HIT_TARGET_PX);
    // At narrow widths our adaptive padding is smaller than the shared row's
    // fixed padding. Only use the single-line painter if the text also fits
    // the space that painter actually allocates.
    let shared_pad = 14.0 * s;
    let shared_icon = icon.size().x.min(((width - 2.0 * shared_pad) * 0.45).max(1.0));
    let shared_label_w = width - 2.0 * shared_pad - shared_icon - 12.0 * s;
    if title_g.rows.len() <= 1 && note_g.as_ref().is_none_or(|g| g.rows.len() <= 1)
        && title_g.size().x <= shared_label_w
        && note_g.as_ref().is_none_or(|g| g.size().x <= shared_label_w)
        && content_h <= normal_h
    {
        let rect = Rect::from_min_size(pos2(left, top), vec2(width, normal_h));
        let hit = primitives::sp_row_action(ui, &mut bp.focus, id, rect, hit_clip,
            title, note, Some(icon_label), false, s);
        return (rect, hit);
    }
    let h = normal_h.max(content_h + 14.0 * s);
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, h));
    let mut hit = bp.focus.item(ui, id, rect, hit_clip, Place::Page);
    if let Some(response) = hit.response.take() {
        hit.response = Some(response.on_hover_cursor(egui::CursorIcon::PointingHand));
    }
    let row_p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let radius = paint::radius(SpMetrics::RADIUS_SM * s);
    if hit.focused {
        bp.focus.hide_ring();
        row_p.rect_filled(rect, radius, SpPalette::GREYNEUTRAL_8);
        if ui.ctx().data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)) {
            row_p.rect_stroke(rect, radius, egui::Stroke::new((2.0*s).max(1.5), SpPalette::FOCUS_BG),
                egui::StrokeKind::Inside);
        }
    } else if hit.glow.is_finite() && hit.glow > 0.01 {
        row_p.rect_filled(rect, radius, SpPalette::GREYNEUTRAL_8.gamma_multiply(hit.glow.clamp(0.0,1.0)*0.45));
    }
    row_p.line_segment([rect.left_bottom(),rect.right_bottom()],
        egui::Stroke::new((1.0*s).max(1.0),SpPalette::FIELD_SEPARATOR));
    paint::qa_record_control(&row_p, rect, title);
    let title_ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
    let note_ink = if hit.focused { SpPalette::HIGH_EMPHASIS.gamma_multiply(0.85) } else { SpPalette::GREYNEUTRAL_11 };
    let label_x = left + pad;
    let y = top + (h-content_h)*0.5;
    let labels = row_p.with_clip_rect(Rect::from_min_max(pos2(label_x,top),
        pos2(label_x+label_w,rect.bottom())));
    let title_g = wrap(title,w::font_medium(SpTypography::FIELD_LABEL*s),title_ink);
    paint::line_galley(&labels,pos2(label_x,y),egui::Align2::LEFT_TOP,title,title_g.clone(),title_ink);
    if let Some(note) = note.filter(|note| !note.is_empty()) {
        let g = wrap(note,w::font(SpTypography::FIELD_DESC*s),note_ink);
        paint::line_galley(&labels,pos2(label_x,y+title_g.size().y+line_gap),egui::Align2::LEFT_TOP,note,g,note_ink);
    }
    let icon_p = row_p.with_clip_rect(Rect::from_min_max(pos2(rect.right()-pad-icon_w,top),pos2(rect.right()-pad,rect.bottom())));
    paint::line_galley(&icon_p,pos2(rect.right()-pad,rect.center().y),egui::Align2::RIGHT_CENTER,
        icon_label,icon,note_ink);
    (rect, hit)
}

// Back restores both the current position and an in-flight destination.
// The card may be fully drawn now but scroll out as the old target settles.
fn reveal_returned_card(scroll: &mut crate::bigpicture::focus::Scroller, rect: Rect, clip: Rect, margin: f32) {
    let destination = rect.translate(vec2(0.0, scroll.pos - scroll.target));
    if !clip.contains_rect(rect) || !clip.contains_rect(destination) {
        let start = rect.top() - clip.top() + scroll.pos;
        scroll.reveal(start, start + rect.height(), clip.height(), margin);
    }
}

// Prefer the original footer on ordinary layouts. In a short view, give
// up decorative spacing and the extra row height before giving up Back.
fn preview_footer(view_h: f32, s: f32) -> Option<(f32, f32)> {
    let body_min = 24.0 * s;
    let row_min = (35.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let room = view_h - body_min;
    if !room.is_finite() || room < row_min {
        return None;
    }
    let row_h = (53.0 * s).max(row_min).min(room);
    let gap = (6.0 * s).min((room - row_h) * 0.5);
    Some((row_h, gap))
}

fn preview_scroll_delta(delta: f32, body_h: f32, s: f32) -> f32 {
    if !delta.is_finite() || !body_h.is_finite() || body_h <= 0.0 {
        return 0.0;
    }
    // Leave a reading overlap after each settled directional step. In
    // particular a single scaled step must not jump over the entire clip.
    let step = (body_h - 26.0 * s).max(body_h * 0.5);
    delta.clamp(-step, step)
}

fn preview_tail_pad(body_h: f32, s: f32) -> f32 {
    // Keep the last binding in the final settled viewport rather than letting
    // trailing decoration fill the whole short aperture.
    (32.0 * s).min((body_h - 24.0 * s).max(0.0))
}

fn transition_hit_clip(focus: &mut crate::bigpicture::focus::Focus, clip: Rect, armed: bool) -> Rect {
    if !armed {
        // A transition is paint-only, but egui needs these exact widgets in
        // its previous-pass hit registry for the first independent new down.
        // Retire the old contact/response instead of erasing the geometry.
        focus.take_press();
        focus.retire_drawer_pointer_for_repaint();
    }
    clip
}

fn draw(
    bp: &mut BigPicture, ui: &Ui, origin: Option<&Origin>, view: Rect,
    left: f32, top: f32, width: f32, scale: f32, text_color: egui::Color32,
) -> Option<f32> {
    let frame = ui.ctx().cumulative_frame_nr();
    if bp.settings.controller_templates.closed_frame == Some(frame) { return Some(0.0) }
    let active = bp.settings.controller_templates.active.as_ref()?;
    if origin != Some(&active.origin) || !bp.is_steam_skin() || !owner_in_front(bp)
        || !ui.is_enabled() || !handoff::focused(ui.ctx()) || bp.page() != Page::Controller(active.origin.game)
    {
        invalidate(bp);
        return Some(0.0);
    }
    let (screen, game, panel, preferred, phase_frame) =
        (active.screen, active.origin.game, active.panel_id, active.preferred, active.phase_frame);
    let s = primitives::sanitize_scale(scale);
    let clip = view.intersect(ui.clip_rect());
    let Some((left, width)) = preview_column(left, width, clip) else { return Some(0.0) };
    let outgoing_scroll = get_scroll(bp).0;
    let returning = restore_list(bp, origin);
    // The caller computed `top` using the outgoing preview scroll. Draw
    // this first list frame in the restored coordinate space immediately.
    let top = if returning {
        ui.ctx().request_repaint();
        top + outgoing_scroll - get_scroll(bp).0
    } else {
        top
    };
    bp.preferred = Some(preferred);
    let armed = !returning && frame > phase_frame && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard();
    let hit_clip = transition_hit_clip(&mut bp.focus, clip, armed);
    let preview = matches!(screen, Screen::Preview(_));
    let footer = preview.then(|| preview_footer(clip.height(), s)).flatten();
    let (back_h, gap) = footer.unwrap_or(((53.0 * s).max(paint::MIN_HIT_TARGET_PX), 6.0 * s));
    let fixed_back = footer.is_some();
    let footer_h = back_h + 2.0 * gap;
    // The list keeps its inline Back and focus order. Only a viewport that
    // genuinely cannot fit a usable Back beside the body uses inline Back
    // in Preview; the existing direct B/Escape path remains available.
    let body_clip = if fixed_back {
        Rect::from_min_max(clip.min, pos2(clip.right(), clip.bottom() - footer_h))
    } else {
        clip
    };
    let p = ui.painter().with_clip_rect(body_clip);
    let mut y = top + 12.0 * s;
    let mut put = |label: &str, font| {
        let drawn = paint::wrapped(&p, pos2(left, y), label, font, text_color, width, usize::MAX);
        y = drawn.bottom() + 10.0 * s;
    };
    put(t!("Templates"), w::font_bold(34.0 * s));
    put(t!("Preview only. No layout is read or changed."), w::font(18.0 * s));
    let back_y = if fixed_back { clip.bottom() - back_h - gap } else { y };
    let back_row = Rect::from_min_size(pos2(left, back_y), vec2(width, back_h));
    let back = primitives::sp_row_action(ui, &mut bp.focus, back_id(panel, screen), back_row,
        hit_clip, t!("Back"), None, Some(icons::CARET_LEFT), false, s);
    if !fixed_back { y += back_h + 6.0 * s; }
    let mut picked = (armed && !bp.focus.moved && back.activated && hit_clip.contains_rect(back_row))
        .then_some(Intent::Back);
    match screen {
        Screen::List => for option in ControllerTemplateId::ALL {
            let title = i18n::tr(option.name_en());
            let badge = PreviewKind::of(option).badge();
            let id = template_id(panel, option);
            let (rect, activated) = template_option(bp,ui,id,left,y,width,
                hit_clip,title,Some(badge),s);
            // The captured offset was measured in the old layout. A new
            // width or text scale can move this exact card off screen. Only
            // reveal the verified opener; selection still needs a new edge
            // on a fully visible card.
            if returning && id == preferred {
                reveal_returned_card(bp.scroller("page"), rect, clip, 4.0 * s);
            }
            y = rect.bottom() + 6.0*s;
            if armed && !bp.focus.moved && activated && hit_clip.contains_rect(rect) && picked.is_none() {
                picked = Some(Intent::Preview(option));
            }
        },
        Screen::Preview(template) => {
            let lines = preview_lines(template, game);
            for (index, line) in lines.iter().enumerate() {
                let font = if index == 0 { w::font_bold(24.0 * s) } else { w::font(18.0 * s) };
                let mut job = egui::text::LayoutJob::simple(line.to_owned(), font, text_color, width.max(1.0));
                job.wrap.break_anywhere = true;
                job.wrap.overflow_character = None;
                let galley = p.layout_job(job);
                let rect = paint::line_galley(&p, pos2(left, y), egui::Align2::LEFT_TOP, line, galley, text_color);
                y = rect.bottom() + if index + 1 < lines.len() { 8.0 * s } else { 0.0 };
            }
        }
    }
    if let Some(intent) = picked {
        update(bp, intent);
        // Pointer and controller Back both settle on the first validated list
        // paint. This frame still reports the outgoing preview's extent.
    }
    let scroll_reserve = if fixed_back { footer_h } else { 0.0 };
    let tail_pad = if preview { preview_tail_pad(body_clip.height(), s) } else { 24.0 * s };
    Some((y - top).max(0.0) + tail_pad + scroll_reserve)
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, game: AppId) -> Option<f32> {
    if !is_open(bp) && !transition_frame(bp, ui.ctx()) { return None }
    let origin = live_origin(bp, ui, f, game);
    let height = draw(bp, ui, origin.as_ref(), f.view, f.view.left() + f.pad, top,
        f.view.width() - 2.0 * f.pad, f.s, f.t.text);
    if bp.settings.controller_templates.active.as_ref()
        .is_some_and(|active| matches!(active.screen, Screen::Preview(_)))
    {
        let s = primitives::sanitize_scale(f.s);
        let clip_h = f.view.intersect(ui.clip_rect()).height();
        let reserve = preview_footer(clip_h, s).map_or(0.0, |(h, gap)| h + 2.0 * gap);
        f.stick_scroll = preview_scroll_delta(f.stick_scroll, clip_h - reserve, s);
    }
    height
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::settings::apply_live_skin_with_path;
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use egui::{Pos2, RawInput, Shape};

    #[test]
    fn w52_template_panel_reentry_never_reuses_a_previous_card_or_back_hit_id() {
        let first=origin(42);
        let template=ControllerTemplateId::NintendoFaceLayout;
        let old=panel_id(&first,10);
        assert_ne!(template_id(old,template),back_id(old,Screen::Preview(template)));
        assert_ne!(template_id(old,template),template_id(old,ControllerTemplateId::OfficialGameDefault));
        for new in [panel_id(&first,11),
            panel_id(&Origin {opened:first.opened+1,..first.clone()},10),
            panel_id(&Origin {actor_login:first.actor_login+1,..first.clone()},10),
            panel_id(&Origin {root:"other-root".into(),..first.clone()},10)]
        {
            assert_ne!(template_id(old,template),template_id(new,template));
            assert_ne!(back_id(old,Screen::List),back_id(new,Screen::List));
        }
        assert_eq!(template_id(old,template),template_id(old,template));
    }

    #[test]
    fn w50_template_long_name_wraps_full_card_at_150_percent_without_rebinding() {
        let ctx = Context::default();
        let current = origin(54321);
        let mut bp = virtual_controller(&ctx,current.game);
        let title = format!("{} last", "Fixture 界 controller name ".repeat(6));
        let row_id = template_id(panel_id(&current,0),ControllerTemplateId::NintendoFaceLayout);
        let next_id = template_id(panel_id(&current,0),ControllerTemplateId::OfficialGameDefault);
        let mut first=Rect::NOTHING;
        let mut second=Rect::NOTHING;
        let shapes = frame(&ctx, |ui| {
            bp.focus.begin(ui,None,false);
            let clip=Rect::from_min_size(pos2(24.0,0.0),vec2(320.0,720.0)).intersect(ui.clip_rect());
            let (r,activated)=template_option(&mut bp,ui,row_id,clip.left(),8.0,clip.width(),clip,&title,None,1.5);
            assert!(!activated && bp.focus.exists(row_id));
            first=r;
            let (r,activated)=template_option(&mut bp,ui,next_id,clip.left(),first.bottom()+9.0,clip.width(),clip,
                "Official fixture",Some("Unavailable"),1.5);
            assert!(!activated && bp.focus.exists(next_id));
            second=r;
        });
        assert!(first.height()>53.0*1.5);
        assert!(first.bottom()<second.top() && first.right()<=344.0);
        let text=shapes.iter().find_map(|shape|match &shape.shape {
            Shape::Text(text) if text.galley.text()==title => Some(text),
            _ => None,
        }).expect("complete measured name, not ellipsis");
        assert!(text.galley.rows.len()>1 && text.pos.y>=first.top());
        assert!(text.pos.y+text.galley.size().y<=first.bottom()+0.5
            && text.pos.x+text.galley.size().x<=first.right()+0.5);
        assert!(!is_open(&bp));
    }

    #[test]
    fn w52_community_copy_action_wraps_title_and_provenance_at_150_percent() {
        let ctx = Context::default();
        let owner = origin(54321);
        let mut bp = virtual_controller(&ctx, owner.game);
        let id = Id::unique("synthetic-community-copy");
        let title = "Eine vollständige lokale Kopie für diesen ausgewählten Controller speichern";
        let note = "Die derzeit aktive Belegung bleibt dabei vollständig unverändert.";
        let mut row = Rect::NOTHING;
        let shapes = frame(&ctx, |ui| {
            bp.focus.begin(ui, None, false);
            let clip = Rect::from_min_size(pos2(12.0, 0.0), vec2(264.0, 450.0)).intersect(ui.clip_rect());
            let (rect, hit) = preview_action(&mut bp, ui, id, clip.left(), 32.0, clip.width(),
                clip, icons::CHECK, title, Some(note), 1.5);
            assert!(!hit.activated && bp.focus.exists(id) && hit.response.is_some());
            row = rect;
        });
        assert!(row.height() > 53.0 * 1.5);
        for label in [title, note] {
            let text = shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.text() == label => Some(text),
                _ => None,
            }).expect("complete measured label");
            let bounds = Rect::from_min_size(text.pos, text.galley.size());
            assert!(text.galley.rows.len() > 1 && row.expand(0.5).contains_rect(bounds));
        }
    }

    #[test]
    fn preview_column_handles_narrow_clips_and_fully_hidden_rows() {
        let clip = Rect::from_min_max(pos2(30., 3.), pos2(155., 480.));
        assert_eq!(preview_column(10., 80., clip), Some((30., 60.)));
        assert_eq!(preview_column(120., 200., clip), Some((120., 35.)));
        assert_eq!(preview_column(155., 20., clip), None);
        assert_eq!(preview_column(f32::NAN, 20., clip), None);
    }

    pub(super) fn origin(game: AppId) -> Origin {
        Origin { owner: 76561197960265789, ui_login: 1, actor_login: 9, game, opened: 11, root: "fixture-library".into(),
            wake: None, online: true }
    }

    fn virtual_controller(ctx: &Context, game: AppId) -> BigPicture {
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Game(game));
        bp.open(Page::Controller(game), 0.1);
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        set_scroll(&mut bp, (29.0, 51.0));
        bp
    }

    fn view() -> Rect { Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.)) }

    fn frame_input(ctx: &Context, events: Vec<egui::Event>, run: impl FnMut(&mut Ui)) -> Vec<egui::epaint::ClippedShape> {
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(view()), events, ..Default::default() }, run);
        crate::test_textures::finish_frame(ctx, &mut out);
        out.shapes
    }

    fn frame(ctx: &Context, run: impl FnMut(&mut Ui)) -> Vec<egui::epaint::ClippedShape> {
        frame_input(ctx, Vec::new(), run)
    }

    fn enter_edge(pressed: bool) -> egui::Event {
        egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false,
            modifiers: egui::Modifiers::NONE }
    }

    fn frame_confirm(ui: &Ui, expected: bool) -> bool {
        let press = crate::bigpicture::input::keyboard(ui.ctx(), false).contains(&Press::A);
        assert_eq!(press, expected, "physical Enter edge must normalize as expected");
        press
    }

    fn has_text(shapes: &[egui::epaint::ClippedShape], wanted: &str) -> bool {
        fn scan(shape: &Shape, wanted: &str) -> bool {
            match shape {
                Shape::Text(text) => text.galley.job.text.contains(wanted),
                Shape::Vec(shapes) => shapes.iter().any(|shape| scan(shape, wanted)),
                _ => false,
            }
        }
        shapes.iter().any(|shape| scan(&shape.shape, wanted))
    }

    #[test]
    fn w18_template_binding_details_preserve_real_click_sensitivity_and_absence() {
        use client::pads::templates::BindingMode;
        let detail = |id: ControllerTemplateId, source| {
            let data=id.template();
            let binding=data.bindings.iter().find(|b| b.source==source).unwrap();
            (binding_detail(binding),binding.click_action.clone(),binding.sensitivity_percent)
        };
        let (line,click,percent)=detail(ControllerTemplateId::GamepadWithMouseTrackpad,InputSource::RightTrackpad);
        assert_eq!((click.as_deref(),percent),(Some("mouse_left"),Some(120)));
        assert!(line.contains(t!("Left mouse button")) && line.contains("120"));
        for (source,pct) in [(InputSource::RightStick,110),(InputSource::RightTrackpad,115)] {
            let (line,click,percent)=detail(ControllerTemplateId::GamepadWithCameraControls,source);
            assert_eq!((click.as_deref(),percent),(Some("camera_reset"),Some(pct)));
            assert!(line.contains(t!("Camera reset")) && line.contains(&pct.to_string()));
        }
        let (line,click,percent)=detail(ControllerTemplateId::GamepadWithCameraControls,InputSource::Gyro);
        assert_eq!((click,percent),(None,Some(90)));
        assert!(line.contains(t!("Gyro as joystick")) && line.contains("90"));
        let (line,click,percent)=detail(ControllerTemplateId::NintendoFaceLayout,InputSource::RightTrackpad);
        assert_eq!((click.as_deref(),percent),(Some("right_stick_click"),Some(100)));
        assert!(line.contains(t!("Right Stick Click")) && line.contains("100"));
        let simple=InputBinding::simple(InputSource::Dpad,BindingMode::DirectionalPad);
        assert_eq!(super::super::template_mode_label(BindingMode::DirectionalPad), t!("D-Pad"));
        assert_eq!(binding_detail(&simple),format!("{} · {}",source_label(InputSource::Dpad),
            super::super::template_mode_label(BindingMode::DirectionalPad)));
    }

    #[test]
    fn w50_native_default_preview_reports_unavailable_not_fixture_bindings_or_flags() {
        let default = ControllerTemplateId::OfficialGameDefault;
        let game = 54321;
        let lines = preview_lines(default, game);
        assert_eq!(lines, [
            format!("{} · #{game}", i18n::tr(default.name_en())),
            i18n::tr(default.description_en()).to_owned(),
            t!("Unavailable").to_owned(),
        ]);
        for template in ControllerTemplateId::ALL.into_iter().filter(|id| *id != default) {
            let data = template.template();
            let lines = preview_lines(template, game);
            assert_eq!(lines.len(), 5 + data.bindings.len());
            assert_eq!(lines[1], i18n::tr(template.description_en()));
            assert_eq!(lines[2], t!("Read-only"));
            for (line, binding) in lines[5..].iter().zip(data.bindings.iter()) {
                assert_eq!(*line, binding_detail(binding));
            }
        }
    }

    #[test]
    fn m5_templates_readonly_real_builtin_preview_back_preserves_exact_return_focus() {
        let ctx = Context::default();
        let mut bp = virtual_controller(&ctx, 54321);
        let current = origin(54321);
        let rect = Rect::from_min_size(pos2(200., 100.), vec2(450., 54.));
        let opener = opener_id(current.game);
        bp.focus.current = Some(opener);
        bp.focus.by_pointer = false;
        // Opening the page pauses Focus and clears its previous geometry.
        // A real A on the restoration frame must not open the panel.
        frame_input(&ctx, vec![enter_edge(true)], |ui| {
            bp.focus.begin(ui, None, frame_confirm(ui, true));
            let clip = view().intersect(ui.clip_rect());
            assert!(rect.intersect(clip).is_positive());
            let hit = bp.focus.item(ui, opener, rect, clip, Place::Page);
            assert!(!hit.activated);
            assert!(!open_from_hit(&mut bp, ui, current.clone(), rect, hit.activated));
        });
        assert!(!is_open(&bp));
        frame_input(&ctx, vec![enter_edge(false)], |ui| {
            bp.focus.begin(ui, None, frame_confirm(ui, false));
            assert!(!bp.focus.item(ui, opener, rect, view().intersect(ui.clip_rect()), Place::Page).activated);
        });
        frame_input(&ctx, vec![enter_edge(true)], |ui| {
            bp.focus.begin(ui, None, frame_confirm(ui, true));
            let hit = bp.focus.item(ui, opener, rect, view().intersect(ui.clip_rect()), Place::Page);
            assert!(hit.activated, "the visible opener must accept a new controller press");
            assert!(open_from_hit(&mut bp, ui, current.clone(), rect, hit.activated));
        });
        assert_eq!(bp.focus.current, Some(back_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, Screen::List)));
        let option = ControllerTemplateId::NintendoFaceLayout;
        set_scroll(&mut bp, (13., 37.));
        // The newly opened list needs its own visible frame; only then is
        // the real template option eligible to consume a subsequent A.
        bp.focus.current = Some(template_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, option));
        frame_input(&ctx, vec![enter_edge(false)], |ui| {
            bp.focus.begin(ui, None, frame_confirm(ui, false));
            assert!(draw(&mut bp, ui, Some(&current), view(), 40., 0., 900., 1., egui::Color32::WHITE).is_some());
        });
        assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
        let shapes = frame_input(&ctx, vec![enter_edge(true)], |ui| {
            bp.focus.begin(ui, None, frame_confirm(ui, true));
            assert!(draw(&mut bp, ui, Some(&current), view(), 40., 0., 900., 1., egui::Color32::WHITE).is_some());
        });
        assert!(ControllerTemplateId::ALL.iter().all(|template| has_text(&shapes, template.name("en"))));
        assert!(has_text(&shapes, t!("Read-only")) && has_text(&shapes, t!("Unavailable")));
        assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::Preview(option));
        assert_eq!(get_scroll(&mut bp), (0.0, 0.0));
        let shapes = frame_input(&ctx, vec![enter_edge(false)], |ui| {
            bp.focus.begin(ui, None, frame_confirm(ui, false));
            assert!(draw(&mut bp, ui, Some(&current), view(), 40., 0., 900., 1., egui::Color32::WHITE).is_some());
        });
        assert!(has_text(&shapes, option.name("en")) && has_text(&shapes, "#54321"));
        assert!(has_text(&shapes, "Preview only"));
        assert!(!has_text(&shapes, "Apply template") && !has_text(&shapes, "Undo"));
        // A constrained 150% viewport must report the full wrapped content
        // extent to the existing page scroller; it is still a read-only view.
        frame(&ctx, |ui| {
            let compact = Rect::from_min_size(Pos2::ZERO, vec2(680., 420.));
            bp.focus.begin(ui, None, false);
            let extent = draw(&mut bp, ui, Some(&current), compact, 30., 0., 620., 1.5, egui::Color32::WHITE).unwrap();
            assert!(extent > compact.height(), "expanded template must be scrollable");
            assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen,Screen::Preview(option));
        });

        frame(&ctx, |ui| {
            let mut input = vec![(Press::A, false), (Press::B, false), (Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut input, true));
            assert!(input.is_empty());
            assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
            assert!(draw(&mut bp, ui, Some(&current), view(), 40., 0., 900., 1., egui::Color32::WHITE).is_some());
        });
        assert_eq!(bp.focus.current, Some(template_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, option)));
        assert_eq!(get_scroll(&mut bp), (13., 37.));

        frame(&ctx, |ui| {
            bp.back(1.0);
            assert_eq!(draw(&mut bp, ui, Some(&current), view(), 40., 0., 900., 1., egui::Color32::WHITE), Some(0.0));
        });
        // The overview's first paint proves it is still this exact visit.
        frame(&ctx, |_| restore_opener(&mut bp, &current));
        assert_eq!(bp.focus.current, Some(opener_id(current.game)));
        assert_eq!(get_scroll(&mut bp), (29., 51.));
        frame(&ctx, |_| bp.back(2.0)); // separate deliberate gesture/frame
        assert_eq!(bp.page(), Page::Game(current.game));
    }

    #[test]
    fn m43c_short_template_footer_and_steps_share_the_body_aperture() {
        for s in [1.0, 1.42, 1.5] {
            let height = 72.0 * s;
            let (row, gap) = preview_footer(height, s).expect("room for Back and one body line");
            let body = height - row - 2.0 * gap;
            assert!(row >= paint::MIN_HIT_TARGET_PX && gap >= 0.0);
            assert!(body >= 24.0 * s - 0.01);
            assert!(body > preview_tail_pad(body, s));
            let down = preview_scroll_delta(110.0 * s, body, s);
            assert!(down > 0.0 && down < body);
            assert_eq!(preview_scroll_delta(-110.0 * s, body, s), -down);
            assert_eq!(preview_scroll_delta(1.0, body, s), 1.0);
            assert!(preview_footer(24.0 * s, s).is_none());
            let (normal, gap) = preview_footer(400.0, s).unwrap();
            assert_eq!(normal, (53.0 * s).max(paint::MIN_HIT_TARGET_PX));
            assert_eq!(gap, 6.0 * s);
            assert_eq!(preview_scroll_delta(110.0 * s, 280.0, s), 110.0 * s);
        }
    }

    #[test]
    fn m43c_short_template_paint_keeps_back_visible_at_the_final_binding() {
        for s in [1.42, 1.5] {
            let ctx = Context::default();
            let current = origin(54321);
            let mut bp = virtual_controller(&ctx, current.game);
            let template = ControllerTemplateId::WebBrowser;
            let screen = Screen::Preview(template);
            let compact = Rect::from_min_size(pos2(8.0, 8.0), vec2(220.0, 72.0 * s));
            let left = compact.left() + 12.0;
            let width = compact.width() - 24.0;
            frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true)));
            frame(&ctx, |_| assert!(update(&mut bp, Intent::Preview(template))));
            let panel = bp.settings.controller_templates.active.as_ref().unwrap().panel_id;
            let back = back_id(panel, screen);
            let mut extent = 0.0;
            frame(&ctx, |ui| {
                bp.focus.begin(ui, None, false);
                extent = draw(&mut bp, ui, Some(&current), compact, left, compact.top(), width,
                    s, egui::Color32::WHITE).unwrap();
            });
            assert!(extent > compact.height());
            let end = extent - compact.height();
            set_scroll(&mut bp, (end, end));
            let shapes = frame(&ctx, |ui| {
                bp.focus.begin(ui, None, false);
                draw(&mut bp, ui, Some(&current), compact, left, compact.top() - end, width,
                    s, egui::Color32::WHITE).unwrap();
                let (row, _) = bp.focus.focused().expect("registered Back");
                assert_eq!(bp.focus.current, Some(back));
                assert!(compact.intersect(ui.clip_rect()).contains_rect(row));
                assert!(row.height() >= paint::MIN_HIT_TARGET_PX);
            });
            let lines = preview_lines(template, current.game);
            let last = lines.last().unwrap();
            assert!(shapes.iter().any(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.text() == last =>
                    shape.clip_rect.intersect(Rect::from_min_size(text.pos, text.galley.size())).is_positive(),
                _ => false,
            }), "last localized binding must remain visible when scroll settles");
            assert!(!has_text(&shapes, "Apply template") && !has_text(&shapes, "Undo"));
            frame_input(&ctx, vec![enter_edge(true)], |ui| {
                bp.focus.begin(ui, None, frame_confirm(ui, true));
                assert!(draw(&mut bp, ui, Some(&current), compact, left, compact.top() - end, width,
                    s, egui::Color32::WHITE).is_some());
                assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
                assert!(handle_direct_back(&mut bp), "duplicate Back on the transition frame is consumed");
            });
        }
    }

    #[test]
    fn w52_scrolled_template_back_is_the_only_action_at_150_percent() {
        let ctx = Context::default();
        let current = origin(54321);
        let mut bp = virtual_controller(&ctx, current.game);
        let template = ControllerTemplateId::NintendoFaceLayout;
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true)));
        frame(&ctx, |_| {
            set_scroll(&mut bp, (13., 37.));
            assert!(update(&mut bp, Intent::Preview(template)));
        });
        let small = Rect::from_min_size(pos2(10., 10.), vec2(405., 330.));
        let back = back_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, Screen::Preview(template));
        frame(&ctx, |ui| {
            let mut direction = vec![(Press::Move(Dir::Down), false), (Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut direction, true));
            assert_eq!(direction, [(Press::Scroll(1), false)]);
            bp.focus.begin(ui, None, false);
            let extent = draw(&mut bp, ui, Some(&current), small, 30., -280., 360., 1.5,
                egui::Color32::WHITE).unwrap();
            assert!(extent > small.height());
            let (rect, _) = bp.focus.focused().expect("visible Back");
            assert!(small.intersect(ui.clip_rect()).contains_rect(rect));
            assert!(bp.focus.exists(back));
            assert!(!bp.focus.exists(Id::unique(("bp-controller-template-detail",
                current.game, template.as_str(), 0usize))));
        });
        frame_input(&ctx, vec![enter_edge(true)], |ui| {
            bp.focus.begin(ui, None, frame_confirm(ui, true));
            assert!(draw(&mut bp, ui, Some(&current), small, 30., -280., 360., 1.5,
                egui::Color32::WHITE).is_some());
            assert!(handle_direct_back(&mut bp), "same-frame Back cannot leave this returned list");
            assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
        });
        frame(&ctx, |ui| {
            bp.focus.begin(ui, None, false);
            draw(&mut bp, ui, Some(&current), view(), 40., 0., 900., 1.,
                egui::Color32::WHITE).unwrap();
        });
        assert_eq!(bp.focus.current, Some(template_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, template)));
        assert_eq!(get_scroll(&mut bp), (13., 37.));
    }

    #[test]
    fn w52_template_back_reveals_exact_card_after_reflow() {
        let ctx = Context::default();
        let current = origin(54321);
        let mut bp = virtual_controller(&ctx, current.game);
        let template = ControllerTemplateId::ALL[ControllerTemplateId::ALL.len() - 1];
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true)));
        frame(&ctx, |_| {
            set_scroll(&mut bp, (80.0, 80.0));
            assert!(update(&mut bp, Intent::Preview(template)));
        });
        set_scroll(&mut bp, (260.0, 260.0));
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(410.0, 220.0));
        let card = template_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, template);
        let mut previous_top = None;
        frame(&ctx, |ui| {
            bp.focus.begin(ui, None, false);
            let mut presses = vec![(Press::B, false), (Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut presses, true) && presses.is_empty());
            draw(&mut bp, ui, Some(&current), compact, 30.0, -260.0, 350.0, 1.5, egui::Color32::WHITE).unwrap();
            assert_eq!(bp.focus.current, Some(card));
            let (row, _) = bp.focus.focused().expect("exact returned card");
            assert!(!compact.contains_rect(row));
            previous_top = Some(row.top());
        });
        let (position, target) = get_scroll(&mut bp);
        assert_eq!(position, 80.0);
        assert!(target > position);
        set_scroll(&mut bp, (target, target)); // the existing scroller reaches its requested target
        frame(&ctx, |ui| {
            bp.focus.begin(ui, None, false);
            draw(&mut bp, ui, Some(&current), compact, 30.0, -target, 350.0, 1.5, egui::Color32::WHITE).unwrap();
            assert_eq!(bp.focus.current, Some(card));
            let (row, _) = bp.focus.focused().expect("same card after reflow");
            assert!(compact.intersect(ui.clip_rect()).contains_rect(row));
            assert!((previous_top.unwrap() - row.top() - (target - position)).abs() < 0.5);
        });
        assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
    }

    #[test]
    fn w53_template_back_keeps_visible_card_at_the_settled_scroll_destination() {
        let ctx = Context::default();
        let current = origin(54321);
        let mut bp = virtual_controller(&ctx, current.game);
        let template = ControllerTemplateId::WebBrowser;
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(410.0, 220.0));
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true)));
        let card = template_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, template);

        // Capture the real laid-out card, then open the preview during an
        // upward scroll animation, before its destination is reached.
        bp.focus.current = Some(card);
        let mut saved_pos = 0.0;
        frame(&ctx, |ui| {
            bp.focus.begin(ui, None, false);
            draw(&mut bp, ui, Some(&current), compact, 30.0, 0.0, 350.0, 1.5,
                egui::Color32::WHITE).unwrap();
            let (row, _) = bp.focus.focused().expect("exact original template card");
            assert!(row.top() > compact.bottom());
            assert!(row.height() + 24.0 < compact.height());
            saved_pos = row.top() - compact.top() - 24.0;
            set_scroll(&mut bp, (saved_pos, 0.0));
            assert!(update(&mut bp, Intent::Preview(template)));
        });
        frame(&ctx, |ui| {
            bp.focus.begin(ui, None, false);
            draw(&mut bp, ui, Some(&current), compact, 30.0, 0.0, 350.0, 1.5,
                egui::Color32::WHITE).unwrap();
        });
        frame(&ctx, |ui| {
            let mut presses = vec![(Press::B, false), (Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut presses, true) && presses.is_empty());
            bp.focus.begin(ui, None, false);
            draw(&mut bp, ui, Some(&current), compact, 30.0, 0.0, 350.0, 1.5,
                egui::Color32::WHITE).unwrap();
            assert_eq!(bp.focus.current, Some(card));
            let (row, _) = bp.focus.focused().expect("returned card");
            assert!(compact.intersect(ui.clip_rect()).contains_rect(row));
        });
        let (position, target) = get_scroll(&mut bp);
        assert_eq!(position, saved_pos);
        // The saved target was 0, where this exact card was off-screen.
        assert!(target > 0.0 && target < position);
        set_scroll(&mut bp, (target, target));
        frame(&ctx, |ui| {
            bp.focus.begin(ui, None, false);
            draw(&mut bp, ui, Some(&current), compact, 30.0, -target, 350.0, 1.5,
                egui::Color32::WHITE).unwrap();
            assert_eq!(bp.focus.current, Some(card));
            let (row, _) = bp.focus.focused().expect("same card after scroll settles");
            assert!(compact.intersect(ui.clip_rect()).contains_rect(row));
        });
        assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
    }

    #[test]
    fn m51u_returned_card_accepts_first_independent_touch_without_neutral_repaint() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        for scale in [1.0f32, 1.25, 1.5] {
            let ctx=Context::default();
            let current=origin(54321);
            let mut bp=virtual_controller(&ctx,current.game);
            let option=ControllerTemplateId::GamepadWithJoystickTrackpad;
            frame(&ctx, |ui| assert!(open_from_hit(&mut bp,ui,current.clone(),view(),true)));
            frame(&ctx, |_| {
                set_scroll(&mut bp,(0.0,0.0));
                assert!(update(&mut bp,Intent::Preview(option)));
            });
            frame(&ctx, |ui| {
                bp.focus.begin(ui,None,false);
                draw(&mut bp,ui,Some(&current),view(),40.,0.,900.,scale,egui::Color32::WHITE).unwrap();
            });
            let card=template_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id,option);
            let mut point=None;
            frame(&ctx, |ui| {
                let mut presses=vec![(Press::B,false),(Press::A,false)];
                assert!(capture(&mut bp,ui.ctx(),&mut presses,true)&&presses.is_empty());
                bp.focus.begin(ui,None,false);
                draw(&mut bp,ui,Some(&current),view(),40.,0.,900.,scale,egui::Color32::WHITE).unwrap();
                assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen,Screen::List);
                assert_eq!(bp.focus.current,Some(card));
                let (rect,_)=bp.focus.focused().expect("returned card");
                assert!(view().intersect(ui.clip_rect()).contains_rect(rect));
                point=Some(rect.center());
            });
            let point=point.unwrap();
            let edge=|down|vec![Event::PointerMoved(point),Event::Touch {
                device_id:TouchDeviceId(1),id:TouchId(1),
                phase:if down{TouchPhase::Start}else{TouchPhase::End},pos:point,force:None},
                Event::PointerButton{pos:point,button:PointerButton::Primary,pressed:down,modifiers:Modifiers::NONE}];
            // No artificial empty frame is allowed between the verified return
            // paint and a fresh physical tap on the exact restored card.
            for down in [true,false] {
                frame_input(&ctx,edge(down),|ui| {
                    bp.focus.begin(ui,None,false);
                    draw(&mut bp,ui,Some(&current),view(),40.,0.,900.,scale,egui::Color32::WHITE).unwrap();
                });
                assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen,
                    if down {Screen::List}else{Screen::Preview(option)},"scale {scale}");
            }
        }
    }


    #[test]
    fn m51u_old_back_release_cannot_retarget_returned_card() {
      use crate::bigpicture::focus::{Focus,Place};
      use egui::{Event,Modifiers,PointerButton,TouchDeviceId,TouchId,TouchPhase};
      let ctx=Context::default();let mut tex=crate::test_textures::FrameTextures::default();
      let clip=Rect::from_min_size(pos2(0.,0.),vec2(800.,600.));
      let row=Rect::from_min_size(pos2(40.,50.),vec2(292.,53.));
      let p=row.center();let back=Id::unique("old-preview-back");let card=Id::unique("return-card");
      let mut focus=Focus::default();focus.current=Some(back);
      let edge=|down,finger|vec![Event::PointerMoved(p),Event::Touch{device_id:TouchDeviceId(1),id:TouchId(finger),phase:if down{TouchPhase::Start}else{TouchPhase::End},pos:p,force:None},Event::PointerButton{pos:p,button:PointerButton::Primary,pressed:down,modifiers:Modifiers::NONE}];
      let frames=[(back,true,vec![],false),(back,true,edge(true,1),false),
          (card,false,vec![],false),(card,true,edge(false,1),false),
          (card,true,edge(true,2),false),(card,true,edge(false,2),true)];
      for (i,(id,armed,events,expected)) in frames.into_iter().enumerate() {
        let mut result=None;
        let mut out=ctx.run_ui(RawInput{screen_rect:Some(clip),time:Some(1.+i as f64*0.2),events,..Default::default()},|ui|{
          focus.begin(ui,None,false);focus.current=Some(id);
          let hclip=transition_hit_clip(&mut focus,clip,armed);
          let hit=focus.item(ui,id,row,hclip,Place::Page);
          result=Some((hit.activated,hit.response.is_some()));
        });tex.finish(&mut out);
        let (activated,response)=result.unwrap();
        if !armed {assert!(!response&&!activated);}
        assert_eq!(activated,expected,"held old Back frame {i}");
      }    }


    #[test]
    fn w52_unavailable_default_still_has_back_offline_but_no_layout_or_apply() {
        let ctx = Context::default();
        let current = Origin { actor_login: 0, online: false, ..origin(54321) };
        let mut bp = virtual_controller(&ctx, current.game);
        let template = ControllerTemplateId::OfficialGameDefault;
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true)));
        frame(&ctx, |_| assert!(update(&mut bp, Intent::Preview(template))));
        let shapes = frame(&ctx, |ui| {
            bp.focus.begin(ui, None, false);
            assert!(draw(&mut bp, ui, Some(&current), view(), 40., 0., 900., 1.,
                egui::Color32::WHITE).is_some());
            assert!(bp.focus.exists(back_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, Screen::Preview(template))));
        });
        assert!(has_text(&shapes, t!("Unavailable")) && has_text(&shapes, t!("Back")));
        assert!(!has_text(&shapes, "Apply") && !has_text(&shapes, "Nintendo ABXY"));
        frame(&ctx, |ui| {
            let mut input = vec![(Press::B, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut input, true));
            assert!(input.is_empty());
            assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
            assert!(draw(&mut bp, ui, Some(&current), view(), 40., 0., 900., 1.,
                egui::Color32::WHITE).is_some());
        });
        assert_eq!(bp.focus.current, Some(template_id(bp.settings.controller_templates.active.as_ref().unwrap().panel_id, template)));
    }

    #[test]
    fn w51_readonly_template_opener_requires_full_visible_geometry() {
        let ctx=Context::default();
        let current=origin(54321);
        let mut bp=virtual_controller(&ctx,current.game);
        frame(&ctx, |ui| {
            let clip=ui.clip_rect();
            let partial=Rect::from_min_size(pos2(clip.left()+20.0,clip.bottom()-12.0),vec2(300.0,54.0));
            assert!(partial.intersect(clip).is_positive());
            assert!(!clip.contains_rect(partial));
            assert!(!open_from_hit(&mut bp,ui,current.clone(),partial,true));
            assert!(!is_open(&bp));
        });
        frame(&ctx, |ui| {
            let clip=ui.clip_rect();
            let full=Rect::from_min_size(clip.min+vec2(20.0,20.0),vec2(300.0,54.0));
            assert!(clip.contains_rect(full));
            assert!(open_from_hit(&mut bp,ui,current.clone(),full,true));
        });
        assert!(is_open(&bp));
    }

    #[test]
    fn w40_readonly_template_direct_back_cannot_cascade_same_frame() {
        let ctx = Context::default();
        let current = origin(54321);
        let mut bp = virtual_controller(&ctx, current.game);
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true)));
        frame(&ctx, |_| assert!(update(&mut bp, Intent::Preview(ControllerTemplateId::NintendoFaceLayout))));
        frame(&ctx, |_| {
            assert!(handle_direct_back(&mut bp));
            assert!(handle_direct_back(&mut bp));
            assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
        });
        frame(&ctx, |_| {
            assert!(handle_direct_back(&mut bp));
            assert!(handle_direct_back(&mut bp));
            assert!(!is_open(&bp));
            assert_eq!(bp.page(), Page::Controller(current.game));
        });
    }

    #[test]
    fn w52_prepaint_back_cannot_restore_old_template_card_in_another_login() {
        let ctx = Context::default();
        let owner = origin(54321);
        let mut bp = virtual_controller(&ctx, owner.game);
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, owner.clone(), view(), true)));
        frame(&ctx, |_| {
            set_scroll(&mut bp, (58., 63.));
            assert!(update(&mut bp, Intent::Preview(ControllerTemplateId::NintendoFaceLayout)));
        });
        let newer = Origin { ui_login: owner.ui_login + 1, ..owner.clone() };
        let new_focus = Id::unique("next-login-card");
        bp.focus.current = Some(new_focus);
        set_scroll(&mut bp, (5., 8.));
        frame(&ctx, |ui| {
            let mut input = vec![(Press::B, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut input, true) && input.is_empty());
            assert_eq!(bp.focus.current, Some(new_focus));
            assert_eq!(get_scroll(&mut bp), (5., 8.));
            assert_eq!(draw(&mut bp, ui, Some(&newer), view(), 40., 0., 900., 1.,
                egui::Color32::WHITE), Some(0.0));
        });
        assert!(!is_open(&bp) && bp.settings.controller_templates.return_to.is_none());
        assert_eq!(bp.focus.current, Some(new_focus));
        assert_eq!(get_scroll(&mut bp), (5., 8.));
    }

    #[test]
    fn w45_template_return_does_not_replay_into_reconnected_same_app() {
        let ctx = Context::default();
        let current = origin(54321);
        let mut bp = virtual_controller(&ctx, current.game);
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true)));
        frame(&ctx, |_| assert!(handle_direct_back(&mut bp)));
        assert!(bp.settings.controller_templates.return_to.is_some());
        let other = Id::unique("synthetic-other-focus");
        bp.focus.current = Some(other);
        set_scroll(&mut bp, (7.0, 9.0));
        let newer = Origin { actor_login: current.actor_login + 1, ..current.clone() };
        restore_opener(&mut bp, &newer);
        assert_eq!(bp.focus.current, Some(other));
        assert!(bp.settings.controller_templates.return_to.is_none());

        assert_eq!(get_scroll(&mut bp), (7.0, 9.0));
        bp.settings.controller_templates.return_to = Some((current.clone(), (29.0, 51.0)));
        restore_opener(&mut bp, &current);
        assert_eq!(bp.focus.current, Some(opener_id(current.game)));
        assert!(bp.settings.controller_templates.return_to.is_none());
    }

    #[test]
    fn m5_templates_readonly_retires_wrong_owner_game_or_wake_without_opening_editor() {
        let ctx = Context::default();
        let first = origin(54321);
        let (source, wake) = Input::test_pair();
        for changed in [
            Origin { owner: first.owner + 1, ..first.clone() },
            Origin { ui_login: first.ui_login + 1, ..first.clone() },
            Origin { actor_login: first.actor_login + 1, ..first.clone() },
            Origin { actor_login: 0, online: false, ..first.clone() },
            Origin { game: first.game + 1, ..first.clone() },
            { wake(crate::odin_resume::Action::Resume); Origin { wake: Some(source.stamp()), ..first.clone() } },
        ] {
            let mut bp = virtual_controller(&ctx, first.game);
            frame(&ctx, |ui| {
                let rect = Rect::from_min_size(pos2(200., 100.), vec2(450., 54.));
                assert!(open_from_hit(&mut bp, ui, first.clone(), rect, true));
            });
            let next_focus = Id::unique("replacement-page-focus");
            bp.focus.current = Some(next_focus);
            set_scroll(&mut bp, (11.0, 17.0));
            frame(&ctx, |ui| {
                assert_eq!(draw(&mut bp, ui, Some(&changed), view(), 40., 0., 900., 1., egui::Color32::WHITE), Some(0.0));
                assert!(transition_frame(&bp, ui.ctx()));
            });
            assert!(!is_open(&bp));
            assert!(!super::super::controller_view::is_open(&bp));
            assert_eq!(bp.focus.current, Some(next_focus));
            assert_eq!(get_scroll(&mut bp), (11.0, 17.0));
            assert!(bp.settings.controller_templates.return_to.is_none());
        }
        let mut bp = virtual_controller(&ctx, first.game);
        bp.skin.set_skin(ActiveSkin::AuroraDefault);
        bp.sync_skin_with_ctx(&ctx);
        frame(&ctx, |ui| {
            assert!(!open_from_hit(&mut bp, ui, first.clone(), view(), true));
        });
    }

    #[test]
    fn m28j_stale_game_or_modal_overlay_never_swallows_back_or_retains_old_template() {
        let ctx = Context::default();
        let first = origin(54321);
        let mut bp = virtual_controller(&ctx, first.game);
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, first.clone(), view(), true)));
        frame(&ctx, |_| assert!(update(&mut bp, Intent::Preview(ControllerTemplateId::NintendoFaceLayout))));

        // A foreground modal overlay must own Back instead of the underlying template preview.
        bp.guide_chord_sheet = true;
        frame(&ctx, |_| {
            assert!(!handle_direct_back(&mut bp));
            assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen,
                Screen::Preview(ControllerTemplateId::NintendoFaceLayout));
        });
        bp.guide_chord_sheet = false;

        // Switching to another game's controller page must retire the stale preview without consuming B.
        bp.open(Page::Controller(99999), 0.2);
        frame(&ctx, |ui| {
            let mut presses = vec![(Press::B, false)];
            assert!(!capture(&mut bp, ui.ctx(), &mut presses, true));
            assert_eq!(presses, [(Press::B, false)]);
        });
        assert!(!is_open(&bp) && bp.settings.controller_templates.return_to.is_none());

        // Direct Back also retires a stale-game preview without eating the new game's Back.
        let mut bp = virtual_controller(&ctx, first.game);
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, first.clone(), view(), true)));
        frame(&ctx, |_| assert!(update(&mut bp, Intent::Preview(ControllerTemplateId::NintendoFaceLayout))));
        bp.open(Page::Controller(99999), 0.2);
        frame(&ctx, |_| {
            assert!(!handle_direct_back(&mut bp));
        });
        assert!(!is_open(&bp) && bp.settings.controller_templates.return_to.is_none());
    }

    #[test]
    fn m48v_builtin_unavailable_round_trip_retires_previous_preview_and_input() {
        let ctx = Context::default();
        let current = origin(54321);
        let mut bp = virtual_controller(&ctx, current.game);
        let built_in = ControllerTemplateId::NintendoFaceLayout;
        let unavailable = ControllerTemplateId::OfficialGameDefault;
        let compact = Rect::from_min_size(pos2(20., 0.), vec2(540., 470.));
        let draw_panel = |bp: &mut BigPicture, ui: &Ui| {
            bp.focus.begin(ui, None, false);
            draw(bp, ui, Some(&current), compact, 28., 0., 500., 1.5,
                egui::Color32::WHITE).expect("current pane")
        };
        let title = |id: ControllerTemplateId| format!("{} · #{}", i18n::tr(id.name_en()), current.game);
        frame(&ctx, |ui| assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true)));
        let old_panel = bp.settings.controller_templates.active.as_ref().unwrap().panel_id;

        for option in [built_in, unavailable, built_in] {
            let previous = if option == built_in { unavailable } else { built_in };
            let ready = frame(&ctx, |ui| {
                assert!(update(&mut bp, Intent::Preview(option)));
                let mut duplicate = vec![(Press::B, false), (Press::A, false)];
                assert!(capture(&mut bp, ui.ctx(), &mut duplicate, true) && duplicate.is_empty());
                assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen,
                    Screen::Preview(option));
                draw_panel(&mut bp, ui);
            });
            assert!(has_text(&ready, &title(option)));
            assert!(!has_text(&ready, &title(previous)) && !has_text(&ready, t!("Apply")));
            assert!(has_text(&ready, t!("Back")));
            assert_eq!(has_text(&ready, t!("Nintendo ABXY")), option == built_in);
            assert_eq!(has_text(&ready, t!("Unavailable")), option == unavailable);

            frame(&ctx, |ui| {
                let mut back = vec![(Press::B, false), (Press::A, false)];
                assert!(capture(&mut bp, ui.ctx(), &mut back, true) && back.is_empty());
                assert!(handle_direct_back(&mut bp));
                draw_panel(&mut bp, ui);
                assert_eq!(bp.settings.controller_templates.active.as_ref().unwrap().screen, Screen::List);
                assert_eq!(bp.focus.current, Some(template_id(old_panel, option)));
            });
        }

        frame(&ctx, |ui| {
            let mut back = vec![(Press::B, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut back, true));
            assert!(!is_open(&bp));
            assert!(!open_from_hit(&mut bp, ui, current.clone(), view(), true));
        });
        frame(&ctx, |ui| {
            assert!(open_from_hit(&mut bp, ui, current.clone(), view(), true));
            let active = bp.settings.controller_templates.active.as_ref().unwrap();
            assert_eq!(active.screen, Screen::List);
            assert_ne!(active.panel_id, old_panel);
            assert_ne!(back_id(active.panel_id, Screen::Preview(built_in)),
                back_id(old_panel, Screen::Preview(built_in)));
        });
    }

}
