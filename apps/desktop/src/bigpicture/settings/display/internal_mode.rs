//! Native SteamGameMode internal resolution rows. The authenticated guardian
//! owns the actual modes and reversible transaction; no local mode command.
use super::*;
use crate::odin_sway::output_mode::{Mode, Phase, internal::{self as backend, Choice as ModeChoice, GuardAccess, GuardView, Readback, Resolution}};

mod preference;

const AUTO: &str = "disp-internal-auto-resolution";
const MODE: &str = "disp-internal-resolution";
const KEEP: &str = "disp-internal-resolution-confirm";
const CANCEL: &str = "disp-internal-resolution-cancel";
fn key() -> Id { Id::unique("aurora-internal-resolution-review") }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope { visit: u64, wake: u64, owner: u64, login: u64, viewport: egui::ViewportId }
impl Scope {
    fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context, output: LauncherOutputScope) -> Option<Self> {
        (output == LauncherOutputScope::InternalOnly && eligible_for_display_mode_action(bp, f, ctx))
            .then_some(Self { visit: bp.page_focus_epoch, wake: current_wake_epoch(),
                owner: f.app.state.steam_id, login: f.app.state.launch_epoch, viewport: ctx.viewport_id() })
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct ReviewUi {
    scope: Scope, generation: u64, ticket: u64, choice: ModeChoice,
    identity: [u8;32], target: Mode, rotation: &'static str,
    last_frame: u64, preview_frame: Option<u64>, keep_at: std::time::Instant,
    decision: Option<bool>,
}
impl ReviewUi {
    fn matches(&self, scope: Option<Scope>, source: &Readback, frame: u64) -> bool {
        scope == Some(self.scope) && frame.saturating_sub(self.last_frame) <= 1
            && source.generation == self.generation && source.ticket == Some(self.ticket) && source.armed()
    }
    fn deliberate(&self, scope: Option<Scope>, source: &Readback, frame: u64) -> bool {
        self.matches(scope, source, frame) && self.decision.is_none()
            && source.phase == Phase::Preview && source.remaining_ms != 0
            && self.preview_frame.is_some_and(|painted| frame > painted)
    }
}
fn review(ctx: &egui::Context) -> Option<ReviewUi> { ctx.data(|d| d.get_temp(key())) }
fn store_review(ctx: &egui::Context, review: ReviewUi) { ctx.data_mut(|d| d.insert_temp(key(), review)); }
fn remove_review(ctx: &egui::Context) { ctx.data_mut(|d| d.remove::<ReviewUi>(key())); }
fn row_id(key:&str)->Id {Id::unique(("bp-set-row",DISPLAY,key))}
fn review_focus(bp:&BigPicture)->bool {
    bp.focus.current.is_some_and(|id| id==row_id(CANCEL)||id==row_id(KEEP))
}
fn focus_row(bp: &mut BigPicture, key: &str) {
    let row = row_id(key);
    if bp.focus.current != Some(row) { bp.settings.last_row_index = None; }
    bp.focus.redirect_direction(row);
    bp.settings.last_focus = Some(row);
    bp.settings.rows_paused = None;
}
fn known_rotation(s:&str)->Option<&'static str> {
    match s {"normal"=>Some("normal"),"90"=>Some("90"),"180"=>Some("180"),"270"=>Some("270"),
        "flipped"=>Some("flipped"),"flipped-90"=>Some("flipped-90"),"flipped-180"=>Some("flipped-180"),
        "flipped-270"=>Some("flipped-270"),_=>None}
}
fn mode_label(r: Resolution, rotation: &str) -> String {
    let (w,h) = match rotation { "90" | "270" | "flipped-90" | "flipped-270" => (r.height,r.width),
        _ => (r.width,r.height) };
    format!("{w} × {h}")
}
fn current_label(s: &Readback) -> String {
    s.current.map(|m| mode_label(m.into(),&s.rotation)).unwrap_or_else(|| t!("Unknown").into())
}
fn choices(s: &Readback, auto: bool) -> Vec<ModeChoice> {
    let mut out = Vec::new();
    if auto && s.admits(ModeChoice::Auto) { out.push(ModeChoice::Auto); }
    out.extend(s.resolutions.iter().copied().map(ModeChoice::Override).filter(|c| s.admits(*c)));
    out
}
fn state_key(s: &Readback, choice: ModeChoice) -> String {
    format!("internal:{}:{:?}:{:?}:{:?}:{:?}:{choice:?}",s.generation,s.ticket,s.current,s.rotation,s.choice)
}
fn start(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    scope: Scope, source: &Readback, choice: ModeChoice) {
    if ctx.current_pass_index()!=0 || ctx.will_discard() || review(ctx).is_some()
        || Scope::current(bp,f,ctx,launcher_output_scope(ctx)) != Some(scope)
        || !source.admits(choice) || source.choice == Some(choice) { return; }
    let Some(identity)=source.identity else {return;};
    let Some(current)=source.current else {return;};
    let Some(resolution)= (match choice {
        ModeChoice::Auto=>source.preferred,
        ModeChoice::Override(r)=>Some(r),
    }) else {return;};
    let Some(rotation)=known_rotation(&source.rotation) else {return;};
    let target=Mode{width:resolution.width,height:resolution.height,mhz:current.mhz};
    if let Ok(ticket) = backend::begin(source,choice) {
        store_review(ctx, ReviewUi { scope,generation:source.generation,ticket,choice,identity,target,rotation,
            last_frame:ctx.cumulative_frame_nr(),preview_frame:None,
            keep_at:std::time::Instant::now(),decision:None });
        ctx.request_repaint();
    } else {
        f.actions.push(Action::Toast(t!("Could not save display settings.").into()));
    }
}
fn step(s: &Readback, scope: Scope, include_auto: bool) -> StepAct {
    let items = choices(s,include_auto);
    let chosen = items.iter().position(|c| Some(*c)==s.choice);
    let labels: Vec<_> = items.iter().map(|c| (state_key(s,*c), match c {
        ModeChoice::Auto => t!("Automatic (preferred mode)").into(),
        ModeChoice::Override(r) => mode_label(*r,&s.rotation),
    })).collect();
    let source = s.clone();
    keyed_menu_step(labels,chosen,move |bp,f,ctx,change| {
        if let ChoiceChange::Pick(index)=change
            && let Some(&choice)=items.get(index) {
            start(bp,f,ctx,scope,&source,choice);
        }
    })
}
fn dormant(reason: &str) -> Vec<Row> {
    vec![Row::Info { label:t!("Automatically Set Resolution").into(),value:reason.into() }]
}
fn unavailable_reason(access: GuardAccess) -> &'static str {
    match access {
        GuardAccess::NoChannel => t!("No managed display control"),
        GuardAccess::Disconnected => t!("Display control disconnected"),
        GuardAccess::Busy => t!("Busy, try again"),
        GuardAccess::Waiting => t!("Waiting for output guardian"),
        GuardAccess::ReadbackUnavailable | GuardAccess::Observed => t!("Readback unavailable"),
    }
}
fn guarded_rows(view: &GuardView, scope: Scope) -> Vec<Row> {
    if view.access == GuardAccess::Observed { return idle_rows(&view.readback, scope); }
    let s = &view.readback;
    let mut rows = dormant(unavailable_reason(view.access));
    // Only exact, active native DSI geometry may remain visible while its
    // policy is not actionable. Never turn missing authority into a choice.
    if s.connector=="DSI-1" && s.generation!=0 && s.current.is_some() && known_rotation(&s.rotation).is_some() {
        rows.push(choice(MODE,t!("Resolution"),t!("Unavailable"),current_label(s),true,true,step_act(|_,_,_,_|{})));
    }
    rows
}
fn idle_rows(s: &Readback, scope: Scope) -> Vec<Row> {
    if !s.ready() {
        let mut rows=dormant(t!("Readback unavailable"));
        if s.connector=="DSI-1" && s.generation!=0 && s.current.is_some() && known_rotation(&s.rotation).is_some() {
            rows.push(choice(MODE,t!("Resolution"),t!("Unavailable"),current_label(s),true,true,step_act(|_,_,_,_|{})));
        }
        return rows;
    }
    let note = if s.choice.is_some() { "" } else { t!("Not verified") };
    let auto = match s.choice {
        Some(ModeChoice::Auto) => {
            let source = s.clone();
            toggle_enabled(AUTO,t!("Automatically Set Resolution"),note,true,
                !choices(s,false).is_empty(),act(move |bp,f,ctx| {
                    if Scope::current(bp,f,ctx,launcher_output_scope(ctx))!=Some(scope)
                        || review(ctx).is_some() || backend::snapshot()!=source {return;}
                    let id=Id::unique(("bp-set-row",DISPLAY,MODE));
                    route_listed_setting_row(bp,ctx,id,t!("Resolution"),&current_label(&source),true,true,step(&source,scope,false));
                }))
        }
        Some(ModeChoice::Override(_)) => {
            let source=s.clone();
            toggle_enabled(AUTO,t!("Automatically Set Resolution"),note,false,s.preferred.is_some(),
                act(move |bp,f,ctx| start(bp,f,ctx,scope,&source,ModeChoice::Auto)))
        }
        // The genuine owner has not observed an explicit policy yet. Do not
        // translate unknown into an Off switch. Offer explicit native choices.
        None => choice(AUTO,t!("Automatically Set Resolution"),note,t!("Not selected").into(),
            false,false,step(s,scope,true)),
    };
    let resolution = choice(MODE,t!("Resolution"),note,current_label(s),
        choices(s,true).is_empty(),choices(s,true).is_empty(),step(s,scope,true));
    vec![auto,resolution]
}
fn preview_rows(s: &Readback, r: ReviewUi) -> Vec<Row> {
    let label=format!("{} · {}",current_label(s),t!("Not saved"));
    let mut rows=vec![choice(MODE,t!("Resolution"),"",label,true,true,step_act(|_,_,_,_|{}))];
    if r.decision.is_none() && s.phase==Phase::Preview && s.remaining_ms!=0 {
        // Native Cancel is first/default. Confirm cannot consume the same A
        // that opened a selector, nor a stale painted row on another visit.
        rows.push(action_row(CANCEL,icons::X,t!("Cancel preview"),act(move |bp,f,ctx| {
            decide(bp,f,ctx,r,false);
        })));
        rows.push(action_row(KEEP,icons::CHECK,t!("Confirm"),act(move |bp,f,ctx| {
            decide(bp,f,ctx,r,true);
        })));
    }
    rows
}
fn decide(bp: &mut BigPicture,f: &mut Frame,ctx: &egui::Context,painted: ReviewUi,keep:bool) {
    if ctx.current_pass_index()!=0 || ctx.will_discard() { return; }
    let Some(mut current)=review(ctx) else{return;};
    let source=backend::snapshot();
    let scope=Scope::current(bp,f,ctx,launcher_output_scope(ctx));
    if current.scope != painted.scope || current.generation != painted.generation || current.ticket != painted.ticket
        || !review_focus(bp) || !current.deliberate(scope,&source,ctx.cumulative_frame_nr()) {return;}
    let result=if keep { backend::confirm(current.generation,current.ticket) }
        else { backend::cancel(current.generation,current.ticket) };
    if result.is_ok() {
        current.decision=Some(keep);
        store_review(ctx,current);
    } else { f.actions.push(Action::Toast(t!("Could not save display settings.").into())); }
    ctx.request_repaint();
}

pub(super) fn rows(bp: &mut BigPicture,f: &mut Frame,ctx: &egui::Context,output:LauncherOutputScope) -> Vec<Row> {
    let scope=Scope::current(bp,f,ctx,output);
    let frame=ctx.cumulative_frame_nr();
    if let Some(mut r)=review(ctx) {
        let s=backend::snapshot();
        if s.ticket==Some(r.ticket) && !s.armed() {
            if scope==Some(r.scope) && (ctx.current_pass_index()!=0 || ctx.will_discard()) {
                // A discarded pass cannot spend the terminal save receipt.
                ctx.request_repaint();
                return preview_rows(&s,r);
            }
            remove_review(ctx);
            if scope==Some(r.scope) && ctx.current_pass_index()==0 && !ctx.will_discard() {
                focus_row(bp,MODE);
                if r.decision==Some(true) {
                    // Only the exact new guardian-confirmed generation and
                    // current physical readback qualify for the private record.
                    // Never read/apply this file on launch or infer live state from it.
                    if preference::confirmed(&r,&s).is_none_or(|record| preference::persist(&record,|| {
                        Scope::current(bp,f,ctx,output)==Some(r.scope)
                            && preference::confirmed(&r,&backend::snapshot()).as_ref()==Some(&record)
                    }).is_err()) {
                        f.actions.push(Action::Toast(t!("Could not save display settings.").into()));
                    }
                } else if s.phase==Phase::Failed || s.phase==Phase::Unavailable {
                    f.actions.push(Action::Toast(t!("Could not save display settings.").into()));
                }
            }
        } else if !r.matches(scope,&s,frame)
            || (r.preview_frame.is_some() && r.decision.is_none() && !review_focus(bp)) {
            // Lost focus/visit/wake/owner/output generation, or a missing
            // paint since the prior frame. Revoke exactly the original ticket;
            // guardian also independently expires a missing view heartbeat.
            let _=backend::cancel(r.generation,r.ticket);
            remove_review(ctx);
        } else {
            if ctx.current_pass_index()==0 && !ctx.will_discard() {
                r.last_frame=frame;
                if s.phase==Phase::Preview {
                    if r.preview_frame.is_none() {
                        r.preview_frame=Some(frame);
                        focus_row(bp,CANCEL);
                    }
                    if r.decision.is_none() && std::time::Instant::now()>=r.keep_at {
                        let _=backend::keep(r.generation,r.ticket);
                        r.keep_at=std::time::Instant::now()+std::time::Duration::from_millis(250);
                    }
                }
                store_review(ctx,r);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(180));
            return preview_rows(&s,r);
        }
    }
    if output!=LauncherOutputScope::InternalOnly {return Vec::new();}
    let Some(scope)=scope else{return dormant(t!("Not verified for this session"));};
    if !crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx) {return Vec::new();}
    let view=backend::guard_view();
    if let Some(delay)=view.access.repaint_after() {ctx.request_repaint_after(delay);}
    guarded_rows(&view,scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Readback {
        let m=crate::odin_sway::output_mode::Mode{width:1080,height:1920,mhz:120000};
        Readback{generation:7,connector:"DSI-1".into(),current:Some(m),rotation:"90".into(),identity:Some([3;32]),
            resolutions:vec![m.into()],preferred:Some(m.into()),choice:None,ticket:None,
            phase:Phase::Idle,remaining_ms:0,detail:String::new()}
    }
    fn scope()->Scope {Scope{visit:7,wake:1,owner:2,login:3,viewport:egui::ViewportId::ROOT}}
    #[test]
    fn w52_internal_resolution_native_rows_unknown_and_single_actual_geometry() {
        let mut s=fixture();
        assert_eq!(current_label(&s),"1920 × 1080");
        assert_eq!(choices(&s,true),vec![ModeChoice::Auto,ModeChoice::Override(s.current.unwrap().into())]);
        let rows=idle_rows(&s,scope());
        assert!(matches!(&rows[0],Row::Choice{key,..} if key==AUTO));
        assert!(matches!(&rows[1],Row::Choice{key,..} if key==MODE));
        s.choice=Some(ModeChoice::Auto);
        let rows=idle_rows(&s,scope());
        assert!(matches!(&rows[0],Row::Toggle{key,..} if key==AUTO));
        s.connector="HDMI-A-1".into();
        assert!(matches!(&idle_rows(&s,scope())[..],[Row::Info{..}]));
    }
    #[test]
    fn w52_internal_resolution_guard_rows_are_truthful_and_only_transients_repaint() {
        let s=fixture();
        for (access, reason, polls) in [
            (GuardAccess::NoChannel, t!("No managed display control"), false),
            (GuardAccess::Disconnected, t!("Display control disconnected"), false),
            (GuardAccess::Busy, t!("Busy, try again"), true),
            (GuardAccess::Waiting, t!("Waiting for output guardian"), true),
            (GuardAccess::ReadbackUnavailable, t!("Readback unavailable"), false),
        ] {
            let view=GuardView { access, readback:Readback::unavailable("synthetic") };
            let rows=guarded_rows(&view,scope());
            assert!(matches!(&rows[..],[Row::Info{value,..}] if value==reason));
            assert_eq!(view.access.repaint_after(), polls.then_some(std::time::Duration::from_millis(200)));
        }
        let view=GuardView { access:GuardAccess::Observed, readback:s.clone() };
        let rows=guarded_rows(&view,scope());
        assert!(matches!(&rows[0],Row::Choice{key,value,..} if key==AUTO && value==t!("Not selected")));
        assert_eq!(view.readback.choice,None);
        assert!(view.access.repaint_after().is_none());
        let mut known=s;
        known.choice=Some(ModeChoice::Auto);
        let view=GuardView { access:GuardAccess::Observed, readback:known.clone() };
        assert!(matches!(&guarded_rows(&view,scope())[0],Row::Toggle{key,on:true,..} if key==AUTO));
        let mut overridden=known.clone();
        overridden.choice=Some(ModeChoice::Override(overridden.current.unwrap().into()));
        let view=GuardView { access:GuardAccess::Observed, readback:overridden };
        assert!(matches!(&guarded_rows(&view,scope())[0],Row::Toggle{key,on:false,..} if key==AUTO));
        // A real competing/preview receipt may retain actual geometry, but no
        // Auto toggle or Confirm action is manufactured for the idle view.
        known.ticket=Some(12);known.phase=Phase::Preview;
        let view=GuardView { access:GuardAccess::Busy, readback:known };
        let rows=guarded_rows(&view,scope());
        assert!(matches!(&rows[..],[Row::Info{..},Row::Choice{key,..}] if key==MODE));
        assert_eq!(view.access.repaint_after(),Some(std::time::Duration::from_millis(200)));
    }

    #[test]
    fn w52_internal_resolution_cancel_first_and_exact_later_frame() {
        let mut s=fixture();s.ticket=Some(11);s.phase=Phase::Preview;s.remaining_ms=9000;
        let r=ReviewUi{scope:scope(),generation:7,ticket:11,choice:ModeChoice::Auto,
            identity:[3;32],target:s.current.unwrap(),rotation:"90",
            last_frame:10,preview_frame:Some(10),keep_at:std::time::Instant::now(),decision:None};
        let rows=preview_rows(&s,r);
        assert!(matches!(&rows[1],Row::Button{key,..} if key==CANCEL));
        assert!(matches!(&rows[2],Row::Button{key,..} if key==KEEP));
        // Use the actual launcher projection, not a surrogate UI list.
        // Both native action rows retain their distinct semantic focus keys
        // and Cancel precedes Confirm; external and unknown scopes remove them.
        for output in [LauncherOutputScope::InternalOnly,LauncherOutputScope::External,LauncherOutputScope::Unknown] {
            let mut input=preview_rows(&s,r);
            input.push(choice("disp-max-game-resolution",t!("Resolution"),"",current_label(&s),true,true,step_act(|_,_,_,_|{})));
            let actual=steam_launcher_display_rows(input,
                choice("disp-acc-text-scale","", "", "100%".into(),true,true,step_act(|_,_,_,_|{})),
                false,true,SettingsState::default().color_edit_witness(),0,5,7,2,output,false);
            let cancel=actual.iter().position(|row|matches!(row,Row::Button{key,..} if key==CANCEL));
            let keep=actual.iter().position(|row|matches!(row,Row::Button{key,..} if key==KEEP));
            let cap=actual.iter().position(|row|matches!(row,Row::Choice{key,..} if key=="disp-max-game-resolution")).unwrap();
            if output==LauncherOutputScope::InternalOnly {
                assert!(cancel.unwrap()<keep.unwrap() && keep.unwrap()<cap);
            } else {assert!(cancel.is_none() && keep.is_none());}
        }
        assert_ne!(row_id(CANCEL),row_id(KEEP));

        assert!(!r.deliberate(Some(scope()),&s,10));
        assert!(r.deliberate(Some(scope()),&s,11));
        assert!(!r.deliberate(Some(Scope{wake:2,..scope()}),&s,11));
        assert!(!r.deliberate(Some(Scope{login:9,..scope()}),&s,11));
        assert!(!r.deliberate(None,&s,11));
        assert!(!r.deliberate(Some(scope()),&s,12));
        s.generation=8;assert!(!r.deliberate(Some(scope()),&s,11));
        s.generation=7;s.ticket=Some(12);assert!(!r.deliberate(Some(scope()),&s,11));
    }
}
