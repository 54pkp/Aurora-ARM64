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
            && source.identity == Some(self.identity) && source.rotation == self.rotation
            && (source.phase != Phase::Preview || source.current == Some(self.target))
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
// This is timing evidence, not a policy receipt or an input capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PanelMode {
    physical: Mode,
    rotation: &'static str,
    pixels: (u32, u32),
}
impl PanelMode {
    fn new(physical: Mode, rotation: &str) -> Option<Self> {
        if !valid_exact_output_mode(dock_profile::OutputMode {
            width: physical.width, height: physical.height, mhz: physical.mhz,
        }) {
            return None;
        }
        let rotation = panel_refresh::known_panel_rotation(rotation)?;
        let pixels = panel_refresh::oriented_panel_pixels((physical.width, physical.height), rotation)?;
        Some(Self { physical, rotation, pixels })
    }

    fn guardian(s: &Readback) -> Option<Self> {
        if s.connector != dock_profile::HANDHELD_CONNECTOR || s.generation == 0 { return None; }
        Self::new(s.current?, &s.rotation)
    }

    fn label(self) -> String {
        let (width, height) = self.pixels;
        exact_output_mode_label(dock_profile::OutputMode { width, height, mhz: self.physical.mhz })
    }

    fn note(self, status: &str) -> String {
        let mut note = status.to_owned();
        let Mode { width, height, .. } = self.physical;
        // Only the verified native raster may be labelled "Native".
        // An alternate admitted physical mode retains its own visible size.
        if self.pixels != (width, height)
            && (width, height) == (panel_refresh::ODIN3_NATIVE_WIDTH, panel_refresh::ODIN3_NATIVE_HEIGHT)
        {
            if !note.is_empty() { note.push_str(" · "); }
            note.push_str(&format!("{}: {width} × {height}", t!("Native display resolution")));
        }
        note
    }
}

pub(super) fn passive_mode(context: &GameCapContext) -> Option<PanelMode> {
    // This already-completed read-only observation enforces one powered DSI
    // output, current wake, freshness, and no pending panel change.
    if context.scope != LauncherOutputScope::InternalOnly { return None; }
    let GameCapWitness::Internal { mode: (width, height, mhz), rotation, .. } =
        *context.witness.as_ref()? else { return None; };
    PanelMode::new(Mode { width, height, mhz }, rotation)
}

fn current_label(s: &Readback) -> String {
    PanelMode::guardian(s).map(PanelMode::label).unwrap_or_else(|| t!("Unknown").into())
}

fn choices(s: &Readback, auto: bool) -> Vec<ModeChoice> {
    let mut out = Vec::new();
    if auto && s.admits(ModeChoice::Auto) { out.push(ModeChoice::Auto); }
    out.extend(s.resolutions.iter().copied().map(ModeChoice::Override).filter(|c| s.admits(*c)));
    out
}
fn state_key(s: &Readback, choice: ModeChoice) -> String {
    format!("internal:{}:{:?}:{:?}:{:?}:{:?}:{:?}:{choice:?}:{:?}",
        s.generation,s.ticket,s.phase,s.current,s.rotation,s.choice,s.target_for(choice))
}
fn start(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    scope: Scope, source: &Readback, choice: ModeChoice) {
    if ctx.current_pass_index()!=0 || ctx.will_discard() || review(ctx).is_some()
        || Scope::current(bp,f,ctx,launcher_output_scope(ctx)) != Some(scope)
        || !source.admits(choice) || source.choice == Some(choice) { return; }
    let Some(identity)=source.identity else {return;};
    let Some(target)=source.target_for(choice) else {return;};
    let Some(rotation)=panel_refresh::known_panel_rotation(&source.rotation) else {return;};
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
    let labels: Vec<_> = items.iter().map(|&c| {
        let target = s.target_for(c).and_then(|mode| PanelMode::new(mode,&s.rotation))
            .map(PanelMode::label).unwrap_or_else(|| t!("Unknown").into());
        let label = match c {
            ModeChoice::Auto => format!("{}: {target}", t!("Automatic (preferred mode)")),
            ModeChoice::Override(_) => target,
        };
        (state_key(s,c), label)
    }).collect();
    let source = s.clone();
    keyed_menu_step(labels,chosen,move |bp,f,ctx,change| {
        if let ChoiceChange::Pick(index)=change
            && let Some(&choice)=items.get(index) {
            start(bp,f,ctx,scope,&source,choice);
        }
    })
}
fn dormant(reason: &str) -> Vec<Row> {
    // The real internal-resolution control stays in its native group and
    // keeps its focus identity even when no authoritative mode policy is
    // available. False is only the unselected locked switch appearance,
    // never a readback of Override/Off or a saved preference. The standard
    // disabled-row route reports this reason, not an actionable mode intent.
    // Act is required by Row::Toggle; provide no captured state or backend
    // effect even if a caller were to bypass the ordinary disabled guard.
    vec![toggle_enabled(AUTO, t!("Automatically Set Resolution"), reason,
        false, false, act(|_, _, _| {}))]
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
fn locked_rows(reason: &str, mode: Option<PanelMode>) -> Vec<Row> {
    let mut rows = dormant(reason);
    if let Some(mode) = mode {
        rows.push(choice(MODE,t!("Resolution"),&mode.note(t!("Unavailable")),mode.label(),
            true,true,step_act(|_,_,_,_|{})));
    }
    rows
}
fn guarded_rows(view: &GuardView, scope: Scope, passive: Option<PanelMode>) -> Vec<Row> {
    if view.access == GuardAccess::Observed && view.readback.ready() {
        // Independent same-scope readback can contradict a still-fresh guardian
        // receipt during transform, mode or output re-enumeration. Keep the
        // timing read-only until both agree; a passive mode confers no control.
        if passive.is_some_and(|mode| Some(mode) != PanelMode::guardian(&view.readback)) {
            return locked_rows(unavailable_reason(GuardAccess::ReadbackUnavailable), passive);
        }
        return idle_rows(&view.readback, scope);
    }
    // During a pending or competing review the guardian can hold a raw old
    // receipt. Prefer fresh passive timing, never its policy or authority.
    let mode = if view.access == GuardAccess::ReadbackUnavailable {
        passive.or_else(|| PanelMode::guardian(&view.readback))
    } else { passive };
    locked_rows(unavailable_reason(view.access), mode)
}
fn idle_rows(s: &Readback, scope: Scope) -> Vec<Row> {
    if !s.ready() {
        return locked_rows(t!("Readback unavailable"), None);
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
            toggle_enabled(AUTO,t!("Automatically Set Resolution"),note,false,s.admits(ModeChoice::Auto),
                act(move |bp,f,ctx| start(bp,f,ctx,scope,&source,ModeChoice::Auto)))
        }
        // The genuine owner has not observed an explicit policy yet. Do not
        // translate unknown into an Off switch. Offer explicit native choices.
        None => choice(AUTO,t!("Automatically Set Resolution"),note,t!("Not selected").into(),
            false,false,step(s,scope,true)),
    };
    let mode_note = PanelMode::guardian(s).map_or_else(|| note.to_owned(), |mode| mode.note(note));
    let locked = !choices(s,true).iter().any(|&candidate| Some(candidate) != s.choice);
    let resolution = choice(MODE,t!("Resolution"),&mode_note,current_label(s),
        locked,locked,step(s,scope,true));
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

pub(super) fn rows(bp: &mut BigPicture,f: &mut Frame,ctx: &egui::Context,output:LauncherOutputScope,
    passive: Option<PanelMode>) -> Vec<Row> {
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
    let Some(scope)=scope else{return locked_rows(t!("Not verified for this session"),passive);};
    if !crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx) {return Vec::new();}
    let view=backend::guard_view();
    if let Some(delay)=view.access.repaint_after() {ctx.request_repaint_after(delay);}
    guarded_rows(&view,scope,passive)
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
    // Exercise the actual common Settings action router with the newly
    // projected native row. A/B/touch geometry belongs to the existing
    // renderer; no fake Frame, guardian request, or real device is needed.
    fn assert_locked_auto(row: Row, reason: &str, activated: bool) {
        let Row::Toggle { key, label, note, on, enabled, act } = row else {
            panic!("missing native Auto Resolution toggle");
        };
        assert_eq!(key, AUTO);
        assert_eq!(label, t!("Automatically Set Resolution"));
        assert_eq!(row_id(&key), row_id(AUTO));
        assert_eq!(note, reason);
        assert!(!note.is_empty());
        assert!(!on && !enabled); // display-only disabled, never an Off receipt
        let mut picked = None;
        let mut actions = Vec::new();
        route_settings_action(&mut picked, &mut actions, activated,
            (!enabled).then_some(note.as_str()), act);
        assert!(picked.is_none());
        if activated {
            assert!(matches!(&actions[..], [Action::Toast(text)] if text == reason));
        } else {
            assert!(actions.is_empty());
        }
    }
    #[test]
    fn w52_internal_resolution_native_rows_unknown_and_single_actual_geometry() {
        let mut s=fixture();
        assert_eq!(current_label(&s),"1920 × 1080 @ 120.000 Hz");
        assert_eq!(choices(&s,true),vec![ModeChoice::Auto,ModeChoice::Override(s.current.unwrap().into())]);
        let rows=idle_rows(&s,scope());
        assert!(matches!(&rows[0],Row::Choice{key,value,at_start:false,at_end:false,step,..}
            if key==AUTO && value==t!("Not selected") && step.menu.as_ref()
                .is_some_and(|menu| menu.selected.is_none() && menu.entries.len()==2)));
        assert!(matches!(&rows[1],Row::Choice{key,..} if key==MODE));
        s.choice=Some(ModeChoice::Auto);
        let rows=idle_rows(&s,scope());
        assert!(matches!(&rows[0],Row::Toggle{key,on:true,enabled:true,..} if key==AUTO));
        s.connector="HDMI-A-1".into();
        let mut rows=idle_rows(&s,scope());
        assert_eq!(rows.len(),1);
        assert_locked_auto(rows.remove(0),t!("Readback unavailable"),true);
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
            for activated in [false,true] {
                let mut rows=guarded_rows(&view,scope(),None);
                assert_eq!(rows.len(),1);
                assert_locked_auto(rows.remove(0),reason,activated);
            }
            assert_eq!(view.access.repaint_after(), polls.then_some(std::time::Duration::from_millis(200)));
        }
        let view=GuardView { access:GuardAccess::Observed, readback:s.clone() };
        let rows=guarded_rows(&view,scope(),None);
        assert!(matches!(&rows[0],Row::Choice{key,value,step,at_start:false,at_end:false,..}
            if key==AUTO && value==t!("Not selected") && step.menu.as_ref()
                .is_some_and(|menu| menu.selected.is_none() && menu.entries.len()==2)));
        assert_eq!(view.readback.choice,None);
        assert!(view.access.repaint_after().is_none());
        let mut known=s;
        known.choice=Some(ModeChoice::Auto);
        let view=GuardView { access:GuardAccess::Observed, readback:known.clone() };
        assert!(matches!(&guarded_rows(&view,scope(),None)[0],Row::Toggle{key,on:true,enabled:true,..} if key==AUTO));
        let mut overridden=known.clone();
        overridden.choice=Some(ModeChoice::Override(overridden.current.unwrap().into()));
        let view=GuardView { access:GuardAccess::Observed, readback:overridden };
        assert!(matches!(&guarded_rows(&view,scope(),None)[0],Row::Toggle{key,on:false,enabled:true,..} if key==AUTO));
        // A competing/preview receipt can retain its actual geometry, but
        // its cached Auto policy is not the current editable state and
        // no Confirm or active Auto action may emerge from this idle view.
        known.ticket=Some(12);known.phase=Phase::Preview;
        let passive=PanelMode::guardian(&known);
        let view=GuardView { access:GuardAccess::Busy, readback:known };
        let mut rows=guarded_rows(&view,scope(),passive);
        assert_eq!(rows.len(),2);
        assert!(matches!(&rows[1],Row::Choice{key,note,at_start:true,at_end:true,step,..}
            if key==MODE && note.starts_with(t!("Unavailable")) && step.menu.is_none()));
        assert_locked_auto(rows.remove(0),t!("Busy, try again"),true);
        assert_eq!(view.access.repaint_after(),Some(std::time::Duration::from_millis(200)));
    }

    #[test]
    fn w52_internal_auto_guard_card_keeps_identity_and_never_writes_stale_policy() {
        let mut stale=fixture();
        stale.choice=Some(ModeChoice::Auto);
        let before=state_key(&stale,ModeChoice::Auto);
        // No current scope: same native row ID, explicit reason, no Act
        // selected. This is the real fallback used by rows() before polling.
        assert_locked_auto(dormant(t!("Not verified for this session")).remove(0),
            t!("Not verified for this session"),true);
        for access in [GuardAccess::NoChannel,GuardAccess::Disconnected,GuardAccess::Busy,
            GuardAccess::Waiting,GuardAccess::ReadbackUnavailable] {
            let view=GuardView { access, readback:stale.clone() };
            let mut rows=guarded_rows(&view,scope(),PanelMode::guardian(&stale));
            assert_eq!(rows.len(),2);
            assert!(matches!(&rows[1],Row::Choice{key,at_start:true,at_end:true,step,..}
                if key==MODE && step.menu.is_none()));
            assert_locked_auto(rows.remove(0),unavailable_reason(access),true);
        }
        // A changed generation cannot preserve a previously observed
        // choice. Only a newly ready actual receipt recovers interaction.
        let mut invalid=stale.clone();
        invalid.generation=0;
        let view=GuardView{access:GuardAccess::Observed,readback:invalid};
        let mut rows=guarded_rows(&view,scope(),None);
        assert_eq!(rows.len(),1);
        assert_locked_auto(rows.remove(0),t!("Readback unavailable"),true);
        let mut current=stale.clone();
        current.generation+=1;
        // Compare the same choice/current mode/rotation, changing only
        // generation. The old selector identity is no longer valid.
        assert_ne!(state_key(&current,ModeChoice::Auto),before);
        current.choice=None;
        assert_eq!(current.choice,None);
        let view=GuardView{access:GuardAccess::Observed,readback:current.clone()};
        let rows=guarded_rows(&view,scope(),None);
        assert!(matches!(&rows[0],Row::Choice{key,value,step,..}
            if key==AUTO && value==t!("Not selected") && step.menu.as_ref()
                .is_some_and(|m| m.selected.is_none() && m.entries.len()==2)));
        for policy in [ModeChoice::Auto,ModeChoice::Override(current.current.unwrap().into())] {
            current.choice=Some(policy);
            let view=GuardView{access:GuardAccess::Observed,readback:current.clone()};
            let Row::Toggle{key,note,on,enabled,act,..}=guarded_rows(&view,scope(),None).remove(0) else {
                panic!("ready policy did not recover native Auto toggle");
            };
            assert_eq!(key,AUTO);
            assert_eq!(on,policy==ModeChoice::Auto);
            assert!(note.is_empty() && enabled);
            let mut selected=None;
            let mut actions=Vec::new();
            route_settings_action(&mut selected,&mut actions,true,
                (!enabled).then_some(note.as_str()),act);
            // Real active route is recoverable, but do not execute it:
            // the actual backend begin/readback/preview fences are unchanged.
            assert!(selected.is_some() && actions.is_empty());
        }
    }

    #[test]
    fn w52_internal_passive_timing_is_read_only_across_guard_loss_and_recovery() {
        let mut source = fixture();
        source.current.as_mut().unwrap().mhz = 60_090;
        let cache = OutputCache {
            at: Some(Instant::now()), began: Some(Instant::now()), wake_epoch: 1,
            outputs: display_ergonomics::live_output::parse(&serde_json::json!([{
                "name":"DSI-1","active":true,"power":true,"transform":"90",
                "current_mode":{"width":1080,"height":1920,"refresh":60090}
            }])),
            ..OutputCache::default()
        };
        // Keep the observation interval ordered independent of timer resolution.
        let cache = OutputCache { at: cache.began, ..cache };
        let now = Instant::now();
        let timing = passive_mode(&launcher_game_cap_context(Some(&cache),None,now,1,None,false)).unwrap();
        assert_eq!(timing.label(),"1920 \u{00d7} 1080 @ 60.090 Hz");
        assert!(timing.note("").contains("1080 \u{00d7} 1920"));
        for context in [
            launcher_game_cap_context(Some(&cache),None,now,1,None,true),
            launcher_game_cap_context(Some(&cache),None,now,2,None,false),
            launcher_game_cap_context(Some(&cache),None,now+Duration::from_secs(7),1,None,false),
        ] {
            assert!(passive_mode(&context).is_none());
        }
        let mut earlier = fixture();
        earlier.choice = Some(ModeChoice::Auto);
        let previous_key = state_key(&earlier,ModeChoice::Auto);
        for access in [GuardAccess::NoChannel, GuardAccess::Busy, GuardAccess::Waiting, GuardAccess::Disconnected] {
            let view = GuardView { access, readback: earlier.clone() };
            // An old guard receipt cannot carry its policy or timing through
            // a busy/lost transport with no valid independent readback.
            let mut absent = guarded_rows(&view,scope(),None);
            assert_eq!(absent.len(),1);
            assert_locked_auto(absent.remove(0),unavailable_reason(access),true);
            let mut rows = guarded_rows(&view,scope(),Some(timing));
            assert_locked_auto(rows.remove(0),unavailable_reason(access),true);
            assert!(matches!(&rows[..],[Row::Choice{key,value,at_start:true,at_end:true,step,..}]
                if key==MODE && value=="1920 \u{00d7} 1080 @ 60.090 Hz" && step.menu.is_none()));
        }

        source.generation += 1;
        let native = source.current.unwrap();
        let preferred = Resolution { width: 720, height: 1280 };
        source.resolutions = vec![native.into(),preferred];
        source.preferred = Some(preferred);
        let view = GuardView { access: GuardAccess::Observed, readback: source.clone() };
        let rows = guarded_rows(&view,scope(),Some(timing));
        assert!(matches!(&rows[1],Row::Choice{value,step,..}
            if value=="1920 \u{00d7} 1080 @ 60.090 Hz"
                && step.menu.as_ref().is_some_and(|m|m.selected.is_none()
                    && m.entries[0].1.contains("1280 \u{00d7} 720 @ 60.090 Hz")
                    && m.entries[0].0!=m.entries[2].0
                    && m.entries[0].0!=previous_key)));
        // A passive timing at the same pixel size is not a policy selection;
        // a guardian refresh-only update changes the displayed timing and keys.
        source.current.as_mut().unwrap().mhz = 120_088;
        assert_eq!(current_label(&source),"1920 \u{00d7} 1080 @ 120.088 Hz");
        assert_ne!(state_key(&source,ModeChoice::Auto),state_key(&view.readback,ModeChoice::Auto));
    }

    #[test]
    fn w52_m27i_managed_resolution_readback_fences_conflicting_rotation_and_generation() {
        let mut old = fixture();
        let physical = old.current.unwrap();
        let smaller = Resolution { width: 720, height: 1280 };
        old.resolutions.push(smaller);
        old.choice = Some(ModeChoice::Auto);
        let rotated = PanelMode::new(physical, "90").unwrap();
        let unrotated = PanelMode::new(physical, "normal").unwrap();
        assert_eq!(rotated.label(), "1920 × 1080 @ 120.000 Hz");
        assert_eq!(unrotated.label(), "1080 × 1920 @ 120.000 Hz");
        assert!(!PanelMode::new(Mode {width: 720, height: 1280, mhz: 120_000}, "90")
            .unwrap().note("").contains(t!("Native display resolution")));
        let view = |s: Readback| GuardView {access: GuardAccess::Observed, readback: s};
        let rows = guarded_rows(&view(old.clone()), scope(), Some(rotated));
        assert!(matches!(&rows[0], Row::Toggle {key, on: true, enabled: true,..} if key == AUTO));
        assert!(matches!(&rows[1], Row::Choice {step,..} if step.menu.as_ref()
            .is_some_and(|menu| menu.entries.iter().any(|item| item.1 == "1280 × 720 @ 120.000 Hz"))));

        let mut rows = guarded_rows(&view(old.clone()), scope(), Some(unrotated));
        assert_locked_auto(rows.remove(0), t!("Readback unavailable"), true);
        assert!(matches!(&rows[..], [Row::Choice {value, at_start: true, at_end: true, step,..}]
            if value == "1080 × 1920 @ 120.000 Hz" && step.menu.is_none()));

        // A re-enumerated head can present different rotation and choices.
        // An old Auto preference cannot appear active without a new receipt.
        let mut new = old.clone();
        new.generation += 1;
        new.choice = None;
        new.rotation = "normal".into();
        new.identity = Some([4;32]);
        new.resolutions = vec![physical.into()];
        assert_ne!(state_key(&old, ModeChoice::Auto), state_key(&new, ModeChoice::Auto));
        let rows = guarded_rows(&view(new), scope(), Some(unrotated));
        assert!(matches!(&rows[0], Row::Choice {key, value, step,..}
            if key == AUTO && value == t!("Not selected") && step.menu.as_ref()
                .is_some_and(|menu| menu.selected.is_none() && menu.entries.len() == 2)));
    }

    #[test]
    fn w52_internal_auto_locked_card_uses_actual_display_scope_projection() {
        for output in [LauncherOutputScope::InternalOnly,LauncherOutputScope::External,LauncherOutputScope::Unknown] {
            let view=GuardView{access:GuardAccess::NoChannel,readback:Readback::unavailable("synthetic")};
            let mut input=guarded_rows(&view,scope(),None);
            input.push(choice("disp-max-game-resolution",t!("Resolution"),"",String::new(),
                true,true,step_act(|_,_,_,_|{})));
            let actual=steam_launcher_display_rows(input,
                choice("disp-acc-text-scale","","","100%".into(),true,true,step_act(|_,_,_,_|{})),
                false,true,SettingsState::default().color_edit_witness(),0,5,7,output,false);
            let auto=actual.iter().position(|row|matches!(row,Row::Toggle{key,..} if key==AUTO));
            let cap=actual.iter().position(|row|matches!(row,Row::Choice{key,..} if key=="disp-max-game-resolution")).unwrap();
            if output==LauncherOutputScope::InternalOnly {
                let auto=auto.unwrap();
                let color=actual.iter().position(|row| matches!(row,Row::Button{key,..}
                    if key==DISPLAY_COLOR_DISCLOSURE)).unwrap();
                assert!(color<auto && auto<cap);
                assert!(matches!(&actual[auto],Row::Toggle{on:false,enabled:false,note,..}
                    if note==t!("No managed display control")));
            } else {assert!(auto.is_none());}
        }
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
                false,true,SettingsState::default().color_edit_witness(),0,5,7,output,false);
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
        s.ticket=Some(11);s.rotation="270".into();assert!(!r.deliberate(Some(scope()),&s,11));
        s.rotation="90".into();s.identity=Some([4;32]);assert!(!r.deliberate(Some(scope()),&s,11));
        s.identity=Some([3;32]);s.current.as_mut().unwrap().width=720;
        assert!(!r.deliberate(Some(scope()),&s,11));
    }
}
