//! Steam launcher In-Game hotkey cards and explicit scoped key-capture modal.
use super::super::host::*;
use super::Visit;
use crate::app::MenuChordView;
use crate::bigpicture::input::menu_chords::{self, Draft, DraftEdge, EditScope, Which};

const GUIDE: &str = "w50-menu-chord-guide";
const QUICK: &str = "w50-menu-chord-quick";

fn which(key: &str) -> Option<Which> {
    match key { GUIDE => Some(Which::Guide), QUICK => Some(Which::Quick), _ => None }
}
fn title(which: Which) -> &'static str {
    match which {
        Which::Guide => t!("Main Menu shortcut key(s)"),
        Which::Quick => t!("Quick Access Menu shortcut key(s)"),
    }
}
fn value(chord: Option<&menu_chords::Chord>) -> String {
    chord.map_or_else(|| t!("Not bound").into(), |key| key.label())
}
fn edit_scope(visit: Visit) -> EditScope {
    EditScope { owner: visit.owner, visit: visit.visit, opened: visit.opened, viewport: visit.viewport }
}
pub(super) fn card_value(app: &crate::app::SteamApp, key: &str) -> Option<(String,bool)> {
    let which = which(key)?;
    let scope = (!app.demo && !app.exiting).then(|| crate::app::ScreenshotUiScope::current(&app.state)).flatten();
    let view = app.prefs.menu_chord_view(scope);
    let label = value(view.pair.get(which));
    let text = if view.pending { format!("{} · {}", label, t!("Pending")) }
        else if view.failed { format!("{} · {}",label,t!("Failed")) } else { label };
    Some((text, scope.is_some() && !view.pending))
}

/// Official card CSS: 64 high, 12 inset, button 160x40 / right aligned.
/// On a narrower high-scale view retain both full positive hit and label.
pub(super) fn card_geometry(card: Rect, scale: f32) -> Option<(Rect,Rect)> {
    if !card.is_positive() || !scale.is_finite() || scale <= 0.0 { return None; }
    let pad = (12.0 * scale).min(card.width() * 0.12);
    let width = (160.0 * scale).min(card.width() * 0.42).max(1.0);
    let height = (40.0 * scale).min(card.height()).max(1.0);
    let button = Rect::from_center_size(pos2(card.right()-pad-width*0.5,card.center().y),vec2(width,height));
    let label = Rect::from_min_max(pos2(card.left()+pad,card.top()),
        pos2((button.left()-pad).max(card.left()+pad),card.bottom()));
    (card.contains_rect(button) && card.contains_rect(label) && label.is_positive()).then_some((label,button))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ConfirmationView {
    scope: EditScope,
    which: Which,
    opened: u64,
    pair: Option<menu_chords::MenuChords>,
}

impl ConfirmationView {
    fn from_draft(draft: &Draft) -> Self {
        Self { scope: draft.scope, which: draft.which, opened: draft.frame, pair: draft.replacement() }
    }

    fn confirmed(&self, draft: &Draft, stable: bool, edited: bool, confirm: bool)
        -> Option<menu_chords::MenuChords>
    {
        (stable && !edited && confirm && *self == Self::from_draft(draft))
            .then(|| self.pair.clone()).flatten()
    }
}

#[derive(Clone, Debug, Default)]
struct ConfirmationFence {
    shown: Option<(u64, ConfirmationView)>,
    blocked: bool,
    retire_pointer: bool,
}

impl ConfirmationFence {
    fn observe(&mut self, frame: u64, shown: ConfirmationView, pointer: bool) -> bool {
        let continuous = self.shown.as_ref().is_some_and(|(old_frame, old)| {
            (*old_frame == frame || old_frame.checked_add(1) == Some(frame)) && *old == shown
        });
        let blocked_this_frame = self.blocked
            && self.shown.as_ref().is_some_and(|(old_frame, _)| *old_frame == frame);
        self.retire_pointer |= !continuous && pointer;
        self.blocked = !continuous || blocked_this_frame || (self.retire_pointer && pointer);
        if !pointer { self.retire_pointer = false; }
        self.shown = Some((frame, shown));
        !self.blocked
    }

    fn edited(&mut self, pointer: bool) {
        self.shown = None;
        self.retire_pointer |= pointer;
    }
}

fn show_capture(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, current: Option<EditScope>) {
    if !menu_chords::retain_draft(ctx,current) { return; }
    let Some(mut draft) = menu_chords::draft(ctx) else { return; };
    let view = f.app.prefs.menu_chord_view(Some(draft.scope.owner));
    if view.pair != draft.initial || view.pending {
        menu_chords::store_draft(ctx,None);
        return;
    }
    let edge = menu_chords::take_draft_edge(ctx,&mut draft);
    if edge == DraftEdge::Cancel {
        menu_chords::store_draft(ctx,None);
        ctx.request_repaint();
        return;
    }
    // A confirm only consents to the replacement already presented. A
    // changed key and pointer Confirm, or pad A and a pointer reset/unbind,
    // can arrive in the same frame even though neither intended both actions.
    let shown = ConfirmationView::from_draft(&draft);
    let (down, pointer_edge) = ctx.input(|i| (i.pointer.primary_down(),
        i.pointer.primary_pressed() || i.pointer.primary_released()));
    let pointer = down || pointer_edge;
    let witness_key = Id::unique(("w52-menu-chord-confirmation", ctx.viewport_id()));
    let mut fence = ctx.data(|d| d.get_temp::<ConfirmationFence>(witness_key)).unwrap_or_default();
    let stable = fence.observe(ctx.cumulative_frame_nr(), shown.clone(), pointer);
    let width = (540.0 * f.s).min(ctx.content_rect().width()*0.86).max(1.0);
    let scale = f.s.max(0.5);
    let panel = egui::Modal::new(Id::unique(("w50-menu-chord-modal",ctx.viewport_id())))
        .backdrop_color(Color32::from_black_alpha(170))
        .frame(egui::Frame::new().fill(Color32::from_rgb(35,38,46))
            .corner_radius(egui::CornerRadius::same(2)).inner_margin(egui::Margin::same(24)))
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.label(egui::RichText::new(t!("Configure shortcut")).size(24.0*scale).strong());
            ui.label(egui::RichText::new(title(draft.which)).size(16.0*scale));
            ui.label(egui::RichText::new(t!("Press a key combination")).size(16.0*scale));
            let text = value(draft.value.as_ref());
            ui.add_sized(vec2(ui.available_width(), (44.0*scale).max(36.0)),
                egui::Label::new(egui::RichText::new(text).size(20.0*scale).strong()).wrap());
            if draft.conflict {
                ui.colored_label(Color32::from_rgb(255,181,100), t!("Shortcut already in use"));
            } else if draft.invalid {
                ui.colored_label(Color32::from_rgb(255,181,100), t!("Invalid shortcut"));
            }
            let edited = ui.horizontal_wrapped(|ui| {
                let unbind = ui.button(t!("Unbind")).clicked();
                let reset = ui.button(t!("Reset to default")).clicked();
                match (unbind, reset) {
                    (true, false) => draft.update(None),
                    (false, true) => draft.reset(),
                    _ => {}
                }
                unbind || reset
            }).inner;
            ui.add_space(12.0*scale);
            let valid = stable && !edited && shown.pair.is_some();
            ui.horizontal_wrapped(|ui| {
                let confirm = ui.add_enabled(valid,egui::Button::new(t!("Confirm"))).clicked();
                let cancel = ui.button(t!("Cancel")).clicked();
                (confirm,cancel,edited)
            }).inner
        });
    let (confirm,cancel,edited)=panel.inner;
    if edited { fence.edited(pointer); }
    ctx.data_mut(|d| d.insert_temp(witness_key, fence));
    // Paint a quiet frame after a retired release as well as after a key edit.
    if edited || (!stable && !down) { ctx.request_repaint(); }
    // A fresh explicit modal action only; B/Escape never confirms or enters
    // lower settings navigation. A stale owner or visit cannot save.
    if cancel || panel.should_close() {
        menu_chords::store_draft(ctx,None);
        ctx.request_repaint();
        return;
    }
    if let Some(replacement) = shown.confirmed(&draft, stable, edited, confirm || edge == DraftEdge::Confirm) {
        let current = Visit::current(bp,f,ctx).map(edit_scope);
        if current == Some(draft.scope)
            && ctx.current_pass_index() == 0 && !ctx.will_discard()
            && f.app.prefs.request_menu_chords(draft.scope.owner,view,replacement)
        {
            menu_chords::store_draft(ctx,None);
            ctx.request_repaint();
            return;
        }
    }
    menu_chords::store_draft(ctx,Some(draft));
}

fn begin_row(key: &'static str, title: &'static str, visit: Option<Visit>, frame: u64,
    which: Which, shown: MenuChordView) -> Row
{
    action_row(key, "", title, act(move |bp,f,ctx| {
        let Some(visit) = visit else { return };
        if shown.pending || menu_chords::modal_fenced(ctx)
            || Visit::current(bp,f,ctx) != Some(visit) || !bp.w21_settings_body_confirm_scope()
            || bp.focus.current != Some(Id::unique(("bp-set-row",OVERLAY,key)))
            || ctx.cumulative_frame_nr() != frame || ctx.current_pass_index()!=0 || ctx.will_discard()
            || f.app.prefs.menu_chord_view(Some(visit.owner))!=shown
        { return; }
        menu_chords::store_draft(ctx,Some(Draft::new(edit_scope(visit),which,shown.pair,frame)));
        ctx.request_repaint();
    }))
}

pub(super) fn append_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, rows: &mut Vec<Row>) {
    let visit = Visit::current(bp,f,ctx);
    show_capture(bp,f,ctx,visit.map(edit_scope));
    let shown = f.app.prefs.menu_chord_view(visit.map(|v|v.owner));
    let frame = ctx.cumulative_frame_nr();
    rows.push(Row::Info { label:t!("Hotkeys").into(),value:String::new() });
    rows.push(begin_row(GUIDE,title(Which::Guide),visit,frame,Which::Guide,shown.clone()));
    rows.push(begin_row(QUICK,title(Which::Quick),visit,frame,Which::Quick,shown));
}

#[cfg(test)]
mod tests {
    use super::*;
    fn synthetic_draft() -> Draft {
        Draft::new(EditScope { owner: crate::app::ScreenshotUiScope::synthetic(1001, 2, Some(3)),
            visit: 4, opened: 5, viewport: egui::ViewportId::ROOT },
            Which::Guide, menu_chords::MenuChords::default(), 6)
    }

    #[test]
    fn w52_hotkey_confirmation_only_commits_the_presented_candidate() {
        let mut draft = synthetic_draft();
        let initial = ConfirmationView::from_draft(&draft);
        assert_eq!(initial.confirmed(&draft, true, false, true).as_ref(), initial.pair.as_ref());
        draft.update(None);
        assert!(initial.confirmed(&draft, true, false, true).is_none());
        let unbound = ConfirmationView::from_draft(&draft);
        assert!(unbound.confirmed(&draft, true, true, true).is_none()); // mixed A/Unbind
        assert!(unbound.confirmed(&draft, true, false, false).is_none());
        assert!(unbound.confirmed(&draft, true, false, true).unwrap().get(Which::Guide).is_none());
        let conflict = draft.initial.get(Which::Quick).cloned();
        draft.update(conflict);
        assert!(ConfirmationView::from_draft(&draft).confirmed(&draft, true, false, true).is_none());
        draft.reset();
        assert_eq!(ConfirmationView::from_draft(&draft), initial);
    }

    #[test]
    fn w52_hotkey_confirmation_retires_held_pointer_and_new_visit() {
        let mut draft = synthetic_draft();
        let mut fence = ConfirmationFence::default();
        let at_default = ConfirmationView::from_draft(&draft);
        assert!(!fence.observe(7, at_default.clone(), false));
        assert!(!fence.observe(7, at_default.clone(), false)); // same paint pass
        assert!(fence.observe(8, at_default, true));
        draft.update(None);
        let changed = ConfirmationView::from_draft(&draft);
        assert!(!fence.observe(9, changed.clone(), true)); // captured key with held pointer
        assert!(!fence.observe(10, changed.clone(), true)); // stale release cannot confirm
        assert!(fence.observe(11, changed.clone(), false));
        assert!(fence.observe(12, changed.clone(), true)); // new press
        assert!(fence.observe(13, changed.clone(), true)); // new release
        fence.edited(true); // reset/unbind button won this batch
        assert!(!fence.observe(14, changed.clone(), true));
        assert!(fence.observe(15, changed, false));
        draft.scope.visit += 1;
        let replacement = ConfirmationView::from_draft(&draft);
        assert!(!fence.observe(16, replacement.clone(), false));
        assert!(fence.observe(17, replacement.clone(), false));
        assert!(!fence.observe(19, replacement, false)); // the modal wasn't presented in between
    }

    #[test]
    fn w50_hotkey_card_preserves_separate_positive_label_and_button_at_scales() {
        for factor in [1.0,1.25,1.5] {
            for width in [1007.0/factor,420.0/factor] {
                let card=Rect::from_min_size(pos2(0.0,0.0),vec2(width,64.0*factor));
                let (label,button)=card_geometry(card,factor).unwrap();
                assert!(card.contains_rect(label)&&card.contains_rect(button));
                assert!(label.right()<=button.left() && button.height()>0.0);
            }
        }
        assert_eq!(value(menu_chords::MenuChords::default().get(Which::Guide)),"Shift+Tab");
        assert_eq!(value(menu_chords::MenuChords::default().get(Which::Quick)),"Shift+Ctrl+Tab");
    }
}
