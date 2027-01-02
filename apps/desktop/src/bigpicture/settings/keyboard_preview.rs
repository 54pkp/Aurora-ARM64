//! Visit-bound Settings theme preview. Actual OSK caps and candidates are
//! painted with a private sample; no input or preferences leave the preview.
use super::*;
use crate::bigpicture::{Press, osk};
use egui::{Color32, Stroke, StrokeKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Scope {
    visit: osk_position_dropdown::KeyboardPrefsVisit,
    owner: model::SteamId,
    epoch: u64,
    wake: u64,
}
impl Scope {
    /// A held touch belongs to the painted surface on which it began. A
    /// density or clip change can leave the button's logical rect unchanged.
    pub(super) fn pointer_id(self, ctx: &egui::Context, clip: Rect) -> Id {
        osk_position_dropdown::theme_preview_focus_id().with((self, ctx.pixels_per_point().to_bits(),
            [clip.min.x, clip.min.y, clip.max.x, clip.max.y].map(f32::to_bits)))
    }

    fn root_matches(self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        root(bp) && self.visit == osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx)
            && self.wake == current_wake_epoch()
    }
}

fn root(bp: &BigPicture) -> bool {
    osk_position_dropdown_root(bp) && listed_dropdown_root(bp)
        && bp.active && !bp.in_game() && !bp.is_lock_screen_active()
        && !bp.launch_modal_owns_input() && !bp.guide_chord_sheet
        && bp.shortcut_picker.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.settings.quick_chat_owned
}

pub(super) fn scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Scope> {
    super::keyboard_layout_picker::published_prefs(bp, ctx)?;
    owner_scope(bp, f, ctx)
}

fn owner_scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Scope> {
    if !root(bp) || f.app.demo || f.app.exiting || !crate::bigpicture::handoff::focused(ctx)
    { return None; }
    let owner = crate::bigpicture::identity::viewer(&f.app.state)?;
    let epoch = f.app.state.launch_epoch;
    (epoch != 0).then(|| Scope { visit: osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx),
        owner, epoch, wake: current_wake_epoch() })
}

#[derive(Clone, Copy)]
struct Touch { rect: Rect, frame: u64 }

#[derive(Clone, Copy)]
enum PreviewEdge { Direction(Dir), Confirm }

// egui's aggregate pointer position discards intermediate positions and
// native cancellation. Witness the whole projected contact on this cap or
// Back rect, not just its endpoints. A move out and back in one raw batch
// is still a drag; the shared projection rejects cancelled/ambiguous batches.
fn preview_contact_inside(events: &[egui::Event], rect: Rect, held_before: bool) -> bool {
    use egui::{Event, PointerButton, TouchPhase};
    if crate::bigpicture::input::primary_projection(events, held_before).retired.is_some() {
        return false;
    }
    let mut held = held_before;
    for event in events {
        match *event {
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } => {
                if (held || pressed) && !rect.contains(pos) { return false; }
                held = pressed;
            }
            Event::PointerMoved(pos) if held && !rect.contains(pos) => return false,
            Event::Touch { pos, phase: TouchPhase::Start | TouchPhase::Move | TouchPhase::End, .. }
                if !rect.contains(pos) => return false,
            _ => {}
        }
    }
    true
}


#[derive(Default)]
struct PreviewKeys {
    keyboard: Option<osk::ThemePreviewState>,
    surface: Option<(u64, osk::ThemePreviewPaint)>,
    focus: Option<Id>,
    held: Option<(osk::ThemePreviewHit, u64)>,
    edge: Option<(u64, PreviewEdge)>,
}

impl PreviewKeys {
    fn retire_hits(&mut self) {
        self.surface = None;
        self.focus = None;
        self.held = None;
        self.edge = None;
    }

    fn same_surface(prior: &osk::ThemePreviewPaint, current: &osk::ThemePreviewPaint) -> bool {
        prior.layout == current.layout
            && prior.composition_revision == current.composition_revision
            && prior.modifiers == current.modifiers
            && prior.emoji_page == current.emoji_page
            && prior.hits == current.hits
    }

    fn reconcile_focus(&mut self, painted: &osk::ThemePreviewPaint, frame: u64, fresh: bool) {
        let current = self.focus.and_then(|id| painted.hits.iter().find(|hit| hit.id == id));
        let keep = current.is_some_and(|current| self.surface.as_ref().is_none_or(|(seen, prior)| {
            if prior.layout == painted.layout { return true; }
            // A local layout switch can move the Globe without changing its
            // identity or action. Match it against the new paint for focus
            // only. Reflow does not change this identity; input below still
            // requires an unchanged, exactly witnessed surface.
            fresh && seen.checked_add(1) == Some(frame)
                && prior.hits.iter().any(|old| {
                    let mut old = *old;
                    old.rect = current.rect;
                    old == *current
                })
        }));
        if !keep { self.focus = painted.hits.first().map(|hit| hit.id); }
    }

    fn actual_touch(
        &mut self, frame: u64, hit: Option<osk::ThemePreviewHit>,
        pressed: bool, down: bool, released: bool,
    ) -> Option<osk::ThemePreviewHit> {
        let Some(hit) = hit else { self.held = None; return None; };
        if pressed {
            self.held = (!released).then_some((hit, frame));
            return None;
        }
        if released {
            return self.held.take()
                .filter(|(start, at)| *start == hit && *at < frame).map(|_| hit);
        }
        if !down || self.held.is_some_and(|(start, _)| start != hit) { self.held = None; }
        None
    }

    fn choose_painted_key(
        &mut self, ctx: &egui::Context, painted: &osk::ThemePreviewPaint, frame: u64,
        exact: bool, contact: bool, back: bool,
    ) -> Option<osk::ThemePreviewHit> {
        let (pos, pressed, down, released) = ctx.input(|i| (i.pointer.interact_pos(),
            i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released()));
        let held_before = self.held.is_some();
        let valid_batch = ctx.input(|i| crate::bigpicture::input::primary_projection(
            &i.raw.events, held_before).retired.is_none());
        let at_pointer = (exact && !back && valid_batch)
            .then(|| pos.and_then(|pos| painted.hits.iter().find(|h| h.rect.contains(pos)).copied()))
            .flatten()
            .filter(|hit| ctx.input(|i| preview_contact_inside(&i.raw.events, hit.rect, held_before)));
        let chosen = self.actual_touch(frame, at_pointer, pressed, down, released);
        let edge = self.edge.take().filter(|(seen, _)|
            *seen == frame && exact && valid_batch && !contact && !back && self.held.is_none());
        match (chosen, edge.map(|(_, edge)| edge)) {
            (Some(hit), _) => Some(hit),
            (None, Some(PreviewEdge::Confirm)) =>
                painted.hits.iter().find(|h| Some(h.id) == self.focus).copied(),
            (None, Some(PreviewEdge::Direction(dir))) => {
                if let Some(id) = painted.neighbor(self.focus, dir) && self.focus != Some(id) {
                    self.focus = Some(id);
                    ctx.request_repaint();
                }
                None
            }
            _ => None,
        }
    }
}

struct Visit {
    scope: Scope,
    prefs: OskPreferences,
    scroll: (f32, f32),
    opened: u64,
    painted: Option<u64>,
    back: bool,
    touch: Option<Touch>,
    geometry: SettingsPickerGeometry,
    keys: PreviewKeys,
}
impl Visit {
    fn refresh_snapshot(&mut self, actual: Option<&OskPreferences>) {
        if let Some(actual) = actual {
            if &self.prefs == actual { return; }
            // The private preview owns a detached copy of the actual renderer.
            // A changed published layout/theme must reach that copy, not just
            // the modal title. Retire its old caps and sample together.
            if self.prefs.current_layout != actual.current_layout
                || self.prefs.enabled_languages != actual.enabled_languages
                || self.prefs.theme != actual.theme
                || self.prefs.scale_pct != actual.scale_pct
                || self.prefs.opacity_pct != actual.opacity_pct
            {
                self.keys = PreviewKeys::default();
            }
            self.prefs = actual.clone();
        }
        self.painted = None;
        self.back = false;
        self.touch = None;
        self.keys.retire_hits();
    }

    fn fresh(&self, frame: u64) -> bool {
        frame > self.opened && self.painted.is_some_and(|p| p == frame || p.checked_add(1) == Some(frame))
    }

    fn touch_close(&mut self, frame: u64, rect: Rect, pos: Option<egui::Pos2>,
        pressed: bool, down: bool, released: bool, allowed: bool) -> bool
    {
        let inside = allowed && pos.is_some_and(|p| rect.contains(p));
        if !inside { self.touch = None; return false; }
        if pressed { self.touch = Some(Touch { rect, frame }); }
        let close = released && self.touch.take().is_some_and(|t| t.rect == rect && t.frame < frame);
        if !down && !pressed { self.touch = None; }
        close
    }
}

#[derive(Default)]
pub(super) struct Preview {
    visit: Option<Visit>,
    closed: Option<(egui::ViewportId, u64)>,
    opener: Option<(Scope, Rect, Rect, u64, u32)>,
}
impl Preview {
    pub(super) fn is_open(&self) -> bool { self.visit.is_some() }
    pub(super) fn clear(&mut self) { *self = Self::default(); }
    pub(super) fn closed_this_frame(&self, ctx: &egui::Context) -> bool {
        self.closed == Some((ctx.viewport_id(), ctx.cumulative_frame_nr()))
    }
    /// The previous actual visible button is the opening witness. A new
    /// account/visit, same-frame repaint, clipping or relayout retires it.
    pub(super) fn observe_button(&mut self, ctx: &egui::Context, owner: Option<Scope>,
        rect: Rect, clip: Rect) -> bool {
        if ctx.will_discard() || ctx.current_pass_index() != 0 { return false; }
        let frame = ctx.cumulative_frame_nr();
        let next = owner.filter(|_| rect.is_positive() && clip.contains_rect(rect));
        let previous = self.opener.take();
        let dpr = ctx.pixels_per_point().to_bits();
        self.opener = next.map(|s| (s, rect, clip, frame, dpr));
        next.is_some_and(|s| previous.is_some_and(|(old,r,c,seen,old_dpr)|
            old==s && r==rect && c==clip && dpr==old_dpr && seen.checked_add(1)==Some(frame)))
    }

    fn close(&mut self, ctx: &egui::Context) {
        self.visit = None;
        self.opener = None;
        self.closed = Some((ctx.viewport_id(), ctx.cumulative_frame_nr()));
        ctx.request_repaint();
    }
}

pub(super) fn neighbor(rows: &[Id], source: Option<Id>, dir: Option<Dir>) -> Option<Id> {
    let theme = osk_position_dropdown::theme_root_focus_id();
    let preview = osk_position_dropdown::theme_preview_focus_id();
    if !rows.contains(&theme) || !rows.contains(&preview) { return None; }
    let shop = Id::unique(("bp-set-row", KEYBOARD, "osk-points-shop"));
    // The preview is the theme row's independent horizontal action even when
    // long font ink forces it below the selector. Do not let geometric Down
    // change the reading order at a different font, density, or width.
    // An unavailable Points Shop paints only a passive Info card, so it
    // cannot supply this three-row witness. No stale/generated target.
    let adjacent_shop = rows.windows(3).any(|group| group == [theme, preview, shop]);
    match (source, dir) {
        (Some(id), Some(Dir::Right)) if id == theme => Some(preview),
        (Some(id), Some(Dir::Left)) if id == preview => Some(theme),
        (Some(id), Some(Dir::Down)) if adjacent_shop && (id == theme || id == preview) => Some(shop),
        (Some(id), Some(Dir::Up)) if adjacent_shop && id == shop => Some(theme),
        _ => None,
    }
}

pub(super) fn button_rect(row: Rect, layout: SettingsDropdownLayout, gap: f32) -> Rect {
    settings_keyboard_theme_swatch_rect(row, layout)
        .filter(|rect| rect.is_positive() && rect.is_finite() && row.contains_rect(*rect))
        .unwrap_or_else(|| {
        let side = (steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * layout.paint_scale).min(row.width());
        let right = row.left() + layout.columns.selector_right;
        let left = (right - side).clamp(row.left(), (row.right() - side).max(row.left()));
        Rect::from_min_size(pos2(left, row.bottom() + gap), vec2(side, side))
    })
}

/// Official 40 CSS button, 24 CSS grey keyboard/up mark. Pure vector shapes,
/// no copied artwork or miniature palette pretending to be interactive.
pub(super) fn paint_button(p: &Painter, r: Rect, focused: bool, eligible: bool) {
    if !r.is_positive() || !r.is_finite() { return; }
    let p = p.with_clip_rect(r.intersect(p.clip_rect()));
    let s = r.width().min(r.height()) / 40.0;
    let fill = if focused && eligible { Color32::WHITE } else { steam_skin_settings::COLOR_SETTING_SELECTOR };
    let ink = if focused && eligible { Color32::from_rgb(39, 43, 50) }
        else if eligible { Color32::from_rgb(220, 222, 223) } else { Color32::GRAY };
    p.rect_filled(r, paint::radius(2.0 * s), fill);
    let c = r.center();
    let pos = |x: f32, y: f32| c + vec2(x*s, y*s);
    p.add(egui::Shape::convex_polygon(vec![pos(-4.,-6.), pos(0.,-10.), pos(4.,-6.)], ink, Stroke::NONE));
    let board = Rect::from_min_max(pos(-11.,-4.), pos(11.,8.));
    p.rect_filled(board, paint::radius(0.8*s), ink);
    for y in [-1.5, 1.5] {
        for x in [-8.,-4.,0.,4.,8.] {
            p.rect_filled(Rect::from_center_size(pos(x,y),vec2(1.6*s,1.5*s)),0.0,fill);
        }
    }
    p.rect_filled(Rect::from_center_size(pos(0.,5.),vec2(12.*s,1.7*s)),0.0,fill);
}

pub(super) fn open(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    let Some(scope) = scope(bp, f, ctx) else { return false };
    if settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
        || ctx.will_discard() || ctx.current_pass_index() != 0 { return false; }
    let scroll = bp.scroller("rows");
    let scroll = (scroll.pos, scroll.target);
    bp.settings.keyboard_preview.visit = Some(Visit { scope, prefs: bp.settings.osk_prefs.clone(),
        scroll, opened: ctx.cumulative_frame_nr(), painted: None, back: false, touch: None, geometry: Default::default(), keys: Default::default() });
    restore_listed_choice(bp, KEYBOARD, osk_position_dropdown::theme_preview_focus_id());
    ctx.request_repaint();
    true
}

/// Context-free B reserves only this child's Back; the real Frame validates
/// the owner/epoch before restoring any previous geometry.
pub(super) fn reserve_back(bp: &mut BigPicture) -> bool {
    if !root(bp) { return false; }
    let Some(visit) = bp.settings.keyboard_preview.visit.as_mut() else { return false; };
    visit.back = true;
    true
}

pub(super) fn capture(bp: &mut BigPicture, ctx: &egui::Context,
    presses: &mut Vec<(Press,bool)>, foreground: bool, focused: bool) -> SettingsDropdownFrame {
    let valid = bp.settings.keyboard_preview.visit.as_ref().is_some_and(|v| {
        v.scope.root_matches(bp,ctx)
    });
    if !foreground || !focused || !valid {
        bp.settings.keyboard_preview.close(ctx);
        if !foreground { return SettingsDropdownFrame::default(); }
    } else if let Some(visit) = bp.settings.keyboard_preview.visit.as_mut() {
        let escape = ctx.input(|i|i.events.iter().any(|e|matches!(e,
            egui::Event::Key { key: egui::Key::Escape, pressed:true, repeat:false,.. })));
        let back = presses.iter().any(|&(p,repeat)| p==Press::B && !repeat);
        if escape || back { visit.back = true; }
        let mut edges = presses.iter().filter_map(|&(press, repeat)| match press {
            Press::Move(dir) => Some(PreviewEdge::Direction(dir)),
            Press::A if !repeat => Some(PreviewEdge::Confirm),
            _ => None,
        });
        let edge = edges.next().filter(|_| edges.next().is_none() && !escape && !back);
        visit.keys.edge = edge.map(|edge| (ctx.cumulative_frame_nr(), edge));
    }
    presses.clear();
    SettingsDropdownFrame { blocks_background:true, ..Default::default() }
}

pub(super) fn current_valid(bp: &BigPicture, f: &Frame, ui: &Ui) -> bool {
    bp.settings.keyboard_preview.visit.as_ref().is_some_and(|v| {
        owner_scope(bp, f, ui.ctx()) == Some(v.scope) && ui.is_enabled()
    })
}

fn preview_notice_keys(painted: &osk::ThemePreviewPaint, board: Rect, clip: Rect) -> Option<Rect> {
    painted.hits.iter().map(|hit| hit.rect.intersect(board).intersect(clip))
        .filter(|r| r.is_finite() && r.is_positive()).reduce(|a,b| a.union(b))
}

fn clear_notice_regions(ctx: &egui::Context) {
    use crate::shell::{KeyboardNoticeRegion as R, set_keyboard_notice_region};
    for region in [R::PreviewKeys, R::PreviewBack, R::PreviewSample] {
        set_keyboard_notice_region(ctx, region, None);
    }
}

fn finish(bp: &mut BigPicture, ctx: &egui::Context, visit: Visit, restore: bool) {
    clear_notice_regions(ctx);
    bp.settings.keyboard_preview.close(ctx);
    if restore {
        let scroll = bp.scroller("rows");
        (scroll.pos,scroll.target) = visit.scroll;
        restore_listed_choice(bp, KEYBOARD, osk_position_dropdown::theme_preview_focus_id());
    }
}

struct PreviewChrome {
    board: Rect,
    close: Rect,
    sample_bounds: Rect,
}

// The sample is live text, not an option caption. Its row count can drop when
// the font shrinks: scaling by the old galley's total height can overshoot a
// readable wrapped layout. Refine the size within the reserved band instead.
fn preview_sample_label(
    painter: &Painter, sample: &str, size: f32, width: f32, room: f32,
) -> std::sync::Arc<egui::Galley> {
    let width = width.max(1.0);
    let layout = |size| painter.layout(sample.to_owned(), w::font(size), Color32::LIGHT_GRAY, width);
    let fits = |g: &egui::Galley| g.size().x <= width && g.size().y <= room;
    let mut best = layout(size);
    if fits(&best) { return best; }

    let (mut lo, mut hi) = (size.min(4.0), size);
    best = layout(lo);
    if !fits(&best) { return best; } // Preserve the existing minimum and clip guard.
    for _ in 0..6 {
        let mid = (lo + hi) * 0.5;
        let trial = layout(mid);
        if fits(&trial) { lo = mid; best = trial; } else { hi = mid; }
    }
    best
}

/// Keep a fixed band for the real keyboard and a separate return button.
fn preview_chrome(
    painter: &Painter, card: Rect, scale: f32, title: &str, sample: &str,
) -> PreviewChrome {
    let pad = (18.0 * scale).min(card.width() * 0.06).min(card.height() * 0.055);
    let footer_h = (44.0 * scale).min(card.height() * 0.15);
    let close = Rect::from_min_size(
        pos2(card.left() + pad, card.bottom() - pad - footer_h),
        vec2((120.0 * scale).min(card.width() - 2.0 * pad), footer_h),
    );
    let left = card.left() + pad;
    let right = card.right() - pad;
    let top = card.top() + pad;
    let width = right - left;
    let board_bottom = close.top() - pad;
    let chrome = board_bottom - top;
    let sample_room = chrome * 0.17;
    // A growing visit-local sample may wrap, but cannot move the caps that just
    // produced it. Reserve its full band; keep a usable board on short screens.
    let board_room = card.height() * 0.41;
    let title_room = (chrome * 0.20).min((chrome - sample_room - pad - board_room).max(0.0));
    let text = crate::bigpicture::steam_ui::settings_paint::text_scale_factor(
        crate::bigpicture::steam_ui::settings_paint::native_text_scale_pct(painter.ctx()));
    let title = super::dropdowns::fitted_option_label(painter, title,
        w::font_bold((24.0 * scale * text).min(card.height() * 0.055 * text)), Color32::WHITE, width, title_room);
    let label = preview_sample_label(painter, sample,
        (16.0 * scale * text).min(card.height() * 0.035 * text), width, sample_room);
    let desc_y = top + title.size().y.min(title_room) + pad * 0.5;
    painter.with_clip_rect(Rect::from_min_max(pos2(left, top), pos2(right, top + title_room)))
        .galley(pos2(left, top), title, Color32::WHITE);
    let desc_origin = pos2(left, desc_y);
    let desc_clip = Rect::from_min_max(desc_origin, pos2(right, desc_y + sample_room));
    let sample_bounds = Rect::from_min_size(desc_origin, label.size())
        .intersect(desc_clip)
        .intersect(painter.clip_rect());
    painter.with_clip_rect(desc_clip).galley(desc_origin, label, Color32::LIGHT_GRAY);
    let board = Rect::from_min_max(pos2(left, desc_clip.bottom() + pad * 0.5), pos2(right, board_bottom));
    PreviewChrome { board, close, sample_bounds }
}

pub(super) fn draw(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, screen: Rect) {
    clear_notice_regions(ui.ctx());
    let valid = current_valid(bp,f,ui);
    let Some(mut visit) = bp.settings.keyboard_preview.visit.take() else { return; };
    let ctx = ui.ctx().clone();
    if !valid { finish(bp, &ctx, visit, false); return; }
    // The real host's drawer rectangle excludes the footer but can still
    // start at the top of the screen. Use the retained chrome-safe body for
    // layout, clipping, contact witnesses, and notice geometry together.
    let screen = settings_picker_body(screen, f.view)
        .intersect(ctx.content_rect()).intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    if !screen.is_finite() || !screen.is_positive() {
        // A legitimate visit whose surface disappeared must not trap input
        // behind an invisible modal. Return to its still-live opener.
        finish(bp, &ctx, visit, true);
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    let current = super::keyboard_layout_picker::published_prefs(bp, &ctx);
    let first_pass = !ctx.will_discard() && ctx.current_pass_index() == 0;
    let back = std::mem::take(&mut visit.back);
    let contact = picker_pointer_active(ui);
    // B/Escape returns from the local Emoji subpage or dismisses the
    // witnessed visit. Reflow invalidates key edges, not this explicit Back.
    // The outer touch Back still needs a fresh release on its exact geometry.
    if first_pass && visit.fresh(frame) && !contact && back {
        if let Some(anchor) = visit.keys.keyboard.as_mut().and_then(osk::ThemePreviewState::back_from_emoji) {
            visit.keys.retire_hits();
            visit.keys.focus = Some(anchor);
            visit.touch = None;
            ctx.request_repaint();
        } else {
            finish(bp, &ctx, visit, true);
            return;
        }
    }
    if first_pass { visit.refresh_snapshot(current); }
    let fresh = visit.fresh(frame) && first_pass && current.is_some();
    // The launcher Settings page may paint at a different scale from ROOT.
    // Its same-pass recorded geometry is authoritative; a detached draw has
    // no such witness and must use the current Frame rather than a stale one.
    let s = primitives::sanitize_scale(display::recorded_settings_page_scale(&ctx).unwrap_or(f.s));
    // Like the layout checklist, this local sheet uses the committed text
    // preference, never the transient Display/Accessibility paint preview.
    let text_pct = bp.settings.ensure_accessibility_loaded().ui_text_scale_pct;
    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
    let (reflow, retired) = visit.geometry.observe_surface(&ctx, screen, s, None, contact);
    let stable = fresh && !reflow && !retired;
    let card = Rect::from_center_size(screen.center(), vec2(screen.width()*0.94, screen.height()*0.88));
    let _shell = primitives::sp_modal_shell(ui,screen,card,1.0,None,s);
    let p = ui.painter().with_clip_rect(card.intersect(screen));
    let title = format!("{} · {}",t!("Keyboard theme"),visit.prefs.theme.display_name(i18n::language()));
    // The sample is owned by this visit, never copied from an active field.
    // The visual focus borrows the immediately preceding paint, not the
    // live Focus map. The OSK verifies its semantic and physical cap again.
    let focus = visit.keys.surface.as_ref().filter(|(seen, _)|
        stable && !back && seen.checked_add(1) == Some(frame))
        .and_then(|(_, previous)| visit.keys.focus.map(|id| (previous, id)));
    let visual_focus = focus.map(|(_, id)| id);
    let keyboard = visit.keys.keyboard.get_or_insert_with(|| osk::ThemePreviewState::new(&visit.prefs));
    let mut sample = t!("Preview").to_owned();
    if !keyboard.sample().is_empty() {
        sample.push_str(": ");
        sample.push_str(keyboard.sample());
    }
    let PreviewChrome { board, close, sample_bounds } = preview_chrome(&p, card, s, &title, &sample);
    let painted = keyboard.paint_with_focus(ui, &f.t, board, s, focus);
    // Only dimensions, never labels/sample text or key IDs, enter shell.
    let keys_notice = painted.as_ref().and_then(|painted| preview_notice_keys(painted, board, p.clip_rect()));
    p.rect_filled(close,paint::radius(2.0*s),steam_skin_settings::COLOR_SETTING_SELECTOR);
    p.rect_stroke(close,paint::radius(2.0*s),Stroke::new(1.0,Color32::WHITE),StrokeKind::Inside);
    let text = crate::bigpicture::steam_ui::settings_paint::text_scale_factor(text_pct);
    let back_label = super::dropdowns::fitted_option_label(&p, t!("Back"),
        w::font((16.0*s*text).min(close.height()*0.5*text)), Color32::WHITE, close.width()*0.86, close.height()*0.90);
    p.with_clip_rect(close).galley(close.center() - back_label.size()*0.5, back_label, Color32::WHITE);
    let (pos,pressed,down,released)=ui.input(|i|(i.pointer.interact_pos(),i.pointer.primary_pressed(),
        i.pointer.primary_down(),i.pointer.primary_released()));
    let hit = close.is_positive() && p.clip_rect().contains_rect(close);
    let back_path = ctx.input(|i| preview_contact_inside(&i.raw.events, close, visit.touch.is_some()));
    let close_now = visit.touch_close(frame,close,pos,pressed,down,released,stable && hit && back_path);
    if close_now { finish(bp,&ctx,visit,true); return; }
    if let Some(painted) = painted {
        if ui.is_visible() && !ctx.will_discard() && ctx.current_pass_index() == 0 {
            let keys = &mut visit.keys;
            let exact = stable && keys.surface.as_ref().is_some_and(|(seen, previous)|
                seen.checked_add(1) == Some(frame) && PreviewKeys::same_surface(previous, &painted));
            if !exact { keys.held = None; }
            keys.reconcile_focus(&painted, frame, fresh && !back);
            let chosen = keys.choose_painted_key(&ctx, &painted, frame, exact, contact, back);
            // The next paint can safely use the cap set just witnessed. In
            // particular, don't leave the first/reflowed frame permanently idle.
            if !retired && keys.focus.is_some() && (!exact || visual_focus != keys.focus) {
                ctx.request_repaint();
            }
            if let Some(chosen) = chosen {
                let keyboard = keys.keyboard.as_mut().expect("painted preview has local state");
                if keyboard.activate(chosen) { finish(bp,&ctx,visit,true); return; }
                // Repaint before admitting any later action. Even same-position
                // Pinyin words or identical key IDs in the new language are not
                // interchangeable with what the frame just showed.
                keys.focus = Some(keyboard.focus_after_activation(chosen));
                keys.held = None;
                keys.edge = None;
                visit.touch = None;
                ctx.request_repaint();
            }
            keys.surface = Some((frame, painted));
        }
        visit.painted = Some(frame);
    } else {
        visit.keys.retire_hits();
        if hit { visit.painted = Some(frame); }
    }
    if ui.is_visible() && ui.is_enabled() && !ctx.will_discard() {
        use crate::shell::{KeyboardNoticeRegion as R, set_keyboard_notice_region};
        let clip = p.clip_rect().intersect(screen);
        set_keyboard_notice_region(&ctx, R::PreviewKeys, keys_notice);
        set_keyboard_notice_region(&ctx, R::PreviewBack, Some(close.intersect(clip)));
        set_keyboard_notice_region(&ctx, R::PreviewSample, Some(sample_bounds.intersect(clip)));
    }
    bp.settings.keyboard_preview.visit=Some(visit);
}

#[cfg(test)]
mod tests {
    use super::*;

    // The four real preview replays run in their existing private exact child.
    // Keep the original language/surface pairs, and let the verification seat
    // request the reversed order in a separate child without shared settings.
    const PREVIEW_LOCALE_ORDER: &str = "AURORA_M40C_PREVIEW_LOCALE_ORDER";

    fn reversed_preview_locale_order() -> bool {
        std::env::var(PREVIEW_LOCALE_ORDER).as_deref() == Ok("reverse")
    }

    fn preview_startup_locale() -> i18n::Lang {
        if reversed_preview_locale_order() {
            i18n::Lang::SimplifiedChinese
        } else {
            i18n::Lang::English
        }
    }

    fn preview_locale_cases<T>(cases: impl IntoIterator<Item = (i18n::Lang, T)>) -> Vec<(i18n::Lang, T)> {
        let mut cases: Vec<_> = cases.into_iter().collect();
        if reversed_preview_locale_order() { cases.reverse(); }
        cases
    }

    // CURRENT is process-global. Capture before the real app constructor
    // changes it, install the requested UI locale afterwards, and restore
    // even on unwind. This guard belongs only to each isolated test fixture.
    struct PreviewUiLocale {
        previous: i18n::Lang,
        requested: i18n::Lang,
    }

    impl PreviewUiLocale {
        fn capture(requested: i18n::Lang) -> Self {
            Self { previous: i18n::language(), requested }
        }

        fn install_after_constructor(&self) {
            i18n::set_language(self.requested);
            self.assert_current();
        }

        fn assert_current(&self) {
            assert_eq!(i18n::language(), self.requested, "actual preview UI locale");
        }
    }

    impl Drop for PreviewUiLocale {
        fn drop(&mut self) {
            i18n::set_language(self.previous);
        }
    }

    struct PreviewFrame {
        shapes: Vec<egui::epaint::ClippedShape>,
        notices: [Option<Rect>; 4],
    }

    /// Use the real Settings button, capture and modal painter. The host has
    /// an isolated synthetic viewer, no real owner, prefs writer or network.
    struct PreviewHarness<'a> {
        ctx: egui::Context,
        textures: crate::test_textures::FrameTextures,
        bp: &'a mut BigPicture,
        app: &'a mut crate::app::SteamApp,
        now: f64,
        scale: f32,
        density: Option<f32>,
        auto_geometry: bool,
        // The recorded Settings geometry is distinct from ROOT Frame.s.
        observed_panel: Option<f32>,
        // Optional known UIW121 paint witness, only on detached modal frames.
        modal_panel_witness: Option<f32>,
        screen: Rect,
        // The enclosing root owns the guard until both pinned owners drop.
        ui_locale: &'a PreviewUiLocale,
    }

    // A Box::new(make()) still materializes a large constructor return
    // slot in debug builds. Allocate the unpolled future before invoking make:
    // its live value is then stored across an immediately ready boundary.
    // Match the same-thread staged test fixtures in detail_status_thread and
    // power; there is neither another executor nor a different stack.
    #[inline(never)]
    fn preview_fixture_storage<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value);
        })
    }

    #[inline(never)]
    fn with_preview_fixture<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
        use std::future::Future;
        use std::task::{Context, Waker};
        let mut storage = preview_fixture_storage(make, visit);
        assert!(storage.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
    }

    #[test]
    fn m40e_preview_storage_keeps_borrowed_owners_on_same_thread_and_drops_on_unwind() {
        use std::cell::RefCell;
        use std::panic::{AssertUnwindSafe, catch_unwind};

        // Numerical dummy storage only: exercise the exact staged helper,
        // not an app constructor or a simulated product UI.
        struct Owner<'a, const N: usize> {
            bytes: [u8; N],
            drops: &'a RefCell<Vec<&'static str>>,
            label: &'static str,
        }
        impl<const N: usize> Drop for Owner<'_, N> {
            fn drop(&mut self) { self.drops.borrow_mut().push(self.label); }
        }

        let thread = std::thread::current().id();
        for fail in [false, true] {
            let drops = RefCell::new(Vec::new());
            let result = catch_unwind(AssertUnwindSafe(|| {
                let _locale_guard = Owner { bytes: [], drops: &drops, label: "locale" };
                with_preview_fixture(
                    || {
                        assert_eq!(std::thread::current().id(), thread);
                        Owner { bytes: [1u8; 128 * 1024], drops: &drops, label: "host" }
                    },
                    |host| {
                        let address = host.bytes.as_ptr();
                        with_preview_fixture(
                            || Owner { bytes: [2u8; 64 * 1024], drops: &drops, label: "page" },
                            |page| {
                                assert_eq!(std::thread::current().id(), thread);
                                assert_eq!(host.bytes.as_ptr(), address);
                                host.bytes[0] = 3;
                                page.bytes[0] = 4;
                                assert_eq!((host.bytes[0], page.bytes[0]), (3, 4));
                                assert!(drops.borrow().is_empty());
                                if fail { panic!("intentional staged visitor failure"); }
                            },
                        );
                        assert_eq!(host.bytes.as_ptr(), address);
                        assert_eq!(host.bytes[0], 3);
                        assert_eq!(&*drops.borrow(), &["page"]);
                    },
                );
            }));
            assert_eq!(result.is_err(), fail);
            if let Err(payload) = result {
                assert_eq!(payload.downcast_ref::<&str>(), Some(&"intentional staged visitor failure"));
            }
            assert_eq!(&*drops.borrow(), &["page", "host", "locale"]);
        }
    }

    impl PreviewHarness<'_> {
        #[inline(never)]
        fn with_keyboard_root(
            ui_language: i18n::Lang, language: OskInputLanguage, scale: f32,
            visit: impl FnOnce(&mut PreviewHarness<'_>),
        ) {
            let ui_locale = PreviewUiLocale::capture(ui_language);
            eprintln!("[preview-locale] constructor:begin requested={ui_language:?}");
            with_preview_fixture(
                || {
                    let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
                    eprintln!("[preview-stack] kittest:ready");
                    crate::app::SteamApp::new(&cc, None)
                },
                |app| {
                    eprintln!("[preview-stack] host:stored");
                    Self::seed_app(app, &ui_locale, ui_language);
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    with_preview_fixture(BigPicture::default, |bp| {
                        eprintln!("[preview-stack] page:stored");
                        Self::seed_page(bp, &ctx, language);
                        let mut h = PreviewHarness {
                            ctx,
                            textures: Default::default(),
                            bp,
                            app,
                            now: 1.0,
                            scale,
                            density: None,
                            auto_geometry: false,
                            observed_panel: None,
                            modal_panel_witness: None,
                            screen: Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0 / scale, 1080.0 / scale)),
                            ui_locale: &ui_locale,
                        };
                        visit(&mut h);
                    });
                },
            );
        }

        #[inline(never)]
        fn seed_app(app: &mut crate::app::SteamApp, ui_locale: &PreviewUiLocale, ui_language: i18n::Lang) {
            assert!(app.demo, "the fixture starts from its isolated offline profile");
            let startup = i18n::language();
            eprintln!("[preview-locale] constructor:ready startup={startup:?} requested={ui_language:?}");
            assert_eq!(startup, preview_startup_locale(), "actual isolated --lang startup before fixture locale");
            // Both directions deliberately expose the pre-fix mismatch. The
            // explicit expected option is not read from the overwritten CURRENT.
            use crate::bigpicture::osk_prefs::OskPositionMode;
            if matches!((startup, ui_language),
                (i18n::Lang::English, i18n::Lang::French)
                | (i18n::Lang::SimplifiedChinese, i18n::Lang::English))
            {
                assert_ne!(OskPositionMode::DockTop.display_name(startup),
                    OskPositionMode::DockTop.display_name(ui_language), "mismatched constructor locale is observable");
            }
            ui_locale.install_after_constructor();
            eprintln!("[preview-locale] before-fixture-context requested={ui_language:?}");
            app.demo = false;
            app.prefs.bigpicture_instant_menus = true;
            app.state = client::State::default();
            for e in [
                client::Event::ConnectingScoped { attempt: 9 },
                client::Event::LoggedIn { steam_id: 17, account: "settings-preview-fixture".into() },
                client::Event::LaunchEpoch { owner: 17, epoch: 3 },
                client::Event::Link(client::Link::Online),
            ] { app.state.apply(&e); }
        }

        #[inline(never)]
        fn seed_page(bp: &mut BigPicture, ctx: &egui::Context, language: OskInputLanguage) {
            bp.active = true;
            apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(ctx);
            bp.open_settings_at(KEYBOARD, 1.0);
            bp.settings.accessibility_loaded = true;
            bp.settings.accessibility_cfg.ui_text_scale_pct = 100;
            bp.settings.osk_prefs_loaded = true;
            bp.settings.osk_prefs = OskPreferences {
                enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
                current_layout: Some(language),
                ..Default::default()
            };
            notifications::publish_osk_prefs(ctx, &bp.settings.osk_prefs);
        }

        fn with_open(
            ui_language: i18n::Lang, language: OskInputLanguage, scale: f32,
            visit: impl FnOnce(&mut PreviewHarness<'_>),
        ) {
            Self::with_keyboard_root(ui_language, language, scale, |h| {
                Self::open_preview(h);
                visit(h);
            });
        }

        #[inline(never)]
        fn open_preview(h: &mut PreviewHarness<'_>) {
            h.frame(vec![], None, Some(false));
            h.frame(vec![], None, Some(false));
            let id = osk_position_dropdown::theme_preview_focus_id();
            assert!(h.bp.settings.root_row_ids.contains(&id));
            eprintln!("[preview-locale] actual-root-row:ready");
            h.bp.focus.current = Some(id);
            h.frame(vec![], None, Some(true));
            assert!(h.bp.settings.keyboard_preview.is_open(), "real Settings Preview opened");
            eprintln!("[preview-locale] actual-preview:opened");
            h.settle();
        }

        fn frame(&mut self, events: Vec<egui::Event>, press: Option<Press>, root_confirm: Option<bool>) -> PreviewFrame {
            self.frame_on_surface(events, press, root_confirm, self.screen, self.screen)
        }

        fn frame_on_surface(&mut self, events: Vec<egui::Event>, press: Option<Press>,
            root_confirm: Option<bool>, view: Rect, drawer: Rect,
        ) -> PreviewFrame {
            self.frame_with_presses(events, press.into_iter().map(|p| (p, false)).collect(),
                root_confirm, view, drawer)
        }

        fn frame_with_presses(&mut self, events: Vec<egui::Event>,
            mut presses: Vec<(Press, bool)>, root_confirm: Option<bool>, view: Rect, drawer: Rect,
        ) -> PreviewFrame {
            self.ui_locale.assert_current();
            self.now += 0.15;
            let mut raw = egui::RawInput {
                screen_rect: Some(self.screen), focused: true, events, time: Some(self.now),
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(self.density.unwrap_or(self.scale));
            let mut root_edge = root_confirm.unwrap_or(false);
            let mut actions = Vec::new();
            let mut live_osk = false;
            let mut notices = [None; 4];
            let mut out = self.ctx.run_ui(raw, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(
                    ui.ctx(), self.bp.settings.accessibility_cfg.ui_text_scale_pct);
                if self.auto_geometry {
                    use crate::bigpicture::system::display_ergonomics::ViewScalePreference;
                    crate::bigpicture::steam_ui::chrome::publish_root_launcher_geometry(
                        ui.ctx(), self.screen, Some(ViewScalePreference::Auto { restore: 1.0 }), self.scale);
                }
                let mut f = Frame {
                    app: &mut self.app, actions: &mut actions, t: ui::Theme::default(),
                    s: self.scale, view, pad: 24.0, now: self.now,
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0,
                };
                if root_confirm.is_some() {
                    self.bp.settings.hw_probe = Some((std::time::Instant::now(), HardwareProbeSnapshot::default()));
                    let input = capture_settings_dropdown(&mut self.bp, ui.ctx(), &mut presses, true, true);
                    let confirm = std::mem::take(&mut root_edge);
                    if input.blocks_background { self.bp.focus.pause_frame(); }
                    else { self.bp.focus.begin(ui, None, confirm); }
                    page(&mut self.bp, ui, &mut f);
                    self.observed_panel = display::recorded_settings_page_scale(ui.ctx());
                    draw_settings_dropdown(&mut self.bp, ui, &mut f, drawer, &input, |_| {});
                    self.bp.focus.end(&[nav_id(KEYBOARD)], crate::bigpicture::top_search_id());
                } else if self.bp.settings.keyboard_preview.is_open() {
                    if let Some(scale) = self.modal_panel_witness {
                        display::record_settings_page_scale(ui.ctx(), Some((scale, None)));
                        // An unrelated same-pass preview must not choose this
                        // modal's font, even if the context still contains it.
                        let committed = self.bp.settings.accessibility_cfg.ui_text_scale_pct;
                        crate::bigpicture::steam_ui::settings_paint::publish_settings_text_preview(
                            ui.ctx(), Some(if committed == 100 { 150 } else { 100 }));
                    }
                    self.observed_panel = display::recorded_settings_page_scale(ui.ctx());
                    let input = capture_settings_dropdown(&mut self.bp, ui.ctx(), &mut presses, true, true);
                    draw_settings_dropdown(&mut self.bp, ui, &mut f, drawer, &input, |_| {});
                }
                live_osk = osk::painted_keyboard_rect(ui.ctx()).is_some();
                // Notice regions expire at pass end. Replace the entire snapshot
                // on each rerun so only the pass producing the shapes survives.
                notices = crate::shell::painted_keyboard_notice_regions(ui.ctx());
            });
            self.textures.finish(&mut out);
            self.ui_locale.assert_current();
            assert!(!live_osk, "no live OSK output");
            assert!(actions.is_empty(), "the local sample may not emit an app action");
            PreviewFrame { shapes: out.shapes, notices }
        }

        fn settle(&mut self) {
            self.frame(vec![], None, None);
            self.frame(vec![], None, None);
        }

        fn keys(&self) -> &PreviewKeys {
            &self.bp.settings.keyboard_preview.visit.as_ref().expect("preview still open").keys
        }

        fn sample(&self) -> &str {
            self.keys().keyboard.as_ref().unwrap().sample()
        }

        fn paint(&self) -> &osk::ThemePreviewPaint {
            &self.keys().surface.as_ref().expect("painted preview receiver").1
        }

        fn hit(&self, op: osk::ThemePreviewOp) -> osk::ThemePreviewHit {
            *self.paint().hits.iter().find(|h| h.operation() == op)
                .unwrap_or_else(|| panic!("missing visible preview cap {op:?}"))
        }

        fn touch(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), pos, force: None,
                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                },
            ]
        }

        fn tap(&mut self, op: osk::ThemePreviewOp) {
            self.settle();
            let p = self.hit(op).rect.center();
            self.frame(Self::touch(p, true), None, None);
            self.frame(Self::touch(p, false), None, None);
            self.settle();
        }

        fn move_to(&mut self, op: osk::ThemePreviewOp) {
            self.settle();
            let goal = self.hit(op).id;
            let start = self.keys().focus.expect("visible focus");
            let mut queue = std::collections::VecDeque::from([(start, Vec::new())]);
            let mut seen = std::collections::HashSet::from([start]);
            let mut path = None;
            while let Some((at, steps)) = queue.pop_front() {
                if at == goal { path = Some(steps); break; }
                for dir in [Dir::Up, Dir::Down, Dir::Right, Dir::Left] {
                    if let Some(id) = self.paint().neighbor(Some(at), dir) && seen.insert(id) {
                        let mut next = steps.clone();
                        next.push(dir);
                        queue.push_back((id, next));
                    }
                }
            }
            for dir in path.expect("painted cap reachable by D-pad") {
                self.frame(vec![], Some(Press::Move(dir)), None);
            }
            assert_eq!(self.keys().focus, Some(goal));
        }

        fn confirm(&mut self, op: osk::ThemePreviewOp) {
            self.move_to(op);
            self.frame(vec![], Some(Press::A), None);
            self.settle();
        }

        fn assert_local_return(&mut self, before: &OskPreferences) {
            self.frame(vec![], Some(Press::B), None);
            assert!(!self.bp.settings.keyboard_preview.is_open());
            assert_eq!(self.bp.settings.last_focus, Some(osk_position_dropdown::theme_preview_focus_id()));
            assert_eq!(&self.bp.settings.osk_prefs, before);
            assert_eq!(self.ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),
                Some(before.clone()));
        }
    }

    fn private_preview_fixture(case: impl FnOnce()) {
        const CHILD: &str = "AURORA_W53_SETTINGS_KEYBOARD_PREVIEW_FIXTURE";
        const DONE: &str = "w53-settings-keyboard-preview-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            // Let the actual constructor see a deterministic CLI language:
            // EN startup in the original matrix, ZH startup for reversed cases.
            // --skip consumes this app-only argument as with the existing
            // demo/no-local/no-auto-login private-child flags.
            let startup_arg = format!("--lang={}", preview_startup_locale().code());
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                    "--skip", "--no-auto-login", "--skip", startup_arg.as_str()])
                .env(CHILD, "1").output().expect("run isolated keyboard preview fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE),
                "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("isolated profile");
        store::disable_for_preview().unwrap();
        assert!(std::mem::size_of::<PreviewHarness>()
            < std::mem::size_of::<BigPicture>() + std::mem::size_of::<crate::app::SteamApp>(),
            "keep both large independently allocated fixture owners off the scenario stack");
        let previous_language = i18n::language();
        case();
        assert_eq!(i18n::language(), previous_language, "private preview fixture restored UI locale");
        println!("{DONE}");
    }

    // Read the actual emitted cap fill/stroke and the two glyphs, not a
    // parallel theme table. The reference uses the independent host painter.
    fn numeric_cap_ink(shapes: &[egui::epaint::ClippedShape], face: Rect)
        -> [Option<Color32>; 4]
    {
        fn visit(shape: &egui::Shape, clip: Rect, face: Rect, ink: &mut [Option<Color32>; 4]) {
            match shape {
                egui::Shape::Vec(children) => {
                    for child in children { visit(child, clip, face, ink); }
                }
                egui::Shape::Rect(r) if r.rect.min.distance(face.min) < 0.1
                    && r.rect.max.distance(face.max) < 0.1 && clip.intersects(face) =>
                {
                    if r.fill != Color32::TRANSPARENT { ink[0] = Some(r.fill); }
                    if r.stroke.width > 0.0 { ink[1] = Some(r.stroke.color); }
                }
                egui::Shape::Text(t) if clip.intersects(face)
                    && face.expand(0.01).contains(t.pos + t.galley.rect.center().to_vec2()) =>
                {
                    let slot = match t.galley.job.text.as_str() { "1" => 2, "!" => 3, _ => return };
                    ink[slot] = Some(t.override_text_color.unwrap_or_else(|| {
                        let color = t.galley.job.sections[0].format.color;
                        if color == Color32::PLACEHOLDER { t.fallback_color } else { color }
                    }));
                }
                _ => {}
            }
        }
        let mut ink = [None; 4];
        for shape in shapes { visit(&shape.shape, shape.clip_rect, face, &mut ink); }
        ink
    }

    fn reference_numeric_cap_ink(preset: crate::bigpicture::osk_prefs::OskThemePreset, focused: bool)
        -> [Option<Color32>; 4]
    {
        use crate::bigpicture::{steam_skin_osk::OskSkinColors, steam_ui::osk as host};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let face = Rect::from_min_size(pos2(24.0, 24.0), vec2(80.0, 52.0));
        let colors = OskSkinColors::for_preset(preset);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            host::paint_host_cap(ui.painter(), face, host::SteamOskHostKey {
                label: "1", secondary_label: Some("!"), badge: None,
                kind: host::SteamOskKeyKind::Character, compact_ime_face: false,
            }, &colors, focused, false, None, false, 1.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
        let ink = numeric_cap_ink(&frame.shapes, face);
        assert!(ink[0].is_some() && ink[2].is_some() && ink[3].is_some());
        ink
    }

    fn assert_preview_numeric_focus(h: &mut PreviewHarness<'_>,
        preset: crate::bigpicture::osk_prefs::OskThemePreset,
    ) {
        let op = osk::ThemePreviewOp::Char('1');
        let idle = reference_numeric_cap_ink(preset, false);
        let selected = reference_numeric_cap_ink(preset, true);
        assert_ne!(idle[0], selected[0]);
        assert_ne!(idle[2], selected[2]);
        assert_ne!(idle[3], selected[3]);

        h.move_to(osk::ThemePreviewOp::Char('2'));
        let frame = h.frame(vec![], None, None);
        let hit = h.hit(op);
        assert_eq!(numeric_cap_ink(&frame.shapes, hit.rect), idle);
        h.move_to(op);
        let frame = h.frame(vec![], None, None);
        assert_eq!(numeric_cap_ink(&frame.shapes, h.hit(op).rect), selected);

        let screen = h.screen;
        let sample = h.sample().to_owned();
        h.frame_with_presses(vec![], vec![(Press::Move(Dir::Right), false), (Press::A, false)],
            None, screen, screen);
        assert_eq!(h.sample(), sample);
        assert_eq!(h.keys().focus, Some(hit.id), "mixed batch is not navigation or confirm");
        h.move_to(osk::ThemePreviewOp::Char('2'));
        let frame = h.frame(vec![], None, None);
        assert_eq!(numeric_cap_ink(&frame.shapes, h.hit(op).rect), idle);
        assert_eq!(h.sample(), sample);
    }

    #[test]
    fn w53_m45v_theme_preview_shared_selected_ink_at_density_and_compression() {
        use crate::bigpicture::osk_prefs::OskThemePreset::{NightShift, SteamDeckDefault};
        private_preview_fixture(|| {
            for preset in [SteamDeckDefault, NightShift] {
                PreviewHarness::with_keyboard_root(i18n::Lang::English,
                    OskInputLanguage::EnUsQwerty, 1.0, |h| {
                    h.density = Some(1.5);
                    h.bp.settings.osk_prefs.theme = preset;
                    h.bp.settings.osk_prefs.opacity_pct = 78;
                    notifications::publish_osk_prefs(&h.ctx, &h.bp.settings.osk_prefs);
                    let before = h.bp.settings.osk_prefs.clone();
                    PreviewHarness::open_preview(h);
                    h.screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(860.0, 320.0));
                    h.settle();
                    assert_preview_numeric_focus(h, preset);
                    let op = osk::ThemePreviewOp::Char('1');
                    h.move_to(op);
                    let old = h.hit(op);
                    h.frame(PreviewHarness::touch(old.rect.center(), true), None, None);
                    h.density = Some(1.25);
                    h.screen = h.screen.translate(vec2(0.0, 13.0));
                    let reflow = h.frame(PreviewHarness::touch(old.rect.center(), false), None, None);
                    assert!(h.sample().is_empty(), "old release cannot act on the new surface");
                    let new = h.hit(op);
                    assert_ne!(old.rect, new.rect);
                    assert_eq!(numeric_cap_ink(&reflow.shapes, new.rect)[0],
                        reference_numeric_cap_ink(preset, false)[0], "old ID cannot select after reflow");
                    h.settle();
                    assert_preview_numeric_focus(h, preset);
                    h.assert_local_return(&before);
                });
            }
        });
    }

    #[test]
    fn w53_m46j_settings_preview_reopens_after_order_and_active_removal() {
        use osk::ThemePreviewOp;
        use OskInputLanguage::{EnUsColemak, EnUsDvorak, EnUsQwerty};
        use super::super::keyboard_layout_picker::m46j_commit_draft_for_preview;

        private_preview_fixture(|| {
            PreviewHarness::with_keyboard_root(i18n::Lang::English, EnUsDvorak, 1.42, |h| {
                h.bp.settings.accessibility_cfg.ui_text_scale_pct = 150;
                h.bp.settings.osk_prefs.enabled_languages = vec![EnUsQwerty, EnUsColemak, EnUsDvorak];
                notifications::publish_osk_prefs(&h.ctx, &h.bp.settings.osk_prefs);
                let opener = osk_position_dropdown::theme_preview_focus_id();

                PreviewHarness::open_preview(h);
                assert_eq!(h.paint().layout, EnUsDvorak);
                let stale = h.hit(ThemePreviewOp::Char('a')).rect.center();
                h.tap(ThemePreviewOp::Char('a'));
                assert_eq!(h.sample(), "a");
                h.frame(vec![], Some(Press::B), None);
                assert!(!h.bp.settings.keyboard_preview.is_open());
                assert_eq!(h.bp.settings.last_focus, Some(opener));

                m46j_commit_draft_for_preview(&mut h.bp.settings.osk_prefs, Some(EnUsColemak), None);
                assert_eq!(h.bp.settings.osk_prefs.enabled_languages,
                    vec![EnUsColemak, EnUsQwerty, EnUsDvorak]);
                notifications::publish_osk_prefs(&h.ctx, &h.bp.settings.osk_prefs);
                PreviewHarness::open_preview(h);
                assert_eq!(h.paint().layout, EnUsDvorak, "reorder alone does not select the first layout");
                h.frame(PreviewHarness::touch(stale, false), None, None);
                h.settle();
                assert_eq!(h.sample(), "", "the new visit never owns the old touch");
                let after_order = h.bp.settings.osk_prefs.clone();
                h.assert_local_return(&after_order);

                m46j_commit_draft_for_preview(&mut h.bp.settings.osk_prefs, None, Some(EnUsDvorak));
                let published = h.bp.settings.osk_prefs.clone();
                assert_eq!(published.current_layout, Some(EnUsColemak));
                notifications::publish_osk_prefs(&h.ctx, &published);
                PreviewHarness::open_preview(h);
                assert_eq!(h.paint().layout, EnUsColemak, "the previous current layout was deleted");
                assert_eq!(h.sample(), "");
                let fresh = h.frame(vec![], None, None);
                let keyboard = fresh.notices[0].expect("visible keys");
                let back = fresh.notices[1].expect("visible Back");
                assert!(!keyboard.intersects(back));
                assert!(h.screen.contains_rect(back));
                assert!(h.paint().hits.iter().all(|hit| keyboard.contains_rect(hit.rect)));
                h.tap(ThemePreviewOp::Char('a'));
                assert_eq!(h.sample(), "a", "a fresh contact reaches the replacement layout");
                h.assert_local_return(&published);
            });
        });
    }

    #[test]
    fn m56c_enabled_last_layout_needs_selection_and_retires_old_back() {
        use crate::bigpicture::settings::keyboard_layout_picker::m56c_enable_last_for_preview;
        use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
        use OskInputLanguage::{ElGr, EnUsQwerty, ZhCnPinyin};

        for (width, density, scale) in [(360., 1.42, 1.35), (260., 1.5, 1.5)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            publish_native_text_scale(&ctx, 150);
            let mut bp = BigPicture::default();
            bp.open_settings_at(KEYBOARD, 0.);
            let source = OskPreferences {
                enabled_languages: vec![EnUsQwerty, ZhCnPinyin],
                current_layout: Some(EnUsQwerty),
                ..Default::default()
            };
            let mut enabled = source.clone();
            m56c_enable_last_for_preview(&mut enabled);
            assert_eq!(enabled.enabled_languages, [EnUsQwerty, ZhCnPinyin, ElGr]);
            assert_eq!(enabled.selected_layout_for_field(true), Some(EnUsQwerty));

            let mut visit = Visit {
                scope: Scope {
                    visit: osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx),
                    owner: 42,
                    epoch: 1,
                    wake: current_wake_epoch(),
                },
                prefs: source,
                scroll: (37., 51.),
                opened: 0,
                painted: None,
                back: false,
                touch: None,
                geometry: Default::default(),
                keys: Default::default(),
            };
            let screen = Rect::from_min_size(pos2(0., 0.), vec2(width, 190.));
            let card = screen.shrink(4.);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut time = 0.;
            let mut paint = |visit: &mut Visit, events: Vec<egui::Event>| {
                time += 1. / 120.;
                let mut raw = egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(time), events,
                    ..Default::default()
                };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                    .native_pixels_per_point = Some(density);
                let mut sampled = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    let painter = ui.painter().with_clip_rect(card);
                    let chrome = preview_chrome(&painter, card, scale,
                        "Keyboard Theme Preview", "English · Pinyin · Greek");
                    let frame = ctx.cumulative_frame_nr();
                    let eligible = visit.fresh(frame);
                    let (pos, pressed, down, released) = ctx.input(|i| (
                        i.pointer.interact_pos(), i.pointer.primary_pressed(),
                        i.pointer.primary_down(), i.pointer.primary_released(),
                    ));
                    let closed = visit.touch_close(frame, chrome.close, pos,
                        pressed, down, released, eligible);
                    assert!(card.contains_rect(chrome.board) && chrome.board.is_positive());
                    assert!(card.contains_rect(chrome.close) && chrome.close.is_positive());
                    assert!(!chrome.board.intersects(chrome.close));
                    assert!(chrome.sample_bounds.is_positive());
                    assert!(chrome.sample_bounds.bottom() < chrome.board.top());
                    visit.painted = Some(frame);
                    sampled = Some((chrome.close.center(), closed));
                });
                textures.finish(&mut out);
                sampled.unwrap()
            };
            let edge = |pos, pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            let (back_pos, _) = paint(&mut visit, vec![]);
            paint(&mut visit, vec![]);
            assert!(!paint(&mut visit, edge(back_pos, true)).1);
            assert!(visit.touch.is_some(), "the current Back rectangle was armed");

            // No matching publication yet: old click and controller Back
            // witnesses must retire; the visible layout is not a speculative one.
            visit.back = true;
            visit.refresh_snapshot(None);
            assert!(!visit.back);
            assert_eq!(visit.prefs.selected_layout_for_field(true), Some(EnUsQwerty));
            assert!(!paint(&mut visit, edge(back_pos, false)).1);

            // Membership commits first. Only explicit Current Layout selection
            // then changes the private preview's active layout observation.
            visit.refresh_snapshot(Some(&enabled));
            assert_eq!(visit.prefs, enabled);
            assert_eq!(visit.prefs.current_layout, Some(EnUsQwerty));
            let mut selected = enabled.clone();
            assert!(selected.select_layout(ElGr));
            visit.keys.focus = Some(Id::unique("retired preview cap"));
            visit.refresh_snapshot(Some(&selected));
            assert_eq!(visit.prefs.selected_layout_for_field(true), Some(ElGr));
            assert_eq!(visit.keys.focus, None);
            assert_eq!(visit.scroll, (37., 51.));

            let (back_pos, _) = paint(&mut visit, vec![]);
            assert!(!paint(&mut visit, edge(back_pos, true)).1);
            assert!(paint(&mut visit, edge(back_pos, false)).1);
            assert!(!paint(&mut visit, vec![]).1, "no second close edge");
        }
    }

    #[test]
    fn w53_m42d_theme_preview_reentry_after_cancel_and_published_layout_change() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference;
        use osk::ThemePreviewOp;
        private_preview_fixture(|| {
            for density in [1.0, 1.42] {
                PreviewHarness::with_keyboard_root(i18n::Lang::English,
                    OskInputLanguage::EnUsQwerty, 1.0, |h| {
                    h.density = Some(density);
                    h.auto_geometry = true;
                    h.bp.settings.accessibility_cfg.ui_view_scale =
                        Some(ViewScalePreference::Auto { restore: 1.0 });
                    h.screen = Rect::from_min_size(pos2(0.,0.), vec2(1920.0/density,1080.0/density));
                    let preview = osk_position_dropdown::theme_preview_focus_id();
                    let theme = osk_position_dropdown::theme_root_focus_id();
                    let initial = h.bp.settings.osk_prefs.clone();
                    h.frame(vec![], None, Some(false));
                    h.frame(vec![], None, Some(false));
                    assert!(h.bp.settings.root_row_ids.contains(&preview));
                    h.bp.focus.current = Some(preview);
                    h.frame(vec![], None, Some(true));
                    assert!(h.bp.settings.keyboard_preview.is_open());
                    h.frame(vec![], None, Some(false));
                    let first = h.frame(vec![], None, Some(false));
                    let panel = h.observed_panel.expect("actual same-pass Settings panel");
                    let back = first.notices[1].expect("visible preview Back");
                    assert!((back.width() - 120.0 * primitives::sanitize_scale(panel)).abs() < 0.15);
                    assert!(h.screen.contains_rect(h.paint().panel_rect()));
                    assert_preview_numeric_focus(h, initial.theme);
                    // Restore the original actual root pass before its touch replay.
                    h.frame(vec![], None, Some(false));
                    h.frame(vec![], None, Some(false));
                    let a = h.hit(ThemePreviewOp::Char('a')).rect.center();
                    h.frame(PreviewHarness::touch(a, true), None, Some(false));
                    h.frame(PreviewHarness::touch(a, false), None, Some(false));
                    h.frame(vec![], None, Some(false));
                    assert_eq!(h.sample(), "a", "actual local preview receives touch");
                    h.frame(vec![], Some(Press::B), Some(false));
                    assert!(!h.bp.settings.keyboard_preview.is_open());
                    assert_eq!(h.bp.settings.last_focus, Some(preview));
                    h.frame(vec![], None, Some(false));
                    h.bp.focus.current = Some(theme);
                    h.frame(vec![], None, Some(true));
                    assert!(h.bp.settings.osk_theme_dropdown.is_open(), "real theme selector");
                    h.frame(vec![], None, Some(false));
                    h.frame(vec![], None, Some(false));
                    h.frame(vec![], Some(Press::B), Some(false));
                    assert!(!h.bp.settings.osk_theme_dropdown.is_open());
                    assert_eq!(h.bp.settings.last_focus, Some(theme));
                    assert_eq!(h.bp.settings.osk_prefs, initial, "cancel never saves a theme");

                    // Enter the actual Active Keyboards checklist with a
                    // clean draft, then exercise its existing Back/onOK
                    // path without any persistence or real settings writes.
                    let edit = Id::unique(("bp-set-row", KEYBOARD,
                        super::super::keyboard_layout_picker::EDIT_KEY));
                    h.frame(vec![], None, Some(false));
                    assert!(h.bp.settings.root_row_ids.contains(&edit));
                    h.bp.focus.current = Some(edit);
                    h.frame(vec![], None, Some(false));
                    h.frame(vec![], None, Some(true));
                    assert!(settings_dropdown_open(h.bp));
                    assert!(!h.bp.settings.osk_theme_dropdown.is_open());
                    assert!(!h.bp.settings.keyboard_preview.is_open());
                    h.frame(vec![], None, Some(false));
                    h.frame(vec![], None, Some(false));
                    h.frame(vec![], Some(Press::B), Some(false));
                    assert!(!settings_dropdown_open(h.bp));
                    assert_eq!(h.bp.settings.last_focus, Some(edit));
                    assert_eq!(h.bp.settings.osk_prefs, initial);

                    // Synthetic backend publication, with no real preference
                    // writer. This is the same coherent snapshot the next
                    // production Preview must consume after a layout change.
                    assert!(h.bp.settings.osk_prefs.select_layout(OskInputLanguage::ZhCnPinyin));
                    notifications::publish_osk_prefs(&h.ctx, &h.bp.settings.osk_prefs);
                    let switched = h.bp.settings.osk_prefs.clone();
                    h.frame(vec![], None, Some(false));
                    h.frame(vec![], None, Some(false));
                    h.bp.focus.current = Some(preview);
                    h.frame(vec![], None, Some(true));
                    assert!(h.bp.settings.keyboard_preview.is_open());
                    h.frame(vec![], None, Some(false));
                    let fresh = h.frame(vec![], None, Some(false));
                    assert_eq!(h.paint().layout, OskInputLanguage::ZhCnPinyin);
                    assert_eq!(h.sample(), "");
                    assert_eq!(h.keys().focus, h.paint().hits.first().map(|hit| hit.id));
                    let visible_keys = fresh.notices[0].expect("new preview keys");
                    assert!(!h.paint().hits.is_empty());
                    assert!(h.paint().hits.iter().all(|hit| visible_keys.contains_rect(hit.rect)));
                    assert!(!visible_keys.intersects(fresh.notices[1].unwrap()));
                    // A release at the previous layout's key cannot be an
                    // activation on the newly painted layout.
                    h.frame(PreviewHarness::touch(a, false), None, Some(false));
                    h.frame(vec![], None, Some(false));
                    assert_eq!(h.sample(), "");
                    assert!(h.keys().held.is_none());
                    h.frame(vec![], Some(Press::B), Some(false));
                    assert!(!h.bp.settings.keyboard_preview.is_open());
                    assert_eq!(h.bp.settings.osk_prefs, switched);
                });
            }
        });
    }

    #[test]
    fn w53_m42d_preview_uses_current_panel_witness_and_committed_text() {
        private_preview_fixture(|| {
            PreviewHarness::with_open(i18n::Lang::English, OskInputLanguage::EnUsQwerty,
                1.0, |h| {
                // Detached modal replays the two observed UIW121 witnesses,
                // rather than asserting that numeric scale alone is a route.
                // The separate test above enters via real Settings rows.
                for scale in [1.06, 1.42] {
                    h.modal_panel_witness = Some(scale);
                    let mut measured_text = Vec::new();
                    for pct in [100, 150] {
                        h.bp.settings.accessibility_cfg.ui_text_scale_pct = pct;
                        h.frame(vec![], None, None);
                        let rendered = h.frame(vec![], None, None);
                        let back = rendered.notices[1].expect("actual visible Back");
                        assert!((back.width() - 120.0 * scale).abs() < 0.15);
                        let text = rendered.shapes.iter().find_map(|shape| {
                            let egui::Shape::Text(text) = &shape.shape else { return None; };
                            if text.galley.text() != t!("Back") || !back.contains_rect(shape.clip_rect) {
                                return None;
                            }
                            Some(text.galley.job.sections.first()?.format.font_id.size)
                        }).expect("painted Back label");
                        measured_text.push(text);
                        let keys = rendered.notices[0].expect("visible keyboard");
                        assert!(!keys.intersects(back));
                        assert!(h.paint().hits.iter().all(|hit| keys.contains_rect(hit.rect)));
                    }
                    assert!(measured_text[1] > measured_text[0],
                        "committed text must be visible in the actual chrome");
                }
                h.modal_panel_witness = None;
                let next = h.frame(vec![], None, None);
                assert!((next.notices[1].unwrap().width() - 120.0).abs() < 0.15,
                    "a prior pass's panel scale must not survive as ROOT fallback");
            });
        });
    }

    #[test]
    fn w53_keyboard_theme_preview_safe_body_and_back_after_reflow() {
        use crate::bigpicture::steam_skin::SpPalette;
        use crate::shell::painted_keyboard_notice_regions;

        private_preview_fixture(|| {
            // The incoming modal host rectangle begins at y=0, unlike
            // Frame.view. This must exercise the real Preview early branch.
            let surfaces = [
                (1.0, vec2(1920.0, 1080.0), 80.0, 52.0, 100),
                (1.42, vec2(1920.0 / 1.42, 1080.0 / 1.42), 62.0, 54.0, 150),
                (1.5, vec2(800.0, 500.0), 78.0, 50.0, 150),
                (2.0, vec2(640.0, 360.0), 62.0, 52.0, 150),
                (1.5, vec2(360.0, 640.0), 66.0, 50.0, 150),
            ];
            for (lang, (scale, size, header, footer, text_scale)) in preview_locale_cases(
                i18n::Lang::ALL.into_iter().zip(surfaces))
            {
                PreviewHarness::with_open(lang, OskInputLanguage::ZhCnPinyin, 1.0, |h| {
                    h.ui_locale.assert_current();
                    h.scale = scale;
                    h.bp.settings.accessibility_cfg.ui_text_scale_pct = text_scale;
                    h.screen = Rect::from_min_size(egui::Pos2::ZERO, size);
                    let drawer = Rect::from_min_max(h.screen.min, pos2(size.x, size.y-footer));
                    let safe = Rect::from_min_max(pos2(0.0, header), drawer.max);
                    assert!(drawer.height() * 0.06 < header, "old card actually encroaches");

                    h.frame_on_surface(vec![], None, None, safe, drawer);
                    let PreviewFrame { shapes, notices } = h.frame_on_surface(vec![], None, None, safe, drawer);
                    let card = shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6
                            && r.rect.width() > drawer.width() * 0.90 => Some(r.rect),
                        _ => None,
                    }).expect("real modal card");
                    assert!(safe.contains_rect(card), "card {card:?} entered real chrome outside {safe:?}");
                    let title = i18n::tr_for_language(lang, "Keyboard theme");
                    let sample = i18n::tr_for_language(lang, "Preview");
                    let back = i18n::tr_for_language(lang, "Back");
                    // Preserve exact source keys and existing clip assertions,
                    // but do not read the expected text from a mistaken CURRENT.
                    assert_eq!((title, sample, back), (t!("Keyboard theme"), t!("Preview"), t!("Back")));
                    for text in [title, sample, back] {
                        assert!(shapes.iter().any(|shape| match &shape.shape {
                            egui::Shape::Text(t) if t.galley.text().starts_with(text) =>
                                safe.contains_rect(shape.clip_rect) && card.contains_rect(shape.clip_rect),
                            _ => false,
                        }), "real text/hit clip for {text} must stay in the body");
                    }
                    let painted = h.paint();
                    assert!(safe.contains_rect(painted.panel_rect()) && !painted.hits.is_empty());
                    assert!(painted.hits.iter().all(|hit| card.contains_rect(hit.rect)));
                    let [keys, back_notice, sample_notice, dropdown] = notices;
                    assert_eq!(painted_keyboard_notice_regions(&h.ctx), [None; 4]);
                    let (keys, back_notice, sample_notice) = (keys.unwrap(), back_notice.unwrap(), sample_notice.unwrap());
                    assert!(dropdown.is_none());
                    assert!([keys, back_notice, sample_notice].into_iter().all(|r| card.contains_rect(r)));
                    assert!(!keys.intersects(back_notice));
                    eprintln!("[preview-locale] actual-theme-body:painted {lang:?}");

                    // Real composer/candidate and Emoji paint on a header-safe
                    // surface, rather than a second renderer/slim fake keyboard.
                    if text_scale == 100 {
                        use osk::ThemePreviewOp;
                        for op in [ThemePreviewOp::Char('n'), ThemePreviewOp::Char('i')] {
                            let key = h.hit(op).rect.center();
                            for pressed in [true, false] {
                                h.frame_on_surface(PreviewHarness::touch(key, pressed), None, None, safe, drawer);
                            }
                            h.frame_on_surface(vec![], None, None, safe, drawer);
                        }
                        let candidate = h.paint().hits.iter().find(|hit|
                            matches!(hit.operation(), ThemePreviewOp::Pick(_))).expect("actual Pinyin candidate");
                        assert!(card.contains_rect(candidate.rect));
                        let key = candidate.rect.center();
                        for pressed in [true, false] {
                            h.frame_on_surface(PreviewHarness::touch(key, pressed), None, None, safe, drawer);
                        }
                        h.frame_on_surface(vec![], None, None, safe, drawer);
                        assert!(!h.sample().is_empty());
                        let emoji = h.hit(ThemePreviewOp::OpenEmoji).rect.center();
                        for pressed in [true, false] {
                            h.frame_on_surface(PreviewHarness::touch(emoji, pressed), None, None, safe, drawer);
                        }
                        h.frame_on_surface(vec![], None, None, safe, drawer);
                        assert!(h.paint().emoji_page.is_some());
                        assert!(h.paint().hits.iter().any(|hit|
                            matches!(hit.operation(), ThemePreviewOp::EmojiText(_)) && card.contains_rect(hit.rect)));
                        h.frame_on_surface(vec![], Some(Press::B), None, safe, drawer);
                        h.frame_on_surface(vec![], None, None, safe, drawer);
                        assert!(h.paint().emoji_page.is_none());
                    }

                    // Reflow the host body and actual DPR with an existing
                    // contact held; the old release may not dismiss the Preview.
                    h.frame_on_surface(PreviewHarness::touch(back_notice.center(), true), None, None, safe, drawer);
                    h.scale += 0.125;
                    let reshaped = Rect::from_min_max(safe.min + vec2(0.0, 17.0), safe.max);
                    h.frame_on_surface(PreviewHarness::touch(back_notice.center(), false), None, None, reshaped, drawer);
                    assert!(h.bp.settings.keyboard_preview.is_open(), "old Back contact was retired");
                    h.frame_on_surface(vec![], None, None, reshaped, drawer);
                    let before = h.bp.settings.osk_prefs.clone();
                    let scroll = h.bp.settings.keyboard_preview.visit.as_ref().unwrap().scroll;
                    let closed = h.frame_on_surface(vec![], Some(Press::B), None, reshaped, drawer);
                    assert_eq!(closed.notices, [None; 4]);
                    assert!(!h.bp.settings.keyboard_preview.is_open());
                    assert_eq!(h.bp.settings.last_focus, Some(osk_position_dropdown::theme_preview_focus_id()));
                    assert_eq!((h.bp.scroller("rows").pos, h.bp.scroller("rows").target), scroll);
                    assert_eq!(h.bp.settings.osk_prefs, before);
                    assert_eq!(painted_keyboard_notice_regions(&h.ctx), [None; 4]);
                    eprintln!("[preview-locale] actual-theme-back:restored {lang:?}");

                    if text_scale == 100 {
                        // Reopen through the real row from a nonzero list offset,
                        // then prove Escape restores the exact saved offset.
                        h.scale = scale;
                        h.frame_on_surface(vec![], None, Some(false), safe, drawer);
                        let scroller = h.bp.scroller("rows");
                        (scroller.pos, scroller.target) = (21.0, 21.0);
                        h.bp.focus.current = Some(osk_position_dropdown::theme_preview_focus_id());
                        for _ in 0..4 {
                            h.frame_on_surface(vec![], None, Some(true), safe, drawer);
                            if h.bp.settings.keyboard_preview.is_open() { break; }
                            h.frame_on_surface(vec![], None, Some(false), safe, drawer);
                        }
                        let origin = h.bp.settings.keyboard_preview.visit.as_ref().expect("reopen from scrolled Keyboard").scroll;
                        assert!(origin.0 > 0.0);
                        h.frame_on_surface(vec![], None, None, safe, drawer);
                        let closed = h.frame_on_surface(vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
                        }], None, None, safe, drawer);
                        assert_eq!(closed.notices, [None; 4]);
                        assert!(!h.bp.settings.keyboard_preview.is_open());
                        assert_eq!(h.bp.settings.last_focus, Some(osk_position_dropdown::theme_preview_focus_id()));
                        assert_eq!((h.bp.scroller("rows").pos, h.bp.scroller("rows").target), origin);
                    }
                });
            }

            PreviewHarness::with_open(i18n::Lang::English, OskInputLanguage::EnUsQwerty, 1.0, |h| {
                let screen = h.screen;
                let empty = Rect::from_min_max(screen.max, screen.max);
                let closed = h.frame_on_surface(vec![], None, None, empty, screen);
                assert_eq!(closed.notices, [None; 4]);
                assert!(!h.bp.settings.keyboard_preview.is_open(), "empty safe body must return, not trap Back");
                assert_eq!(h.bp.settings.last_focus, Some(osk_position_dropdown::theme_preview_focus_id()));
                assert_eq!(painted_keyboard_notice_regions(&h.ctx), [None; 4]);
            });
        });
    }

    #[derive(Default)]
    struct PositionPaint {
        option: Option<(Id, Rect)>,
        root: Option<(Id, Rect)>,
    }

    fn current_position_hit(ctx: &egui::Context, id: Id) -> Option<(Id, Rect)> {
        // Read the actual newly painted widget, not a cached response from
        // the other egui pass or a neighbouring row with identical text.
        let rect = ctx.viewport(|v| v.this_pass.widgets.get(id).map(|r| r.interact_rect))?;
        (rect.is_positive() && rect.is_finite()).then_some((id, rect))
    }

    fn visible_position_label(shapes: &[egui::epaint::ClippedShape], label: &str, hit: Rect)
        -> Option<egui::Pos2>
    {
        fn find(shape: &egui::Shape, label: &str, clip: Rect, hit: Rect) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    let center = text.visual_bounding_rect().center();
                    (clip.contains(center) && hit.contains(center)).then_some(center)
                }
                egui::Shape::Vec(children) => children.iter().find_map(|shape| find(shape,label,clip,hit)),
                _ => None,
            }
        }
        shapes.iter().find_map(|shape| find(&shape.shape,label,shape.clip_rect,hit))
    }

    /// Actual root row rendering, capture, and final paint gates. The only
    /// substituted parts are the wake observer and the two preference writers.
    fn position_frame(h: &mut PreviewHarness, wake: u64, press: Option<Press>, events: Vec<egui::Event>)
        -> (Vec<egui::epaint::ClippedShape>, usize, PositionPaint)
    {
        use crate::bigpicture::osk_prefs::{OskPositionMode, OskPositionSurface};
        h.ui_locale.assert_current();
        h.now += 0.16;
        let mut raw = egui::RawInput { screen_rect: Some(h.screen), focused: true, events, time: Some(h.now),
            ..Default::default() };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(h.scale);
        let mut actions = Vec::new();
        let mut writes = 0;
        let mut receipt = PositionPaint::default();
        // Capture one synthetic physical batch per frame, not once per egui
        // retry. Match the real host text-scale publication, too.
        let mut presses: Vec<_> = press.map(|p| (p,false)).into_iter().collect();
        let mut out = osk_position_dropdown::with_position_wake_epoch(wake, || h.ctx.run_ui(raw, |ui| {
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(
                ui.ctx(), h.bp.settings.accessibility_cfg.ui_text_scale_pct);
            let input = capture_settings_dropdown(&mut h.bp, ui.ctx(), &mut presses, true, true);
            h.bp.settings.hw_probe = Some((std::time::Instant::now(), HardwareProbeSnapshot::default()));
            if input.blocks_background {
                h.bp.focus.pause_frame();
            } else {
                let dir = presses.iter().find_map(|&(p,_)| if let Press::Move(d) = p { Some(d) } else { None });
                h.bp.focus.begin(ui, dir, presses.iter().any(|&(p,_)| p == Press::A));
            }
            presses.clear();
            let mut f = Frame { app: &mut h.app, actions: &mut actions, t: ui::Theme::default(),
                s: h.scale, view: h.screen, pad: 24.0, now: h.now,
                x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
            page(&mut h.bp, ui, &mut f);
            if h.bp.settings.listed_dropdown.is_open() {
                if let Some((_real_writer, index)) = resolve_listed_dropdown_choice(
                    &mut h.bp, ui, h.screen, h.scale, &input, None)
                    && let Some(&mode) = OskPositionMode::ALL.get(index)
                    && h.bp.settings.osk_prefs.set_position_for(OskPositionSurface::GameOverlay, mode)
                {
                    writes += 1;
                    notifications::publish_osk_prefs(ui.ctx(), &h.bp.settings.osk_prefs);
                }
            } else {
                resolve_osk_position_dropdown(&mut h.bp, ui, h.screen, h.scale, &input, |_| writes += 1);
            }
            h.bp.focus.end(&[nav_id(KEYBOARD)], crate::bigpicture::top_search_id());
            receipt = PositionPaint::default();
            if h.bp.settings.osk_position_dropdown.is_open() {
                // This is the same public real option ID the dedicated desktop
                // picker fixture observes; do not reach into its private focus.
                let index = OskPositionMode::ALL.iter().position(|&mode| mode == OskPositionMode::DockTop);
                receipt.option = index.and_then(|i| current_position_hit(ui.ctx(),
                    Id::unique(("sp-dropdown-opt", t!("Keyboard position"), i))));
            } else if h.bp.settings.listed_dropdown.is_open() {
                receipt.option = h.bp.settings.listed_dropdown.focus.current
                    .and_then(|id| current_position_hit(ui.ctx(), id));
            } else {
                receipt.root = h.bp.focus.current.and_then(|id| current_position_hit(ui.ctx(), id));
            }
        }));
        h.textures.finish(&mut out);
        h.ui_locale.assert_current();
        assert!(actions.is_empty());
        (out.shapes, writes, receipt)
    }

    #[test]
    fn w53_keyboard_position_wake_retires_desktop_and_overlay_review() {
        use crate::bigpicture::osk_prefs::{OskPositionMode as Mode, OskPositionSurface};

        private_preview_fixture(|| {
            for (lang, scale) in preview_locale_cases(
                i18n::Lang::ALL.into_iter().zip([1.0, 1.42, 1.5, 1.0, 1.5]))
            {
                PreviewHarness::with_keyboard_root(lang, OskInputLanguage::EnUsQwerty, scale, |mut h| {
                    h.ui_locale.assert_current();
                    h.bp.settings.accessibility_cfg.ui_text_scale_pct = if scale > 1.0 { 150 } else { 100 };
                    for surface in [OskPositionSurface::Desktop, OskPositionSurface::GameOverlay] {
                        h.bp.settings.osk_prefs.position = Mode::DockBottom;
                        h.bp.settings.osk_prefs.overlay_position = Some(Mode::DockBottom);
                        notifications::publish_osk_prefs(&h.ctx, &h.bp.settings.osk_prefs);
                        let before = h.bp.settings.osk_prefs.clone();
                        let key = if surface == OskPositionSurface::Desktop {
                            osk_position_dropdown::ROW_KEY
                        } else { osk_position_dropdown::OVERLAY_ROW_KEY };
                        let row = Id::unique(("bp-set-row", KEYBOARD, key));
                        let open = |h: &mut PreviewHarness, wake| {
                            h.bp.focus.current = Some(row);
                            for _ in 0..8 {
                                if settings_dropdown_open(&h.bp) { break; }
                                assert_eq!(position_frame(h, wake, Some(Press::A), vec![]).1, 0);
                                position_frame(h, wake, None, vec![]);
                            }
                            assert!(settings_dropdown_open(&h.bp), "actual {key} opened");
                            eprintln!("[preview-locale] actual-position:opened {lang:?} {surface:?}");
                            if surface == OskPositionSurface::Desktop {
                                assert!(h.bp.settings.osk_position_dropdown.is_open(), "native Desktop picker");
                            } else {
                                let (origin, _) = h.bp.settings.listed_dropdown.opened.as_ref()
                                    .expect("native Overlay listing");
                                assert_eq!((origin.section, origin.row), (KEYBOARD,row));
                            }
                        };
                        for _ in 0..2 { position_frame(&mut h, 20, None, vec![]); }
                        open(&mut h, 20);
                        position_frame(&mut h, 20, None, vec![]);
                        assert_eq!(position_frame(&mut h, 20, Some(Press::Move(Dir::Down)), vec![]).1, 0);
                        // Resolve a distinct real painted position after moving,
                        // with the old action already consumed. Reuse the actual
                        // option focus registry, including composite paint shapes.
                        let (shapes, writes, paint) = position_frame(&mut h, 20, None, vec![]);
                        assert_eq!(writes, 0);
                        let (id, hit) = paint.option.expect("actual focused alternate row");
                        if surface == OskPositionSurface::Desktop {
                            assert_eq!(id, Id::unique(("sp-dropdown-opt", t!("Keyboard position"), 2)));
                        }
                        let top = visible_position_label(&shapes, Mode::DockTop.display_name(lang), hit)
                            .unwrap_or_else(|| panic!("actual alternate painted option: {surface:?} {lang:?} scale={scale} hit={hit:?}"));
                        assert!(h.screen.contains_rect(hit));
                        assert!(hit.contains(top));
                        eprintln!("[preview-locale] actual-position-label:painted {lang:?} {surface:?}");
                        assert_eq!(position_frame(&mut h, 20, None, PreviewHarness::touch(top, true)).1, 0);

                        // Same root, paint, prefs and viewport; only the observer
                        // generation changed. Release and the waking A cannot save.
                        assert_eq!(position_frame(&mut h, 21, Some(Press::A), PreviewHarness::touch(top, false)).1, 0);
                        assert!(!settings_dropdown_open(&h.bp));
                        assert_eq!(h.bp.settings.last_focus, Some(row));
                        assert_eq!(h.bp.settings.osk_prefs, before);
                        position_frame(&mut h, 21, None, vec![]);

                        // Fresh interactions can open, escape, and open again.
                        open(&mut h, 21);
                        assert_eq!(position_frame(&mut h, 21, Some(Press::B), vec![]).1, 0);
                        assert!(!settings_dropdown_open(&h.bp));
                        assert_eq!(h.bp.settings.last_focus, Some(row));
                        let (shapes, _, paint) = position_frame(&mut h, 21, None, vec![]);
                        // Capture the real current-pass selector, not the prior
                        // response for the other row with the same Dock Bottom.
                        let (id, root) = paint.root.expect("active resumed position row");
                        assert_eq!(id,row);
                        let selector = visible_position_label(&shapes, Mode::DockBottom.display_name(lang), root)
                            .expect("actual current-position control");
                        assert_eq!(position_frame(&mut h, 21, None, PreviewHarness::touch(selector, true)).1, 0);
                        assert_eq!(position_frame(&mut h, 22, None, PreviewHarness::touch(selector, false)).1, 0);
                        assert!(!settings_dropdown_open(&h.bp), "stale root gesture must not reopen");
                        assert_eq!(h.bp.settings.osk_prefs, before);
                        position_frame(&mut h, 22, None, vec![]);
                        open(&mut h, 22);
                        position_frame(&mut h, 22, Some(Press::Move(Dir::Down)), vec![]);
                        position_frame(&mut h, 22, None, vec![]);
                        assert_eq!(position_frame(&mut h, 22, Some(Press::A), vec![]).1, 1);
                        assert_eq!(h.bp.settings.osk_prefs.position_for(surface), Mode::DockTop);
                        let other = if surface == OskPositionSurface::Desktop {
                            OskPositionSurface::GameOverlay
                        } else { OskPositionSurface::Desktop };
                        assert_eq!(h.bp.settings.osk_prefs.position_for(other), Mode::DockBottom);
                        assert!(!settings_dropdown_open(&h.bp));
                        eprintln!("[preview-locale] actual-position-write:verified {lang:?} {surface:?}");
                    }
                });
            }
        });
    }

    #[test]
    fn w53_settings_preview_number_uses_current_pinyin_page() {
        use osk::ThemePreviewOp::*;
        private_preview_fixture(|| {
            for scale in [1.0, 1.5] {
                PreviewHarness::with_open(i18n::Lang::English, OskInputLanguage::ZhCnPinyin, scale, |h| {
                    let before = h.bp.settings.osk_prefs.clone();
                    for ch in "niha".chars() { h.tap(Char(ch)); }
                    h.confirm(Char('o'));
                    let second = h.keys().keyboard.as_ref().unwrap().visible_candidates()[1];
                    assert!(h.sample().is_empty());
                    h.tap(Char('2'));
                    assert_eq!(h.sample(), second, "number selects the actual second candidate");
                    eprintln!("[preview-locale] actual-pinyin-number:verified");

                    // The second choice for "nihao" consumes just "ni". Finish
                    // the retained "hao" through its own first candidate before
                    // exercising the short last page of a fresh "shi" spelling.
                    let remaining = h.keys().keyboard.as_ref().unwrap().visible_candidates();
                    assert_eq!(remaining.first().copied(), Some("好"));
                    h.tap(Char('1'));
                    assert_eq!(h.sample(), "你好");
                    assert!(h.keys().keyboard.as_ref().unwrap().visible_candidates().is_empty());
                    for ch in "shi".chars() { h.tap(Char(ch)); }
                    // Bound the fixture even if a regression leaves a dead Next cap visible.
                    for _ in 0..128 {
                        if !h.paint().hits.iter().any(|hit| hit.operation() == Next) { break; }
                        h.tap(Next);
                    }
                    assert!(!h.paint().hits.iter().any(|hit| hit.operation() == Next));
                    let tail = h.keys().keyboard.as_ref().unwrap().visible_candidates();
                    assert!(!tail.is_empty() && tail.len() < 5);
                    let expected = format!("你好{}5", tail[0]);
                    h.confirm(Char('5'));
                    assert_eq!(h.sample(), expected);
                    // This spelling has two separate dictionary commits (你好 + 游戏).
                    for ch in "nihaoyx".chars() { h.tap(Char(ch)); }
                    h.tap(Char('0'));
                    let expected = format!("{expected}你好游戏0");
                    assert_eq!(h.sample(), expected, "literal cannot be inserted ahead of a remaining tail");

                    h.screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(390.0, 600.0));
                    h.settle();
                    for ch in "qqq".chars() { h.tap(Char(ch)); }
                    h.tap(Char('5'));
                    h.tap(Shift);
                    h.tap(Char('A'));
                    assert_eq!(h.sample(), format!("{expected}qqq5A"));
                    h.assert_local_return(&before);
                    eprintln!("[preview-locale] actual-pinyin-return:verified");
                });
            }
        });
    }

    #[test]
    fn m48b_preview_layout_switch_keeps_globe_focus_without_writing_prefs() {
        use osk::ThemePreviewOp::Layout;
        use OskInputLanguage::{EnUsQwerty, FrFrAzerty};
        private_preview_fixture(|| {
            for (locale, (scale, density, text_pct, size)) in preview_locale_cases([
                (i18n::Lang::English, (1.0, 1.0, 100, vec2(640.0, 480.0))),
                (i18n::Lang::SimplifiedChinese, (1.5, 1.42, 150, vec2(360.0, 600.0))),
            ]) {
                PreviewHarness::with_open(locale, EnUsQwerty, scale, |h| {
                    h.screen = Rect::from_min_size(pos2(0.0, 0.0), size);
                    h.density = Some(density);
                    h.auto_geometry = true;
                    h.bp.settings.accessibility_cfg.ui_text_scale_pct = text_pct;
                    h.bp.settings.osk_prefs.enabled_languages = vec![EnUsQwerty, FrFrAzerty];
                    let before = h.bp.settings.osk_prefs.clone();
                    notifications::publish_osk_prefs(&h.ctx, &before);
                    h.settle();
                    h.confirm(Layout);
                    assert_eq!(h.paint().layout, FrFrAzerty);
                    assert_eq!(h.keys().focus, Some(h.hit(Layout).id),
                        "a newly painted layout must keep the same visible Globe focused");
                    let settled = h.frame(vec![], None, None);
                    let back = settled.notices[1].expect("Back remains painted");
                    assert!(h.screen.contains_rect(h.hit(Layout).rect) && !back.intersects(h.hit(Layout).rect));
                    h.frame(vec![], Some(Press::A), None); // No navigation back to the Globe.
                    h.settle();
                    assert_eq!(h.paint().layout, EnUsQwerty);
                    assert_eq!(h.keys().focus, Some(h.hit(Layout).id));
                    assert!(h.sample().is_empty(), "repeated fresh A must not type the first key");
                    h.assert_local_return(&before);
                });
            }
        });
    }

    #[test]
    fn m54i_preview_layout_switch_survives_reflow_without_replaying_confirm() {
        use osk::ThemePreviewOp::Layout;
        use OskInputLanguage::{EnUsQwerty, FrFrAzerty};

        private_preview_fixture(|| {
            for (locale, auto) in preview_locale_cases([
                (i18n::Lang::English, true),
                (i18n::Lang::SimplifiedChinese, false),
            ]) {
                PreviewHarness::with_open(locale, EnUsQwerty, 1.0, |h| {
                    h.screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 530.0));
                    h.auto_geometry = auto;
                    h.density = Some(1.0);
                    h.bp.settings.osk_prefs.enabled_languages = vec![EnUsQwerty, FrFrAzerty];
                    let before = h.bp.settings.osk_prefs.clone();
                    notifications::publish_osk_prefs(&h.ctx, &before);
                    h.move_to(Layout);
                    h.frame(vec![], Some(Press::A), None); // The next paint is the new layout.

                    h.screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(620.0, 470.0));
                    h.scale = 1.42;
                    h.density = Some(1.42);
                    h.modal_panel_witness = (!auto).then_some(1.42);
                    h.bp.settings.accessibility_cfg.ui_text_scale_pct = 150;
                    h.frame(vec![], Some(Press::A), None);
                    assert_eq!(h.paint().layout, FrFrAzerty, "the reflow frame cannot confirm");
                    assert!(h.sample().is_empty());
                    assert_eq!(h.keys().focus, Some(h.hit(Layout).id),
                        "reflow must not turn the still-visible Globe into the first letter");
                    h.settle();

                    h.frame(vec![], Some(Press::A), None);
                    h.settle();
                    assert_eq!(h.paint().layout, EnUsQwerty, "fresh A returns through the Globe");
                    assert!(h.sample().is_empty(), "no unintended letter or live action");
                    h.assert_local_return(&before);
                });
            }
        });
    }

    #[test]
    fn w53_m43n_narrow_preview_keeps_real_caps_when_local_sample_wraps() {
        use osk::ThemePreviewOp::*;
        use OskInputLanguage::{EnUsQwerty, FrFrAzerty};

        private_preview_fixture(|| {
            PreviewHarness::with_open(i18n::Lang::English, EnUsQwerty, 1.0, |h| {
                h.screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 600.0));
                h.scale = 1.5;
                h.density = Some(1.42);
                h.auto_geometry = true;
                h.bp.settings.accessibility_cfg.ui_text_scale_pct = 150;
                h.bp.settings.osk_prefs.enabled_languages = vec![EnUsQwerty, FrFrAzerty];
                notifications::publish_osk_prefs(&h.ctx, &h.bp.settings.osk_prefs);
                let before = h.bp.settings.osk_prefs.clone();
                h.settle();
                h.confirm(Layout);
                assert_eq!(h.paint().layout, FrFrAzerty);

                // Hit the real AZERTY accent mapping; never alias it to a US
                // modifier or alter the Unicode sequence in the local sample.
                h.tap(Char('^'));
                assert_eq!(h.sample(), "^");
                let start = h.frame(vec![], None, None);
                let short_sample = start.notices[2].expect("sample is painted");
                let sample_rows = |frame: &PreviewFrame, local: &str| {
                    let label = format!("{}: {local}", t!("Preview"));
                    frame.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if !text.galley.elided && text.galley.text() == label =>
                            Some(text.galley.rows.len()),
                        _ => None,
                    }).expect("complete preview sample must be painted")
                };
                assert_eq!(sample_rows(&start, "^"), 1);
                let back = start.notices[1].expect("Back is painted");
                let before_wrap = h.paint().hits.clone();
                assert!(visible_position_label(&start.shapes, "^", h.hit(Char('^')).rect).is_some(),
                    "AZERTY accent legend must remain visible on its own cap");
                for (i, hit) in before_wrap.iter().enumerate() {
                    assert!(before_wrap[i + 1..].iter().all(|next|
                        !hit.rect.intersect(next.rect).is_positive()), "actionable cap interiors overlap");
                }

                h.tap(OpenEmoji);
                h.tap(EmojiCategory(12));
                let emoji = "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}";
                h.tap(EmojiText(emoji));
                h.frame(vec![], Some(Press::B), None);
                h.settle();
                assert_eq!(h.paint().layout, FrFrAzerty);
                // One long token may shrink until two fitted rows are no taller
                // than one short row. Keep all 24 real w taps and give layout
                // ordinary word boundaries, without inserting a hard break.
                let words = ["wwwwwwww"; 3].join(" ");
                for ch in words.chars() {
                    h.tap(Char(ch));
                }
                let expected = format!("^{emoji}{words}");
                assert_eq!(h.sample(), expected);
                let long = h.frame(vec![], None, None);
                let wrapped_sample = long.notices[2].expect("wrapped sample remains painted");
                assert!(sample_rows(&long, &expected) > 1, "narrow preview must wrap the actual sample");
                assert!(wrapped_sample.height() > short_sample.height());
                assert_eq!(long.notices[1], Some(back));
                assert_eq!(h.paint().hits, before_wrap, "wrapped sample must not move a cap or change its mapping");
                assert!(before_wrap.iter().all(|hit| !back.intersects(hit.rect)
                    && !wrapped_sample.intersects(hit.rect)));
                h.confirm(Layout);
                assert_eq!(h.paint().layout, EnUsQwerty);
                h.assert_local_return(&before);
            });
        });
    }

    #[test]
    fn w53_settings_preview_emoji_page_focus_is_local_and_fresh() {
        use osk::ThemePreviewOp::*;
        private_preview_fixture(|| {
            PreviewHarness::with_open(i18n::Lang::English, OskInputLanguage::EnUsQwerty, 1.0, |h| {
                let before = h.bp.settings.osk_prefs.clone();
                h.confirm(OpenEmoji);
                assert_eq!(h.paint().emoji_page, Some((5, 0)));
                assert!(h.paint().hits.iter().all(|hit| !matches!(hit.operation(),
                    EmojiCategory(0 | 1 | 2 | 4 | 11))));
                let stale = h.hit(EmojiPage(true)).rect.center();
                h.frame(PreviewHarness::touch(stale, true), None, None);
                h.scale = 1.5;
                h.frame(PreviewHarness::touch(stale, false), Some(Press::A), None);
                h.settle();
                assert_eq!(h.paint().emoji_page, Some((5, 0)));
                assert!(h.sample().is_empty());
                h.confirm(EmojiPage(true));
                assert_eq!(h.paint().emoji_page, Some((5, 1)));
                eprintln!("[preview-locale] actual-emoji-page:verified");
                assert_eq!(h.keys().focus, Some(h.hit(EmojiPage(false)).id));
                assert!(!h.paint().hits.iter().any(|hit| hit.operation() == EmojiPage(true)));
                h.tap(EmojiCategory(12));
                let emoji = "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}";
                h.tap(EmojiText(emoji));
                assert_eq!(h.sample(), emoji, "a Unicode item is one whole local grapheme");
                h.confirm(CloseEmoji);
                assert_eq!(h.paint().emoji_page, None);
                assert_eq!(h.keys().focus, Some(h.hit(OpenEmoji).id), "ABC restores its original visible key");
                h.tap(OpenEmoji);
                h.frame(vec![], Some(Press::B), None);
                h.settle();
                assert_eq!(h.paint().emoji_page, None);
                assert_eq!(h.sample(), emoji);
                h.assert_local_return(&before);
                eprintln!("[preview-locale] actual-emoji-return:verified");
            });
        });
    }

    #[test]
    fn w52_keyboard_preview_notice_uses_painted_hits_not_live_osk_or_previous_geometry() {
        use crate::shell::{KeyboardNoticeRegion as R, set_keyboard_notice_region, painted_keyboard_notice_regions};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,800.0));
        let prefs = OskPreferences::default();
        let mut preview = osk::ThemePreviewState::new(&prefs);
        for (dpr, shift) in [(1.0,0.0),(1.42,24.0),(1.5,48.0)] {
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(raw, |ui| {
                assert_eq!(painted_keyboard_notice_regions(ui.ctx()), [None;4]);
                let board = Rect::from_min_size(pos2(100.0,100.0+shift),vec2(980.0,420.0));
                let paint = preview.paint(ui, &ui::Theme::default(), board, 1.5).expect("synthetic board");
                let keys = preview_notice_keys(&paint, board, ui.clip_rect()).expect("actual hit geometry");
                assert!(board.contains_rect(keys));
                set_keyboard_notice_region(ui.ctx(), R::PreviewKeys, Some(keys));
                assert_eq!(painted_keyboard_notice_regions(ui.ctx())[0], Some(keys.intersect(ui.ctx().content_rect())));
                assert!(osk::painted_keyboard_rect(ui.ctx()).is_none());
                clear_notice_regions(ui.ctx());
                assert_eq!(painted_keyboard_notice_regions(ui.ctx()),[None;4]);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_theme_preview_touch_requires_fresh_exact_button_and_never_replays_open_edge() {
        let mut v=Visit { scope:Scope { visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(
            &BigPicture::default(),&egui::Context::default()),owner:42,epoch:1,wake:0 },
            prefs:OskPreferences::default(),scroll:(17.,23.),opened:1,painted:Some(1),back:false,touch:None,geometry:Default::default(),keys:Default::default() };
        let r=Rect::from_min_size(pos2(20.,20.),vec2(70.,60.));
        let p=Some(r.center());
        assert!(!v.fresh(1));
        assert!(!v.touch_close(1,r,p,true,true,true,false));
        assert!(v.fresh(2));
        assert!(!v.touch_close(2,r,p,true,true,false,true));
        assert!(!v.touch_close(3,r.translate(vec2(5.,0.)),p,false,false,true,true));
        assert!(!v.touch_close(4,r,p,true,true,false,true));
        assert!(v.touch_close(5,r,p,false,false,true,true));
        assert!(!v.touch_close(5,r,p,false,false,true,true));
    }

    #[test]
    fn w52_theme_preview_opener_generation_geometry_and_same_frame_are_not_transferable() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let bp=BigPicture::default();
        let original=Scope { visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),
            owner:42,epoch:3,wake:1 };
        let changed=Scope {owner:43,..original};
        let replacement=Scope {epoch:4,..changed};
        let r=Rect::from_min_size(pos2(50.,50.),vec2(70.,70.));
        let clip=r.expand(10.);
        let mut p=Preview::default();
        for (scope,button,visible,expected) in [
            (original,r,clip,false),(original,r,clip,true),(changed,r,clip,false),
            (changed,r,clip,true),(replacement,r,clip,false),
            (replacement,r.translate(vec2(1.,0.)),clip,false),
            (replacement,r,clip,false),(replacement,r,r.shrink(1.),false),
            (replacement,r,clip,false),(replacement,r,clip,true),
        ] {
            let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
                assert_eq!(p.observe_button(ui.ctx(),Some(scope),button,visible),expected);
                assert!(!p.observe_button(ui.ctx(),Some(scope),button,visible));
            });
            textures.finish(&mut output);
        }
        p.clear();
        assert!(p.opener.is_none() && !p.is_open());
    }

    #[test]
    fn w52_theme_preview_back_restores_only_the_original_valid_root() {
        let ctx=egui::Context::default();
        let mut bp=BigPicture::default();
        bp.open_settings_at(KEYBOARD,0.);
        let make=|bp:&BigPicture|Visit {scope:Scope {
            visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(bp,&ctx),
            owner:42,epoch:1,wake:0},prefs:OskPreferences::default(),scroll:(37.,51.),
            opened:0,painted:Some(1),back:true,touch:None,geometry:Default::default(),keys:Default::default()};
        let first=make(&bp);
        finish(&mut bp,&ctx,first,true);
        assert_eq!(bp.settings.last_focus,Some(osk_position_dropdown::theme_preview_focus_id()));
        let scroll=bp.scroller("rows"); assert_eq!((scroll.pos,scroll.target),(37.,51.));
        assert!(bp.settings.keyboard_preview.closed_this_frame(&ctx));
        let stale=make(&bp);
        bp.open_settings_at(DISPLAY,1.);
        bp.settings.last_focus=Some(Id::new("new-display"));
        let scroll=bp.scroller("rows");
        (scroll.pos,scroll.target)=(4.,9.);
        finish(&mut bp,&ctx,stale,false);
        assert_eq!(bp.settings.last_focus,Some(Id::new("new-display")));
        let scroll=bp.scroller("rows"); assert_eq!((scroll.pos,scroll.target),(4.,9.));
    }

    #[test]
    fn w52_theme_preview_native_layout_fits_scales_at_142_dpr_without_actions() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.set_pixels_per_point(1.42);
        let screen=Rect::from_min_size(pos2(0.,0.),vec2(1100.,740.));
        let board=screen.shrink2(vec2(30.,100.));
        let before=OskPreferences::default();
        notifications::publish_osk_prefs(&ctx,&before);
        for scale in [1.,1.25,1.42,1.5] {
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                let panel=osk::paint_theme_preview(ui,&ui::Theme::default(),board,scale,&before).expect("native keyboard fits");
                assert!(board.contains_rect(panel) && panel.height()>200. && panel.width()>500.);
            });
            textures.finish(&mut output);
            assert_eq!(ctx.data(|d|d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),Some(before.clone()));
        }
    }

    #[test]
    fn w52_keyboard_preview_dpr_matches_native_scale_and_keeps_short_grid_without_input() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(12., 19.), vec2(1352., 760.));
        for dpr in [1.0, 1.42, 1.5] {
            for pct in [75, 100, 125] {
                let prefs = OskPreferences { scale_pct:pct, ..OskPreferences::default() };
                notifications::publish_osk_prefs(&ctx, &prefs);
                let mut native = osk::OskState::default();
                native.apply_preferences(prefs.clone());
                let mut raw = egui::RawInput { screen_rect:Some(screen), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(dpr);
                let mut out = ctx.run_ui(raw, |ui| {
                    let full = Rect::from_min_size(screen.min+vec2(22.,22.),vec2(1250.,650.));
                    let native_h = osk::overlay_height_for_ctx(ui.ctx(),ui.ctx().content_rect(),1.5,&native);
                    let shown = osk::paint_theme_preview(ui,&ui::Theme::default(),full,1.5,&prefs)
                        .expect("complete actual keyboard");
                    assert!((shown.height()-native_h).abs()<0.1, "DPR {dpr}, keyboard {pct}%");
                    for h in [100., 145., 215.] {
                        let area = Rect::from_min_size(screen.min+vec2(33.,48.),vec2(520.,h));
                        let shown = osk::paint_theme_preview(ui,&ui::Theme::default(),area,1.5,&prefs)
                            .expect("preview survives a board shorter than five live hit rows");
                        assert!(area.contains_rect(shown) && (shown.height()-h).abs()<0.1);
                        assert!(shown.width()>120.);
                    }
                    assert!(osk::painted_keyboard_rect(ui.ctx()).is_none());
                });
                textures.finish(&mut out);
                assert_eq!(ctx.data(|d|d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))),Some(prefs));
            }
        }
    }

    #[test]
    fn w52_keyboard_preview_dpr_opener_repaints_same_logical_rect_after_density_change() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let bp = BigPicture::default();
        let original = Scope { visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),
            owner:42,epoch:1,wake:0 };
        let r=Rect::from_min_size(pos2(20.,20.),vec2(44.,44.));
        let mut preview=Preview::default();
        for (dpr,expected) in [(1.,false),(1.,true),(1.5,false),(1.5,true)] {
            let mut raw=egui::RawInput::default();
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(dpr);
            let mut out=ctx.run_ui(raw, |ui|{
                assert_eq!(preview.observe_button(ui.ctx(),Some(original),r,r.expand(1.)),expected);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_keyboard_preview_pointer_lease_keys_include_current_clip_and_density() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let bp = BigPicture::default();
        let original = Scope {
            visit: osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx),
            owner: 42, epoch: 3, wake: 1,
        };
        let clip = Rect::from_min_size(pos2(20., 20.), vec2(120., 80.));
        // The button itself may keep the same logical rect when the surrounding
        // clip or pixels-per-point changes; a held press must not inherit it.
        let mut prior = None;
        for (dpr, same_as_prior) in [(1.0, false), (1.0, true), (1.5, false), (1.5, true)] {
            let mut raw = egui::RawInput::default();
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(raw, |ui| {
                let key = original.pointer_id(ui.ctx(), clip);
                assert_eq!(prior == Some(key), same_as_prior);
                assert_ne!(key, original.pointer_id(ui.ctx(), clip.expand(1.)));
                assert_ne!(key, Scope { owner: 43, ..original }.pointer_id(ui.ctx(), clip));
                assert_ne!(key, Scope { epoch: 4, ..original }.pointer_id(ui.ctx(), clip));
                prior = Some(key);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m51d_preview_rejects_out_and_back_raw_drag_and_cancel_before_new_contact() {
        use OskInputLanguage::{EnUsQwerty, FrFrAzerty};
        use egui::{Event, PointerButton, Modifiers, TouchPhase};
        for (scale, dpr, scale_pct) in [(0.75, 1.0, 75), (1.0, 1.42, 100), (1.5, 1.42, 125)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let prefs = OskPreferences {
                current_layout: Some(EnUsQwerty),
                enabled_languages: vec![EnUsQwerty, FrFrAzerty],
                scale_pct,
                ..Default::default()
            };
            let screen = Rect::from_min_size(pos2(0.,0.),vec2(1100.,740.));
            let board = screen.shrink2(vec2(30.,100.));
            let theme = ui::Theme::default();
            let mut keyboard = osk::ThemePreviewState::new(&prefs);
            let mut keys = PreviewKeys::default();
            let mut prior = None;
            let cap = Id::unique(("bp-osk-k", 2usize, 1usize));
            let mut frame = |events: Vec<Event>| {
                let mut chosen = None;
                let mut hit = None;
                let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut out = ctx.run_ui(raw, |ui| {
                    let painted = keyboard.paint(ui, &theme, board, scale).unwrap();
                    hit = painted.hits.iter().find(|h| h.id==cap).copied();
                    let now=ctx.cumulative_frame_nr();
                    let exact=prior.as_ref().is_some_and(|old| PreviewKeys::same_surface(old,&painted));
                    if !exact { keys.held=None; }
                    chosen=keys.choose_painted_key(&ctx,&painted,now,exact,picker_pointer_active(ui),false);
                    if let Some(h)=chosen { assert!(!keyboard.activate(h)); }
                    prior=Some(painted);
                });
                crate::test_textures::finish_frame(&ctx,&mut out);
                (hit.unwrap(),chosen)
            };
            let (hit,_)=frame(vec![]);
            let from=hit.rect.center();
            let outside=hit.rect.right_center()+vec2(5.,0.);
            let button=|pressed|Event::PointerButton{pos:from,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
            let touch=|pos,phase|Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),pos,phase,force:None};

            assert!(frame(vec![Event::PointerMoved(from),button(true),touch(from,TouchPhase::Start)]).1.is_none());
            // Both endpoints are the same real cap, but the raw release batch
            // left its rectangle. It must not send an input to the preview.
            assert!(frame(vec![Event::PointerMoved(outside),touch(outside,TouchPhase::Move),
                Event::PointerMoved(from),button(false),touch(from,TouchPhase::End)]).1.is_none());
            frame(vec![]);
            assert!(frame(vec![Event::PointerMoved(from),button(true),touch(from,TouchPhase::Start)]).1.is_none());
            assert!(frame(vec![button(false),touch(from,TouchPhase::Cancel)]).1.is_none());
            frame(vec![]);
            // A new independent contact on today's cap is still admitted.
            assert!(frame(vec![Event::PointerMoved(from),button(true),touch(from,TouchPhase::Start)]).1.is_none());
            assert_eq!(frame(vec![button(false),touch(from,TouchPhase::End)]).1,Some(hit));
        }
    }

    #[test]
    fn m51d_preview_back_drag_does_not_close_or_steal_root_anchor() {
        use egui::{Event, TouchPhase};
        private_preview_fixture(|| {
            for text_pct in [75, 100, 150] {
                PreviewHarness::with_open(i18n::Lang::French, OskInputLanguage::FrFrAzerty, 1.0, |h| {
                    h.bp.settings.accessibility_cfg.ui_text_scale_pct = text_pct;
                    let before = h.bp.settings.osk_prefs.clone();
                    h.frame(vec![], None, None);
                    let back = h.frame(vec![], None, None).notices[1].expect("actual Back row");
                    let p = back.center();
                    let out = back.right_center() + vec2(7.,0.);
                    h.frame(PreviewHarness::touch(p,true),None,None);
                    let mut release = vec![
                        Event::PointerMoved(out),
                        Event::Touch { device_id:egui::TouchDeviceId(1), id:egui::TouchId(1),
                            phase:TouchPhase::Move, pos:out, force:None },
                    ];
                    release.extend(PreviewHarness::touch(p,false));
                    h.frame(release,None,None);
                    assert!(h.bp.settings.keyboard_preview.is_open(), "drag must not dismiss");
                    h.frame(vec![],None,None);
                    h.frame(vec![],Some(Press::B),None);
                    assert!(!h.bp.settings.keyboard_preview.is_open());
                    assert_eq!(h.bp.settings.last_focus,Some(osk_position_dropdown::theme_preview_focus_id()));
                    assert_eq!(h.bp.settings.osk_prefs,before);
                });
            }
        });
    }


    #[test]
    fn w52_preview_stale_language_and_composition_retire_same_position_targets() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let prefs = OskPreferences { current_layout: Some(OskInputLanguage::EnUsQwerty), ..Default::default() };
        let screen = Rect::from_min_size(pos2(5., 8.), vec2(940., 700.));
        let board = screen.shrink2(vec2(20., 110.));
        let mut state = osk::ThemePreviewState::new(&prefs);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let prior = state.paint(ui, &ui::Theme::default(), board, 1.5).unwrap();
            let mut next = state.paint(ui, &ui::Theme::default(), board, 1.5).unwrap();
            assert!(PreviewKeys::same_surface(&prior, &next));
            next.layout = OskInputLanguage::RuRu;
            assert!(!PreviewKeys::same_surface(&prior, &next));
            next.layout = prior.layout;
            next.composition_revision = prior.composition_revision.wrapping_add(1);
            assert!(!PreviewKeys::same_surface(&prior, &next));
            next.composition_revision = prior.composition_revision;
            next.modifiers.1 = !prior.modifiers.1;
            assert_eq!(next.hits, prior.hits, "same painted targets can still have an old modifier lease");
            assert!(!PreviewKeys::same_surface(&prior, &next));
            let hit = prior.hits[0];
            let mut keys = PreviewKeys::default();
            assert!(keys.actual_touch(7, Some(hit), true, true, false).is_none());
            keys.retire_hits();
            assert!(keys.actual_touch(8, Some(hit), false, false, true).is_none());
            assert!(keys.actual_touch(9, Some(hit), true, true, false).is_none());
            assert_eq!(keys.actual_touch(10, Some(hit), false, false, true), Some(hit));
        });
        textures.finish(&mut out);
    }


    #[test]
    fn w53_m29yu_preview_witnesses_touch_and_controller_modifiers() {
        use OskInputLanguage::{EnUsQwerty, FrFrAzerty};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let prefs = OskPreferences {
            current_layout: Some(EnUsQwerty),
            enabled_languages: vec![EnUsQwerty, FrFrAzerty],
            ..Default::default()
        };
        let screen = Rect::from_min_size(pos2(10., 11.), vec2(920., 680.));
        let board = screen.shrink2(vec2(46., 125.));
        let theme = ui::Theme::default();
        let cap = |row, col| Id::unique(("bp-osk-k", row, col));
        let caps = cap(2usize, 0usize);
        let letter = cap(2usize, 1usize);
        let shift = cap(3usize, 0usize);
        let globe = cap(4usize, 1usize);
        let mut keyboard = osk::ThemePreviewState::new(&prefs);
        let mut keys = PreviewKeys { focus: Some(letter), ..Default::default() };
        let mut last = None;
        let mut run = |keyboard: &mut osk::ThemePreviewState, keys: &mut PreviewKeys,
                       input: Option<PreviewEdge>, events: Vec<egui::Event>, back: bool| {
            let mut result = None;
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                let paint = keyboard.paint(ui, &theme, board, 1.0).expect("visible preview");
                let frame = ctx.cumulative_frame_nr();
                let exact = last.as_ref().is_some_and(|old| PreviewKeys::same_surface(old, &paint));
                keys.edge = input.map(|edge| (frame, edge));
                let contact = picker_pointer_active(ui);
                if let Some(hit) = keys.choose_painted_key(&ctx, &paint, frame, exact, contact, back) {
                    result = Some(hit.id);
                    assert!(!keyboard.activate(hit));
                    keys.held = None;
                }
                last = Some(paint);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            result
        };
        run(&mut keyboard, &mut keys, None::<PreviewEdge>, vec![], false);
        run(&mut keyboard, &mut keys, Some(PreviewEdge::Direction(Dir::Left)), vec![], false);
        assert_eq!(keys.focus, Some(caps), "left from the first character reaches the painted Caps");
        assert_eq!(run(&mut keyboard, &mut keys, Some(PreviewEdge::Confirm), vec![], false), Some(caps));
        run(&mut keyboard, &mut keys, None, vec![], false);
        run(&mut keyboard, &mut keys, Some(PreviewEdge::Direction(Dir::Right)), vec![], false);
        assert_eq!(keys.focus, Some(letter));
        assert_eq!(run(&mut keyboard, &mut keys, Some(PreviewEdge::Confirm), vec![], false), Some(letter));
        assert_eq!(keyboard.sample(), "A");

        // The touch fixture starts and finishes on the actual offered rect,
        // not a separately reconstructed grid. A changed layout invalidates
        // its release even where the Shift cap has the same ID/operation.
        let mut shift_pos = None;
        let mut layout = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let paint = keyboard.paint(ui, &theme, board, 1.0).unwrap();
            shift_pos = paint.hits.iter().find(|hit| hit.id == shift).map(|hit| hit.rect.center());
            layout = paint.hits.iter().find(|hit| hit.id == globe).copied();
            assert_eq!(paint.layout, EnUsQwerty);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let shift_pos = shift_pos.expect("actual painted Shift");
        let edge = |pressed| vec![
            egui::Event::PointerMoved(shift_pos),
            egui::Event::PointerButton {
                pos: shift_pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), pos: shift_pos, force: None,
                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
            },
        ];
        assert_eq!(run(&mut keyboard, &mut keys, None, edge(true), false), None);
        assert!(keys.held.is_some());
        assert_eq!(run(&mut keyboard, &mut keys, None, edge(false), false), Some(shift));
        assert_eq!(keyboard.sample(), "A");
        run(&mut keyboard, &mut keys, None, vec![], false);
        assert_eq!(run(&mut keyboard, &mut keys, Some(PreviewEdge::Confirm), vec![], false), Some(letter));
        assert_eq!(keyboard.sample(), "Aa", "one-shot Shift temporarily inverts the active Caps for letters");

        run(&mut keyboard, &mut keys, None, vec![], false);
        assert_eq!(run(&mut keyboard, &mut keys, None, edge(true), false), None);
        assert!(keys.held.is_some());
        assert!(!keyboard.activate(layout.expect("actual painted Globe")));
        assert_eq!(run(&mut keyboard, &mut keys, None, edge(false), false), None);
        assert!(keys.held.is_none());
        assert_eq!(keyboard.sample(), "Aa");
        run(&mut keyboard, &mut keys, None, vec![], false);
        assert_eq!(run(&mut keyboard, &mut keys, None, edge(true), false), None);
        assert_eq!(run(&mut keyboard, &mut keys, None, edge(false), true), None, "Back outranks release");
    }

    #[test]
    fn w52_theme_preview_independent_lr_and_narrow_button() {
        let theme=osk_position_dropdown::theme_root_focus_id();
        let preview=osk_position_dropdown::theme_preview_focus_id();
        assert_eq!(neighbor(&[theme,preview],Some(theme),Some(Dir::Right)),Some(preview));
        assert_eq!(neighbor(&[theme,preview],Some(preview),Some(Dir::Left)),Some(theme));
        assert_eq!(neighbor(&[theme],Some(theme),Some(Dir::Right)),None);
        let shop=Id::unique(("bp-set-row",KEYBOARD,"osk-points-shop"));
        let other=Id::new("synthetic-following-keyboard-row");
        let rows=[theme,preview,shop,other];
        for source in [theme,preview] {
            assert_eq!(neighbor(&rows,Some(source),Some(Dir::Down)),Some(shop));
            assert_eq!(neighbor(&[theme,preview,other],Some(source),Some(Dir::Down)),None);
            assert_eq!(neighbor(&[theme,preview,other,shop],Some(source),Some(Dir::Down)),None);
        }
        assert_eq!(neighbor(&rows,Some(shop),Some(Dir::Up)),Some(theme));
        assert_eq!(neighbor(&[theme,shop],Some(shop),Some(Dir::Up)),None);
        assert_eq!(neighbor(&rows,Some(shop),Some(Dir::Down)),None);
        assert_eq!(neighbor(&rows,Some(other),Some(Dir::Up)),None);
        for s in [1.,1.25,1.42,1.5] {
            let row=Rect::from_min_size(pos2(15.,20.),vec2(320.,80.*s));
            let base=settings_dropdown_layout(row.width(),s,steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
            let layout=settings_keyboard_theme_layout(base,1_000.,true);
            let button=button_rect(row,layout,8.*s);
            assert!(button.top()>row.bottom() && button.is_positive());
            assert!(button.left()>=row.left() && button.right()<=row.right());
        }
    }

    #[test]
    fn w52_m26a_preview_reserves_real_keys_and_back_for_long_labels() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        for scale in [1.0, 1.5] {
            let screen = Rect::from_min_size(pos2(31.0, 29.0), vec2(250.0, 160.0));
            let mut raw = egui::RawInput { screen_rect:Some(screen), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(scale);
            let mut out = ctx.run_ui(raw, |ui| {
                let card = Rect::from_center_size(screen.center(), screen.size() * 0.88);
                let painter = ui.painter().with_clip_rect(card);
                for label in [
                    "Sélectionner les claviers disponibles · Français (Canada, clavier multilingue)",
                    "Русская клавиатура · Длинное название раскладки для предварительного просмотра",
                    "当前键盘主题 · 中文拼音及多种已启用键盘布局",
                ] {
                    let PreviewChrome { board, close: back, sample_bounds } =
                        preview_chrome(&painter, card, scale, label, label);
                    assert!(card.contains_rect(board) && card.contains_rect(back));
                    assert!(sample_bounds.is_positive() && painter.clip_rect().contains_rect(sample_bounds));
                    assert!(sample_bounds.bottom() < board.top());
                    assert!(board.bottom() < back.top() && board.height() > card.height() * 0.40);
                    let mut sample = osk::ThemePreviewState::new(&OskPreferences::default());
                    let paint = sample.paint(ui, &ui::Theme::default(), board, scale).unwrap();
                    let panel = paint.panel_rect();
                    assert!(panel.is_positive() && board.contains_rect(panel));
                    assert!(!paint.hits.is_empty());
                    assert!(paint.hits.iter().all(|hit| board.contains_rect(hit.rect) && !back.intersects(hit.rect)));
                }
                assert!(osk::painted_keyboard_rect(ui.ctx()).is_none());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_live_layout_preview_follows_published_snapshot_and_retires_old_back_contact() {
        use OskInputLanguage::*;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        bp.open_settings_at(KEYBOARD,0.);
        bp.settings.osk_prefs_loaded=true;
        bp.settings.osk_prefs=OskPreferences{enabled_languages:vec![EnUsQwerty,RuRu],
            current_layout:Some(EnUsQwerty),..Default::default()};
        notifications::publish_osk_prefs(&ctx,&bp.settings.osk_prefs);
        let scope=Scope {visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),
            owner:42,epoch:1,wake:current_wake_epoch()};
        let mut visit=Visit {scope,prefs:bp.settings.osk_prefs.clone(),scroll:(37.,51.),
            opened:0,painted:Some(1),back:true,touch:None,geometry:Default::default(),keys:Default::default()};
        let screen = Rect::from_min_size(pos2(0.,0.),vec2(640.,360.));
        let board = screen.shrink2(vec2(20.,75.));
        let mut paint_layout = |visit: &mut Visit, scale: f32, density: f32| {
            let mut layout = None;
            let mut raw = egui::RawInput {screen_rect:Some(screen), ..Default::default()};
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(density);
            let mut out = ctx.run_ui(raw, |ui| {
                let keys = visit.keys.keyboard.get_or_insert_with(|| osk::ThemePreviewState::new(&visit.prefs));
                layout = Some(keys.paint(ui, &ui::Theme::default(), board, scale).unwrap().layout);
            });
            textures.finish(&mut out);
            layout.unwrap()
        };
        assert_eq!(paint_layout(&mut visit, 1.0, 1.0), EnUsQwerty);
        let box_rect=Rect::from_min_size(pos2(20.,20.),vec2(70.,60.));
        assert!(!visit.touch_close(2,box_rect,Some(box_rect.center()),true,true,false,true));

        bp.settings.osk_prefs.enabled_languages=vec![EnUsColemak,RuRu,FrFrAzerty];
        bp.settings.osk_prefs.current_layout=Some(EnUsColemak);
        visit.refresh_snapshot(super::super::keyboard_layout_picker::published_prefs(&bp,&ctx));
        assert!(!visit.back && !visit.fresh(3));
        assert_eq!(visit.prefs.current_layout,Some(EnUsQwerty));
        notifications::publish_osk_prefs(&ctx,&bp.settings.osk_prefs);
        visit.refresh_snapshot(super::super::keyboard_layout_picker::published_prefs(&bp,&ctx));
        assert_eq!(visit.prefs,bp.settings.osk_prefs);
        for (scale, density, text_scale) in [(1.0, 1.0, 100), (1.42, 1.42, 100),
            (1.5, 1.0, 100), (1.0, 1.0, 150)]
        {
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, text_scale);
            assert_eq!(paint_layout(&mut visit, scale, density), EnUsColemak);
        }
        // Only the active row changes this time. The last enabled layout
        // must replace a previously painted board even if membership and
        // geometry are otherwise unchanged.
        assert!(bp.settings.osk_prefs.select_layout(FrFrAzerty));
        notifications::publish_osk_prefs(&ctx, &bp.settings.osk_prefs);
        assert_eq!(paint_layout(&mut visit, 1.5, 1.0), EnUsColemak);
        visit.refresh_snapshot(super::super::keyboard_layout_picker::published_prefs(&bp, &ctx));
        assert_eq!(paint_layout(&mut visit, 1.5, 1.0), FrFrAzerty);
        assert!(!visit.touch_close(3,box_rect,Some(box_rect.center()),false,false,true,false));
        assert_eq!(visit.scope,scope);
        visit.painted=Some(3);
        assert!(visit.fresh(4));
        let actual=bp.settings.osk_prefs.clone();
        finish(&mut bp,&ctx,visit,true);
        assert_eq!(bp.settings.last_focus,Some(osk_position_dropdown::theme_preview_focus_id()));
        let scroll=bp.scroller("rows"); assert_eq!((scroll.pos,scroll.target),(37.,51.));
        assert_eq!(bp.settings.osk_prefs,actual);
    }

    #[test]
    fn w53_m29d_keyboard_first_page_shared_card_order_and_active_layouts_visible() {
        const CHILD: &str = "AURORA_W53_M29D_KEYBOARD_FIRST_PAGE";
        const DONE: &str = "w53-m29d-keyboard-first-page-done";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                    "--skip", "--no-auto-login"])
                .env(CHILD, "1")
                // Keep the real SteamApp + Settings frame on the same test
                // stack as the other native Settings fixtures on ARM debug.
                .env("RUST_MIN_STACK", "8388608")
                .output().expect("launch offline keyboard first-page fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE),
                "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        run_keyboard_first_page_fixture();
        println!("{DONE}");
    }

    // Keep the subprocess launcher itself off the renderer's large stack
    // frame; only the isolated child needs to construct the real host.
    #[inline(never)]
    fn run_keyboard_first_page_fixture() {
        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        let host_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(host_ctx);
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo, "host must start in its private, offline preview profile");
        app.demo = false;
        app.prefs.bigpicture_instant_menus = true;
        app.state = client::State::default();
        for event in [
            client::Event::ConnectingScoped { attempt: 9 },
            client::Event::LoggedIn { steam_id: 17, account: "keyboard-first-page".into() },
            client::Event::LaunchEpoch { owner: 17, epoch: 3 },
            client::Event::Link(client::Link::Online),
        ] { app.state.apply(&event); }
        assert_eq!(crate::builtin::store::Store::native_theme_points_session(&app.state), Some((17, 3, 9)),
            "the in-memory fixture must qualify for the real shop row without issuing any action");

        for (scale, density) in [(1.42_f32, 1.42_f32), (1.0, 1.0), (1.5, 1.0)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            bp.active = true;
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp.open_settings_at(KEYBOARD, 1.0);
            bp.settings.accessibility_loaded = true;
            bp.settings.accessibility_cfg.ui_text_scale_pct = 100;
            bp.settings.osk_prefs_loaded = true;
            bp.settings.osk_prefs = OskPreferences {
                enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
                current_layout: None,
                ..Default::default()
            };
            notifications::publish_osk_prefs(&ctx, &bp.settings.osk_prefs);

            let theme = osk_position_dropdown::theme_root_focus_id();
            let preview = osk_position_dropdown::theme_preview_focus_id();
            let shop = Id::unique(("bp-set-row", KEYBOARD, "osk-points-shop"));
            let haptic = Id::unique(("bp-set-row", KEYBOARD, "osk-haptic-strength"));
            let desktop_pos = Id::unique(("bp-set-row", KEYBOARD, osk_position_dropdown::ROW_KEY));
            let overlay_pos = Id::unique(("bp-set-row", KEYBOARD, "osk-position-overlay"));
            let edit = Id::unique(("bp-set-row", KEYBOARD, super::super::keyboard_layout_picker::EDIT_KEY));
            let scale_id = Id::unique(("bp-set-row", KEYBOARD, "osk-scale"));
            let opacity_id = Id::unique(("bp-set-row", KEYBOARD, "osk-opacity"));
            let sens_id = Id::unique(("bp-set-row", KEYBOARD, "osk-trackpad-sens"));

            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0 / density, 1080.0 / density));
            let mut now = 1.0;
            let mut run = |bp: &mut BigPicture, direction: Option<Dir>| -> Vec<egui::epaint::ClippedShape> {
                now += 0.1;
                bp.settings.hw_probe = Some((std::time::Instant::now(), HardwareProbeSnapshot::default()));
                let mut raw = egui::RawInput {
                    focused: true,
                    screen_rect: Some(screen),
                    time: Some(now),
                    ..Default::default()
                };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(density);
                let mut direction = direction;
                let mut presses = Vec::new();
                let mut actions = Vec::new();
                let mut out = ctx.run_ui(raw, |ui| {
                    let input = capture_settings_dropdown(bp, ui.ctx(), &mut presses, true, true);
                    if input.blocks_background { bp.focus.pause_frame(); } else {
                        bp.focus.begin(ui, direction.take(), false);
                    }
                    let mut f = Frame {
                        app: &mut app, actions: &mut actions, t: ui::Theme::default(),
                        s: scale, view: screen, pad: 24.0, now, x: false, y: false,
                        lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0,
                    };
                    page(bp, ui, &mut f);
                    draw_settings_dropdown(bp, ui, &mut f, screen, &input, |_| {});
                    bp.focus.end(&[nav_id(KEYBOARD)], crate::bigpicture::top_search_id());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!(actions.is_empty());
                out.shapes
            };

            let _ = run(&mut bp, None);
            let shapes = run(&mut bp, None);
            let rows = &bp.settings.root_row_ids;
            assert!(rows.len() >= 10, "expected full keyboard rows, got {}", rows.len());
            assert_eq!(&rows[0..7], &[theme, preview, shop, haptic, desktop_pos, overlay_pos, edit],
                "official order must place theme+preview, shop, haptic (3rd), desktop/overlay location, then Active Keyboards Edit");
            let sens_pos = rows.iter().position(|&id| id == sens_id).expect("trackpad sensitivity present");
            let scale_pos = rows.iter().position(|&id| id == scale_id).expect("Odin scale enhancement retained");
            let opacity_pos = rows.iter().position(|&id| id == opacity_id).expect("Odin opacity enhancement retained");
            assert!(scale_pos > sens_pos && opacity_pos == scale_pos + 1,
                "Odin scale/opacity sliders must be placed after native keyboard options");

            // At the official 1920x1080 @ 1.42x viewport, theme+preview share
            // one full-width card and Active Keyboards + layouts fit on page 1.
            if (density - 1.42).abs() < 0.01 {
                // Read the real painted ink and clip. A discarded, elided or
                // partially clipped galley is not proof that a layout fits.
                let visible_ink = |label: &str| shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label && !text.galley.elided => {
                        let ink = text.visual_bounding_rect();
                        (ink.is_positive() && screen.contains_rect(ink) && shape.clip_rect.contains_rect(ink)
                            && ink.bottom() <= screen.bottom() - 40.0).then_some(ink)
                    }
                    _ => None,
                });
                let mut cards = Vec::new();
                for shape in &shapes {
                    let egui::Shape::Rect(card) = &shape.shape else { continue; };
                    if (card.fill == crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_6
                        || card.fill == crate::bigpicture::steam_skin::SpPalette::SETTINGS_FOCUS_END)
                        && card.rect.width() > screen.width() * 0.60
                        && shape.clip_rect.intersect(card.rect).is_positive()
                        && !cards.contains(&card.rect)
                    {
                        cards.push(card.rect);
                    }
                }
                let same_column = |card: Rect, other: Rect| {
                    (card.left() - other.left()).abs() < 1.0
                        && (card.width() - other.width()).abs() < 1.0
                };
                let card_with = |label: &str, column: Option<Rect>| {
                    let ink = visible_ink(label).unwrap_or_else(|| panic!("missing visible {label} ink"));
                    cards.iter().copied().find(|card| {
                        card.contains_rect(ink) && column.is_none_or(|other| same_column(*card, other))
                    }).unwrap_or_else(|| panic!("no full-width painted card contains {label}: ink={ink:?}, column={column:?}, cards={cards:?}"))
                };
                let shop_card = card_with(&i18n::steam_loc_or("#Settings_Keyboard_PointsShop", "Find More Keyboard Themes"), None);
                // register_row emits the selector's smaller hit surface first.
                // It can contain the label and pass the 60% coarse filter,
                // but the shared card is the painted neighbor's full column.
                let theme_card = card_with(t!("Current Keyboard Theme"), Some(shop_card));
                let haptic_card = card_with(&i18n::steam_loc_or("#Settings_Keyboard_Haptics", t!("Haptics")), None);
                let desktop_card = card_with(&i18n::steam_loc_or("#Settings_Keyboard_Location_Desktop", t!("Initial Location (Desktop)")), None);
                let overlay_card = card_with(&i18n::steam_loc_or("#Settings_Keyboard_Location_Overlay", t!("Initial Location (Overlay)")), None);
                let (_, preview_button, preview_clip, _, _) = bp.settings.keyboard_preview.opener
                    .expect("visible preview must publish its real focus geometry");
                let button_painted_at_hit = shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Rect(face)
                        if face.rect == preview_button
                            && (face.fill == steam_skin_settings::COLOR_SETTING_SELECTOR || face.fill == Color32::WHITE)
                            && shape.clip_rect.contains_rect(face.rect))
                });
                assert!(theme_card.contains_rect(preview_button) && preview_clip.contains_rect(preview_button)
                    && same_column(theme_card, shop_card) && button_painted_at_hit,
                    "the real preview button must share the full-width theme selector card: card={theme_card:?}, preview={preview_button:?}, clip={preview_clip:?}, painted={button_painted_at_hit}");
                assert!([theme_card, shop_card, haptic_card, desktop_card, overlay_card].windows(2)
                    .all(|pair| pair[0].bottom() <= pair[1].top()), "painted keyboard cards in first-page order");
                assert!((desktop_card.height() - haptic_card.height()).abs() < 1.0
                    && (overlay_card.height() - haptic_card.height()).abs() < 1.0,
                    "desktop and overlay initial location rows must match single-line haptics height");
                let page_cards = cards.iter()
                    .filter(|card| same_column(**card, theme_card) && card.top() >= theme_card.top())
                    .count();
                assert!(page_cards >= 7, "expected >=7 full-width cards on page 1, got {page_cards}");

                let lang = i18n::language();
                let qwerty = OskInputLanguage::EnUsQwerty.display_name(lang);
                let pinyin = OskInputLanguage::ZhCnPinyin.display_name(lang);
                assert!(visible_ink(qwerty).is_some(), "first enabled keyboard layout must be visible on page 1");
                assert!(visible_ink(pinyin).is_some(), "second enabled keyboard layout must be visible on page 1");
                assert!(visible_ink(t!("Automatic (language and input field)")).is_some(),
                    "real automatic keyboard status must be visible on page 1");
            }

            // Gamepad navigation order across theme, preview, shop, haptic, locations and Edit.
            let _ = run(&mut bp, Some(Dir::Right));
            assert_eq!(bp.focus.current, Some(theme));
            let _ = run(&mut bp, Some(Dir::Right));
            assert_eq!(bp.focus.current, Some(preview));
            let _ = run(&mut bp, Some(Dir::Left));
            assert_eq!(bp.focus.current, Some(theme));
            for expected in [shop, haptic, desktop_pos, overlay_pos, edit] {
                let _ = run(&mut bp, Some(Dir::Down));
                assert_eq!(bp.focus.current, Some(expected));
            }
        }
    }

}
