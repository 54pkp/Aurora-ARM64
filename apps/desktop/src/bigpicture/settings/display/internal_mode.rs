//! Native SteamGameMode internal resolution rows. The authenticated guardian
//! owns the actual modes and reversible transaction; no local mode command.
use super::*;
use crate::odin_sway::output_mode::{Mode, Phase, internal::{self as backend, Choice as ModeChoice, GuardAccess, GuardView, Readback, Resolution}};

mod preference;

use std::time::{Duration, Instant};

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
    identity: [u8;32], original: Mode, original_choice: Option<ModeChoice>, target: Mode, rotation: &'static str,
    last_frame: u64, preview_frame: Option<u64>, keep_at: std::time::Instant,
    decision: Option<bool>,
}
impl ReviewUi {
    fn matches(&self, scope: Option<Scope>, source: &Readback, frame: u64) -> bool {
        scope == Some(self.scope) && frame.saturating_sub(self.last_frame) <= 1
            && source.generation == self.generation && source.ticket == Some(self.ticket) && source.armed()
            && source.connector == dock_profile::HANDHELD_CONNECTOR
            && source.identity == Some(self.identity) && source.rotation == self.rotation
            && (source.phase != Phase::Preview || source.current == Some(self.target))
    }
    fn deliberate(&self, scope: Option<Scope>, source: &Readback, frame: u64) -> bool {
        self.matches(scope, source, frame) && self.decision.is_none()
            && source.phase == Phase::Preview && source.remaining_ms != 0
            && self.preview_frame.is_some_and(|painted| frame > painted)
    }

    fn admits_decision(&self, painted: &Self, scope: Option<Scope>, source: &Readback,
        frame: u64, focus: Option<Id>, keep: bool) -> bool {
        // The current view may still be a valid review without being this
        // particular painted action. Never spend a Keep edge on Cancel or
        // an old Cancel on Keep merely because both belong to this review.
        focus == Some(row_id(if keep { KEEP } else { CANCEL }))
            && painted.scope == self.scope && painted.generation == self.generation
            && painted.ticket == self.ticket && painted.identity == self.identity
            && painted.original == self.original && painted.original_choice == self.original_choice
            && painted.choice == self.choice && painted.target == self.target
            && painted.rotation == self.rotation && painted.decision.is_none()
            && self.deliberate(scope, source, frame)
    }
}
fn review(ctx: &egui::Context) -> Option<ReviewUi> { ctx.data(|d| d.get_temp(key())) }
fn store_review(ctx: &egui::Context, review: ReviewUi) { ctx.data_mut(|d| d.insert_temp(key(), review)); }
// The return row is purely view ownership, not the saved guardian receipt.
type ReviewReturn = (Scope, u64, u64, &'static str);
fn review_return_key() -> Id { Id::unique("aurora-internal-resolution-return-row") }
fn review_return(ctx: &egui::Context, r: &ReviewUi) -> &'static str {
    ctx.data(|d| d.get_temp::<ReviewReturn>(review_return_key()))
        .filter(|(scope,generation,ticket,_)| (*scope,*generation,*ticket)==(r.scope,r.generation,r.ticket))
        .map_or(MODE,|(_,_,_,row)|row)
}
fn remove_review(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.remove::<ReviewUi>(key());
        d.remove::<ReviewReturn>(review_return_key());
    });
}

#[derive(Clone)]
struct ReceiptWriteUi {
    review: ReviewUi,
    confirmed_generation: u64,
    record: preference::Receipt,
    work: preference::PendingWrite,
}
fn receipt_key() -> Id { Id::unique("aurora-internal-resolution-receipt-write") }
fn receipt_job(ctx: &egui::Context) -> Option<ReceiptWriteUi> {
    ctx.data(|d| d.get_temp(receipt_key()))
}
fn retire_receipt_job(ctx: &egui::Context, job: &ReceiptWriteUi) {
    job.work.revoke();
    ctx.data_mut(|d| d.remove::<ReceiptWriteUi>(receipt_key()));
}
fn receipt_matches(r: &ReviewUi, generation: u64, record: &preference::Receipt, s: &Readback) -> bool {
    s.generation == generation && preference::confirmed(r, s).as_ref() == Some(record)
}
fn queue_receipt(ctx: &egui::Context, r: ReviewUi, generation: u64, record: preference::Receipt)
    -> std::io::Result<()> {
    if let Some(existing) = receipt_job(ctx) {
        if existing.review.scope == r.scope && existing.review.ticket == r.ticket
            && existing.review.generation == r.generation && existing.confirmed_generation == generation && existing.record == record {
            return Ok(());
        }
        retire_receipt_job(ctx, &existing);
    }
    let clock = ctx.clone();
    let repaint = ctx.clone();
    let to_write = record.clone();
    let work = preference::PendingWrite::spawn(ctx.cumulative_frame_nr(), move |lease| {
        preference::persist(&to_write, || {
            lease.covers(clock.cumulative_frame_nr()) && current_wake_epoch() == r.scope.wake
                && receipt_matches(&r, generation, &to_write, &backend::snapshot())
        })
    }, move || repaint.request_repaint())?;
    ctx.data_mut(|d| d.insert_temp(receipt_key(), ReceiptWriteUi {
        review: r, confirmed_generation: generation, record, work,
    }));
    Ok(())
}
fn handle_receipt_job(ctx: &egui::Context, f: &mut Frame, scope: Option<Scope>, frame: u64) {
    if ctx.will_discard() {
        return;
    }
    let Some(job) = receipt_job(ctx) else { return; };
    if scope != Some(job.review.scope) || !job.work.painted(frame) {
        retire_receipt_job(ctx, &job);
        return;
    }
    let Some(saved) = job.work.take_result() else {
        ctx.request_repaint_after(std::time::Duration::from_millis(180));
        return;
    };
    retire_receipt_job(ctx, &job);
    // A late disk result cannot speak for a different output, scope, ticket,
    // or generation. The live mode was confirmed independently of this I/O.
    if !saved && receipt_matches(&job.review, job.confirmed_generation, &job.record, &backend::snapshot()) {
        f.actions.push(Action::Toast(format!("{} · {}", t!("Display mode kept"), t!("Preference was not saved"))));
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SavedScope {
    page: Scope,
    generation: u64,
    identity: [u8; 32],
    rotation: &'static str,
}

impl SavedScope {
    fn verified(page: Scope, view: &GuardView, passive: Option<PanelMode>) -> Option<Self> {
        let s = &view.readback;
        if view.access != GuardAccess::Observed || !s.ready()
            || !matches!(s.phase, Phase::Idle | Phase::Confirmed | Phase::Reverted)
        {
            return None;
        }
        let current = PanelMode::guardian(s)?;
        if passive.is_some_and(|mode| mode != current) { return None; }
        Some(Self { page, generation: s.generation, identity: s.identity?, rotation: current.rotation })
    }
}

#[derive(Clone)]
enum SavedRead {
    Waiting,
    InFlight(preference::PendingRead),
    Finished(Option<PanelMode>),
}

#[derive(Clone)]
struct SavedUi {
    scope: SavedScope,
    painted: u64,
    deadline: Instant,
    read: SavedRead,
}

impl SavedUi {
    fn covers(&self, scope: SavedScope, frame: u64) -> bool {
        self.scope == scope && frame >= self.painted && frame - self.painted <= 1
    }

    fn accept(&mut self, scope: SavedScope, frame: u64, now: Instant, record: Option<&preference::Receipt>) {
        if self.covers(scope, frame) && now < self.deadline {
            self.read = SavedRead::Finished(record.and_then(|r| r.saved_panel(scope.identity, scope.rotation)));
        }
    }

    fn shown(&self, scope: SavedScope, frame: u64) -> Option<PanelMode> {
        if !self.covers(scope, frame) { return None; }
        match &self.read {
            SavedRead::Finished(mode) => *mode,
            _ => None,
        }
    }
}

fn saved_key() -> Id { Id::unique("aurora-internal-resolution-history") }

fn saved_panel(ctx: &egui::Context, scope: Option<SavedScope>) -> Option<PanelMode> {
    saved_panel_with(ctx, scope, preference::PendingRead::start)
}
fn saved_panel_with(ctx: &egui::Context, scope: Option<SavedScope>,
    start: impl FnOnce(Instant, egui::Context) -> std::io::Result<preference::PendingRead>) -> Option<PanelMode> {
    let Some(scope) = scope else {
        ctx.data_mut(|d| d.remove::<SavedUi>(saved_key()));
        return None;
    };
    let frame = ctx.cumulative_frame_nr();
    let state: Option<SavedUi> = ctx.data(|d| d.get_temp(saved_key()));
    let state = state.filter(|s| s.covers(scope, frame));
    if ctx.will_discard() {
        return state.and_then(|s| s.shown(scope, frame));
    }
    let now = Instant::now();
    let mut state = state.unwrap_or(SavedUi {
        scope, painted: frame, deadline: now + preference::READ_WINDOW, read: SavedRead::Waiting,
    });
    state.painted = frame;
    match state.read.clone() {
        SavedRead::Finished(_) => {}
        _ if now >= state.deadline => state.read = SavedRead::Finished(None),
        SavedRead::InFlight(job) => {
            if let Some(record) = job.result() {
                state.accept(scope, frame, now, record.as_ref());
            }
        }
        SavedRead::Waiting => {
            match start(state.deadline, ctx.clone()) {
                Ok(job) => state.read = SavedRead::InFlight(job),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => state.read = SavedRead::Finished(None),
            }
        }
    }
    if !matches!(state.read, SavedRead::Finished(_)) {
        ctx.request_repaint_after(Duration::from_millis(120));
    }
    let mode = state.shown(scope, frame);
    ctx.data_mut(|d| d.insert_temp(saved_key(), state));
    mode
}

fn add_saved_note(rows: &mut [Row], mode: Option<PanelMode>) {
    if let Some(mode) = mode
        && let Some(Row::Choice { note, .. }) =
            rows.iter_mut().find(|row| matches!(row, Row::Choice { key, .. } if key == MODE))
    {
        if !note.is_empty() { note.push('\n'); }
        note.push_str(&format!("{}: {}", t!("Last saved"), mode.label()));
    }
}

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
fn mode_option_key(s: &Readback, scope: Scope, choice: ModeChoice) -> String {
    format!("{scope:?}:{:?}:{:?}:{:?}:{}", s.identity, s.resolutions, s.preferred, state_key(s,choice))
}
fn start_at(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    scope: Scope, source: &Readback, choice: ModeChoice, return_row: &'static str) {
    let live = Scope::current(bp,f,ctx,launcher_output_scope(ctx));
    start_checked(f, ctx, scope, live, source, choice, return_row, backend::begin);
}

fn start_checked(f: &mut Frame, ctx: &egui::Context, scope: Scope, live: Option<Scope>,
    source: &Readback, choice: ModeChoice, return_row: &'static str,
    begin: impl FnOnce(&Readback, ModeChoice) -> Result<u64, String>) {
    if ctx.will_discard() || review(ctx).is_some() || live != Some(scope)
        || !source.admits(choice) || source.choice == Some(choice) { return; }
    let Some(identity)=source.identity else {return;};
    let Some(original)=source.current else {return;};
    let Some(target)=source.target_for(choice) else {return;};
    let Some(rotation)=panel_refresh::known_panel_rotation(&source.rotation) else {return;};
    if let Ok(ticket) = begin(source,choice) {
        store_review(ctx, ReviewUi { scope,generation:source.generation,ticket,choice,identity,original,
            original_choice:source.choice,target,rotation,
            last_frame:ctx.cumulative_frame_nr(),preview_frame:None,
            keep_at:std::time::Instant::now(),decision:None });
        ctx.data_mut(|d| d.insert_temp(review_return_key(),(scope,source.generation,ticket,return_row)));
        ctx.request_repaint();
    } else {
        f.actions.push(Action::Toast(t!("Could not save display settings.").into()));
    }
}
fn step_with(s: &Readback, scope: Scope, include_auto: bool, return_row: &'static str,
    select: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, Scope, &Readback, ModeChoice, &'static str)
        + 'static) -> StepAct {
    let items = choices(s,include_auto);
    let chosen = items.iter().position(|c| Some(*c)==s.choice);
    let labels: Vec<_> = items.iter().map(|&c| {
        let target = s.target_for(c).and_then(|mode| PanelMode::new(mode,&s.rotation))
            .map(PanelMode::label).unwrap_or_else(|| t!("Unknown").into());
        let label = match c {
            ModeChoice::Auto => format!("{}: {target}", t!("Automatic (preferred mode)")),
            ModeChoice::Override(_) => target,
        };
        // Fence renewal after a visit/output change even if visible names coincide.
        let key = mode_option_key(s,scope,c);
        (key, label)
    }).collect();
    let source = s.clone();
    keyed_menu_step(labels,chosen,move |bp,f,ctx,change| {
        if let ChoiceChange::Pick(index)=change
            && let Some(&choice)=items.get(index) {
            select(bp,f,ctx,scope,&source,choice,return_row);
        }
    })
}
// A toggle does not naturally send a StepAct on subsequent paints. Route its
// manual-only list under the actual Auto row, then renew just that owner.
// The normal Resolution row keeps its independent list including Auto.
fn route_manual_picker(bp: &mut BigPicture, ctx: &egui::Context, s: &Readback,
    activated: bool, step: StepAct) {
    if !activated && !bp.settings.listed_dropdown.opened.as_ref()
        .is_some_and(|(origin, _)| origin.section == DISPLAY && origin.row == row_id(AUTO)) {
        return;
    }
    route_listed_setting_row(bp, ctx, row_id(AUTO), t!("Resolution"),
        &current_label(s), true, activated, step);
}

fn refresh_manual_picker(bp: &mut BigPicture, ctx: &egui::Context, scope: Scope,
    view: &GuardView, projected: &[Row]) {
    refresh_manual_picker_with(bp,ctx,scope,view,projected,|s,scope|step_with(s,scope,false,AUTO,start_at));
}
fn refresh_manual_picker_with(bp: &mut BigPicture, ctx: &egui::Context, scope: Scope,
    view: &GuardView, projected: &[Row], make: impl FnOnce(&Readback,Scope)->StepAct) {
    // An unavailable/contradictory/busy or no-longer-Auto toggle doesn't
    // renew the picker. The shared picker retires the old input and owner.
    if !bp.settings.listed_dropdown.opened.as_ref()
        .is_some_and(|(origin, _)| origin.section == DISPLAY && origin.row == row_id(AUTO)) {
        return;
    }
    if matches!(projected.first(), Some(Row::Toggle { key, on:true, enabled:true, .. }) if key == AUTO) {
        let s = &view.readback;
        route_manual_picker(bp, ctx, s, false, make(s,scope));
    } else {
        bp.settings.listed_dropdown.fresh = None;
    }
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
    idle_rows_with(s, scope, start_at)
}

fn idle_rows_with(s: &Readback, scope: Scope,
    select: impl Fn(&mut BigPicture, &mut Frame, &egui::Context, Scope, &Readback, ModeChoice, &'static str)
        + Clone + 'static) -> Vec<Row> {
    if !s.ready() {
        return locked_rows(t!("Readback unavailable"), None);
    }
    let note = if s.choice.is_some() { "" } else { t!("Not verified") };
    let auto = match s.choice {
        Some(ModeChoice::Auto) => {
            let source = s.clone();
            let select = select.clone();
            toggle_enabled(AUTO,t!("Automatically Set Resolution"),note,true,
                !choices(s,false).is_empty(),act(move |bp,f,ctx| {
                    if Scope::current(bp,f,ctx,launcher_output_scope(ctx))!=Some(scope)
                        || review(ctx).is_some() || backend::snapshot()!=source {return;}
                    route_manual_picker(bp,ctx,&source,true,step_with(&source,scope,false,AUTO,select));
                }))
        }
        Some(ModeChoice::Override(_)) => {
            let source=s.clone();
            let select = select.clone();
            toggle_enabled(AUTO,t!("Automatically Set Resolution"),note,false,s.admits(ModeChoice::Auto),
                act(move |bp,f,ctx| select(bp,f,ctx,scope,&source,ModeChoice::Auto,AUTO)))
        }
        // The genuine owner has not observed an explicit policy yet. Do not
        // translate unknown into an Off switch. Offer explicit native choices.
        None => choice(AUTO,t!("Automatically Set Resolution"),note,t!("Not selected").into(),
            false,false,step_with(s,scope,true,AUTO,select.clone())),
    };
    let mode_note = PanelMode::guardian(s).map_or_else(|| note.to_owned(), |mode| mode.note(note));
    let locked = !choices(s,true).iter().any(|&candidate| Some(candidate) != s.choice);
    let resolution = choice(MODE,t!("Resolution"),&mode_note,current_label(s),
        locked,locked,step_with(s,scope,true,MODE,select));
    vec![auto,resolution]
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewPresentation {
    Applying,
    Preview(u32),
    ConfirmRequested,
    CancelRequested,
    AwaitingReadback,
}
impl ReviewPresentation {
    fn current(s: &Readback, r: &ReviewUi) -> Self {
        match (s.phase, r.decision, s.remaining_ms) {
            (Phase::Applying, _, _) => Self::Applying,
            (Phase::Preview, Some(true), _) => Self::ConfirmRequested,
            (Phase::Preview, Some(false), _) => Self::CancelRequested,
            (Phase::Preview, None, 0) => Self::AwaitingReadback,
            (Phase::Preview, None, ms) => Self::Preview(ms.div_ceil(1000)),
            _ => Self::AwaitingReadback,
        }
    }

    fn note(self) -> String {
        match self {
            Self::Applying => t!("Applying…").into(),
            Self::Preview(seconds) => format!(
                "{} · {}: {seconds} s",
                t!("Preview: not saved yet"),
                t!("Time remaining"),
            ),
            Self::ConfirmRequested => t!("Waiting for hardware confirmation").into(),
            Self::AwaitingReadback => t!("Waiting for exact display mode readback...").into(),
            Self::CancelRequested => t!("Waiting for cancellation confirmation…").into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevertReason {
    Cancelled,
    TimedOut,
    Unconfirmed,
    Other,
}
impl RevertReason {
    // Use only known, exact guardian reasons. Never display raw diagnostic text.
    fn from_guardian(detail: &str) -> Self {
        match detail {
            "Internal mode cancelled" => Self::Cancelled,
            "Internal preview timed out" | "Internal review expired" => Self::TimedOut,
            "Internal apply failed or expired" | "Internal panel scope changed"
                | "Internal mode changed before confirmation" => Self::Unconfirmed,
            _ => Self::Other,
        }
    }

    fn notice(self) -> String {
        let restored = t!("Previous display mode restored.");
        let reason = match self {
            Self::Cancelled => t!("Cancelled"),
            Self::TimedOut => t!("Confirmation timed out"),
            Self::Unconfirmed => t!("Not confirmed"),
            Self::Other => return restored.into(),
        };
        format!("{reason} · {restored}")
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TerminalReview {
    Save(preference::Receipt),
    Reverted(RevertReason),
    Failed,
    Unverified,
}
fn terminal_review(s: &Readback, r: &ReviewUi, scope: Option<Scope>) -> Option<TerminalReview> {
    if scope != Some(r.scope) || r.ticket == 0 || s.ticket != Some(r.ticket) || s.armed() {
        return None;
    }
    Some(match s.phase {
        Phase::Confirmed => preference::confirmed(r, s)
            .map(TerminalReview::Save)
            .unwrap_or(TerminalReview::Unverified),
        Phase::Reverted if s.ready() && s.generation == r.generation && s.remaining_ms == 0
            && s.identity == Some(r.identity) && s.rotation == r.rotation && s.current == Some(r.original)
            // The guardian's observed readback may lose an Auto/Override
            // policy witness when its catalogue changes. Equal physical
            // timing alone does not establish the original preference.
            && s.choice == r.original_choice
            && r.original_choice.is_none_or(|choice| s.target_for(choice) == Some(r.original)) =>
            TerminalReview::Reverted(RevertReason::from_guardian(&s.detail)),
        Phase::Failed => TerminalReview::Failed,
        _ => TerminalReview::Unverified,
    })
}

fn preview_rows(s: &Readback, r: ReviewUi) -> Vec<Row> {
    let state = ReviewPresentation::current(s, &r);
    let mut rows = vec![choice(MODE, t!("Resolution"), &state.note(), current_label(s),
        true, true, step_act(|_,_,_,_|{}))];
    if matches!(state, ReviewPresentation::Preview(_)) {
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
    if ctx.will_discard() { return; }
    let Some(mut current)=review(ctx) else{return;};
    let source=backend::snapshot();
    let scope=Scope::current(bp,f,ctx,launcher_output_scope(ctx));
    if !current.admits_decision(&painted,scope,&source,ctx.cumulative_frame_nr(),bp.focus.current,keep) {return;}
    let result=if keep { backend::confirm(current.generation,current.ticket) }
        else { backend::cancel(current.generation,current.ticket) };
    if result.is_ok() {
        current.decision=Some(keep);
        store_review(ctx,current);
    } else { f.actions.push(Action::Toast(t!("Could not save display settings.").into())); }
    ctx.request_repaint();
}

fn step_review_pass(
    bp: &mut BigPicture,
    f: &mut Frame,
    ctx: &egui::Context,
    scope: Option<Scope>,
    frame: u64,
    s: &Readback,
    mut cancel: impl FnMut(u64, u64),
    mut keep: impl FnMut(u64, u64),
    mut queue: impl FnMut(&egui::Context, ReviewUi, u64, preference::Receipt) -> std::io::Result<()>,
) -> Option<Vec<Row>> {
    let mut r = review(ctx)?;
    if s.ticket == Some(r.ticket) && !s.armed() {
        if scope == Some(r.scope) && ctx.will_discard() {
            // A discarded pass cannot spend the terminal save receipt.
            ctx.request_repaint();
            saved_panel(ctx, None);
            return Some(preview_rows(s, r));
        }
        let return_row=review_return(ctx,&r);
        remove_review(ctx);
        if scope == Some(r.scope) && !ctx.will_discard() {
            let terminal = terminal_review(s, &r, scope);
            // Confirmation advances generation, but a replacement panel or a
            // stale terminal ticket may not redirect the current focus.
            if s.connector == dock_profile::HANDHELD_CONNECTOR
                && s.identity == Some(r.identity) && s.rotation == r.rotation
                && (s.generation == r.generation || matches!(&terminal, Some(TerminalReview::Save(_))))
            {
                focus_row(bp, return_row);
            }
            let notice = match terminal {
                // A verified live mode has its own receipt. The private
                // preference write must not hold up painting the next frame.
                Some(TerminalReview::Save(record)) => {
                    let kept = format!("{}: {}", t!("Display mode kept"), current_label(s));
                    let notice = if queue(ctx, r, s.generation, record).is_err() {
                        format!("{kept} · {}", t!("Preference was not saved"))
                    } else {
                        kept
                    };
                    Some(notice)
                }
                Some(TerminalReview::Reverted(reason)) =>
                    Some(format!("{} · {}", reason.notice(), current_label(s))),
                Some(TerminalReview::Failed) =>
                    Some(t!("Display mode preview failed. Current output is not confirmed.").into()),
                Some(TerminalReview::Unverified) =>
                    Some(t!("Output guardian receipt unavailable; restoration is not confirmed.").into()),
                None => None,
            };
            if let Some(text) = notice {
                f.actions.push(Action::Toast(text));
            }
        }
        return None;
    }
    if !r.matches(scope, s, frame)
        || (r.preview_frame.is_some() && r.decision.is_none() && !review_focus(bp))
    {
        // Lost focus/visit/wake/owner/output generation, or a missing
        // paint since the prior frame. Revoke exactly the original ticket;
        // guardian also independently expires a missing view heartbeat.
        cancel(r.generation, r.ticket);
        remove_review(ctx);
        return None;
    }
    if !ctx.will_discard() {
        r.last_frame = frame;
        if s.phase == Phase::Preview && s.remaining_ms != 0 && r.decision.is_none() {
            if r.preview_frame.is_none() {
                r.preview_frame = Some(frame);
                focus_row(bp, CANCEL);
            }
            if std::time::Instant::now() >= r.keep_at {
                keep(r.generation, r.ticket);
                r.keep_at = std::time::Instant::now() + std::time::Duration::from_millis(250);
            }
        }
        store_review(ctx, r);
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(180));
    saved_panel(ctx, None);
    Some(preview_rows(s, r))
}

pub(super) fn rows(bp: &mut BigPicture,f: &mut Frame,ctx: &egui::Context,output:LauncherOutputScope,
    passive: Option<PanelMode>) -> Vec<Row> {
    let scope=Scope::current(bp,f,ctx,output);
    let frame=ctx.cumulative_frame_nr();
    handle_receipt_job(ctx, f, scope, frame);
    if review(ctx).is_some() {
        let s=backend::snapshot();
        if let Some(rows)=step_review_pass(
            bp, f, ctx, scope, frame, &s,
            |g, t| { let _ = backend::cancel(g, t); },
            |g, t| { let _ = backend::keep(g, t); },
            queue_receipt,
        ) {
            return rows;
        }
    }
    if output!=LauncherOutputScope::InternalOnly {
        saved_panel(ctx, None);
        return Vec::new();
    }
    let Some(scope)=scope else {
        saved_panel(ctx, None);
        return locked_rows(t!("Not verified for this session"),passive);
    };
    if !crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx) {
        saved_panel(ctx, None);
        return Vec::new();
    }
    let view=backend::guard_view();
    if let Some(delay)=view.access.repaint_after() {ctx.request_repaint_after(delay);}
    let mut rows = guarded_rows(&view,scope,passive);
    refresh_manual_picker(bp,ctx,scope,&view,&rows);
    // Do not race a pending explicit Keep write or surface an old value while
    // its replacement is being verified on disk. Nothing here sets live policy.
    let key = receipt_job(ctx).is_none().then(|| SavedScope::verified(scope, &view, passive)).flatten();
    add_saved_note(&mut rows, saved_panel(ctx, key));
    rows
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
    fn m33x_internal_auto_manual_picker_owns_toggle_across_frames_and_exact_preview() {
        use crate::bigpicture::Press;
        use std::{cell::Cell, rc::Rc};
        super::super::super::tests::with_slim_settings_host(|ctx, app| {
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(ctx);
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            for (lang, scale, size) in [
                (i18n::Lang::English, 1.0, vec2(1280.0,720.0)),
                (i18n::Lang::English, 1.42, vec2(820.0,620.0)),
                (i18n::Lang::SimplifiedChinese, 1.5, vec2(640.0,560.0)),
            ] {
                i18n::set_language(lang);
                let screen = Rect::from_min_size(egui::Pos2::ZERO,size);
                let mut bp = BigPicture::default();
                bp.active = true;
                apply_live_skin_with_path(ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
                bp.sync_skin_with_ctx(ctx);
                bp.open_settings_at(DISPLAY,1.0);
                bp.settings.root_rendered = true;
                bp.settings.root_row_ids = vec![row_id(AUTO),row_id(MODE)];
                bp.focus.current = Some(row_id(AUTO));
                let scope = scope();
                let mut s = fixture();
                s.choice = Some(ModeChoice::Auto);
                let target = Mode {width:720,height:1280,..s.current.unwrap()};
                s.resolutions.push(target.into());
                let calls = Rc::new(Cell::new(0));
                let chosen = Rc::new(Cell::new(None));
                let mut clock = ctx.input(|i| i.time);
                let mut drive = |bp: &mut BigPicture, s: &Readback, open: Option<bool>,
                                    mut presses: Vec<(Press,bool)>, cover: bool, events: Vec<egui::Event>| {
                    clock += 0.25;
                    let capture_calls = calls.clone();
                    let capture_choice = chosen.clone();
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused:true, time:Some(clock), events, ..Default::default()
                    }, |ui| {
                        bp.launch_dialog = cover;
                        let captured = capture_settings_dropdown(bp,ctx,&mut presses,true,true);
                        if captured.blocks_background { bp.focus.pause_frame(); }
                        else { bp.focus.begin(ui,None,false); }
                        let _ = bp.focus.item(ui,row_id(AUTO),
                            Rect::from_min_size(pos2(36.0,60.0),vec2(size.x-72.0,48.0)),
                            screen,Place::Bar);
                        let _ = bp.focus.item(ui,row_id(MODE),
                            Rect::from_min_size(pos2(36.0,120.0),vec2(size.x-72.0,48.0)),
                            screen,Place::Bar);
                        let view = GuardView { access:GuardAccess::Observed, readback:s.clone() };
                        let projected = guarded_rows(&view,scope,None);
                        let make = |source: &Readback, scope: Scope| {
                            let count = capture_calls.clone();
                            let actual = capture_choice.clone();
                            step_with(source,scope,false,AUTO,move |_,f,ctx,scope,source,choice,return_row| {
                                start_checked(f,ctx,scope,Some(scope),source,choice,return_row,|_,choice| {
                                    count.set(count.get()+1);
                                    actual.set(Some(choice));
                                    Ok(55)
                                });
                            })
                        };
                        if open == Some(true) {
                            route_manual_picker(bp,ctx,s,true,make(s,scope));
                        } else if !cover {
                            refresh_manual_picker_with(bp,ctx,scope,&view,&projected,make);
                        }
                        // Real normal Resolution row continues sending its distinct menu
                        // on every pass, just as SettingsRowPass::render does.
                        route_listed_setting_row(bp,ctx,row_id(MODE),t!("Resolution"),
                            &current_label(s),true,open==Some(false),step_with(s,scope,true,MODE,start_at));
                        let pick = resolve_listed_dropdown_choice(bp,ui,screen,scale,&captured,None);
                        if let Some((step,index)) = pick {
                            let mut actions = Vec::new();
                            let mut f = Frame { app:&mut *app,actions:&mut actions,t:ui::Theme::default(),
                                s:scale,view:screen,pad:24.0,now:clock,x:false,y:false,lt:false,
                                rt:false,lb:false,rb:false,start:false,stick_scroll:0.0 };
                            (step.run)(bp,&mut f,ctx,ChoiceChange::Pick(index));
                        }
                        bp.launch_dialog = false;
                    });
                    textures.finish(&mut out);
                };
                drive(&mut bp,&s,Some(true),vec![(Press::A,false)],false,vec![]);
                assert_eq!(calls.get(),0, "opening press must not select");
                let (origin,_) = bp.settings.listed_dropdown.opened.as_ref().unwrap();
                assert_eq!(origin.row,row_id(AUTO));
                assert_eq!(origin.options.selected,None);
                assert_eq!(origin.options.entries.len(),2);
                drive(&mut bp,&s,None,vec![],false,vec![]);
                assert!(bp.settings.listed_dropdown.is_open());
                let highlighted = bp.settings.listed_dropdown.focus.current.expect("painted candidate");
                drive(&mut bp,&s,None,vec![],false,vec![]);
                assert_eq!(bp.settings.listed_dropdown.focus.current,Some(highlighted));
                drive(&mut bp,&s,None,vec![(Press::B,false)],false,vec![]);
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(bp.focus.current,Some(row_id(AUTO)));
                assert_eq!(calls.get(),0);

                drive(&mut bp,&s,Some(true),vec![],false,vec![]);
                let mut changed=s.clone(); changed.generation+=1;
                drive(&mut bp,&changed,None,vec![(Press::A,false)],false,vec![]);
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(calls.get(),0);
                drive(&mut bp,&s,Some(true),vec![],false,vec![]);
                drive(&mut bp,&s,None,vec![],false,vec![]);
                let point=bp.settings.listed_dropdown.focus.focused().expect("painted pointer target").0.center();
                let pointer = |pressed| egui::Event::PointerButton { pos:point,
                    button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE };
                drive(&mut bp,&s,None,vec![],false,vec![egui::Event::PointerMoved(point),pointer(true)]);
                assert_eq!(calls.get(),0);
                let mut roster=s.clone(); roster.resolutions.reverse();
                drive(&mut bp,&roster,None,vec![(Press::A,false)],false,vec![pointer(false)]);
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(calls.get(),0);

                drive(&mut bp,&s,Some(true),vec![],false,vec![]);
                let escape=|pressed| egui::Event::Key{key:egui::Key::Escape,physical_key:None,
                    pressed,repeat:false,modifiers:egui::Modifiers::NONE};
                drive(&mut bp,&s,None,vec![],false,vec![escape(true)]);
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(bp.focus.current,Some(row_id(AUTO)));
                assert_eq!(calls.get(),0);
                drive(&mut bp,&s,None,vec![],false,vec![escape(false)]);
                drive(&mut bp,&s,Some(true),vec![],false,vec![]);
                drive(&mut bp,&s,None,vec![(Press::A,false)],true,vec![]);
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(calls.get(),0);

                drive(&mut bp,&s,Some(false),vec![],false,vec![]);
                let (direct,_) = bp.settings.listed_dropdown.opened.as_ref().unwrap();
                assert_eq!(direct.row,row_id(MODE));
                assert_eq!(direct.options.selected,Some(0));
                assert_eq!(direct.options.entries.len(),3);
                drive(&mut bp,&s,None,vec![(Press::B,false)],false,vec![]);
                assert_eq!(bp.focus.current,Some(row_id(MODE)));

                drive(&mut bp,&s,Some(true),vec![],false,vec![]);
                drive(&mut bp,&s,None,vec![],false,vec![]);
                // The real generic picker clamps the unset selected index to the last
                // row for focus only. Its actual options are native then 720p.
                let highlighted = bp.settings.listed_dropdown.focus.current.expect("painted 720p candidate");
                drive(&mut bp,&s,None,vec![],false,vec![]);
                assert_eq!(bp.settings.listed_dropdown.focus.current,Some(highlighted));
                drive(&mut bp,&s,None,vec![(Press::A,false)],false,vec![]);
                assert_eq!(chosen.get(),Some(ModeChoice::Override(target.into())));
                assert_eq!(calls.get(),1);
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(review(ctx).map(|r| (r.target,review_return(ctx,&r))),Some((target,AUTO)));
                drop(drive);

                let mut preview=s.clone();
                preview.current=Some(target);
                preview.phase=Phase::Preview;
                preview.ticket=Some(55);
                preview.remaining_ms=9000;
                let mut painted=false;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,
                    time:Some(clock+0.25),..Default::default()},|ui| {
                    let mut actions=Vec::new();
                    let mut f=Frame{app:&mut *app,actions:&mut actions,t:ui::Theme::default(),
                        s:scale,view:screen,pad:24.0,now:clock+0.25,x:false,y:false,lt:false,
                        rt:false,lb:false,rb:false,start:false,stick_scroll:0.0};
                    let frame=ui.ctx().cumulative_frame_nr();
                    painted=step_review_pass(&mut bp,&mut f,ctx,Some(scope),frame,&preview,
                        |_,_|{},|_,_|{},|_,_,_,_|Ok(())).is_some();
                });
                textures.finish(&mut out);
                assert!(painted);
                assert_eq!(bp.focus.current,Some(row_id(CANCEL)));
                assert_eq!(calls.get(),1);

                preview.phase=Phase::Reverted;
                preview.current=s.current;
                preview.remaining_ms=0;
                preview.detail="cancelled".into();
                let writes=Cell::new(0);
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,
                    time:Some(clock+0.5),..Default::default()},|ui| {
                    let mut actions=Vec::new();
                    let mut f=Frame{app:&mut *app,actions:&mut actions,t:ui::Theme::default(),
                        s:scale,view:screen,pad:24.0,now:clock+0.5,x:false,y:false,lt:false,
                        rt:false,lb:false,rb:false,start:false,stick_scroll:0.0};
                    let _=step_review_pass(&mut bp,&mut f,ctx,Some(scope),ui.ctx().cumulative_frame_nr(),
                        &preview,|_,_|{},|_,_|{},|_,_,_,_|{writes.set(writes.get()+1);Ok(())});
                });
                textures.finish(&mut out);
                assert_eq!(bp.focus.current,Some(row_id(AUTO)));
                assert_eq!(bp.settings.last_focus,Some(row_id(AUTO)));
                assert_eq!(writes.get(),0);
                assert!(review(ctx).is_none());
                assert!(ctx.data(|d|d.get_temp::<ReviewReturn>(review_return_key())).is_none());

                // Once the exact return was consumed, a repeated terminal receipt
                // must not move focus back after the user goes to Resolution.
                focus_row(&mut bp,MODE);
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,
                    time:Some(clock+0.75),..Default::default()},|ui| {
                    let mut actions=Vec::new();
                    let mut f=Frame{app:&mut *app,actions:&mut actions,t:ui::Theme::default(),
                        s:scale,view:screen,pad:24.0,now:clock+0.75,x:false,y:false,lt:false,
                        rt:false,lb:false,rb:false,start:false,stick_scroll:0.0};
                    let _=step_review_pass(&mut bp,&mut f,ctx,Some(scope),ui.ctx().cumulative_frame_nr(),
                        &preview,|_,_|{},|_,_|{},|_,_,_,_|{writes.set(writes.get()+1);Ok(())});
                });
                textures.finish(&mut out);
                assert_eq!(bp.focus.current,Some(row_id(MODE)));
                assert_eq!(writes.get(),0);
            }
        });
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
        let (_, history) = keep_720_fixture();
        let mut projected = rows;
        add_saved_note(&mut projected, history.saved_panel([3; 32], "90"));
        assert!(matches!(&projected[0], Row::Choice {key, value, step, ..} if key == AUTO
            && value == t!("Not selected") && step.menu.as_ref().is_some_and(|m| m.selected.is_none())));
        assert!(matches!(&projected[1], Row::Choice {key, note, value, step, ..} if key == MODE
            && note.contains(t!("Not verified")) && note.contains(t!("Last saved"))
            && note.contains("1280 × 720 @ 120.000 Hz") && value == "1920 × 1080 @ 120.000 Hz"
            && step.menu.as_ref().is_some_and(|m| m.selected.is_none())));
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
            assert!(SavedScope::verified(scope(), &view, Some(timing)).is_none());
            add_saved_note(&mut rows, None);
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
        let current = SavedScope::verified(scope(), &view, Some(timing)).unwrap();
        let (_, old) = keep_720_fixture();
        let mut rows = guarded_rows(&view,scope(),Some(timing));
        add_saved_note(&mut rows, old.saved_panel(current.identity, current.rotation));
        assert!(matches!(&rows[1],Row::Choice{value,note,step,..}
            if note.contains("1280 × 720 @ 120.000 Hz") && value=="1920 \u{00d7} 1080 @ 60.090 Hz"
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

    fn resolution_review_fixture() -> (Readback, ReviewUi) {
        let mut s = fixture();
        let original = s.current.unwrap();
        let target = Mode { width: 720, height: 1280, ..original };
        s.resolutions.push(target.into());
        s.preferred = Some(target.into());
        s.ticket = Some(11);
        let r = ReviewUi {
            scope: scope(), generation: s.generation, ticket: 11, choice: ModeChoice::Auto,
            identity: s.identity.unwrap(), original, original_choice: s.choice, target, rotation: "90", last_frame: 10,
            preview_frame: None, keep_at: std::time::Instant::now(), decision: None,
        };
        (s, r)
    }

    fn keep_720_fixture() -> (Readback, preference::Receipt) {
        let (mut s, mut r) = resolution_review_fixture();
        assert_eq!(current_label(&s), "1920 × 1080 @ 120.000 Hz");
        r.choice = ModeChoice::Override(r.target.into());
        s.current = Some(r.target);
        s.choice = Some(r.choice);
        s.phase = Phase::Preview;
        s.remaining_ms = 5_000;
        r.preview_frame = Some(10);
        assert!(r.deliberate(Some(scope()), &s, 11));
        assert!(preference::confirmed(&r, &s).is_none());
        r.decision = Some(true);
        s.phase = Phase::Confirmed;
        s.remaining_ms = 0;
        s.generation += 1;
        let Some(TerminalReview::Save(receipt)) = terminal_review(&s, &r, Some(scope())) else {
            panic!("only the exact terminal Keep may produce this record");
        };
        (s, receipt)
    }

    #[test]
    fn m29zw_internal_history_rejects_stale_scope_and_guardian_evidence() {
        let (_, record) = keep_720_fixture();
        let mut view = GuardView { access: GuardAccess::Observed, readback: fixture() };
        let initial = SavedScope::verified(scope(), &view, None).unwrap();
        let now = Instant::now();
        let before = SavedUi { scope: initial, painted: 7,
            deadline: now + preference::READ_WINDOW, read: SavedRead::Waiting };
        for invalid in [
            SavedScope { page: Scope { visit: 8, ..scope() }, ..initial },
            SavedScope { page: Scope { wake: 8, ..scope() }, ..initial },
            SavedScope { page: Scope { owner: 8, ..scope() }, ..initial },
            SavedScope { page: Scope { login: 8, ..scope() }, ..initial },
            SavedScope { page: Scope { viewport: egui::ViewportId::from_hash_of("other"), ..scope() }, ..initial },
            SavedScope { generation: 8, ..initial },
            SavedScope { identity: [8; 32], ..initial },
            SavedScope { rotation: "270", ..initial },
        ] {
            let mut pending = before.clone();
            pending.accept(invalid, 8, now, Some(&record));
            assert!(pending.shown(initial, 8).is_none());
            pending.accept(initial, 8, now, Some(&record));
            assert!(pending.shown(initial, 8).is_some());
            assert!(pending.shown(invalid, 8).is_none());
        }
        for (frame, time) in [(9, now), (8, before.deadline)] {
            let mut pending = before.clone();
            pending.accept(initial, frame, time, Some(&record));
            assert!(pending.shown(initial, 8).is_none());
        }

        let contradictory = PanelMode::new(view.readback.current.unwrap(), "270").unwrap();
        assert!(SavedScope::verified(scope(), &view, Some(contradictory)).is_none());
        view.readback.phase = Phase::Preview;
        assert!(SavedScope::verified(scope(), &view, None).is_none());
        view.readback.phase = Phase::Idle;
        view.readback.connector = "HDMI-A-1".into();
        assert!(SavedScope::verified(scope(), &view, None).is_none());
    }

    #[test]
    fn m29zw_internal_history_paints_kept_720_after_guardian_reinit_without_focus_loss() {
        super::super::super::tests::with_slim_settings_host(|ctx, app| {
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(ctx);
            let (kept, record) = keep_720_fixture();
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("synthetic-internal-resolution.json");
            preference::persist_at(&record, &path, || true).unwrap();
            let mut bp = BigPicture::default();
            bp.active = true;
            apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(ctx);
            bp.open_settings_at(DISPLAY, 1.0);
            bp.focus.current = Some(row_id(MODE));

            let mut reinit = fixture();
            reinit.generation = kept.generation + 1;
            reinit.resolutions.push(kept.current.unwrap().into());
            let guard = GuardView { access: GuardAccess::Observed, readback: reinit };
            let scope = scope();
            let key = SavedScope::verified(scope, &guard, PanelMode::guardian(&guard.readback)).unwrap();
            let time = Instant::now();
            let pass1_committed = std::cell::Cell::new(false);
            let mut paint = |lang, size, scale, key, discard_first_pass| {
                i18n::set_language(lang);
                let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
                let area = screen.shrink2(vec2(24.0, 18.0));
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    if discard_first_pass && ui.ctx().current_pass_index() == 0 {
                        ui.ctx().request_discard("synthetic resolution scale reflow");
                    }
                    if discard_first_pass && ui.ctx().current_pass_index() == 1 && !ui.ctx().will_discard() {
                        pass1_committed.set(true);
                    }
                    bp.focus.begin(ui, None, false);
                    let mut actions = Vec::new();
                    let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                        s: scale, view: screen, pad: 24.0, now: 1.0 + time.elapsed().as_secs_f64(),
                        x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                    let clip = area.intersect(ui.clip_rect());
                    let body = W21BodyInput { native: true, active: true, scrolling: false,
                        direction: None, clip, reveal: std::cell::Cell::new(None) };
                    let mut rows = guarded_rows(&guard, scope, None);
                    add_saved_note(&mut rows, saved_panel_with(ctx, key, |deadline, ctx| {
                        preference::PendingRead::at_path(deadline, ctx, path.clone())
                    }));
                    let row_pass = SettingsRowPass {
                        area, rows_top: area.top(), x: area.left(), width: area.width(),
                        header_scrolls: false, reduced_motion: true, steam_skin: true,
                        steam_launcher: true, launcher_page_scale: Some(scale),
                        reference: None, gap_style: None, gap_group: None, gap2: false, gap2_system: false,
                        gap7_screen: false, gap8_downloads: false, gap1b_cards: false, gap19_security: false,
                        download_unit: None, controller_inventory: false, visible_controller_cards: 0,
                        gap18_inventory: false, gap18_advanced: false, security_grouped: false,
                        security_more_open: false, security_more_id: Id::unique("history-fixture"),
                        skin_overlay: false, dir: None,
                    };
                    let drawn = row_pass.render(&mut bp, ui, &mut f, rows, &body);
                    assert_eq!(drawn.rendered_rows.iter().map(|r| r.0).collect::<Vec<_>>(), [row_id(AUTO), row_id(MODE)]);
                    assert!(drawn.picked.is_none() && drawn.picked_step.is_none() && actions.is_empty());
                    bp.focus.end(&[], nav_id(DISPLAY));
                });
                textures.finish(&mut out);
                assert_eq!(bp.focus.current, Some(row_id(MODE)));
                let shape = |text: &str| out.shapes.iter().find_map(|sh| match &sh.shape {
                    egui::Shape::Text(t) if t.galley.job.text.contains(text) =>
                        Some((t.galley.elided, t.galley.mesh_bounds.translate(t.pos.to_vec2()), sh.clip_rect)),
                    _ => None,
                });
                let visible = |text: &str| shape(text).is_some_and(|(elided, ink, clip)| {
                    assert!(!elided && clip.expand(0.5).contains_rect(ink) && area.contains_rect(ink),
                        "native field clipped {text:?}: {ink:?} / {clip:?}");
                    true
                });
                assert!(visible(t!("Not selected")));
                assert!(visible("1920 × 1080 @ 120.000 Hz"));
                visible(&format!("{}: 1280 × 720 @ 120.000 Hz", t!("Last saved")))
            };
            let deadline = Instant::now() + Duration::from_millis(1_500);
            while !paint(i18n::Lang::English, vec2(930.0, 430.0), 1.0, Some(key), false) {
                assert!(Instant::now() < deadline, "bounded offline history was never drawn");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(paint(i18n::Lang::SimplifiedChinese, vec2(650.0, 265.0), 1.3, Some(key), true));
            assert!(pass1_committed.get());
            assert!(paint(i18n::Lang::English, vec2(650.0, 265.0), 1.3, Some(key), false));
            assert!(!paint(i18n::Lang::English, vec2(650.0, 265.0), 1.3, None, false));
        });
    }

    #[test]
    fn m48v_history_same_geometry_replacement_unknown_hz_and_catalog_rebuild() {
        let mut s = fixture();
        let original = s.current.unwrap();
        let target = Mode { width:720, height:1280, ..original };
        let choice = ModeChoice::Override(target.into());
        let r = ReviewUi { scope:scope(), generation:s.generation, ticket:71, choice,
            identity:s.identity.unwrap(), original, original_choice:s.choice, target, rotation:"90", last_frame:10,
            preview_frame:Some(9), keep_at:Instant::now(), decision:Some(true) };
        s.resolutions.push(target.into());
        let terminal = Readback { generation:s.generation+1, current:Some(target),
            choice:Some(choice), ticket:Some(r.ticket), phase:Phase::Confirmed,
            remaining_ms:0, ..s.clone() };
        let record = preference::confirmed(&r,&terminal).expect("exact explicit Keep");
        let old_history = record.saved_panel(r.identity,"90").unwrap();
        assert_eq!(old_history.label(),"1280 × 720 @ 120.000 Hz");

        let ctx=egui::Context::default();
        let reads=std::cell::Cell::new(0);
        let draw=|view:&GuardView| {
            let mut capture=None;
            let mut out=ctx.run_ui(egui::RawInput::default(),|ui| {
                let source=&view.readback;
                let key=SavedScope::verified(scope(),view,None);
                let history=saved_panel_with(ui.ctx(),key,|_,_| {
                    reads.set(reads.get()+1);
                    Ok(preference::PendingRead::completed_fixture(Some(record.clone())))
                });
                let step=step_with(source,scope(),true,MODE,|_,_,_,_,_,_,_| {
                    panic!("projection must not invoke an output action")
                });
                let live=current_label(source);
                ui.label(&live);
                if let Some(history)=history { ui.label(history.label()); }
                capture=Some((history,live,step.menu));
            });
            crate::test_textures::finish_frame(&ctx,&mut out);
            capture.unwrap()
        };

        // A: the verified historical receipt appears only after the reader
        // completes; its old 720p is not the currently selected choice.
        s.generation=terminal.generation+1;
        let first=GuardView { access:GuardAccess::Observed, readback:s.clone() };
        assert!(draw(&first).0.is_none());
        let (shown,live,menu)=draw(&first);
        assert_eq!(shown,Some(old_history));
        assert_eq!(live,"1920 × 1080 @ 120.000 Hz");
        let menu=menu.unwrap();
        assert_eq!(menu.selected,None);
        assert_eq!(reads.get(),1);

        // B: same connector name, mode, resolution roster, and orientation;
        // different authenticated physical identity. No old history or token.
        let mut replacement=s.clone();
        replacement.identity=Some([4;32]);
        replacement.generation+=1;
        let replacement=GuardView {access:GuardAccess::Observed,readback:replacement};
        let (history,live,fresh)=draw(&replacement);
        assert!(history.is_none());
        assert_eq!(live,"1920 × 1080 @ 120.000 Hz");
        let fresh=fresh.unwrap();
        assert_eq!(fresh.selected,None);
        assert_eq!(fresh.entries.iter().map(|(_,v)|v).collect::<Vec<_>>(),
            menu.entries.iter().map(|(_,v)|v).collect::<Vec<_>>());
        assert!(fresh.entries.iter().all(|(key,_)|menu.entries.iter().all(|(old,_)|old!=key)));
        assert!(draw(&replacement).0.is_none(), "a completed read of A must not be shown for B");
        assert_eq!(reads.get(),2);

        // C: same replacement device transiently reports unknown refresh,
        // then an external connector is observed; neither can read history
        // or expose an internal-mode action, even if dimensions are intact.
        let mut unknown=replacement.readback.clone();
        unknown.current.as_mut().unwrap().mhz=0;
        let unknown=GuardView { access:GuardAccess::ReadbackUnavailable,readback:unknown };
        let (history,live,options)=draw(&unknown);
        assert!(history.is_none() && options.is_none());
        assert_eq!(live,t!("Unknown"));
        let mut external=replacement.readback.clone();
        external.connector="HDMI-A-1".into();
        let external=GuardView {access:GuardAccess::ReadbackUnavailable,readback:external};
        let (history,live,options)=draw(&external);
        assert!(history.is_none() && options.is_none());
        assert_eq!(live,t!("Unknown"));
        assert_eq!(reads.get(),2);

        // A returns at 60Hz with only the native raster. History is passive
        // and the new selector reflects exact current refresh, not the old
        // 120Hz preference or a now absent 720p option.
        let mut returned=s.clone();
        returned.generation=replacement.readback.generation+1;
        returned.current.as_mut().unwrap().mhz=60_000;
        returned.resolutions=vec![original.into()];
        let returned=GuardView {access:GuardAccess::Observed,readback:returned};
        let (history,live,options)=draw(&returned);
        assert!(history.is_none());
        assert_eq!(live,"1920 × 1080 @ 60.000 Hz");
        let options=options.unwrap();
        assert_eq!(options.selected,None);
        assert_eq!(options.entries.len(),2);
        assert!(options.entries.iter().all(|(_,v)|v.ends_with("1920 × 1080 @ 60.000 Hz")));
        assert_eq!(draw(&returned).0,Some(old_history));
        assert_eq!(reads.get(),3);

        // Regenerated roster: the explicit mode choice follows its exact
        // value across reorder, and a new visible option is never old Hz.
        let mut rebuilt=returned.readback.clone();
        rebuilt.generation+=1;
        rebuilt.resolutions=vec![target.into(),original.into()];
        rebuilt.choice=Some(ModeChoice::Override(original.into()));
        let rebuilt=GuardView {access:GuardAccess::Observed,readback:rebuilt};
        let (history,_,options)=draw(&rebuilt);
        assert!(history.is_none());
        let options=options.unwrap();
        assert_eq!(options.selected,Some(2));
        assert!(options.entries[1].1.ends_with("1280 × 720 @ 60.000 Hz"));
        assert_eq!(draw(&rebuilt).0,Some(old_history));
        let mut reordered=rebuilt.readback.clone();
        reordered.generation+=1;
        reordered.resolutions.reverse();
        let reordered=GuardView {access:GuardAccess::Observed,readback:reordered};
        let (history,_,now)=draw(&reordered);
        assert!(history.is_none());
        let now=now.unwrap();
        assert_eq!(now.selected,Some(1));
        assert!(now.entries[2].1.ends_with("1280 × 720 @ 60.000 Hz"));
        assert!(now.entries.iter().all(|(key,_)|options.entries.iter().all(|(old,_)|old!=key)));
        assert_eq!(draw(&reordered).0,Some(old_history));
        assert_eq!(reads.get(),5);
    }

    #[test]
    fn m46l_reconnect_keeps_live_timing_distinct_from_saved_and_cancelled_timing() {
        let (kept, record) = keep_720_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-internal-resolution.json");
        preference::persist_at(&record, &path, || true).unwrap();
        let saved = std::fs::read(&path).unwrap();
        let history = format!("{}: 1280 × 720 @ 120.000 Hz", t!("Last saved"));
        let ctx = egui::Context::default();
        let initial = scope();
        let returned = Scope { visit: initial.visit + 1, ..initial };
        let draw = |scope, view: &GuardView, passive| {
            let mut card = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let mut rows = guarded_rows(view, scope, passive);
                let key = SavedScope::verified(scope, view, passive);
                add_saved_note(&mut rows, saved_panel_with(ui.ctx(), key, |deadline, ctx| {
                    preference::PendingRead::at_path(deadline, ctx, path.clone())
                }));
                let Row::Choice { value, note, step, .. } = rows.pop().unwrap() else {
                    panic!("missing internal Resolution row");
                };
                ui.label(&value);
                ui.label(&note);
                card = Some((value, note, step.menu));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            card.unwrap()
        };

        let initial_view = GuardView { access: GuardAccess::Observed, readback: kept.clone() };
        let deadline = Instant::now() + Duration::from_millis(1_500);
        let old_menu = loop {
            let (live, note, menu) = draw(initial, &initial_view, None);
            assert_eq!(live, "1280 × 720 @ 120.000 Hz");
            if note.contains(&history) { break menu.unwrap(); }
            assert!(Instant::now() < deadline, "Keep receipt never shown");
            std::thread::sleep(Duration::from_millis(10));
        };

        let mut only_60 = fixture();
        only_60.generation = kept.generation + 1;
        only_60.current.as_mut().unwrap().mhz = 60_000;
        let disconnected = GuardView {
            access: GuardAccess::Disconnected, readback: Readback::unavailable("synthetic disconnect"),
        };
        let passive = PanelMode::guardian(&only_60);
        let (live, note, menu) = draw(initial, &disconnected, passive);
        assert_eq!(live, "1920 × 1080 @ 60.000 Hz");
        assert!(note.contains(t!("Unavailable")) && !note.contains(t!("Last saved")));
        assert!(menu.is_none());

        let back = GuardView { access: GuardAccess::Observed, readback: only_60.clone() };
        let (live, note, menu) = draw(returned, &back, passive);
        assert_eq!(live, "1920 × 1080 @ 60.000 Hz");
        assert!(!note.contains(t!("Last saved")), "old visit cannot supply history");
        let menu = menu.unwrap();
        assert_eq!(menu.selected, None);
        assert_eq!(menu.entries.len(), 2);
        assert!(menu.entries.iter().all(|(_, v)| v.ends_with("1920 × 1080 @ 60.000 Hz")));
        assert!(menu.entries.iter().all(|(k, _)| old_menu.entries.iter().all(|(old, _)| k != old)));

        let deadline = Instant::now() + Duration::from_millis(1_500);
        loop {
            let (live, note, menu) = draw(returned, &back, passive);
            assert_eq!(live, "1920 × 1080 @ 60.000 Hz");
            assert_eq!(menu.unwrap().selected, None);
            if note.contains(&history) { break; }
            assert!(Instant::now() < deadline, "history never returned after reconnect");
            std::thread::sleep(Duration::from_millis(10));
        }

        // A later list exposes 720p again, but at 60 Hz. Simulated review
        // outcomes may not replace the previous 120 Hz Keep receipt.
        let original = only_60.current.unwrap();
        let target = Mode { width: 720, height: 1280, ..original };
        let choice = ModeChoice::Override(target.into());
        let review = ReviewUi {
            scope: returned, generation: only_60.generation + 1, ticket: 31,
            choice, identity: only_60.identity.unwrap(), original, original_choice: only_60.choice, target, rotation: "90",
            last_frame: 10, preview_frame: Some(10), keep_at: Instant::now(), decision: None,
        };
        let mut trial = Readback {
            generation: review.generation, ticket: Some(review.ticket), current: Some(target),
            phase: Phase::Preview, remaining_ms: 2_000, ..only_60
        };
        trial.resolutions.push(target.into());
        assert!(review.deliberate(Some(returned), &trial, 11));
        assert!(matches!(&preview_rows(&trial, review)[0], Row::Choice { note, value, .. }
            if note.contains(t!("Preview: not saved yet")) && value == "1280 × 720 @ 60.000 Hz"));
        assert!(terminal_review(&trial, &review, Some(returned)).is_none());

        let cancelled = ReviewUi { decision: Some(false), ..review };
        let restored = Readback { phase: Phase::Reverted, remaining_ms: 0, current: Some(original),
            detail: "Internal mode cancelled".into(), ..trial.clone() };
        assert_eq!(terminal_review(&restored, &cancelled, Some(returned)),
            Some(TerminalReview::Reverted(RevertReason::Cancelled)));
        let failed = Readback { phase: Phase::Failed, ..restored };
        assert_eq!(terminal_review(&failed, &review, Some(returned)), Some(TerminalReview::Failed));
        let exact = Readback { phase: Phase::Confirmed, remaining_ms: 0, generation: review.generation + 1,
            choice: Some(choice), ..trial };
        let keep = ReviewUi { decision: Some(true), ..review };
        assert!(matches!(terminal_review(&exact, &keep, Some(returned)), Some(TerminalReview::Save(_))));
        assert_eq!(terminal_review(&exact, &cancelled, Some(returned)), Some(TerminalReview::Unverified));
        let wrong_hz = Readback { current: kept.current, ..exact };
        assert_eq!(terminal_review(&wrong_hz, &keep, Some(returned)), Some(TerminalReview::Unverified));

        let next_visit = Scope { visit: returned.visit + 1, ..returned };
        let (live, note, _) = draw(next_visit, &back, passive);
        assert_eq!(live, "1920 × 1080 @ 60.000 Hz");
        assert!(!note.contains(t!("Last saved")));
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        // Drain the final bounded reader so its process-wide single-read gate
        // is not held at the next offline history test.
        let deadline = Instant::now() + Duration::from_millis(1_500);
        while !draw(next_visit, &back, passive).1.contains(&history) {
            assert!(Instant::now() < deadline, "history never returned on the next visit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn internal_mode_review_feedback_tracks_guardian_phase() {
        let (mut s, mut r) = resolution_review_fixture();
        s.phase = Phase::Applying;
        s.remaining_ms = 9_000;
        let rows = preview_rows(&s, r);
        assert!(matches!(&rows[..], [Row::Choice { key, note, value, at_start: true, at_end: true, .. }]
            if key == MODE && note == t!("Applying…") && value == "1920 × 1080 @ 120.000 Hz"));

        s.phase = Phase::Preview;
        s.current = Some(r.target);
        assert_eq!(ReviewPresentation::current(&s, &r), ReviewPresentation::Preview(9));
        s.remaining_ms = 1_001;
        r.preview_frame = Some(10);
        let rows = preview_rows(&s, r);
        assert!(matches!(&rows[..], [Row::Choice { key, note, value, .. },
            Row::Button { key: cancel, .. }, Row::Button { key: keep, .. }]
            if key == MODE && cancel == CANCEL && keep == KEEP
                && note.contains(t!("Preview: not saved yet"))
                && note.ends_with("2 s") && value == "1280 × 720 @ 120.000 Hz"));
        assert!(!r.deliberate(Some(scope()), &s, 10));
        assert!(r.deliberate(Some(scope()), &s, 11));
        s.remaining_ms = 1;
        assert_eq!(ReviewPresentation::current(&s, &r), ReviewPresentation::Preview(1));

        for (decision, note) in [
            (Some(true), t!("Waiting for hardware confirmation")),
            (Some(false), t!("Waiting for cancellation confirmation…")),
        ] {
            let pending = ReviewUi { decision, ..r };
            assert!(matches!(&preview_rows(&s, pending)[..], [Row::Choice { note: shown, .. }]
                if shown == note));
            assert!(!pending.deliberate(Some(scope()), &s, 11));
        }
        s.remaining_ms = 0;
        assert!(matches!(&preview_rows(&s, r)[..], [Row::Choice { note, .. }]
            if note == t!("Waiting for exact display mode readback...")));
        assert!(!r.deliberate(Some(scope()), &s, 11));
    }



    #[test]
    fn m52f_equal_size_modes_keep_distinct_keys_after_refresh_and_replacement() {
        let (mut s, _) = resolution_review_fixture();
        s.preferred = Some(s.current.unwrap().into());
        s.choice = Some(ModeChoice::Auto);
        let entries = |s: &Readback| choices(s, true).iter()
            .map(|&c| (c, mode_option_key(s,scope(),c), s.target_for(c))).collect::<Vec<_>>();
        let old = entries(&s);
        assert_eq!(old.len(), 3);
        assert_eq!(old[0].2, old[1].2, "same raster and Hz, different policy");
        assert_ne!(old[0].1, old[1].1);
        assert_eq!(entries(&s), old);
        for refreshed in [
            Readback { current: Some(Mode { mhz: 60_000, ..s.current.unwrap() }), ..s.clone() },
            Readback { identity: Some([9;32]), ..s.clone() },
            Readback { resolutions: vec![s.current.unwrap().into()], ..s.clone() },
            Readback { generation: s.generation + 1, ..s.clone() },
        ] {
            let live = entries(&refreshed);
            assert!(!live.is_empty());
            assert!(live.iter().all(|(_, key, _)| old.iter().all(|(_, before, _)| before != key)));
            assert!(live.iter().any(|(choice,_,_)| Some(*choice) == refreshed.choice));
        }
        let missing = Readback { resolutions: vec![], ..s };
        assert!(entries(&missing).is_empty(), "an invalid catalogue cannot offer the old mode");
    }

    #[test]
    fn m52f_same_timing_cancel_must_prove_original_policy() {
        let (mut s, mut r) = resolution_review_fixture();
        // Auto and explicit Override can mean the identical physical timing.
        r.target = r.original;
        r.choice = ModeChoice::Override(r.original.into());
        r.original_choice = Some(ModeChoice::Auto);
        r.preview_frame = Some(10);
        r.decision = Some(false);
        s.preferred = Some(r.original.into());
        s.phase = Phase::Reverted;
        s.remaining_ms = 0;
        s.choice = r.original_choice;
        s.detail = "Internal mode cancelled".into();
        assert_eq!(terminal_review(&s, &r, Some(scope())),
            Some(TerminalReview::Reverted(RevertReason::Cancelled)));
        // A refreshed preferred-mode catalogue can invalidate the old Auto
        // witness while the exact pixels/mHz are still the original mode.
        let mut vanished = s.clone();
        vanished.preferred = s.resolutions.iter().copied().find(|c| *c != r.original.into());
        vanished.choice = None;
        assert_eq!(terminal_review(&vanished, &r, Some(scope())), Some(TerminalReview::Unverified));
        let stale_auto = Readback { choice: r.original_choice, ..vanished };
        assert_eq!(terminal_review(&stale_auto, &r, Some(scope())), Some(TerminalReview::Unverified));
        let wrong = Readback { choice: Some(r.choice), ..s.clone() };
        assert_eq!(terminal_review(&wrong, &r, Some(scope())), Some(TerminalReview::Unverified));
        assert!(preference::confirmed(&r, &wrong).is_none());
        // Unknown previous policy remains unknown; never silently claim Auto.
        let unknown = ReviewUi { original_choice: None, ..r };
        assert_eq!(terminal_review(&Readback { choice: None, ..s.clone() }, &unknown, Some(scope())),
            Some(TerminalReview::Reverted(RevertReason::Cancelled)));
        assert_eq!(terminal_review(&s, &unknown, Some(scope())), Some(TerminalReview::Unverified));
        // Exact explicit Keep after a fresh review is still allowed even when
        // the policy changes at the identical physical mode.
        let kept = Readback { generation: r.generation + 1, phase: Phase::Confirmed,
            choice: Some(r.choice), ..s };
        assert!(matches!(terminal_review(&kept, &ReviewUi { decision: Some(true), ..r }, Some(scope())),
            Some(TerminalReview::Save(_))));
        assert!(preference::confirmed(&r, &kept).is_none());
    }

    #[test]
    fn m52f_review_action_requires_exact_painted_row_and_target() {
        let (mut s, mut r) = resolution_review_fixture();
        r.preview_frame = Some(10);
        r.last_frame = 11;
        s.current = Some(r.target);
        s.phase = Phase::Preview;
        s.remaining_ms = 5_000;
        let accept = |painted: &ReviewUi, state: &Readback, focus, keep|
            r.admits_decision(painted, Some(scope()), state, 11, focus, keep);
        assert!(accept(&r, &s, Some(row_id(KEEP)), true));
        assert!(accept(&r, &s, Some(row_id(CANCEL)), false));
        assert!(!accept(&r, &s, Some(row_id(CANCEL)), true), "old Confirm cannot use Cancel focus");
        assert!(!accept(&r, &s, Some(row_id(KEEP)), false), "old Cancel cannot use Confirm focus");
        assert!(!accept(&r, &s, Some(row_id(MODE)), true));
        assert!(!accept(&r, &s, None, true));
        let mut old_rate = r;
        old_rate.target.mhz = 60_000;
        assert!(!accept(&old_rate, &s, Some(row_id(KEEP)), true));
        let old_choice = ReviewUi { choice: ModeChoice::Override(r.target.into()), ..r };
        assert!(!accept(&old_choice, &s, Some(row_id(KEEP)), true));
        let old_policy = ReviewUi { original_choice: Some(ModeChoice::Auto), ..r };
        assert!(!accept(&old_policy, &s, Some(row_id(KEEP)), true));
        let mut replaced = s.clone();
        replaced.identity = Some([4;32]);
        assert!(!accept(&r, &replaced, Some(row_id(KEEP)), true));
        let new_rate = Readback { current: Some(Mode { mhz: 60_000, ..r.target }), ..s.clone() };
        assert!(!accept(&r, &new_rate, Some(row_id(KEEP)), true));
        assert!(!r.admits_decision(&r, Some(scope()), &s, 10, Some(row_id(KEEP)), true));
        assert!(!r.admits_decision(&r, Some(Scope { visit: 8, ..scope() }), &s,
            11, Some(row_id(KEEP)), true));
    }

    #[test]
    fn w53_internal_mode_review_terminal_restores_only_the_original_scope_and_mode() {
        let (mut s, mut r) = resolution_review_fixture();
        r.preview_frame = Some(10);
        r.decision = Some(true);
        s.phase = Phase::Reverted;
        s.detail = "Internal review expired".into();
        let classify = |s: &Readback| terminal_review(s, &r, Some(scope()));
        assert_eq!(classify(&s), Some(TerminalReview::Reverted(RevertReason::TimedOut)));
        assert!(RevertReason::TimedOut.notice().contains(t!("Confirmation timed out")));
        assert!(RevertReason::TimedOut.notice().contains(t!("Previous display mode restored.")));
        assert_ne!(RevertReason::TimedOut.notice(), t!("Could not save display settings."));
        assert_eq!(terminal_review(&s, &r, Some(Scope { owner: 8, ..scope() })), None);
        assert_eq!(terminal_review(&s, &r, Some(Scope { visit: 9, ..scope() })), None);
        assert_eq!(terminal_review(&s, &r, None), None);
        assert_eq!(classify(&Readback { ticket: Some(12), ..s.clone() }), None);
        for invalid in [
            Readback { current: Some(r.target), ..s.clone() },
            Readback { generation: r.generation + 1, ..s.clone() },
            Readback { identity: Some([4;32]), ..s.clone() },
            Readback { rotation: "270".into(), ..s.clone() },
            Readback { connector: "HDMI-A-1".into(), ..s.clone() },
            Readback { remaining_ms: 1, ..s.clone() },
            Readback { phase: Phase::Unavailable, ..s.clone() },
            Readback { phase: Phase::Idle, ..s.clone() },
        ] {
            assert_eq!(classify(&invalid), Some(TerminalReview::Unverified));
        }
        let cancelled = Readback { detail: "Internal mode cancelled".into(), ..s.clone() };
        let cancel = ReviewUi { decision: Some(false), ..r };
        assert_eq!(terminal_review(&cancelled, &cancel, Some(scope())),
            Some(TerminalReview::Reverted(RevertReason::Cancelled)));
        let unknown = Readback { detail: "private diagnostic".into(), ..s.clone() };
        assert_eq!(classify(&unknown), Some(TerminalReview::Reverted(RevertReason::Other)));
        assert!(!RevertReason::Other.notice().contains("private diagnostic"));

        let confirmed = Readback {
            phase: Phase::Confirmed, generation: r.generation + 1,
            current: Some(r.target), choice: Some(r.choice), ..s
        };
        let Some(TerminalReview::Save(record)) = classify(&confirmed) else {
            panic!("exact confirmation requires a private receipt");
        };
        assert!(receipt_matches(&r, confirmed.generation, &record, &confirmed));
        assert!(!receipt_matches(&r, confirmed.generation + 1, &record, &confirmed));
        assert_eq!(terminal_review(&confirmed, &cancel, Some(scope())), Some(TerminalReview::Unverified));
        assert_eq!(classify(&Readback { phase: Phase::Failed, ..confirmed.clone() }),
            Some(TerminalReview::Failed));
        assert_eq!(classify(&Readback { phase: Phase::Preview, ..confirmed }), None);
    }

    #[test]
    fn m49u_internal_preview_rollback_does_not_reuse_a_shrunk_or_wrong_rate_choice() {
        use std::{cell::{Cell, RefCell}, rc::Rc};

        fn frame<R>(textures: &mut crate::test_textures::FrameTextures, ctx: &egui::Context,
            input: egui::RawInput, mut body: impl FnMut(&mut egui::Ui) -> R) -> R {
            let mut result = None;
            let mut out = ctx.run_ui(input, |ui| { result = Some(body(ui)); });
            textures.finish(&mut out);
            result.unwrap()
        }

        super::super::super::tests::with_slim_settings_host(|ctx, app| {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(850.0, 500.0));
            let mut textures = crate::test_textures::FrameTextures::default();
            let input = || egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
            let scope = scope();
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open_settings_at(DISPLAY, 1.0);
            bp.focus.current = Some(row_id(MODE));
            let mut initial = fixture();
            let original = initial.current.unwrap();
            let alternative = Mode { width: 720, height: 1280, ..original };
            initial.choice = Some(ModeChoice::Override(original.into()));
            initial.resolutions = vec![original.into(), alternative.into()];
            let mut narrow = initial.clone();
            narrow.resolutions = vec![original.into()];
            let observed = Rc::new(RefCell::new(initial.clone()));
            let attempts = Rc::new(Cell::new(0));
            let accepted = Rc::new(Cell::new(0));
            let select = {
                let (observed, attempts, accepted) = (observed.clone(), attempts.clone(), accepted.clone());
                move |_: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
                      owner: Scope, source: &Readback, choice: ModeChoice, return_row| {
                    start_checked(f, ctx, owner, Some(scope), source, choice, return_row, |source, choice| {
                        attempts.set(attempts.get() + 1);
                        // The injected observer applies the native guardian's exact-source
                        // rule; it has no display backend or writable preference.
                        if *source != *observed.borrow() {
                            return Err("Synthetic candidate roster changed".into());
                        }
                        let number = accepted.get() + 1;
                        accepted.set(number);
                        assert_eq!(choice, ModeChoice::Override(alternative.into()));
                        Ok(70 + number)
                    });
                }
            };
            let projection = |s: &Readback| {
                let rows = idle_rows_with(s, scope, select.clone());
                let row = rows.into_iter().find(|r| matches!(r, Row::Choice { key, .. } if key == MODE)).unwrap();
                let Row::Choice { value, step, .. } = row else { unreachable!() };
                (value, step)
            };
            let (initial_label, painted) = projection(&initial);
            assert_eq!(initial_label, "1920 × 1080 @ 120.000 Hz");
            let menu = painted.menu.as_ref().unwrap();
            let old_keys = menu.entries.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>();
            assert_eq!(menu.selected, Some(1));
            assert_eq!(menu.entries[2].1, "1280 × 720 @ 120.000 Hz");

            // The same generation can expose a smaller catalogue before the old
            // painted effect runs. A failed begin is not an active review.
            *observed.borrow_mut() = narrow.clone();
            let mut run = Some(painted.run);
            let actions = frame(&mut textures, ctx, input(), |ui| {
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view: screen, pad: 24.0, now: 1.0, x: false, y: false, lt: false,
                    rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                if let Some(run) = run.take() { run(&mut bp, &mut f, ui.ctx(), ChoiceChange::Pick(2)); }
                actions
            });
            assert!(matches!(&actions[..], [Action::Toast(note)] if note == t!("Could not save display settings.")));
            assert!(review(ctx).is_none());
            assert_eq!((attempts.get(), accepted.get()), (1, 0));
            assert_eq!(bp.focus.current, Some(row_id(MODE)));
            let (label, rebuilt) = projection(&narrow);
            assert_eq!(label, initial_label);
            let rebuilt = rebuilt.menu.unwrap();
            assert_eq!(rebuilt.selected, Some(1));
            assert_eq!(rebuilt.entries.len(), 2);
            assert!(rebuilt.entries.iter().all(|(key, _)| !old_keys.contains(key)));

            for (phase, exact) in [(Phase::Failed, true), (Phase::Reverted, true), (Phase::Reverted, false)] {
                // A fresh selection may start once a matching catalogue returns.
                *observed.borrow_mut() = initial.clone();
                let mut run = Some(projection(&initial).1.run);
                let actions = frame(&mut textures, ctx, input(), |ui| {
                    let mut actions = Vec::new();
                    let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                        s: 1.0, view: screen, pad: 24.0, now: 1.0, x: false, y: false, lt: false,
                        rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                    if let Some(run) = run.take() { run(&mut bp, &mut f, ui.ctx(), ChoiceChange::Pick(2)); }
                    actions
                });
                assert!(actions.is_empty());
                let r = review(ctx).unwrap();
                assert_eq!(r.target, alternative);
                assert_eq!(review_return(ctx, &r), MODE);
                let mut cancels = 0;
                let mut writes = 0;
                let mut stage = |source: &Readback, bp: &mut BigPicture| {
                    frame(&mut textures, ctx, input(), |ui| {
                        let mut actions = Vec::new();
                        let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                            s: 1.0, view: screen, pad: 24.0, now: 1.0, x: false, y: false, lt: false,
                            rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        let rows = step_review_pass(bp, &mut f, ui.ctx(), Some(scope), ui.ctx().cumulative_frame_nr(),
                            source, |_, _| cancels += 1, |_, _| {}, |_, _, _, _| { writes += 1; Ok(()) });
                        (rows, actions)
                    })
                };

                let applying = Readback { phase: Phase::Applying, ticket: Some(r.ticket), remaining_ms: 8_000,
                    ..initial.clone() };
                let (rows, actions) = stage(&applying, &mut bp);
                assert!(actions.is_empty());
                assert!(matches!(&rows.unwrap()[..], [Row::Choice { key, .. }] if key == MODE));
                let preview = Readback { phase: Phase::Preview, current: Some(alternative), ..applying };
                if phase == Phase::Reverted {
                    let (rows, actions) = stage(&preview, &mut bp);
                    assert!(matches!(&rows.unwrap()[..], [Row::Choice { .. }, Row::Button { key, .. }, Row::Button { .. }] if key == CANCEL));
                    assert!(actions.is_empty());
                    assert_eq!(bp.focus.current, Some(row_id(CANCEL)));
                    let mut pending = review(ctx).unwrap();
                    assert!(pending.deliberate(Some(scope), &preview, ctx.cumulative_frame_nr()));
                    // Inject the received Cancel acknowledgement, not a device command.
                    pending.decision = Some(false);
                    store_review(ctx, pending);
                }
                let mut terminal = Readback { phase, ticket: Some(r.ticket), detail: "Internal mode cancelled".into(),
                    ..narrow.clone() };
                if !exact { terminal.current.as_mut().unwrap().mhz = 60_000; }
                let (rows, actions) = stage(&terminal, &mut bp);
                assert!(rows.is_none());
                assert_eq!(bp.focus.current, Some(row_id(MODE)));
                assert!(review(ctx).is_none());
                assert!(ctx.data(|d| d.get_temp::<ReviewReturn>(review_return_key())).is_none());
                assert!(matches!(&actions[..], [Action::Toast(note)] if match (phase, exact) {
                    (Phase::Failed, _) => note == t!("Display mode preview failed. Current output is not confirmed."),
                    (Phase::Reverted, true) => note.contains(t!("Previous display mode restored."))
                        && note.ends_with("1920 × 1080 @ 120.000 Hz"),
                    (Phase::Reverted, false) => note == t!("Output guardian receipt unavailable; restoration is not confirmed."),
                    _ => false,
                }));
                let (rows, actions) = stage(&terminal, &mut bp);
                assert!(rows.is_none() && actions.is_empty(), "late duplicate must not spend a receipt");
                assert_eq!((writes, cancels), (0, 0));

                let (label, fresh) = projection(&terminal);
                let fresh = fresh.menu.unwrap();
                let hz = if exact { "120.000 Hz" } else { "60.000 Hz" };
                assert!(label.ends_with(hz));
                assert_eq!(fresh.selected, Some(1));
                assert_eq!(fresh.entries.len(), 2);
                assert!(fresh.entries.iter().all(|(key, label)| !old_keys.contains(key) && label.ends_with(hz)));
            }
            assert_eq!((attempts.get(), accepted.get()), (4, 3));
        });
    }

    #[test]
    fn internal_receipt_io_does_not_block_frames() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (started_tx, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let timeout = Duration::from_secs(10);
        let pending = preference::PendingWrite::spawn(ctx.cumulative_frame_nr(), move |lease| {
            started_tx.send(()).unwrap();
            wait.recv_timeout(timeout).map_err(std::io::Error::other)?;
            if lease.covers(3) { Ok(()) } else { Err(std::io::ErrorKind::WouldBlock.into()) }
        }, move || done_tx.send(()).unwrap()).unwrap();
        started.recv_timeout(timeout).unwrap();
        let (mut s, mut r) = resolution_review_fixture();
        s.phase = Phase::Confirmed;
        s.current = Some(r.target);
        s.choice = Some(r.choice);
        s.generation += 1;
        r.preview_frame = Some(10);
        r.decision = Some(true);
        let original_scope = r.scope;
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut pass1_renewed = false;

        // Paint three actual native value cards with the same context while
        // the worker is blocked, including a discarded pass 0 on frame 2 that
        // commits on pass 1. Consume real font-atlas deltas and verify the
        // resulting textured meshes before processing their frees.
        for (i, width) in [640.0, 520.0, 780.0].into_iter().enumerate() {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 240.0));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if i == 1 && ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("synthetic layout reflow");
                }
                if !ui.ctx().will_discard() {
                    let frame = ui.ctx().cumulative_frame_nr();
                    assert!(pending.painted(frame));
                    if i == 1 && ui.ctx().current_pass_index() == 1 {
                        pass1_renewed = true;
                    }
                }
                assert_eq!(pending.take_result(), None);
                let rows = idle_rows(&s, original_scope);
                let Row::Choice { label, value, note, .. } = &rows[1] else { panic!("native resolution row") };
                let card = egui::Rect::from_min_size(egui::pos2(4.0, 4.0), egui::vec2(width - 8.0, 56.0));
                steam_skin_settings::paint_settings_value_row(ui.painter(), card, label,
                    (!note.is_empty()).then_some(note.as_str()), value, i == 0);
            });
            textures.with_frame(&mut out, |frame, output| {
                let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                assert!(meshes.iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                    if !m.indices.is_empty() && frame.image(m.texture_id).is_some())));
            });
        }
        assert!(pass1_renewed);
        assert_eq!(ctx.cumulative_frame_nr(), 3);
        assert_eq!(pending.take_result(), None);
        release.send(()).unwrap();
        done.recv_timeout(timeout).unwrap();
        assert_eq!(pending.take_result(), Some(true));
        assert_eq!(pending.take_result(), None);
        pending.revoke();
        assert!(!pending.painted(3));
    }

    // Exercise the actual idle row callbacks and review pass with a synthetic
    // guardian. The callback substitutes only the begin boundary, never the
    // origin selection, terminal interpretation or focus redirection.
    fn replay_internal_row_focus() {
        use std::{cell::Cell, rc::Rc};

        super::super::super::tests::with_slim_settings_host(|ctx, app| {
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(800.0,540.0));
            let scope=scope();
            let ticket=55;
            let original=fixture().current.unwrap();
            let alternative=Mode{width:720,height:1280,..original};
            for (entry, old_choice, pick, expected) in [
                (AUTO,Some(ModeChoice::Override(original.into())),None,ModeChoice::Auto),
                (AUTO,None,Some(2),ModeChoice::Override(alternative.into())),
                (MODE,Some(ModeChoice::Auto),Some(2),ModeChoice::Override(alternative.into())),
            ] {
                for (phase, hotplug, leave_visit) in [
                    (Phase::Confirmed,false,false),
                    (Phase::Reverted,false,false),
                    (Phase::Reverted,true,false),
                    (Phase::Confirmed,false,true),
                ] {
                    let mut bp=BigPicture::default();
                    bp.active=true;
                    bp.open_settings_at(DISPLAY,1.0);
                    bp.focus.current=Some(row_id(entry));
                    let mut s=fixture();
                    s.choice=old_choice;
                    s.resolutions.push(alternative.into());
                    let begins=Rc::new(Cell::new(0));
                    let begin_count=begins.clone();
                    let select=move |_: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
                        owner: Scope, source: &Readback, choice: ModeChoice, return_row: &'static str| {
                        start_checked(f,ctx,owner,Some(scope),source,choice,return_row,|_,_| {
                            begin_count.set(begin_count.get()+1);
                            Ok(ticket)
                        });
                    };
                    let invoke = || {
                        let row=idle_rows_with(&s,scope,select.clone()).into_iter()
                            .find(|row| matches!(row,Row::Toggle{key,..}|Row::Choice{key,..} if key==entry))
                            .expect("actual source row");
                        let action=match (row,pick) {
                            (Row::Toggle{act,on:false,enabled:true,..},None) => act,
                            (Row::Choice{step,..},Some(index)) => {
                                assert_eq!(step.menu.as_ref().map(|m|m.entries.len()),Some(3));
                                act(move |bp,f,ctx| (step.run)(bp,f,ctx,ChoiceChange::Pick(index)))
                            },
                            _ => panic!("source row should admit this transaction"),
                        };
                        let Act::Effect(run)=action else {panic!("actual source row effect")};
                        run
                    };
                    let mut effects=Some((invoke(),invoke()));
                    let mut actions=Vec::new();
                    let mut f=Frame{app:&mut *app,actions:&mut actions,t:ui::Theme::default(),
                        s:1.0,view:screen,pad:24.0,now:1.0,x:false,y:false,lt:false,
                        rt:false,lb:false,rb:false,start:false,stick_scroll:0.0};
                    let input=||egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()};
                    let mut out=ctx.run_ui(input(),|ui| {
                        if let Some((run,duplicate))=effects.take() {
                            run(&mut bp,&mut f,ui.ctx());
                            duplicate(&mut bp,&mut f,ui.ctx());
                        }
                    });
                    textures.finish(&mut out);
                    let r=review(ctx).expect("review opened once");
                    assert_eq!((r.choice,r.ticket,review_return(ctx,&r)),(expected,ticket,entry));
                    assert_eq!(begins.get(),1);
                    let mut preview=s.clone();
                    preview.current=Some(r.target);
                    preview.phase=Phase::Preview;
                    preview.ticket=Some(ticket);
                    preview.remaining_ms=9000;
                    let mut unexpected_cancel=0;
                    let mut writes=0;
                    let mut first=None;
                    let mut out=ctx.run_ui(input(),|ui| {
                        let frame=ui.ctx().cumulative_frame_nr();
                        let rows=step_review_pass(&mut bp,&mut f,ui.ctx(),Some(scope),frame,&preview,
                            |_,_|unexpected_cancel+=1,|_,_|{},|_,_,_,_|{writes+=1;Ok(())});
                        first=rows.and_then(|rows| rows.into_iter().find_map(|row|
                            if let Row::Button{key,..}=row {Some(key)} else {None}));
                    });
                    textures.finish(&mut out);
                    assert_eq!(first.as_deref(),Some(CANCEL));
                    let mut painted=review(ctx).expect("fresh preview");
                    let frame=painted.preview_frame.expect("first preview frame");
                    assert_eq!(bp.focus.current,Some(row_id(CANCEL)));
                    assert!(!painted.deliberate(Some(scope),&preview,frame));
                    assert!(painted.deliberate(Some(scope),&preview,frame+1));
                    assert_eq!(writes,0);
                    painted.decision=Some(phase==Phase::Confirmed);
                    store_review(ctx,painted);
                    preview.phase=phase;
                    preview.remaining_ms=0;
                    if phase==Phase::Confirmed {
                        preview.generation+=1;
                        preview.choice=Some(expected);
                    } else {
                        preview.current=Some(original);
                        preview.detail="Internal mode cancelled".into();
                    }
                    if hotplug {
                        preview.generation+=1;
                        preview.identity=Some([4;32]);
                    }
                    let after=if leave_visit {Some(Scope{visit:scope.visit+1,..scope})} else {Some(scope)};
                    let new_focus="disp-max-game-resolution";
                    if leave_visit || hotplug {focus_row(&mut bp,new_focus);}
                    for _ in 0..2 {
                        let mut out=ctx.run_ui(input(),|ui| {
                            let _=step_review_pass(&mut bp,&mut f,ui.ctx(),after,ui.ctx().cumulative_frame_nr(),
                                &preview,|_,_|unexpected_cancel+=1,|_,_|{},|_,_,_,_|{writes+=1;Ok(())});
                        });
                        textures.finish(&mut out);
                        assert_eq!(bp.focus.current,Some(row_id(if leave_visit || hotplug {new_focus} else {entry})));
                        assert!(review(ctx).is_none());
                        assert!(ctx.data(|d|d.get_temp::<ReviewReturn>(review_return_key())).is_none());
                    }
                    assert_eq!(unexpected_cancel,0);
                    assert_eq!(begins.get(),1);
                    assert_eq!(writes,usize::from(phase==Phase::Confirmed && !leave_visit && !hotplug));
                }
            }
        });
    }

    #[test]
    fn w52_internal_resolution_cancel_first_and_exact_later_frame() {
        replay_internal_row_focus();
        let mut s=fixture();s.ticket=Some(11);s.phase=Phase::Preview;s.remaining_ms=9000;
        let r=ReviewUi{scope:scope(),generation:7,ticket:11,choice:ModeChoice::Auto,
            identity:[3;32],original:s.current.unwrap(),original_choice:s.choice,target:s.current.unwrap(),rotation:"90",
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
        assert!(!ReviewUi { decision: Some(false), ..r }.deliberate(Some(scope()), &s, 11));
        s.remaining_ms = 0;
        assert!(!r.deliberate(Some(scope()), &s, 11));
        s.remaining_ms = 9_000;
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

    #[test]
    fn w53_internal_mode_multipass_discard_preserves_review_lease_saved_and_terminal_fence() {
        use std::sync::mpsc;

        super::super::super::tests::with_slim_settings_host(|ctx, app| {
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(ctx);
            let mut bp = BigPicture::default();
            bp.active = true;
            apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(ctx);
            bp.open_settings_at(DISPLAY, 1.0);
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(930.0, 430.0));
            let test_scope = Scope {
                visit: bp.page_focus_epoch,
                wake: current_wake_epoch(),
                owner: app.state.steam_id,
                login: app.state.launch_epoch,
                viewport: ctx.viewport_id(),
            };

            let (mut preview_s, mut r) = resolution_review_fixture();
            r.scope = test_scope;
            r.last_frame = ctx.cumulative_frame_nr();
            preview_s.phase = Phase::Preview;
            preview_s.current = Some(r.target);
            preview_s.remaining_ms = 5_000;
            store_review(ctx, r);

            let mut cancels = 0usize;
            let mut keeps = 0usize;
            let mut queued = 0usize;

            // Frame N: normal preview paint establishes preview_frame and CANCEL focus.
            let mut frame_n = 0u64;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                frame_n = ui.ctx().cumulative_frame_nr();
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view: screen, pad: 24.0, now: 1.0,
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                let rows = step_review_pass(&mut bp, &mut f, ui.ctx(), Some(test_scope), frame_n, &preview_s,
                    |_, _| cancels += 1, |_, _| keeps += 1, |_, _, _, _| { queued += 1; Ok(()) });
                assert!(rows.is_some());
            });
            textures.finish(&mut out);
            assert_eq!(cancels, 0);
            assert_eq!(bp.focus.current, Some(row_id(CANCEL)));
            assert_eq!(review(ctx).unwrap().last_frame, frame_n);
            assert_eq!(review(ctx).unwrap().preview_frame, Some(frame_n));

            // Frame N+1: pass 0 requests discard; pass 1 commits and advances ReviewUi.last_frame.
            let mut pass0_last_frame = None;
            let mut pass1_last_frame = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                if ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("synthetic multipass layout reflow");
                }
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view: screen, pad: 24.0, now: 1.016,
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                let rows = step_review_pass(&mut bp, &mut f, ui.ctx(), Some(test_scope), frame, &preview_s,
                    |_, _| cancels += 1, |_, _| keeps += 1, |_, _, _, _| { queued += 1; Ok(()) });
                assert!(rows.is_some());
                if ui.ctx().current_pass_index() == 0 {
                    pass0_last_frame = Some(review(ctx).unwrap().last_frame);
                } else {
                    pass1_last_frame = Some(review(ctx).unwrap().last_frame);
                }
            });
            textures.finish(&mut out);
            assert_eq!(pass0_last_frame, Some(frame_n));
            assert_eq!(pass1_last_frame, Some(frame_n + 1));
            assert_eq!(cancels, 0);

            // Frame N+2: ReviewUi still matches and does not cancel.
            let mut n2_matches = false;
            let mut n2_deliberate = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                let current = review(ctx).unwrap();
                n2_matches = current.matches(Some(test_scope), &preview_s, frame);
                n2_deliberate = current.deliberate(Some(test_scope), &preview_s, frame);
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view: screen, pad: 24.0, now: 1.032,
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                let rows = step_review_pass(&mut bp, &mut f, ui.ctx(), Some(test_scope), frame, &preview_s,
                    |_, _| cancels += 1, |_, _| keeps += 1, |_, _, _, _| { queued += 1; Ok(()) });
                assert!(rows.is_some());
            });
            textures.finish(&mut out);
            assert!(n2_matches && n2_deliberate);
            assert_eq!(cancels, 0);

            // Frame N+3: discarded pass 0 must NOT consume terminal save receipt; pass 1 consumes it.
            let mut decided = review(ctx).unwrap();
            decided.decision = Some(true);
            store_review(ctx, decided);
            let mut confirmed_s = preview_s.clone();
            confirmed_s.phase = Phase::Confirmed;
            confirmed_s.generation = decided.generation + 1;
            confirmed_s.choice = Some(decided.choice);
            confirmed_s.remaining_ms = 0;

            let mut pass0_kept_review = false;
            let mut pass0_queued = usize::MAX;
            let mut pass0_actions = usize::MAX;
            let mut pass1_cleared_review = false;
            let mut pass1_queued = 0usize;
            let mut pass1_actions = 0usize;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                if ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("synthetic terminal multipass reflow");
                }
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view: screen, pad: 24.0, now: 1.048,
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                let _ = step_review_pass(&mut bp, &mut f, ui.ctx(), Some(test_scope), frame, &confirmed_s,
                    |_, _| cancels += 1, |_, _| keeps += 1, |_, _, _, _| { queued += 1; Ok(()) });
                if ui.ctx().current_pass_index() == 0 {
                    pass0_kept_review = review(ctx).is_some();
                    pass0_queued = queued;
                    pass0_actions = f.actions.len();
                } else {
                    pass1_cleared_review = review(ctx).is_none();
                    pass1_queued = queued;
                    pass1_actions = f.actions.len();
                }
            });
            textures.finish(&mut out);
            assert!(pass0_kept_review && pass0_queued == 0 && pass0_actions == 0);
            assert!(pass1_cleared_review && pass1_queued == 1 && pass1_actions == 1);
            assert_eq!(bp.focus.current, Some(row_id(MODE)));
            assert_eq!(cancels, 0);
            assert!(keeps > 0);

            // PendingWrite lease renewal & SavedUi continuity across a discarded pass 0 -> pass 1.
            let (_, record) = keep_720_fixture();
            let temp = tempfile::tempdir().unwrap();
            let history_path = temp.path().join("multipass-history.json");
            preference::persist_at(&record, &history_path, || true).unwrap();
            let mut idle_s = fixture();
            idle_s.generation = confirmed_s.generation + 1;
            let guard = GuardView { access: GuardAccess::Observed, readback: idle_s };
            let saved_scope = SavedScope::verified(test_scope, &guard, PanelMode::guardian(&guard.readback)).unwrap();

            let timeout = Duration::from_secs(10);
            let deadline = Instant::now() + Duration::from_millis(1_500);
            loop {
                let mut loaded = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                    loaded = saved_panel_with(ui.ctx(), Some(saved_scope), |d, c| {
                        preference::PendingRead::at_path(d, c, history_path.clone())
                    }).is_some();
                });
                textures.finish(&mut out);
                if loaded { break; }
                assert!(Instant::now() < deadline, "SavedUi did not finish loading");
                std::thread::sleep(Duration::from_millis(10));
            }

            let base_frame = ctx.cumulative_frame_nr();
            let target_lease_frame = base_frame + 1;
            let (started_tx, started) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            let (done_tx, done) = mpsc::channel();
            let work = preference::PendingWrite::spawn(base_frame.saturating_sub(1), move |lease| {
                started_tx.send(()).unwrap();
                wait.recv_timeout(timeout).map_err(std::io::Error::other)?;
                if lease.covers(target_lease_frame) { Ok(()) } else { Err(std::io::ErrorKind::WouldBlock.into()) }
            }, move || { let _ = done_tx.send(()); }).unwrap();
            started.recv_timeout(timeout).unwrap();
            let job = ReceiptWriteUi {
                review: decided,
                confirmed_generation: confirmed_s.generation,
                record,
                work,
            };
            ctx.data_mut(|d| d.insert_temp(receipt_key(), job));

            // Frame M+1: pass 0 requests discard; pass 1 renews both PendingWrite lease and SavedUi.
            let mut m1_saved_pass1 = None;
            let mut m1_pass1_ran = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                if ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("synthetic lease and saved reflow");
                }
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view: screen, pad: 24.0, now: 1.1,
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                handle_receipt_job(ui.ctx(), &mut f, Some(test_scope), frame);
                let shown = saved_panel_with(ui.ctx(), Some(saved_scope), |_, _| {
                    panic!("SavedUi must not be re-started after multipass discard");
                });
                if ui.ctx().current_pass_index() == 1 && !ui.ctx().will_discard() {
                    m1_pass1_ran = true;
                    m1_saved_pass1 = shown;
                }
            });
            textures.finish(&mut out);
            assert!(m1_pass1_ran);
            assert_eq!(m1_saved_pass1.unwrap().label(), "1280 × 720 @ 120.000 Hz");
            assert!(receipt_job(ctx).is_some());

            // Frame M+2: lease is still alive and SavedUi is still intact without re-reading.
            let mut m2_saved = None;
            let mut m2_job_alive = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                assert_eq!(frame, target_lease_frame);
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view: screen, pad: 24.0, now: 1.116,
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                handle_receipt_job(ui.ctx(), &mut f, Some(test_scope), frame);
                m2_job_alive = receipt_job(ui.ctx()).is_some();
                m2_saved = saved_panel_with(ui.ctx(), Some(saved_scope), |_, _| {
                    panic!("SavedUi must remain cached on frame M+2");
                });
            });
            textures.finish(&mut out);
            assert!(m2_job_alive);
            assert_eq!(m2_saved.unwrap().label(), "1280 × 720 @ 120.000 Hz");

            // Release worker and confirm lease succeeded without failure toast.
            release.send(()).unwrap();
            done.recv_timeout(timeout).unwrap();
            let mut m3_actions = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                let mut f = Frame { app: &mut *app, actions: &mut m3_actions, t: ui::Theme::default(),
                    s: 1.0, view: screen, pad: 24.0, now: 1.132,
                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                handle_receipt_job(ui.ctx(), &mut f, Some(test_scope), frame);
            });
            textures.finish(&mut out);
            assert!(receipt_job(ctx).is_none());
            assert!(m3_actions.is_empty());
        });
    }
}
