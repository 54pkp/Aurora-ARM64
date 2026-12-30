//! Native Properties artwork previews and source-scoped button gestures.
use super::super::*;
use super::{Binding, binding};
use crate::builtin::library::{ArtworkPicker, clear_custom_art, custom_art};
use crate::local_art::{
    ChangeError, ChangeFeedback, ChangeOperation, ChangeStatus, is_registered_uri,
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
        let custom = binding.and_then(|_| custom_art(app, kind));
        Self { binding, app, kind, active, custom, receipt }
    }

    fn source(&self) -> Option<std::borrow::Cow<'_, str>> {
        use std::borrow::Cow;
        if !self.has_current_binding() || is_pending(self.receipt) {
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
    Unavailable,
}

impl PreviewResolve {
    fn into_image(self) -> Option<PreviewImage> {
        match self {
            Self::Ready(image) => Some(image),
            Self::Loading | Self::Unavailable => None,
        }
    }

    fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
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

fn resolve_preview(ui: &Ui, bounds: Rect, visible: Rect, uri: Option<&str>) -> PreviewResolve {
    if !visible.is_positive() {
        return PreviewResolve::Unavailable;
    }
    let Some(uri) = uri.filter(|uri| !uri.is_empty() && is_registered_uri(uri)) else {
        return PreviewResolve::Unavailable;
    };
    if let Some(texture) = w::load_contained_texture(ui, uri, bounds.size()) {
        return match contain(bounds, texture.size)
            .filter(|target| target.intersect(visible).is_positive())
        {
            Some(target) => PreviewResolve::Ready((texture, target)),
            None => PreviewResolve::Unavailable,
        };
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

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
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
    let binding = binding(bp, owner, f.app.state.launch_epoch).filter(|scope| {
        scope.0 == f.app.state.steam_id
            && scope.2 == app
            && bp.active
            && bp.is_steam_skin()
            && !bp.in_game()
            && !f.app.exiting
            && !f.app.demo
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
        && ui.opacity() >= 0.99
        && ui.is_enabled()
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && !bp.launch_dialog && !bp.osk_open() && !has_inline_confirm && bp.manage.launch.is_none();
    let available = route_open && !ui.ctx().will_discard() && property_view_clear(bp, ui, app, has_inline_confirm);
    let admitted = binding.filter(|_| available);
    let picker_key = Id::new(("m29g-properties-art-picker", ui.ctx().viewport_id()));
    let picker_cell = ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<std::sync::Arc<std::sync::Mutex<ArtworkPicker>>>(picker_key).clone()
    });
    let mut picker = picker_cell.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((kind, outcome)) = picker.poll(ui.ctx(), binding.filter(|_| route_open), available,
        |kind| feedback.as_ref().is_some_and(|v| !is_pending(v.status(kind))))
        && let Some(view) = feedback.as_mut()
    {
        match outcome {
            Ok(Some(receipt)) => view.record(kind, ChangeOperation::Import, Ok(receipt)),
            Err(error) => view.record(kind, ChangeOperation::Import, Err(error)),
            Ok(None) => {
                let id = Id::unique(("bp-game-change-art", app, kind));
                if let Some(row) = cancel_focus(admitted, binding.filter(|_| route_open && page_active), id) {
                    bp.focus.retire_drawer_pointer_for_repaint();
                    bp.focus.take_press();
                    bp.focus.current = Some(row);
                    bp.preferred = Some(row);
                }
            }
        }
        ui.ctx().request_repaint();
    }
    let mut layout = PreviewLayout::begin(ui.ctx(), admitted);
    let mut first = !sort_available && available;
    let row_height = if odin_body { card_detail_h } else { row_h };
    let row_step = row_height + if odin_body { card_gap } else { 0.0 };

    // A real controller-tappable preview-only orientation row, scoped to
    // the current visit, not a new artwork kind or persisted preference.
    let orientation_row=Rect::from_min_size(pos2(left,y),vec2(width,row_height));
    y += row_step;
    let orientation_id=Id::unique(("m28z-art-preview-orientation",app));
    let portrait=layout.is_some_and(|p|p.portrait);
    let orientation_scope=admitted.map(|scope|Id::unique(("m28z-art-preview-orientation",scope,portrait)));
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

    for (kind, label) in [
        ("capsule", t!("Custom cover")),
        ("hero", t!("Custom background")),
        ("logo", t!("Custom logo")),
    ] {
        let version = PreviewVersion::read(app, kind, page_active, admitted, feedback.as_ref());
        let receipt = version.receipt;
        let pending = is_pending(receipt) || picker.kind() == Some(kind);
        let custom = &version.custom;
        let envelope =
            Rect::from_min_size(pos2(left, y), vec2((width * 0.34).min(214.0 * s), 90.0 * s));
        let preview = orientation_bounds(envelope, portrait).unwrap_or(Rect::NOTHING);
        let visible = preview.intersect(clip).intersect(ui.clip_rect());
        let source = version.source();
        let resolved = resolve_preview(ui, preview, visible, source.as_deref());
        let preview_loading = resolved.is_loading();
        let preview_ready = resolved.is_ready()
            && source.as_deref().is_some_and(is_registered_uri)
            && visible.contains(preview.min)
            && visible.contains(preview.max);
        let image = resolved.into_image();
        y += if odin_body {
            90.0 * s + card_gap
        } else {
            94.0 * s
        };

        let change_id = Id::unique(("bp-game-change-art", app, kind));
        let reset_id = Id::unique(("bp-game-reset-art", app, kind));
        let scope = binding.filter(|_| available && !pending && picker.kind().is_none()).map(|binding| {
            Id::unique((
                "w52-properties-art-activation",
                binding,
                kind,
                custom.as_deref(),
            ))
        });
        let reset_enabled = known_custom(custom.as_deref());
        let applied_to_current = receipt.is_some_and(|(_, status)| status == ChangeStatus::Applied)
            && feedback
                .as_ref()
                .is_some_and(|view| view.applied_matches_preview(kind, custom.as_deref()));
        let reason = if sort_blocks_art {
            None
        } else if picker.kind() == Some(kind) {
            Some(t!("Waiting for file selection"))
        } else {
            receipt_label(receipt, applied_to_current, preview_ready)
                .or_else(|| (!available).then(|| t!("Unavailable")))
                .or_else(|| (preview_ready && custom.is_none()).then(|| t!("Default")))
        };

        if first {
            bp.preferred = Some(change_id);
            first = false;
        }
        handoff_focus_after_reset(
            bp,
            feedback.as_mut(),
            kind,
            available,
            pending,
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
            pending,
            odin_body,
            s,
            label,
            reason,
            t!("Change"),
            icons::IMAGE,
            t!("Change"),
        ) && custom_art(app, kind).as_deref() == custom.as_deref()
            && let Some(view) = feedback.as_mut()
        {
            if let Some(scope) = admitted
                && let Err(error) = picker.start(ui.ctx(), f.app._rt.handle(), scope, kind, custom.clone())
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
            pending,
            odin_body,
            s,
            t!("Reset to defaults"),
            Some(label),
            t!("Reset"),
            icons::RESTORE,
            label,
        ) && custom_art(app, kind).as_deref() == custom.as_deref()
            && let Some(view) = feedback.as_mut()
            && !is_pending(view.status(kind))
        {
            let outcome = clear_custom_art(ui.ctx(), app, kind);
            if outcome.is_err() {
                ui.ctx().request_repaint();
            }
            view.record(kind, ChangeOperation::Reset, outcome);
        }

        // Change/Reset can invalidate a candidate in this very pass. A worker
        // can also publish a new custom source while the old/default texture
        // resolves. Only submit a texture once the same app/type still selects
        // it, even when the old URI remains registered or is a default URL.
        let current_page = app != 0 && bp.page() == Page::GameManage(app);
        let current_scope = super::binding(bp, owner, f.app.state.launch_epoch)
            .filter(|scope| Some(*scope) == admitted && current_page && property_view_clear(bp, ui, app, has_inline_confirm)
                && !bp.pin_modal_open() && !bp.is_lock_screen_active());
        let latest = PreviewVersion::read(app, kind, current_page, current_scope, feedback.as_ref());
        let bound = latest.has_current_binding();
        let (image, loading) = if let Some(uri) = source.as_deref().filter(|_| image.is_some()) {
            let current = version.still_current(&latest, uri, is_registered_uri);
            if !current { ui.ctx().request_repaint(); }
            (image.filter(|_| current), !current && bound)
        } else {
            let source_changed = !version.same_source_slot(&latest);
            if source_changed { ui.ctx().request_repaint(); }
            (None, (source_changed || preview_loading) && bound)
        };
        let placeholder = if !bound {
            t!("Unavailable")
        } else {
            preview_placeholder(is_pending(latest.receipt) || picker.kind() == Some(kind), loading)
        };
        draw_preview(ui, preview, visible, image, placeholder, odin_body, s);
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
            custom:Some("synthetic:portrait".into()),receipt:None};
        assert!(selected.still_current(&selected,"synthetic:portrait",|_|true));
        assert!(!selected.still_current(&selected,"synthetic:landscape",|_|true));
        for binding in [None,Some((12,2,410,4,5)),Some((11,3,410,4,5)),Some((11,2,410,7,5)),
            Some((11,2,410,4,6)),Some((11,2,411,4,5))] {
            let latest=PreviewVersion{binding,app:410,kind:"capsule",active:true,
                custom:Some("synthetic:portrait".into()),receipt:None};
            assert!(!selected.still_current(&latest,"synthetic:portrait",|_|true));
        }
        let revoked=PreviewVersion{binding:None,app:410,kind:"capsule",active:true,custom:None,receipt:None};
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
                    receipt: None,
                }
            };
            let zero_app = PreviewVersion {
                binding: Some((11, 2, 0, 4, 5)),
                app: 0,
                kind,
                active: true,
                custom: None,
                receipt: None,
            };
            let active_b = PreviewVersion {
                binding: Some((11, 2, 511, 4, 5)),
                app: 511,
                kind,
                active: true,
                custom: None,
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
