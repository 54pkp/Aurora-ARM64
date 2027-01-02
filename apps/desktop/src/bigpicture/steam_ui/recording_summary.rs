//! Recording status and Off summary layout. This module owns only presentation and
//! the proof to collapse duplicate passive rows, never recording actions.
use egui::{Color32, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use std::sync::Arc;
use i18n::t;
use crate::bigpicture::system::recording::{self,RecordingMode,RecordingState,RecordingUsage};
use crate::app::client_lifecycle::{RecentRecordingState, RecordingSaveFailure};
use crate::bigpicture::RecordingControlSnapshot;
use super::{RecordingSettingsAuthority,RecordingSettingsButton};

/// A coarse active state can already exist while the approved stream is
/// starting. Only the same-source backend readback can confirm live capture.
pub(super) fn session_status(readback: Option<recording::RecordingCapabilityReadback>,
    fallback: Option<&RecordingState>) -> String {
    use crate::bigpicture::settings::recording_property_input::recording_live_label;
    use recording::RecordingReadbackPhase as Phase;
    // Settings samples the coarse control before taking the scoped capability
    // readback. An exact pending writeback reports Stopping there; Starting or
    // Rebuilding means the newer observation has moved on to capture recovery.
    let pending_writeback = readback.is_none_or(|read| matches!(read.phase, Phase::Stopping));
    if pending_writeback && matches!(fallback, Some(RecordingState::Saving)) {
        return t!("Saving").into();
    }
    recording_live_label(readback).unwrap_or_else(|| {
        if matches!(readback.map(|read| read.phase), Some(Phase::Idle)) {
            return t!("Idle");
        }
        match fallback {
            Some(RecordingState::Unavailable { reason }) => recording::capture_unavailable_label(reason),
            None => t!("Recording requires the active game and exclusive output"),
            _ => t!("Unknown"),
        }
    }).into()
}

pub(super) struct SessionSummary {
    pub status: String,
    pub save_result: Option<String>,
}

pub(super) fn project_session_summary(
    control: &RecordingControlSnapshot,
    source: Option<recording::RecordingCapabilityReadback>,
    reentry: Option<(RecentRecordingState, &str)>,
    off_status: impl FnOnce() -> String,
) -> SessionSummary {
    use crate::bigpicture::settings::recording_property_input::{recording_save_status, recording_storage_issue};
    use recording::RecordingReadbackPhase as Phase;
    use RecentRecordingState as Recent;

    let primary = |status| SessionSummary { status, save_result: None };
    let phase = source.map(|read| read.phase);
    // A launch can keep its original scope when capture is reauthorized or
    // rebuilt. A surviving Settings-only receipt belongs to the save worker,
    // not to this newly starting capture.
    if control.awaiting_return {
        return primary(t!("Return to the game to start recording").into());
    }
    if control.reviewing {
        return primary(t!("Record only this game, without audio").into());
    }
    if matches!(phase, Some(Phase::Starting | Phase::RebuildingGameAudio)) {
        return primary(session_status(source, control.state.as_ref()));
    }

    let recent = control.recent.or(reentry.map(|(state, _)| state));
    let save_label = |state| match state {
        Recent::Saved { duration_ms: 0 } => RecordingSaveFailure::PublicationUnconfirmed.message().into(),
        _ => reentry.filter(|(receipt, _)| *receipt == state)
            .map_or_else(|| recording_save_status(state, None), |(_, label)| label.to_owned()),
    };
    let current_capture = matches!(phase, Some(Phase::Healthy { .. } | Phase::Stopping | Phase::Failed { .. }))
        || (source.is_none() && matches!(control.state.as_ref(),
            Some(RecordingState::Recording { .. } | RecordingState::Saving)));
    if recent == Some(Recent::Saving) && (!current_capture || control.recent == recent
        || matches!(phase, Some(Phase::Stopping))) {
        return primary(save_label(Recent::Saving));
    }

    // Follow the same ticket predicate as the Settings Save/Discard rows.
    // A fresh, unspent manual tail is current work, not Idle or the outcome
    // of a previously saved clip. A live or still-finalizing source wins.
    if !current_capture && super::recording_manual_ticket(control).is_some() {
        let status = t!("Manual recording stopped. Save or discard this recording.").into();
        let save_result = control.recent.map(save_label);
        return SessionSummary { status, save_result };
    }

    if current_capture {
        let status = match source {
            Some(recording::RecordingCapabilityReadback {
                phase: Phase::Healthy { .. },
                sealed_replay_ms: Some(ms),
            }) if control.mode == RecordingMode::Background && !control.review_elsewhere
                && !recording_storage_issue(recent, None) =>
            {
                if ms == 0 {
                    t!("No replay segments have been recorded yet").into()
                } else {
                    t!("Replay buffer active").into()
                }
            }
            _ => session_status(source, control.state.as_ref()),
        };
        // Settings keeps the exact admitted save busy even after its live
        // notice was retired. Keep that reason beside the capture status,
        // without reviving a reentry-only terminal or enabling a new save.
        let save_result = control.recent
            .or(recent.filter(|state| *state == Recent::Saving))
            .map(save_label).filter(|label| label != &status);
        return SessionSummary { status, save_result };
    }
    if let Some(recent) = recent {
        return primary(save_label(recent));
    }
    if control.mode == RecordingMode::Off {
        primary(off_status())
    } else {
        primary(session_status(source, control.state.as_ref()))
    }
}

pub(super) fn no_session(control:&RecordingControlSnapshot,authority:&RecordingSettingsAuthority,
    review_or_discard:bool)->bool {
    control.mode==RecordingMode::Off && authority.mode==RecordingMode::Off
        && authority.launch.is_none() && authority.target.is_none() && authority.sealed_scope.is_none()
        && authority.sealed_ticket.is_none() && authority.manual_ticket.is_none() && authority.active.is_none()
        && !authority.review_open() && !review_or_discard && !control.reviewing
        && !control.awaiting_return && !control.review_elsewhere && !control.can_review
        && !control.can_save && !control.can_revoke && control.sealed_ticket.is_none()
        && control.manual_ticket.is_none() && control.savable_ms.is_none() && control.recent.is_none()
        && control.app_id.is_none() && control.elapsed==0
        // None is allowed only without any scoped session witness and with
        // the separate positive manager confirmed_off_quiet proof.
        && control.state.as_ref().is_none_or(|state|matches!(state,RecordingState::Idle))
}

#[derive(Clone,Debug,PartialEq,Eq)]
pub(super) struct Usage {
    value:String,
    detail:Option<String>,
}

impl Usage {
    pub(super) fn from_snapshot(snapshot:Option<Result<RecordingUsage,&'static str>>)->Self {
        match snapshot {
            Some(Ok(readout))=>Self {
                value:recording::format_size_bytes(readout.saved_bytes.saturating_add(readout.ring_bytes)),
                detail:Some(format!("{}: {}",t!("Saved recordings"),readout.saved_count)),
            },
            Some(Err(reason))=>Self{value:i18n::tr(reason).into(),detail:None},
            None=>Self{value:t!("Measuring local recording usage").into(),detail:None},
        }
    }
}

#[derive(Clone)]
struct SummaryReceipt { frame:u64,pass:u64,visit:u64,lease:u64,usage:Usage }

fn summary_key(ctx:&egui::Context)->egui::Id {
    egui::Id::unique(("recording-off-summary",ctx.viewport_id()))
}

pub(super) fn publish(ctx:&egui::Context,visit:u64,lease:u64,usage:Option<Usage>) {
    let key=summary_key(ctx);
    let frame=ctx.cumulative_frame_nr();
    let pass=ctx.cumulative_pass_nr();
    ctx.data_mut(|d|{
        if let Some(usage)=usage { d.insert_temp(key,SummaryReceipt{frame,pass,visit,lease,usage}); }
        else { d.remove::<SummaryReceipt>(key); }
    });
}

pub(super) fn current(ctx:&egui::Context,visit:u64,key:&str)->Option<Usage> {
    let stamp=summary_key(ctx);
    let frame=ctx.cumulative_frame_nr();
    let pass=ctx.cumulative_pass_nr();
    let receipt=ctx.data(|d|d.get_temp::<SummaryReceipt>(stamp))?;
    let expected=RecordingSettingsButton::Manage.scoped_key(receipt.lease);
    (receipt.frame==frame && receipt.pass==pass && receipt.visit==visit
        && key.strip_suffix(".disabled").unwrap_or(key)==expected).then_some(receipt.usage)
}

const INK:Color32=Color32::from_rgb(145,191,223);
const DIM:Color32=Color32::from_rgb(134,177,206);

fn wrap(p:&Painter,text:&str,font:FontId,ink:Color32,width:f32)->Arc<egui::Galley>{
    let mut job=egui::text::LayoutJob::simple(text.into(),font,ink,width.max(1.0));
    job.wrap.break_anywhere=true;
    p.layout_job(job)
}

/// Geometry of the Manage card: the actually painted button is the input
/// rectangle. Status growth can wrap or move it, but cannot enlarge its hit
/// into status text or authorize a clipped release.
pub(in crate::bigpicture) struct ManageCard {
    pub card: Rect,
    pub button: Rect,
    pub heading: Arc<egui::Galley>,
    pub status: Arc<egui::Galley>,
    pub hint: Arc<egui::Galley>,
    pub action: Arc<egui::Galley>,
    pub heading_at: Pos2,
    pub status_at: Pos2,
    pub hint_at: Pos2,
}

impl ManageCard {
    pub(super) fn measure(
        painter: &Painter, at: Pos2, width: f32, s: f32, min_h: f32,
        heading: &str, status: &str, hint: &str, action: &str,
        title_font: FontId, desc_font: FontId,
    ) -> Self {
        let pad = (12.0 * s).min(width * 0.08);
        let inner = (width - 2.0 * pad).max(1.0);
        let gap = 12.0 * s;
        let stacked = inner < 350.0 * s;
        let ink = Color32::PLACEHOLDER;
        let action_width = painter.layout_no_wrap(action.to_owned(), title_font.clone(), ink).size().x;
        let button_w = (action_width + 32.0 * s).clamp(160.0 * s, 300.0 * s)
            .min(if stacked { inner } else { inner * 0.45 });
        let text_w = if stacked { inner } else { inner - button_w - gap };
        let heading = wrap(painter, heading, title_font.clone(), ink, text_w);
        let status = wrap(painter, status, desc_font.clone(), ink, text_w);
        let hint = wrap(painter, hint, desc_font, ink, text_w);
        let action = wrap(painter, action, title_font, ink, button_w - 16.0 * s);
        let heading_at = at + vec2(pad, 12.0 * s);
        let status_at = heading_at + vec2(0.0, heading.size().y + 4.0 * s);
        let hint_at = status_at + vec2(0.0, status.size().y + 12.0 * s);
        let text_h = hint_at.y - heading_at.y + hint.size().y;
        let button_h = crate::bigpicture::paint::row_height(40.0, s).max(action.size().y + 12.0 * s);
        let content_h = if stacked { text_h + gap + button_h } else { text_h.max(button_h) };
        let card = Rect::from_min_size(at, vec2(width, min_h.max(content_h + 24.0 * s)));
        let button = Rect::from_min_size(
            pos2(card.right() - pad - button_w, heading_at.y + if stacked { text_h + gap } else { 0.0 }),
            vec2(button_w, button_h),
        );
        Self {card, button, heading, status, hint, action, heading_at, status_at, hint_at}
    }
}

impl crate::bigpicture::BigPicture {
    /// Use the Settings card geometry in Game Properties without exposing recording state.
    pub(in crate::bigpicture) fn measure_recording_manage_card(
        painter: &Painter, at: Pos2, width: f32, scale: f32, min_h: f32,
        heading: &str, status: &str, hint: &str, action: &str,
        title_font: FontId, desc_font: FontId,
    ) -> ManageCard {
        ManageCard::measure(painter, at, width, scale, min_h, heading, status, hint, action,
            title_font, desc_font)
    }
}

struct Block { galley:Arc<egui::Galley>,at:Pos2,area:Rect,ink:Color32 }
impl Block {
    fn new(galley:Arc<egui::Galley>,origin:Pos2,width:f32,right:bool,ink:Color32)->Self{
        let at=if right {pos2(origin.x+(width-galley.size().x).max(0.0),origin.y)} else {origin};
        let area=Rect::from_min_size(origin,vec2(width,galley.size().y));
        Self{galley,at,area,ink}
    }
    fn paint(&self,p:&Painter){p.with_clip_rect(self.area.intersect(p.clip_rect())).galley(self.at,self.galley.clone(),self.ink);}
}

pub(super) struct Layout {
    pub(super) card:Rect,
    pub(super) button:Rect,
    icon:Rect,
    blocks:Vec<Block>,
    action:Arc<egui::Galley>,
    scale:f32,
}

impl Layout {
    pub(super) fn measure(p:&Painter,at:Pos2,width:f32,scale:f32,usage:&Usage,action:&str,disabled_reason:Option<&str>,
        label_font:FontId,note_font:FontId)->Self {
        Self::measure_text(p,at,width,scale,t!("Background recording is off"),
            t!("Existing recordings remain on this device."),t!("Current total usage"),
            usage,action,disabled_reason,label_font,note_font)
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_text(p:&Painter,at:Pos2,width:f32,scale:f32,title:&str,notice:&str,usage_title:&str,
        usage:&Usage,action:&str,disabled_reason:Option<&str>,label_font:FontId,note_font:FontId)->Self {
        let u=if scale.is_finite()&&scale>0.0{scale}else{1.0};
        let width=if width.is_finite(){width.max(1.0)}else{1.0};
        let pad=(16.0*u).min(width*0.07);
        let gap=(14.0*u).min(width*0.06);
        let icon_size=(28.0*u).min(width*0.12);
        let inner=(width-2.0*pad).max(1.0);
        let action_width=p.layout_no_wrap(action.into(),label_font.clone(),INK).size().x+2.0*gap;
        let right_width=(160.0*u).max(action_width).min(inner*0.45);
        let side_by_side=inner-icon_size-2.0*gap-right_width>=180.0*u;
        let left_x=at.x+pad+icon_size+gap;
        let left_width=if side_by_side {inner-icon_size-2.0*gap-right_width}
            else {(inner-icon_size-gap).max(1.)};
        let title_g=wrap(p,title,label_font.clone(),INK,left_width);
        let note_g=wrap(p,notice,note_font.clone(),DIM,left_width);
        let title_y=at.y+pad;
        let note_y=title_y+title_g.size().y+4.0*u;
        let left_bottom=(note_y+note_g.size().y).max(title_y+icon_size);
        let icon=Rect::from_min_size(pos2(at.x+pad,title_y),vec2(icon_size,icon_size));
        let mut blocks=vec![Block::new(title_g,pos2(left_x,title_y),left_width,false,INK),
            Block::new(note_g,pos2(left_x,note_y),left_width,false,DIM)];
        let right_width=if side_by_side {right_width}else{inner};
        let right_x=at.x+width-pad-right_width;
        let right_y=if side_by_side{title_y}else{left_bottom+gap};
        let mut cursor=right_y;
        for (text,font,ink) in [(usage_title,note_font.clone(),DIM),
            (usage.value.as_str(),label_font.clone(),INK)] {
            let g=wrap(p,text,font,ink,right_width);
            let h=g.size().y;
            blocks.push(Block::new(g,pos2(right_x,cursor),right_width,true,ink));
            cursor+=h+3.0*u;
        }
        if let Some(detail)=&usage.detail {
            let g=wrap(p,detail,note_font.clone(),DIM,right_width);
            let h=g.size().y;
            blocks.push(Block::new(g,pos2(right_x,cursor),right_width,true,DIM));
            cursor+=h+3.0*u;
        }
        if let Some(reason)=disabled_reason {
            let g=wrap(p,reason,note_font,DIM,right_width);
            let h=g.size().y;
            blocks.push(Block::new(g,pos2(right_x,cursor),right_width,true,DIM));
            cursor+=h+3.0*u;
        }
        let btn_w=(160.0*u).max(action_width).min(right_width).max(1.0);
        let action_g=wrap(p,action,label_font,Color32::PLACEHOLDER,(btn_w-2.0*gap).max(1.));
        let btn_h=(40.0*u).max(action_g.size().y+12.0*u)
            .max(crate::bigpicture::paint::MIN_HIT_TARGET_PX);
        let y=(cursor+gap).max(at.y+137.0*u-pad-btn_h);
        let button=Rect::from_min_size(pos2(at.x+width-pad-btn_w,y),vec2(btn_w,btn_h));
        let card=Rect::from_min_size(at,vec2(width,(button.bottom().max(left_bottom)+pad-at.y).max(137.0*u)));
        Self{card,button,icon,blocks,action:action_g,scale:u}
    }

    pub(super) fn paint_background(&self,p:&Painter){
        let p=p.with_clip_rect(self.card.intersect(p.clip_rect()));
        p.rect_filled(self.card,egui::CornerRadius::same(3),Color32::from_rgb(18,25,32));
        let interior=self.card.shrink(self.scale.max(1.));
        if interior.is_positive(){
            let mut mesh=egui::Mesh::default();
            mesh.colored_vertex(interior.left_top(),Color32::from_rgb(38,54,65));
            mesh.colored_vertex(interior.right_top(),Color32::from_rgb(19,27,34));
            mesh.colored_vertex(interior.left_bottom(),Color32::from_rgb(22,32,41));
            mesh.colored_vertex(interior.right_bottom(),Color32::from_rgb(17,24,31));
            mesh.add_triangle(0,1,2);mesh.add_triangle(1,3,2);
            p.add(egui::Shape::mesh(mesh));
        }
        p.rect_stroke(self.card,egui::CornerRadius::same(3),Stroke::new(self.scale.max(1.0),
            Color32::from_rgb(66,104,133)),StrokeKind::Inside);
    }

    pub(super) fn paint(&self,p:&Painter,focused:bool,disabled:bool){
        let p=p.with_clip_rect(self.card.intersect(p.clip_rect()));
        let center=self.icon.center();
        let rad=self.icon.width()*0.42;
        if rad>0.0 {
            p.circle_filled(center,rad,INK);
            p.circle_filled(center-vec2(0.,rad*0.48),rad*0.15,Color32::from_rgb(25,40,52));
            p.rect_filled(Rect::from_center_size(center+vec2(0.,rad*0.22),vec2(rad*0.30,rad*0.84)),
                egui::CornerRadius::same(1),Color32::from_rgb(25,40,52));
        }
        for block in &self.blocks {block.paint(&p);}
        let ink=if disabled {
            p.rect_filled(self.button,egui::CornerRadius::same(2),Color32::from_rgb(30,33,38));
            DIM
        }else{
            crate::bigpicture::steam_ui::settings_paint::paint_action_button_face(&p,self.button,focused,self.scale)
        };
        // Full wrapped CTA, centered inside its exact hit target.
        let g=&self.action;
        let pos=self.button.center()-g.size()*0.5;
        p.with_clip_rect(self.button.intersect(p.clip_rect())).galley(pos,g.clone(),ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m55z_game_override_round_trip_keeps_other_game_and_old_input_separate() {
        use crate::bigpicture::{GameRecordingPolicy as Policy, settings::{
            property_input::recording_preference_readout,
            recording_property_input::{
                recording_property_presentation, recording_property_policy_detail,
                recording_property_presentation_scope, recording_property_presentation_is_current,
                RecordingPropertyPickerWitness, RecordingPropertyPickerParent,
                RecordingPropertyAvailability, recording_property_input_pass,
                RecordingPropertyInput, RecordingPropertyRows, recording_property_feedback,
                recording_property_receipt, recording_property_closed_manual_tail,
                recording_property_card_status, recording_save_status,
                recording_replay_instruction_with_shortcut,
            },
        }};
        use recording::{RecordingCapabilityReadback as R, RecordingReadbackPhase as Phase};
        use egui::{Event, Id, Key, Modifiers, MouseWheelUnit, PointerButton, RawInput, pos2, vec2};
        let global = RecordingMode::Background;
        let preference = |policy| recording_preference_readout(global, Ok(policy));
        let make_scope = |app, visit| Id::unique((7u64, 3u64, app, visit));
        let a = make_scope(42u32, 11u64);
        let b = make_scope(43u32, 12u64);
        let returned = make_scope(42u32, 13u64);
        let localized = |scope| recording_property_presentation_scope(scope, "en", "english");
        let shown = localized(a).with(Policy::Inherit as u8);
        let old = RecordingPropertyPickerWitness::new(a, shown);
        assert!(old.is_current(Some(a), Some(shown)));
        let parent = RecordingPropertyPickerParent::new(a, 1, 900.0, 400.0, 160.0).unwrap();
        assert_eq!(parent.reobserve(Some(a), 2).unwrap().offset, 160.0);
        for opener in [b, returned] {
            assert!(!old.owns_opener(Some(opener)), "old picker cannot restore another game or visit");
            assert!(!old.is_current(Some(opener), Some(shown)));
            assert!(parent.reobserve(Some(opener), 2).is_none());
            assert!(!recording_property_presentation_is_current(Some(localized(a)), Some(opener), "en", "english"));
        }
        let policy_detail = |policy| {
            let observed = Some(Ok(policy));
            recording_property_policy_detail(recording_property_presentation(Some(global), true, observed), global, observed).unwrap().1
        };
        assert_eq!(policy_detail(Policy::Inherit), format!("{} · {}", t!("Default"), t!("Background")));
        assert_eq!(policy_detail(Policy::RequestManual), format!("{} · {}", t!("Custom"), t!("Manual")));
        let mut control = idle_control();
        control.app_id = Some(42);
        control.mode = preference(Policy::RequestManual).effective;
        control.state = Some(RecordingState::Idle);
        control.manual_ticket = Some(71);
        let idle = Some(R { phase: Phase::Idle, sealed_replay_ms: None });
        let manual_tail = recording_property_closed_manual_tail(true, &control, idle, false);
        let rows = |current, manual, active, ticket| RecordingPropertyInput {
            current, manual, active, manual_ticket: ticket, ..Default::default()
        }.rows();
        assert!(manual_tail);
        assert_eq!(rows(true, true, false, control.manual_ticket), RecordingPropertyRows::ManualTicket(71));
        let summary = project_session_summary(&control, idle, None, || t!("Off").into());
        assert_eq!(summary.status, t!("Manual recording stopped. Save or discard this recording."));
        assert_eq!(recording_property_card_status(&summary.status, None, manual_tail), summary.status);

        // Browsing B cannot inherit A's active or stopped runtime, even
        // though the global default and the localized row names are identical.
        let failure = RecentRecordingState::Failed { reason: RecordingSaveFailure::DestinationFull };
        control.recent = Some(failure);
        let own_b = control.app_id == Some(43);
        let b_recent = recording_property_feedback(own_b, control.state.as_ref(), control.recent);
        assert!(b_recent.is_none(), "the other game cannot display A's storage failure");
        assert_eq!(rows(own_b, false, false, control.manual_ticket), RecordingPropertyRows::None);
        assert_eq!(preference(Policy::Inherit).effective, RecordingMode::Background);
        assert!(recording_replay_instruction_with_shortcut(Some(43), RecordingMode::Background,
            control.state.as_ref(), idle, b_recent, None).is_none());

        // Back to A, then a fresh independently authorized background
        // interval (fixture only). A failed export is not a successful save
        // or another game's failure, and blocks the current replay shortcut.
        control.mode = preference(Policy::Inherit).effective;
        control.manual_ticket = None;
        control.state = Some(RecordingState::Recording { started_unix_secs: 20, app_id: Some(42) });
        let healthy = Some(R { phase: Phase::Healthy { started_unix_secs: 20 }, sealed_replay_ms: Some(30_000) });
        let receipt = recording_property_receipt(control.state.as_ref(), healthy, control.recent, None, false);
        assert_eq!(receipt, Some(failure));
        let summary = project_session_summary(&control, healthy, None, || t!("Off").into());
        assert_eq!(summary.status, t!("Recording"));
        assert_eq!(summary.save_result.as_deref(), Some(RecordingSaveFailure::DestinationFull.message()));
        assert_eq!(recording_save_status(receipt.unwrap(), None), RecordingSaveFailure::DestinationFull.message());
        assert!(recording_replay_instruction_with_shortcut(Some(42), control.mode,
            control.state.as_ref(), healthy, receipt, None).is_none());
        control.recent = None;
        assert_eq!(project_session_summary(&control, healthy, None, || t!("Off").into()).status, t!("Replay buffer active"));
        assert_eq!(recording_replay_instruction_with_shortcut(Some(42), control.mode,
            control.state.as_ref(), healthy, None, None).unwrap().0, t!("Save last 30 seconds"));

        // Real egui event stream: a held touch/Enter and wheel input from an
        // old opener must not give the next visit its picker authority.
        // This checks the actual local availability/presentation/pass gates;
        // the parent controller's wheel consumption itself is a separate test.
        let ctx = egui::Context::default();
        ctx.options_mut(|opt| opt.max_passes = 2.try_into().unwrap());
        let at = pos2(60.0, 60.0);
        let press = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let key = |pressed| Event::Key { key: Key::Enter, physical_key: Some(Key::Enter), pressed,
            repeat: false, modifiers: Modifiers::NONE };
        let wheel = Event::MouseWheel { unit: MouseWheelUnit::Point, delta: vec2(0.0, -40.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::NONE };
        let mut gate = None;
        let frames = [
            (a, vec![], false),
            (a, vec![Event::PointerMoved(at), press(true), key(true)], false),
            (b, vec![wheel.clone()], true),
            (b, vec![press(false), key(false)], false),
            (returned, vec![wheel], true),
            (returned, vec![], false),
        ];
        for (index, (scope, events, rerun)) in frames.into_iter().enumerate() {
            let mut output = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                let active = ui.input(|i| i.pointer.primary_down() || i.pointer.primary_pressed()
                    || i.pointer.primary_released() || i.events.iter().any(|e| matches!(e, Event::Touch { .. })));
                let (next, ready) = RecordingPropertyAvailability::observe(gate, scope, ctx.cumulative_frame_nr(), true, active);
                gate = Some(next);
                if rerun && ctx.current_pass_index() == 0 { ctx.request_discard("fixture return reflow"); }
                let accepted = ready && recording_property_input_pass(ctx);
                if index >= 2 {
                    assert!(!old.is_current(Some(scope), Some(shown)));
                }
                if index == 2 || index == 3 || index == 4 { assert!(!accepted); }
                if index == 5 { assert!(accepted); }
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }


    #[test]
    fn w54i_recording_override_transition_retires_the_previous_replay_at_large_type() {
        use crate::bigpicture::GameRecordingPolicy as Policy;
        use crate::bigpicture::settings::{
            property_input::recording_preference_readout,
            recording_property_input::{
                recording_live_label, recording_property_info_layout, recording_replay_instruction_with_shortcut,
            },
        };
        use recording::{RecordingCapabilityReadback as Readback, RecordingReadbackPhase as Phase};

        let unknown = recording_preference_readout(RecordingMode::Background, Err("fixture unavailable"));
        assert_eq!((unknown.effective, unknown.selected, unknown.editable), (RecordingMode::Off, None, false));
        let mut control = idle_control();
        control.app_id = Some(42);
        control.state = Some(RecordingState::Recording { started_unix_secs: 10, app_id: Some(42) });
        let retained = Readback { phase: Phase::Healthy { started_unix_secs: 10 }, sealed_replay_ms: Some(30_000) };
        let recovered = Readback { phase: Phase::Healthy { started_unix_secs: 20 }, ..retained };
        let ctx = egui::Context::default();


        for (master, override_policy, expected_mode, editable, observed, expected_status, replay) in [
            (RecordingMode::Background, Ok(Policy::Inherit), RecordingMode::Background, true,
                Some(retained), t!("Replay buffer active"), true),
            (RecordingMode::Background, Ok(Policy::RequestManual), RecordingMode::Manual, true,
                Some(retained), t!("Recording"), false),
            (RecordingMode::Off, Ok(Policy::RequestBackground), RecordingMode::Off, false,
                None, t!("Game recording is disabled for all games."), false),
            (RecordingMode::Manual, Ok(Policy::RequestBackground), RecordingMode::Background, true,
                Some(Readback { phase: Phase::Failed { reason: "Recording source unavailable" },
                    ..retained }), t!("Recording source unavailable"), false),
            (RecordingMode::Manual, Ok(Policy::RequestBackground), RecordingMode::Background, true,
                Some(recovered), t!("Replay buffer active"), true),
        ] {
            let preference = recording_preference_readout(master, override_policy);
            assert_eq!((preference.effective, preference.editable), (expected_mode, editable));
            control.mode = preference.effective;
            if control.mode == RecordingMode::Off {
                control.state = None;
            } else {
                let started_unix_secs = match observed.map(|source| source.phase) {
                    Some(Phase::Healthy { started_unix_secs }) => started_unix_secs,
                    _ => 10,
                };
                control.state = Some(RecordingState::Recording { started_unix_secs, app_id: Some(42) });
            }
            let summary = project_session_summary(&control, observed, None,
                || t!("Game recording is disabled for all games.").into());
            assert_eq!(summary.status, expected_status, "global summary reused a stale replay label");
            assert!(summary.save_result.is_none());
            let hint = recording_replay_instruction_with_shortcut(control.app_id, preference.effective,
                control.state.as_ref(), observed, None, Some("fixture shortcut"));
            assert_eq!(hint.is_some(), replay, "per-game projection reused a stale replay shortcut");
            if let Some((label, detail)) = &hint {
                assert_eq!(label, t!("Save last 30 seconds"));
                assert!(detail.ends_with("(fixture shortcut)"));
            }

            let property_status = recording_live_label(observed).unwrap_or(expected_status);
            let explainer = if master == RecordingMode::Off {
                t!("Enable recording in Settings first")
            } else {
                t!("Existing recordings remain on this device.")
            };
            let mut frame_fit = false;
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let layout = ManageCard::measure(ui.painter(), pos2(10.0, 10.0), 300.0, 1.5, 144.0,
                    t!("Game Recording"), property_status, explainer, t!("Manage Game Recording"),
                    FontId::proportional(27.0), FontId::proportional(22.5));
                let note = Rect::from_min_size(layout.status_at, layout.status.size());
                let replay_row_fits = hint.as_ref().is_none_or(|(label, detail)| {
                    let row = recording_property_info_layout(ui.painter(), label, detail,
                        FontId::proportional(27.0), FontId::proportional(22.5),
                        300.0, 72.0, 1.5, 18.0);
                    row.stacked && !row.label.elided && !row.value.elided
                        && row.label.job.text == *label && row.value.job.text == *detail
                        && row.label.size().y + row.line_gap + row.value.size().y <= row.height
                });
                frame_fit = layout.status.job.text == property_status && !layout.status.elided
                    && layout.card.contains_rect(note) && !layout.button.intersects(note)
                    && layout.button.height() >= crate::bigpicture::paint::MIN_HIT_TARGET_PX
                    && replay_row_fits;
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert!(frame_fit, "the 150% properties status and replay row must not clip");
        }
    }

    use crate::app::client_lifecycle::RecentRecordingState;

    #[test]
    fn w52_settings_recording_phase_follows_the_same_readback_as_the_retained_interval() {
        use recording::{RecordingCapabilityReadback as R, RecordingReadbackPhase as P};
        let coarse = RecordingState::Recording { started_unix_secs: 10, app_id: Some(2) };
        let status = |phase| session_status(Some(R { phase, sealed_replay_ms: Some(29_999) }), Some(&coarse));
        assert_eq!(status(P::Starting), t!("Waiting for the approved game stream"));
        for ms in [0,29_999] {
            assert_eq!(session_status(Some(R { phase:P::RebuildingGameAudio, sealed_replay_ms:Some(ms) }),Some(&coarse)),
                t!("Rebuilding game audio. Saving needs a new complete 30-second window."));
        }
        assert_eq!(status(P::Failed { reason:"game playback changed audio output" }),t!("Game audio output changed. Restore it and review recording again, or choose video only."));
        assert_eq!(status(P::Failed { reason:"game playback is muted" }),t!("Game audio is muted. Unmute it and review recording again, or choose video only."));
        assert_eq!(status(P::Healthy { started_unix_secs: 10 }), t!("Recording"));
        assert_eq!(status(P::Stopping), t!("Recording is busy"));
        assert_eq!(status(P::Failed { reason: "Recording destination volume is full" }),
            t!("Recording destination volume is full"));
        assert_eq!(status(P::Failed { reason: "untrusted backend details" }),
            t!("Recording source unavailable"));
        assert_eq!(session_status(Some(R { phase: P::Stopping, sealed_replay_ms: None }),
            Some(&RecordingState::Saving)), t!("Saving"));
        assert_eq!(status(P::Idle), t!("Idle"));
        assert_eq!(session_status(None, Some(&coarse)), t!("Unknown"));
        assert_eq!(session_status(None, Some(&RecordingState::Saving)), t!("Saving"));
    }

    #[test]
    fn w53_recording_summary_recovery_supersedes_an_older_saving_snapshot() {
        use recording::{RecordingCapabilityReadback as Readback, RecordingReadbackPhase as Phase};
        let saving = RecordingState::Saving;
        let observe = |phase| {
            session_status(Some(Readback { phase, sealed_replay_ms: Some(0) }), Some(&saving))
        };
        assert_eq!(observe(Phase::Stopping), t!("Saving"));
        assert_eq!(observe(Phase::Starting), t!("Waiting for the approved game stream"));
        assert_eq!(observe(Phase::RebuildingGameAudio),
            t!("Rebuilding game audio. Saving needs a new complete 30-second window."));
        let recording = RecordingState::Recording { app_id: Some(2), started_unix_secs: 11 };
        assert_eq!(session_status(Some(Readback {
            phase: Phase::Healthy { started_unix_secs: 11 },
            sealed_replay_ms: Some(0),
        }), Some(&recording)), t!("Recording"));
    }

    #[test]
    fn w53_recording_session_summary_uses_exact_new_terminal_without_reviving_the_old_one() {
        use crate::app::client_lifecycle::{RecordingUiLifecycle, identity};
        use crate::bigpicture::settings::recording_property_input::recording_save_status;
        use recording::{RecordingCapabilityReadback as Readback, RecordingReadbackPhase as Phase};

        let scope = recording::RecordingScope { account: 7, app_id: 42, session: 9, output: "fixture".into() };
        let launch = identity(&scope);
        let now = std::time::Instant::now();
        let mut lifecycle = RecordingUiLifecycle::default();
        lifecycle.bind_session(Some(7), 3, Some(launch));
        lifecycle.observe(&scope);
        lifecycle.record_recent_admission(scope.clone(), 8, false);
        let readback = |phase| Some(Readback { phase, sealed_replay_ms: Some(0) });
        let stopped = Phase::Idle;
        let healthy = Phase::Healthy { started_unix_secs: 10 };
        let project = |lifecycle: &RecordingUiLifecycle, phase| {
            let mut current = idle_control();
            current.mode = RecordingMode::Background;
            current.recent = lifecycle.recent_state_at(Some(launch), now);
            let reentry = lifecycle.settings_save_reentry(launch, 3, now)
                .map(|(_, _, state)| (state, recording_save_status(state, None)));
            project_session_summary(&current, readback(phase),
                reentry.as_ref().map(|(state, label)| (*state, label.as_str())),
                || t!("Off").into())
        };
        assert_eq!(project(&lifecycle, Phase::Stopping).status, t!("Saving recording clip…"));
        assert!(lifecycle.record_recent_terminal(&scope, 8, Ok(12_000), now));
        let stopped_status = project(&lifecycle, stopped);
        let old_result = recording_save_status(RecentRecordingState::Saved { duration_ms: 12_000 }, None);
        assert_eq!(stopped_status.status, old_result);
        assert!(stopped_status.save_result.is_none());

        lifecycle.revoke();
        lifecycle.observe(&scope);
        assert_eq!(lifecycle.settings_save_reentry(launch, 3, now).map(|(_, job, _)| job), Some(8));
        for (phase, expected) in [
            (Phase::Starting, t!("Waiting for the approved game stream")),
            (Phase::RebuildingGameAudio, t!("Rebuilding game audio. Saving needs a new complete 30-second window.")),
            (healthy, t!("No replay segments have been recorded yet")),
        ] {
            let projected = project(&lifecycle, phase);
            assert_eq!(projected.status, expected);
            assert!(projected.save_result.is_none(), "a reentry-only terminal is not new feedback");
        }

        lifecycle.record_recent_admission(scope.clone(), 9, false);
        assert!(!lifecycle.record_recent_terminal(&scope, 8, Ok(29_000), now));
        assert_eq!(project(&lifecycle, Phase::Stopping).status, t!("Saving recording clip…"));
        assert!(lifecycle.record_recent_terminal(&scope, 9, Ok(21_000), now));
        let saved = recording_save_status(RecentRecordingState::Saved { duration_ms: 21_000 }, None);
        let active = project(&lifecycle, healthy);
        assert_eq!(active.status, t!("No replay segments have been recorded yet"));
        assert_eq!(active.save_result.as_deref(), Some(saved.as_str()));
        assert_eq!(project(&lifecycle, stopped).status, saved);

        lifecycle.record_recent_admission(scope.clone(), 10, false);
        let reason = RecordingSaveFailure::FilesystemQuota;
        assert!(lifecycle.record_recent_terminal(&scope, 10, Err(reason), now));
        let failed = project(&lifecycle, healthy);
        assert_eq!(failed.status, t!("Recording"));
        assert_eq!(failed.save_result.as_deref(), Some(reason.message()));
        assert_eq!(project(&lifecycle, stopped).status, reason.message());
        lifecycle.record_recent_admission(scope.clone(), 11, false);
        assert!(lifecycle.record_recent_terminal(&scope, 11, Ok(0), now));
        assert_eq!(project(&lifecycle, stopped).status,
            RecordingSaveFailure::PublicationUnconfirmed.message());
    }

    #[test]
    fn w53_recording_summary_manual_ticket_outweighs_idle_and_old_save_result() {
        use recording::{RecordingCapabilityReadback as Readback, RecordingReadbackPhase as Phase};
        let mut control = idle_control();
        control.mode = RecordingMode::Manual;
        control.state = Some(RecordingState::Idle);
        control.manual_ticket = Some(14);
        let idle = Some(Readback { phase: Phase::Idle, sealed_replay_ms: None });
        let previous = RecentRecordingState::Saved { duration_ms: 12_000 };
        let project = |control: &RecordingControlSnapshot, source| project_session_summary(
            control, source, Some((previous, "reentered prior save")), || t!("Off").into(),
        );
        let result = project(&control, idle);
        assert_eq!(result.status, t!("Manual recording stopped. Save or discard this recording."));
        assert_eq!(result.save_result, None, "a prior reentry receipt must not appear as new feedback");
        let finalizing = Some(Readback { phase: Phase::Stopping, sealed_replay_ms: None });
        assert_eq!(project(&control, finalizing).status, t!("Recording is busy"));
        control.recent = Some(RecentRecordingState::Saving);
        assert_eq!(project(&control, idle).status, t!("Saving recording clip…"));
        let reason = RecordingSaveFailure::DestinationFull;
        control.recent = Some(RecentRecordingState::Failed { reason });
        let result = project(&control, idle);
        assert_eq!(result.status, t!("Manual recording stopped. Save or discard this recording."));
        assert_eq!(result.save_result.as_deref(), Some(reason.message()), "preserve the current failure");
        control.manual_ticket = None;
        assert_eq!(project(&control, idle).status, reason.message(), "spent ticket loses its action copy");
    }

    #[test]
    fn w53_recording_summary_separates_buffer_readiness_from_save_and_storage() {
        use recording::{RecordingCapabilityReadback as Readback, RecordingReadbackPhase as Phase};
        let mut control = idle_control();
        control.mode = RecordingMode::Background;
        control.state = Some(RecordingState::Recording { started_unix_secs: 10, app_id: Some(42) });
        control.app_id = Some(42);
        let healthy = Phase::Healthy { started_unix_secs: 10 };
        let project = |control: &RecordingControlSnapshot, phase, sealed_replay_ms| project_session_summary(
            control, Some(Readback { phase, sealed_replay_ms }), None, || t!("Off").into(),
        );
        assert_eq!(project(&control, healthy, None).status, t!("Recording"), "unknown is not zero");
        assert_eq!(project(&control, healthy, Some(0)).status, t!("No replay segments have been recorded yet"));
        assert_eq!(project(&control, healthy, Some(1)).status, t!("Replay buffer active"));
        assert_eq!(project(&control, Phase::RebuildingGameAudio, Some(30_000)).status,
            t!("Rebuilding game audio. Saving needs a new complete 30-second window."));
        control.recent = Some(RecentRecordingState::Saving);
        assert_eq!(project(&control, healthy, Some(30_000)).status, t!("Saving recording clip…"));
        let reason = RecordingSaveFailure::FilesystemQuota;
        control.recent = Some(RecentRecordingState::Failed { reason });
        let result = project(&control, healthy, Some(30_000));
        assert_eq!(result.status, t!("Recording"), "do not advertise replay readiness during a storage failure");
        assert_eq!(result.save_result.as_deref(), Some(reason.message()));
        control.recent = None;
        control.mode = RecordingMode::Manual;
        assert_eq!(project(&control, healthy, Some(30_000)).status, t!("Recording"));
    }

    #[test]
    fn w53_reentry_busy_keeps_save_feedback_when_current_buffer_is_healthy() {
        use crate::app::client_lifecycle::{RecordingUiLifecycle, identity};
        use crate::bigpicture::settings::recording_property_input::{
            recording_replay_instruction, recording_save_status,
        };
        use recording::{RecordingCapabilityReadback as Readback, RecordingReadbackPhase as Phase};

        let scope = recording::RecordingScope { account: 7, app_id: 42, session: 9, output: "fixture".into() };
        let launch = identity(&scope);
        let now = std::time::Instant::now();
        let mut lifecycle = RecordingUiLifecycle::default();
        lifecycle.bind_session(Some(7), 3, Some(launch));
        lifecycle.observe(&scope);
        let source = Some(Readback { phase: Phase::Healthy { started_unix_secs: 10 }, sealed_replay_ms: Some(2_500) });
        let observe = |lifecycle: &RecordingUiLifecycle, at| {
            let mut current = idle_control();
            current.mode = RecordingMode::Background;
            current.app_id = Some(42);
            current.state = Some(RecordingState::Recording { started_unix_secs: 10, app_id: Some(42) });
            current.recent = lifecycle.recent_state_at(Some(launch), at);
            let reentry = lifecycle.settings_save_reentry(launch, 3, at)
                .map(|(_, _, state)| (state, recording_save_status(state, None)));
            let feedback = reentry.as_ref().map(|(state, _)| *state).or(current.recent);
            (
                project_session_summary(&current, source,
                    reentry.as_ref().map(|(state, label)| (*state, label.as_str())), || t!("Off").into()),
                recording_replay_instruction(current.app_id, current.mode, current.state.as_ref(), source, feedback).is_some(),
            )
        };
        let (initial, offered) = observe(&lifecycle, now);
        assert_eq!(initial.status, t!("Replay buffer active"));
        assert!(initial.save_result.is_none() && offered);
        lifecycle.record_recent_admission(scope.clone(), 8, false);
        assert_eq!(observe(&lifecycle, now).0.status, t!("Saving recording clip…"));
        assert_eq!(lifecycle.take_stop_notice(launch, 3), Some((scope.clone(), 8)));
        assert_eq!(lifecycle.recent_state_at(Some(launch), now), None);
        assert_eq!(lifecycle.pending_qam_save(launch, 3), None);
        assert_eq!(lifecycle.settings_save_reentry(launch, 3, now).map(|(_, _, state)| state),
            Some(RecentRecordingState::Saving));
        let (busy, offered) = observe(&lifecycle, now);
        assert!(!offered, "do not offer another save while the original job runs");
        assert_eq!(busy.status, t!("Replay buffer active"), "capture and export are independent");
        let reason = RecordingSaveFailure::DestinationFull;
        assert!(!lifecycle.record_recent_terminal(&scope, 8, Err(reason), now),
            "the transferred notice must not reappear as a live QAM receipt");
        let (failed, offered) = observe(&lifecycle, now);
        assert_eq!(failed.status, t!("Recording"), "known storage failure still blocks replay readiness");
        assert!(failed.save_result.is_none() && !offered, "do not revive an old terminal in the live summary");
        let (recovered, offered) = observe(&lifecycle, now + std::time::Duration::from_secs(31));
        assert_eq!(recovered.status, t!("Replay buffer active"));
        assert!(recovered.save_result.is_none() && offered);
        assert_eq!(busy.save_result.as_deref(), Some(t!("Saving recording clip…")),
            "Settings must explain its blocked shortcut using the exact live save receipt");
    }

    #[test]
    fn w52_property_manage_card_wraps_status_and_preserves_complete_touch_target() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            for s in [1.0, 1.5] {
                // Same fixed viewport widths at both text scales: the 500
                // point lane transitions from side-by-side to stacked.
                for width in [300.0, 500.0, 900.0] {
                    for status in [
                        "Game recording is disabled for all games.\nSaving recording clip…",
                        "The recording destination file system has exceeded its storage quota.",
                        "The recorder could not verify the exported clip; no successful save was reported.",
                        i18n::tr_for_language(i18n::Lang::SimplifiedChinese,"Rebuilding game audio. Saving needs a new complete 30-second window."),
                        i18n::tr_for_language(i18n::Lang::French,"Rebuilding game audio. Saving needs a new complete 30-second window."),
                        i18n::tr_for_language(i18n::Lang::SimplifiedChinese,"Game audio output changed. Restore it and review recording again, or choose video only."),
                        i18n::tr_for_language(i18n::Lang::French,"Game audio is muted. Unmute it and review recording again, or choose video only."),
                    ] {
                        let layout = ManageCard::measure(ui.painter(), pos2(10.0, 10.0), width, s, 96.0 * s,
                            "Enregistrement de parties", status, "Existing recordings remain on this device.",
                            "Gérer les enregistrements de parties", FontId::proportional(18.0 * s),
                            FontId::proportional(15.0 * s));
                        let heading = Rect::from_min_size(layout.heading_at, layout.heading.size());
                        let note = Rect::from_min_size(layout.status_at, layout.status.size());
                        let hint = Rect::from_min_size(layout.hint_at, layout.hint.size());
                        for (rect, text) in [(heading, &layout.heading), (note, &layout.status), (hint, &layout.hint)] {
                            assert!(layout.card.expand(0.5).contains_rect(rect));
                            assert!(!rect.intersects(layout.button));
                            assert!(!text.elided);
                        }
                        assert_eq!(layout.status.job.text, status);
                        assert!(layout.button.width() >= 44.0 && layout.button.height() >= 44.0);
                        assert!(layout.card.contains_rect(layout.button));
                        assert!(layout.action.size().x <= layout.button.width() + 0.5);
                        assert!(layout.action.size().y <= layout.button.height());
                        assert!(!layout.button.contains(note.center()));
                        let viewport = layout.card.with_max_y(layout.button.center().y);
                        assert!(!viewport.contains_rect(layout.button));
                        if width == 500.0 {
                            assert_eq!(layout.button.top() > hint.bottom(), s == 1.5);
                        }
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    fn idle_control()->RecordingControlSnapshot {
        RecordingControlSnapshot{mode:RecordingMode::Off,state:None,reviewing:false,awaiting_return:false,
            review_elsewhere:false,can_review:false,can_save:false,sealed_ticket:None,manual_ticket:None,
            savable_ms:None,recent:None,can_revoke:false,elapsed:0,app_id:None}
    }

    #[test]
    fn w52_quiet_recording_summary_never_hides_a_real_session_or_feedback() {
        let check=|control:&RecordingControlSnapshot,local_review| {
            let authority=RecordingSettingsAuthority::from_control(3,None,None,None,None,control);
            no_session(control,&authority,local_review)
        };
        assert!(check(&idle_control(),false));
        assert!(!check(&idle_control(),true));
        for state in [RecordingState::Recording{started_unix_secs:1,app_id:Some(42)},RecordingState::Saving,
            RecordingState::Unavailable{reason:"fixture unknown"}] {
            let mut control=idle_control();control.state=Some(state);
            assert!(!check(&control,false));
        }
        for modify in [
            (|control:&mut RecordingControlSnapshot|control.mode=RecordingMode::Manual) as fn(&mut RecordingControlSnapshot),
            |control|control.reviewing=true, |control|control.awaiting_return=true,
            |control|control.review_elsewhere=true,|control|control.can_review=true,
            |control|control.can_save=true,|control|control.can_revoke=true,
            |control|control.manual_ticket=Some(1),|control|control.savable_ms=Some(10),
            |control|control.recent=Some(RecentRecordingState::Saving),
            |control|control.recent=Some(RecentRecordingState::Saved{duration_ms:3000}),
            |control|control.app_id=Some(42),|control|control.elapsed=1,
        ] {
            let mut control=idle_control();modify(&mut control);
            assert!(!check(&control,false));
        }
        let control=idle_control();
        let scope=recording::RecordingScope{account:7,app_id:42,session:9,output:"fixture".into()};
        let authority=RecordingSettingsAuthority::from_control(3,Some((7,42,9)),None,Some(scope),Some(std::time::Instant::now()),&control);
        assert!(!no_session(&control,&authority,false),"sealed target survives even with no visible control state");
    }

    #[test]
    fn w52_recording_off_usage_and_receipt_are_real_current_and_not_fake_zero() {
        let measured=Usage::from_snapshot(Some(Ok(RecordingUsage{saved_count:3,saved_bytes:4096,ring_bytes:1024})));
        assert_eq!(measured.value,recording::format_size_bytes(5120));
        assert!(measured.detail.as_ref().unwrap().contains('3'));
        let loading=Usage::from_snapshot(None);
        let failed=Usage::from_snapshot(Some(Err("Unable to read local recording usage")));
        assert!(loading.detail.is_none()&&failed.detail.is_none());
        let zero = Usage::from_snapshot(Some(Ok(RecordingUsage {
            saved_count: 0, saved_bytes: 0, ring_bytes: 0,
        })));
        assert_eq!(zero.value, recording::format_size_bytes(0));
        assert_eq!(zero.detail.as_deref(), Some(format!("{}: 0", t!("Saved recordings")).as_str()));
        assert_ne!(loading.value,recording::format_size_bytes(0));
        assert_ne!(failed.value,recording::format_size_bytes(0));
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key=RecordingSettingsButton::Manage.scoped_key(11);
        let earlier=RecordingSettingsButton::Manage.scoped_key(10);
        let mut output = ctx.run_ui(Default::default(),|ui|{
            publish(ui.ctx(),7,11,Some(measured.clone()));
            assert_eq!(current(ui.ctx(),7,&key),Some(measured.clone()));
            assert_eq!(current(ui.ctx(),7,&format!("{key}.disabled")),Some(measured.clone()));
            assert!(current(ui.ctx(),8,&key).is_none());
            assert!(current(ui.ctx(),7,&earlier).is_none());
            publish(ui.ctx(),7,11,None);
            assert!(current(ui.ctx(),7,&key).is_none());
            publish(ui.ctx(),7,11,Some(loading.clone()));
        });
        textures.finish(&mut output);
        let mut output = ctx.run_ui(Default::default(),|ui|{
            assert!(current(ui.ctx(),7,&key).is_none(),"old receipt not repainted");
            publish(ui.ctx(),7,11,Some(failed.clone()));
            assert_eq!(current(ui.ctx(),7,&key),Some(failed.clone()));
            publish(ui.ctx(),7,11,Some(zero.clone()));
            assert_eq!(current(ui.ctx(),7,&key),Some(zero.clone()));
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_recording_summary_layout_keeps_complete_copy_separate_button_and_scroll_target() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let texts=[
            ("Background recording is off","Existing recordings remain on this device.","Current total usage","Manage recordings"),
            ("后台录制已关闭","现有录像仍保留在此设备上。","当前总使用量","管理录像"),
            ("Enregistrement en arrière-plan désactivé","Les enregistrements existants restent sur cet appareil.","Utilisation totale actuelle","Gérer les enregistrements"),
            ("Hintergrundaufzeichnung deaktiviert","Vorhandene Aufzeichnungen bleiben auf diesem Gerät.","Aktuelle Gesamtauslastung","Aufzeichnungen verwalten"),
            ("Фоновая запись отключена","Существующие записи остаются на этом устройстве.","Текущее использование","Управление записями"),
        ];
        let mut output = ctx.run_ui(Default::default(),|ui|{
            for u in [1.,1.25,1.42,1.5] {
                for width in [320.*u,604.*u,1007.*u] {
                    for (title,note,usage_title,action) in texts {
                        for usage in [Usage::from_snapshot(None),Usage::from_snapshot(Some(Err("Unable to read local recording usage"))),
                            Usage::from_snapshot(Some(Ok(RecordingUsage{saved_bytes:123456,ring_bytes:1234,saved_count:42})))] {
                            let layout=Layout::measure_text(ui.painter(),pos2(16.,20.),width,u,title,note,usage_title,&usage,action,
                                Some("Available in the launcher"),FontId::proportional(16.*u),FontId::proportional(14.*u));
                            assert!(layout.card.contains_rect(layout.icon)&&layout.card.contains_rect(layout.button));
                            assert!(layout.button.height()>=crate::bigpicture::paint::MIN_HIT_TARGET_PX);
                            assert_eq!(layout.blocks[0].galley.job.text,title);
                            assert_eq!(layout.blocks[1].galley.job.text,note);
                            assert_eq!(layout.blocks[2].galley.job.text,usage_title);
                            assert_eq!(layout.blocks[3].galley.job.text,usage.value);
                            assert_eq!(layout.action.job.text,action);
                            assert!(!layout.action.elided&&layout.action.size().x<=layout.button.width()+1.0
                                && layout.action.size().y<=layout.button.height());
                            for (index,block) in layout.blocks.iter().enumerate() {
                                assert!(!block.galley.elided&&layout.card.contains_rect(block.area)
                                    && !block.area.intersects(layout.button));
                                assert!(block.galley.size().x<=block.area.width()+1.0);
                                for other in &layout.blocks[..index] {assert!(!block.area.intersects(other.area));}
                            }
                            let clip=Rect::from_min_size(layout.card.min,vec2(layout.card.width(),layout.button.top()-layout.card.top()));
                            assert!(!clip.contains_rect(layout.button));
                            assert!(clip.translate(vec2(0.,layout.button.bottom()-clip.bottom())).contains_rect(layout.button));
                            layout.paint_background(ui.painter());
                            layout.paint(ui.painter(),false,true);
                        }
                    }
                }
            }
        });
        textures.finish(&mut output);
    }
}
