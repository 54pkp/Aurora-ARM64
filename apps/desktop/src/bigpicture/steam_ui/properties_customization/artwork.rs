//! Native Properties artwork previews and source-scoped button gestures.
use super::super::*;
use super::{Binding, binding};
use crate::builtin::library::{ArtworkPicker, clear_custom_art};
use crate::local_art::{
    ChangeError, ChangeFeedback, ChangeOperation, ChangeReceipt, ChangeStatus, is_registered_uri,
    LookupState, lookup_state, preview_registration_matches,
};

type Receipt = Option<(ChangeOperation, ChangeStatus)>;
type PreviewImage = (egui::load::SizedTexture, Rect);

#[derive(PartialEq, Eq)]
struct PreviewVersion {
    binding: Option<Binding>,
    app: AppId,
    kind: &'static str,
    active: bool,
    custom: Option<String>,
    probing: bool,
    receipt: Receipt,
}

impl PreviewVersion {
    fn read(
        app: AppId,
        kind: &'static str,
        active: bool,
        binding: Option<Binding>,
        feedback: Option<&ChangeFeedback>,
    ) -> Self {
        // Read status before the source, and only probe the admitted app/type.
        let binding = binding.filter(|scope| active && app != 0 && scope.2 == app);
        let receipt = binding.and_then(|_| feedback.and_then(|view| view.status(kind)));
        let (custom, probing) = match binding.map(|_| lookup_state(app, kind)) {
            Some(LookupState::Probing) => (None, true),
            Some(LookupState::Ready(uri)) => (uri, false),
            None => (None, false),
        };
        Self { binding, app, kind, active, custom, probing, receipt }
    }

    fn source(&self) -> Option<std::borrow::Cow<'_, str>> {
        use std::borrow::Cow;
        if !self.has_current_binding() || self.probing || is_pending(self.receipt) {
            return None;
        }
        if let Some(custom) = self.custom.as_deref() {
            // An unregistered custom source never falls back to a default.
            return Some(Cow::Borrowed(custom));
        }
        Some(Cow::Owned(match self.kind {
            "capsule" => model::art::capsule(self.app),
            "hero" => model::art::hero(self.app),
            "logo" => model::art::logo(self.app),
            _ => return None,
        }))
    }

    fn has_current_binding(&self) -> bool {
        self.active && self.app != 0 && self.binding.is_some_and(|scope| scope.2 == self.app)
    }

    fn same_source_slot(&self, other: &Self) -> bool {
        self.binding == other.binding
            && self.app == other.app
            && self.kind == other.kind
            && self.active == other.active
            && self.custom == other.custom
            && self.probing == other.probing
    }

    fn still_current(
        &self,
        latest: &Self,
        uri: &str,
        registered: impl FnOnce(&str) -> bool,
    ) -> bool {
        self == latest
            && latest.active
            && latest.app != 0
            && latest.source().as_deref() == Some(uri)
            && registered(uri)
    }
}

// Only retain the three texture IDs actually submitted by this visible visit.
// A pending native dialog is not authority to restart probes/decode, upload a
// texture, hold an evicted allocation alive, or show a newly selected source.
#[derive(Clone)]
struct PaintedPreviews {
    scope: Binding,
    frame: u64,
    rows: [Option<PaintedPreview>; 3],
}

#[derive(Clone)]
struct PaintedPreview {
    custom: Option<String>,
    texture: egui::load::SizedTexture,
    still_owner: Option<String>,
}

impl PaintedPreviews {
    fn key(ctx: &egui::Context) -> Id {
        Id::new(("w53-properties-art-painted-previews", ctx.viewport_id()))
    }

    fn begin(ctx: &egui::Context, scope: Option<Binding>, foreground: bool) -> Option<Self> {
        let key = Self::key(ctx);
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|data| {
            let old = data.get_temp::<Self>(key);
            data.remove::<Self>(key);
            let scope = scope?;
            if foreground {
                return Some(Self { scope, frame, rows: [None, None, None] });
            }
            let mut old = old.filter(|old| old.scope == scope &&
                (old.frame == frame || old.frame.checked_add(1) == Some(frame)))?;
            old.frame = frame;
            Some(old)
        })
    }

    fn save(self, ctx: &egui::Context) {
        let key = Self::key(ctx);
        ctx.data_mut(|data| data.insert_temp(key, self));
    }

    fn passive_image(&mut self, ctx: &egui::Context, index: usize, kind: &str,
        receipt: Receipt, bounds: Rect, visible: Rect) -> PreviewResolve
    {
        let Some(cached) = self.rows[index].as_ref() else {
            return PreviewResolve::Unavailable;
        };
        let texture = cached.texture;
        let resident = matches!(texture.id, egui::TextureId::Managed(_))
            && ctx.tex_manager().read().meta(texture.id).is_some_and(|meta|
                texture.size == vec2(meta.size[0] as f32, meta.size[1] as f32));
        if is_pending(receipt) || !resident
            || !preview_registration_matches(self.scope.2, kind, cached.custom.as_deref())
            || cached.still_owner.as_deref().is_some_and(|uri|
                !crate::image_cache::retain_linear_still_for_pass(ctx, uri, texture.id))
        {
            self.rows[index] = None;
            return PreviewResolve::Unavailable;
        }
        resolve_contained_texture(texture, bounds, visible)
    }
}

/// Preview orientation is ephemeral presentation only. Never change the
/// actual capsule/hero/logo backend kind or install a different asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewLayout {
    scope: Binding,
    frame: u64,
    portrait: bool,
}

impl PreviewLayout {
    fn observe(previous: Option<Self>, scope: Binding, frame: u64) -> Self {
        if let Some(mut old) = previous.filter(|p| p.scope == scope
            && (p.frame == frame || p.frame.checked_add(1) == Some(frame))) {
            old.frame = frame;
            return old;
        }
        Self { scope, frame, portrait: false }
    }

    fn key(ctx: &egui::Context) -> Id {
        Id::new(("m28z-properties-art-preview-layout", ctx.viewport_id()))
    }

    fn begin(ctx: &egui::Context, scope: Option<Binding>) -> Option<Self> {
        let key=Self::key(ctx);
        let frame=ctx.cumulative_frame_nr();
        ctx.data_mut(|d| {
            if let Some(scope)=scope {
                Some(Self::observe(d.get_temp::<Self>(key),scope,frame))
            } else {
                d.remove::<Self>(key);
                None
            }
        })
    }
}

fn orientation_bounds(envelope: Rect, portrait: bool) -> Option<Rect> {
    // Both choices fit the same reserved rectangle: no focus/scroll drift.
    let aspect=if portrait { vec2(2.0,3.0) } else { vec2(16.0,9.0) };
    contain(envelope,aspect)
}

fn cancel_focus(scope: Option<Binding>, current: Option<Binding>, row: Id) -> Option<Id> {
    (scope.is_some() && scope==current).then_some(row)
}

fn contain(bounds: Rect, size: Vec2) -> Option<Rect> {
    if !bounds.is_positive()
        || !bounds.min.is_finite()
        || !bounds.max.is_finite()
        || !size.x.is_finite()
        || !size.y.is_finite()
        || size.x <= 0.0
        || size.y <= 0.0
    {
        return None;
    }
    let scale = (bounds.width() / size.x).min(bounds.height() / size.y);
    let fitted = size * scale;
    if !fitted.x.is_finite() || !fitted.y.is_finite() || fitted.x <= 0.0 || fitted.y <= 0.0 {
        return None;
    }
    Some(Align2::CENTER_CENTER.align_size_within_rect(fitted, bounds))
}

fn is_pending(receipt: Receipt) -> bool {
    receipt.is_some_and(|(_, state)| state == ChangeStatus::Pending)
}

fn known_custom(uri: Option<&str>) -> bool {
    uri.is_some_and(is_registered_uri)
}

fn focus_change_after_reset(available: bool, pending: bool, custom: bool, focused: bool) -> bool {
    available && !pending && !custom && focused
}

#[allow(clippy::too_many_arguments)]
fn handoff_focus_after_reset(
    bp: &mut BigPicture,
    feedback: Option<&mut ChangeFeedback>,
    kind: &'static str,
    available: bool,
    pending: bool,
    reset_enabled: bool,
    change_id: Id,
    reset_id: Id,
) -> bool {
    if !focus_change_after_reset(
        available,
        pending,
        reset_enabled,
        bp.focus.current == Some(reset_id),
    ) {
        return false;
    }
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.take_press();
    bp.focus.current = Some(change_id);
    bp.preferred = Some(change_id);
    if let Some(view) = feedback {
        view.take_applied_reset(kind);
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn draw_art_action_row(
    ui: &mut Ui,
    focus: &mut Focus,
    row_id: Id,
    change_id: Id,
    r: Rect,
    clip: Rect,
    row_scope: Option<Id>,
    available: bool,
    pending: bool,
    odin_body: bool,
    s: f32,
    title: &str,
    subtitle: Option<&str>,
    button: &str,
    classic_icon: &str,
    classic_value: &str,
) -> bool {
    guarded_complete_property_row(ui, focus, row_id, r, clip, row_scope, |ui, focus| {
        if row_scope.is_none() {
            // Keep the already focused pending row, never add a new
            // focus target while its operation owns input.
            let focused = available
                && pending
                && focus.current == Some(row_id)
                && focus.item(ui, row_id, r, clip, Place::Page).focused;
            if focused {
                focus.hide_ring();
            }
            record_qa_focus_label(row_id, r, clip, focused, title);
            paint_properties_action_face(
                ui, r, clip, title, subtitle, button, false, focused, false, odin_body, s,
            );
            false
        } else if odin_body {
            paint_properties_card_action(
                ui,
                focus,
                row_id,
                r,
                clip,
                title,
                subtitle,
                Some(button),
                false,
                s,
            )
        } else {
            primitives::sp_row_action(
                ui,
                focus,
                row_id,
                r,
                clip,
                title,
                if row_id == change_id {
                    subtitle.or(Some(classic_icon))
                } else {
                    Some(classic_icon)
                },
                Some(classic_value),
                false,
                s,
            )
            .activated
        }
    })
}

fn slot_receipt_label(kind: &str, receipt: Receipt, applied: bool, drawn: bool) -> Option<&'static str> {
    if kind == "hero" && matches!(receipt, Some((ChangeOperation::Import, ChangeStatus::Failed(ChangeError::InvalidImage)))) {
        return Some(t!("Background not saved. Choose a valid image wider than it is tall."));
    }
    receipt_label(receipt, applied, drawn)
}

fn receipt_label(
    receipt: Receipt,
    applied_to_current: bool,
    preview_drawn: bool,
) -> Option<&'static str> {
    match receipt {
        Some((_, ChangeStatus::Pending)) => Some(t!("Saving…")),
        Some((ChangeOperation::Import, ChangeStatus::Applied))
            if applied_to_current && preview_drawn =>
        {
            Some(t!("Artwork saved"))
        }
        Some((ChangeOperation::Reset, ChangeStatus::Applied)) if applied_to_current => {
            Some(t!("Default artwork restored"))
        }
        Some((_, ChangeStatus::Applied)) => None,
        Some((_, ChangeStatus::Failed(error))) => Some(match error {
            ChangeError::InvalidImage => t!("Invalid or unsupported image"),
            ChangeError::Source => t!("Could not read the selected image"),
            ChangeError::Storage => t!("Could not save artwork changes"),
            ChangeError::Incomplete => t!("Artwork changed, but cleanup failed"),
            ChangeError::Readback => t!("Could not verify the artwork change"),
            ChangeError::Busy => t!("Busy, try again"),
            ChangeError::Unavailable => t!("Unavailable"),
            ChangeError::Superseded => t!("Replaced by a newer action"),
        }),
        None => None,
    }
}

#[derive(Debug, PartialEq)]
enum PreviewResolve {
    Ready(PreviewImage),
    Loading,
    Clipped,
    Unavailable,
}

impl PreviewResolve {
    fn image(&self) -> Option<PreviewImage> {
        match self {
            Self::Ready(image) => Some(*image),
            Self::Loading | Self::Clipped | Self::Unavailable => None,
        }
    }

    fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    fn is_clipped(&self) -> bool {
        matches!(self, Self::Clipped)
    }

    fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }
}

fn preview_placeholder(paint_pending: bool, loading: bool) -> &'static str {
    if paint_pending {
        t!("Saving…")
    } else if loading {
        t!("Loading…")
    } else {
        t!("Preview unavailable")
    }
}

// File selection is not an accepted save. Both foreground and passive
// previews leave that message to the full-width Change row.
fn artwork_preview_placeholder(receipt: Receipt, choosing: bool, loading: bool, clipped: bool) -> &'static str {
    let saving = is_pending(receipt);
    if clipped || (choosing && !saving) {
        ""
    } else {
        preview_placeholder(saving, loading)
    }
}

fn resolve_contained_texture(texture: egui::load::SizedTexture, bounds: Rect, visible: Rect) -> PreviewResolve {
    match contain(bounds, texture.size) {
        Some(target) if target.intersect(visible).is_positive() => PreviewResolve::Ready((texture, target)),
        Some(_) => PreviewResolve::Clipped,
        None => PreviewResolve::Unavailable,
    }
}

// Recheck the result of decoding at the point it will actually be painted.
// An old result may still be resident (or even still registered) after the
// currently selected app, slot, visit, or same-slot source has changed.
fn recheck_preview(
    candidate: PreviewResolve,
    seen: &PreviewVersion,
    latest: &PreviewVersion,
    source: Option<&str>,
    registered: impl FnOnce(&str) -> bool,
) -> (PreviewResolve, bool) {
    let bound = latest.has_current_binding();
    if let Some(uri) = source.filter(|_| candidate.is_ready() || candidate.is_clipped()) {
        if seen.still_current(latest, uri, registered) {
            (candidate, false)
        } else {
            let placeholder = if bound { PreviewResolve::Loading } else { PreviewResolve::Unavailable };
            (placeholder, true)
        }
    } else {
        let changed = !seen.same_source_slot(latest) || seen.receipt != latest.receipt;
        let loading = bound && (changed || seen.probing || candidate.is_loading());
        let placeholder = if loading { PreviewResolve::Loading } else { PreviewResolve::Unavailable };
        (placeholder, changed)
    }
}

// A decoder can publish a replacement or complete a receipt before returning
// Loading, Clipped or an error, not only Ready. Never probe in passive paint.
fn recheck_before_art_actions(
    candidate: PreviewResolve,
    seen: &PreviewVersion,
    source: Option<&str>,
    available: bool,
    latest: impl FnOnce() -> PreviewVersion,
    registered: impl FnOnce(&str) -> bool,
) -> (PreviewResolve, bool) {
    if available {
        recheck_preview(candidate, seen, &latest(), source, registered)
    } else {
        (candidate, false)
    }
}

// A row invalidated during decode is temporarily pending for focus only.
// Its activation scope is absent, but the old logical target must not vanish
// or hand off to Change until the newly observed source actually settles.
fn artwork_row_waiting(pending: bool, probing: bool, refresh_row: bool) -> bool {
    pending || probing || refresh_row
}

// The first-row preference is a fallback, not authority to move a
// currently focused row while its source is being revalidated. A later
// slot must not overwrite the pending row's reveal preference either.
fn keep_art_row_focus_on_refresh(bp: &mut BigPicture, refresh_row: bool, change: Id, reset: Id) -> bool {
    if refresh_row && bp.focus.current.is_some_and(|id| id == change || id == reset) {
        bp.preferred = bp.focus.current;
        true
    } else {
        false
    }
}

fn resolve_preview(ui: &Ui, bounds: Rect, visible: Rect, uri: Option<&str>) -> PreviewResolve {
    if !visible.is_positive() {
        return PreviewResolve::Unavailable;
    }
    let Some(uri) = uri.filter(|uri| !uri.is_empty() && is_registered_uri(uri)) else {
        return PreviewResolve::Unavailable;
    };
    if let Some(texture) = w::load_contained_texture(ui, uri, bounds.size()) {
        return resolve_contained_texture(texture, bounds, visible);
    }
    if w::image_state(ui, uri) == w::ImageState::Loading {
        PreviewResolve::Loading
    } else {
        PreviewResolve::Unavailable
    }
}

fn draw_preview(
    ui: &Ui,
    bounds: Rect,
    visible: Rect,
    image: Option<PreviewImage>,
    placeholder: &str,
    card: bool,
    s: f32,
) {
    if !visible.is_positive() {
        return;
    }
    let painter = ui.painter().with_clip_rect(visible);
    let (corner, fill) = if card {
        (primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6)
    } else {
        (CornerRadius::ZERO, SpPalette::GREYNEUTRAL_5)
    };
    painter.rect_filled(bounds, corner, fill);
    if let Some((texture, target)) = image {
        painter.image(
            texture.id,
            target,
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        return;
    }
    if placeholder.is_empty() {
        return;
    }
    paint::line(
        &painter,
        bounds.center(),
        Align2::CENTER_CENTER,
        placeholder,
        w::font(11.0 * s),
        Color32::WHITE,
        (bounds.width() - 8.0 * s).max(1.0),
    );
}

type StartPicker<'a> = &'a dyn Fn(&mut ArtworkPicker, &egui::Context, Binding,
    &'static str, Option<String>) -> Result<(), ChangeError>;

struct DrawAuthority<'a> {
    owner: model::SteamId,
    launch_epoch: u64,
    allowed: bool,
    start_picker: StartPicker<'a>,
    reset_art: fn(&egui::Context, AppId, &'static str) -> Result<ChangeReceipt, ChangeError>,
}

fn picker_cell(ctx: &egui::Context) -> std::sync::Arc<std::sync::Mutex<ArtworkPicker>> {
    let key = Id::new(("m29g-properties-art-picker", ctx.viewport_id()));
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<std::sync::Arc<std::sync::Mutex<ArtworkPicker>>>(key).clone()
    })
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    app: AppId,
    owner: Option<model::SteamId>,
    has_inline_confirm: bool,
    left: f32,
    y: f32,
    width: f32,
    clip: Rect,
    s: f32,
    odin_body: bool,
    card_gap: f32,
    row_h: f32,
    card_detail_h: f32,
    sort_available: bool,
    sort_blocks_art: bool,
) -> f32 {
    let rt = f.app._rt.handle();
    let start_picker = |picker: &mut ArtworkPicker, ctx: &egui::Context, scope: Binding,
                        kind: &'static str, previous: Option<String>| {
        picker.start(ctx, rt, scope, kind, previous)
    };
    draw_bound(bp, ui, DrawAuthority {
        owner: f.app.state.steam_id, launch_epoch: f.app.state.launch_epoch,
        allowed: !f.app.exiting && !f.app.demo, start_picker: &start_picker, reset_art: clear_custom_art,
    }, app, owner, has_inline_confirm, left, y, width, clip, s, odin_body,
        card_gap, row_h, card_detail_h, sort_available, sort_blocks_art)
}

#[allow(clippy::too_many_arguments)]
fn draw_bound(
    bp: &mut BigPicture,
    ui: &mut Ui,
    authority: DrawAuthority<'_>,
    app: AppId,
    owner: Option<model::SteamId>,
    has_inline_confirm: bool,
    left: f32,
    mut y: f32,
    width: f32,
    clip: Rect,
    s: f32,
    odin_body: bool,
    card_gap: f32,
    row_h: f32,
    card_detail_h: f32,
    sort_available: bool,
    sort_blocks_art: bool,
) -> f32 {
    let binding = binding(bp, owner, authority.launch_epoch).filter(|scope| {
        scope.0 == authority.owner
            && scope.2 == app
            && bp.active
            && bp.is_steam_skin()
            && !bp.in_game()
            && authority.allowed
    });
    let mut feedback = ChangeFeedback::begin(ui.ctx(), binding);
    // A native picker can take OS focus without ending the Properties visit.
    // Covers and route/identity changes *do* retire that visit's selection.
    let page_active = app != 0 && bp.page() == Page::GameManage(app);
    let route_open = page_active && binding.is_some()
        && !sort_blocks_art
        && !bp.pin_modal_open()
        && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open()
        && !bp.is_surface_pin_restricted(
            crate::bigpicture::system::family_pin::RestrictedSurface::Settings,
        )
        && !bp.launch_modal_owns_input()
        && ui.is_visible()
        && ui.ctx().input(|input| input.viewport().minimized != Some(true))
        && ui.opacity() >= 0.99
        && ui.is_enabled()
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && !bp.launch_dialog && !bp.osk_open() && !has_inline_confirm && bp.manage.launch.is_none();
    let discarding = ui.ctx().will_discard();
    let available = route_open && !discarding && property_view_clear(bp, ui, app, has_inline_confirm);
    let admitted = binding.filter(|_| available);
    let cell = picker_cell(ui.ctx());
    let mut picker = cell.lock().unwrap_or_else(|p| p.into_inner());
    let mut restored_change_focus = false;
    if !discarding
        && let Some((kind, outcome)) = picker.poll(ui.ctx(), binding.filter(|_| route_open), available,
        |kind| feedback.as_ref().is_some_and(|v| !is_pending(v.status(kind))))
        && let Some(view) = feedback.as_mut()
    {
        match outcome {
            Ok(Some(receipt)) => view.record(kind, ChangeOperation::Import, Ok(receipt)),
            terminal => {
                if let Err(error) = &terminal {
                    view.record(kind, ChangeOperation::Import, Err(*error));
                }
                let id = Id::unique(("bp-game-change-art", app, kind));
                if let Some(scope) = admitted
                    && let Some(row) = cancel_focus(admitted, binding.filter(|_| route_open && page_active), id)
                {
                    if terminal.is_ok() {
                        view.retire_picker_feedback(scope, kind);
                    }
                    restored_change_focus = true;
                    bp.focus.retire_drawer_pointer_for_repaint();
                    bp.focus.take_press();
                    bp.focus.current = Some(row);
                    bp.preferred = Some(row);
                }
            }
        }
        ui.ctx().request_repaint();
    }
    // poll() retires mismatched visit/app/owner/frame before touching the channel.
    // After that check, an unfocused view with a surviving picker can only paint
    // already submitted pixels. It does not acquire activation/receipt authority.
    let passive = !available && route_open && !discarding
        && !crate::bigpicture::handoff::focused(ui.ctx()) && picker.kind().is_some();
    let paint_binding = binding.filter(|_| available || passive);
    let mut painted = (!discarding)
        .then(|| PaintedPreviews::begin(ui.ctx(), paint_binding, available)).flatten();
    let mut layout = (!discarding)
        .then(|| PreviewLayout::begin(ui.ctx(), paint_binding)).flatten();
    let mut first = !sort_available && available && !restored_change_focus;
    let row_height = if odin_body { card_detail_h } else { row_h };
    let row_step = row_height + if odin_body { card_gap } else { 0.0 };

    // A real controller-tappable preview-only orientation row, scoped to
    // the current visit, not a new artwork kind or persisted preference.
    let orientation_row=Rect::from_min_size(pos2(left,y),vec2(width,row_height));
    y += row_step;
    let orientation_id=Id::unique(("m28z-art-preview-orientation",app));
    let portrait=layout.is_some_and(|p|p.portrait);
    let orientation_scope=admitted.filter(|_| picker.kind().is_none())
        .map(|scope|Id::unique(("m28z-art-preview-orientation",scope,portrait)));
    let current_ratio=if portrait {"2:3"} else {"16:9"};
    let next_ratio=if portrait {"16:9"} else {"2:3"};
    let orientation_changed=guarded_complete_property_row(ui,&mut bp.focus,orientation_id,
        orientation_row,clip,orientation_scope,|ui,focus| {
        if orientation_scope.is_none() {
            paint_properties_action_face(ui,orientation_row,clip,t!("Preview"),Some(current_ratio),
                next_ratio,false,false,false,odin_body,s);
            false
        } else if odin_body {
            paint_properties_card_action(ui,focus,orientation_id,orientation_row,clip,t!("Preview"),
                Some(current_ratio),Some(next_ratio),false,s)
        } else {
            primitives::sp_row_action(ui,focus,orientation_id,orientation_row,clip,t!("Preview"),
                Some(current_ratio),Some(next_ratio),false,s).activated
        }
    });
    if let Some(state)=layout.as_mut() {
        if orientation_changed {
            state.portrait=!state.portrait;
            bp.focus.retire_drawer_pointer_for_repaint();
            ui.ctx().request_repaint();
        }
        // The already painted ratio and images use this pass's old mode;
        // the next paint uses the newly committed preview-only mode.
        let key=PreviewLayout::key(ui.ctx());
        ui.ctx().data_mut(|d|d.insert_temp(key,*state));
    }

    for (index, (kind, label)) in [
        ("capsule", t!("Custom cover")),
        ("hero", t!("Custom background")),
        ("logo", t!("Custom logo")),
    ].into_iter().enumerate() {
        let version = PreviewVersion::read(app, kind, page_active, admitted, feedback.as_ref());
        let receipt = if passive {
            feedback.as_ref().and_then(|view| view.status(kind))
        } else {
            version.receipt
        };
        let pending = is_pending(receipt) || picker.kind() == Some(kind);
        let custom = &version.custom;
        let envelope =
            Rect::from_min_size(pos2(left, y), vec2((width * 0.34).min(214.0 * s), 90.0 * s));
        let preview = orientation_bounds(envelope, portrait).unwrap_or(Rect::NOTHING);
        let visible = preview.intersect(clip).intersect(ui.clip_rect());
        let source = version.source();
        let resolved = resolve_preview(ui, preview, visible, source.as_deref());
        // Decoding may finish while another source is published. Fence the
        // row just like the painter: even a live old default URI is not
        // evidence that the current art is Default, nor authority to act.
        let (resolved, refresh_row) = recheck_before_art_actions(
            resolved, &version, source.as_deref(), available,
            || PreviewVersion::read(app, kind, page_active, admitted, feedback.as_ref()),
            is_registered_uri,
        );
        let row_waiting = artwork_row_waiting(pending, version.probing, refresh_row);
        if refresh_row {
            ui.ctx().request_repaint();
        }
        let preview_ready = resolved.is_ready()
            && visible.contains(preview.min)
            && visible.contains(preview.max);
        y += if odin_body {
            90.0 * s + card_gap
        } else {
            94.0 * s
        };

        let change_id = Id::unique(("bp-game-change-art", app, kind));
        let reset_id = Id::unique(("bp-game-reset-art", app, kind));
        let scope = binding.filter(|_| available && !row_waiting
            && picker.kind().is_none()).map(|binding| {
            Id::unique((
                "w52-properties-art-activation",
                binding,
                kind,
                custom.as_deref(),
            ))
        });
        let reset_enabled = known_custom(custom.as_deref());
        let applied_to_current = !passive
            && receipt.is_some_and(|(_, status)| status == ChangeStatus::Applied)
            && feedback
                .as_ref()
                .is_some_and(|view| view.applied_matches_preview(kind, custom.as_deref()));
        let reason = if sort_blocks_art {
            None
        } else if picker.kind() == Some(kind) {
            Some(t!("Waiting for file selection"))
        } else {
            slot_receipt_label(kind, receipt, applied_to_current, preview_ready)
                .or_else(|| (!available && !passive).then(|| t!("Unavailable")))
                .or_else(|| (version.probing || refresh_row).then(|| preview_placeholder(false, true)))
                .or_else(|| (preview_ready && custom.is_none()).then(|| t!("Default")))
        };

        if keep_art_row_focus_on_refresh(bp, refresh_row, change_id, reset_id) {
            first = false;
        } else if first && !version.probing && !refresh_row {
            bp.preferred = Some(change_id);
            first = false;
        }
        handoff_focus_after_reset(
            bp,
            feedback.as_mut(),
            kind,
            available,
            row_waiting,
            reset_enabled,
            change_id,
            reset_id,
        );

        let change = Rect::from_min_size(pos2(left, y), vec2(width, row_height));
        y += row_step;
        if draw_art_action_row(
            ui,
            &mut bp.focus,
            change_id,
            change_id,
            change,
            clip,
            scope,
            available,
            row_waiting,
            odin_body,
            s,
            label,
            reason,
            t!("Change"),
            icons::IMAGE,
            t!("Change"),
        ) && matches!(lookup_state(app, kind), LookupState::Ready(current) if &current == custom)
            && let Some(view) = feedback.as_mut()
        {
            if let Some(scope) = admitted
                && let Err(error) = (authority.start_picker)(&mut picker, ui.ctx(), scope, kind, custom.clone())
            {
                view.record(kind, ChangeOperation::Import, Err(error));
                ui.ctx().request_repaint();
            }
        }

        // Always reserve the same row. A source arriving/disappearing may
        // enable/disable Reset but must not move later art actions.
        let reset = Rect::from_min_size(pos2(left, y), vec2(width, row_height));
        y += row_step;
        let reset_scope = scope.filter(|_| reset_enabled && picker.kind().is_none());
        if draw_art_action_row(
            ui,
            &mut bp.focus,
            reset_id,
            change_id,
            reset,
            clip,
            reset_scope,
            available,
            row_waiting,
            odin_body,
            s,
            t!("Reset to defaults"),
            Some(label),
            t!("Reset"),
            icons::RESTORE,
            label,
        ) && matches!(lookup_state(app, kind), LookupState::Ready(current) if &current == custom)
            && let Some(view) = feedback.as_mut()
            && !is_pending(view.status(kind))
        {
            let outcome = (authority.reset_art)(ui.ctx(), app, kind);
            if outcome.is_err() {
                ui.ctx().request_repaint();
            }
            view.record(kind, ChangeOperation::Reset, outcome);
        }

        if passive {
            let resolved = painted.as_mut().map_or(PreviewResolve::Unavailable, |painted|
                painted.passive_image(ui.ctx(), index, kind, receipt, preview, visible));
            let placeholder = artwork_preview_placeholder(
                receipt, picker.kind() == Some(kind), false, resolved.is_clipped(),
            );
            draw_preview(ui, preview, visible, resolved.image(), placeholder, odin_body, s);
            continue;
        }

        // Change/Reset can invalidate a candidate in this very pass. A worker
        // can also publish a new custom source while the old/default texture
        // resolves. Only submit a texture once the same app/type still selects
        // it, even when the old URI remains registered or is a default URL.
        let current_page = app != 0 && bp.page() == Page::GameManage(app);
        let current_scope = super::binding(bp, owner, authority.launch_epoch)
            .filter(|scope| Some(*scope) == admitted && current_page && property_view_clear(bp, ui, app, has_inline_confirm)
                && !bp.pin_modal_open() && !bp.is_lock_screen_active());
        let latest = PreviewVersion::read(app, kind, current_page, current_scope, feedback.as_ref());
        let bound = latest.has_current_binding();
        let (resolved, repaint) =
            recheck_preview(resolved, &version, &latest, source.as_deref(), is_registered_uri);
        if repaint {
            ui.ctx().request_repaint();
        }
        let image = resolved.image();
        let placeholder = if !bound {
            t!("Unavailable")
        } else {
            artwork_preview_placeholder(
                latest.receipt, picker.kind() == Some(kind),
                resolved.is_loading(), resolved.is_clipped(),
            )
        };
        draw_preview(ui, preview, visible, image, placeholder, odin_body, s);
        // An upload/contained texture is not a painted witness. In particular,
        // a fully clipped brush must not become visible merely by moving the
        // viewport while a native chooser has taken focus.
        if let (Some(painted), Some((texture, _)), Some(source)) =
            (painted.as_mut(), image, source.as_deref())
        {
            let still_owner = ui.ctx().tex_manager().read().meta(texture.id).and_then(|meta| {
                let name = meta.name.as_str();
                (name == source || w::parse_sized(name).is_some_and(|(uri, ..)| uri == source))
                    .then(|| meta.name.clone())
            });
            painted.rows[index] = Some(PaintedPreview {
                texture,
                custom: latest.custom.clone(),
                still_owner,
            });
        }
    }
    if let Some(painted) = painted {
        painted.save(ui.ctx());
    }
    if let Some(feedback) = feedback {
        feedback.save(ui.ctx());
    }
    y
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m56k_delayed_old_art_never_paints_after_game_round_trip() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let bounds = Rect::from_min_size(pos2(16.0, 20.0), vec2(96.0, 80.0));
        let mut render = |seen: &PreviewVersion, latest: &PreviewVersion,
                          texture: &egui::TextureHandle, should_paint: bool| {
            let mut observed = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let candidate = resolve_contained_texture(
                    egui::load::SizedTexture::new(texture.id(), texture.size_vec2()), bounds, bounds,
                );
                let (result, refresh) =
                    recheck_preview(candidate, seen, latest, seen.source().as_deref(), |_| true);
                observed = Some((refresh, result.is_ready()));

                draw_preview(ui, bounds, bounds, result.image(), "", false, 1.0);
            });
            textures.with_frame(&mut out, |frame, output| {
                assert_eq!(observed, Some((!should_paint, should_paint)));
                assert!(frame.image(texture.id()).is_some(), "decoded texture really is resident");
                assert_eq!(
                    ctx.tessellate(output.shapes.clone(), output.pixels_per_point)
                        .iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                            if m.texture_id == texture.id() && m.vertices.len() >= 4)),
                    should_paint, "only the current source may paint"
                );
            });
        };
        let texture = |color| ctx.load_texture("synth", egui::ColorImage::filled([8, 8], color),
            egui::TextureOptions::LINEAR);
        let old = texture(Color32::RED);
        let fresh = texture(Color32::GREEN);
        assert_ne!(old.id(), fresh.id());
        for (app, kind) in [(4_210_201_271, "capsule"), (4_210_201_272, "hero"), (4_210_201_273, "logo")] {
            let other_kind = if kind == "hero" { "logo" } else { "hero" };
            let snapshot = |app, kind, visit, receipt| PreviewVersion {
                binding: Some((11, 2, app, visit, visit)),
                app, kind, active: true, custom: Some("synthetic:same-token".to_owned()),
                probing: false, receipt,
            };
            let before = snapshot(app, kind, 4, None);
            let other_app = snapshot(app + 1, other_kind, 5, None);
            let returned = snapshot(app, kind, 6,
                Some((ChangeOperation::Import, ChangeStatus::Failed(ChangeError::Storage))));
            let old_row = Id::unique(("bp-game-change-art", app, kind));
            let other_row = Id::unique(("bp-game-change-art", app + 1, other_kind));
            render(&before, &before, &old, true);
            render(&before, &other_app, &old, false);
            assert_eq!(cancel_focus(before.binding, other_app.binding, old_row), None);
            assert_eq!(cancel_focus(other_app.binding, other_app.binding, other_row), Some(other_row));
            render(&before, &returned, &old, false);
            assert_eq!(cancel_focus(before.binding, returned.binding, old_row), None);
            render(&returned, &returned, &fresh, true);
            assert_eq!(cancel_focus(returned.binding, returned.binding, old_row), Some(old_row));
        }
    }

    #[test]
    fn m56k_passive_art_cache_expires_across_a_missing_draw_or_new_visit() {
        let scope = (11, 2, 4_210_201_271, 4, 5);
        let ctx = egui::Context::default();
        let pass = |check: &mut dyn FnMut()| {
            let mut out = ctx.run_ui(Default::default(), |_| check());
            crate::test_textures::finish_frame(&ctx, &mut out);
        };
        pass(&mut || PaintedPreviews::begin(&ctx, Some(scope), true).unwrap().save(&ctx));
        pass(&mut || PaintedPreviews::begin(&ctx, Some(scope), false)
            .expect("contiguous passive paint keeps the same visit").save(&ctx));
        pass(&mut || {});
        pass(&mut || assert!(PaintedPreviews::begin(&ctx, Some(scope), false).is_none(),
            "passive paint must not revive a frame skipped by the artwork route"));
        pass(&mut || PaintedPreviews::begin(&ctx, Some(scope), true).unwrap().save(&ctx));
        pass(&mut || assert!(PaintedPreviews::begin(&ctx, Some((11, 2, scope.2, 5, 6)), false).is_none(),
            "same app in a new visit cannot recover the old passive cache"));
    }

    #[test]
    fn m28z_preview_orientation_is_visit_local_and_preserves_envelope_and_backend_kind() {
        let scope=(11,2,410,4,5);
        let mut first=PreviewLayout::observe(None,scope,10);
        assert!(!first.portrait);
        first.portrait=true;
        assert!(PreviewLayout::observe(Some(first),scope,10).portrait);
        assert!(PreviewLayout::observe(Some(first),scope,11).portrait);
        assert!(!PreviewLayout::observe(Some(first),scope,12).portrait);
        for different in [(12,2,410,4,5),(11,3,410,4,5),(11,2,411,4,5),
            (11,2,410,6,5),(11,2,410,4,6)] {
            assert!(!PreviewLayout::observe(Some(first),different,11).portrait);
        }
        for scale in [1.0,1.5] {
            let envelope=Rect::from_min_size(pos2(7.0,30.0),vec2(214.0*scale,90.0*scale));
            let wide=orientation_bounds(envelope,false).unwrap();
            let tall=orientation_bounds(envelope,true).unwrap();
            assert!((wide.width()/wide.height()-16.0/9.0).abs()<0.001);
            assert!((tall.width()/tall.height()-2.0/3.0).abs()<0.001);
            for frame in [wide,tall] {
                assert!(envelope.expand(0.001).contains_rect(frame));
                for metadata in [vec2(4096.0,1.0),vec2(1.0,4096.0),vec2(800.0,1200.0)] {
                    let target=contain(frame,metadata).unwrap();
                    assert!(frame.expand(0.001).contains_rect(target));
                    assert!((target.center()-frame.center()).length()<0.001);
                }
            }
        }
        let row=Id::new("fixture/change/hero");
        assert_eq!(cancel_focus(Some(scope),Some(scope),row),Some(row));
        assert_eq!(cancel_focus(Some(scope),Some((11,2,411,4,5)),row),None);
        assert_eq!(cancel_focus(Some(scope),Some((12,2,410,4,5)),row),None);
        assert_eq!(cancel_focus(Some(scope),None,row),None);
        assert_eq!(cancel_focus(None,None,row),None);
    }

    #[test]
    fn m28z_preview_rejects_wrong_uri_and_old_owner_login_visit_even_if_registered() {
        let scope=(11,2,410,4,5);
        let selected=PreviewVersion{binding:Some(scope),app:410,kind:"capsule",active:true,
            custom:Some("synthetic:portrait".into()),probing:false,receipt:None};
        assert!(selected.still_current(&selected,"synthetic:portrait",|_|true));
        assert!(!selected.still_current(&selected,"synthetic:landscape",|_|true));
        for binding in [None,Some((12,2,410,4,5)),Some((11,3,410,4,5)),Some((11,2,410,7,5)),
            Some((11,2,410,4,6)),Some((11,2,411,4,5))] {
            let latest=PreviewVersion{binding,app:410,kind:"capsule",active:true,
                custom:Some("synthetic:portrait".into()),probing:false,receipt:None};
            assert!(!selected.still_current(&latest,"synthetic:portrait",|_|true));
        }
        let revoked=PreviewVersion{binding:None,app:410,kind:"capsule",active:true,custom:None,probing:false,receipt:None};
        assert!(revoked.source().is_none(), "covered/unknown owner cannot probe default or custom");
    }

    #[test]
    fn extreme_artwork_keeps_the_entire_source_within_its_preview() {
        let bounds = Rect::from_min_size(pos2(5.0, 20.0), vec2(214.0, 58.0));
        for source in [
            vec2(4096.0, 1.0),
            vec2(1.0, 4096.0),
            vec2(400.0, 180.0),
            vec2(1.0, 1.0),
        ] {
            let target = contain(bounds, source).unwrap();
            assert!(bounds.expand(0.001).contains(target.min));
            assert!(bounds.expand(0.001).contains(target.max));
            assert!((target.center() - bounds.center()).length() < 0.001);
            let x_scale = target.width() / source.x;
            let y_scale = target.height() / source.y;
            assert!((x_scale - y_scale).abs() < 0.001);
        }
        for source in [
            vec2(0.0, 4.0),
            vec2(4.0, f32::NAN),
            vec2(f32::INFINITY, 1.0),
        ] {
            assert_eq!(contain(bounds, source), None);
        }
    }

    #[test]
    fn import_success_requires_matching_readback_and_a_painted_preview() {
        let rejected = Some((ChangeOperation::Import, ChangeStatus::Failed(ChangeError::InvalidImage)));
        assert_eq!(slot_receipt_label("hero", rejected, false, false),
            Some(t!("Background not saved. Choose a valid image wider than it is tall.")));
        assert_eq!(slot_receipt_label("capsule", rejected, false, false),
            Some(t!("Invalid or unsupported image")));
        let imported = Some((ChangeOperation::Import, ChangeStatus::Applied));
        let reset = Some((ChangeOperation::Reset, ChangeStatus::Applied));
        assert_eq!(
            receipt_label(imported, true, true),
            Some(t!("Artwork saved"))
        );
        assert_eq!(receipt_label(imported, true, false), None);
        assert_eq!(receipt_label(imported, false, true), None);
        assert_eq!(
            receipt_label(reset, true, false),
            Some(t!("Default artwork restored"))
        );
        assert_eq!(receipt_label(reset, false, true), None);
    }

    #[test]
    fn rapid_art_changes_reject_late_textures_and_keep_exact_app_and_type() {
        let app = 410;
        for kind in ["capsule", "hero", "logo"] {
            let version = |custom: Option<&str>, receipt| PreviewVersion {
                binding: Some((11, 2, app, 4, 5)),
                app,
                kind,
                active: true,
                custom: custom.map(str::to_owned),
                probing: false,
                receipt,
            };
            let default = version(None, None);
            let selected = version(Some("synthetic:first"), None);
            let importing = version(
                Some("synthetic:first"),
                Some((ChangeOperation::Import, ChangeStatus::Pending)),
            );
            let replaced = version(
                Some("synthetic:second"),
                Some((ChangeOperation::Import, ChangeStatus::Applied)),
            );
            let clearing = version(
                Some("synthetic:second"),
                Some((ChangeOperation::Reset, ChangeStatus::Pending)),
            );
            let cleared = version(None, Some((ChangeOperation::Reset, ChangeStatus::Applied)));
            let current = |seen: &PreviewVersion, latest: &PreviewVersion| {
                seen.source().is_some_and(|uri| seen.still_current(latest, &uri, |_| true))
            };

            // A cold default's completion cannot displace newly selected art.
            assert!(!current(&default, &selected));
            // Same-frame change, cancellation (no receipt change), and late
            // completion after replacement, even if the first URI is live.
            assert!(!current(&selected, &importing));
            assert!(importing.source().is_none());
            assert!(current(&selected, &selected));
            assert!(!current(&selected, &replaced));
            assert!(current(&replaced, &replaced));
            assert!(!replaced.still_current(&replaced, "synthetic:second", |_| false));

            // Reset suppresses old custom art before absence is read back.
            assert!(!current(&replaced, &clearing));
            assert!(clearing.source().is_none());
            assert!(!current(&replaced, &cleared));
            assert_eq!(cleared.source(), default.source());
            assert!(current(&cleared, &cleared));

            let other_app = PreviewVersion { app: app + 1, ..version(Some("synthetic:first"), None) };
            assert!(!current(&selected, &other_app));
            for other_kind in ["capsule", "hero", "logo"].into_iter().filter(|other| *other != kind) {
                let other = PreviewVersion { kind: other_kind, ..version(Some("synthetic:first"), None) };
                assert!(!current(&selected, &other));
            }
        }
    }

    #[test]
    fn w53_m43b_late_same_slot_preview_revalidates_before_paint() {
        let app = 412;
        let make = |uri: &str| PreviewVersion {
            binding: Some((11, 2, app, 4, 5)),
            app,
            kind: "capsule",
            active: true,
            custom: Some(uri.to_owned()),
            probing: false,
            receipt: None,
        };
        let old = make("synthetic:old");
        let new = make("synthetic:new");
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 135.0));
        let ready = || {
            let tex = egui::load::SizedTexture::new(egui::TextureId::Managed(8), vec2(20.0, 10.0));
            resolve_contained_texture(tex, rect, rect)
        };
        let check = |candidate, seen: &PreviewVersion, latest: &PreviewVersion| {
            // Even a live, registered previous image cannot be read as the new source.
            recheck_preview(candidate, seen, latest, seen.source().as_deref(), |_| true)
        };
        assert_eq!(check(ready(), &old, &new), (PreviewResolve::Loading, true));
        assert_eq!(
            check(PreviewResolve::Clipped, &old, &new),
            (PreviewResolve::Loading, true),
        );
        assert_eq!(
            check(PreviewResolve::Unavailable, &old, &new),
            (PreviewResolve::Loading, true),
        );
        let mut other_app = make("synthetic:old");
        other_app.app += 1;
        other_app.binding = Some((11, 2, app + 1, 4, 5));
        let mut other_slot = make("synthetic:old");
        other_slot.kind = "hero";
        let mut other_visit = make("synthetic:old");
        other_visit.binding = Some((11, 2, app, 4, 6));
        for different in [&other_app, &other_slot, &other_visit] {
            assert_eq!(check(ready(), &old, different), (PreviewResolve::Loading, true));
        }
        let inactive = PreviewVersion { active: false, binding: None, ..make("synthetic:old") };
        assert_eq!(check(ready(), &old, &inactive), (PreviewResolve::Unavailable, true));
        assert_eq!(check(PreviewResolve::Unavailable, &new, &new), (PreviewResolve::Unavailable, false));
        assert_eq!(check(PreviewResolve::Loading, &new, &new), (PreviewResolve::Loading, false));
        assert_eq!(check(ready(), &new, &new), (ready(), false));
        let pending = PreviewVersion {
            receipt: Some((ChangeOperation::Import, ChangeStatus::Pending)),
            ..make("synthetic:new")
        };
        let (state, repaint) = check(ready(), &new, &pending);
        assert_eq!((state.is_loading(), repaint), (true, true));
        assert_eq!(
            artwork_preview_placeholder(pending.receipt, false, true, false),
            t!("Saving…"),
        );
        assert_eq!(artwork_preview_placeholder(None, false, false, false), t!("Preview unavailable"));
        assert_eq!(artwork_preview_placeholder(None, true, true, false), "");
    }

    #[test]
    fn disappearing_reset_returns_only_its_own_focus_and_only_after_pending() {
        assert!(focus_change_after_reset(true, false, false, true));
        for (available, pending, custom, focused) in [
            (false, false, false, true),
            (true, true, false, true),
            (true, false, true, true),
            (true, false, false, false),
        ] {
            assert!(!focus_change_after_reset(
                available, pending, custom, focused
            ));
        }
    }

    #[test]
    fn w52_m28g_resolve_preview_distinguishes_loading_from_decode_failure_and_scales_cleanly() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        const LOADING_URI: &str = "https://cdn.example/m28g/loading.png";
        const BROKEN_URI: &str = "https://cdn.example/m28g/broken.png";
        const HERO_URI: &str = "https://cdn.example/m28g/hero.png";

        struct SyntheticPreviewLoader {
            ready: AtomicBool,
        }

        impl TextureLoader for SyntheticPreviewLoader {
            fn id(&self) -> &str {
                "w52-m28g-synthetic-preview-loader"
            }

            fn load(
                &self,
                _: &egui::Context,
                uri: &str,
                _: egui::TextureOptions,
                _: SizeHint,
            ) -> TextureLoadResult {
                let base = w::parse_sized(uri).map_or(uri, |(url, ..)| url);
                match base {
                    LOADING_URI => {
                        if self.ready.load(Ordering::Acquire) {
                            Ok(TexturePoll::Ready {
                                texture: SizedTexture::new(
                                    egui::TextureId::User(2801),
                                    vec2(600.0, 900.0),
                                ),
                            })
                        } else {
                            Ok(TexturePoll::Pending { size: None })
                        }
                    }
                    BROKEN_URI => Err(LoadError::Loading("HTTP 404 not found".into())),
                    HERO_URI => Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(
                            egui::TextureId::User(2802),
                            vec2(1920.0, 620.0),
                        ),
                    }),
                    _ => Err(LoadError::NotSupported),
                }
            }

            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }

        for scale in [0.85_f32, 1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let loader = Arc::new(SyntheticPreviewLoader {
                ready: AtomicBool::new(false),
            });
            ctx.add_texture_loader(loader.clone());
            let bounds = Rect::from_min_size(pos2(16.0, 24.0), vec2(214.0 * scale, 58.0 * scale));
            let visible = bounds;
            loader.ready.store(false, Ordering::Release);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert_eq!(
                    resolve_preview(ui, bounds, visible, Some(LOADING_URI)),
                    PreviewResolve::Loading
                );
                assert_eq!(preview_placeholder(false, true), t!("Loading…"));
                assert_eq!(preview_placeholder(true, true), t!("Saving…"));
                assert_eq!(
                    resolve_preview(ui, bounds, visible, Some(BROKEN_URI)),
                    PreviewResolve::Unavailable
                );
                assert_eq!(preview_placeholder(false, false), t!("Preview unavailable"));
                assert_eq!(
                    resolve_preview(
                        ui,
                        bounds,
                        visible,
                        Some("file:///aurora-local-art/unregistered-m28g.png")
                    ),
                    PreviewResolve::Unavailable
                );
                match resolve_preview(ui, bounds, visible, Some(HERO_URI)) {
                    PreviewResolve::Ready((tex, target)) => {
                        assert_eq!(tex.id, egui::TextureId::User(2802));
                        assert!(bounds.expand(0.001).contains_rect(target));
                    }
                    other => panic!("expected ready hero preview, got {other:?}"),
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);

            loader.ready.store(true, Ordering::Release);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                match resolve_preview(ui, bounds, visible, Some(LOADING_URI)) {
                    PreviewResolve::Ready((tex, target)) => {
                        assert_eq!(tex.id, egui::TextureId::User(2801));
                        assert!(bounds.expand(0.001).contains_rect(target));
                        assert!((target.center() - bounds.center()).length() < 0.01);
                    }
                    other => panic!("expected loaded capsule preview, got {other:?}"),
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn w52_m28g_game_switch_and_inactive_page_never_expose_stale_thumbnail() {
        for kind in ["capsule", "hero", "logo"] {
            let active_a = PreviewVersion {
                binding: Some((11, 2, 510, 4, 5)),
                app: 510,
                kind,
                active: true,
                custom: Some("synthetic:a".into()),
                probing: false,
                receipt: None,
            };
            let inactive_a = PreviewVersion {
                active: false,
                ..PreviewVersion {
                    binding: Some((11, 2, 510, 4, 5)),
                    app: 510,
                    kind,
                    active: true,
                    custom: Some("synthetic:a".into()),
                    probing: false,
                    receipt: None,
                }
            };
            let zero_app = PreviewVersion {
                binding: Some((11, 2, 0, 4, 5)),
                app: 0,
                kind,
                active: true,
                custom: None,
                probing: false,
                receipt: None,
            };
            let active_b = PreviewVersion {
                binding: Some((11, 2, 511, 4, 5)),
                app: 511,
                kind,
                active: true,
                custom: None,
                probing: false,
                receipt: None,
            };
            assert!(inactive_a.source().is_none());
            assert!(zero_app.source().is_none());
            assert!(!active_a.still_current(&inactive_a, "synthetic:a", |_| true));
            assert!(!active_a.still_current(&active_b, "synthetic:a", |_| true));
            assert!(!active_a.same_source_slot(&inactive_a));
            assert!(!active_a.same_source_slot(&active_b));
            assert!(active_a.still_current(&active_a, "synthetic:a", |_| true));
        }
    }

    #[test]
    fn w53_sized_local_jpeg_orientation_before_fit_and_cover() {
        use crate::local_art::preview_test_art::{Registration, quadrant_jpeg};

        for (i, orientation, colors) in [
            (0, 1, [0, 1, 2, 3]),
            (1, 2, [1, 0, 3, 2]),
            (2, 6, [2, 0, 3, 1]),
            (3, 8, [1, 3, 0, 2]),
        ] {
            let jpeg = quadrant_jpeg(orientation);
            let art = Registration::new(4_210_201_110 + i, "capsule", "jpg", jpeg, [192, 128]);
            let ctx = egui::Context::default();
            crate::local_art::install(&ctx);
            crate::sized_images::SizedLoader::install(&ctx);
            crate::image_cache::install_bounded_texture_loader(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let bounds = Rect::from_min_size(pos2(14.0, 18.0), vec2(48.0, 48.0));
            let expected = if orientation >= 6 { [43, 64] } else { [64, 43] };
            let cover_expected = if orientation >= 6 { [64, 96] } else { [96, 64] };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let mut fit = None;
                let mut cover = None;
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    fit = resolve_preview(ui, bounds, bounds, Some(&art.uri)).image();
                    let cover_slot = bounds.translate(vec2(60.0, 0.0));
                    cover = w::cover_texture_first_for_size(ui, cover_slot.size(), &[&art.uri]).1;
                    draw_preview(ui, bounds, bounds, fit, "", false, 1.0);
                    if let Some(cover) = cover {
                        w::paint_cover_texture_at(ui, cover_slot, cover, egui::CornerRadius::ZERO);
                    }
                });
                if let (Some((fit, target)), Some(cover)) = (fit, cover) {
                    textures.with_frame(&mut out, |frame, output| {
                        for (texture, dims, rect) in [(fit, expected, target),
                            (cover, cover_expected, bounds.translate(vec2(60.0, 0.0)))]
                        {
                            let image = frame.image(texture.id).expect("worker texture was uploaded");
                            assert_eq!(image.size, dims, "EXIF {orientation}");
                            for ((x, y), want) in [
                                (dims[0] / 4, dims[1] / 4),
                                (dims[0] * 3 / 4, dims[1] / 4),
                                (dims[0] / 4, dims[1] * 3 / 4),
                                (dims[0] * 3 / 4, dims[1] * 3 / 4),
                            ].into_iter().zip(colors) {
                                let pixel = image.pixels[y * dims[0] + x];
                                let (r, g, b) = (pixel.r(), pixel.g(), pixel.b());
                                assert_eq!([r > 160, g > 160, b > 160], match want {
                                    0 => [true, false, false],
                                    1 => [false, true, false],
                                    2 => [false, false, true],
                                    _ => [true, true, false],
                                }, "EXIF {orientation}, ({x}, {y}): {pixel:?}");
                            }
                            assert!(output.shapes.iter().any(|s| match &s.shape {
                                // The standard cover uses Image::paint_at (RectShape/brush).
                                egui::Shape::Rect(shape) if texture.id == cover.id => shape.rect == rect
                                    && shape.brush.as_ref().is_some_and(|b| b.fill_texture_id == texture.id),
                                // The actual Properties painter uses Painter::image (epaint mesh).
                                egui::Shape::Mesh(mesh) if texture.id == fit.id => mesh.texture_id == texture.id
                                    && mesh.calc_bounds() == rect
                                    && mesh.vertices.iter().any(|v| v.uv == Pos2::ZERO)
                                    && mesh.vertices.iter().any(|v| v.uv == pos2(1.0, 1.0)),
                                _ => false,
                            }), "no real fit/cover paint for EXIF {orientation}");
                            assert!(ctx.tessellate(output.shapes.clone(), output.pixels_per_point)
                                .iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                                    if m.texture_id == texture.id && m.vertices.len() >= 4)));
                        }
                    });
                    break;
                }
                textures.finish(&mut out);
                assert!(std::time::Instant::now() < deadline, "timed out waiting for EXIF {orientation}");
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            let retired = art.uri.clone();
            drop(art);
            let mut out = ctx.run_ui(Default::default(), |ui| {
                assert_eq!(resolve_preview(ui, bounds, bounds, Some(&retired)), PreviewResolve::Unavailable);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w53_properties_art_cold_probe_narrow_clip_and_picker_error_focus() {
        use crate::local_art::preview_test_art::PendingProbe;
        for (case, lang, scale) in [
            (0, i18n::Lang::SimplifiedChinese, 1.0_f32),
            (1, i18n::Lang::Russian, 1.5_f32),
        ] {
            crate::builtin::with_language(lang, || {
                let a = 4_210_201_210 + case * 2;
                let b = a + 1;
                let cold = [a, b].map(|app| ["capsule", "hero", "logo"].map(|kind| PendingProbe::new(app, kind)));
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                crate::local_art::install(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1450.0, 1250.0));
                let mut bp = BigPicture::default();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                bp.active = true;
                let start = |_: &mut ArtworkPicker, _: &egui::Context, _: Binding, _: &'static str,
                    _: Option<String>| -> Result<(), ChangeError> { panic!("cold or stale confirm opened picker") };
                let render = |app, bp: &mut BigPicture| {
                    ctx.run_ui(egui::RawInput {screen_rect: Some(screen), focused: true, ..Default::default()}, |ui| {
                        bp.focus.begin(ui, None, true);
                        draw_bound(bp, ui, DrawAuthority {
                            owner: 7, launch_epoch: 3, allowed: true, start_picker: &start,
                            reset_art: |_, _, _| panic!("cold read must not reset art"),
                        }, app, Some(7), false, 22.0, 25.0, 1060.0, screen, scale, true,
                            6.0, 44.0 * scale, 48.0 * scale, false, false);
                    })
                };
                for app in [a, b] {
                    bp.open(Page::GameManage(app), 1.0);
                    bp.manage.property_tab = GamePropertiesTab::Customization;
                    let scope = binding(&bp, Some(7), 3).unwrap();
                    let version = PreviewVersion::read(app, "capsule", true, Some(scope), None);
                    bp.focus.current = Some(Id::unique(("bp-game-change-art", app, "capsule")));
                    let mut out = render(app, &mut bp);
                    textures.with_frame(&mut out, |_, output| {
                        assert!(version.probing);
                        assert!(version.source().is_none());
                        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                            egui::Shape::Text(text) if text.galley.text() == preview_placeholder(false, true))));
                        assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape,
                            egui::Shape::Text(text) if text.galley.text() == t!("Default"))));
                    });
                    if app == a {
                        cold[0][0].publish_empty();
                        let ready = PreviewVersion::read(a, "capsule", true, Some(scope), None);
                        assert!(ready.source().is_some() && !ready.probing);
                    }
                }

                cold[1][1].publish_empty();
                let scope = binding(&bp, Some(7), 3).unwrap();
                let hero_row = Id::unique(("bp-game-change-art", b, "hero"));
                let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
                let cell = picker_cell(&ctx);
                cell.lock().unwrap().start_buffered_test_pick(
                    &ctx, &rt, scope, "hero", None, Err(ChangeError::Source),
                );
                bp.focus.current = None;
                let mut out = render(b, &mut bp);
                textures.finish(&mut out);
                assert_eq!(bp.focus.current, Some(hero_row));
                assert_eq!(bp.preferred, Some(hero_row));
                assert_eq!(cell.lock().unwrap().kind(), None);
                assert_eq!(ChangeFeedback::begin(&ctx, Some(scope)).unwrap().status("hero"),
                    Some((ChangeOperation::Import, ChangeStatus::Failed(ChangeError::Source))));

                for dims in [[4096_usize, 16], [16, 4096]] {
                    // The source remains a 256:1 (or 1:256) asset. Its resident mip
                    // has the same aspect but fits even the default headless upload limit.
                    let mut source = egui::ColorImage::filled(dims, Color32::GREEN);
                    *source.pixels.last_mut().unwrap() = Color32::BLUE;
                    let mip = dims.map(|side| side / 2);
                    let mut upload = egui::ColorImage::filled(mip, Color32::TRANSPARENT);
                    for y in 0..mip[1] {
                        for x in 0..mip[0] {
                            // Include both ends of the original image, even on its short axis.
                            let sx = x * (dims[0] - 1) / (mip[0] - 1);
                            let sy = y * (dims[1] - 1) / (mip[1] - 1);
                            upload.pixels[y * mip[0] + x] = source.pixels[sy * dims[0] + sx];
                        }
                    }
                    let handle = ctx.load_texture("synthetic narrow clip", upload, egui::TextureOptions::LINEAR);
                    let texture = egui::load::SizedTexture::new(handle.id(), vec2(dims[0] as f32, dims[1] as f32));
                    let bounds = Rect::from_min_size(pos2(20.0, 20.0), vec2(210.0, 90.0) * scale);
                    let aperture = vec2(20.0, 20.0) * scale;
                    for (visible, intersects_art) in [(Rect::from_min_size(bounds.min, aperture), false),
                        (Rect::from_center_size(bounds.center(), aperture), true)] {
                        let mut result = None;
                        let mut out = ctx.run_ui(egui::RawInput {screen_rect: Some(screen), ..Default::default()}, |ui| {
                            let resolved = resolve_contained_texture(texture, bounds, visible);
                            draw_preview(ui, bounds, visible, resolved.image(),
                                if resolved.is_clipped() { "" } else { preview_placeholder(false, false) }, true, scale);
                            result = Some(resolved);
                        });
                        textures.with_frame(&mut out, |frame, output| {
                            let image = frame.image(handle.id()).expect("the backing mip is resident");
                            assert_eq!(image.size, mip);
                            assert_eq!(image.pixels[0], Color32::GREEN);
                            assert_eq!(image.pixels.last(), Some(&Color32::BLUE));
                            assert_eq!(mip[0] * dims[1], dims[0] * mip[1]);
                            if intersects_art {
                                assert!(matches!(result, Some(PreviewResolve::Ready((found, target)))
                                    if found.id == handle.id() && target.intersect(visible).is_positive()));
                            } else {
                                assert!(matches!(result, Some(PreviewResolve::Clipped)));
                            }
                            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                                if rect.rect == bounds && shape.clip_rect == visible)));
                            assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(_))));
                            assert_eq!(ctx.tessellate(output.shapes.clone(), output.pixels_per_point).iter()
                                .any(|p| p.clip_rect == visible && matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                                    if m.texture_id == handle.id()
                                        && m.vertices.iter().any(|v| v.uv == Pos2::ZERO)
                                        && m.vertices.iter().any(|v| v.uv == pos2(1.0, 1.0)))), intersects_art);
                        });
                    }
                    let retired = handle.id();
                    drop(handle);
                    let mut out = ctx.run_ui(Default::default(), |_| {});
                    textures.finish(&mut out);
                    assert!(textures.image(retired).is_none(), "free is applied after the last paint");
                }
            });
        }
    }

    #[test]
    fn m34j_artwork_picker_and_receipt_use_distinct_preview_labels() {
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let import = ChangeOperation::Import;
                for loading in [false, true] {
                    assert_eq!(artwork_preview_placeholder(None, true, loading, false), "");
                }
                assert_eq!(artwork_preview_placeholder(None, false, false, false), t!("Preview unavailable"));
                assert_eq!(artwork_preview_placeholder(None, false, true, false), t!("Loading…"));
                let pending = Some((import, ChangeStatus::Pending));
                assert_eq!(artwork_preview_placeholder(pending, false, false, false), t!("Saving…"));
                assert_eq!(artwork_preview_placeholder(pending, true, true, false), t!("Saving…"));
                assert_eq!(artwork_preview_placeholder(pending, false, false, true), "");
                let failed = Some((import, ChangeStatus::Failed(ChangeError::Source)));
                assert_eq!(artwork_preview_placeholder(failed, false, false, false), t!("Preview unavailable"));
                assert_eq!(receipt_label(failed, false, false), Some(t!("Could not read the selected image")));
                assert_eq!(receipt_label(None, false, false), None);
                assert_eq!(receipt_label(Some((import, ChangeStatus::Applied)), true, false), None);
            });
        }
    }

    #[test]
    fn w53_properties_art_chooser_blur_is_passive_and_cancel_retires_prior_feedback() {
        use crate::local_art::preview_test_art::Registration;
        const KINDS: [&str; 3] = ["capsule", "hero", "logo"];
        let png = |w, h, color: [u8; 4]| {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(w, h, image::Rgba(color)))
                .write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            bytes.into_inner()
        };
        for (case, lang, scale) in [
            (0, i18n::Lang::SimplifiedChinese, 1.0_f32),
            (1, i18n::Lang::Russian, 1.5_f32),
            (2, i18n::Lang::English, 1.5_f32),
        ] {
            crate::builtin::with_language(lang, || {
                let app = 4_210_201_124 + case;
                let mut sources = KINDS.map(|kind| {
                    let [w, h] = if kind == "hero" { [256, 16] } else { [64, 48] };
                    Some(Registration::new(app, kind, "png", png(w, h, [26, 160, 38, 255]), [w, h]))
                });
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                crate::local_art::install(&ctx);
                crate::sized_images::SizedLoader::install(&ctx);
                crate::image_cache::install_bounded_texture_loader(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                bp.active = true;
                bp.open(Page::GameManage(app), 1.0);
                bp.manage.property_tab = GamePropertiesTab::Customization;
                let scope = binding(&bp, Some(7), 3).expect("fixture Properties scope");
                let hero_row = Id::unique(("bp-game-change-art", app, "hero"));
                let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
                let cell = picker_cell(&ctx);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1450.0, 1250.0));
                let allow_fresh_pick = std::cell::Cell::new(false);
                let start = |picker: &mut ArtworkPicker, ctx: &egui::Context, scope: Binding,
                    kind: &'static str, previous: Option<String>| -> Result<(), ChangeError> {
                    assert!(allow_fresh_pick.replace(false) && kind == "hero",
                        "old input must never open a native chooser");
                    picker.start_buffered_test_pick(ctx, &rt, scope, kind, previous, Err(ChangeError::Source));
                    Ok(())
                };
                let mut render = |bp: &mut BigPicture, focused, cover, press, clip| {
                    let mut out = ctx.run_ui(egui::RawInput {
                        focused, screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, press);
                        draw_bound(bp, ui, DrawAuthority {
                            owner: 7, launch_epoch: 3, allowed: true, start_picker: &start,
                            reset_art: |_, _, _| panic!("test must never write artwork"),
                        }, app, Some(7), cover, 22.0, 25.0, 1060.0, clip, scale,
                            true, 6.0, 44.0 * scale, 48.0 * scale, false, false);
                    });
                    textures.with_frame(&mut out, |frame, output| {
                        let mut ids = std::collections::HashSet::new();
                        for shape in &output.shapes {
                            let egui::Shape::Mesh(mesh) = &shape.shape else { continue };
                            if let Some(image) = frame.image(mesh.texture_id)
                                && image.pixels.first() == Some(&Color32::from_rgb(26, 160, 38))
                            {
                                ids.insert(mesh.texture_id);
                            }
                        }
                        let mesh_ids: std::collections::HashSet<_> =
                            ctx.tessellate(output.shapes.clone(), output.pixels_per_point)
                                .into_iter().filter_map(|p| match p.primitive {
                                    egui::epaint::Primitive::Mesh(m) => Some(m.texture_id),
                                    _ => None,
                                }).collect();
                        assert!(ids.is_subset(&mesh_ids));
                        let waiting = output.shapes.iter().any(|shape| matches!(&shape.shape,
                            egui::Shape::Text(text) if text.galley.text() == t!("Waiting for file selection")));
                        assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape,
                            egui::Shape::Text(text) if text.galley.text() == t!("Saving…")
                                || text.galley.text() == t!("Artwork saved"))),
                            "selection, clipping, and rejected replies are not saves");
                        (ids, waiting)
                    })
                };
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                let warm = loop {
                    let (ids, _) = render(&mut bp, true, false, false, screen);
                    if ids.len() == 3 { break ids; }
                    assert!(std::time::Instant::now() < deadline, "three registered previews did not paint");
                    std::thread::sleep(std::time::Duration::from_millis(8));
                };
                let mut feedback = ChangeFeedback::begin(&ctx, Some(scope)).unwrap();
                feedback.record("hero", ChangeOperation::Import, Err(ChangeError::Storage));
                feedback.record("capsule", ChangeOperation::Reset, Err(ChangeError::Incomplete));
                feedback.save(&ctx);
                let start_buffered = |previous: &Registration, kind, reply| {
                    cell.lock().unwrap().start_buffered_test_pick(
                        &ctx, &rt, scope, kind, Some(previous.uri.clone()), reply,
                    );
                };
                start_buffered(sources[1].as_ref().unwrap(), "hero", Ok(None));
                let (blur, waiting) = render(&mut bp, false, false, true, screen);
                assert_eq!(blur, warm);
                assert!(waiting, "a buffered cancel cannot be read while blurred");
                assert_eq!(cell.lock().unwrap().kind(), Some("hero"));
                let change_retired = render(&mut bp, true, false, true, screen);
                assert_eq!(change_retired, (warm.clone(), false));
                assert_eq!(bp.focus.current, Some(hero_row));
                assert_eq!(bp.preferred, Some(hero_row));
                assert_eq!(cell.lock().unwrap().kind(), None);
                let feedback = ChangeFeedback::begin(&ctx, Some(scope)).unwrap();
                assert_eq!(feedback.status("hero"), None);
                assert_eq!(feedback.status("capsule"),
                    Some((ChangeOperation::Reset, ChangeStatus::Failed(ChangeError::Incomplete))));
                for (kind, source) in KINDS.into_iter().zip(&sources) {
                    assert!(preview_registration_matches(app, kind, source.as_ref().map(|s| s.uri.as_str())));
                }

                start_buffered(sources[1].as_ref().unwrap(), "hero", Err(ChangeError::Source));
                assert_eq!(render(&mut bp, false, false, false, screen), (warm.clone(), true));
                assert_eq!(ChangeFeedback::begin(&ctx, Some(scope)).unwrap().status("hero"), None);
                bp.focus.current = None;
                bp.preferred = None;
                assert_eq!(render(&mut bp, true, false, true, screen), (warm.clone(), false));
                assert_eq!(bp.focus.current, Some(hero_row));
                assert_eq!(bp.preferred, Some(hero_row));
                assert_eq!(cell.lock().unwrap().kind(), None, "old confirm cannot reopen the failed chooser");
                assert_eq!(ChangeFeedback::begin(&ctx, Some(scope)).unwrap().status("hero"),
                    Some((ChangeOperation::Import, ChangeStatus::Failed(ChangeError::Source))));

                // Only the bottom of the wide hero's container is visible in
                // this pass, not the centered brush. The logo really paints.
                let painted_key = PaintedPreviews::key(&ctx);
                let [hero, logo] = ctx.data(|data| {
                    let painted = data.get_temp::<PaintedPreviews>(painted_key).unwrap();
                    [1, 2].map(|i| painted.rows[i].as_ref().unwrap().texture.id)
                });
                let hero_top = 25.0 + 3.0 * (48.0 * scale + 6.0) + 90.0 * scale + 6.0;
                let clipped_hero = Rect::from_min_max(pos2(0.0, hero_top + 75.0 * scale), screen.max);
                let (clipped_ids, _) = render(&mut bp, true, false, false, clipped_hero);
                assert!(!clipped_ids.contains(&hero) && clipped_ids.contains(&logo));
                start_buffered(sources[2].as_ref().unwrap(), "logo", Ok(None));
                let (expanded_blur, waiting) = render(&mut bp, false, false, false, screen);
                assert!(waiting && expanded_blur.contains(&logo));
                assert!(!expanded_blur.contains(&hero), "clipped-but-loaded hero never painted");
                assert_eq!(render(&mut bp, true, false, false, screen), (warm.clone(), false));

                start_buffered(sources[1].as_ref().unwrap(), "hero", Ok(None));
                let old = sources[2].take().unwrap();
                let retired = old.uri.clone();
                drop(old);
                sources[2] = Some(Registration::new(app, "logo", "png", png(64, 48, [26, 160, 38, 255]), [64, 48]));
                assert_ne!(sources[2].as_ref().unwrap().uri, retired);
                let (blur, waiting) = render(&mut bp, false, false, false, screen);
                assert!(waiting && blur.len() == 2 && blur.is_subset(&warm));
                assert_eq!(render(&mut bp, false, true, false, screen), (Default::default(), false));
                assert_eq!(cell.lock().unwrap().kind(), None, "covered chooser must retire without consuming");
                assert_eq!(ChangeFeedback::begin(&ctx, Some(scope)).unwrap().status("hero"),
                    Some((ChangeOperation::Import, ChangeStatus::Failed(ChangeError::Source))));

                // Replay a fresh Change press on an in-memory invalid image.
                // The first foreground pass used to claim Saving immediately
                // after opening the chooser, before it had selected anything.
                drop(sources[1].take());
                let invalid = Registration::new(app, "hero", "png", vec![0x00], [256, 16]);
                sources[1] = Some(invalid);
                bp.focus.current = Some(hero_row);
                for _ in 0..3 {
                    let (ids, waiting) = render(&mut bp, true, false, false, screen);
                    assert!(!ids.contains(&hero) && !waiting);
                }
                allow_fresh_pick.set(true);
                render(&mut bp, true, false, true, screen);
                assert!(!allow_fresh_pick.get(), "press must open exactly the buffered picker");
                assert_eq!(cell.lock().unwrap().kind(), Some("hero"));
                let (no_hero, waiting) = render(&mut bp, false, false, false, screen);
                assert!(waiting && !no_hero.contains(&hero));
                assert!(!render(&mut bp, true, false, false, screen).1);
                assert_eq!(ChangeFeedback::begin(&ctx, Some(scope)).unwrap().status("hero"),
                    Some((ChangeOperation::Import, ChangeStatus::Failed(ChangeError::Source))));

                start_buffered(sources[1].as_ref().unwrap(), "hero", Ok(None));
                bp.open(Page::GameManage(app + 20), 2.0);
                bp.manage.property_tab = GamePropertiesTab::Customization;
                assert_eq!(render(&mut bp, true, false, false, screen), (Default::default(), false));
                assert_eq!(cell.lock().unwrap().kind(), None, "another game cannot receive old Cancel");
                assert_ne!(bp.focus.current, Some(hero_row));
            });
        }
    }

    #[test]
    fn w53_m42i_artwork_reopen_rejects_old_error_and_cancel_keeps_current_source() {
        use crate::local_art::preview_test_art::Registration;
        use egui::load::{
            LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll,
        };
        use std::collections::{HashMap, HashSet};
        use std::sync::{Arc, RwLock};

        // Deterministic completion/error injection at egui's texture boundary.
        // The real Properties draw, picker, registration and focus paths stay in use.
        #[derive(Default)]
        struct ArtLoader(RwLock<HashMap<String, LoadState>>);
        #[derive(Clone, Copy)]
        enum LoadState {
            Ready(SizedTexture),
            Pending,
            Broken,
            Missing,
        }
        impl TextureLoader for ArtLoader {
            fn id(&self) -> &str {
                "w53-m42i-in-memory-art"
            }
            fn load(
                &self,
                _: &egui::Context,
                uri: &str,
                _: egui::TextureOptions,
                _: SizeHint,
            ) -> TextureLoadResult {
                let uri = w::parse_sized(uri).map_or(uri, |(base, ..)| base);
                match self.0.read().unwrap().get(uri).copied() {
                    Some(LoadState::Ready(texture)) => Ok(TexturePoll::Ready { texture }),
                    Some(LoadState::Pending) => Ok(TexturePoll::Pending { size: None }),
                    Some(LoadState::Broken) => {
                        Err(LoadError::Loading("synthetic decode error".into()))
                    }
                    Some(LoadState::Missing) => Err(LoadError::Loading("Artwork not in local cache".into())),
                    None => Err(LoadError::NotSupported),
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }

        crate::builtin::with_language(i18n::Lang::English, || {
            let [a, b] = [4_210_201_430, 4_210_201_431];
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let loader = Arc::new(ArtLoader::default());
            ctx.add_texture_loader(loader.clone());
            let register = |app: AppId, kind: &'static str, name: &str, color: Option<Color32>| {
                let art = Registration::new(app, kind, "png", vec![0], [8, 4]);
                let handle = color.map(|color| {
                    ctx.load_texture(
                        name,
                        egui::ColorImage::filled([8, 4], color),
                        egui::TextureOptions::LINEAR,
                    )
                });
                let texture = handle.as_ref().map_or(LoadState::Broken, |h| {
                    LoadState::Ready(SizedTexture::new(h.id(), vec2(8.0, 4.0)))
                });
                loader.0.write().unwrap().insert(art.uri.clone(), texture);
                (art, handle)
            };
            let (a_cover, a_cover_tex) = register(a, "capsule", "old cover", Some(Color32::RED));
            let _a_hero = register(a, "hero", "invalid old hero", None);
            let _a_logo = register(a, "logo", "invalid old logo", None);
            let (_b_cover, b_cover_tex) = register(b, "capsule", "new cover", Some(Color32::GREEN));
            let (b_hero, b_hero_tex) = register(b, "hero", "new hero", Some(Color32::BLUE));
            let replacement_hero_tex = ctx.load_texture(
                "same-slot replacement",
                egui::ColorImage::filled([8, 4], Color32::YELLOW),
                egui::TextureOptions::LINEAR,
            );
            let replacement_hero = replacement_hero_tex.id();
            let _b_logo = register(b, "logo", "missing preview", None);
            let old_cover = a_cover_tex.as_ref().unwrap().id();
            let new_cover = b_cover_tex.as_ref().unwrap().id();
            let new_hero = b_hero_tex.as_ref().unwrap().id();
            let expected_b = HashSet::from([new_cover, new_hero]);

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            let picker = picker_cell(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(402.0, 1080.0));
            let mut bp = BigPicture::default();
            bp.skin
                .set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.active = true;
            let open = |bp: &mut BigPicture, app, time| {
                bp.open(Page::GameManage(app), time);
                bp.manage.property_tab = GamePropertiesTab::Customization;
                binding(bp, Some(7), 3).unwrap()
            };
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut render = |bp: &mut BigPicture, app, focused, expected: &HashSet<_>| {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        focused,
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        draw_bound(
                            bp,
                            ui,
                            DrawAuthority {
                                owner: 7,
                                launch_epoch: 3,
                                allowed: true,
                                start_picker: &|_, _, _, _, _| {
                                    panic!("no native chooser in the fixture")
                                },
                                reset_art: |_, _, _| panic!("fixture may not write artwork"),
                            },
                            app,
                            Some(7),
                            false,
                            21.0,
                            25.0,
                            360.0,
                            screen,
                            1.25,
                            true,
                            6.0,
                            55.0,
                            60.0,
                            false,
                            false,
                        );
                    },
                );
                textures.with_frame(&mut out, |frame, output| {
                    let color_for = |id| {
                        if id == old_cover {
                            Color32::RED
                        } else if id == new_cover {
                            Color32::GREEN
                        } else if id == new_hero {
                            Color32::BLUE
                        } else {
                            Color32::YELLOW
                        }
                    };
                    let mut painted = HashSet::new();
                    let mut buttons = 0;
                    for clipped in &output.shapes {
                        match &clipped.shape {
                            egui::Shape::Mesh(mesh)
                                if [old_cover, new_cover, new_hero, replacement_hero].contains(&mesh.texture_id) =>
                            {
                                let img = frame.image(mesh.texture_id).unwrap();
                                assert_eq!(img.pixels.first(), Some(&color_for(mesh.texture_id)));
                                painted.insert(mesh.texture_id);
                            }
                            egui::Shape::Text(text) if text.galley.text() == t!("Change") => {
                                let label_rect = Rect::from_min_size(text.pos, text.galley.size());
                                assert!(clipped.clip_rect.expand(0.01).contains_rect(label_rect));
                                buttons += 1;
                            }
                            _ => {}
                        }
                    }
                    assert_eq!(&painted, expected, "only the current visit's art may paint");
                    assert_eq!(
                        buttons, 3,
                        "each Change control, including the row without an image, fits"
                    );
                    let mesh_ids: HashSet<_> = ctx
                        .tessellate(output.shapes.clone(), output.pixels_per_point)
                        .into_iter()
                        .filter_map(|p| match p.primitive {
                            egui::epaint::Primitive::Mesh(m)
                                if [old_cover, new_cover, new_hero, replacement_hero].contains(&m.texture_id) =>
                            {
                                assert!(m.vertices.iter().any(|v| v.uv == Pos2::ZERO));
                                assert!(m.vertices.iter().any(|v| v.uv == pos2(1.0, 1.0)));
                                Some(m.texture_id)
                            }
                            _ => None,
                        })
                        .collect();
                    assert_eq!(&mesh_ids, expected);
                });
            };

            let a_scope = open(&mut bp, a, 1.0);
            let expected_a = HashSet::from([old_cover]);
            render(&mut bp, a, true, &expected_a);
            picker.lock().unwrap().start_buffered_test_pick(
                &ctx,
                &rt,
                a_scope,
                "capsule",
                Some(a_cover.uri.clone()),
                Err(ChangeError::InvalidImage),
            );
            render(&mut bp, a, false, &expected_a);
            assert_eq!(picker.lock().unwrap().kind(), Some("capsule"));
            assert_eq!(
                ChangeFeedback::begin(&ctx, Some(a_scope))
                    .unwrap()
                    .status("capsule"),
                None
            );

            let b_scope = open(&mut bp, b, 2.0);
            let ready_hero = loader
                .0
                .write()
                .unwrap()
                .insert(b_hero.uri.clone(), LoadState::Pending)
                .unwrap();
            render(&mut bp, b, true, &HashSet::from([new_cover]));
            assert_eq!(picker.lock().unwrap().kind(), None);
            assert_eq!(
                ChangeFeedback::begin(&ctx, Some(b_scope))
                    .unwrap()
                    .status("capsule"),
                None
            );
            loader
                .0
                .write()
                .unwrap()
                .insert(b_hero.uri.clone(), ready_hero);
            render(&mut bp, b, true, &expected_b);

            picker.lock().unwrap().start_buffered_test_pick(
                &ctx,
                &rt,
                b_scope,
                "hero",
                Some(b_hero.uri.clone()),
                Err(ChangeError::InvalidImage),
            );
            render(&mut bp, b, false, &expected_b);
            open(&mut bp, a, 3.0);
            let reopened = open(&mut bp, b, 4.0); // Same app/source, different visit; no intervening draw.
            assert_ne!(b_scope, reopened);
            render(&mut bp, b, true, &expected_b);
            assert_eq!(picker.lock().unwrap().kind(), None);
            assert_eq!(
                ChangeFeedback::begin(&ctx, Some(reopened))
                    .unwrap()
                    .status("hero"),
                None
            );

            let mut feedback = ChangeFeedback::begin(&ctx, Some(reopened)).unwrap();
            feedback.record(
                "hero",
                ChangeOperation::Import,
                Err(ChangeError::InvalidImage),
            );
            feedback.save(&ctx);
            picker.lock().unwrap().start_buffered_test_pick(
                &ctx,
                &rt,
                reopened,
                "hero",
                Some(b_hero.uri.clone()),
                Ok(None),
            );
            render(&mut bp, b, false, &expected_b);
            assert_eq!(picker.lock().unwrap().kind(), Some("hero"));
            render(&mut bp, b, true, &expected_b);
            assert_eq!(picker.lock().unwrap().kind(), None);
            assert_eq!(
                bp.focus.current,
                Some(Id::unique(("bp-game-change-art", b, "hero")))
            );
            assert_eq!(
                ChangeFeedback::begin(&ctx, Some(reopened))
                    .unwrap()
                    .status("hero"),
                None
            );
            assert!(preview_registration_matches(
                b,
                "hero",
                Some(b_hero.uri.as_str())
            ));

            // Replacement in the same app, slot, and Properties visit. The
            // old delayed completion stays available at the texture boundary.
            // It cannot stand in for the new source while it loads or fails.
            loader.0.write().unwrap().insert(b_hero.uri.clone(), LoadState::Pending);
            render(&mut bp, b, true, &HashSet::from([new_cover]));
            let old_uri = b_hero.uri.clone();
            drop(b_hero);
            let (replacement, _) = register(b, "hero", "same-slot pending", None);
            assert_ne!(replacement.uri, old_uri);
            assert_eq!(binding(&bp, Some(7), 3), Some(reopened));
            {
                let mut load = loader.0.write().unwrap();
                load.insert(replacement.uri.clone(), LoadState::Pending);
                load.insert(old_uri, ready_hero);
            }
            render(&mut bp, b, true, &HashSet::from([new_cover]));
            picker.lock().unwrap().start_buffered_test_pick(
                &ctx, &rt, reopened, "hero", Some(replacement.uri.clone()), Ok(None),
            );
            render(&mut bp, b, false, &HashSet::from([new_cover]));
            loader.0.write().unwrap().insert(replacement.uri.clone(), LoadState::Missing);
            render(&mut bp, b, true, &HashSet::from([new_cover]));
            assert_eq!(bp.focus.current, Some(Id::unique(("bp-game-change-art", b, "hero"))));
            assert_eq!(ChangeFeedback::begin(&ctx, Some(reopened)).unwrap().status("hero"), None);
            assert!(preview_registration_matches(b, "hero", Some(&replacement.uri)));
            loader.0.write().unwrap().insert(
                replacement.uri.clone(),
                LoadState::Ready(SizedTexture::new(replacement_hero, vec2(8.0, 4.0))),
            );
            render(&mut bp, b, true, &HashSet::from([new_cover, replacement_hero]));

            drop(render);
            drop([a_cover_tex, b_cover_tex, b_hero_tex, Some(replacement_hero_tex)]);
            let mut out = ctx.run_ui(Default::default(), |_| {});
            textures.finish(&mut out);
            for id in [old_cover, new_cover, new_hero, replacement_hero] {
                assert!(
                    textures.image(id).is_none(),
                    "synthetic texture must retire after the last paint"
                );
            }
        });
    }

    #[test]
    fn w53_m43r_late_default_texture_cannot_confirm_replaced_art_in_same_frame() {
        use crate::local_art::preview_test_art::{PendingProbe, Registration};
        use egui::load::{
            LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll,
        };
        use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};

        struct Swap {
            app: AppId,
            default_uri: String,
            old: SizedTexture,
            new: SizedTexture,
            armed: AtomicBool,
            slot: Mutex<(Option<PendingProbe>, Option<Registration>)>,
        }
        impl TextureLoader for Swap {
            fn id(&self) -> &str { "w53-m43r-synthetic-art" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint)
                -> TextureLoadResult
            {
                let uri = w::parse_sized(uri).map_or(uri, |(base, ..)| base);
                let mut slot = self.slot.lock().unwrap();
                if uri == self.default_uri {
                    if self.armed.swap(false, Ordering::Relaxed) {
                        drop(slot.0.take());
                        slot.1 = Some(Registration::new(self.app, "capsule", "png", vec![0], [8, 32]));
                    }
                    return Ok(TexturePoll::Ready { texture: self.old });
                }
                if slot.1.as_ref().is_some_and(|art| art.uri == uri) {
                    return Ok(TexturePoll::Ready { texture: self.new });
                }
                Err(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        crate::builtin::with_language(i18n::Lang::English, || {
            let app = 4_210_201_751;
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let old = ctx.load_texture("synthetic wide default",
                egui::ColorImage::filled([32, 8], Color32::RED), egui::TextureOptions::LINEAR);
            let new = ctx.load_texture("synthetic tall replacement",
                egui::ColorImage::filled([8, 32], Color32::GREEN), egui::TextureOptions::LINEAR);
            let old_id = old.id();
            let new_id = new.id();
            let capsule = PendingProbe::new(app, "capsule");
            capsule.publish_empty();
            let _hero = PendingProbe::new(app, "hero");
            let _logo = PendingProbe::new(app, "logo");
            let loader = Arc::new(Swap {
                app, default_uri: model::art::capsule(app),
                old: SizedTexture::new(old_id, vec2(32.0, 8.0)),
                new: SizedTexture::new(new_id, vec2(8.0, 32.0)),
                armed: AtomicBool::new(false),
                slot: Mutex::new((Some(capsule), None)),
            });
            ctx.add_texture_loader(loader.clone());
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 1000.0));
            let mut bp = BigPicture::default();
            bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.active = true;
            bp.open(Page::GameManage(app), 1.0);
            bp.manage.property_tab = GamePropertiesTab::Customization;
            let start = |_: &mut ArtworkPicker, _: &egui::Context, _: Binding, _: &'static str,
                _: Option<String>| -> Result<(), ChangeError> { panic!("replay opened chooser") };
            for (phase, expected, default_label) in [
                (0, Some((old_id, Color32::RED, 4.0)), true),
                (1, None, false),
                (2, Some((new_id, Color32::GREEN, 0.25)), false),
            ] {
                loader.armed.store(phase == 1, Ordering::Relaxed);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    bp.focus.begin(ui, None, false);
                    draw_bound(&mut bp, ui, DrawAuthority {
                        owner: 7, launch_epoch: 3, allowed: true, start_picker: &start,
                        reset_art: |_, _, _| panic!("replay reset art"),
                    }, app, Some(7), false, 20.0, 25.0, 420.0, screen, 1.25, true,
                        6.0, 55.0, 60.0, false, false);
                });
                textures.with_frame(&mut out, |frame, output| {
                    let caption = |label: &str| output.shapes.iter().any(|shape|
                        matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label));
                    assert_eq!(caption(t!("Default")), default_label, "phase {phase}");
                    assert!(caption(t!("Change")), "action row remains visible");
                    let submitted: Vec<_> = output.shapes.iter().filter_map(|shape|
                        match &shape.shape {
                            egui::Shape::Mesh(mesh) if [old_id, new_id].contains(&mesh.texture_id)
                                => Some(mesh.texture_id),
                            _ => None,
                        }).collect();
                    assert_eq!(submitted, expected.map(|(id, _, _)| id).into_iter().collect::<Vec<_>>());
                    let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                    let actual: Vec<_> = meshes.iter().filter_map(|shape| match &shape.primitive {
                        egui::epaint::Primitive::Mesh(mesh) if [old_id, new_id].contains(&mesh.texture_id)
                            => Some((shape.clip_rect, mesh)),
                        _ => None,
                    }).collect();
                    assert_eq!(actual.len(), usize::from(expected.is_some()));
                    if let Some((id, color, ratio)) = expected {
                        let (clip, mesh) = actual[0];
                        assert_eq!(mesh.texture_id, id);
                        assert_eq!(frame.image(id).unwrap().pixels.first(), Some(&color));
                        let bounds = mesh.calc_bounds();
                        assert!(clip.expand(0.001).contains_rect(bounds));
                        assert!((bounds.width() / bounds.height() - ratio).abs() < 0.001);
                        assert!(mesh.vertices.iter().any(|v| v.uv == Pos2::ZERO));
                        assert!(mesh.vertices.iter().any(|v| v.uv == pos2(1.0, 1.0)));
                    }
                });
            }
            assert!(loader.slot.lock().unwrap().1.is_some(), "decode crossed a source publication");
            drop((old, new));
            let mut out = ctx.run_ui(Default::default(), |_| {});
            textures.finish(&mut out);
            assert!(textures.image(old_id).is_none());
            assert!(textures.image(new_id).is_none());
        });
    }


    #[test]
    fn m53a_replacement_while_old_default_decodes_retires_row_without_reset_focus_drift() {
        let app = 410;
        let scope = (11, 2, app, 4, 5);
        let default = PreviewVersion { binding:Some(scope), app, kind:"hero", active:true,
            custom:None, probing:false, receipt:None };
        let replacement = || PreviewVersion { binding:Some(scope), app, kind:"hero", active:true,
            custom:Some("synthetic:replacement".into()), probing:false, receipt:None };
        let change_id=Id::unique(("bp-game-change-art",app,"hero"));
        let reset_id=Id::unique(("bp-game-reset-art",app,"hero"));
        let ctx=egui::Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut textures=crate::test_textures::FrameTextures::default();
        let old=ctx.load_texture("synthetic default",egui::ColorImage::filled([16,4],Color32::RED),
            egui::TextureOptions::LINEAR);
        let fresh=ctx.load_texture("synthetic replacement",egui::ColorImage::filled([16,4],Color32::GREEN),
            egui::TextureOptions::LINEAR);
        let bounds=Rect::from_min_size(pos2(20.,25.),vec2(240.,90.));
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(760.,540.));
        let change=Rect::from_min_size(pos2(20.,140.),vec2(480.,60.));
        let reset=change.translate(vec2(0.,70.));
        let mut bp=BigPicture::default();
        bp.active=true;
        for state in [0,1,2,3] {
            // Reset had belonged to a valid custom source on the prior
            // frame. Default briefly resolves while a new source publishes.
            bp.focus.current=Some(reset_id);
            bp.preferred=Some(Id::unique(("bp-game-change-art",app,"capsule")));
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()}, |ui| {
                bp.focus.begin(ui,None,true);
                let candidate=match state {
                    0=>resolve_contained_texture(egui::load::SizedTexture::new(old.id(),vec2(16.,4.)),bounds,bounds),
                    1=>PreviewResolve::Loading,
                    2=>PreviewResolve::Clipped,
                    _=>PreviewResolve::Unavailable,
                };
                let (checked,refresh)=recheck_before_art_actions(candidate,&default,default.source().as_deref(),
                    true,replacement,|_|true);
                assert_eq!((checked,refresh),(PreviewResolve::Loading,true));
                let waiting=artwork_row_waiting(false,false,refresh);
                let held_preference=keep_art_row_focus_on_refresh(&mut bp,refresh,change_id,reset_id);
                let moved=handoff_focus_after_reset(&mut bp,None,"hero",true,waiting,false,change_id,reset_id);
                assert_eq!(bp.focus.current,Some(reset_id),"old default must not steal Reset focus");
                assert!(!moved);
                assert!(waiting);
                assert!(held_preference);
                assert_eq!(bp.preferred,Some(reset_id));
                assert!(!draw_art_action_row(ui,&mut bp.focus,change_id,change_id,change,screen,None,true,
                    waiting,true,1.0,t!("Custom background"),None,t!("Change"),icons::IMAGE,t!("Change")));
                assert!(!draw_art_action_row(ui,&mut bp.focus,reset_id,change_id,reset,screen,None,true,
                    waiting,true,1.0,t!("Reset to defaults"),None,t!("Reset"),icons::RESTORE,t!("Custom background")));
                assert_eq!(bp.focus.current,Some(reset_id));
                assert!(bp.focus.focused().is_some(), "retain only the old logical row, without activation");
                assert!(!bp.focus.take_press(), "retired confirm must not move to another slot");
                bp.focus.end(&[change_id],change_id);
            });
            textures.finish(&mut out);
            assert_eq!(bp.focus.current,Some(reset_id));
            assert_eq!(bp.preferred,Some(reset_id));
        }
        // Same-source settled replacement paints its actual texture, never
        // substitutes the old default; a settled true reset hands off once.
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()}, |ui| {
            bp.focus.begin(ui,None,false);
            let version=replacement();
            let candidate=resolve_contained_texture(egui::load::SizedTexture::new(fresh.id(),vec2(16.,4.)),bounds,bounds);
            let (checked,refresh)=recheck_before_art_actions(candidate,&version,version.source().as_deref(),
                true,replacement,|_|true);
            assert!(!refresh);
            assert_eq!(checked.image().unwrap().0.id,fresh.id());
            draw_preview(ui,bounds,bounds,checked.image(),"",true,1.0);
            assert!(!handoff_focus_after_reset(&mut bp,None,"hero",true,false,true,change_id,reset_id));
            assert_eq!(bp.focus.current,Some(reset_id));
            // Passive/covered paint may never initiate another read.
            assert_eq!(recheck_before_art_actions(PreviewResolve::Unavailable,&version,None,false,
                ||panic!("passive read"), |_|panic!("passive registry check")),(PreviewResolve::Unavailable,false));
        });
        textures.with_frame(&mut out,|frame,output| {
            assert_eq!(frame.image(fresh.id()).unwrap().pixels[0],Color32::GREEN);
            assert!(ctx.tessellate(output.shapes.clone(),output.pixels_per_point).iter().any(|p|
                matches!(&p.primitive,egui::epaint::Primitive::Mesh(m) if m.texture_id==fresh.id())));
            assert!(!ctx.tessellate(output.shapes.clone(),output.pixels_per_point).iter().any(|p|
                matches!(&p.primitive,egui::epaint::Primitive::Mesh(m) if m.texture_id==old.id())));
        });
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()}, |ui| {
            bp.focus.begin(ui,None,true);
            assert!(handoff_focus_after_reset(&mut bp,None,"hero",true,false,false,change_id,reset_id));
            assert_eq!(bp.focus.current,Some(change_id));
            assert_eq!(bp.preferred,Some(change_id));
            assert!(!bp.focus.take_press());
            assert!(!handoff_focus_after_reset(&mut bp,None,"hero",true,false,false,change_id,reset_id));
        });
        textures.finish(&mut out);
        drop((old,fresh));
        let mut out=ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut out);
    }

    #[test]
    fn m53a_pending_decoder_publication_blocks_old_slot_actions_before_paint() {
        use egui::load::{LoadError, SizeHint, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        struct PendingPublication { old_uri:String, published:AtomicBool }
        impl TextureLoader for PendingPublication {
            fn id(&self)->&str{"m53a-injected-pending-publication"}
            fn load(&self,_:&egui::Context,uri:&str,_:egui::TextureOptions,_:SizeHint)->TextureLoadResult {
                let source=w::parse_sized(uri).map_or(uri,|(base,..)|base);
                if source==self.old_uri {
                    self.published.store(true,Ordering::Release);
                    Ok(TexturePoll::Pending{size:None})
                } else {Err(LoadError::NotSupported)}
            }
            fn forget(&self,_:&str){}
            fn forget_all(&self){}
            fn byte_size(&self)->usize{0}
        }
        let scope=(11,2,410,4,5);
        let original=PreviewVersion{binding:Some(scope),app:410,kind:"hero",active:true,
            custom:None,probing:false,receipt:None};
        let source=original.source().unwrap().into_owned();
        let loader=Arc::new(PendingPublication{old_uri:source.clone(),published:AtomicBool::new(false)});
        let ctx=egui::Context::default();
        ctx.add_texture_loader(loader.clone());
        let bounds=Rect::from_min_size(pos2(12.,18.),vec2(220.,80.));
        let mut out=ctx.run_ui(Default::default(),|ui|{
            let decoded=resolve_preview(ui,bounds,bounds,Some(&source));
            assert_eq!(decoded,PreviewResolve::Loading);
            assert!(loader.published.load(Ordering::Acquire));
            let (result,retired)=recheck_before_art_actions(decoded,&original,Some(&source),true,||{
                assert!(loader.published.load(Ordering::Acquire));
                PreviewVersion{binding:Some(scope),app:410,kind:"hero",active:true,
                    custom:Some("synthetic:late-hero".into()),probing:false,receipt:None}
            }, |_| true);
            assert_eq!((result,retired),(PreviewResolve::Loading,true));
            assert!(artwork_row_waiting(false,false,retired));
            // Same source but independently completed receipt also retires
            // the pre-completion action/label witness until the next paint.
            let pending=PreviewVersion{receipt:Some((ChangeOperation::Reset,ChangeStatus::Pending)),
                binding:Some(scope),app:410,kind:"hero",active:true,custom:None,probing:false};
            let applied=PreviewVersion{receipt:Some((ChangeOperation::Reset,ChangeStatus::Applied)),
                binding:Some(scope),app:410,kind:"hero",active:true,custom:None,probing:false};
            assert_eq!(recheck_preview(PreviewResolve::Unavailable,&pending,&applied,None,|_|true),
                (PreviewResolve::Loading,true));
        });
        crate::test_textures::finish_frame(&ctx,&mut out);
    }

    #[test]
    fn w53_m29yg_reset_applied_transfers_focus_to_change_same_frame_once() {
        let app: AppId = 410;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let clip = Rect::from_min_size(pos2(300.0, 80.0), vec2(920.0, 560.0));

        for odin_body in [true, false] {
            for s in [1.0_f32, 1.5_f32] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.open(Page::GameManage(app), 1.0);
                bp.manage.property_tab = GamePropertiesTab::Customization;

                let change_id = Id::unique(("bp-game-change-art", app, "capsule"));
                let reset_id = Id::unique(("bp-game-reset-art", app, "capsule"));
                let other_id = Id::unique(("bp-game-change-art", app, "hero"));
                let change_rect = Rect::from_min_size(pos2(320.0, 120.0), vec2(860.0, 56.0 * s));
                let reset_rect =
                    Rect::from_min_size(pos2(320.0, 120.0 + 64.0 * s), vec2(860.0, 56.0 * s));
                let other_rect =
                    Rect::from_min_size(pos2(320.0, 120.0 + 128.0 * s), vec2(860.0, 56.0 * s));
                let active_scope =
                    Some(Id::unique(("w53-m29yg-art-scope", app, odin_body, s.to_bits())));
                let other_scope = Some(Id::unique((
                    "w53-m29yg-other-scope",
                    app,
                    odin_body,
                    s.to_bits(),
                )));

                // Frame 1: Reset is Pending while focus is on reset_id.
                bp.focus.current = Some(reset_id);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(1.0),
                        focused: true,
                        ..Default::default()
                    },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        assert!(!handoff_focus_after_reset(
                            &mut bp, None, "capsule", true, true, true, change_id, reset_id,
                        ));
                        assert!(!draw_art_action_row(
                            ui,
                            &mut bp.focus,
                            change_id,
                            change_id,
                            change_rect,
                            clip,
                            None,
                            true,
                            true,
                            odin_body,
                            s,
                            t!("Custom cover"),
                            Some(t!("Saving…")),
                            t!("Change"),
                            icons::IMAGE,
                            t!("Change"),
                        ));
                        assert!(!draw_art_action_row(
                            ui,
                            &mut bp.focus,
                            reset_id,
                            change_id,
                            reset_rect,
                            clip,
                            None,
                            true,
                            true,
                            odin_body,
                            s,
                            t!("Reset to defaults"),
                            Some(t!("Custom cover")),
                            t!("Reset"),
                            icons::RESTORE,
                            t!("Custom cover"),
                        ));
                        assert_eq!(bp.focus.current, Some(reset_id));
                        assert!(bp.focus.focused().is_some());
                        bp.focus.end(&[change_id], change_id);
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);

                // Frame 2: Reset Applied transition frame (pending=false, reset_enabled=false).
                // Focus must transfer to change_id in the same frame without dropping focus
                // or activating change_id from a held/concurrent confirm press.
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(1.02),
                        focused: true,
                        ..Default::default()
                    },
                    |ui| {
                        bp.focus.begin(ui, None, true);
                        assert!(handoff_focus_after_reset(
                            &mut bp, None, "capsule", true, false, false, change_id, reset_id,
                        ));
                        assert_eq!(bp.focus.current, Some(change_id));
                        assert_eq!(bp.preferred, Some(change_id));
                        assert!(!draw_art_action_row(
                            ui,
                            &mut bp.focus,
                            change_id,
                            change_id,
                            change_rect,
                            clip,
                            active_scope,
                            true,
                            false,
                            odin_body,
                            s,
                            t!("Custom cover"),
                            Some(t!("Default artwork restored")),
                            t!("Change"),
                            icons::IMAGE,
                            t!("Change"),
                        ));
                        assert!(!draw_art_action_row(
                            ui,
                            &mut bp.focus,
                            reset_id,
                            change_id,
                            reset_rect,
                            clip,
                            None,
                            true,
                            false,
                            odin_body,
                            s,
                            t!("Reset to defaults"),
                            Some(t!("Custom cover")),
                            t!("Reset"),
                            icons::RESTORE,
                            t!("Custom cover"),
                        ));
                        assert!(!draw_art_action_row(
                            ui,
                            &mut bp.focus,
                            other_id,
                            other_id,
                            other_rect,
                            clip,
                            other_scope,
                            true,
                            false,
                            odin_body,
                            s,
                            t!("Custom background"),
                            None,
                            t!("Change"),
                            icons::IMAGE,
                            t!("Change"),
                        ));
                        assert_eq!(bp.focus.current, Some(change_id));
                        let (focused_rect, focused_place) = bp
                            .focus
                            .focused()
                            .expect("change_id must hold focus on the Reset Applied frame");
                        assert_eq!(focused_place, Place::Page);
                        assert!(focused_rect.expand(0.001).contains_rect(change_rect));
                        assert!(bp.focus.exists(change_id));
                        assert!(!bp.focus.exists(reset_id));
                        bp.focus.end(&[change_id], change_id);
                        assert_eq!(bp.focus.current, Some(change_id));
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);

                // Frame 3: Navigating away must not re-trigger the one-shot reset handoff.
                bp.focus.current = Some(other_id);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(1.04),
                        focused: true,
                        ..Default::default()
                    },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        assert!(!handoff_focus_after_reset(
                            &mut bp, None, "capsule", true, false, false, change_id, reset_id,
                        ));
                        assert!(!draw_art_action_row(
                            ui,
                            &mut bp.focus,
                            change_id,
                            change_id,
                            change_rect,
                            clip,
                            active_scope,
                            true,
                            false,
                            odin_body,
                            s,
                            t!("Custom cover"),
                            None,
                            t!("Change"),
                            icons::IMAGE,
                            t!("Change"),
                        ));
                        assert!(!draw_art_action_row(
                            ui,
                            &mut bp.focus,
                            reset_id,
                            change_id,
                            reset_rect,
                            clip,
                            None,
                            true,
                            false,
                            odin_body,
                            s,
                            t!("Reset to defaults"),
                            Some(t!("Custom cover")),
                            t!("Reset"),
                            icons::RESTORE,
                            t!("Custom cover"),
                        ));
                        assert!(!draw_art_action_row(
                            ui,
                            &mut bp.focus,
                            other_id,
                            other_id,
                            other_rect,
                            clip,
                            other_scope,
                            true,
                            false,
                            odin_body,
                            s,
                            t!("Custom background"),
                            None,
                            t!("Change"),
                            icons::IMAGE,
                            t!("Change"),
                        ));
                        assert_eq!(bp.focus.current, Some(other_id));
                        assert!(bp.focus.focused().is_some());
                        bp.focus.end(&[change_id], change_id);
                        assert_eq!(bp.focus.current, Some(other_id));
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
        }
    }
}
