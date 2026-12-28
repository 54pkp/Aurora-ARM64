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
            ui.horizontal_wrapped(|ui| {
                if ui.button(t!("Unbind")).clicked() { draft.update(None); }
                if ui.button(t!("Reset to default")).clicked() { draft.reset(); }
            });
            ui.add_space(12.0*scale);
            let valid = draft.replacement().is_some();
            ui.horizontal_wrapped(|ui| {
                let confirm = ui.add_enabled(valid,egui::Button::new(t!("Confirm"))).clicked();
                let cancel = ui.button(t!("Cancel")).clicked();
                (confirm,cancel)
            }).inner
        });
    let (confirm,cancel)=panel.inner;
    // A fresh explicit modal action only; B/Escape never confirms or enters
    // lower settings navigation. A stale owner or visit cannot save.
    if cancel || panel.should_close() {
        menu_chords::store_draft(ctx,None);
        ctx.request_repaint();
        return;
    }
    if (confirm || edge == DraftEdge::Confirm) && let Some(replacement)=draft.replacement() {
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
        if shown.pending || menu_chords::draft(ctx).is_some()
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
