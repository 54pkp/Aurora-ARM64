//! Native Display color editor. The Settings visit is navigation only;
//! every edit still crosses the existing confirmed color broker and CAS.
use super::*;

const BACK_KEY: &str = "disp-color-readout-back";
const PRESET_KEY: &str = "disp-color-preset";
const VIBRANCE_KEY: &str = "disp-vibrancy";
const TEMP_KEY: &str = "disp-color-temp";
const RESET_KEY: &str = "disp-color-reset";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Control { Vibrance, Temperature, Preset, Reset, Back }

impl Control {
    const ALL: [Self; 5] = [Self::Vibrance, Self::Temperature, Self::Preset, Self::Reset, Self::Back];
    fn key(self) -> &'static str {
        match self { Self::Vibrance => VIBRANCE_KEY, Self::Temperature => TEMP_KEY,
            Self::Preset => PRESET_KEY, Self::Reset => RESET_KEY, Self::Back => BACK_KEY }
    }
    fn id(self) -> Id { Id::unique(("bp-set-row", DISPLAY, self.key())) }
    fn index(self) -> usize { Self::ALL.iter().position(|&c| c == self).unwrap_or(4) }
    fn rail(self) -> bool { matches!(self, Self::Vibrance | Self::Temperature) }
    fn steppable(self) -> bool { self.rail() || self == Self::Preset }
}

type Visit = DisplayColorVisit;

fn scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Visit> {
    (bp.page() == Page::Settings && bp.is_steam_skin() && !bp.in_game()
        && bp.settings.section == DISPLAY && ctx.viewport_id() == egui::ViewportId::ROOT)
        .then(|| Visit { owner: f.app.state.steam_id, launch: f.app.state.launch_epoch,
            connection: f.app.state.connection_attempt, epochs: f.app.qam_identity_epochs(),
            page: bp.page_focus_epoch, page_since: bp.page_since.to_bits(), viewport: ctx.viewport_id() })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Witness {
    prefs: ColorEditWitness,
    feedback: RuntimeOutputFeedback,
    wake: u64,
    // Existing authenticated SDR output/context revision; distinct from the
    // coarse HDR/mapping flags and the global preference CAS revision.
    output_identity: Option<(u64, u64)>,
    editable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    area: Rect,
    pixels_per_point: f32,
    unit: f32,
    text_scale: f32,
    cards: [Rect; 5],
    targets: [Rect; 5],
}

impl Geometry {
    fn reflow_anchor(self, prior: Option<Self>, focus: Option<Control>, manual_scroll: bool) -> Option<Rect> {
        if manual_scroll || prior.is_none_or(|prior| self == prior) { return None; }
        let card = self.cards[focus?.index()];
        card.is_positive().then_some(card)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Presentation {
    frame: u64,
    geometry: Geometry,
    witness: Witness,
    targets: [Rect; 5],
    visible: [bool; 5],
    focus: Option<Control>,
    active: bool,
}

#[derive(Clone, Copy, Debug)]
struct Contact {
    control: Control,
    target: Rect,
}

impl Contact {
    fn ratio(self, shown: Presentation, pointer: PointerInput) -> Option<f32> {
        let i = self.control.index();
        if self.target != shown.targets[i] || !shown.visible[i]
            || (self.control != Control::Back && !shown.witness.editable)
        {
            return None;
        }
        let position = pointer.position?;
        if !position.x.is_finite() || !position.y.is_finite() { return None; }
        if self.control.rail() {
            // A press must start in the registered hit target. Once seized,
            // retain only its vertical drag lane; x may overshoot either end.
            let dy = self.target.top() - shown.geometry.targets[i].top();
            let lane = shown.geometry.cards[i].translate(vec2(0.0, dy));
            if position.y < lane.top() || position.y > lane.bottom() {
                return None;
            }
            let (start, end, _) = rail_segment(self.target, shown.geometry.unit);
            (end.x > start.x).then(|| ((position.x - start.x) / (end.x - start.x)).clamp(0.0, 1.0))
        } else {
            self.target.contains(position).then(||
                ((position.x - self.target.left()) / self.target.width().max(1.0)).clamp(0.0, 1.0))
        }
    }
}

// Same exact presentation across frames, including the committed preference
// and actual output/wake protection. Intermediate observations retire the
// original gesture even when the next visible value is identical.
#[derive(Clone, Debug, Default)]
struct InputGate {
    prior: Option<Presentation>,
    contact: Option<Contact>,
    neutral: bool,
}

#[derive(Clone, Copy)]
struct PointerInput { down: bool, pressed: bool, released: bool, position: Option<egui::Pos2> }

impl InputGate {
    fn begin(&mut self, shown: Presentation, pointer: PointerInput) -> bool {
        let stable = self.prior.is_some_and(|prior|
            prior.frame.checked_add(1) == Some(shown.frame) && prior.active && shown.active
            && prior.witness == shown.witness && prior.geometry == shown.geometry
            && prior.targets == shown.targets
            && prior.visible == shown.visible);
        if !stable { self.contact = None; self.neutral = false; }
        let ready = stable && self.neutral;
        if !pointer.pressed && !pointer.down && !pointer.released { self.neutral = shown.active; }
        ready
    }
    fn pointer(&mut self, shown: Presentation, ready: bool, pointer: PointerInput,
        hit: Option<Control>) -> Option<(Control, f32)>
    {
        if !ready { self.contact = None; return None; }
        if pointer.pressed {
            self.contact = hit.filter(|c| shown.visible[c.index()]
                && (*c == Control::Back || shown.witness.editable)
                && pointer.position.is_some_and(|position| shown.targets[c.index()].contains(position)))
                .map(|control| Contact { control, target: shown.targets[control.index()] });
        }
        let ratio = self.contact.and_then(|contact| contact.ratio(shown, pointer));
        if ratio.is_none() { self.contact = None; }
        if pointer.released {
            return Some((self.contact.take()?.control, ratio?));
        }
        if !pointer.down && !pointer.pressed { self.contact = None; }
        None
    }
    fn preview(&self, shown: Presentation, pointer: PointerInput) -> Option<Intent> {
        if !shown.active || !pointer.down || pointer.released { return None; }
        let contact = self.contact.filter(|contact| contact.control.rail())?;
        let ratio = contact.ratio(shown, pointer)?;
        Some(rail_pick(contact.control, ratio, shown.witness.prefs.settings))
    }
    fn finish(&mut self, shown: Presentation) { self.prior = Some(shown); }
}

#[derive(Clone)]
struct Editor { visit: Visit, gate: InputGate, layout_geometry: Option<Geometry>,
    session: SdrSession, verified: bool, read_after: std::time::Instant,
    model_basis: Option<Witness> }

#[derive(Clone)]
struct SdrSession {
    // Navigation coordinates alone can repeat on Back -> reopen.
    serial: std::sync::Arc<()>, visit: Visit, wake: u64, root: std::path::PathBuf,
    lease: std::sync::Weak<()>,
}
impl SdrSession {
    fn new(visit: Visit, lease: std::sync::Weak<()>) -> Self {
        Self { serial: std::sync::Arc::new(()), visit, wake: current_wake_epoch(),
            root: client::store::config_dir_for_read(), lease }
    }
    fn active(&self) -> bool { self.lease.strong_count() != 0 }
    fn matches(&self, other: &Self) -> bool {
        self.active() && other.active() && std::sync::Arc::ptr_eq(&self.serial, &other.serial)
            && self.visit == other.visit && self.wake == other.wake && self.root == other.root
    }
}

#[derive(Clone, Copy)]
enum SdrWork { Read, Save { expected: DisplayColorPersist, desired: DisplayColorPersist, witness: Witness } }
struct SdrResult {
    result: std::io::Result<DisplayColorPersist>,
    refresh: Option<DisplayColorPersist>,
}
// The UI thread may retain a value-free completion bit, never a retired
// worker's readback or write capability, for another current consumer.
#[derive(Default)]
struct SdrReply {
    value: std::sync::OnceLock<SdrResult>,
    settled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl SdrReply {
    fn get(&self) -> Option<&SdrResult> { self.value.get() }
    fn set(&self, value: SdrResult) -> std::result::Result<(), SdrResult> {
        let result = self.value.set(value);
        self.settled.store(true, std::sync::atomic::Ordering::Release);
        result
    }
}
struct PendingSdrReload {
    root: std::path::PathBuf,
    visit: std::sync::Weak<()>,
    wake: u64,
    revoked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    settled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl PendingSdrReload {
    fn settled_if_retired(&self, root: &std::path::Path, wake: u64) -> Option<bool> {
        use std::sync::atomic::Ordering::Acquire;
        if self.root.as_path() != root ||
            (self.visit.strong_count() != 0 && self.wake == wake && !self.revoked.load(Acquire)) {
            return None;
        }
        Some(self.settled.load(Acquire))
    }
}
#[derive(Clone)]
struct SdrJob {
    owner: SdrSession, painted: ColorEditWitness, work: SdrWork,
    reply: std::sync::Arc<SdrReply>,
    revoked: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
thread_local! {
    static PENDING_SDR_RELOADS: std::cell::RefCell<Vec<PendingSdrReload>> =
        const { std::cell::RefCell::new(Vec::new()) };
    // The same UI thread already owns the shared Settings/QAM color receipt. A later
    // publication (including A -> B -> A between editor frames) revokes the pending
    // worker's compare before replacing the file. No receipt is read off-thread.
    static SDR_RECEIPT_LEASE: std::cell::RefCell<std::sync::Weak<std::sync::atomic::AtomicBool>> =
        const { std::cell::RefCell::new(std::sync::Weak::new()) };
}

// The original editor alone can consume the result. Once it has retired,
// watch only the barrier, and let the currently visible drawer read its own
// configuration. Waiting costs no reads and is bounded by the existing retry.
pub(super) fn retired_save_requires_read(ctx: &egui::Context) -> bool {
    let (dirty, waiting) = PENDING_SDR_RELOADS.with(|slot| {
        let mut watches = slot.borrow_mut();
        if watches.is_empty() { return (false, false); }
        let root = client::store::config_dir_for_read();
        let wake = current_wake_epoch();
        let (mut dirty, mut waiting) = (false, false);
        watches.retain(|w| match w.settled_if_retired(&root, wake) {
            None => true,
            Some(false) => { waiting = true; true }
            Some(true) => { dirty = true; false }
        });
        (dirty, waiting)
    });
    if waiting { ctx.request_repaint_after(COLOR_READ_RETRY); }
    dirty
}

pub(super) fn revoke_sdr_receipt_lease() {
    SDR_RECEIPT_LEASE.with(|slot| if let Some(token) = slot.borrow().upgrade() {
        token.store(true, std::sync::atomic::Ordering::Release);
    });
}

impl SdrJob {
    fn editor_current(&self, ctx: &egui::Context, key: Id) -> bool {
        !self.revoked.load(std::sync::atomic::Ordering::Acquire) && self.owner.active()
            && ctx.data(|d| d.get_temp::<Editor>(key).is_some_and(|e| e.session.matches(&self.owner)))
    }
    fn perform(&self, read: impl Fn() -> std::io::Result<DisplayColorPersist>,
        write: impl FnOnce(&DisplayColorPersist, &DisplayColorPersist) -> std::io::Result<DisplayColorPersist>) -> SdrResult {
        match self.work {
            SdrWork::Read => SdrResult { result: read(), refresh: None },
            SdrWork::Save { expected, desired, .. } => {
                let result = write(&expected, &desired).and_then(|observed| confirmed_color_fields(&expected, &desired, observed));
                // Never replay the write. An independent read supplies the basis for the *next* gesture.
                let refresh = if result.is_err() { read().ok() } else { None };
                SdrResult { result, refresh }
            }
        }
    }
}

fn start_sdr_worker(f: &Frame, ctx: egui::Context, key: Id, job: SdrJob) {
    let repaint = ctx.clone();
    let completion = job.reply.clone();
    f.app._rt.spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            let path = job.owner.root.join(DISPLAY_COLOR_FILENAME);
            let current = || {
                if !job.editor_current(&ctx, key) || current_wake_epoch() != job.owner.wake ||
                    client::store::config_dir_for_read() != job.owner.root { return false; }
                if let SdrWork::Save { witness, .. } = job.work {
                    let feedback = scoped_output_feedback_for_wake(job.owner.wake);
                    if feedback != witness.feedback || current_sdr_identity(job.owner.wake) != witness.output_identity ||
                        hdr_feedback_protected(feedback, false, color_pass::live_output_hdr_active()) { return false; }
                }
                true
            };
            job.perform(|| {
                if !current() { return Err(std::io::ErrorKind::WouldBlock.into()); }
                read_display_color_from_path(&path)
            }, |expected, desired| {
                if !current() || client::store::config_dir() != job.owner.root { return Err(std::io::ErrorKind::WouldBlock.into()); }
                persist_display_color_at(&path, expected, desired, &current)
            })
        }).await.unwrap_or_else(|_| SdrResult { result: Err(std::io::Error::other("display preference worker stopped")), refresh: None });
        let _ = completion.set(result);
        repaint.request_repaint();
    });
}

// One slot survives closing the view: Back releases input, not a promise that
// an already-submitted atomic rename was undone. A new visit waits for that
// worker and performs its own fresh read. Neither its receipt nor its toast migrates.
fn launch_sdr(ctx: &egui::Context, key: Id, f: &Frame, session: &SdrSession, painted: ColorEditWitness,
    work: SdrWork, dispatch: &mut impl FnMut(&Frame, egui::Context, Id, SdrJob)) -> bool {
    let id = key.with("sdr-io");
    let job = ctx.data_mut(|d| {
        if d.get_temp::<SdrJob>(id).is_some() { return None; }
        let job = SdrJob { owner: session.clone(), painted, work, reply: Default::default(), revoked: Default::default() };
        d.insert_temp(id, job.clone()); Some(job)
    });
    if let Some(job) = job {
        if matches!(job.work, SdrWork::Save { .. }) {
            SDR_RECEIPT_LEASE.with(|slot| *slot.borrow_mut() = std::sync::Arc::downgrade(&job.revoked));
            PENDING_SDR_RELOADS.with(|slot| slot.borrow_mut().push(PendingSdrReload {
                root: job.owner.root.clone(), wake: job.owner.wake, visit: job.owner.lease.clone(),
                revoked: job.revoked.clone(), settled: job.reply.settled.clone(),
            }));
        }
        dispatch(f, ctx.clone(), key, job); true
    } else { false }
}

fn sdr_frame(editor: &mut Editor, bp: &mut BigPicture, ctx: &egui::Context, key: Id, f: &mut Frame,
    dispatch: &mut impl FnMut(&Frame, egui::Context, Id, SdrJob),
    observe: &mut impl FnMut(&mut BigPicture, &Frame, &egui::Context) -> (Witness, Option<&'static str>)) -> Option<&'static str> {
    let id = key.with("sdr-io");
    let now = std::time::Instant::now();
    if editor.session.wake != current_wake_epoch() || editor.session.root != client::store::config_dir_for_read() {
        editor.session = SdrSession::new(editor.visit, editor.session.lease.clone());
        editor.verified = false; editor.read_after = now; editor.gate = InputGate::default();
        editor.model_basis = None;
        ctx.data_mut(|d| d.insert_temp(key, editor.clone()));
    }
    if let Some(job) = ctx.data(|d| d.get_temp::<SdrJob>(id)) {
        let same = editor.session.matches(&job.owner) && !f.app.demo && !f.app.exiting;
        let basis = bp.settings.color_edit_witness() == job.painted;
        let eligible = match job.work {
            SdrWork::Read => true,
            SdrWork::Save { witness: painted, .. } => {
                let (current, _) = observe(bp, f, ctx);
                current == painted && current.editable
            }
        };
        if !same || !basis || !eligible { job.revoked.store(true, std::sync::atomic::Ordering::Release); }
        let Some(reply) = job.reply.get() else {
            return Some(if same && matches!(job.work, SdrWork::Save { .. }) { t!("Saving…") } else { t!("Pending") });
        };
        ctx.data_mut(|d| d.remove::<SdrJob>(id));
        if same && basis && eligible && !job.revoked.load(std::sync::atomic::Ordering::Acquire) {
            let observed = reply.result.as_ref().ok().copied().or(reply.refresh);
            if matches!(job.work, SdrWork::Save { .. }) && let Err(e) = &reply.result {
                display_save_error(f.actions, t!("Could not save display settings."), e.kind().into());
            }
            if let Some(observed) = observed {
                if matches!(job.work, SdrWork::Save { .. }) {
                    PENDING_SDR_RELOADS.with(|slot| slot.borrow_mut().retain(|w|
                        !std::sync::Arc::ptr_eq(&w.settled, &job.reply.settled)));
                }
                publish_display_readback(&mut bp.settings, ctx, observed);
                bp.settings.color_loaded = true; editor.verified = true;
            } else {
                // No confirmed result, including the case of a failed read after a
                // rename. Release this job as a basis for the independent reader.
                job.revoked.store(true, std::sync::atomic::Ordering::Release);
                editor.verified = false; editor.read_after = now + COLOR_READ_RETRY;
                ctx.request_repaint_after(COLOR_READ_RETRY);
            }
        } else {
            editor.verified = false; editor.read_after = now;
        }
        editor.gate = InputGate::default();
    }
    if !editor.verified {
        if now >= editor.read_after && !f.app.demo && !f.app.exiting {
            launch_sdr(ctx, key, f, &editor.session, bp.settings.color_edit_witness(), SdrWork::Read, dispatch);
            return Some(t!("Pending"));
        }
        return Some(t!("Readback unavailable"));
    }
    None
}


fn editor_id(ctx: &egui::Context) -> Id { Id::unique(("display-color-editor", ctx.viewport_id())) }

fn recovery_focus(last_focus: Option<Id>, editable: bool) -> Control {
    if !editable {
        return Control::Back;
    }
    Control::ALL
        .into_iter()
        .find(|c| last_focus == Some(c.id()))
        .unwrap_or(Control::Vibrance)
}

fn retire_input(bp: &mut BigPicture) {
    bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.settings.pending_step = None;
    bp.settings.choice_ids.clear();
    bp.settings.choice_can_step_left.clear();
    bp.settings.root_row_ids.clear();
    bp.settings.root_rendered = false;
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
}

pub(super) fn open(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) {
    let Some(visit) = scope(bp, f, ctx) else { return; };
    if bp.settings.display_color_readout_parent.is_some() || settings_dropdown_open(bp)
        || settings_dropdown_closed_this_frame(bp, ctx) || ctx.current_pass_index() != 0
        || !display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(ctx)) { return; }
    let sc = bp.scroller("rows");
    let parent = (sc.pos, sc.target);
    sc.pos = 0.0;
    sc.target = 0.0;
    bp.settings.display_color_editor_lease = Some(std::sync::Arc::new(()));
    bp.settings.display_color_readout_parent = Some(parent);
    bp.settings.display_color_readout_focus_pending = false;
    // Preserve access to the diagnostic detail that the old color entry
    // disclosed, but the launcher projection now removes duplicate editors.
    bp.settings.display_color_expanded = true;
    retire_input(bp);
    bp.focus.redirect_direction(Control::Vibrance.id());
    bp.settings.last_focus = Some(Control::Vibrance.id());
    let key = editor_id(ctx);
    let lease = std::sync::Arc::downgrade(bp.settings.display_color_editor_lease.as_ref().expect("new editor visit"));
    let editor = Editor { visit, gate: InputGate::default(), layout_geometry: None,
        session: SdrSession::new(visit, lease), verified: false, read_after: std::time::Instant::now(),
        model_basis: None };
    ctx.data_mut(|d| d.insert_temp(key, editor));
    ctx.request_repaint();
}

fn close(bp: &mut BigPicture, ctx: &egui::Context) {
    bp.settings.retire_display_color_editor();
    let id = editor_id(ctx);
    ctx.data_mut(|d| d.remove::<Editor>(id));
    retire_input(bp);
    if SettingsPageLayout::close_display_color_readout(bp) { ctx.request_repaint(); }
}

fn current_sdr_identity(wake: u64) -> Option<(u64, u64)> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { crate::odin_sway::feedback::live_night_sdr_identity(wake) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = wake; None }
}

fn stable_output_identity(
    feedback: RuntimeOutputFeedback, wake: u64, current_wake: u64,
    before: Option<(u64, u64)>, after: Option<(u64, u64)>,
) -> bool {
    // The existing unmanaged fallback stays available; managed SDR needs a
    // current matching observation on both sides of the preference read.
    wake == current_wake && (!feedback.managed || (before.is_some() && before == after))
}

fn witness(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) -> (Witness, Option<&'static str>) {
    let wake = current_wake_epoch();
    let before = current_sdr_identity(wake);
    let prefs = bp.settings.color_edit_witness();
    if !f.app.demo && !f.app.exiting { refresh_display_feedback(ctx); }
    let reason = if f.app.demo || f.app.exiting || !bp.settings.color_loaded || color_read_unavailable() {
        Some(t!("Readback unavailable"))
    } else {
        current_color_guard_notice(scoped_output_feedback_for_wake(wake), bp.settings.independent_display_hdr_protection(),
            color_pass::live_output_hdr_active()).or_else(|| bp.settings.display_hdr_protected().then_some(t!("Display color adjustment is paused to preserve HDR color.")))
    };
    let feedback = scoped_output_feedback_for_wake(wake);
    let after = current_sdr_identity(wake);
    let stable = stable_output_identity(feedback, wake, current_wake_epoch(), before, after);
    let reason = reason.or_else(|| (!stable).then_some(t!("Unavailable")));
    (Witness { prefs, feedback, wake, output_identity: after,
        editable: reason.is_none() }, reason)
}

fn index(control: Control, colors: color_pass::DisplayColorSettings) -> (usize, usize) {
    match control {
        Control::Vibrance => (colors.vibrancy_index(), DISPLAY_VIBRANCY_STEPS.len()),
        Control::Temperature => (color_pass::DISPLAY_TEMP_STEPS_K.iter().enumerate()
            .min_by_key(|&(_, &v)| v.abs_diff(colors.temperature_k)).map_or(0, |(i, _)| i),
            color_pass::DISPLAY_TEMP_STEPS_K.len()),
        Control::Preset => (color_pass::ColorPreset::ALL.iter().position(|&p| p == colors.preset).unwrap_or(0),
            color_pass::ColorPreset::ALL.len()),
        _ => (0, 1),
    }
}

#[derive(Clone, Copy, Debug)]
enum Intent { Step(Control, i32), Pick(Control, usize), Reset, Back }

// A directional step crosses the exact displayed value, not its rounded
// painted notch. For an in-between value, that first notch may be the thumb.
fn directional_notch<T: PartialOrd>(steps: &[T], value: T, delta: i32) -> usize {
    let next = if delta > 0 {
        (steps.partition_point(|step| step <= &value) as i32).saturating_add(delta - 1)
    } else {
        (steps.partition_point(|step| step < &value) as i32).saturating_add(delta)
    };
    next.clamp(0, steps.len() as i32 - 1) as usize
}

fn edit(colors: &mut color_pass::DisplayColorSettings, intent: Intent) {
    let shown = colors.for_controls();
    let (control, next) = match intent {
        Intent::Reset => { colors.reset_to_default(); return; }
        Intent::Back | Intent::Step(_, 0) => return,
        Intent::Step(control, delta) => {
            let next = match control {
                Control::Vibrance => directional_notch(&DISPLAY_VIBRANCY_STEPS, shown.vibrancy, delta),
                Control::Temperature => directional_notch(&color_pass::DISPLAY_TEMP_STEPS_K, shown.temperature_k, delta),
                _ => {
                    let (i, count) = index(control, shown);
                    (i as i32).saturating_add(delta).clamp(0, count.saturating_sub(1) as i32) as usize
                }
            };
            (control, next)
        }
        Intent::Pick(control, i) => {
            let (_, count) = index(control, shown);
            (control, i.min(count.saturating_sub(1)))
        }
    };
    match control {
        Control::Vibrance if shown.vibrancy != DISPLAY_VIBRANCY_STEPS[next] =>
            colors.set_vibrancy(DISPLAY_VIBRANCY_STEPS[next]),
        Control::Temperature if shown.temperature_k != color_pass::DISPLAY_TEMP_STEPS_K[next] =>
            colors.set_temperature_k(color_pass::DISPLAY_TEMP_STEPS_K[next]),
        Control::Preset => colors.apply_preset(color_pass::ColorPreset::ALL[next]),
        _ => {}
    }
}

fn rail_segment(target: Rect, unit: f32) -> (egui::Pos2, egui::Pos2, f32) {
    let r = (8.0 * unit).min(target.width() * 0.12).min(target.height() * 0.25).max(0.5);
    let y = target.center().y;
    (pos2(target.left() + r, y), pos2(target.right() - r, y), r)
}

fn paint_rail(painter: &egui::Painter, control: Control, target: Rect, unit: f32,
    colors: Option<color_pass::DisplayColorSettings>, enabled: bool)
{
    let (start, end, r) = rail_segment(target, unit);
    if end.x > start.x {
        painter.line_segment([start, end], egui::Stroke::new(4.0 * unit, Color32::from_gray(75)));
        // An unverified rail has a track, but neither a selected range nor a thumb.
        let Some(colors) = colors else { return; };
        let (idx, count) = index(control, colors);
        let thumb = start.lerp(end, idx as f32 / (count - 1) as f32);
        painter.line_segment([start, thumb], egui::Stroke::new(4.0 * unit,
            if enabled { Color32::from_rgb(29, 161, 242) } else { Color32::from_gray(118) }));
        painter.circle_filled(thumb, r, if enabled { Color32::WHITE } else { Color32::from_gray(138) });
    }
}

fn rail_pick(control: Control, fraction: f32, colors: color_pass::DisplayColorSettings) -> Intent {
    let (_, count) = index(control, colors);
    Intent::Pick(control, (fraction * count.saturating_sub(1) as f32).round() as usize)
}

fn preview_settings(
    committed: color_pass::DisplayColorSettings, preview: Option<Intent>,
) -> color_pass::DisplayColorSettings {
    let mut visual = committed;
    if let Some(intent) = preview { edit(&mut visual, intent); }
    visual
}

fn vibrance_caption(value: f32) -> String { format!("{value:.2}×") }

fn temperature_caption(value: u32) -> String { format!("{value}K") }

fn preview_captions(control: Control) -> &'static [String] {
    use std::sync::LazyLock;
    static VIBRANCE: LazyLock<[String; DISPLAY_VIBRANCY_STEPS.len()]> =
        LazyLock::new(|| DISPLAY_VIBRANCY_STEPS.map(vibrance_caption));
    static TEMPERATURE: LazyLock<[String; color_pass::DISPLAY_TEMP_STEPS_K.len()]> =
        LazyLock::new(|| color_pass::DISPLAY_TEMP_STEPS_K.map(temperature_caption));
    match control {
        Control::Vibrance => &*VIBRANCE,
        Control::Temperature => &*TEMPERATURE,
        _ => &[],
    }
}

fn caption(control: Control, colors: color_pass::DisplayColorSettings) -> (&'static str, String) {
    match control {
        Control::Vibrance => (t!("Color vibrancy"), vibrance_caption(colors.vibrancy)),
        Control::Temperature => (t!("Color temperature"), temperature_caption(colors.temperature_k)),
        Control::Preset => (t!("Color Gamut Preset"), format!("‹ {} ›", color_preset_label(colors.preset))),
        Control::Reset => (t!("Reset Display Colors to Default"), String::new()),
        Control::Back => (t!("Back"), String::new()),
    }
}

#[derive(Clone, Copy)]
struct CaptionLayout {
    label: Rect,
    value: Rect,
    height: f32,
}

fn caption_layout(p: &egui::Painter, font: &egui::FontId, label: &str, value: &str,
    width: f32, gap: f32, preview_values: &[String]) -> CaptionLayout
{
    let measure = |text: &str, w: f32| p.layout(text.into(), font.clone(), Color32::WHITE, w).size();
    let label_size = measure(label, width);
    // Reserve every reachable drag value before acquiring a contact: the
    // confirmed caption may have narrower digits than a speculative value.
    // The number and hit geometry must stay independent throughout a drag.
    let values = || std::iter::once(value).chain(preview_values.iter().map(String::as_str));
    let value_w = if value.is_empty() { 0.0 } else {
        values().map(|s| p.layout_no_wrap(s.into(), font.clone(), Color32::WHITE).size().x)
            .fold(0.0_f32, f32::max) + 1.0
    };
    let inline = !value.is_empty() && value_w + gap + label_size.x <= width
        && label_size.y <= p.layout_no_wrap(label.into(), font.clone(), Color32::WHITE).size().y;
    let label_rect = Rect::from_min_size(pos2(0.0, 0.0),
        vec2(if inline { (width - value_w - gap).max(1.0) } else { width }, label_size.y));
    let value_rect = if value.is_empty() { Rect::NOTHING } else {
        let w = value_w.min(width).max(1.0);
        let y = if inline { 0.0 } else { label_size.y + gap };
        let h = if w >= value_w { measure(value, w).y } else {
            values().map(|s| measure(s, w).y).fold(0.0_f32, f32::max)
        };
        Rect::from_min_size(pos2(width - w, y), vec2(w, h))
    };
    CaptionLayout { label: label_rect, value: value_rect, height: label_rect.bottom().max(value_rect.bottom()) }
}

#[derive(Clone)]
struct Layout {
    chart: Rect, cards: [Rect; 5], targets: [Rect; 5], labels: [Rect; 5], values: [Rect; 5],
    reason: Rect, title: Rect, total: f32,
}

fn layout(p: &egui::Painter, area: Rect, unit: f32, font: &egui::FontId,
    captions: &[(&str, String); 5], reason: Option<&str>, reserve_preview: bool) -> Layout
{
    let margin = (24.0 * unit).min(area.width() * 0.06);
    let width = (area.width() - 2.0 * margin).max(1.0);
    let left = area.left() + margin;
    let gap = (12.0 * unit).min(width * 0.04);
    let pad = (12.0 * unit).min(width * 0.07);
    let measure_caption = |c: Control, w: f32| {
        let (title, value) = &captions[c.index()];
        let preview = if reserve_preview { preview_captions(c) } else { &[] };
        caption_layout(p, font, title, value, (w - 2.0 * pad).max(1.0), gap, preview)
    };
    let title_h = p.layout(t!("Display colors").into(), font.clone(), Color32::WHITE, width).size().y + gap;
    let title = Rect::from_min_size(pos2(left, area.top() + gap), vec2(width, title_h));
    // Reserve both variants so loss of evidence does not resize the chart.
    let label_height = |label: &str|
        p.layout(label.into(), font.clone(), Color32::WHITE, (width * 0.84).max(1.0)).size().y;
    let chart_label_height = label_height(t!("Reference mapping"))
        + label_height(t!("Adjusted mapping")).max(label_height(t!("Not confirmed")));
    let chart = Rect::from_min_size(pos2(left, title.bottom() + gap), vec2(width,
        (area.height() * 0.48).max(86.0 * unit).max((chart_label_height + 60.0 * unit) / 0.84)));
    let reason_h = reason.map_or(0.0, |text| p.layout(text.into(), font.clone(), Color32::WHITE, width).size().y + gap);
    let reason = Rect::from_min_size(pos2(left, chart.bottom() + gap), vec2(width, reason_h));
    let mut y = reason.bottom() + gap;
    let mut cards = [Rect::NOTHING; 5];
    let mut targets = [Rect::NOTHING; 5];
    let mut labels = [Rect::NOTHING; 5];
    let mut values = [Rect::NOTHING; 5];
    let paired = width >= 460.0 * unit;
    let rail_w = if paired { (width - gap) * 0.5 } else { width };
    let rail_captions = [Control::Vibrance, Control::Temperature].map(|c| measure_caption(c, rail_w));
    let rail_label_h = rail_captions[0].height.max(rail_captions[1].height);
    let rail_h = (rail_label_h + (52.0 * unit) + 2.0 * pad).max(80.0 * unit);
    for (i, c) in [Control::Vibrance, Control::Temperature].into_iter().enumerate() {
        let x = if paired && i == 1 { left + rail_w + gap } else { left };
        let card = Rect::from_min_size(pos2(x, y), vec2(rail_w, rail_h));
        cards[c.index()] = card;
        let caption_offset = (card.min + vec2(pad, pad)).to_vec2();
        labels[c.index()] = rail_captions[i].label.translate(caption_offset);
        values[c.index()] = rail_captions[i].value.translate(caption_offset);
        targets[c.index()] = Rect::from_min_max(pos2(card.left() + pad, card.top() + pad + rail_label_h + gap),
            pos2(card.right() - pad, card.bottom() - pad));
        if !paired || i == 1 { y += rail_h + gap; }
    }
    for c in [Control::Preset, Control::Reset, Control::Back] {
        let caption = measure_caption(c, width);
        let h = (caption.height + 2.0 * pad).max(46.0 * unit);
        let card = Rect::from_min_size(pos2(left, y), vec2(width, h));
        cards[c.index()] = card;
        targets[c.index()] = card;
        let caption_offset = (card.min + vec2(pad, pad)).to_vec2();
        labels[c.index()] = caption.label.translate(caption_offset);
        values[c.index()] = caption.value.translate(caption_offset);
        y += h + gap;
    }
    Layout { chart, cards, targets, labels, values, reason, title, total: y - area.top() }
}

fn chart_params(
    mut engine: color_pass::DisplayColorEngine, colors: color_pass::DisplayColorSettings,
    appearance: &accessibility::AccessibilityConfig,
) -> color_pass::DisplayColorParams {
    engine.settings = colors;
    engine.to_pass_params(false, 0.0)
        .with_colorblind(appearance.colorblind_mode, appearance.colorblind_strength)
}

fn paint_chart(ui: &mut Ui, rect: Rect, params: &color_pass::DisplayColorParams,
    model_allowed: bool, font: &egui::FontId) {
    let p = ui.painter();
    p.rect_filled(rect, paint::radius(4.0), Color32::from_gray(38));
    let inset = (rect.width().min(rect.height()) * 0.08).max(1.0);
    let inner = rect.shrink(inset);
    if !inner.is_positive() { return; }
    // A missing model is not an identity transform. Leave the reference
    // intact and show the unavailable state inside the chart, where a short
    // viewport can see it without scrolling to the readout below.
    let comparison = if model_allowed { t!("Adjusted mapping") } else { t!("Not confirmed") };
    let labels = [t!("Reference mapping"), comparison].map(|text|
        p.layout(text.into(), font.clone(), Color32::WHITE, inner.width()));
    let gap = (inset * 0.14).max(1.0);
    let available = inner.height() - labels.iter().map(|g| g.size().y).sum::<f32>() - gap*4.0;
    if available <= 0.0 { return; }
    let gray_h = available * 0.20;
    let ctm = model_allowed.then(|| color_pass::compute_ctm_3x3(params));
    let mut y = inner.top();
    for (row, label) in labels.into_iter().enumerate() {
        let h = label.size().y;
        p.galley(pos2(inner.left(), y), label, Color32::WHITE);
        // Without a confirmed model the second label is the entire adjustment
        // placeholder: neither modeled grayscale nor adjusted swatches exist.
        if row == 1 && ctm.is_none() { return; }
        y += h + gap;
        let gray = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), gray_h));
        for i in 0..8 {
            let cell = Rect::from_min_max(pos2(gray.left() + gray.width()*i as f32/8., gray.top()),
                pos2(gray.left() + gray.width()*(i+1) as f32/8., gray.bottom()));
            let neutral = (i*255/7) as u8;
            let [r,g,b] = if let (1, Some(ctm)) = (row, &ctm) {
                color_pass::apply_ctm_to_srgb(ctm, [neutral;3])
            } else { [neutral;3] };
            p.rect_filled(cell, 0.0, Color32::from_rgb(r,g,b));
        }
        y = gray.bottom() + gap;
    }
    let colors = Rect::from_min_max(pos2(inner.left(), y), inner.max);
    color_pass::paint_color_preview_swatches(ui, colors, params, false);
}

pub(super) fn draw(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) {
    draw_with(bp, ui, f, start_sdr_worker);
}

fn draw_with(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame,
    dispatch: impl FnMut(&Frame, egui::Context, Id, SdrJob)) {
    draw_with_observation(bp, ui, f, dispatch, witness);
}

// The renderer, intent and save/reply gates stay real in offline fixtures;
// only the native output observation/worker are supplied by the fixture.
fn draw_with_observation(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame,
    mut dispatch: impl FnMut(&Frame, egui::Context, Id, SdrJob),
    mut observe: impl FnMut(&mut BigPicture, &Frame, &egui::Context) -> (Witness, Option<&'static str>)) {
    let ctx = ui.ctx().clone();
    let key = editor_id(&ctx);
    let Some(mut editor) = ctx.data(|d| d.get_temp::<Editor>(key)) else { close(bp, &ctx); return; };
    if !editor.session.active() || scope(bp, f, &ctx) != Some(editor.visit) { close(bp, &ctx); return; }
    let status = sdr_frame(&mut editor, bp, &ctx, key, f, &mut dispatch, &mut observe);
    let (mut shown_witness, reason) = observe(bp, f, &ctx);
    // Readback/output evidence is independent of the input freeze. A pending
    // save keeps the last-confirmed model only on the same observed SDR basis.
    if reason.is_some() || editor.model_basis.is_some_and(|basis| basis != shown_witness) {
        editor.model_basis = None;
    }
    if reason.is_none() && editor.verified && status.is_none() {
        editor.model_basis = Some(shown_witness);
    }
    let model_allowed = reason.is_none() && editor.model_basis == Some(shown_witness);
    let pending_focus = !f.app.demo && !f.app.exiting && !bp.settings.display_hdr_protected()
        && ctx.data(|d| d.get_temp::<SdrJob>(key.with("sdr-io"))).is_some_and(|job| editor.session.matches(&job.owner));
    let guard_reason = reason;
    if status.is_some() { shown_witness.editable = false; }
    let session = editor.session.clone();
    let colors = shown_witness.prefs.settings.for_controls();
    let area = f.view.intersect(ui.clip_rect());
    if !area.is_positive() || !area.is_finite() { retire_input(bp); editor.gate = InputGate::default(); ctx.data_mut(|d| d.insert_temp(key, editor)); return; }
    let unit = if f.s.is_finite() { f.s.clamp(0.5, 3.0) } else { 1.0 };
    let text_scale = bp.settings.accessibility_cfg.ui_text_scale_factor();
    let font = w::font((18.0 * unit * text_scale).max(12.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    child.set_clip_rect(area);
    let painter = child.painter().clone();
    painter.rect_filled(area, 0.0, Color32::from_rgb(21, 24, 29));
    // A preference cached in Settings can outlive this editor visit. Only
    // a fresh read or the same witnessed basis already allowed for a pending
    // model may populate its value-bearing controls. Keep this separate from
    // editability: an HDR-protected, verified saved setting remains read-only.
    let current_values = editor.verified && status.is_none();
    let show_values = current_values || model_allowed;
    let captions = Control::ALL.map(|control| {
        let (title, value) = caption(control, colors);
        if value.is_empty() || current_values { (title, value) }
        else if model_allowed { (title, format!("{}: {}", t!("Last confirmed"), value)) }
        else { (title, t!("Not confirmed").to_owned()) }
    });
    // The saved preset below is not a current applied HDR mapping. Display
    // both existing broker readouts together, including honest unknowns.
    let mut readouts = format!("{}\n{}", shown_witness.feedback.signaling_readout(),
        shown_witness.feedback.mapping_readout());
    for reason in [status, guard_reason].into_iter().flatten() {
        readouts.push('\n'); readouts.push_str(reason);
    }
    if model_allowed {
        readouts.push('\n'); readouts.push_str(t!("Modeled RGB swatches, not a display measurement"));
    } else {
        readouts.push('\n'); readouts.push_str(t!("Not confirmed"));
    }
    let unscrolled = layout(&painter, area, unit, &font, &captions, Some(&readouts),
        current_values && shown_witness.editable);
    let wheel = if ui.rect_contains_pointer(area) { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
    let primary = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let focused_control = Control::ALL.into_iter().find(|c| bp.focus.current == Some(c.id()));
    let geometry = Geometry { area, pixels_per_point: ctx.pixels_per_point(), unit, text_scale,
        cards: unscrolled.cards, targets: unscrolled.targets };
    let manual_scroll = wheel != 0.0 || f.stick_scroll != 0.0;
    let (scroll_pos, scrolling) = {
        let sc = bp.scroller("rows");
        sc.target -= wheel;
        sc.target += f.stick_scroll;
        if primary && let Some(card) = geometry.reflow_anchor(
            editor.layout_geometry, focused_control, manual_scroll)
        {
            // Follow the same logical control across resize/text reflow, never a
            // stale hit rectangle or a wheel/stick gesture on this frame.
            sc.reveal(card.top() - area.top(), card.bottom() - area.top(), area.height(), 12.0 * unit);
        }
        sc.clamp(unscrolled.total, area.height());
        let moving = sc.step(ui);
        (sc.pos, moving || manual_scroll || (sc.pos-sc.target).abs() > 0.5)
    };
    let offset = vec2(0.0, -scroll_pos);
    let visit = editor.visit;
    let mut shown = Presentation { frame: ctx.cumulative_frame_nr(), geometry, witness: shown_witness,
        targets: unscrolled.targets.map(|r| r.translate(offset)),
        visible: std::array::from_fn(|i| area.contains_rect(unscrolled.cards[i].translate(offset))
            && child.clip_rect().contains_rect(unscrolled.targets[i].translate(offset))),
        focus: focused_control,
        active: ui.is_visible() && ui.is_enabled() && crate::bigpicture::handoff::focused(&ctx) && !f.app.exiting
        && !f.app.demo && !ctx.will_discard() && listed_dropdown_root(bp)
        && !settings_dropdown_open(bp) && !settings_dropdown_closed_this_frame(bp, &ctx) && !scrolling };
    let held_rail = editor.gate.contact.is_some_and(|contact| contact.control.rail());
    let (pointer, retired) = ui.input(|i| (
        PointerInput { down: i.pointer.primary_down(), pressed: i.pointer.primary_pressed(),
            released: i.pointer.primary_released(), position: i.pointer.interact_pos() },
        crate::bigpicture::input::primary_projection(&i.raw.events, held_rail).retired.is_some(),
    ));
    let focused_before = editor.gate.prior.and_then(|p| p.focus);
    if primary && held_rail && !bp.focus.by_pointer && shown.focus != focused_before {
        editor.gate.contact = None;
    }
    let ready = if primary && retired {
        // A native cancellation can be followed by an apparent primary-up in
        // the same egui frame. Require an unambiguous neutral frame instead.
        editor.gate.contact = None;
        editor.gate.neutral = false;
        false
    } else { primary && editor.gate.begin(shown, pointer) };
    // A save freezes editing, not controller navigation or the rail's semantic focus.
    let allowed = |c: Control| c == Control::Back || shown_witness.editable || pending_focus;
    let source = bp.focus.direction_source().map(|(id, _)| id);
    let dir = bp.focus.last_dir;
    let mut intent = None;
    if primary && (!ready || shown.focus.is_none_or(|c| !allowed(c))) {
        retire_input(bp);
        if shown.focus.is_none_or(|c| !allowed(c)) {
            let fallback = recovery_focus(bp.settings.last_focus, shown_witness.editable || pending_focus);
            bp.focus.redirect_direction(fallback.id());
            shown.focus = Some(fallback);
        }
    } else if primary && ready && let (Some(dir), Some(source), Some(control)) = (dir, source, focused_before)
        && source == control.id() && allowed(control)
    {
        if shown.visible[control.index()] && control.steppable() && matches!(dir, Dir::Left | Dir::Right) && !pointer.down && !pointer.released {
            bp.focus.redirect_direction(control.id());
            bp.focus.take_press();
            if shown_witness.editable { intent = Some(Intent::Step(control, if dir == Dir::Right { 1 } else { -1 })); }
        } else if matches!(dir, Dir::Up | Dir::Down) {
            if editor.gate.contact.is_some_and(|contact| contact.control.rail()) {
                editor.gate.contact = None;
            }
            let candidates: Vec<_> = Control::ALL.into_iter().filter(|c| allowed(*c)).collect();
            if let Some(i) = candidates.iter().position(|&c| c == control) {
                let next = (i as i32 + if dir == Dir::Down { 1 } else { -1 }).clamp(0, candidates.len() as i32 - 1) as usize;
                bp.focus.redirect_direction(candidates[next].id());
                bp.focus.take_press();
            }
        }
    }
    let mut pointer_control = None;
    let mut actual_focus = None;
    let mut focus_ink = [false; 5];
    for control in Control::ALL {
        let i = control.index();
        let card = unscrolled.cards[i].translate(offset);
        let target = shown.targets[i];
        focus_ink[i] = allowed(control) && bp.focus.current == Some(control.id());
        let full = shown.visible[i];
        if !allowed(control) { continue; }
        if control.steppable() { bp.focus.mark_steppable(control.id()); }
        let hit = bp.focus.item(&child, control.id(), card, area, Place::Page);
        if hit.focused { actual_focus = Some(control); }
        if ready && shown.active && full && pointer.pressed && pointer.position.is_some_and(|p| target.contains(p))
            && hit.response.as_ref().is_some_and(|response| response.contains_pointer()) {
            pointer_control = Some(control);
        }
        let clicked = hit.activated && !bp.focus.by_pointer && focused_before == Some(control)
            && ready && shown.active && full && !pointer.down && !pointer.released && dir.is_none();
        if clicked && intent.is_none() {
            intent = match control {
                Control::Back => Some(Intent::Back),
                Control::Reset => Some(Intent::Reset),
                Control::Preset => Some(Intent::Pick(Control::Preset,
                    (index(Control::Preset, colors).0+1) % color_pass::ColorPreset::ALL.len())),
                _ => None, // Rails use the original discrete Left/Right and actual track.
            };
        }
    }
    if primary && let Some((control, ratio)) = editor.gate.pointer(shown, ready, pointer, pointer_control) && intent.is_none() {
        intent = Some(match control {
            Control::Back => Intent::Back,
            Control::Reset => Intent::Reset,
            Control::Preset => Intent::Step(control, if ratio < 0.5 { -1 } else { 1 }),
            _ => rail_pick(control, ratio, colors),
        });
    }
    // A sizing pass can repaint a preview from the same certified frame, but
    // cannot acquire or complete a gesture. The committed layout is also the
    // hit-test layout; speculative numbers and swatches do not move its rail.
    let visual_pass = primary || editor.gate.prior.is_some_and(|prior|
        prior.frame == shown.frame && prior.witness == shown.witness && prior.geometry == shown.geometry
        && prior.targets == shown.targets && prior.visible == shown.visible && prior.active == shown.active);
    let preview = if visual_pass && !retired && intent.is_none() { editor.gate.preview(shown, pointer) } else { None };
    let visual = preview_settings(shown_witness.prefs.settings, preview);
    let visual_colors = visual.for_controls();
    let put_text = |rect: Rect, s: &str, col: Color32| {
        let galley = painter.layout(s.to_owned(), font.clone(), col, rect.width().max(1.0));
        painter.galley(rect.min, galley, col);
    };
    put_text(unscrolled.title.translate(offset), t!("Display colors"), Color32::WHITE);
    paint_chart(&mut child, unscrolled.chart.translate(offset),
        &chart_params(bp.settings.color_engine, visual, &bp.settings.accessibility_cfg), model_allowed, &font);
    put_text(unscrolled.reason.translate(offset), &readouts, Color32::from_gray(190));
    for control in Control::ALL {
        let i = control.index();
        let card = unscrolled.cards[i].translate(offset);
        let target = shown.targets[i];
        let focus = focus_ink[i];
        let enabled = control == Control::Back || shown_witness.editable;
        let ink = if !enabled { Color32::from_gray(140) } else if focus { Color32::WHITE } else { Color32::from_gray(215) };
        painter.rect_filled(card, paint::radius(3.0 * unit),
            if focus { Color32::from_rgb(53, 64, 78) } else { Color32::from_rgb(38, 43, 52) });
        if focus { painter.rect_stroke(card, paint::radius(3.0 * unit), egui::Stroke::new(2.0 * unit, Color32::WHITE), egui::StrokeKind::Inside); }
        put_text(unscrolled.labels[i].translate(offset), captions[i].0, ink);
        if unscrolled.values[i].is_positive() {
            // Rail parameters and their swatches are speculative. Keep the
            // saved preset label committed, and do not move the hit layout.
            if current_values && preview.is_some() && control.rail() {
                let (_, value) = caption(control, visual_colors);
                put_text(unscrolled.values[i].translate(offset), &value, ink);
            } else {
                put_text(unscrolled.values[i].translate(offset), &captions[i].1, ink);
            }
        }
        if control.rail() {
            paint_rail(&painter, control, target, unit, show_values.then_some(visual_colors), enabled);
        }
    }
    shown.focus = actual_focus.or_else(|| Control::ALL.into_iter().find(|c| bp.focus.current == Some(c.id())));
    if let Some(c) = shown.focus {
        bp.settings.last_focus = Some(c.id());
        if primary && !pointer.down && (dir.is_some() || editor.gate.prior.is_none()) && !scrolling
            && !shown.visible[c.index()] {
            let rect = unscrolled.cards[c.index()];
            let sc = bp.scroller("rows");
            sc.reveal(rect.top()-area.top(), rect.bottom()-area.top(), area.height(), 12.0*unit);
            ctx.request_repaint();
        }
    }
    if primary {
        editor.layout_geometry = Some(geometry);
        editor.gate.finish(shown);
    }
    else if !ctx.will_discard() {
        // A retained sizing pass can certify the geometry for the next
        // frame, but never consume the same-frame gesture again.
        if editor.gate.prior.is_none_or(|p| p.frame != shown.frame || p.witness != shown.witness
            || p.geometry != shown.geometry || p.targets != shown.targets
            || p.visible != shown.visible || p.active != shown.active) {
            editor.gate.contact = None;
            editor.gate.neutral = shown.active && !pointer.pressed && !pointer.down && !pointer.released;
        }
        editor.gate.finish(shown);
    }
    ctx.data_mut(|d| d.insert_temp(key, editor));
    if matches!(intent, Some(Intent::Back)) { close(bp, &ctx); return; }
    if let Some(intent) = intent && ready && shown.active && shown_witness.editable
        && scope(bp, f, &ctx) == Some(visit)
        && display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(&ctx))
    {
        let (now, _) = observe(bp, f, &ctx);
        if now == shown_witness && now.editable {
            let expected = bp.settings.committed_display_snapshot();
            let mut desired = expected;
            edit(&mut desired.color_settings, intent);
            desired.color_settings = desired.color_settings.sanitized();
            if desired != expected {
                launch_sdr(&ctx, key, f, &session, shown_witness.prefs,
                    SdrWork::Save { expected, desired, witness: shown_witness }, &mut dispatch);
            }
        }
        // Repaint the confirmed result and require a newly presented gesture.
        let mut editor = ctx.data(|d| d.get_temp::<Editor>(key));
        if let Some(e) = editor.as_mut() { e.gate = InputGate::default(); }
        ctx.data_mut(|d| { if let Some(e) = editor { d.insert_temp(key, e); } });
        ctx.request_repaint();
    }
}


// The native G22 mapper is pure math on every target. This module deliberately
// does not import the Linux exporter, SDR broker or device control surface.
#[allow(dead_code)]
#[path="../../../odin_sway/color/tuning.rs"]
mod hdr_math;

const HDR_STD: [usize; 4] = [8, 2, 4, 0];
const HDR_SOFT: [usize; 4] = [6, 2, 4, 7];
const HDR_COUNTS: [usize; 4] = [17, 7, 7, 21];
const HDR_KNOTS: [[u8; 3]; 8] = [
    [0,0,0], [4,4,4], [8,8,8], [12,12,12], [16,16,16], [16,3,1], [2,14,5], [7,4,16],
];

#[derive(Clone, Copy, Debug)]
enum HdrAction { Toggle, Preset(usize), Parameter(usize, usize), Reset }

impl HdrDraft {
    fn initial(visit: Visit, wake: u64) -> Self {
        Self {visit, wake, generation: 0, revision: 0, open: false, steps: HDR_STD}
    }
    fn next(self, action: HdrAction) -> Option<Self> {
        let mut n = self;
        match action {
            HdrAction::Toggle => {
                n.open = !self.open;
                // Closing or leaving discards this visit's complete draft.
                n.steps = HDR_STD;
            }
            HdrAction::Preset(i) if self.open => n.steps = *[HDR_STD, HDR_SOFT].get(i)?,
            HdrAction::Parameter(i, value) if self.open && value < *HDR_COUNTS.get(i)? => {
                n.steps[i] = value;
            }
            HdrAction::Reset if self.open => n.steps = HDR_STD,
            _ => return None,
        }
        if n == self { return None; }
        n.revision = self.revision.checked_add(1)?;
        Some(n)
    }
}

fn hdr_draft(settings: &mut SettingsState, visit: Visit, wake: u64) -> HdrDraft {
    if let Some(draft) = settings.hdr_preview_draft {
        if draft.visit == visit && draft.wake == wake
            && draft.generation == settings.hdr_preview_generation
        {
            settings.hdr_preview_lease.get_or_insert_with(|| std::sync::Arc::new(()));
            return draft;
        }
        // Identity or wake loss retires the prior gesture, even on an ABA.
        settings.retire_hdr_preview();
    }
    let initial = HdrDraft {
        generation: settings.hdr_preview_generation,
        ..HdrDraft::initial(visit, wake)
    };
    settings.hdr_preview_draft = Some(initial);
    settings.hdr_preview_lease = Some(std::sync::Arc::new(()));
    initial
}

// Real local action sink: no Frame, broker, Action queue or persisted setting
// is available here. The caller separately authenticates the painted scope.
fn apply_hdr_preview(bp: &mut BigPicture, painted: HdrDraft, action: HdrAction) -> bool {
    if painted.generation == u64::MAX
        || painted.generation != bp.settings.hdr_preview_generation
        || bp.settings.hdr_preview_draft != Some(painted)
    {
        return false;
    }
    let Some(next) = painted.next(action) else { return false; };
    bp.settings.hdr_preview_draft = Some(next);
    if painted.open && !next.open {
        // The disclosure, like B, ends this review immediately. Do not let
        // an outstanding managed poll/save publish into a reopened draft
        // while waiting for the next paint to remove its slot.
        bp.settings.hdr_preview_lease = None;
    }
    match action {
        HdrAction::Toggle => focus_night_action(bp, HDR_DISCLOSURE),
        HdrAction::Preset(_) => focus_night_action(bp, "disp-hdr-preview-preset"),
        HdrAction::Reset => focus_night_action(bp, "disp-hdr-preview-reset"),
        HdrAction::Parameter(..) => {}
    }
    true
}
// Row IDs stay stable for controller focus. A pointer release, however, must
// belong to the draft that was shown when that contact began, not the new
// callback rebuilt for an identically positioned arrow after a preset change.
#[derive(Clone, Copy)]
struct HdrPointerDraft { source: Option<(HdrDraft, Id, Option<HdrReadback>)>, frame: u64 }

type HdrReadback = (Option<display_ergonomics::ManagedHdrMappingId>, Option<ManagedHdrReceipt>, bool);

fn hdr_contact_readback(ctx: &egui::Context, shown: HdrDraft) -> Option<HdrReadback> {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    { managed_hdr_runtime::gesture_readback(ctx, shown) }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    { let _ = (ctx, shown); None }
}

fn hdr_pointer_key(ctx: &egui::Context) -> Id {
    Id::unique(("display-hdr-preview-contact", ctx.viewport_id()))
}

fn hdr_input_admitted(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    bp.settings.display_color_readout_parent.is_none() && listed_dropdown_root(bp)
        && !settings_dropdown_open(bp) && !settings_dropdown_closed_this_frame(bp, ctx)
        && ctx.current_pass_index() == 0 && display_inputs_admitted(f.app.demo, f.app.exiting,
            ctx.will_discard(), crate::bigpicture::handoff::focused(ctx))
}

fn observe_hdr_contact(ctx: &egui::Context, shown: HdrDraft, admitted: bool, scale: f32) {
    let key = hdr_pointer_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    let (press, held, release, cancel) = ctx.input(|i| (
        i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released(),
        i.events.iter().any(|e| matches!(e, egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. })),
    ));
    if !(press || held || release || cancel) { return; }
    let surface = Id::unique((scale.to_bits(), ctx.pixels_per_point().to_bits(),
        crate::bigpicture::steam_ui::settings_paint::settings_text_scale_pct(ctx),
        i18n::language().code()));
    let current = Some((shown, surface, hdr_contact_readback(ctx, shown)));
    ctx.data_mut(|d| {
        let previous = d.get_temp::<HdrPointerDraft>(key);
        let fresh = press && previous.is_none_or(|old| old.frame != frame);
        let continuous = previous.is_some_and(|old| old.source == current
            && (old.frame == frame || old.frame.checked_add(1) == Some(frame)));
        // Keep a rejected contact rejected if layout runs again this frame.
        let source = if admitted && !cancel && (fresh || continuous) { current } else { None };
        d.insert_temp(key, HdrPointerDraft { source, frame });
    });
}

fn hdr_release_belongs_to(ctx: &egui::Context, shown: HdrDraft) -> bool {
    let (released, cancelled) = ctx.input(|i| (i.pointer.primary_released(),
        i.events.iter().any(|e| matches!(e, egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. }))));
    if cancelled { return false; }
    if !released { return true; }
    let key = hdr_pointer_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    let readback = hdr_contact_readback(ctx, shown);
    ctx.data(|d| d.get_temp::<HdrPointerDraft>(key).is_some_and(|contact|
        contact.frame == frame && contact.source.is_some_and(|(draft, _, prior)| draft == shown && prior == readback)))
}

fn hdr_detail_id(id: Id) -> bool {
    ["disp-hdr-preview-preset", "disp-hdr-preview-ev", "disp-hdr-preview-mid",
     "disp-hdr-preview-sat", "disp-hdr-preview-shoulder", "disp-hdr-preview-reset",
     "disp-hdr-mapping-save", "disp-hdr-mapping-restore-stock"].into_iter()
        .any(|key| id == Id::unique(("bp-set-row", DISPLAY, key)))
}

// A scope/wake change can collapse the details without going through Back.
// Repair only their now-hidden destinations, never an unrelated row or modal.
fn hdr_details_hidden(bp: &mut BigPicture) {
    if bp.settings.pending_step.is_some_and(|(id, _)| hdr_detail_id(id)) {
        bp.settings.pending_step = None;
    }
    if bp.focus.current.or(bp.settings.last_focus).is_some_and(hdr_detail_id)
        && bp.settings.display_color_readout_parent.is_none()
        && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
    {
        focus_night_action(bp, HDR_DISCLOSURE);
    } else if bp.settings.last_focus.is_some_and(hdr_detail_id) {
        bp.settings.last_focus = Some(Id::unique(("bp-set-row", DISPLAY, HDR_DISCLOSURE)));
        bp.settings.last_row_index = None;
    }
}

fn hdr_change(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, painted: HdrDraft, action: HdrAction) {
    if Some(painted.visit) != scope(bp, f, ctx) || current_wake_epoch() != painted.wake
        || !hdr_input_admitted(bp, f, ctx) || !hdr_release_belongs_to(ctx, painted)
        || hdr_draft(&mut bp.settings, painted.visit, painted.wake) != painted { return; }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if managed_hdr_runtime::retire_changed_preview(bp, ctx, painted) { return; }
    if apply_hdr_preview(bp, painted, action) { ctx.request_repaint(); }
}

fn hdr_bar(label: &str, note: &str, tuning: hdr_math::Tuning) -> Row {
    // This existing read-only segmented card draws the supplied colours. No
    // storage lookup or interaction runs in the Display section.
    let segments = HDR_KNOTS.into_iter().map(|k| {
        let [r, g, b] = tuning.swatch(k);
        (1.0 / HDR_KNOTS.len() as f32, Color32::from_rgb(r, g, b))
    }).collect();
    Row::StorageBar { label: label.into(), detail: note.into(), segments }
}

pub(super) fn add_hdr_preview(rows: &mut Vec<Row>, bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) {
    let Some(visit) = scope(bp, f, ctx) else { return; };
    let wake = current_wake_epoch();
    let was_open = bp.settings.hdr_preview_draft.is_some_and(|d| d.open);
    let shown = hdr_draft(&mut bp.settings, visit, wake);
    if was_open && !shown.open { hdr_details_hidden(bp); }
    let controls_enabled = !f.app.demo && !f.app.exiting && shown.generation != u64::MAX;
    let start = rows.len();
    hdr_rows(rows, shown, controls_enabled);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    managed_hdr_runtime::decorate_rows(rows, start, bp, f, ctx, visit, wake, shown, controls_enabled);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = start;
    observe_hdr_contact(ctx, shown, controls_enabled && bp.settings.hdr_preview_draft == Some(shown)
        && hdr_input_admitted(bp, f, ctx), f.s);
}

/// Output capability gate for Phase-1 managed native G22 HDR mapping.
/// Only the managed internal Odin `DSI-1` `AUTO_SDR` path is admitted;
/// PQ outputs, external displays, and unknown capabilities are strict no-ops.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManagedHdrCapability {
    OdinInternalAutoSdr,
    Unsupported,
}

#[allow(dead_code)]
fn managed_hdr_capability(
    feedback: RuntimeOutputFeedback,
    launcher_scope: LauncherOutputScope,
    has_live_receipt: bool,
) -> ManagedHdrCapability {
    use color_pass::OutputColorMapping;
    if !feedback.managed
        || feedback.hdr == Some(true)
        || matches!(feedback.mapping, OutputColorMapping::StandardPq | OutputColorMapping::NativePq)
        || launcher_scope == LauncherOutputScope::External
    {
        return ManagedHdrCapability::Unsupported;
    }
    if launcher_scope == LauncherOutputScope::InternalOnly || has_live_receipt {
        ManagedHdrCapability::OdinInternalAutoSdr
    } else {
        ManagedHdrCapability::Unsupported
    }
}

/// Compositor G22 receipt pinned to exact socket connection key, output node,
/// activation epoch, game binding, and selection revision.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManagedHdrReceipt {
    connection_key: (u64, u64, i64, i64),
    output: u64,
    activation: u64,
    binding: u64,
    revision: u64,
    selected: display_ergonomics::ManagedHdrMappingId,
    /// Confirmed on the current physical flip ONLY (never from a SET ACK).
    applied: Option<display_ergonomics::ManagedHdrMappingId>,
    /// Confirmed on the last eligible game frame in this same binding/revision.
    confirmed: Option<display_ergonomics::ManagedHdrMappingId>,
}

#[allow(dead_code)]
impl ManagedHdrReceipt {
    fn valid(self) -> bool {
        self.output != 0
            && self.activation != 0
            && self.binding != 0
            && self.revision >= self.binding
            && self.applied.is_none_or(|applied| applied == self.selected && self.confirmed == Some(applied))
            && self.confirmed.is_none_or(|confirmed| confirmed == self.selected)
    }

    fn scope_tuple(self) -> ((u64, u64, i64, i64), u64, u64, u64) {
        (self.connection_key, self.output, self.activation, self.binding)
    }

    fn same_scope(self, other: Self) -> bool {
        self.scope_tuple() == other.scope_tuple()
    }

    fn unconfirmed(mut self) -> Self {
        self.applied = None;
        self.confirmed = None;
        self
    }

    fn applied_matches(self, expected: display_ergonomics::ManagedHdrMappingId) -> bool {
        self.valid() && self.selected == expected && self.applied == Some(expected)
    }

    fn confirmed_matches(self, expected: display_ergonomics::ManagedHdrMappingId) -> bool {
        self.valid() && self.selected == expected && self.confirmed == Some(expected)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn from_scoped(raw: crate::odin_sway::feedback::ScopedManagedHdrReceipt) -> Option<Self> {
        use display_ergonomics::ManagedHdrMappingId;
        if !raw.profile.valid() {
            return None;
        }
        let selected = ManagedHdrMappingId::from_wire_id(raw.profile.selected)?;
        let applied = match raw.profile.applied {
            Some(v) => Some(ManagedHdrMappingId::from_wire_id(v)?),
            None => None,
        };
        let confirmed = match raw.profile.confirmed {
            Some(v) => Some(ManagedHdrMappingId::from_wire_id(v)?),
            None => None,
        };
        let receipt = Self {
            connection_key: raw.connection_key,
            output: raw.profile.output,
            activation: raw.profile.activation,
            binding: raw.profile.binding,
            revision: raw.profile.revision,
            selected,
            applied,
            confirmed,
        };
        receipt.valid().then_some(receipt)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn to_wire_profile(self) -> crate::odin_sway::feedback::ManagedHdrProfile {
        crate::odin_sway::feedback::ManagedHdrProfile {
            version: 1,
            output: self.output,
            activation: self.activation,
            binding: self.binding,
            revision: self.revision,
            selected: self.selected.wire_id(),
            applied: self.applied.map(display_ergonomics::ManagedHdrMappingId::wire_id),
            confirmed: self.confirmed.map(display_ergonomics::ManagedHdrMappingId::wire_id),
        }
    }
}

/// Separate presentation confirmation state (distinct from saved preference).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManagedHdrPresentationState {
    Unavailable,
    Unconfirmed,
    Pending {
        expected: display_ergonomics::ManagedHdrMappingId,
        target_revision: Option<u64>,
    },
    Applied {
        mapping: display_ergonomics::ManagedHdrMappingId,
        current_frame: bool,
    },
}

#[allow(dead_code)]
type ManagedHdrScopeTuple = ((u64, u64, i64, i64), u64, u64, u64);

/// Pure state machine reconciling persisted per-output HDR mapping preference
/// with live compositor receipts across reopens, SET ACKs, physical flips,
/// disconnects, wake edges, and output/game changes.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct HdrMappingReconciler {
    identity: display_ergonomics::HdrOutputIdentity,
    wake: u64,
    capability: ManagedHdrCapability,
    saved: Option<display_ergonomics::ManagedHdrMappingId>,
    saved_error: bool,
    save_failed: bool,
    // A failed local Save may have lost to a different writer. Polling may
    // observe the new choice, but is never authority to apply it on that writer's behalf.
    refresh_only: bool,
    live: Option<ManagedHdrReceipt>,
    pending_target: Option<(ManagedHdrScopeTuple, u64, display_ergonomics::ManagedHdrMappingId)>,
    last_scope: Option<ManagedHdrScopeTuple>,
    last_revision: u64,
}

#[allow(dead_code)]
impl HdrMappingReconciler {
    fn new(
        identity: display_ergonomics::HdrOutputIdentity,
        wake: u64,
        capability: ManagedHdrCapability,
    ) -> Self {
        Self {
            identity,
            wake,
            capability,
            saved: None,
            saved_error: false,
            save_failed: false,
            refresh_only: false,
            live: None,
            pending_target: None,
            last_scope: None,
            last_revision: 0,
        }
    }

    fn retire_live(&mut self) {
        self.live = None;
        self.pending_target = None;
        self.last_scope = None;
        self.last_revision = 0;
    }

    fn observe_wake(&mut self, wake: u64) {
        if wake != self.wake {
            self.wake = wake;
            self.retire_live();
        }
    }

    fn observe_capability(&mut self, capability: ManagedHdrCapability) {
        if capability != self.capability {
            self.capability = capability;
            if capability != ManagedHdrCapability::OdinInternalAutoSdr {
                self.retire_live();
            }
        }
    }

    fn eligible(&self) -> bool {
        self.capability == ManagedHdrCapability::OdinInternalAutoSdr
            && self.identity.is_managed_odin_internal_auto_sdr()
    }

    fn load_saved(
        &mut self,
        read: impl FnOnce(&display_ergonomics::HdrOutputIdentity) -> std::io::Result<display_ergonomics::ManagedHdrMappingId>,
    ) -> bool {
        if !self.eligible() {
            return false;
        }
        match read(&self.identity) {
            Ok(mapping) => {
                self.saved = Some(mapping);
                self.saved_error = false;
                true
            }
            Err(_) => {
                self.saved = None;
                self.saved_error = true;
                self.retire_live();
                false
            }
        }
    }

    fn invalidate_save(&mut self) {
        self.save_failed = true;
        self.saved_error = true;
        self.refresh_only = true;
        self.retire_live();
    }

    fn accept_save_receipt(&mut self, desired: display_ergonomics::ManagedHdrMappingId,
        result: std::io::Result<display_ergonomics::ManagedHdrMappingId>) -> bool {
        if self.save_preference(desired, |_, _, _| result).is_ok() { return true; }
        self.invalidate_save();
        false
    }

    fn refreshed_save(&mut self, load: std::io::Result<display_ergonomics::ManagedHdrMappingId>) {
        // Keep the last trusted value visible on failed reads, but never reuse it as a CAS base.
        if let Ok(mapping) = load {
            self.saved = Some(mapping);
            self.saved_error = false;
            self.save_failed = false;
        }
    }

    fn save_preference(
        &mut self,
        desired: display_ergonomics::ManagedHdrMappingId,
        commit: impl FnOnce(
            &display_ergonomics::HdrOutputIdentity,
            display_ergonomics::ManagedHdrMappingId,
            display_ergonomics::ManagedHdrMappingId,
        ) -> std::io::Result<display_ergonomics::ManagedHdrMappingId>,
    ) -> std::io::Result<display_ergonomics::ManagedHdrMappingId> {
        use std::io::{Error, ErrorKind};
        if !self.eligible() {
            return Err(Error::new(ErrorKind::InvalidInput, "managed HDR output unavailable"));
        }
        let Some(expected) = self.saved else {
            return Err(Error::new(ErrorKind::WouldBlock, "saved HDR mapping not loaded"));
        };
        let observed = commit(&self.identity, expected, desired)?;
        if observed != desired {
            return Err(Error::new(ErrorKind::WouldBlock, "HDR mapping readback differed"));
        }
        self.saved = Some(observed);
        self.saved_error = false;
        self.save_failed = false;
        self.refresh_only = false;
        if observed != expected {
            if let Some(live) = self.live.as_mut() {
                *live = live.unconfirmed();
            }
            self.pending_target = None;
        }
        Ok(observed)
    }

    fn next_compositor_edit(&self) -> Option<(ManagedHdrReceipt, display_ergonomics::ManagedHdrMappingId)> {
        if !self.eligible() || self.saved_error || self.refresh_only {
            return None;
        }
        let saved = self.saved?;
        let live = self.live.filter(|receipt| receipt.valid())?;
        if live.selected == saved {
            return None;
        }
        if self.pending_target.is_some_and(|(scope, _, target)| {
            scope == live.scope_tuple() && target == saved
        }) {
            return None;
        }
        Some((live, saved))
    }

    fn observe_set_ack(
        &mut self,
        expected_wake: u64,
        base: ManagedHdrReceipt,
        requested: display_ergonomics::ManagedHdrMappingId,
        ack: Option<ManagedHdrReceipt>,
    ) {
        if expected_wake != self.wake || !self.eligible() {
            self.retire_live();
            return;
        }
        let Some(ack) = ack.filter(|receipt| {
            receipt.valid()
                && receipt.same_scope(base)
                && receipt.revision > base.revision
                && receipt.selected == requested
        }) else {
            self.retire_live();
            return;
        };
        // A G22_SET1 ACK proves selection only; strip any applied/confirmed flags
        // until a separate fresh G22_PROFILE1 GET verifies a real physical flip.
        let pending = ack.unconfirmed();
        let scope = pending.scope_tuple();
        self.live = Some(pending);
        self.last_scope = Some(scope);
        self.last_revision = pending.revision;
        self.pending_target = Some((scope, pending.revision, requested));
    }

    fn observe_get(&mut self, expected_wake: u64, receipt: Option<ManagedHdrReceipt>) {
        if expected_wake != self.wake || !self.eligible() {
            self.retire_live();
            return;
        }
        let Some(receipt) = receipt.filter(|r| r.valid()) else {
            self.retire_live();
            return;
        };
        let scope = receipt.scope_tuple();
        if let Some((pending_scope, target_rev, target_map)) = self.pending_target {
            if scope != pending_scope || receipt.revision < target_rev {
                // Scope changed or stale revision while waiting on an acknowledged SET:
                // refuse to confirm from a different connection/output/activation/binding.
                self.retire_live();
                return;
            }
            if receipt.revision == target_rev && receipt.selected == target_map {
                if receipt.applied == Some(target_map) || receipt.confirmed == Some(target_map) {
                    self.pending_target = None;
                }
            } else {
                self.pending_target = None;
            }
        }
        if self.last_scope == Some(scope) {
            if receipt.revision < self.last_revision {
                self.retire_live();
                return;
            }
        } else {
            // Output, activation, game binding, or socket connection changed:
            // never carry forward a pending target or prior revision watermark.
            self.pending_target = None;
            self.last_scope = Some(scope);
        }
        self.last_revision = receipt.revision;
        self.live = Some(receipt);
    }

    fn presentation_state(&self) -> ManagedHdrPresentationState {
        if !self.eligible() {
            return ManagedHdrPresentationState::Unavailable;
        }
        if self.saved_error { return ManagedHdrPresentationState::Unconfirmed; }
        let Some(saved) = self.saved else {
            return ManagedHdrPresentationState::Unconfirmed;
        };
        let Some(live) = self.live.filter(|r| r.valid()) else {
            return ManagedHdrPresentationState::Unconfirmed;
        };
        if let Some((pending_scope, target_rev, target_map)) = self.pending_target {
            if live.scope_tuple() != pending_scope || live.revision < target_rev || target_map != saved {
                return ManagedHdrPresentationState::Unconfirmed;
            }
            if live.revision == target_rev && live.applied_matches(saved) {
                return ManagedHdrPresentationState::Applied { mapping: saved, current_frame: true };
            }
            if live.revision == target_rev && live.confirmed_matches(saved) {
                return ManagedHdrPresentationState::Applied { mapping: saved, current_frame: false };
            }
            return ManagedHdrPresentationState::Pending {
                expected: saved,
                target_revision: Some(target_rev),
            };
        }
        if live.selected != saved {
            return ManagedHdrPresentationState::Pending { expected: saved, target_revision: None };
        }
        if live.applied_matches(saved) {
            ManagedHdrPresentationState::Applied { mapping: saved, current_frame: true }
        } else if live.confirmed_matches(saved) {
            ManagedHdrPresentationState::Applied { mapping: saved, current_frame: false }
        } else {
            ManagedHdrPresentationState::Pending {
                expected: saved,
                target_revision: Some(live.revision),
            }
        }
    }
}

#[allow(dead_code)]
fn hdr_mapping_label(id: display_ergonomics::ManagedHdrMappingId) -> &'static str {
    match id {
        display_ergonomics::ManagedHdrMappingId::Stock => t!("Standard"),
        display_ergonomics::ManagedHdrMappingId::SoftHighlights => t!("Soft highlights"),
    }
}

#[allow(dead_code)]
fn hdr_saved_preference_readout(
    reconciler: &HdrMappingReconciler,
    draft_reviewed: Option<display_ergonomics::ManagedHdrMappingId>,
) -> String {
    if reconciler.saved_error {
        return reconciler.saved.map_or_else(|| t!("Unavailable").to_owned(), |last|
            format!("{} · {} · {}", hdr_mapping_label(last), t!("Could not save display settings."), t!("Not confirmed")));
    }
    let Some(saved) = reconciler.saved else {
        return t!("Pending").to_owned();
    };
    let label = hdr_mapping_label(saved);
    if reconciler.save_failed {
        format!("{label} · {}", t!("Could not save display settings."))
    } else if draft_reviewed.is_none() {
        format!("{label} · {}", t!("Preview: not saved yet"))
    } else {
        format!("{label} · {}", t!("Saved"))
    }
}

#[allow(dead_code)]
fn hdr_presentation_readout(state: ManagedHdrPresentationState, has_saved: bool) -> String {
    match state {
        ManagedHdrPresentationState::Unavailable => {
            t!("Preview only: managed HDR tuning and readback are unavailable.").to_owned()
        }
        ManagedHdrPresentationState::Unconfirmed => {
            if has_saved {
                t!("Display readback not confirmed").to_owned()
            } else {
                t!("Not confirmed").to_owned()
            }
        }
        ManagedHdrPresentationState::Pending { .. } => {
            format!("{} · {}", t!("Pending"), t!("Waiting for hardware confirmation"))
        }
        ManagedHdrPresentationState::Applied { mapping, current_frame } => {
            let status = if current_frame {
                t!("Applied to this game")
            } else {
                t!("Last confirmed")
            };
            format!("{} · {status}", hdr_mapping_label(mapping))
        }
    }
}

/// Separate "Saved preference" and "Confirmed on this presentation" rows for
/// the managed Odin internal `DSI-1` `AUTO_SDR` path. Phase 1 only offers Save
/// for reviewed built-in IDs (`Standard` / `Soft highlights`); custom EV vectors
/// stay explicitly preview-only and PQ/external/unknown paths remain no-ops.
#[allow(dead_code)]
fn hdr_managed_rows(
    rows: &mut Vec<Row>,
    section_start: usize,
    shown: HdrDraft,
    reconciler: &HdrMappingReconciler,
    controls_enabled: bool,
    busy: bool,
    mut make_save_action: impl FnMut(display_ergonomics::ManagedHdrMappingId) -> Act,
) {
    if !shown.open || !reconciler.eligible() {
        return;
    }
    if let Some(rel) = rows[section_start..].iter().position(|row| {
        matches!(row, Row::Info { label, .. } if label.as_str() == t!("Output status"))
    }) {
        rows.remove(section_start + rel);
    }
    let draft_reviewed = display_ergonomics::ManagedHdrMappingId::from_steps(shown.steps);
    let mut additions = Vec::with_capacity(4);
    additions.push(Row::Info {
        label: t!("Saved settings").into(),
        value: hdr_saved_preference_readout(reconciler, draft_reviewed),
    });
    additions.push(Row::Info {
        label: t!("Applied color mapping").into(),
        value: hdr_presentation_readout(reconciler.presentation_state(), reconciler.saved.is_some()),
    });
    if draft_reviewed.is_none() {
        additions.push(Row::Info {
            label: t!("Output status").into(),
            value: t!("Preview only. No settings will be written.").into(),
        });
    } else if controls_enabled && !busy && !reconciler.saved_error && let Some(saved) = reconciler.saved {
        if let Some(reviewed) = draft_reviewed && reviewed != saved {
            additions.push(action_row(
                "disp-hdr-mapping-save",
                icons::CHECK,
                &format!("{} · {}", t!("Save"), hdr_mapping_label(reviewed)),
                make_save_action(reviewed),
            ));
        }
        if saved != display_ergonomics::ManagedHdrMappingId::Stock {
            additions.push(action_row(
                "disp-hdr-mapping-restore-stock",
                icons::RESTORE,
                t!("Reset to default"),
                make_save_action(display_ergonomics::ManagedHdrMappingId::Stock),
            ));
        }
    }
    let insert_at = rows[section_start..]
        .iter()
        .position(|row| matches!(row, Row::Button { key, .. } if key == "disp-hdr-preview-reset"))
        .map_or(rows.len(), |rel| section_start + rel);
    rows.splice(insert_at..insert_at, additions);
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod managed_hdr_runtime {
    use super::*;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    use crate::odin_sway::feedback::read_or_select_managed_hdr;
    use display_ergonomics::{
        HdrOutputIdentity, ManagedHdrMappingId,
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    use display_ergonomics::{commit_hdr_mapping_preference, read_hdr_mapping_preference};
    use std::time::{Duration, Instant};
    use std::sync::Arc;

    const REFRESH: Duration = Duration::from_millis(550);
    const TTL: Duration = Duration::from_millis(1300);

    #[derive(Clone)]
    struct Slot {
        visit: Visit,
        reconciler: HdrMappingReconciler,
        saved_loaded: bool,
        // Fresh independent GET in this lease, not inherited Applied/TTL.
        scope_readback_ready: bool,
        // Remember even a changed valid GET that reconciliation rejects
        // while waiting on an old SET; it is evidence to retire, not apply.
        observed_scope: Option<ManagedHdrScopeTuple>,
        retirement_required: bool,
        busy: bool,
        generation: u64,
        lease: std::sync::Weak<()>,
        job: Arc<()>,
        next_poll: Instant,
        last_receipt_at: Option<Instant>,
    }

    fn slot_id(ctx: &egui::Context) -> Id {
        Id::unique(("managed-g22-mapping-v1", ctx.viewport_id()))
    }

    // All Context-derived keys are captured outside data/data_mut. Never call
    // another Context method while egui holds the IdTypeMap lock.
    fn view(ctx: &egui::Context, id: Id, visit: Visit, wake: u64, generation: u64, now: Instant) -> Option<Slot> {
        ctx.data_mut(|d| {
            let mut slot = d.get_temp::<Slot>(id).filter(|s|
                s.visit == visit && s.reconciler.wake == wake && s.generation == generation && s.lease.strong_count() != 0)?;
            if slot.expire_readback(now) {
                d.insert_temp(id, slot.clone());
            }
            Some(slot)
        })
    }

    pub(super) fn gesture_readback(ctx: &egui::Context, shown: HdrDraft) -> Option<HdrReadback> {
        let slot = view(ctx, slot_id(ctx), shown.visit, shown.wake, shown.generation, Instant::now())?;
        // Poll jobs and timestamps alone must not cancel a valid drag.
        Some((slot.reconciler.saved, slot.reconciler.live, slot.review_readback_ready() && !slot.reconciler.saved_error))
    }

    fn take_save(ctx: &egui::Context, id: Id, visit: Visit, wake: u64, generation: u64,
        painted_scope: Option<ManagedHdrScopeTuple>, painted: ManagedHdrMappingId, desired: ManagedHdrMappingId, now: Instant)
        -> Option<(HdrOutputIdentity, Arc<()>)>
    {
        ctx.data_mut(|d| {
            let mut slot = d.get_temp::<Slot>(id).filter(|s| s.visit == visit &&
                s.generation == generation && s.reconciler.wake == wake && s.lease.strong_count() != 0)?;
            // A previously painted action may run after the readback expires.
            if slot.expire_readback(now) {
                d.insert_temp(id, slot);
                return None;
            }
            if slot.busy || !slot.review_readback_ready() || painted_scope.is_none() ||
                slot.observed_scope != painted_scope || !slot.reconciler.eligible() || slot.reconciler.saved_error ||
                !slot.saved_loaded || slot.reconciler.saved != Some(painted) || desired == painted {
                return None;
            }
            slot.busy = true;
            slot.next_poll = now + REFRESH;
            slot.job = Arc::new(());
            let args = (slot.reconciler.identity.clone(), slot.job.clone());
            d.insert_temp(id, slot);
            Some(args)
        })
    }

    fn observe_slot_scope(slot: &mut Slot, receipt: Option<ManagedHdrReceipt>) -> bool {
        let Some(scope) = receipt.filter(|r| r.valid()).map(ManagedHdrReceipt::scope_tuple) else { return false; };
        let changed = slot.observed_scope.is_some_and(|old| old != scope);
        if changed { slot.scope_readback_ready = false; slot.retirement_required = true; }
        slot.observed_scope = Some(scope);
        changed
    }

    impl Slot {
        fn expire_readback(&mut self, now: Instant) -> bool {
            if !self.last_receipt_at.is_some_and(|at| now.saturating_duration_since(at) >= TTL) {
                return false;
            }
            self.reconciler.retire_live();
            self.scope_readback_ready = false;
            self.last_receipt_at = None;
            true
        }

        fn review_readback_ready(&self) -> bool {
            self.scope_readback_ready && !self.retirement_required &&
                self.reconciler.live.is_some_and(|r| r.valid() && self.observed_scope == Some(r.scope_tuple()))
        }

        fn receive_readback(&mut self, wake: u64, receipt: Option<ManagedHdrReceipt>,
            edit: Option<(ManagedHdrReceipt, ManagedHdrMappingId)>, at: Instant)
        {
            observe_slot_scope(self, receipt);
            if let Some((base, desired)) = edit {
                // An ACK is not an independent review of the output.
                self.scope_readback_ready = false;
                self.reconciler.observe_set_ack(wake, base, desired, receipt);
            } else {
                self.reconciler.observe_get(wake, receipt);
                // Invalid/absent/stale GETs revoke review but do not invent
                // a new output identity or discard the user's local draft.
                self.scope_readback_ready = !self.retirement_required && self.reconciler.live.is_some();
            }
            self.last_receipt_at = self.reconciler.live.is_some().then_some(at);
        }

        // The same receipt gate serves the real worker and deterministic replay.
        fn finish_save(&mut self, visit: Visit, wake: u64, generation: u64, token: &Arc<()>,
            desired: ManagedHdrMappingId, saved: std::io::Result<ManagedHdrMappingId>,
        ) -> Option<Option<(ManagedHdrReceipt, ManagedHdrMappingId)>> {
            if !self.owns_job(visit, wake, generation, token) { return None; }
            let next = if self.reconciler.accept_save_receipt(desired, saved) {
                let next_edit = self.reconciler.next_compositor_edit();
                self.busy = next_edit.is_some();
                next_edit
            } else {
                self.busy = false;
                self.saved_loaded = false;
                self.next_poll = Instant::now();
                None
            };
            Some(next)
        }

        fn owns_job(&self, visit: Visit, wake: u64, generation: u64, token: &Arc<()>) -> bool {
            self.visit == visit && self.reconciler.wake == wake && self.generation == generation
                && self.lease.strong_count() != 0 && !self.retirement_required
                && Arc::ptr_eq(&self.job, token)
        }
    }

    fn job_current(ctx: &egui::Context, id: Id, visit: Visit, wake: u64, generation: u64, token: &Arc<()>) -> bool {
        current_wake_epoch() == wake && ctx.data(|d| d.get_temp::<Slot>(id)
            .is_some_and(|s| s.owns_job(visit, wake, generation, token)))
    }

    pub(super) fn retire_changed_preview(bp: &mut BigPicture, ctx: &egui::Context, painted: HdrDraft) -> bool {
        let id = slot_id(ctx);
        // A completed GET may identify a replacement after the current rows
        // were built but before the local (including keyboard) action runs.
        let changed = ctx.data(|d| d.get_temp::<Slot>(id).is_some_and(|s|
            s.visit == painted.visit && s.reconciler.wake == painted.wake
                && s.generation == painted.generation && s.lease.strong_count() != 0
                && s.retirement_required));
        if changed {
            bp.settings.retire_hdr_preview();
            hdr_details_hidden(bp);
            ctx.data_mut(|d| d.remove::<Slot>(id));
            ctx.request_repaint();
        }
        changed
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn schedule_poll(
        f: &Frame,
        ctx: &egui::Context,
        visit: Visit,
        wake: u64,
        capability: ManagedHdrCapability,
        generation: u64,
        lease: std::sync::Weak<()>,
    ) {
        if lease.strong_count() == 0 { return; }
        let id = slot_id(ctx);
        let now = Instant::now();
        let job = ctx.data_mut(|d| {
            let mut slot = d
                .get_temp::<Slot>(id)
                .filter(|s| s.visit == visit && s.reconciler.wake == wake && s.generation == generation
                    && s.lease.strong_count() != 0 && s.lease.ptr_eq(&lease))
                .unwrap_or_else(|| Slot {
                    visit,
                    reconciler: HdrMappingReconciler::new(
                        HdrOutputIdentity::odin_internal_auto_sdr(),
                        wake,
                        capability,
                    ),
                    saved_loaded: false,
                    scope_readback_ready: false,
                    observed_scope: None,
                    retirement_required: false,
                    busy: false,
                    generation, lease, job: Arc::new(()),
                    next_poll: now,
                    last_receipt_at: None,
                });
            slot.reconciler.observe_wake(wake);
            slot.reconciler.observe_capability(capability);
            slot.expire_readback(now);
            if slot.busy || slot.retirement_required || now < slot.next_poll || !slot.reconciler.eligible() {
                d.insert_temp(id, slot);
                return None;
            }
            let need_load = !slot.saved_loaded;
            let edit = if need_load || !slot.review_readback_ready() { None } else { slot.reconciler.next_compositor_edit() };
            slot.busy = true;
            slot.next_poll = now + REFRESH;
            let identity = slot.reconciler.identity.clone();
            slot.job = Arc::new(());
            let token = slot.job.clone();
            d.insert_temp(id, slot);
            Some((need_load, identity, edit, token))
        });
        let Some((need_load, identity, edit, token)) = job else { return; };
        let ctx = ctx.clone();
        f.app._rt.spawn(async move {
            if !job_current(&ctx,id,visit,wake,generation,&token) { return; }
            let loaded = if need_load {
                let id_clone = identity.clone();
                Some(tokio::task::spawn_blocking(move || read_hdr_mapping_preference(&id_clone)).await.ok())
            } else {
                None
            };
            if !job_current(&ctx,id,visit,wake,generation,&token) { return; }
            let wire_edit = edit.map(|(base, desired)| (base.to_wire_profile(), desired.wire_id()));
            let raw_receipt = read_or_select_managed_hdr(wake, wire_edit).await;
            let receipt = raw_receipt.and_then(ManagedHdrReceipt::from_scoped);
            let done_at = Instant::now();
            if current_wake_epoch() != wake { return; }
            ctx.data_mut(|d| {
                let Some(mut slot) = d.get_temp::<Slot>(id)
                    .filter(|s| s.owns_job(visit, wake, generation, &token)) else { return; };
                slot.busy = false;
                if let Some(load_result) = loaded {
                    let load = load_result.unwrap_or_else(|| Err(std::io::Error::other("HDR preference worker stopped")));
                    slot.saved_loaded = load.is_ok();
                    if slot.reconciler.refresh_only {
                        slot.reconciler.refreshed_save(load);
                    } else {
                        slot.reconciler.load_saved(|_| load);
                    }
                }
                slot.receive_readback(wake, receipt, edit, done_at);
                d.insert_temp(id, slot);
            });
            ctx.request_repaint();
        });
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn schedule_save(
        f: &Frame, ctx: &egui::Context, visit: Visit, wake: u64, generation: u64,
        painted_scope: Option<ManagedHdrScopeTuple>, expected: ManagedHdrMappingId, desired: ManagedHdrMappingId,
    ) {
        let id = slot_id(ctx);
        let Some((identity, token)) = take_save(ctx, id, visit, wake, generation, painted_scope, expected, desired, Instant::now()) else { return; };
        let ctx = ctx.clone();
        f.app._rt.spawn(async move {
            let id_clone = identity.clone();
            let worker_ctx = ctx.clone();
            let worker_token = token.clone();
            let saved = tokio::task::spawn_blocking(move || {
                if !job_current(&worker_ctx,id,visit,wake,generation,&worker_token) {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                commit_hdr_mapping_preference(&id_clone, expected, desired)
            })
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("HDR preference save worker stopped")));
            let mut next_edit = None;
            if current_wake_epoch() != wake { return; }
            ctx.data_mut(|d| {
                let Some(mut slot) = d.get_temp::<Slot>(id) else { return; };
                let Some(next) = slot.finish_save(visit, wake, generation, &token, desired, saved) else { return; };
                next_edit = next;
                d.insert_temp(id, slot);
            });
            if let Some((base, target)) = next_edit {
                if !job_current(&ctx,id,visit,wake,generation,&token) { return; }
                let ack = read_or_select_managed_hdr(
                    wake,
                    Some((base.to_wire_profile(), target.wire_id())),
                )
                .await
                .and_then(ManagedHdrReceipt::from_scoped);
                let done_at = Instant::now();
                if current_wake_epoch() != wake { return; }
                ctx.data_mut(|d| {
                    let Some(mut slot) = d.get_temp::<Slot>(id)
                        .filter(|s| s.owns_job(visit, wake, generation, &token)) else { return; };
                    slot.busy = false;
                    slot.receive_readback(wake, ack, Some((base, target)), done_at);
                    d.insert_temp(id, slot);
                });
            }
            ctx.request_repaint();
        });
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn decorate_rows(
        rows: &mut Vec<Row>,
        section_start: usize,
        bp: &mut BigPicture,
        f: &Frame,
        ctx: &egui::Context,
        visit: Visit,
        wake: u64,
        shown: HdrDraft,
        controls_enabled: bool,
    ) {
        decorate_with(rows, section_start, bp, f, ctx, visit, wake, shown, controls_enabled,
            |ctx, wake, has_live| managed_hdr_capability(scoped_output_feedback_for_wake(wake), launcher_output_scope(ctx), has_live),
            schedule_poll, schedule_save);
    }

    // The renderer and action below are shared with the fake I/O fixture; only
    // the capability source and worker dispatch differ.
    fn decorate_with(rows: &mut Vec<Row>, section_start: usize, bp: &mut BigPicture, f: &Frame, ctx: &egui::Context,
        visit: Visit, wake: u64, shown: HdrDraft, controls_enabled: bool,
        capability_now: impl Fn(&egui::Context, u64, bool) -> ManagedHdrCapability + Copy + 'static,
        poll: impl FnOnce(&Frame, &egui::Context, Visit, u64, ManagedHdrCapability, u64, std::sync::Weak<()>),
        save: impl Fn(&Frame, &egui::Context, Visit, u64, u64, Option<ManagedHdrScopeTuple>, ManagedHdrMappingId, ManagedHdrMappingId) + Clone + 'static) {
        let id = slot_id(ctx);
        let existing = view(ctx, id, visit, wake, shown.generation, Instant::now());
        let live = existing.as_ref().and_then(|s| s.reconciler.live);
        let capability = capability_now(ctx, wake, live.is_some());
        let eligible = capability == ManagedHdrCapability::OdinInternalAutoSdr && !f.app.demo && !f.app.exiting;
        let must_retire = existing.as_ref().is_some_and(|s| s.retirement_required);
        let observed_scope = if eligible { existing.and_then(|s| s.observed_scope) } else { None };
        // Observe loss even on the closed or unsupported early-return path.
        // An absent sample is not a new output; keep its last observed scope
        // while the independent capability gate still admits the same route.
        let previous = bp.settings.hdr_preview_output;
        let changed = must_retire || previous.is_some_and(|(old_eligible, old_scope)|
            old_eligible != eligible || old_scope.zip(observed_scope).is_some_and(|(a,b)| a != b));
        if changed {
            bp.settings.retire_hdr_preview();
            if shown.open { hdr_details_hidden(bp); }
            ctx.data_mut(|d| d.remove::<Slot>(id));
            let fresh = hdr_draft(&mut bp.settings, visit, wake);
            bp.settings.hdr_preview_output = Some((eligible, observed_scope));
            rows.truncate(section_start);
            hdr_rows(rows, fresh, controls_enabled && fresh.generation != u64::MAX);
            ctx.request_repaint();
            return;
        }
        bp.settings.hdr_preview_output = Some((eligible, observed_scope.or_else(|| {
            if eligible { previous.and_then(|(_, scope)| scope) } else { None }
        })));
        if !shown.open || !eligible {
            ctx.data_mut(|d| d.remove::<Slot>(id));
            return;
        }
        let Some(lease) = bp.settings.hdr_preview_lease.as_ref().map(Arc::downgrade) else { return; };
        poll(f, ctx, visit, wake, capability, shown.generation, lease);
        ctx.request_repaint_after(REFRESH);
        let Some(slot) = view(ctx, id, visit, wake, shown.generation, Instant::now()) else { return; };
        let latest_changed = slot.retirement_required || bp.settings.hdr_preview_output
            .and_then(|(_,old)| old).zip(slot.observed_scope).is_some_and(|(a,b)|a!=b);
        if latest_changed {
            bp.settings.retire_hdr_preview();
            if shown.open { hdr_details_hidden(bp); }
            ctx.data_mut(|d| d.remove::<Slot>(id));
            let fresh = hdr_draft(&mut bp.settings, visit, wake);
            bp.settings.hdr_preview_output = Some((eligible, slot.observed_scope));
            rows.truncate(section_start);
            hdr_rows(rows, fresh, controls_enabled && fresh.generation != u64::MAX);
            ctx.request_repaint();
            return;
        }
        if let Some(observed)=slot.observed_scope {
            bp.settings.hdr_preview_output=Some((eligible,Some(observed)));
        }
        let expected = slot.reconciler.saved;
        let painted_scope = slot.observed_scope;
        hdr_managed_rows(
            rows,
            section_start,
            shown,
            &slot.reconciler,
            controls_enabled,
            slot.busy || !slot.review_readback_ready(),
            |desired| {
                let save = save.clone();
                act(move |bp, f, ctx| {
                    if scope(bp, f, ctx) != Some(visit)
                        || bp.settings.hdr_preview_draft != Some(shown)
                        || bp.settings.hdr_preview_generation != shown.generation
                        || current_wake_epoch() != wake
                        || !hdr_input_admitted(bp, f, ctx) || !hdr_release_belongs_to(ctx, shown)
                    {
                        return;
                    }
                    let has_live = view(ctx, id, visit, wake, shown.generation, Instant::now())
                        .and_then(|s| s.reconciler.live).is_some();
                    if capability_now(ctx, wake, has_live)
                        != ManagedHdrCapability::OdinInternalAutoSdr
                    {
                        // A fresh loss observed at the real action boundary
                        // is also retirement, not only a skipped click.
                        bp.settings.retire_hdr_preview();
                        hdr_details_hidden(bp);
                        ctx.data_mut(|d| d.remove::<Slot>(id));
                        ctx.request_repaint();
                        return;
                    }
                    let Some(expected) = expected else { return; };
                    save(f, ctx, visit, wake, shown.generation, painted_scope, expected, desired);
                    ctx.request_repaint();
                })
            },
        );
    }
    #[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    #[test]
    fn w53_hdr_color_scope_loss_retires_draft_and_cached_applied_before_reentry() {
        isolated_color_fixture(module_path!(), "w53_hdr_color_scope_loss_retires_draft_and_cached_applied_before_reentry", |ctx,app,bp| {
            let mut textures = crate::test_textures::FrameTextures::default();
            let wake=current_wake_epoch();
            let obs=Id::new("synthetic-managed-hdr-feedback");
            let cap=move|ctx:&egui::Context,_:u64,has_live|{
                let feedback=ctx.data(|d|d.get_temp::<RuntimeOutputFeedback>(obs)).unwrap();
                managed_hdr_capability(feedback,launcher_output_scope(ctx),has_live)
            };
            let poll_count=std::cell::Cell::new(0);
            let save_count=std::rc::Rc::new(std::cell::Cell::new(0));
            let fake_poll=|_:&Frame,ctx:&egui::Context,visit,wake,capability,generation,lease|{
                poll_count.set(poll_count.get()+1);
                let id=slot_id(ctx);
                if ctx.data(|d|d.get_temp::<Slot>(id)).is_none() {
                    let mut r=HdrMappingReconciler::new(HdrOutputIdentity::odin_internal_auto_sdr(),wake,capability);
                    assert!(r.load_saved(|_|Ok(ManagedHdrMappingId::Stock)));
                    ctx.data_mut(|d|d.insert_temp(id,Slot{visit,reconciler:r,saved_loaded:true,
                        scope_readback_ready:false,observed_scope:None,retirement_required:false,busy:false,generation,lease,
                        job:Arc::new(()),next_poll:Instant::now()+REFRESH,last_receipt_at:None}));
                }
            };
            let fake_save={let calls=save_count.clone();move |_:&Frame,_:&egui::Context,_,_,_,_,_,_|calls.set(calls.get()+1)};
            let applied=|rows:&[Row]|rows.iter().any(|row|matches!(row,Row::Info{label,value}
                if label.as_str()==t!("Applied color mapping") && value.contains(t!("Applied to this game"))));
            let save=|rows:&[Row]|rows.iter().any(|row|matches!(row,Row::Button{key,..} if key=="disp-hdr-mapping-save"));
            let receipt=|output|ManagedHdrReceipt{connection_key:(1,100,1700,50),output,activation:9,binding:11,revision:13,
                selected:ManagedHdrMappingId::Stock,applied:Some(ManagedHdrMappingId::Stock),confirmed:Some(ManagedHdrMappingId::Stock)};
            for loss in [LauncherOutputScope::External,LauncherOutputScope::InternalOnly] {
                let mut old_action=None;
                let mut retired=None;
                let internal=RuntimeOutputFeedback{managed:true,hdr:Some(false),mapping:color_pass::OutputColorMapping::Auto,..Default::default()};
                color_fixture_frame(ctx,&mut textures,app,bp,vec![], |bp,ui,f| {
                    let ctx=ui.ctx();let visit=scope(bp,f,ctx).unwrap();
                    bp.settings.retire_hdr_preview();
                    let mut shown=hdr_draft(&mut bp.settings,visit,wake);shown.open=true;shown.steps=HDR_SOFT;
                    bp.settings.hdr_preview_draft=Some(shown);
                    publish_launcher_output_scope(ctx,LauncherOutputScope::InternalOnly);
                    ctx.data_mut(|d|d.insert_temp(obs,internal));
                    let id=slot_id(ctx);
                    let mut r=HdrMappingReconciler::new(HdrOutputIdentity::odin_internal_auto_sdr(),wake,ManagedHdrCapability::OdinInternalAutoSdr);
                    assert!(r.load_saved(|_|Ok(ManagedHdrMappingId::Stock)));
                    r.observe_get(wake,Some(receipt(7)));
                    let painted_scope=r.last_scope;
                    let lease=Arc::downgrade(bp.settings.hdr_preview_lease.as_ref().unwrap());
                    ctx.data_mut(|d|d.insert_temp(id,Slot{visit,reconciler:r,saved_loaded:true,scope_readback_ready:true,
                        observed_scope:painted_scope,retirement_required:false,busy:false,generation:shown.generation,lease,job:Arc::new(()),
                        next_poll:Instant::now()+REFRESH,last_receipt_at:Some(Instant::now())}));
                    let mut rows=vec![];hdr_rows(&mut rows,shown,true);
                    decorate_with(&mut rows,0,bp,f,ctx,visit,wake,shown,true,cap,fake_poll,fake_save.clone());
                    assert!(applied(&rows) && save(&rows));
                    old_action=rows.into_iter().find_map(|row|match row {
                        Row::Button{key,act:Act::Effect(effect),..} if key=="disp-hdr-mapping-save"=>Some(effect),
                        _=>None,
                    });
                    let (_,token)=take_save(ctx,id,visit,wake,shown.generation,painted_scope,
                        ManagedHdrMappingId::Stock,ManagedHdrMappingId::SoftHighlights,Instant::now()).unwrap();
                    assert!(job_current(ctx,id,visit,wake,shown.generation,&token));
                    retired=Some((visit,shown.generation,token));
                });
                let (old_visit,old_generation,token)=retired.take().unwrap();
                // A newer independent GET on the *same* output leaves the
                // editable draft intact, but cannot inherit an earlier touch.
                let draft = bp.settings.hdr_preview_draft.unwrap();
                let point = pos2(220.0, 130.0);
                let button = |pressed| egui::Event::PointerButton { pos: point,
                    button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
                color_fixture_frame(ctx, &mut textures, app, bp, vec![egui::Event::PointerMoved(point), button(true)],
                    |bp, ui, f| { add_hdr_preview(&mut Vec::new(), bp, f, ui.ctx()); });
                color_fixture_frame(ctx, &mut textures, app, bp, vec![], |bp, ui, f| {
                    let ctx = ui.ctx();
                    let id = slot_id(ctx);
                    let mut slot = ctx.data(|d| d.get_temp::<Slot>(id)).unwrap();
                    let newer = ManagedHdrReceipt { revision: 14, selected: ManagedHdrMappingId::SoftHighlights,
                        applied: None, confirmed: None, ..receipt(7) };
                    assert!(!observe_slot_scope(&mut slot, Some(newer)));
                    slot.reconciler.observe_get(wake, Some(newer));
                    assert_eq!(slot.reconciler.live, Some(newer));
                    slot.last_receipt_at = Some(Instant::now());
                    ctx.data_mut(|d| d.insert_temp(id, slot));
                    add_hdr_preview(&mut Vec::new(), bp, f, ctx);
                });
                color_fixture_frame(ctx, &mut textures, app, bp, vec![button(false)], |bp, ui, f| {
                    let mut rows = Vec::new();
                    add_hdr_preview(&mut rows, bp, f, ui.ctx());
                    let detail = rows.into_iter().find_map(|r| match r {
                        Row::Choice { key, step, .. } if key == "disp-hdr-preview-ev" => Some(step), _ => None,
                    }).unwrap();
                    (detail.run)(bp, f, ui.ctx(), ChoiceChange::Pick(12));
                    assert_eq!(bp.settings.hdr_preview_draft, Some(draft));
                });
                let calls=poll_count.get();
                color_fixture_frame(ctx,&mut textures,app,bp,vec![], |bp,ui,f| {
                    let ctx=ui.ctx();let visit=scope(bp,f,ctx).unwrap();
                    assert_eq!(visit,old_visit);
                    publish_launcher_output_scope(ctx,loss);
                    let feedback=if loss==LauncherOutputScope::InternalOnly {RuntimeOutputFeedback{hdr:Some(true),mapping:color_pass::OutputColorMapping::StandardPq,..internal}} else {internal};
                    ctx.data_mut(|d|d.insert_temp(obs,feedback));
                    let shown=hdr_draft(&mut bp.settings,visit,wake);
                    let detail = Id::unique(("bp-set-row", DISPLAY, "disp-hdr-preview-ev"));
                    bp.focus.current = Some(detail);
                    bp.settings.last_focus = Some(detail);
                    bp.settings.pending_step = Some((detail, 1));
                    let mut rows=vec![];hdr_rows(&mut rows,shown,true);
                    decorate_with(&mut rows,0,bp,f,ctx,visit,wake,shown,true,cap,fake_poll,fake_save.clone());
                    assert!(!applied(&rows) && !save(&rows));
                    let opener = Some(Id::unique(("bp-set-row", DISPLAY, HDR_DISCLOSURE)));
                    assert_eq!(bp.focus.current, opener);
                    assert_eq!(bp.settings.last_focus, opener);
                    assert!(bp.settings.pending_step.is_none());
                    let retired_slot = slot_id(ctx);
                    assert!(ctx.data(|d|d.get_temp::<Slot>(retired_slot)).is_none());
                    assert!(!job_current(ctx,slot_id(ctx),old_visit,wake,old_generation,&token));
                    let fresh=bp.settings.hdr_preview_draft.unwrap();
                    assert!(fresh.generation>old_generation && !fresh.open && fresh.steps==HDR_STD);
                    old_action.take().unwrap()(bp,f,ctx);
                    assert_eq!(save_count.get(),0);
                });
                assert_eq!(poll_count.get(),calls);
                // The user's pure preview on the unsupported route is local
                // only and cannot become a managed review upon reentry.
                color_fixture_frame(ctx,&mut textures,app,bp,vec![],|bp,ui,f|{
                    let ctx=ui.ctx();let visit=scope(bp,f,ctx).unwrap();assert_eq!(visit,old_visit);
                    let closed=hdr_draft(&mut bp.settings,visit,wake);
                    assert!(apply_hdr_preview(bp,closed,HdrAction::Toggle));
                    let opened=bp.settings.hdr_preview_draft.unwrap();
                    assert!(apply_hdr_preview(bp,opened,HdrAction::Preset(1)));
                    let shown=bp.settings.hdr_preview_draft.unwrap();
                    publish_launcher_output_scope(ctx,LauncherOutputScope::InternalOnly);
                    ctx.data_mut(|d|d.insert_temp(obs,internal));
                    let mut rows=vec![];hdr_rows(&mut rows,shown,true);
                    decorate_with(&mut rows,0,bp,f,ctx,visit,wake,shown,true,cap,fake_poll,fake_save.clone());
                    assert!(!applied(&rows) && !save(&rows));
                    assert!(!bp.settings.hdr_preview_draft.unwrap().open);
                    assert!(!job_current(ctx,slot_id(ctx),old_visit,wake,old_generation,&token));
                });
                assert_eq!(poll_count.get(),calls);
                color_fixture_frame(ctx,&mut textures,app,bp,vec![],|bp,ui,f|{
                    let ctx=ui.ctx();let visit=scope(bp,f,ctx).unwrap();
                    publish_launcher_output_scope(ctx,LauncherOutputScope::InternalOnly);
                    ctx.data_mut(|d|d.insert_temp(obs,internal));
                    let closed=hdr_draft(&mut bp.settings,visit,wake);
                    assert!(apply_hdr_preview(bp,closed,HdrAction::Toggle));
                    let open=bp.settings.hdr_preview_draft.unwrap();
                    assert!(apply_hdr_preview(bp,open,HdrAction::Preset(1)));
                    let shown=bp.settings.hdr_preview_draft.unwrap();
                    let mut rows=vec![];hdr_rows(&mut rows,shown,true);
                    decorate_with(&mut rows,0,bp,f,ctx,visit,wake,shown,true,cap,fake_poll,fake_save.clone());
                    assert!(!applied(&rows) && !save(&rows),"saved preference by itself is not current presentation or review authority");
                    let id=slot_id(ctx);
                    let mut slot=ctx.data(|d|d.get_temp::<Slot>(id)).unwrap();
                    assert_eq!(slot.reconciler.saved,Some(ManagedHdrMappingId::Stock),"saved value was not rolled back or replayed");
                    assert!(!slot.scope_readback_ready);
                    let observed=receipt(if loss==LauncherOutputScope::External {7}else{8});
                    assert!(!observe_slot_scope(&mut slot,Some(observed)));
                    slot.reconciler.observe_get(wake,Some(observed));
                    slot.scope_readback_ready=slot.reconciler.live.is_some();
                    slot.last_receipt_at=Some(Instant::now());
                    ctx.data_mut(|d|d.insert_temp(id,slot));
                    let mut rows=vec![];hdr_rows(&mut rows,shown,true);
                    decorate_with(&mut rows,0,bp,f,ctx,visit,wake,shown,true,cap,fake_poll,fake_save.clone());
                    assert!(applied(&rows) && save(&rows),"fresh independent GET supplies presentation");
                    assert!(!job_current(ctx,id,old_visit,wake,old_generation,&token));
                    assert_eq!(bp.settings.hdr_preview_draft, Some(shown), "same-scope GET preserves draft");
                    let outside = Some(Id::unique(("bp-set-row", DISPLAY, "disp-brightness")));
                    bp.focus.current = outside;
                    bp.settings.last_focus = outside;
                    let mut changed_slot=ctx.data(|d|d.get_temp::<Slot>(id)).unwrap();
                    assert!(observe_slot_scope(&mut changed_slot,Some(receipt(99))));
                    changed_slot.reconciler.observe_get(wake,Some(receipt(99)));
                    assert!(!changed_slot.scope_readback_ready);
                    ctx.data_mut(|d|d.insert_temp(id,changed_slot));
                    let mut rows=vec![];hdr_rows(&mut rows,shown,true);
                    decorate_with(&mut rows,0,bp,f,ctx,visit,wake,shown,true,cap,fake_poll,fake_save.clone());
                    assert!(!applied(&rows) && !save(&rows),"different authenticated receipt scope retires even though route still InternalOnly");
                    assert!(!bp.settings.hdr_preview_draft.unwrap().open);
                    assert_eq!(bp.focus.current, outside, "background retirement must not steal unrelated focus");
                });
                assert_eq!(save_count.get(),0);
            }
        });
    }

    #[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    #[test]
    fn m53p_hdr_back_reopen_late_failure_keeps_new_confirmation() {
        isolated_color_fixture(module_path!(), "m53p_hdr_back_reopen_late_failure_keeps_new_confirmation",
            |ctx, app, bp| {
                use ManagedHdrMappingId::{SoftHighlights, Stock};
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut abandoned = None;
                let mut brightness = 40;
                let mut warmth = 4800;
                for phase in 0..4 {
                    let actions = color_fixture_frame(ctx, &mut textures, app, bp, vec![], |bp, ui, f| {
                        let ctx = ui.ctx();
                        let visit = scope(bp, f, ctx).unwrap();
                        let wake = current_wake_epoch();
                        let id = slot_id(ctx);
                        let now = Instant::now();
                        bp.settings.root_rendered = true;
                        let install = |bp: &BigPicture, shown: HdrDraft, output| {
                            let receipt = ManagedHdrReceipt {
                                connection_key: (1, 100, 1700, 50), output, activation: 9,
                                binding: 11, revision: 13, selected: Stock,
                                applied: Some(Stock), confirmed: Some(Stock),
                            };
                            let mut slot = Slot {
                                visit, reconciler: HdrMappingReconciler::new(
                                    HdrOutputIdentity::odin_internal_auto_sdr(), wake,
                                    ManagedHdrCapability::OdinInternalAutoSdr,
                                ),
                                saved_loaded: true, scope_readback_ready: false, observed_scope: None,
                                retirement_required: false, busy: false, generation: shown.generation,
                                lease: Arc::downgrade(bp.settings.hdr_preview_lease.as_ref().unwrap()),
                                job: Arc::new(()), next_poll: now + REFRESH, last_receipt_at: None,
                            };
                            assert!(slot.reconciler.load_saved(|_| Ok(Stock)));
                            slot.receive_readback(wake, Some(receipt), None, now);
                            assert!(slot.review_readback_ready());
                            ctx.data_mut(|d| d.insert_temp(id, slot));
                            receipt
                        };
                        if phase == 1 {
                            let (_, generation, old) = abandoned.as_ref().unwrap();
                            let prior = bp.settings.hdr_preview_draft.unwrap();
                            assert!(prior.open && prior.steps != HDR_SOFT && prior.steps != HDR_STD);
                            assert!(consume_hdr_preview_back(bp, wake));
                            assert!(bp.settings.hdr_preview_draft.is_none());
                            assert_eq!(bp.settings.last_focus, Some(Id::unique(("bp-set-row", DISPLAY, HDR_DISCLOSURE))));
                            assert!(!job_current(ctx, id, visit, wake, *generation, old));
                            // Device and time inputs are in-memory observations only.
                            let previous = brightness;
                            brightness = settings_brightness_intent(previous, Some(previous), ChoiceChange::Pick(65)).unwrap().0;
                            warmth = night_warmth_target(warmth, ChoiceChange::Step(1)).expect("warmer setting");
                        }
                        if phase <= 1 {
                            let closed = hdr_draft(&mut bp.settings, visit, wake);
                            assert!(!closed.open && closed.steps == HDR_STD);
                            hdr_change(bp, f, ctx, closed, HdrAction::Toggle);
                            let opened = bp.settings.hdr_preview_draft.unwrap();
                            assert!(opened.open && opened.steps == HDR_STD);
                            hdr_change(bp, f, ctx, opened, HdrAction::Preset(1));
                            let shown = bp.settings.hdr_preview_draft.unwrap();
                            let receipt = install(bp, shown, if phase == 0 { 7 } else { 8 });
                            let (_, token) = take_save(ctx, id, visit, wake, shown.generation,
                                Some(receipt.scope_tuple()), Stock, SoftHighlights, now).unwrap();
                            if phase == 0 {
                                abandoned = Some((visit, shown.generation, token));
                                hdr_change(bp, f, ctx, shown, HdrAction::Parameter(0, 12));
                            } else {
                                let mut slot = view(ctx, id, visit, wake, shown.generation, now).unwrap();
                                assert_eq!(slot.finish_save(visit, wake, shown.generation, &token,
                                    SoftHighlights, Ok(SoftHighlights)), Some(Some((receipt.unconfirmed(), SoftHighlights))));
                                let selected = ManagedHdrReceipt {
                                    selected: SoftHighlights, revision: 14, applied: None, confirmed: None, ..receipt
                                };
                                slot.busy = false;
                                slot.receive_readback(wake, Some(selected), Some((receipt, SoftHighlights)), now);
                                assert!(!slot.review_readback_ready(), "ACK alone has no review authority");
                                slot.receive_readback(wake, Some(ManagedHdrReceipt {
                                    applied: Some(SoftHighlights), confirmed: Some(SoftHighlights), ..selected
                                }), None, now);
                                ctx.data_mut(|d| d.insert_temp(id, slot));
                            }
                        } else {
                            let shown = bp.settings.hdr_preview_draft.unwrap();
                            let mut slot = view(ctx, id, visit, wake, shown.generation, now).unwrap();
                            let (old_visit, generation, token) = abandoned.as_ref().unwrap();
                            let saved = slot.reconciler.clone();
                            assert_eq!(slot.finish_save(*old_visit, wake, *generation, token,
                                SoftHighlights, Err(std::io::ErrorKind::WouldBlock.into())), None);
                            assert_eq!(slot.reconciler, saved);
                            assert!(slot.review_readback_ready());
                            assert_eq!(slot.reconciler.saved, Some(SoftHighlights));
                            assert_eq!(slot.reconciler.live.unwrap().output, 8);
                            assert_eq!(slot.reconciler.presentation_state(),
                                ManagedHdrPresentationState::Applied { mapping: SoftHighlights, current_frame: true });
                            assert_eq!(shown.steps, HDR_SOFT);
                            assert_eq!(brightness, 65);
                            assert!(warmth < 4800);
                            if phase == 3 {
                                // An owned error is not silently swallowed. It invalidates
                                // the live claim, but does not undo the last confirmed save.
                                let (_, current) = take_save(ctx, id, visit, wake, shown.generation,
                                    slot.observed_scope, SoftHighlights, Stock, now).unwrap();
                                let mut current_slot = view(ctx, id, visit, wake, shown.generation, now).unwrap();
                                assert_eq!(current_slot.finish_save(visit, wake, shown.generation, &current,
                                    Stock, Err(std::io::ErrorKind::WouldBlock.into())), Some(None));
                                assert_eq!(current_slot.reconciler.saved, Some(SoftHighlights));
                                assert!(current_slot.reconciler.saved_error);
                                assert_eq!(current_slot.reconciler.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
                                assert!(current_slot.reconciler.next_compositor_edit().is_none());
                            }
                        }
                    });
                    assert!(actions.is_empty(), "only offline synthetic observations");
                }
            });
    }

    #[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    #[test]
    fn w53_hdr_review_retires_workers_on_disclosure_back_and_late_output() {
        isolated_color_fixture(module_path!(),
            "w53_hdr_review_retires_workers_on_disclosure_back_and_late_output", |ctx, app, bp| {
                let mut textures = crate::test_textures::FrameTextures::default();
                let confirmed = bp.settings.color_edit_witness();
                for edge in ["disclosure", "back", "same-name output"] {
                    let actions = color_fixture_frame(ctx, &mut textures, app, bp, vec![], |bp, ui, f| {
                        let ctx = ui.ctx();
                        let wake = current_wake_epoch();
                        let visit = scope(bp, f, ctx).unwrap();
                        bp.settings.root_rendered = true;
                        bp.settings.retire_hdr_preview();
                        let id = slot_id(ctx);
                        let opener = Id::unique(("bp-set-row", DISPLAY, HDR_DISCLOSURE));
                        let detail = Id::unique(("bp-set-row", DISPLAY, "disp-hdr-preview-ev"));
                        let setup = |bp: &mut BigPicture, f: &mut Frame, output| {
                            let closed = hdr_draft(&mut bp.settings, visit, wake);
                            hdr_change(bp, f, ctx, closed, HdrAction::Toggle);
                            let opened = bp.settings.hdr_preview_draft.unwrap();
                            hdr_change(bp, f, ctx, opened, HdrAction::Preset(1));
                            let shown = bp.settings.hdr_preview_draft.unwrap();
                            assert!(shown.open);
                            assert_eq!(shown.steps, HDR_SOFT);
                            let receipt = ManagedHdrReceipt {
                                connection_key: (1, 100, 1700, 50), output, activation: 9,
                                binding: 11, revision: 13, selected: ManagedHdrMappingId::Stock,
                                applied: Some(ManagedHdrMappingId::Stock),
                                confirmed: Some(ManagedHdrMappingId::Stock),
                            };
                            let mut reconciler = HdrMappingReconciler::new(
                                HdrOutputIdentity::odin_internal_auto_sdr(), wake,
                                ManagedHdrCapability::OdinInternalAutoSdr,
                            );
                            assert!(reconciler.load_saved(|_| Ok(ManagedHdrMappingId::Stock)));
                            reconciler.observe_get(wake, Some(receipt));
                            let observed_scope = reconciler.last_scope;
                            let lease = Arc::downgrade(bp.settings.hdr_preview_lease.as_ref().unwrap());
                            let now = Instant::now();
                            ctx.data_mut(|d| d.insert_temp(id, Slot {
                                visit, reconciler, saved_loaded: true, scope_readback_ready: true,
                                observed_scope, retirement_required: false, busy: false,
                                generation: shown.generation, lease, job: Arc::new(()),
                                next_poll: now + REFRESH, last_receipt_at: Some(now),
                            }));
                            (shown, receipt, observed_scope)
                        };
                        let (shown, first, first_scope) = setup(bp, f, 7);
                        let (_, old_job) = take_save(ctx, id, visit, wake, shown.generation,
                            first_scope, ManagedHdrMappingId::Stock,
                            ManagedHdrMappingId::SoftHighlights, Instant::now()).unwrap();
                        assert!(job_current(ctx, id, visit, wake, shown.generation, &old_job));
                        bp.focus.current = Some(detail);
                        bp.settings.last_focus = Some(detail);
                        bp.settings.pending_step = Some((detail, 1));
                        let mut rows = Vec::new();
                        hdr_rows(&mut rows, shown, true);
                        let old_step = rows.into_iter().find_map(|r| match r {
                            Row::Choice { key, step, .. } if key == "disp-hdr-preview-ev" => Some(step),
                            _ => None,
                        }).unwrap();
                        match edge {
                            "disclosure" => hdr_change(bp, f, ctx, shown, HdrAction::Toggle),
                            "back" => assert!(consume_active_settings_back(bp)),
                            _ => {
                                // Same display name/capability; only the real output identity differs.
                                let mut slot = ctx.data(|d| d.get_temp::<Slot>(id)).unwrap();
                                assert!(observe_slot_scope(&mut slot,
                                    Some(ManagedHdrReceipt { output: 8, ..first })));
                                ctx.data_mut(|d| d.insert_temp(id, slot));
                                (old_step.run)(bp, f, ctx, ChoiceChange::Pick(12));
                            }
                        }
                        assert!(!job_current(ctx, id, visit, wake, shown.generation, &old_job));
                        assert_eq!(bp.focus.current, Some(opener));
                        assert!(bp.settings.pending_step.is_none());
                        let closed = hdr_draft(&mut bp.settings, visit, wake);
                        assert!(!closed.open && closed.steps == HDR_STD);

                        let (fresh, _, fresh_scope) = setup(bp, f, if edge == "same-name output" { 8 } else { 7 });
                        assert!(!job_current(ctx, id, visit, wake, shown.generation, &old_job));
                        let (_, fresh_job) = take_save(ctx, id, visit, wake, fresh.generation,
                            fresh_scope, ManagedHdrMappingId::Stock,
                            ManagedHdrMappingId::SoftHighlights, Instant::now()).unwrap();
                        assert!(job_current(ctx, id, visit, wake, fresh.generation, &fresh_job));
                        assert_eq!(bp.settings.hdr_preview_draft, Some(fresh));
                    });
                    assert!(actions.is_empty(), "no real display action");
                    assert_eq!(bp.settings.color_edit_witness(), confirmed);
                }
            });
    }

    #[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    #[test]
    fn hdr_managed_rows_do_not_reenter_context_on_paint_expiry_or_save() {
        isolated_color_fixture(module_path!(), "hdr_managed_rows_do_not_reenter_context_on_paint_expiry_or_save", |ctx,app,bp| {
            let mut textures = crate::test_textures::FrameTextures::default();
            let wake = current_wake_epoch();
            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
            for expired in [false, true] {
                let calls = calls.clone();
                color_fixture_frame(ctx, &mut textures, app, bp, vec![], |bp,ui,f| {
                    let ctx = ui.ctx();
                    let visit = scope(bp, f, ctx).expect("real root Settings visit");
                    let mut shown = hdr_draft(&mut bp.settings, visit, wake);
                    shown.open = true; shown.steps = HDR_SOFT;
                    bp.settings.hdr_preview_draft = Some(shown);
                    let id = slot_id(ctx);
                    let mut r = HdrMappingReconciler::new(HdrOutputIdentity::odin_internal_auto_sdr(), wake, ManagedHdrCapability::OdinInternalAutoSdr);
                    assert!(r.load_saved(|_| Ok(ManagedHdrMappingId::Stock)));
                    r.observe_get(wake, Some(ManagedHdrReceipt { connection_key:(1,100,1700,50), output:7, activation:9, binding:11,
                        revision:13, selected:ManagedHdrMappingId::Stock, applied:Some(ManagedHdrMappingId::Stock), confirmed:Some(ManagedHdrMappingId::Stock) }));
                    let now = Instant::now();
                    let lease = Arc::downgrade(bp.settings.hdr_preview_lease.as_ref().unwrap());
                    let observed_scope = r.last_scope;
                    let receipt = r.live.unwrap();
                    let slot = Slot { visit, reconciler:r, busy:false, saved_loaded:true, scope_readback_ready:true,
                        observed_scope, retirement_required:false, generation:shown.generation, lease, job:Arc::new(()),
                        next_poll:now + REFRESH, last_receipt_at:Some(now) };
                    ctx.data_mut(|d| d.insert_temp(id,slot));
                    if expired {
                        // Even a Save painted before expiry cannot claim a job at TTL.
                        assert!(take_save(ctx,id,visit,wake,shown.generation,observed_scope,
                            ManagedHdrMappingId::Stock,ManagedHdrMappingId::SoftHighlights,now+TTL).is_none());
                        let mut stale_rows = Vec::new();
                        hdr_rows(&mut stale_rows,shown,true);
                        decorate_with(&mut stale_rows,0,bp,f,ctx,visit,wake,shown,true,
                            |_,_,_| ManagedHdrCapability::OdinInternalAutoSdr,
                            |_,_,_,_,_,_,_| {}, |_,_,_,_,_,_,_,_| panic!("expired Save dispatched"));
                        assert!(!stale_rows.iter().any(|row| matches!(row,Row::Button{key,..} if key=="disp-hdr-mapping-save")));
                        assert_eq!(bp.settings.hdr_preview_draft,Some(shown));
                        let mut slot = ctx.data(|d|d.get_temp::<Slot>(id)).unwrap();
                        assert!(slot.reconciler.live.is_none());
                        for rejected in [None, Some(ManagedHdrReceipt { revision: 0, ..receipt }),
                            Some(ManagedHdrReceipt { revision: receipt.revision - 1, ..receipt })] {
                            slot.receive_readback(wake, Some(receipt), None, Instant::now());
                            assert!(slot.review_readback_ready());
                            slot.receive_readback(wake, rejected, None, Instant::now());
                            assert!(!slot.review_readback_ready());
                        }
                        slot.receive_readback(wake, Some(receipt), None, Instant::now());
                        let ack = ManagedHdrReceipt {
                            revision: receipt.revision + 1, selected: ManagedHdrMappingId::SoftHighlights,
                            applied: None, confirmed: None, ..receipt
                        };
                        slot.receive_readback(wake, Some(ack), Some((receipt, ack.selected)), Instant::now());
                        assert_eq!(slot.reconciler.live, Some(ack));
                        assert!(!slot.review_readback_ready(), "only GET may restore saved-review authority");
                        let fresh = ManagedHdrReceipt { revision: ack.revision + 1, ..receipt };
                        slot.receive_readback(wake, Some(fresh), None, Instant::now());
                        ctx.data_mut(|d|d.insert_temp(id,slot));
                    }
                    let called = calls.clone();
                    let mut rows = vec![];
                    hdr_rows(&mut rows,shown,true);
                    decorate_with(&mut rows, 0, bp, f, ctx, visit, wake, shown, true, |_,_,_| ManagedHdrCapability::OdinInternalAutoSdr,
                        |_,_,_,_,_,_,_| {}, move |_,ctx,visit,wake,generation,painted_scope,expected,desired| {
                            let id = slot_id(ctx);
                            assert_eq!(expected, ManagedHdrMappingId::Stock);
                            assert_eq!(desired, ManagedHdrMappingId::SoftHighlights);
                            assert!(take_save(ctx,id,visit,wake.wrapping_add(1),generation,painted_scope,expected,desired,Instant::now()).is_none());
                            assert!(take_save(ctx,id,visit,wake,generation.wrapping_add(1),painted_scope,expected,desired,Instant::now()).is_none());
                            assert!(take_save(ctx,id,visit,wake,generation,painted_scope,expected,desired,Instant::now()).is_some());
                            assert!(take_save(ctx,id,visit,wake,generation,painted_scope,expected,desired,Instant::now()).is_none());
                            called.set(called.get()+1);
                        });
                    let cached = ctx.data(|d| d.get_temp::<Slot>(id)).unwrap();
                    assert!(cached.review_readback_ready(), "fresh independent GET is required to show Save");
                    // Execute the actual row callback (including all gesture/capability guards).
                    let effect = rows.into_iter().find_map(|row| match row {
                        Row::Button {key, act:Act::Effect(f), ..} if key=="disp-hdr-mapping-save" => Some(f), _=>None,
                    }).expect("reviewed Soft Save");
                    effect(bp,f,ctx);
                });
            }
            assert_eq!(calls.get(), 2);
        });
    }

}

fn hdr_rows(rows: &mut Vec<Row>, shown: HdrDraft, controls_enabled: bool) {
    rows.push(toggle_enabled(HDR_DISCLOSURE, t!("Advanced HDR tuning preview"),
        t!("Preview only. Display settings and the original color table are unchanged."),
        shown.open, controls_enabled,
        act(move |bp, f, ctx| hdr_change(bp,f,ctx,shown,HdrAction::Toggle))));
    if !shown.open { return; }
    let is_standard = shown.steps == HDR_STD;
    let is_soft = shown.steps == HDR_SOFT;
    let value = if is_standard { t!("Standard") } else if is_soft { t!("Soft highlights") } else { t!("Custom") };
    rows.push(choice("disp-hdr-preview-preset", t!("HDR preview preset"), "", value.into(),
        !controls_enabled || is_standard, !controls_enabled || is_soft,
        StepAct { menu: None, run: Box::new(move |bp, f, ctx, change| {
            let i = match change {
                ChoiceChange::Step(n) if n < 0 => 0,
                ChoiceChange::Step(n) if n > 0 => if is_soft && n > 1 {0} else {1},
                ChoiceChange::Pick(i @ 0..=1) => i,
                _ => return,
            };
            hdr_change(bp,f,ctx,shown,HdrAction::Preset(i));
        }) }));
    for (index,(key,title)) in [
        ("disp-hdr-preview-ev", t!("Exposure (EV)")),
        ("disp-hdr-preview-mid", t!("Midtones")),
        ("disp-hdr-preview-sat", t!("Saturation")),
        ("disp-hdr-preview-shoulder", t!("Highlight shoulder")),
    ].into_iter().enumerate() {
        let v = shown.steps[index];
        let count = HDR_COUNTS[index];
        let label = match index {
            0 => format!("{:+.2} EV", v as f64/4. - 2.),
            1 => format!("{:.2}×", 0.5 + v as f64/4.),
            2 => format!("{}%", v*25),
            _ => format!("{}%", v*5),
        };
        let note = if index == 3 { t!("Compresses near-gamut highlights; neutral white is unchanged.") } else { "" };
        let row = choice(key, title, note, label, !controls_enabled || v == 0,
            !controls_enabled || v + 1 == count, StepAct { menu: None, run: Box::new(move |bp,f,ctx,change| {
                if change == ChoiceChange::Step(0) { return; }
                let next = change.index(count, v);
                hdr_change(bp, f, ctx, shown, HdrAction::Parameter(index,next));
            }) });
        rows.push(use_wide_slider(row, WideSlider {
            kind: WideSliderKind::HdrPreview { generation: shown.generation,
                revision: shown.revision, wake: shown.wake },
            steps: count, enabled: controls_enabled,
        }, v as f32 / (count - 1) as f32));
    }

    let Some(model) = hdr_math::Tuning::from_steps(shown.steps) else { return; };
    rows.push(hdr_bar(t!("Reference mapping"), t!("Standard native G22 model"), hdr_math::Tuning::NEUTRAL));
    rows.push(hdr_bar(t!("Adjusted mapping"), t!("Modeled RGB swatches, not a display measurement"), model));
    rows.push(Row::Info { label: t!("Output status").into(),
        value: t!("Preview only: managed HDR tuning and readback are unavailable.").into() });
    rows.push(action_row("disp-hdr-preview-reset", icons::RESTORE, t!("Reset HDR preview to standard"),
        act(move |bp,f,ctx| hdr_change(bp,f,ctx,shown,HdrAction::Reset))));
}


// Full drawer fixtures isolate the mock client's startup, storage and platform
// before constructing SteamApp. No real account, file, compositor or device.
#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn isolated_color_fixture(module: &str, test: &str, run: impl FnOnce(&egui::Context, &mut crate::app::SteamApp, &mut BigPicture)) {
    const CHILD: &str = "AURORA_M30O_COLOR_FIXTURE";
    let name = format!("{}::{test}", module.split_once("::").unwrap().1);
    if std::env::var(CHILD).as_deref() != Ok(name.as_str()) {
        let temp = tempfile::tempdir().unwrap();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", &name, "--nocapture", "--skip", "--demo", "--skip", "--no-local", "--skip", "--no-auto-login"])
            .env(CHILD, &name).env("RUST_MIN_STACK", "8388608").env("AURORA_WAYLAND_PROBE", "1")
            .env_remove("ENABLE_HDR_WSI").env_remove("DXVK_HDR").env_remove("PROTON_ENABLE_HDR");
        for var in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
            "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] { cmd.env(var, temp.path()); }
        let out = cmd.output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("M30O_COLOR_FIXTURE_DONE"), "{out:?}");
        return;
    }
    let _home = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("isolated mock profile");
    store::disable_for_preview().unwrap();
    let ctx = egui::Context::default();
    ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
    let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
    assert!(app.demo && app.local.games.is_empty() && client::store::preview_root().is_some());
    // Mock client stays installed. Enable the interactive UI gate only in this
    // isolated fixture, with injected disk/compositor and no native Odin backend.
    app.demo = false;
    let mut bp = BigPicture::default();
    apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(&ctx);
    bp.open_settings_at(DISPLAY, 1.0);
    run(&ctx, &mut app, &mut bp);
    println!("M30O_COLOR_FIXTURE_DONE");
}

#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
#[test]
fn w53_color_editor_releases_pending_work_without_waiting_for_another_paint() {
    isolated_color_fixture(module_path!(), "w53_color_editor_releases_pending_work_without_waiting_for_another_paint",
        |ctx, app, bp| {
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut actions = Vec::new();
            for edge in ["navigation", "login", "exit"] {
                bp.open_settings_at(DISPLAY, 1.0);
                color_fixture_frame(ctx, &mut textures, app, bp, vec![], |bp, ui, f| {
                    open(bp, f, ui.ctx());
                });
                let old = std::sync::Arc::downgrade(
                    bp.settings.display_color_editor_lease.as_ref().expect("active color editor"));
                bp.on_event(&client::Event::Link(client::Link::Online), &app.client, 7, &mut actions);
                assert!(old.upgrade().is_some(), "an online tick must preserve the current edit");
                match edge {
                    "navigation" => bp.arrive(3.0, 0.0),
                    "login" => bp.on_event(&client::Event::Connecting, &app.client, 7, &mut actions),
                    _ => bp.leave_unchecked(ctx),
                }
                assert!(old.upgrade().is_none(), "{edge} left the previous editor live");
                assert!(bp.settings.display_color_readout_parent.is_none());
                assert!(!bp.settings.display_color_readout_focus_pending);
            }
        });
}

#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn color_fixture_frame(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
    app: &mut crate::app::SteamApp, bp: &mut BigPicture, events: Vec<egui::Event>,
    body: impl FnMut(&mut BigPicture, &mut Ui, &mut Frame)) -> Vec<Action> {
    color_fixture_output(ctx, textures, app, bp, events, body).0
}

#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn color_fixture_output(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
    app: &mut crate::app::SteamApp, bp: &mut BigPicture, events: Vec<egui::Event>,
    body: impl FnMut(&mut BigPicture, &mut Ui, &mut Frame)) -> (Vec<Action>, egui::FullOutput) {
    let mut body = body;
    let now = 2.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
    let view = Rect::from_min_size(pos2(0.0,0.0), vec2(1280.0, 900.0));
    let raw = egui::RawInput { screen_rect: Some(view), time: Some(now), focused: true, events, ..Default::default() };
    let mut actions = Vec::new();
    let mut output = ctx.run_ui(raw, |ui| {
        bp.focus.begin(ui, None, false);
        let mut frame = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0, view, pad: 24.0, now,
            x:false, y:false, lt:false, rt:false, lb:false, rb:false, start:false, stick_scroll:0.0 };
        body(bp, ui, &mut frame);
        bp.focus.end(&[Control::Vibrance.id()], Control::Back.id());
    });
    textures.finish(&mut output);
    (actions, output)
}

#[cfg(test)]
mod hdr_preview_tests {
    use super::*;
    pub(super) fn visit() -> Visit {
        Visit { owner: Default::default(), launch: 3, connection: None, epochs: (1,2),
            page: 4, page_since: 5, viewport: egui::ViewportId::ROOT }
    }
    #[test]
    fn display_hdr_rows_render_real_mapped_swatches_without_an_apply_action() {
        let closed = HdrDraft::initial(visit(), 8);
        let draw = |d| { let mut r = Vec::new(); hdr_rows(&mut r, d, true); r };
        let closed_rows = draw(closed);
        assert!(matches!(&closed_rows[..], [Row::Toggle {key, on:false, ..}] if key == HDR_DISCLOSURE));
        let opened = closed.next(HdrAction::Toggle).unwrap();
        let manual = opened.next(HdrAction::Parameter(2,0)).unwrap();
        for d in [opened, manual, manual.next(HdrAction::Reset).unwrap()] {
            let rows = draw(d);
            assert_eq!(rows.iter().filter(|r| matches!(r, Row::Choice {..})).count(), 5);
            let rails = rows.iter().filter_map(|r| match r {
                Row::Choice { wide_slider: Some(rail), slider_fraction: Some(value), .. } => Some((rail, *value)),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(rails.len(), HDR_COUNTS.len());
            for (i, (rail, value)) in rails.into_iter().enumerate() {
                assert_eq!(rail.kind, WideSliderKind::HdrPreview { generation: d.generation,
                    revision: d.revision, wake: d.wake });
                assert_eq!(rail.steps, HDR_COUNTS[i]);
                assert_eq!(value, d.steps[i] as f32 / (rail.steps - 1) as f32);
            }
            let actions: Vec<_> = rows.iter().filter_map(|r| match r {
                Row::Button {key,..} => Some(key.as_str()), _ => None,
            }).collect();
            assert_eq!(actions, vec!["disp-hdr-preview-reset"]);
            let bands: Vec<_> = rows.iter().filter_map(|r| match r {
                Row::StorageBar {segments,..} => Some(segments), _ => None,
            }).collect();
            assert_eq!(bands.len(), 2);
            assert_eq!(bands[0].len(), HDR_KNOTS.len());
            assert_eq!(bands[1].len(), HDR_KNOTS.len());
            assert_eq!(bands[0] == bands[1], d.steps == HDR_STD);
            let t = hdr_math::Tuning::from_steps(d.steps).unwrap();
            for ((fraction,actual),knot) in bands[1].iter().zip(HDR_KNOTS) {
                let [r,g,b] = t.swatch(knot);
                assert_eq!(*fraction, 1.0 / HDR_KNOTS.len() as f32);
                assert_eq!(*actual, Color32::from_rgb(r,g,b));
            }
        }
    }

    #[test]
    fn hdr_preview_edits_reset_and_discard_match_the_original_swatches() {
        let closed = HdrDraft::initial(visit(), 8);
        assert!(closed.next(HdrAction::Preset(1)).is_none());
        let standard = closed.next(HdrAction::Toggle).unwrap();
        let soft = standard.next(HdrAction::Preset(1)).unwrap();
        assert_eq!(hdr_math::Tuning::from_steps(soft.steps), Some(hdr_math::Tuning::SOFT));
        for (i, v) in [(0,12), (1,5), (2,0), (3,19)] {
            let n = standard.next(HdrAction::Parameter(i,v)).unwrap();
            let changed = hdr_math::Tuning::from_steps(n.steps).unwrap();
            assert!(HDR_KNOTS.iter().any(|&k| changed.swatch(k) != hdr_math::Tuning::NEUTRAL.swatch(k)));
            let reset = n.next(HdrAction::Reset).unwrap();
            assert_eq!(reset.steps, HDR_STD);
            assert_ne!(reset.revision, standard.revision);
            assert_eq!(reset.next(HdrAction::Toggle).unwrap().open, false);
        }
        assert_eq!(soft.next(HdrAction::Toggle).unwrap().steps, HDR_STD);
        assert!(soft.next(HdrAction::Parameter(4, 0)).is_none());
        assert!(soft.next(HdrAction::Parameter(3, 21)).is_none());
        assert!(soft.next(HdrAction::Preset(2)).is_none());
        assert!(HdrDraft {revision:u64::MAX, ..soft}.next(HdrAction::Reset).is_none());
    }

    #[test]
    fn w53_m43v_hdr_mode_roundtrip_projects_independent_rail_limits() {
        const KEYS: [&str; 4] = [
            "disp-hdr-preview-ev",
            "disp-hdr-preview-mid",
            "disp-hdr-preview-sat",
            "disp-hdr-preview-shoulder",
        ];
        const LOW: [&str; 4] = ["-2.00 EV", "0.50×", "0%", "0%"];
        const HIGH: [&str; 4] = ["+2.00 EV", "2.00×", "150%", "100%"];
        let rails = |draft: HdrDraft| {
            let mut rows = Vec::new();
            hdr_rows(&mut rows, draft, true);
            rows.into_iter()
                .filter_map(|row| match row {
                    Row::Choice {
                        key, value, at_start, at_end, wide_slider: Some(slider),
                        slider_fraction, ..
                    } => Some((key, value, at_start, at_end, slider, slider_fraction)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        for (scale, width) in [(1.0, 620.0), (1.42, 310.0), (1.5, 250.0)] {
            let closed = HdrDraft::initial(visit(), 8);
            let standard = closed.next(HdrAction::Toggle).unwrap();
            let soft = standard.next(HdrAction::Preset(1)).unwrap();
            let mut draft = soft;
            for (i, key) in KEYS.into_iter().enumerate() {
                for upper in [true, false] {
                    let rows = rails(draft);
                    let (ref actual_key, _, _, _, slider, fraction) = rows[i];
                    assert_eq!(actual_key, key);
                    let card = Rect::from_min_size(pos2(40.0, 80.0), vec2(width, 120.0 * scale));
                    let field = settings_wide_slider_track(card, slider.kind, scale).0;
                    let travel = primitives::compute_sp_slider_geometry(field, 0.5, scale).track;
                    assert!(card.contains_rect(field) && field.is_positive() && travel.is_positive());

                    let x = if upper { field.right() } else { field.left() };
                    let limit = if upper { HDR_COUNTS[i] - 1 } else { 0 };
                    let pick = settings_wide_slider_pick(slider, fraction, field, scale, x);
                    assert_eq!(pick, Some(limit), "{key} at scale {scale}");
                    let mut expected = draft.steps;
                    expected[i] = limit;
                    draft = draft.next(HdrAction::Parameter(i, pick.unwrap())).unwrap();
                    assert_eq!(draft.steps, expected, "editing {key} moved a different rail");

                    let rows = rails(draft);
                    let (_, ref label, at_start, at_end, slider, fraction) = rows[i];
                    assert_eq!(label, if upper { HIGH[i] } else { LOW[i] });
                    assert_eq!((at_start, at_end), (!upper, upper));
                    assert_eq!(fraction, Some(if upper { 1.0 } else { 0.0 }));
                    assert_eq!(settings_wide_slider_pick(slider, fraction, field, scale, x), None);
                    assert!(draft.next(HdrAction::Parameter(i, HDR_COUNTS[i])).is_none());
                }
            }

            assert_eq!(draft.steps, [0, 0, 0, 0]);
            let back_to_soft = draft.next(HdrAction::Preset(1)).unwrap();
            assert_eq!(back_to_soft.steps, soft.steps);
            assert_eq!(back_to_soft.next(HdrAction::Preset(0)).unwrap().steps, standard.steps);
            let cancelled = draft.next(HdrAction::Toggle).unwrap();
            assert!(rails(cancelled).is_empty());
            assert_eq!(cancelled.next(HdrAction::Toggle).unwrap().steps, standard.steps);
        }
    }

    #[test]
    fn hdr_preview_drafts_do_not_cross_visits_or_wakes() {
        let a = HdrDraft::initial(visit(), 22).next(HdrAction::Toggle).unwrap()
            .next(HdrAction::Preset(1)).unwrap().next(HdrAction::Parameter(0, 12)).unwrap();
        for (next, wake) in [
            (Visit {page:99,..a.visit}, 22), (Visit {page_since:99,..a.visit}, 22),
            (Visit {launch:99,..a.visit}, 22), (Visit {epochs:(99,99),..a.visit}, 22),
            (Visit {connection:Some(99),..a.visit}, 22), (a.visit, 23),
        ] {
            let mut bp = BigPicture::default();
            bp.settings.hdr_preview_draft = Some(a);
            assert_eq!(hdr_draft(&mut bp.settings, a.visit, a.wake), a);
            let changed = hdr_draft(&mut bp.settings, next, wake);
            assert!(!changed.open);
            assert_eq!(changed.steps, HDR_STD);
            let returned = hdr_draft(&mut bp.settings, a.visit, 22);
            assert!(!returned.open);
            assert_eq!(returned.steps, HDR_STD);
            assert_ne!(returned.generation, a.generation);
            assert!(!apply_hdr_preview(&mut bp, a, HdrAction::Reset));
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_hdr_parameter_contact_cannot_edit_a_replacement_preset() {
        isolated_color_fixture(module_path!(), "w53_hdr_parameter_contact_cannot_edit_a_replacement_preset",
            |ctx, app, bp| {
            const KEY: &str = "disp-hdr-preview-ev";
            fn paint(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, scale: f32) -> egui::Pos2 {
                f.s = scale;
                let mut rows = Vec::new();
                add_hdr_preview(&mut rows, bp, f, ui.ctx());
                let row = rows.into_iter().find(|r| matches!(r, Row::Choice { key, .. } if key == KEY)).unwrap();
                let Row::Choice { key, label, note, value, at_start, at_end, slider_fraction, wide_slider, step } = row
                    else { unreachable!() };
                let clip = ui.clip_rect();
                let font = w::font(16.0 * scale);
                let body = W21BodyInput { native: true, active: !bp.launch_dialog, scrolling: false,
                    direction: None, clip, reveal: std::cell::Cell::new(None) };
                let face = ChoicePresentation { reference: None, gap_style: None, gap2_system: false,
                    skin_overlay: bp.launch_dialog, steam_skin: true, steam_launcher: true, section: DISPLAY,
                    x: 48.0, width: 416.0, control_scale: scale, row_gap: 5.0, row_clip: clip, s: scale,
                    dir: None, field_label_font: &font, field_note_font: &font };
                let caption = if scale >= 1.5 {
                    format!("{label} / Exposure adjustment for an extended display preview / Belichtung und Farbabbildung mit langen lokalisierten Beschriftungen / Ajustement de l’exposition et du rendu pour cet aperçu")
                } else { format!("{label} / Exposure / Belichtung / Exposition") };
                let entry = ChoiceEntry { key, label: caption,
                    note, value, at_start, at_end, slider_fraction, wide_slider, step };
                let id = Id::unique(("bp-set-row", DISPLAY, KEY));
                let slider = entry.wide_slider.expect("HDR parameter is a real rail");
                let mut field = Rect::NOTHING;
                let (_, picked) = draw_choice(bp, f, ui, 70.0, face, entry,
                    |label, note, _| (label + note + 24.0 * scale).max(70.0 * scale), &body,
                    |bp, _, rect| {
                        field = settings_wide_slider_track(rect, slider.kind, scale).0;
                        (id, body.focus_item(&mut bp.focus, ui, id, rect, clip), rect)
                    });
                if let Some((step, change)) = picked { (step.run)(bp, f, ui.ctx(), change); }
                assert!(field.is_positive() && clip.contains_rect(field));
                let travel = primitives::compute_sp_slider_geometry(field, 0.0, scale).track;
                pos2(travel.left() + 0.75 * travel.width(), travel.center().y)
            }
            let mut textures = crate::test_textures::FrameTextures::default();
            let confirmed = bp.settings.color_edit_witness();
            color_fixture_frame(ctx, &mut textures, app, bp, vec![], |bp, ui, f| {
                let visit = scope(bp, f, ui.ctx()).unwrap();
                let closed = hdr_draft(&mut bp.settings, visit, current_wake_epoch());
                hdr_change(bp, f, ui.ctx(), closed, HdrAction::Toggle);
            });
            let button = |pos, pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            for (edge, scale) in [("preset", 1.0), ("cover", 1.42), ("reflow", 1.0),
                ("cancel", 1.42), ("reopen", 1.0), ("fresh", 1.42),
                ("reopen", 1.5), ("fresh", 1.5)] {
                let mut target = pos2(0.0, 0.0);
                color_fixture_frame(ctx, &mut textures, app, bp, vec![], |bp, ui, f| {
                    let shown = bp.settings.hdr_preview_draft.unwrap();
                    hdr_change(bp, f, ui.ctx(), shown, HdrAction::Reset);
                    target = paint(bp, ui, f, scale);
                });
                let start = target - vec2(22.0 * scale, 0.0);
                color_fixture_frame(ctx, &mut textures, app, bp, vec![egui::Event::PointerMoved(start),
                    button(start, true)], |bp, ui, f| {
                    paint(bp, ui, f, scale);
                    if edge == "preset" {
                        let mut rows = Vec::new();
                        add_hdr_preview(&mut rows, bp, f, ui.ctx());
                        let preset = rows.into_iter().find_map(|r| match r {
                            Row::Choice { key, step, .. } if key == "disp-hdr-preview-preset" => Some(step),
                            _ => None,
                        }).unwrap();
                        (preset.run)(bp, f, ui.ctx(), ChoiceChange::Step(1));
                        assert_eq!(bp.settings.hdr_preview_draft.unwrap().steps, HDR_SOFT);
                    }
                });
                let mut move_events = vec![egui::Event::PointerMoved(target)];
                if edge == "cancel" {
                    move_events.push(egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                        phase: egui::TouchPhase::Cancel, pos: target, force: None });
                }
                color_fixture_frame(ctx, &mut textures, app, bp, move_events, |bp, ui, f| {
                    bp.launch_dialog = edge == "cover";
                    if edge == "reopen" {
                        bp.settings.root_rendered = true;
                        assert!(consume_active_settings_back(bp));
                        let opener = Some(Id::unique(("bp-set-row", DISPLAY, HDR_DISCLOSURE)));
                        assert_eq!(bp.focus.current, opener);
                        let visit = scope(bp, f, ui.ctx()).unwrap();
                        let closed = hdr_draft(&mut bp.settings, visit, current_wake_epoch());
                        hdr_change(bp, f, ui.ctx(), closed, HdrAction::Toggle);
                        assert_eq!(bp.settings.hdr_preview_draft.unwrap().steps, HDR_STD);
                        assert_eq!(bp.focus.current, opener);
                    }
                    paint(bp, ui, f, if edge == "reflow" { 1.42 } else { scale });
                    bp.launch_dialog = false;
                });
                let prior = bp.settings.hdr_preview_draft.unwrap();
                color_fixture_frame(ctx, &mut textures, app, bp, vec![button(target, false)], |bp, ui, f| {
                    paint(bp, ui, f, scale);
                });
                let expected = if edge == "fresh" {
                    prior.next(HdrAction::Parameter(0, 12)).unwrap()
                } else { prior };
                assert_eq!(bp.settings.hdr_preview_draft, Some(expected), "{edge}");
            }
            // The same visible rail retains its original controller ID and detents.
            let prior = bp.settings.hdr_preview_draft.unwrap();
            color_fixture_frame(ctx, &mut textures, app, bp, vec![], |bp, ui, f| {
                let id = Id::unique(("bp-set-row", DISPLAY, KEY));
                bp.focus.redirect_direction(id);
                bp.settings.pending_step = Some((id, -1));
                paint(bp, ui, f, 1.42);
                assert_eq!(bp.focus.current, Some(id));
                bp.settings.pending_step = None;
            });
            assert_eq!(bp.settings.hdr_preview_draft, prior.next(HdrAction::Parameter(0, prior.steps[0] - 1)));
            assert_eq!(bp.settings.color_edit_witness(), confirmed, "preview never writes confirmed settings");
        });
    }

    #[test]
    fn hdr_preview_back_section_roundtrip_discards_custom() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp.open_settings_at(DISPLAY, 1.0);
        bp.settings.root_rendered = true;
        let fixed = Visit { page: bp.page_focus_epoch, page_since: bp.page_since.to_bits(), ..visit() };
        let wake = current_wake_epoch();
        let opener = Id::unique(("bp-set-row", DISPLAY, HDR_DISCLOSURE));
        let custom_row = Id::unique(("bp-set-row", DISPLAY, "disp-hdr-preview-ev"));
        // Non-default in-memory SDR settings are independent of the preview.
        bp.settings.color_engine.settings.apply_preset(color_pass::ColorPreset::Custom);
        bp.settings.color_engine.settings.vibrancy = 1.2;
        bp.settings.color_engine.settings.temperature_k = 5700;
        let sdr = bp.settings.color_engine.settings;
        let confirmed = bp.settings.color_edit_witness();

        // Exercise the real local sink, all three actions and actual Back owner.
        let open_custom = |bp: &mut BigPicture| {
            let closed = hdr_draft(&mut bp.settings, fixed, wake);
            assert!(!closed.open);
            assert_eq!(closed.steps, HDR_STD);
            let mut rows = Vec::new();
            hdr_rows(&mut rows, closed, true);
            assert!(matches!(&rows[..], [Row::Toggle {key, on:false, ..}] if key == HDR_DISCLOSURE));
            assert!(apply_hdr_preview(bp, closed, HdrAction::Toggle));
            let opened = hdr_draft(&mut bp.settings, fixed, wake);
            assert!(apply_hdr_preview(bp, opened, HdrAction::Preset(1)));
            let soft = hdr_draft(&mut bp.settings, fixed, wake);
            assert_eq!(soft.steps, HDR_SOFT);
            assert!(apply_hdr_preview(bp, soft, HdrAction::Parameter(0, 12)));
            let custom = hdr_draft(&mut bp.settings, fixed, wake);
            assert!(custom.open && custom.steps != HDR_STD && custom.steps != HDR_SOFT);
            bp.focus.current = Some(custom_row);
            bp.settings.last_focus = Some(custom_row);
            custom
        };
        let prior = open_custom(&mut bp);
        bp.settings.pending_step = Some((custom_row, 1));
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.settings.section, DISPLAY);
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(bp.settings.last_focus, Some(opener));
        assert!(bp.settings.pending_step.is_none());
        assert!(bp.settings.hdr_preview_draft.is_none());

        let closed = hdr_draft(&mut bp.settings, fixed, wake);
        assert!(!apply_hdr_preview(&mut bp, prior, HdrAction::Reset));
        assert!(!closed.open && closed.steps == HDR_STD);
        let second = open_custom(&mut bp);
        // This is the actual rail's section-change boundary (the rail calls
        // reset_themes_navigation on every focused section transition).
        for section in [INTERFACE, DISPLAY] {
            bp.settings.section = section;
            bp.settings.reset_themes_navigation();
        }
        assert_eq!(bp.page_focus_epoch, fixed.page);
        assert_eq!(bp.page_since.to_bits(), fixed.page_since);
        assert_eq!(current_wake_epoch(), wake);
        assert!(bp.settings.hdr_preview_draft.is_none());
        let returned = hdr_draft(&mut bp.settings, fixed, wake);
        assert!(!returned.open && returned.steps == HDR_STD);
        assert!(!apply_hdr_preview(&mut bp, second, HdrAction::Reset));
        assert!(!apply_hdr_preview(&mut bp, closed, HdrAction::Toggle));

        // The closed return is the real entry row; selecting it alone can
        // reopen Standard. It does not alter the confirmed CAS/write receipt.
        assert!(apply_hdr_preview(&mut bp, returned, HdrAction::Toggle));
        let reopened = hdr_draft(&mut bp.settings, fixed, wake);
        assert_eq!(reopened.steps, HDR_STD);
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(bp.settings.color_engine.settings, sdr);
        let after = bp.settings.color_edit_witness();
        assert_eq!(after, confirmed);
        assert_eq!(after.revision() - confirmed.revision(), 0, "zero confirmed color writes");
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn sample_witness() -> Witness {
        Witness { prefs: SettingsState::default().color_edit_witness(),
            feedback: RuntimeOutputFeedback { managed: true, hdr: Some(false), direct_scanout: Some(false),
                mapping: color_pass::OutputColorMapping::Legacy },
            wake: 7, output_identity: Some((12, 3)), editable: true }
    }
    fn screen_targets() -> [Rect; 5] {
        std::array::from_fn(|i| Rect::from_min_size(pos2(10.0, 10.0+50.0*i as f32), vec2(160.0, 40.0)))
    }
    fn shot(frame: u64, witness: Witness) -> Presentation {
        Presentation { frame, witness, targets: screen_targets(), visible: [true; 5],
            geometry: Geometry { area: Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 600.0)),
                pixels_per_point: 1.0, unit: 1.0, text_scale: 1.0,
                cards: screen_targets(), targets: screen_targets() },
            focus: Some(Control::Vibrance), active: true }
    }
    fn idle() -> PointerInput {
        PointerInput { down: false, pressed: false, released: false, position: None }
    }

    #[test]
    fn w52_color_editor_never_reuses_a_pressed_track_across_hdr_unknown_or_wake() {
        let editable = sample_witness();
        let target = screen_targets()[0].center();
        let press = PointerInput { down: true, pressed: true, released: false, position: Some(target) };
        let hold = PointerInput { pressed: false, ..press };
        let release = PointerInput { down: false, pressed: false, released: true, ..press };
        assert!(!editable.feedback.hdr_protected(false, false));
        for changed in [
            Witness { feedback: RuntimeOutputFeedback { hdr: Some(true), ..editable.feedback }, editable: false, ..editable },
            // SDR signaling alone must not authorize edits during an applied HDR or unconfirmed mapping.
            Witness { feedback: RuntimeOutputFeedback { mapping: color_pass::OutputColorMapping::Auto, ..editable.feedback }, editable: false, ..editable },
            Witness { feedback: RuntimeOutputFeedback { mapping: color_pass::OutputColorMapping::Unconfirmed, ..editable.feedback }, editable: false, ..editable },
            Witness { feedback: RuntimeOutputFeedback { hdr: None, ..editable.feedback }, editable: false, ..editable },
            Witness { editable: false, ..editable }, // independent Auto-HDR/guard
            Witness { wake: 8, ..editable },
        ] {
            if changed.feedback != editable.feedback {
                assert!(changed.feedback.hdr_protected(false, false));
            }
            let mut gate = InputGate::default();
            assert!(!gate.begin(shot(1, editable), idle()));
            gate.finish(shot(1, editable));
            assert!(gate.begin(shot(2, editable), press));
            assert_eq!(gate.pointer(shot(2, editable), true, press, Some(Control::Vibrance)), None);
            gate.finish(shot(2, editable));
            assert!(!gate.begin(shot(3, changed), hold));
            gate.finish(shot(3, changed));
            assert!(!gate.begin(shot(4, editable), hold));
            gate.finish(shot(4, editable));
            assert!(!gate.begin(shot(5, editable), release));
            assert_eq!(gate.pointer(shot(5, editable), false, release, None), None);
            gate.finish(shot(5, editable));
            let _ = gate.begin(shot(6, editable), idle());
            gate.finish(shot(6, editable));
            assert!(gate.begin(shot(7, editable), press));
            assert_eq!(gate.pointer(shot(7, editable), true, press, Some(Control::Vibrance)), None);
            gate.finish(shot(7, editable));
            assert!(gate.begin(shot(8, editable), release));
            assert_eq!(gate.pointer(shot(8, editable), true, release, None), Some((Control::Vibrance, 0.5)));
            assert_eq!(gate.pointer(shot(8, editable), true, release, None), None);
        }
        // A locked presentation cannot seize preset/reset/rail contacts.
        let locked = Witness { editable: false, ..editable };
        for control in [Control::Preset, Control::Reset, Control::Vibrance, Control::Temperature] {
            let mut g = InputGate::default();
            g.begin(shot(10, locked), idle()); g.finish(shot(10, locked));
            let at = screen_targets()[control.index()].center();
            let p = PointerInput { position: Some(at), ..press };
            assert!(g.begin(shot(11, locked), p));
            assert!(g.pointer(shot(11, locked), true, p, Some(control)).is_none());
            assert!(g.contact.is_none());
        }
    }

    #[test]
    fn w52_color_editor_stale_same_sdr_output_or_preset_cannot_complete_old_press() {
        let old = sample_witness();
        assert!(stable_output_identity(old.feedback, 7, 7, Some((12, 3)), Some((12, 3))));
        assert!(!stable_output_identity(old.feedback, 7, 7, Some((12, 3)), Some((13, 3))));
        assert!(!stable_output_identity(old.feedback, 7, 7, Some((12, 3)), None));
        assert!(!stable_output_identity(old.feedback, 7, 8, Some((12, 3)), Some((12, 3))));
        assert!(stable_output_identity(RuntimeOutputFeedback::default(), 7, 7, None, None));

        let target = screen_targets()[0].center();
        let press = PointerInput { down: true, pressed: true, released: false, position: Some(target) };
        let hold = PointerInput { pressed: false, ..press };
        let release = PointerInput { down: false, pressed: false, released: true, ..press };
        let mut changed_preset = old;
        let preset = if old.prefs.settings.preset == color_pass::ColorPreset::Srgb {
            color_pass::ColorPreset::Native
        } else { color_pass::ColorPreset::Srgb };
        changed_preset.prefs.settings.apply_preset(preset);
        for changed in [
            shot(3, Witness { output_identity: Some((13, 3)), ..old }),
            shot(3, Witness { output_identity: Some((12, 4)), ..old }),
            shot(3, changed_preset),
            // Old track happens to have the same rectangle after a DPI change.
            Presentation { geometry: Geometry { pixels_per_point: 1.42, ..shot(3, old).geometry }, ..shot(3, old) },
            shot(3, Witness { output_identity: None, editable: false, ..old }),
            // Clipping changes even if the old track geometry remains.
            Presentation { visible: [false, true, true, true, true], ..shot(3, old) },
            Presentation { active: false, ..shot(3, old) },
        ] {
            let mut g = InputGate::default();
            g.begin(shot(1, old), idle()); g.finish(shot(1, old));
            assert!(g.begin(shot(2, old), press));
            assert!(g.pointer(shot(2, old), true, press, Some(Control::Vibrance)).is_none());
            g.finish(shot(2, old));
            assert!(!g.begin(changed, hold)); g.finish(changed);
            // A→B→A cannot re-arm a finger that never went neutral.
            assert!(!g.begin(shot(4, old), hold)); g.finish(shot(4, old));
            assert!(!g.begin(shot(5, old), release));
            assert!(g.pointer(shot(5, old), false, release, None).is_none());
            g.finish(shot(5, old));
            g.begin(shot(6, old), idle()); g.finish(shot(6, old));
            assert!(g.begin(shot(7, old), press));
            g.pointer(shot(7, old), true, press, Some(Control::Vibrance));
            g.finish(shot(7, old));
            assert!(g.begin(shot(8, old), release));
            assert_eq!(g.pointer(shot(8, old), true, release, None), Some((Control::Vibrance, 0.5)));
        }
    }

    #[test]
    fn w52_color_editor_close_reopen_drops_unconfirmed_contact_and_retains_actual_preset() {
        let old = sample_witness();
        let target = screen_targets()[Control::Preset.index()].center();
        let press = PointerInput { down: true, pressed: true, released: false, position: Some(target) };
        let release = PointerInput { down: false, pressed: false, released: true, ..press };
        let mut gate = InputGate::default();
        gate.begin(shot(1, old), idle()); gate.finish(shot(1, old));
        assert!(gate.begin(shot(2, old), press));
        assert!(gate.pointer(shot(2, old), true, press, Some(Control::Preset)).is_none());
        // Same route close/reopen creates a new gate. Neither rolling back
        // the old preview nor committing its unconfirmed touch is allowed.
        let mut fresh = old;
        let preset = if old.prefs.settings.preset == color_pass::ColorPreset::Srgb {
            color_pass::ColorPreset::Native
        } else { color_pass::ColorPreset::Srgb };
        fresh.prefs.settings.apply_preset(preset);
        let mut confirmed = fresh.prefs.settings;
        let mut reopened = InputGate::default();
        assert!(!reopened.begin(shot(3, fresh), release));
        assert!(reopened.pointer(shot(3, fresh), false, release, None).is_none());
        edit(&mut confirmed, Intent::Back);
        assert_eq!(confirmed, fresh.prefs.settings);
        assert_eq!(confirmed.preset, preset);
        reopened.finish(shot(3, fresh));
        reopened.begin(shot(4, fresh), idle()); reopened.finish(shot(4, fresh));
        assert!(reopened.begin(shot(5, fresh), press));
        assert!(reopened.pointer(shot(5, fresh), true, press, Some(Control::Preset)).is_none());
        reopened.finish(shot(5, fresh));
        assert!(reopened.begin(shot(6, fresh), release));
        assert_eq!(reopened.pointer(shot(6, fresh), true, release, None), Some((Control::Preset, 0.5)));
    }

    #[test]
    fn w52_color_editor_presets_and_real_rails_preserve_custom_and_back_never_reverts_confirmed() {
        use color_pass::ColorPreset;
        let mut confirmed = color_pass::DisplayColorSettings::default();
        edit(&mut confirmed, Intent::Pick(Control::Vibrance, DISPLAY_VIBRANCY_STEPS.len()-1));
        edit(&mut confirmed, Intent::Pick(Control::Temperature, 2));
        let custom = confirmed;
        assert_eq!(custom.preset, ColorPreset::Custom);
        assert_eq!(custom.vibrancy, *DISPLAY_VIBRANCY_STEPS.last().unwrap());
        assert_eq!(custom.temperature_k, color_pass::DISPLAY_TEMP_STEPS_K[2]);
        let i = ColorPreset::ALL.iter().position(|&p| p == ColorPreset::Srgb).unwrap();
        edit(&mut confirmed, Intent::Pick(Control::Preset, i));
        assert_eq!(confirmed.preset, ColorPreset::Srgb);
        let i = ColorPreset::ALL.iter().position(|&p| p == ColorPreset::Custom).unwrap();
        edit(&mut confirmed, Intent::Pick(Control::Preset, i));
        assert_eq!(confirmed.for_controls().vibrancy, custom.vibrancy);
        assert_eq!(confirmed.temperature_k, custom.temperature_k);
        // A thumb can already be drawn at the nearest notch without the
        // committed value being on it. Both directions cross the exact value.
        let mut between = custom;
        between.set_temperature_k(4300);
        between.set_vibrancy(1.42);
        for (control, warmer, cooler, softer, stronger) in [
            (Control::Temperature, 4000, 4500, 1.42, 1.42),
            (Control::Vibrance, 4300, 4300, 1.40, 1.45),
        ] {
            for (dir, temp, vib) in [(-1, warmer, softer), (1, cooler, stronger)] {
                let mut stepped = between;
                edit(&mut stepped, Intent::Step(control, dir));
                assert_eq!((stepped.temperature_k, stepped.vibrancy), (temp, vib));
                assert_eq!(stepped.preset, ColorPreset::Custom);
                stepped.apply_preset(ColorPreset::Srgb);
                stepped.apply_preset(ColorPreset::Custom);
                assert_eq!((stepped.temperature_k, stepped.vibrancy), (temp, vib));
                let saved = stepped;
                let notch = index(control, stepped.for_controls()).0;
                edit(&mut stepped, Intent::Pick(control, notch));
                edit(&mut stepped, Intent::Back);
                assert_eq!(stepped, saved, "same exact notch and ordinary Back cannot change the receipt");
            }
            let mut last = between;
            edit(&mut last, Intent::Pick(control, usize::MAX));
            let bound = last;
            edit(&mut last, Intent::Step(control, 1));
            assert_eq!(last, bound, "do not wrap or change a value at the upper bound");
        }
        let mut exact = between;
        exact.set_temperature_k(4500);
        exact.set_vibrancy(1.40);
        edit(&mut exact, Intent::Step(Control::Temperature, 1));
        edit(&mut exact, Intent::Step(Control::Vibrance, -1));
        assert_eq!((exact.temperature_k, exact.vibrancy), (5000, 1.35));
        let saved = confirmed;
        edit(&mut confirmed, Intent::Back);
        assert_eq!(confirmed, saved);
        edit(&mut confirmed, Intent::Reset);
        assert_eq!(confirmed, color_pass::DisplayColorSettings::default());
    }

    #[test]
    fn w53_m47f_color_preset_roundtrips_keep_confirmed_rails_and_hdr_preview_separate() {
        use color_pass::ColorPreset;
        let mut committed = color_pass::DisplayColorSettings::default();
        edit(&mut committed, Intent::Pick(Control::Vibrance, 19));
        edit(&mut committed, Intent::Pick(Control::Temperature, 3));
        let custom = committed;
        assert_eq!((custom.preset, custom.vibrancy, custom.temperature_k),
            (ColorPreset::Custom, 1.45, 4500));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut paint_values = |shot: Presentation, values: color_pass::DisplayColorSettings| {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(shot.geometry.area),
                ..Default::default()
            }, |ui| {
                for control in [Control::Vibrance, Control::Temperature] {
                    paint_rail(ui.painter(), control, shot.targets[control.index()],
                        shot.geometry.unit, Some(values), true);
                }
            });
            textures.with_frame(&mut out, |_, output| {
                let centers = output.shapes.iter().filter_map(|entry| match &entry.shape {
                    egui::Shape::Circle(dot) if dot.fill == Color32::WHITE => Some(dot.center),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(centers.len(), 2);
                [centers[0], centers[1]]
            })
        };

        let visit = Visit { owner: Default::default(), launch: 2, connection: None,
            epochs: (3, 4), page: 5, page_since: 6, viewport: egui::ViewportId::ROOT };
        let mut hdr = HdrDraft::initial(visit, 9).next(HdrAction::Toggle).unwrap();
        let bands = |draft: HdrDraft| {
            let model = hdr_math::Tuning::from_steps(draft.steps).unwrap();
            let Row::StorageBar { segments, .. } = hdr_bar("Adjusted mapping", "", model)
                else { unreachable!() };
            segments
        };
        let standard_bands = bands(hdr);
        let mut expected_soft = None;
        let mut w = sample_witness();
        w.prefs.settings = committed;
        let shown = shot(1, w);
        let original_rails = paint_values(shown, committed);

        for cycle in 0..4 {
            // Roundtrip through both built-ins without discarding global Custom.
            for (preset, vibrancy) in [(ColorPreset::Srgb, 0.85), (ColorPreset::Boosted, 1.15)] {
                let i = ColorPreset::ALL.iter().position(|&p| p == preset).unwrap();
                edit(&mut committed, Intent::Pick(Control::Preset, i));
                let values = committed.for_controls();
                assert_eq!((values.preset, values.vibrancy, values.temperature_k),
                    (preset, vibrancy, 6500));
            }
            edit(&mut committed, Intent::Pick(Control::Preset, 3));
            assert_eq!(committed, custom);
            assert_eq!(paint_values(shown, committed), original_rails);

            // A live temperature preview may move the real painter's thumb,
            // but closing the visit must neither save the drag nor undo Custom.
            let mut gate = InputGate::default();
            assert!(!gate.begin(shown, idle()));
            gate.finish(shown);
            let press = PointerInput { down: true, pressed: true, released: false,
                position: Some(shown.targets[Control::Temperature.index()].right_center()) };
            let pressed = shot(2, w);
            let ready = gate.begin(pressed, press);
            assert!(ready);
            assert!(gate.pointer(pressed, ready, press, Some(Control::Temperature)).is_none());
            let preview = preview_settings(committed, gate.preview(pressed, press));
            assert_eq!((preview.vibrancy, preview.temperature_k), (1.45, 9300));
            let preview_rails = paint_values(shown, preview);
            assert_eq!(preview_rails[0], original_rails[0]);
            assert_ne!(preview_rails[1], original_rails[1]);
            edit(&mut committed, Intent::Back);
            let mut reopened = InputGate::default();
            let release = PointerInput { down: false, pressed: false, released: true, ..press };
            let ready = reopened.begin(shot(3, w), release);
            assert!(reopened.pointer(shot(3, w), ready, release, None).is_none());
            assert_eq!(paint_values(shown, committed), original_rails);

            hdr = hdr.next(HdrAction::Preset(1)).unwrap();
            assert_eq!(hdr.steps, HDR_SOFT, "a preset replaces the entire calibration vector");
            let soft = bands(hdr);
            assert_ne!(soft, standard_bands);
            assert_eq!(expected_soft.get_or_insert_with(|| soft.clone()), &soft);
            hdr = hdr.next(HdrAction::Parameter(2, 0)).unwrap();
            assert_ne!(bands(hdr), soft);
            if cycle % 2 == 0 {
                hdr = hdr.next(HdrAction::Reset).unwrap();
            } else {
                hdr = hdr.next(HdrAction::Toggle).unwrap().next(HdrAction::Toggle).unwrap();
            }
            assert_eq!(bands(hdr), standard_bands);
            assert_eq!(committed, custom, "HDR preview and reset must not touch SDR");
        }
        edit(&mut committed, Intent::Reset);
        assert_eq!(committed, color_pass::DisplayColorSettings::default());
        assert_ne!(paint_values(shown, committed), original_rails);
    }

    #[test]
    fn w52_color_editor_long_captions_pair_or_stack_without_inverted_tracks() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let labels = [("Очень длинная подпись яркости и насыщенности", "1.25×".into()),
            ("Настройка цветовой температуры дисплея", "9300K".into()),
            ("Ajustar una configuración de gama de colores muy larga", "‹ sRGB ›".into()),
            ("Réinitialiser les couleurs de cet écran aux valeurs par défaut", String::new()),
            ("Back", String::new())];
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for unit in [1.0, 1.15, 1.42, 1.5] {
                for width in [320.0, 620.0, 1040.0, 1920.0] {
                    let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 900.0));
                    let laid = layout(ui.painter(), area, unit, &w::font(25.0*unit), &labels,
                        Some("Le réglage des couleurs est suspendu; la sortie réelle n'est pas confirmée."), true);
                    for i in 0..5 {
                        assert!(laid.cards[i].is_positive() && laid.cards[i].contains_rect(laid.targets[i]));
                        assert!(laid.targets[i].is_positive() && laid.cards[i].contains_rect(laid.labels[i]));
                        assert!(laid.cards[i].left() >= area.left() && laid.cards[i].right() <= area.right());
                        if i < 3 {
                            assert!(laid.values[i].is_positive() && laid.cards[i].contains_rect(laid.values[i]));
                            assert!(!laid.labels[i].intersect(laid.values[i]).is_positive());
                            if i < 2 {
                                assert!(laid.targets[i].top() >= laid.labels[i].bottom());
                                assert!(laid.targets[i].top() >= laid.values[i].bottom());
                            }
                        } else {
                            assert!(!laid.values[i].is_positive());
                        }
                        for j in (i+1)..5 { assert!(!laid.cards[i].intersect(laid.cards[j]).is_positive()); }
                    }
                    assert!(laid.reason.is_positive() && laid.cards[0].top() >= laid.reason.bottom());
                    assert!(laid.total >= laid.cards[4].bottom() - area.top());
                    if width >= 1040.0 { assert_eq!(laid.cards[0].top(), laid.cards[1].top()); }
                    if width == 320.0 {
                        assert!(laid.cards[1].top() > laid.cards[0].bottom());
                        assert!(laid.values[1].top() > laid.labels[1].bottom());
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w53_color_editor_wide_drag_glyphs_stay_above_the_same_clickable_rails() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            // The store accepts exact values between notches. The on-drag
            // endpoint has substantially wider digits in the bundled face.
            let titles = [t!("Color vibrancy"), t!("Color temperature"), t!("Color Gamut Preset"),
                t!("Reset Display Colors to Default"), t!("Back")];
            let captions = ["1.11×", "6500K", "‹ Custom ›", "", ""];
            let captions = std::array::from_fn(|i| (titles[i], captions[i].to_owned()));
            for (unit, text_scale) in [(1.0, 1.0), (1.0, 1.5), (1.42, 1.5)] {
                let font = w::font(18.0 * unit * text_scale);
                for width in [260.0, 320.0, 620.0, 1040.0] {
                    let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 240.0));
                    let laid = layout(ui.painter(), area, unit, &font, &captions, None, true);
                    let ready = laid.targets;
                    for control in [Control::Vibrance, Control::Temperature] {
                        let i = control.index();
                        let slot = laid.values[i];
                        let (left, right, _) = rail_segment(ready[i], unit);
                        assert!(left.x < right.x && ready[i].contains(left) && ready[i].contains(right));
                        for value in preview_captions(control) {
                            let galley = ui.painter().layout(value.clone(), font.clone(), Color32::WHITE, slot.width());
                            let ink = Rect::from_min_size(slot.min, galley.size());
                            assert!(slot.expand(0.01).contains_rect(ink),
                                "narrow caption cannot wrap past the reserved height: {value}");
                            assert!(ink.bottom() <= ready[i].top());
                            assert_eq!(galley.text(), value);
                            ui.painter().galley(slot.min, galley, Color32::WHITE);
                        }
                        // Reveal this card with the same translation that the
                        // editor applies after scrolling, without clipping any
                        // part of the registered hit rectangle.
                        let shift = vec2(0.0, area.top() - laid.cards[i].top());
                        let targets = ready.map(|r| r.translate(shift));
                        let visible = laid.cards.map(|r| area.contains_rect(r.translate(shift)));
                        if unit == 1.0 && text_scale == 1.5 {
                            assert!(visible[i], "150% reference-scale narrow lane must be clickable");
                        }
                        let geometry = Geometry { area, pixels_per_point: 1.0, unit, text_scale,
                            cards: laid.cards, targets: ready };
                        let witness = sample_witness();
                        let shown = |frame| Presentation { frame, geometry, witness,
                            targets, visible, focus: Some(control), active: true };
                        let (a, b, _) = rail_segment(targets[i], unit);
                        let down = PointerInput { down: true, pressed: true, released: false,
                            position: Some(a.lerp(b, 0.5)) };
                        let up = PointerInput { down: false, pressed: false, released: true, position: Some(b) };
                        for stale in [false, true] {
                            let mut gate = InputGate::default();
                            assert!(!gate.begin(shown(1), idle()));
                            gate.finish(shown(1));
                            assert!(gate.begin(shown(2), down));
                            assert_eq!(gate.pointer(shown(2), true, down, Some(control)), None);
                            gate.finish(shown(2));
                            let next = if stale {
                                Presentation { geometry: Geometry { text_scale: text_scale + 0.01,
                                    ..geometry }, ..shown(3) }
                            } else { shown(3) };
                            let ok = gate.begin(next, up);
                            assert_eq!(gate.pointer(next, ok, up, None),
                                if stale || !visible[i] { None } else { Some((control, 1.0)) });
                        }
                    }
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w52_color_editor_short_view_reflow_reveals_same_back_without_eating_manual_scroll() {
        use crate::bigpicture::focus::Scroller;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let captions = [("Развернутое описание насыщенности цветов дисплея", "1.25×".into()),
            ("Настройка цветовой температуры дисплея", "9300K".into()),
            ("Réglage de la gamme des couleurs de l’écran", "‹ sRGB ›".into()),
            ("Restaurar los colores predeterminados de la pantalla", String::new()),
            ("Volver", String::new())];
        let readout = "HDR signal: unknown\nLa sortie réelle n'est pas confirmée. L'ajustement des couleurs de cet écran est suspendu.";
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let geo = |area: Rect, ppp, unit, text_scale: f32| {
                let font = w::font(18.0 * unit * text_scale);
                let laid = layout(ui.painter(), area, unit, &font, &captions, Some(readout), true);
                (Geometry { area, pixels_per_point: ppp, unit, text_scale,
                    cards: laid.cards, targets: laid.targets }, laid)
            };
            let old_area = Rect::from_min_size(pos2(25.0, 16.0), vec2(1040.0, 640.0));
            let (old, old_layout) = geo(old_area, 1.0, 1.0, 1.0);
            let old_back = old.cards[Control::Back.index()];
            let mut old_sc = Scroller::default();
            old_sc.reveal(old_back.top() - old_area.top(), old_back.bottom() - old_area.top(), old_area.height(), 12.0);
            old_sc.clamp(old_layout.total, old_area.height());
            for (ppp, unit) in [(1.42, 1.0), (1.0, 1.42), (1.0, 1.5)] {
                for text_scale in [1.0, 1.25, 1.5] {
                    for width in [320.0, 620.0, 1040.0] {
                        let area = Rect::from_min_size(pos2(25.0, 16.0), vec2(width, 240.0));
                        let (new, laid) = geo(area, ppp, unit, text_scale);
                        assert!(!laid.reason.intersect(laid.cards[0]).is_positive());
                        assert_eq!(new.reflow_anchor(Some(old), Some(Control::Back), true), None);
                        assert_eq!(new.reflow_anchor(Some(new), Some(Control::Back), false), None);
                        assert_eq!(new.reflow_anchor(Some(old), None, false), None);
                        for control in [Control::Temperature, Control::Preset, Control::Back] {
                            let card = new.reflow_anchor(Some(old), Some(control), false).unwrap();
                            assert_eq!(card, new.cards[control.index()]);
                            let mut sc = Scroller::default();
                            sc.pos = old_sc.target;
                            sc.target = old_sc.target;
                            sc.reveal(card.top() - area.top(), card.bottom() - area.top(), area.height(), 12.0 * unit);
                            sc.clamp(laid.total, area.height());
                            let shown = card.translate(vec2(0.0, -sc.target));
                            if control == Control::Back || card.height() <= area.height() {
                                assert!(area.expand(0.01).contains_rect(shown));
                            } else {
                                // A maximally wrapped tall card is readable by scrolling;
                                // it is not converted into an actionable clipped card.
                                assert!(!area.contains_rect(shown));
                                assert!((shown.top() - area.top()).abs() < 0.01);
                            }
                        }
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w53_color_editor_focus_recovery_respects_open_unfocus_hdr_lock_and_reopen() {
        let overview_entry = Id::unique(("bp-set-row", DISPLAY, DISPLAY_COLOR_DISCLOSURE));
        assert_eq!(recovery_focus(None, true), Control::Vibrance);
        assert_eq!(recovery_focus(Some(overview_entry), true), Control::Vibrance);
        for control in Control::ALL {
            assert_eq!(recovery_focus(Some(control.id()), true), control);
            assert_eq!(recovery_focus(Some(control.id()), false), Control::Back);
        }
        assert_eq!(recovery_focus(None, false), Control::Back);
        assert_eq!(recovery_focus(Some(overview_entry), false), Control::Back);
    }

    #[test]
    fn w53_color_editor_unfocus_and_scale_change_require_fresh_neutral_frame() {
        let editable = sample_witness();
        let target = screen_targets()[Control::Temperature.index()].center();
        let press = PointerInput { down: true, pressed: true, released: false, position: Some(target) };
        let hold = PointerInput { pressed: false, ..press };
        let release = PointerInput { down: false, pressed: false, released: true, ..press };
        let base = shot(3, editable);
        for disrupted in [
            Presentation { active: false, ..base },
            Presentation { geometry: Geometry { unit: 1.42, ..base.geometry }, ..base },
            Presentation { geometry: Geometry { text_scale: 1.25, ..base.geometry }, ..base },
        ] {
            let mut gate = InputGate::default();
            assert!(!gate.begin(shot(1, editable), idle()));
            gate.finish(shot(1, editable));
            assert!(gate.begin(shot(2, editable), press));
            assert_eq!(gate.pointer(shot(2, editable), true, press, Some(Control::Temperature)), None);
            gate.finish(shot(2, editable));
            assert!(!gate.begin(disrupted, hold));
            gate.finish(disrupted);
            // Returning to the original presentation while still holding cannot commit.
            assert!(!gate.begin(shot(4, editable), hold));
            gate.finish(shot(4, editable));
            assert!(!gate.begin(shot(5, editable), release));
            assert_eq!(gate.pointer(shot(5, editable), false, release, None), None);
            gate.finish(shot(5, editable));
            // A neutral frame re-arms the gate for a fresh press+release.
            let _ = gate.begin(shot(6, editable), idle());
            gate.finish(shot(6, editable));
            assert!(gate.begin(shot(7, editable), press));
            assert_eq!(gate.pointer(shot(7, editable), true, press, Some(Control::Temperature)), None);
            gate.finish(shot(7, editable));
            assert!(gate.begin(shot(8, editable), release));
            assert_eq!(gate.pointer(shot(8, editable), true, release, None), Some((Control::Temperature, 0.5)));
        }
    }

    #[test]
    fn w53_color_editor_rail_drag_previews_live_clamps_overshoot_and_discards_on_cancel_or_hdr() {
        use std::cell::Cell;
        COLOR_PREFERENCE_RECEIPT.set(None);
        COLOR_READ_RETRY_AT.set(None);
        let mut settings = SettingsState::default();
        let appearance = accessibility::AccessibilityConfig {
            colorblind_mode: accessibility::ColorblindFilterMode::Tritanopia,
            colorblind_strength: 0.65,
            ..Default::default()
        };
        for unit in [1.0, 1.5] {
            for control in [Control::Vibrance, Control::Temperature] {
                COLOR_PREFERENCE_RECEIPT.set(None);
                settings.color_engine.settings = color_pass::DisplayColorSettings::default();
                let mut witness = sample_witness();
                witness.prefs = settings.color_edit_witness();
                let original = witness.prefs.settings;
                let engine = settings.color_engine;
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 600.0));
                let chart = Rect::from_min_size(pos2(200.0, 300.0), vec2(360.0, 150.0));
                let i = control.index();
                let mut base = shot(1, witness);
                base.geometry.unit = unit;
                base.targets = screen_targets().map(|r| Rect::from_min_size(
                    pos2(r.left() * unit, r.top() * unit), r.size() * unit));
                base.geometry.targets = base.targets;
                base.geometry.cards = base.targets.map(|target| target.expand2(vec2(0.0, 12.0 * unit)));
                let target = base.targets[i];
                let (left, right, _) = rail_segment(target, unit);
                let down = PointerInput { down: true, pressed: true, released: false,
                    position: Some(target.center()) };
                let held = |p| PointerInput { pressed: false, position: Some(p), ..down };
                let release = PointerInput { down: false, released: true, ..held(right + vec2(40.0, 0.0)) };

                let mut frame = |gate: &mut InputGate, shown: Presentation, pointer, hit| {
                    let mut release = None;
                    let committed = shown.witness.prefs.settings;
                    let mut visual = committed;
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let ready = gate.begin(shown, pointer);
                        release = gate.pointer(shown, ready, pointer, hit);
                        visual = preview_settings(committed, gate.preview(shown, pointer));
                        gate.finish(shown);
                        paint_chart(ui, chart, &chart_params(engine, visual, &appearance), shown.witness.editable, &w::font(12.0 * unit));
                        paint_rail(ui.painter(), control, target, unit, Some(visual), shown.witness.editable);
                    });
                    textures.finish(&mut output);
                    let thumb = output.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Circle(circle) => Some(circle.center),
                        _ => None,
                    }).expect("real painted rail thumb");
                    let swatches = output.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Rect(rect)
                            if chart.contains_rect(rect.rect) && rect.rect != chart
                                && rect.fill != Color32::TRANSPARENT => Some(rect.fill),
                        _ => None,
                    }).collect::<Vec<_>>();
                    (release, visual, thumb, swatches)
                };
                let show = |frame| Presentation { frame, ..base };
                let mut gate = InputGate::default();
                frame(&mut gate, show(1), idle(), None);
                assert!(frame(&mut gate, show(2), down, Some(control)).0.is_none());
                let a = frame(&mut gate, show(3),
                    held(pos2(left.x - 40.0, target.top() - 1.0)), None);
                let b = frame(&mut gate, show(4), held(right + vec2(40.0, 0.0)), None);
                assert!(a.0.is_none() && b.0.is_none());
                assert_eq!((a.2, b.2), (left, right));
                assert_ne!(caption(control, a.1.for_controls()).1, caption(control, b.1.for_controls()).1);
                assert!(!a.3.is_empty() && !b.3.is_empty());
                assert_ne!(a.3, b.3, "live swatches respond to the rail");
                let filtered = chart_params(engine, b.1, &appearance);
                assert_eq!(filtered.colorblind_mode, appearance.colorblind_mode);
                assert_eq!(filtered.colorblind_strength, appearance.colorblind_strength);
                assert!(!filtered.night_mode_enabled);
                assert_ne!(color_pass::compute_ctm_3x3(&filtered), color_pass::compute_ctm_3x3(
                    &chart_params(engine, b.1, &accessibility::AccessibilityConfig::default())));
                assert_eq!(settings.color_edit_witness(), witness.prefs, "preview has no write");

                let (picked, ratio) = frame(&mut gate, show(5), release, None).0.unwrap();
                assert_eq!((picked, ratio), (control, 1.0));
                assert!(gate.preview(show(5), release).is_none());
                let writes = Cell::new(0);
                assert!(commit_confirmed_color(&mut settings, &ctx, witness.prefs,
                    |colors| edit(colors, rail_pick(picked, ratio, original)),
                    |_, desired| { writes.set(writes.get() + 1); Ok(*desired) }).unwrap());
                assert_eq!(writes.get(), 1);
                assert_eq!(settings.color_edit_witness().settings, b.1);
                assert!(frame(&mut gate, show(6), release, None).0.is_none());

                for (broken, move_at) in [
                    (show(3), held(pos2(target.center().x, base.geometry.cards[i].bottom() + 1.0))),
                    (Presentation { witness: Witness { wake: 8, ..witness }, ..show(3) }, held(right)),
                    (Presentation { witness: Witness { feedback: RuntimeOutputFeedback {
                        hdr: Some(true), ..witness.feedback }, editable: false, ..witness }, ..show(3) }, held(right)),
                    (Presentation { active: false, ..show(3) }, held(right)),
                    (Presentation { geometry: Geometry { unit: unit + 0.1, ..base.geometry }, ..show(3) }, held(right)),
                ] {
                    let mut gate = InputGate::default();
                    frame(&mut gate, show(1), idle(), None);
                    frame(&mut gate, show(2), down, Some(control));
                    let canceled = frame(&mut gate, broken, move_at, None);
                    assert!(canceled.0.is_none() && gate.contact.is_none());
                    assert_eq!(canceled.1, original);
                    assert!(frame(&mut gate, show(4), release, None).0.is_none());
                    assert_eq!(writes.get(), 1, "cancel cannot reach the CAS writer");
                }

                // Back/reopen uses the same real editor retirement and a
                // fresh gate, not a transactional rollback of a saved value.
                let mut bp = BigPicture::default();
                let visit = Visit { owner: Default::default(), launch: 3, connection: None,
                    epochs: (1, 2), page: 4, page_since: 5, viewport: egui::ViewportId::ROOT };
                gate = InputGate::default();
                frame(&mut gate, show(1), idle(), None);
                frame(&mut gate, show(2), down, Some(control));
                assert!(gate.contact.is_some());
                let id = editor_id(&ctx);
                bp.settings.display_color_editor_lease = Some(std::sync::Arc::new(()));
                let lease = std::sync::Arc::downgrade(bp.settings.display_color_editor_lease.as_ref().unwrap());
                let editor = Editor { visit, gate, layout_geometry: None, session: SdrSession::new(visit, lease),
                    verified: true, read_after: std::time::Instant::now(), model_basis: None };
                ctx.data_mut(|d| d.insert_temp(id, editor));
                close(&mut bp, &ctx);
                assert!(ctx.data(|d| d.get_temp::<Editor>(id)).is_none());
                let mut reopened = InputGate::default();
                assert!(frame(&mut reopened, show(3), release, None).0.is_none());
                assert_eq!(writes.get(), 1);

                // The painted thumb is already on the nearest notch. Pressing
                // there still previews its exact value; only release can save.
                COLOR_PREFERENCE_RECEIPT.set(None);
                let mut between = color_pass::DisplayColorSettings::default();
                between.set_vibrancy(1.42);
                between.set_temperature_k(4300);
                settings.color_engine.settings = between;
                let prefs = settings.color_edit_witness();
                let granular = Witness { prefs, ..witness };
                let show_nearest = |frame| Presentation { frame, witness: granular, ..base };
                let (idx, count) = index(control, prefs.settings);
                let nearest = left.lerp(right, idx as f32 / (count - 1) as f32);
                let press = PointerInput { position: Some(nearest), ..down };
                let release = PointerInput { down: false, released: true, ..held(nearest) };
                let mut nearest_gate = InputGate::default();
                let initial = frame(&mut nearest_gate, show_nearest(1), idle(), None);
                let preview = frame(&mut nearest_gate, show_nearest(2), press, Some(control));
                assert!(preview.0.is_none());
                assert_eq!((initial.2, preview.2), (nearest, nearest));
                let (temp, vib) = match control {
                    Control::Temperature => (4500, 1.42),
                    Control::Vibrance => (4300, 1.40),
                    _ => unreachable!(),
                };
                assert_eq!((preview.1.temperature_k, preview.1.vibrancy), (temp, vib));
                assert_eq!(settings.color_edit_witness(), prefs);
                let (picked, ratio) = frame(&mut nearest_gate, show_nearest(3), release, None).0.unwrap();
                assert_eq!(picked, control);
                assert!(commit_confirmed_color(&mut settings, &ctx, prefs,
                    |colors| edit(colors, rail_pick(picked, ratio, prefs.settings)),
                    |_, desired| { writes.set(writes.get() + 1); Ok(*desired) }).unwrap());
                assert_eq!(settings.color_edit_witness().settings, preview.1);
                assert!(frame(&mut nearest_gate, show_nearest(4), release, None).0.is_none());
                assert_eq!(writes.get(), 2, "exact-notch release adds one write to the earlier overshoot");
            }
        }
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn w53_hdr_preview_preset_and_reset_consistency_across_reopen() {
        let visit = Visit { owner: Default::default(), launch: 9, connection: None, epochs: (2, 3),
            page: 5, page_since: 6, viewport: egui::ViewportId::ROOT };
        let closed = HdrDraft::initial(visit, 14);
        let opened = closed.next(HdrAction::Toggle).unwrap();
        let soft = opened.next(HdrAction::Preset(1)).unwrap();
        let custom = soft.next(HdrAction::Parameter(0, 12)).unwrap();
        let preset_row = |draft: HdrDraft, enabled: bool| {
            let mut rows = Vec::new();
            hdr_rows(&mut rows, draft, enabled);
            rows.into_iter().find_map(|r| match r {
                Row::Choice { key, value, at_start, at_end, .. } if key == "disp-hdr-preview-preset" => {
                    Some((value, at_start, at_end))
                }
                _ => None,
            }).unwrap()
        };
        assert_eq!(preset_row(opened, true), (t!("Standard").into(), true, false));
        assert_eq!(preset_row(soft, true), (t!("Soft highlights").into(), false, true));
        assert_eq!(preset_row(custom, true), (t!("Custom").into(), false, false));
        assert_eq!(preset_row(custom, false), (t!("Custom").into(), true, true));
        let reset = custom.next(HdrAction::Reset).unwrap();
        assert_eq!(reset.steps, HDR_STD);
        assert_eq!(preset_row(reset, true), (t!("Standard").into(), true, false));
        let reopened = custom.next(HdrAction::Toggle).unwrap().next(HdrAction::Toggle).unwrap();
        assert_eq!(reopened.steps, HDR_STD);
        assert_eq!(preset_row(reopened, true), (t!("Standard").into(), true, false));
    }



    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_m44v_custom_nearest_notch_draw_waits_for_confirmed_receipt() {
        isolated_color_fixture(module_path!(), "w53_m44v_custom_nearest_notch_draw_waits_for_confirmed_receipt", |ctx,app,bp| {
            let key = editor_id(ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                i18n::set_language(lang);
                // Auto supplies the computed unit to this drawer. Inject a
                // synthetic effective unit, not a statement about physical DPI.
                for unit in [1.0, 1.5, 1.42] {
                    for (control, temp, vib) in [(Control::Temperature, 4500, 1.42), (Control::Vibrance, 4300, 1.40)] {
                        let mut disk = DisplayColorPersist::default();
                        disk.color_settings.set_temperature_k(4300);
                        disk.color_settings.set_vibrancy(1.42);
                        let original = disk;
                        let mut jobs = Vec::new();
                        let shown = || ctx.data(|d| d.get_temp::<Editor>(key)).unwrap().gate.prior.unwrap();
                        macro_rules! tick { ($open:expr, $events:expr) => {{
                            let (actions, output) = color_fixture_output(ctx, &mut textures, app, bp, $events, |bp,ui,f| {
                                f.s = unit;
                                if $open { open(bp,f,ui.ctx()); }
                                draw_with_observation(bp,ui,f, |_,_,_,job| match job.work {
                                    SdrWork::Read => assert!(job.reply.set(job.perform(|| Ok(disk),
                                        |_,_| panic!("read cannot write"))).is_ok()),
                                    SdrWork::Save { .. } => jobs.push(job),
                                }, |bp,_,_| (Witness { prefs: bp.settings.color_edit_witness(),
                                    feedback: RuntimeOutputFeedback::default(), wake: current_wake_epoch(),
                                    output_identity: None, editable: true }, None));
                            });
                            assert!(actions.is_empty(), "no native action from the synthetic drawer");
                            output
                        }}; }
                        let _ = tick!(true, vec![]);
                        for _ in 0..5 { let _ = tick!(false, vec![]); }
                        let frame = shown();
                        let i = control.index();
                        assert!(frame.active && frame.witness.editable && frame.visible[i]);
                        let (a,b,_) = rail_segment(frame.targets[i],frame.geometry.unit);
                        let (j,n) = index(control, original.color_settings);
                        let pos = a.lerp(b,j as f32/(n-1) as f32);
                        let edge = |pressed| egui::Event::PointerButton { pos, pressed,
                            button: egui::PointerButton::Primary, modifiers: Default::default() };
                        let check_caption = |output: &egui::FullOutput, value: &str| {
                            let paint = shown();
                            let card = paint.geometry.cards[i].translate(paint.targets[i].min - paint.geometry.targets[i].min);
                            let text: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                                egui::Shape::Text(t) if card.contains(t.pos) => Some(t.galley.text()),
                                _ => None,
                            }).collect();
                            assert_eq!(text, [caption(control,original.color_settings).0, value]);
                        };
                        let old = caption(control, original.color_settings).1;
                        let neutral = tick!(false, vec![egui::Event::PointerMoved(pos)]);
                        check_caption(&neutral, &old);
                        let preview = tick!(false, vec![edge(true)]);
                        let exact = if control == Control::Temperature { "4500K" } else { "1.40×" };
                        check_caption(&preview, exact);
                        assert!(jobs.is_empty());
                        assert_eq!(bp.settings.color_edit_witness().settings,original.color_settings);

                        let _ = tick!(false, vec![edge(false)]);
                        assert_eq!(jobs.len(), 1);
                        let pending = jobs.pop().unwrap();
                        let SdrWork::Save { expected, desired, .. } = pending.work else { panic!("expected a save"); };
                        assert_eq!(expected, original);
                        assert_eq!((desired.color_settings.temperature_k,desired.color_settings.vibrancy), (temp,vib));
                        assert_eq!(desired.color_settings.preset,color_pass::ColorPreset::Custom);
                        let waiting = tick!(false, vec![]);
                        check_caption(&waiting, &format!("{}: {}",t!("Last confirmed"),old));
                        assert_eq!(bp.settings.color_edit_witness().settings,original.color_settings);
                        let _ = tick!(false, vec![edge(true)]);
                        let _ = tick!(false, vec![edge(false)]);
                        assert!(jobs.is_empty(),"pending must not resubmit after another click");
                        let result = pending.perform(|| panic!("successful CAS cannot reread"), |expected,desired| {
                            assert!(pending.editor_current(ctx,key));
                            assert_eq!(disk,*expected);
                            disk = *desired;
                            Ok(disk)
                        });
                        assert!(pending.reply.set(result).is_ok());
                        let confirmed = tick!(false, vec![]);
                        check_caption(&confirmed, exact);
                        assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings);
                        assert!(jobs.is_empty());
                        assert!(consume_active_settings_back(bp));
                        assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings);
                    }
                }
            }
        });
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_sdr_color_chart_keeps_confirmed_model_during_pending_save() {
        isolated_color_fixture(module_path!(), "w53_sdr_color_chart_keeps_confirmed_model_during_pending_save", |ctx,app,bp| {
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut jobs: Vec<SdrJob> = vec![];
            let key = editor_id(ctx);
            let sample = |output: egui::FullOutput| {
                let chart = output.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.fill == Color32::from_gray(38) => Some(r.rect),
                    _ => None,
                }).expect("actual chart background");
                let rects = output.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if chart.contains_rect(r.rect) && r.rect != chart
                        && r.fill != Color32::TRANSPARENT => Some((r.rect,r.fill,(*s).clone())),
                    _ => None,
                }).collect::<Vec<_>>();
                let labels = output.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) if chart.contains(t.pos) => {
                        assert!(!t.galley.elided, "chart label is not truncated");
                        assert!(chart.expand(0.5).contains_rect(t.visual_bounding_rect()));
                        assert!(s.clip_rect.expand(0.5).contains_rect(t.visual_bounding_rect()),
                            "chart label is visible without scrolling to the readout");
                        Some(t.galley.text().to_owned())
                    }
                    _ => None,
                }).collect::<Vec<_>>();
                let fills = rects.iter().map(|(_,c,_)| *c).collect::<Vec<_>>();
                let meshes = ctx.tessellate(rects.into_iter().map(|(_,_,s)| s).collect(), output.pixels_per_point);
                let colors = meshes.into_iter().flat_map(|p| match p.primitive {
                    egui::epaint::Primitive::Mesh(m) => m.vertices.into_iter().map(|v| v.color).collect::<Vec<_>>(),
                    _ => vec![],
                }).collect::<Vec<_>>();
                assert!(!colors.is_empty());
                (fills, colors, labels)
            };
            let assert_unconfirmed = |painted: &(Vec<Color32>, Vec<Color32>, Vec<String>)| {
                assert_eq!(painted.2, [t!("Reference mapping"), t!("Not confirmed")]);
                assert_eq!(painted.0.len(), 8, "only the eight reference cells may be painted");
            };
            let mut last = None;
            for (temp,vibrance,scale,lang) in [
                (4000,1.2,100,i18n::Lang::English),
                (9300,0.8,150,i18n::Lang::SimplifiedChinese),
            ] {
                i18n::set_language(lang);
                bp.settings.accessibility_cfg.ui_text_scale_pct = scale;
                let mut disk = DisplayColorPersist::default();
                disk.color_settings.set_temperature_k(temp);
                disk.color_settings.set_vibrancy(vibrance);
                let mut output_state = 0; // known same SDR, confirmed HDR, explicit unknown
                let mut chart_view = None;
                let mut read_fails = false;
                macro_rules! tick { ($open:expr,$events:expr) => {{
                    let read = disk;
                    let (actions, output) = color_fixture_output(ctx,&mut textures,app,bp,$events, |bp,ui,f| {
                        if let Some((width, height, scale)) = chart_view {
                            f.view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
                            f.s = scale;
                            // The observer stays at the top during reflow;
                            // exercise Back auto-reveal in its dedicated fixture.
                            f.stick_scroll = -0.01;
                        }
                        if $open { open(bp,f,ui.ctx()); }
                        draw_with_observation(bp,ui,f, |_,_,_,job| match job.work {
                            SdrWork::Read => assert!(job.reply.set(job.perform(
                                || if read_fails { Err(std::io::ErrorKind::PermissionDenied.into()) } else { Ok(read) },
                                |_,_|panic!("read wrote"))).is_ok()),
                            SdrWork::Save {..} => jobs.push(job),
                        }, |bp,f,ctx| {
                            let (mut w, mut reason) = witness(bp,f,ctx);
                            if output_state != 0 {
                                w.feedback = RuntimeOutputFeedback { managed: true,
                                    hdr: (output_state == 1).then_some(true),
                                    mapping: if output_state==1 { color_pass::OutputColorMapping::StandardPq } else { color_pass::OutputColorMapping::Unconfirmed },
                                    ..Default::default() };
                                reason = current_color_guard_notice(w.feedback,false,false);
                                w.editable = reason.is_none();
                            }
                            (w,reason)
                        });
                    });
                    if $open || read_fails {
                        assert!(output.shapes.iter().all(|s| !matches!(&s.shape, egui::Shape::Circle(_))),
                            "a new visit or failed read must not paint either old rail thumb");
                    }
                    (actions,sample(output))
                }}; }
                let (_,initial) = tick!(true,vec![]);
                assert_unconfirmed(&initial);
                for _ in 0..4 { let _=tick!(false,vec![]); }
                let (_,original)=tick!(false,vec![]);
                assert_eq!(original.2, [t!("Reference mapping"), t!("Adjusted mapping")]);
                assert_eq!(original.0.len(), 22, "8 reference + 8 modeled gray + 6 colored cells");
                assert_ne!(&original.0[..8],&original.0[8..16], "temperature changes actual modeled gray");
                if let Some(previous) = last.take() { assert_ne!(previous,original.0); }
                last = Some(original.0.clone());
                let shown = ctx.data(|d| d.get_temp::<Editor>(key)).unwrap().gate.prior.unwrap();
                assert!(shown.witness.editable && shown.active && shown.visible[0]);
                let (left,right,_) = rail_segment(shown.targets[0],shown.geometry.unit);
                let pos=if shown.witness.prefs.settings.vibrancy_index()==0 {right} else {left};
                let edge=|pressed| egui::Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed,modifiers:Default::default()};
                let _ = tick!(false,vec![egui::Event::PointerMoved(pos)]);
                let _ = tick!(false,vec![edge(true)]);
                let _ = tick!(false,vec![edge(false)]);
                assert_eq!(jobs.len(),1);
                let pending=jobs.pop().unwrap();
                for _ in 0..2 {
                    let (_,painted)=tick!(false,vec![]);
                    assert_eq!(painted, original, "pending keeps confirmed actual RectShape and tessellated colors");
                    assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings.sanitized());
                }
                assert!(!ctx.data(|d|d.get_temp::<Editor>(key)).unwrap().gate.prior.unwrap().witness.editable);
                // Explicit output loss is not the Save input gate. Retire
                // the old model without painting synthetic identity samples,
                // even in a short viewport at automatic/manual-like scales.
                for (state, scale) in [(1, 1.42), (2, 1.50)] {
                    chart_view = Some((420.0, 300.0, scale));
                    output_state=state;
                    let (_,neutral)=tick!(false,vec![]);
                    assert_unconfirmed(&neutral);
                    assert_eq!(neutral.0.as_slice(), &original.0[..8]);
                    assert!(!ctx.data(|d|d.get_temp::<Editor>(key)).unwrap().gate.prior.unwrap().witness.editable);
                }
                assert!(pending.revoked.load(std::sync::atomic::Ordering::Acquire));
                assert!(pending.reply.set(pending.perform(||Ok(disk),|_,_|Err(std::io::ErrorKind::WouldBlock.into()))).is_ok());
                output_state=0;
                chart_view = None;
                for _ in 0..5 { let _=tick!(false,vec![]); }
                // Return the observer to the top after Back reflow.
                let scroll = bp.scroller("rows");
                scroll.pos = 0.0;
                scroll.target = 0.0;
                let (_, recovered) = tick!(false,vec![]);
                assert_eq!(recovered, original, "confirmed output restores the actual comparison");
                assert!(jobs.is_empty(),"no replay on recovery");
                assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings.sanitized());
                close(bp,ctx);

                chart_view = Some((420.0, 300.0, 1.50));
                read_fails = true;
                let _ = tick!(true,vec![]);
                let (actions, failed_read) = tick!(false,vec![]);
                assert_unconfirmed(&failed_read);
                assert_eq!(failed_read.0.as_slice(), &original.0[..8]);
                assert!(actions.is_empty() && jobs.is_empty(), "failed read cannot dispatch a write");
                close(bp,ctx);
            }
        });
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_sdr_reset_reopen_read_failure_has_no_selected_control_values() {
        isolated_color_fixture(module_path!(), "w53_sdr_reset_reopen_read_failure_has_no_selected_control_values", |ctx,app,bp| {
            let key = editor_id(ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let click = |pos, pressed| egui::Event::PointerButton { pos, pressed,
                button: egui::PointerButton::Primary, modifiers: Default::default() };
            // Inspect actual painted text and geometry, not an independent rendering of the expected model.
            let check = |out: &egui::FullOutput, c: Control, expected: &str, known: bool| {
                let shown = ctx.data(|d| d.get_temp::<Editor>(key)).unwrap().gate.prior.unwrap();
                let i = c.index();
                let track = shown.targets[i];
                let card = shown.geometry.cards[i].translate(track.min - shown.geometry.targets[i].min);
                assert!(shown.geometry.area.contains_rect(card), "must inspect a visible card: {c:?}, {card:?}");
                let text: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Text(text) if card.contains(text.pos) => {
                        assert!(card.expand(1.0).contains_rect(text.visual_bounding_rect()), "value escaped its card");
                        Some(text.galley.text())
                    }
                    _ => None,
                }).collect();
                assert_eq!(text, [caption(c, shown.witness.prefs.settings.for_controls()).0, expected]);
                if c.rail() {
                    let (a,b,_) = rail_segment(track,shown.geometry.unit);
                    let strokes: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::LineSegment {points, ..} if points[0] == a => Some(points[1]),
                        _ => None,
                    }).collect();
                    assert!(strokes.contains(&b), "unknown is an empty track, not a missing control");
                    assert_eq!(strokes.len(), if known {2} else {1}, "selected span");
                    let thumbs: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Circle(circle) if track.contains(circle.center) => Some(circle.center),
                        _ => None,
                    }).collect();
                    let (n,m) = index(c, shown.witness.prefs.settings.for_controls());
                    let wanted: Vec<_> = known.then(|| a.lerp(b,n as f32/(m-1) as f32)).into_iter().collect();
                    assert_eq!(thumbs,wanted,"no placeholder thumb or fallback position");
                }
            };
            for (lang,width,scale,text_pct,error) in [
                (i18n::Lang::English, 980.0, 1.0, 100, std::io::ErrorKind::PermissionDenied),
                (i18n::Lang::SimplifiedChinese, 420.0, 1.5, 150, std::io::ErrorKind::InvalidData),
            ] {
                i18n::set_language(lang);
                bp.settings.accessibility_cfg.ui_text_scale_pct = text_pct;
                let temp = tempfile::tempdir().unwrap();
                let path = temp.path().join(DISPLAY_COLOR_FILENAME);
                let mut before = DisplayColorPersist::default();
                before.color_settings.set_vibrancy(1.35);
                before.color_settings.set_temperature_k(4300);
                display_ergonomics::save_json_atomic_private(&path,&serde_json::to_string(&before).unwrap()).unwrap();
                let mut jobs: Vec<SdrJob> = Vec::new();
                macro_rules! paint { ($open:expr, $anchor:expr, $pin:expr, $events:expr) => {{
                    let (actions,out) = color_fixture_output(ctx,&mut textures,app,bp,$events,|bp,ui,f| {
                        f.s = scale; f.view = Rect::from_min_size(pos2(0.0,0.0),vec2(width,840.0));
                        if $open { open(bp,f,ui.ctx()); }
                        let anchor: Option<Control> = $anchor;
                        if let (Some(c),Some(prior)) = (anchor,ctx.data(|d| d.get_temp::<Editor>(key)).and_then(|e| e.gate.prior)) {
                            let y = (prior.geometry.cards[c.index()].center().y - f.view.center().y).max(0.);
                            let scroll = bp.scroller("rows"); scroll.pos = y; scroll.target = y;
                        }
                        // Keep a read-only probe at its observed card if labels reflow.
                        // Never synthesize scrolling for a frame that submits input.
                        if $pin { f.stick_scroll = f32::EPSILON; }
                        draw_with(bp,ui,f,|_,_,_,job| jobs.push(job));
                    });
                    assert!(actions.is_empty(),"fixture must not dispatch a system action");
                    out
                }}; }
                let _ = paint!(true,None,false,vec![]);
                let initial = jobs.pop().unwrap();
                assert!(matches!(initial.work,SdrWork::Read));
                assert!(initial.reply.set(initial.perform(||read_display_color_from_path(&path),|_,_|panic!("read wrote"))).is_ok());
                for _ in 0..5 { let _ = paint!(false,Some(Control::Reset),false,vec![]); }
                let shown = ctx.data(|d|d.get_temp::<Editor>(key)).unwrap().gate.prior.unwrap();
                assert!(shown.active && shown.witness.editable && shown.visible[Control::Reset.index()]);
                let pos = shown.targets[Control::Reset.index()].center();
                let _ = paint!(false,Some(Control::Reset),false,vec![egui::Event::PointerMoved(pos)]);
                let _ = paint!(false,Some(Control::Reset),false,vec![click(pos,true)]);
                let _ = paint!(false,Some(Control::Reset),false,vec![click(pos,false)]);
                assert_eq!(jobs.len(),1);
                let reset = jobs.pop().unwrap();
                let SdrWork::Save { expected,desired,.. } = reset.work else { panic!("expected real Reset"); };
                assert_eq!(expected,before);
                assert_eq!(desired.color_settings,DisplayColorPersist::default().color_settings);
                let reply = reset.perform(||panic!("successful reset does not reread"),|old,new|
                    persist_display_color_at(&path,old,new,||reset.editor_current(ctx,key)));
                assert_eq!(reply.result.as_ref().unwrap(),&desired); // commit crossed, UI receipt still withheld
                for c in [Control::Vibrance,Control::Temperature,Control::Preset] {
                    let out = paint!(false,Some(c),true,vec![]);
                    let v = caption(c,expected.color_settings.for_controls()).1;
                    check(&out,c,&format!("{}: {}",t!("Last confirmed"),v),true);
                }
                assert!(consume_active_settings_back(bp));
                let _ = paint!(true,None,false,vec![]);
                assert!(!reset.editor_current(ctx,key) && jobs.is_empty());
                for c in [Control::Vibrance,Control::Temperature,Control::Preset] {
                    let out = paint!(false,Some(c),true,vec![]);
                    check(&out,c,t!("Not confirmed"),false);
                }
                assert!(reset.reply.set(reply).is_ok());
                let _ = paint!(false,Some(Control::Preset),true,vec![]);
                assert_eq!(jobs.len(),1);
                let read = jobs.pop().unwrap();
                assert!(matches!(read.work,SdrWork::Read));
                assert!(read.reply.set(read.perform(||Err(error.into()),|_,_|panic!("read wrote"))).is_ok());
                let failed = paint!(false,Some(Control::Preset),true,vec![]);
                check(&failed,Control::Preset,t!("Not confirmed"),false);
                assert!(jobs.is_empty(),"no replay or immediate retry on failed read");
                // Keep the failure visible while inspecting both scrolled rails,
                // even when the debug harness takes more than one retry period.
                ctx.data_mut(|d| {
                    let mut e = d.get_temp::<Editor>(key).unwrap();
                    assert!(!e.verified);
                    e.read_after += std::time::Duration::from_secs(3600); d.insert_temp(key,e);
                });
                for c in [Control::Temperature,Control::Vibrance] {
                    let out = paint!(false,Some(c),true,vec![]);
                    check(&out,c,t!("Not confirmed"),false);
                }
                assert_eq!(bp.settings.color_edit_witness().settings,before.color_settings.sanitized(),"old receipt never published");
                // Advance only the existing retry deadline; no test sleeps or product retry bypass.
                ctx.data_mut(|d| {
                    let mut e = d.get_temp::<Editor>(key).unwrap();
                    assert!(!e.verified); e.read_after=std::time::Instant::now(); d.insert_temp(key,e);
                });
                let _ = paint!(false,Some(Control::Vibrance),true,vec![]);
                assert_eq!(jobs.len(),1);
                let retry = jobs.pop().unwrap();
                assert!(matches!(retry.work,SdrWork::Read));
                let read_path = if error == std::io::ErrorKind::InvalidData { temp.path().join("absent.json") } else { path };
                assert!(retry.reply.set(retry.perform(||read_display_color_from_path(&read_path),|_,_|panic!("read wrote"))).is_ok());
                for c in [Control::Vibrance,Control::Temperature,Control::Preset] {
                    let out = paint!(false,Some(c),true,vec![]);
                    check(&out,c,&caption(c,desired.color_settings.for_controls()).1,true);
                }
                assert_eq!(bp.settings.color_edit_witness().settings,desired.color_settings);
                assert!(jobs.is_empty());
                close(bp,ctx);
            }
        });
    }

    #[test]
    fn w53_retired_sdr_barrier_is_value_free_and_scoped_to_current_root_and_visit() {
        use std::{path::Path, sync::{Arc, atomic::Ordering::Release}};
        let (home, other) = (Path::new("profile-a"), Path::new("profile-b"));
        let visit = Arc::new(());
        let watch = PendingSdrReload { root: home.to_owned(), visit: Arc::downgrade(&visit),
            wake: 7, revoked: Default::default(), settled: Default::default() };
        assert_eq!(watch.settled_if_retired(home, 7), None);
        assert_eq!(watch.settled_if_retired(home, 8), Some(false));
        watch.settled.store(true, Release);
        assert_eq!(watch.settled_if_retired(home, 7), None, "original editor still owns its receipt");
        assert_eq!(watch.settled_if_retired(other, 8), None);
        assert_eq!(watch.settled_if_retired(home, 8), Some(true), "new wake can only request its own read");
        drop(visit);
        assert_eq!(watch.settled_if_retired(other, 7), None);
        assert_eq!(watch.settled_if_retired(home, 7), Some(true));
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_retired_sdr_save_refreshes_qam_and_drawer_without_reopening_editor() {
        isolated_color_fixture(module_path!(), "w53_retired_sdr_save_refreshes_qam_and_drawer_without_reopening_editor", |ctx,app,bp| {
            let root = client::store::config_dir_for_read();
            assert_eq!(Some(root.as_path()), client::store::preview_root(), "never use a real profile");
            let path = root.join(DISPLAY_COLOR_FILENAME);
            let key = editor_id(ctx);
            let qam_ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            for path_case in ["saved", "cancel-before-replace", "newer-current", "read-failure"] {
                let mut initial = DisplayColorPersist::default();
                initial.night_mode.enabled = false;
                initial.night_mode.use_schedule = false;
                initial.night_mode.advanced = None;
                display_ergonomics::save_json_atomic_private(&path, &serde_json::to_string(&initial).unwrap()).unwrap();
                publish_display_readback(&mut bp.settings, ctx, initial);
                let a = bp.settings.color_edit_witness();
                let mut jobs = Vec::new();
                macro_rules! paint { ($opening:expr, $ev:expr) => {{
                    let actions = color_fixture_frame(ctx, &mut textures, app, bp, $ev, |bp,ui,f| {
                        if $opening { open(bp,f,ui.ctx()); }
                        // Expose the temperature rail before generating the actual press.
                        if let Some(prior) = ctx.data(|d|d.get_temp::<Editor>(key)).and_then(|e|e.gate.prior) {
                            let y = (prior.geometry.cards[Control::Temperature.index()].center().y - f.view.center().y).max(0.0);
                            let scroll=bp.scroller("rows"); scroll.pos=y; scroll.target=y;
                        }
                        draw_with(bp, ui, f, |_,_,_,job| match job.work {
                            SdrWork::Read => assert!(job.reply.set(job.perform(||read_display_color_from_path(&path),
                                |_,_|panic!("read attempted write"))).is_ok()),
                            SdrWork::Save {..} => jobs.push(job),
                        });
                    });
                    assert!(actions.is_empty(), "no toast or speculative action");
                }}; }
                paint!(true, vec![]);
                for _ in 0..5 { paint!(false, vec![]); }
                let shown=ctx.data(|d|d.get_temp::<Editor>(key)).unwrap().gate.prior.unwrap();
                let i=Control::Temperature.index();
                assert!(shown.active && shown.witness.editable && shown.visible[i]);
                let (pos,_,_) = rail_segment(shown.targets[i], shown.geometry.unit);
                let edge = |pressed| egui::Event::PointerButton {pos, button:egui::PointerButton::Primary,
                    pressed, modifiers:Default::default()};
                paint!(false, vec![egui::Event::PointerMoved(pos)]);
                paint!(false, vec![edge(true)]);
                paint!(false, vec![edge(false)]);
                assert_eq!(jobs.len(),1,"one release, one save");
                let job=jobs.pop().unwrap();
                let SdrWork::Save {expected,desired,..} = job.work else {panic!("save")};
                assert_eq!(expected, initial);
                assert_ne!(desired.color_settings.temperature_k, initial.color_settings.temperature_k);
                let mut disk = initial;
                let mut writes = 0usize;
                let reply = if path_case == "cancel-before-replace" {
                    assert!(consume_active_settings_back(bp));
                    let reply=job.perform(||Err(std::io::ErrorKind::WouldBlock.into()),
                        |old,new| persist_display_color_at(&path,old,new,||job.editor_current(ctx,key)));
                    assert!(reply.result.is_err());
                    reply
                } else {
                    let reply=job.perform(||panic!("successful save needs no recovery"), |old,new| {
                        writes+=1;
                        persist_display_color_at(&path,old,new,||job.editor_current(ctx,key))
                    });
                    disk=*reply.result.as_ref().unwrap(); // rename complete; result delivery still held
                    assert!(consume_active_settings_back(bp));
                    reply
                };
                assert!(!job.editor_current(ctx,key));
                assert!(bp.settings.display_color_readout_parent.is_none());
                let mut drawer=SettingsState::default();
                drawer.accessibility_loaded=true;
                assert_eq!(drawer.qam_color_preference(&qam_ctx).0,Some(a),
                    "the pending barrier itself cannot transfer the writer's value");
                if path_case=="newer-current" {
                    let mut c=disk; c.color_settings.set_temperature_k(8000);
                    disk=persist_display_color_at(&path,&disk,&c,||true).unwrap();
                    publish_display_readback(&mut drawer,&qam_ctx,disk);
                }
                assert!(job.reply.set(reply).is_ok()); // never pump the retired editor again
                if path_case=="read-failure" {
                    // Inject a future clock so real QAM paints stay inside the retry
                    // interval regardless of how slowly the fixture is scheduled.
                    let now=Instant::now()+std::time::Duration::from_secs(60);
                    ensure_display_color_loaded_at(&mut drawer,&qam_ctx,now,||Err(std::io::ErrorKind::PermissionDenied.into()));
                    assert!(current_color_receipt().is_none());
                    assert!(drawer.qam_color_preference(&qam_ctx).0.is_none(), "no last-confirmed A as a new read");
                    ensure_display_color_loaded_at(&mut drawer,&qam_ctx,now,||panic!("busy read before retry"));
                    ensure_display_color_loaded_at(&mut drawer,&qam_ctx,now+COLOR_READ_RETRY,||read_display_color_from_path(&path));
                }
                let seen=drawer.qam_color_preference(&qam_ctx).0.expect("independent current QAM read");
                assert_eq!(seen.settings, disk.color_settings.sanitized());
                assert_eq!(seen.night_mode, disk.night_mode);
                assert_ne!(seen.revision(),a.revision(), "old release is invalid, including A -> A");
                assert_eq!(seen.settings.preset.label_en(), if path_case=="cancel-before-replace" {
                    color_pass::ColorPreset::Native.label_en()
                } else {color_pass::ColorPreset::Custom.label_en()});
                assert!(commit_confirmed_display(&mut drawer,&qam_ctx,a,|_,_|panic!("stale edit"),|_,_|panic!("stale write")).is_err());
                let actual=drawer.confirmed_color_pass_plan(&qam_ctx,false); // native drawer's common plan entry
                let params=color_pass::DisplayColorEngine {settings:disk.color_settings,..Default::default()}.to_pass_params(false,0.0);
                assert_eq!(actual,color_pass::evaluate_color_pipeline_for_scanout(&params,false,
                    color_pass::live_compositor_supports_ctm(),false));
                assert_eq!(read_display_color_from_path(&path).unwrap(),disk, "no rollback or retry write");
                assert_eq!(writes,if path_case=="cancel-before-replace"{0}else{1});
                assert!(PENDING_SDR_RELOADS.with(|w|w.borrow().is_empty()));
            }
        });
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_sdr_color_actual_back_retires_unstarted_worker_and_pending_contact() {
        isolated_color_fixture(module_path!(), "w53_sdr_color_actual_back_retires_unstarted_worker_and_pending_contact", |ctx,app,bp| {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join(DISPLAY_COLOR_FILENAME);
            let mut disk = DisplayColorPersist::default();
            display_ergonomics::save_json_atomic_private(&path,&serde_json::to_string(&disk).unwrap()).unwrap();
            let mut textures = crate::test_textures::FrameTextures::default();
            let key = editor_id(ctx);
            let mut jobs: Vec<SdrJob> = vec![];
            let mut reads=0;
            macro_rules! tick { ($open:expr,$events:expr) => {{
                let read = disk;
                color_fixture_frame(ctx,&mut textures,app,bp,$events, |bp,ui,f| {
                    if $open { open(bp,f,ui.ctx()); }
                    draw_with(bp,ui,f, |_,_,_,job| match job.work {
                        SdrWork::Read=> { reads+=1; assert!(job.reply.set(job.perform(||Ok(read),|_,_|panic!("read wrote"))).is_ok()); },
                        SdrWork::Save{..}=>jobs.push(job),
                    });
                })
            }}; }
            macro_rules! ready {()=>{ for _ in 0..4 { let _=tick!(false,vec![]); } }}
            let click=|pos,pressed| egui::Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed,modifiers:Default::default()};
            macro_rules! press {()=>{{
                ready!();
                let shown=ctx.data(|d|d.get_temp::<Editor>(key)).unwrap().gate.prior.unwrap();
                assert!(shown.active && shown.witness.editable && shown.visible[0]);
                let (left,right,_)=rail_segment(shown.targets[0],shown.geometry.unit);
                let pos=if shown.witness.prefs.settings.vibrancy_index()==0 {right}else{left};
                let _=tick!(false,vec![egui::Event::PointerMoved(pos)]);
                let _=tick!(false,vec![click(pos,true)]);
                pos
            }}}
            let _=tick!(true,vec![]);
            for route in 0..3 {
                let pos=press!();
                let _=tick!(false,vec![click(pos,false)]);
                assert_eq!(jobs.len(),1);
                let job=jobs.pop().unwrap();
                assert!(job.editor_current(ctx,key));
                let SdrWork::Save{expected,desired,..}=job.work else{panic!("save")};
                let old_bytes=std::fs::read(&path).unwrap();
                // A committed disk change is not undoable navigation. In the
                // third scenario it crosses the real CAS before B.
                let committed=if route==2 {
                    Some(persist_display_color_at(&path,&expected,&desired,||job.editor_current(ctx,key)).unwrap())
                } else {None};
                if route==1 {
                    bp.settings.reset_themes_navigation(); // actual rail/reset hook
                } else {
                    assert!(consume_active_settings_back(bp)); // actual B/Esc priority route
                }
                assert!(bp.settings.display_color_readout_parent.is_none());
                assert!(!job.editor_current(ctx,key), "context temp may remain, but lease is retired");
                let reply=if let Some(saved)=committed {
                    disk=saved;
                    job.perform(||panic!("success has no recovery read"),|_,_|Ok(saved))
                } else {
                    let reply=job.perform(||Err(std::io::ErrorKind::WouldBlock.into()),|expected,desired|
                        persist_display_color_at(&path,expected,desired,||job.editor_current(ctx,key)));
                    assert!(reply.result.is_err());
                    assert_eq!(std::fs::read(&path).unwrap(),old_bytes);
                    reply
                };
                let before=bp.settings.color_edit_witness();
                assert!(job.reply.set(reply).is_ok());
                let n=reads;
                let _=tick!(true,vec![]);
                assert_eq!(bp.settings.color_edit_witness(),before,"old completion does not publish on reopen");
                ready!();
                assert!(reads>n && jobs.is_empty());
                assert_eq!(read_display_color_from_path(&path).unwrap(),disk);
                assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings.sanitized());
            }
            // Pending contact, with no committed save: the real Back route
            // retires the visit before the release can reach a reopened view.
            let pos=press!();
            let old=ctx.data(|d|d.get_temp::<Editor>(key)).unwrap();
            assert!(old.gate.contact.is_some());
            assert!(consume_active_settings_back(bp));
            assert!(!old.session.active());
            let _=tick!(true,vec![click(pos,false)]);
            ready!();
            assert!(jobs.is_empty());
            assert_eq!(read_display_color_from_path(&path).unwrap(),disk);
        });
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn sdr_color_editor_pending_save_does_not_block_frames_or_replay_stale_result() {
        isolated_color_fixture(module_path!(), "sdr_color_editor_pending_save_does_not_block_frames_or_replay_stale_result", |ctx,app,bp| {
            use std::sync::mpsc;
            use std::time::Duration;
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut jobs: Vec<SdrJob> = Vec::new();
            let mut disk = DisplayColorPersist::default();
            let temp=tempfile::tempdir().unwrap();
            let path=temp.path().join(DISPLAY_COLOR_FILENAME);
            let editor_key = editor_id(ctx);
            let mut admitted = 0;
            macro_rules! tick { ($opening:expr,$events:expr) => {{
                let read = disk;
                color_fixture_frame(ctx,&mut textures,app,bp,$events, |bp,ui,f| {
                    if $opening { open(bp,f,ui.ctx()); }
                    draw_with(bp,ui,f, |_,_,_,job| match job.work {
                        SdrWork::Read => {
                            let reply=job.perform(|| Ok(read), |_,_| panic!("read-only recovery wrote"));
                            assert!(job.reply.set(reply).is_ok());
                        }
                        SdrWork::Save{..} => { admitted+=1; jobs.push(job); }
                    });
                })
            }}; }
            macro_rules! ready { () => {{ for _ in 0..4 { assert!(tick!(false,vec![]).is_empty()); } }}; }
            macro_rules! release_rail { () => {{
                ready!();
                let shown=ctx.data(|d| d.get_temp::<Editor>(editor_key)).unwrap().gate.prior.unwrap();
                assert!(shown.active && shown.witness.editable && shown.visible[0]);
                let target=shown.targets[Control::Vibrance.index()];
                let (left,right,_)=rail_segment(target,shown.geometry.unit);
                let pos=if shown.witness.prefs.settings.for_controls().vibrancy_index()==0 {right} else {left};
                let event=|pressed| egui::Event::PointerButton { pos, button:egui::PointerButton::Primary, pressed, modifiers:Default::default() };
                assert!(tick!(false,vec![egui::Event::PointerMoved(pos)]).is_empty());
                assert!(tick!(false,vec![event(true)]).is_empty());
                assert!(tick!(false,vec![event(false)]).is_empty());
                assert_eq!(jobs.len(),1,"only the original release issues a save");
                jobs.pop().unwrap()
            }}; }
            let toast_count=|actions:&[Action]| actions.iter().filter(|a| matches!(a,Action::Toast(_))).count();
            assert!(tick!(true,vec![]).is_empty());
            let first = release_rail!();
            assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings);
            let first_owner=first.owner.clone();
            // The fake writer is stalled *inside* the persistence call. Several
            // actual UI frames, Back and a new editor complete before it is released.
            std::thread::scope(|scope| {
                let (entered,wait)=mpsc::sync_channel(1); let (release,latch)=mpsc::sync_channel(1);
                let handle=scope.spawn(move || {
                    let result=first.perform(|| panic!("successful write has no recovery read"), |_,desired| {
                        entered.send(()).unwrap(); latch.recv_timeout(Duration::from_secs(20)).unwrap(); Ok(*desired)
                    });
                    assert!(first.reply.set(result).is_ok());
                });
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                for _ in 0..3 { assert!(tick!(false,vec![]).is_empty()); }
                assert_eq!(admitted,1);
                assert!(!ctx.data(|d|d.get_temp::<Editor>(editor_key)).unwrap().gate.prior.unwrap().witness.editable);
                assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings);
                close(bp,ctx);
                assert!(bp.settings.display_color_readout_parent.is_none());
                assert!(tick!(true,vec![]).is_empty());
                assert!(!ctx.data(|d|d.get_temp::<Editor>(editor_key)).unwrap().session.matches(&first_owner));
                release.send(()).unwrap(); handle.join().unwrap();
            });
            // The old reply carries a real positive confirmation, but cannot publish
            // into the new visit. The new load is independent of that result.
            ready!();
            assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings);
            assert_eq!(admitted,1);
            for conflict in [false,true] {
                let job=release_rail!();
                let SdrWork::Save {expected,..} = job.work else {panic!("save")};
                assert_eq!(expected,disk);
                let before=bp.settings.color_edit_witness();
                if conflict { disk.color_settings.set_temperature_k(5600); }
                let mut doc=serde_json::to_value(disk).unwrap();
                doc["unrelated"]=serde_json::json!("preserve");
                display_ergonomics::save_json_atomic_private(&path,&serde_json::to_string(&doc).unwrap()).unwrap();
                let reply=job.perform(|| read_display_color_from_path(&path),|expected,desired| {
                    if conflict {persist_display_color_at(&path,expected,desired,||true)}
                    else {Err(std::io::ErrorKind::PermissionDenied.into())}
                });
                assert_eq!(reply.result.as_ref().unwrap_err().kind(),
                    if conflict {std::io::ErrorKind::WouldBlock} else {std::io::ErrorKind::PermissionDenied});
                assert_eq!(bp.settings.color_edit_witness(),before);
                assert!(job.reply.set(reply).is_ok());
                assert_eq!(toast_count(&tick!(false,vec![])),1);
                ready!();
                assert_eq!(bp.settings.color_edit_witness().settings,disk.color_settings.sanitized());
                assert!(jobs.is_empty(),"no automatic retry");
            }
            let last=release_rail!();
            let SdrWork::Save {expected,desired,..}=last.work else {panic!("save")};
            assert_eq!(expected,disk);
            let reply=last.perform(|| panic!("no second read"),|old,commit|persist_display_color_at(&path,old,commit,||true));
            assert_eq!(read_display_color_from_path(&path).unwrap(),desired);
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap()["unrelated"], "preserve");
            assert_eq!(bp.settings.color_edit_witness().settings,expected.color_settings);
            assert!(last.reply.set(reply).is_ok());
            assert_eq!(toast_count(&tick!(false,vec![])),0);
            assert_eq!(bp.settings.color_edit_witness().settings,desired.color_settings);
            assert_eq!(admitted,4);
        });
    }

    #[test]
    fn hdr_managed_save_conflict_refreshes_without_writing_or_losing_draft() {
        use display_ergonomics::{HdrOutputIdentity,ManagedHdrMappingId::{Stock,SoftHighlights}};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(display_ergonomics::DISPLAY_HDR_MAPPING_FILENAME);
        let identity=HdrOutputIdentity::odin_internal_auto_sdr();
        let mut reconciler=HdrMappingReconciler::new(identity.clone(), 6, ManagedHdrCapability::OdinInternalAutoSdr);
        assert!(reconciler.load_saved(|id| display_ergonomics::read_hdr_mapping_preference_at(&path,id)));
        let visit=Visit { owner:0,launch:1,connection:None,epochs:(1,2),page:3,page_since:4,viewport:egui::ViewportId::ROOT };
        let draft=HdrDraft::initial(visit,6).next(HdrAction::Toggle).unwrap().next(HdrAction::Preset(1)).unwrap();
        let mut producer_writes=0;
        for concurrent in [false,true] {
            // A denied save and a genuinely competing field CAS have the same recovery path.
            // First case: fresh read allows an explicit retry. Second case: target already exists.
            let r = if concurrent {
                let changed=display_ergonomics::commit_hdr_mapping_preference_at(&path,&identity,Stock,SoftHighlights).unwrap();
                assert_eq!(changed,SoftHighlights);
                // The writer checks the original basis even when another actor
                // has already saved our target. This visit receives no success receipt.
                display_ergonomics::commit_hdr_mapping_preference_at(&path,&identity,Stock,SoftHighlights)
            } else { Err(std::io::ErrorKind::PermissionDenied.into()) };
            assert!(r.is_err()); producer_writes += 1;
            assert!(!reconciler.accept_save_receipt(SoftHighlights,r));
            assert_eq!(reconciler.saved,Some(Stock));
            assert_eq!(reconciler.presentation_state(),ManagedHdrPresentationState::Unconfirmed);
            reconciler.refreshed_save(Err(std::io::ErrorKind::PermissionDenied.into()));
            assert_eq!(reconciler.saved,Some(Stock)); assert!(reconciler.saved_error);
            reconciler.refreshed_save(display_ergonomics::read_hdr_mapping_preference_at(&path,&identity));
            assert!(!reconciler.saved_error);
            assert_eq!(reconciler.saved,Some(if concurrent {SoftHighlights} else {Stock}));
            let mut rows=Vec::new();
            hdr_managed_rows(&mut rows,0,draft,&reconciler,true,false,|_| act(|_,_,_| panic!("no auto write")));
            assert_eq!(rows.iter().any(|r|matches!(r,Row::Button {key,..} if key=="disp-hdr-mapping-save")),!concurrent);
            assert_eq!(draft.steps,HDR_SOFT);
            assert!(reconciler.next_compositor_edit().is_none());
        }
        assert_eq!(producer_writes,2);
    }

    #[test]
    fn hdr_saved_mapping_waits_for_match_and_present() {
        use display_ergonomics::{
            DISPLAY_HDR_MAPPING_FILENAME, HdrOutputIdentity, ManagedHdrMappingId,
            commit_hdr_mapping_preference_at, read_hdr_mapping_preference_at, save_json_atomic_private,
        };

        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join(DISPLAY_HDR_MAPPING_FILENAME);
        let odin = HdrOutputIdentity::odin_internal_auto_sdr();

        // Seed non-default SDR DisplayColorSettings, NightModeConfig, and HDR guard.
        let mut sdr_settings = color_pass::DisplayColorSettings::default();
        sdr_settings.set_vibrancy(1.30);
        sdr_settings.set_temperature_k(5600);
        let night = display_ergonomics::NightModeConfig {
            enabled: true,
            use_schedule: true,
            schedule: display_ergonomics::NightModeSchedule::from_hm(22, 0, 7, 0),
            color_temp_kelvin: 3600,
            advanced: None,
        };
        let hdr_guard = color_pass::HdrColorGuard::AUTO_HDR_ACTIVE;
        let seeded_doc = serde_json::json!({
            "color_settings": sdr_settings,
            "night_mode": night,
        });
        save_json_atomic_private(&store_path, &serde_json::to_string_pretty(&seeded_doc).unwrap()).unwrap();

        // Fake compositor tracking exact (connection_key, output, activation, binding, revision)
        // and distinguishing SET ACK (selection only) from physical flip confirmation.
        struct FakeCompositor {
            connection_key: (u64, u64, i64, i64),
            output: u64,
            activation: u64,
            binding: u64,
            revision: u64,
            selected: ManagedHdrMappingId,
            applied: Option<ManagedHdrMappingId>,
            confirmed: Option<ManagedHdrMappingId>,
            disconnected: bool,
        }
        impl FakeCompositor {
            fn get(&self) -> Option<ManagedHdrReceipt> {
                if self.disconnected {
                    return None;
                }
                Some(ManagedHdrReceipt {
                    connection_key: self.connection_key,
                    output: self.output,
                    activation: self.activation,
                    binding: self.binding,
                    revision: self.revision,
                    selected: self.selected,
                    applied: self.applied,
                    confirmed: self.confirmed,
                })
            }
            fn set(&mut self, base: ManagedHdrReceipt, desired: ManagedHdrMappingId) -> Option<ManagedHdrReceipt> {
                if self.disconnected
                    || base.connection_key != self.connection_key
                    || base.output != self.output
                    || base.activation != self.activation
                    || base.binding != self.binding
                    || base.revision != self.revision
                    || desired == self.selected
                {
                    return None;
                }
                self.revision += 1;
                self.selected = desired;
                self.applied = None;
                self.confirmed = None;
                // Deliberately return an optimistic ACK with applied=Some(desired)
                // to prove the client strips SET ACK claims and waits for a separate GET.
                Some(ManagedHdrReceipt {
                    connection_key: self.connection_key,
                    output: self.output,
                    activation: self.activation,
                    binding: self.binding,
                    revision: self.revision,
                    selected: desired,
                    applied: Some(desired),
                    confirmed: Some(desired),
                })
            }
            fn present_flip(&mut self) {
                self.applied = Some(self.selected);
                self.confirmed = Some(self.selected);
            }
            fn overlay_obscures_game(&mut self) {
                self.applied = None;
            }
            fn drop_sample(&mut self) {
                self.applied = None;
                self.confirmed = None;
            }
        }

        // Session 1: Save SoftHighlights for managed Odin internal AUTO_SDR identity.
        let mut session1 = HdrMappingReconciler::new(odin.clone(), 10, ManagedHdrCapability::OdinInternalAutoSdr);
        assert!(session1.load_saved(|id| read_hdr_mapping_preference_at(&store_path, id)));
        assert_eq!(session1.saved, Some(ManagedHdrMappingId::Stock));
        assert_eq!(session1.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        assert_eq!(
            session1
                .save_preference(ManagedHdrMappingId::SoftHighlights, |id, exp, des| {
                    commit_hdr_mapping_preference_at(&store_path, id, exp, des)
                })
                .unwrap(),
            ManagedHdrMappingId::SoftHighlights
        );

        // Session 2 (reopen): Saved preference survives reopen; presentation stays Unconfirmed until real flip.
        let mut reopened = HdrMappingReconciler::new(odin.clone(), 10, ManagedHdrCapability::OdinInternalAutoSdr);
        assert!(reopened.load_saved(|id| read_hdr_mapping_preference_at(&store_path, id)));
        assert_eq!(reopened.saved, Some(ManagedHdrMappingId::SoftHighlights));
        assert_eq!(reopened.presentation_state(), ManagedHdrPresentationState::Unconfirmed);

        let mut comp = FakeCompositor {
            connection_key: (1, 100, 1700, 50),
            output: 7,
            activation: 9,
            binding: 11,
            revision: 13,
            selected: ManagedHdrMappingId::Stock,
            applied: Some(ManagedHdrMappingId::Stock),
            confirmed: Some(ManagedHdrMappingId::Stock),
            disconnected: false,
        };

        // Initial GET shows Stock applied -> reconciler stays Pending and requests G22_SET1 to SoftHighlights.
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::SoftHighlights,
                target_revision: None,
            }
        );
        let (base, req_map) = reopened.next_compositor_edit().unwrap();
        assert_eq!(req_map, ManagedHdrMappingId::SoftHighlights);
        let ack = comp.set(base, req_map);
        reopened.observe_set_ack(10, base, req_map, ack);
        // Even an optimistic SET ACK must remain Pending, never Applied.
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::SoftHighlights,
                target_revision: Some(14),
            }
        );

        // Separate GET before physical flip stays Pending.
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::SoftHighlights,
                target_revision: Some(14),
            }
        );

        // Mismatched receipts (wrong connection, output, activation, binding, stale revision,
        // wrong selected, or disconnect/error) must never transition to Applied.
        let valid_flip = ManagedHdrReceipt {
            connection_key: comp.connection_key,
            output: comp.output,
            activation: comp.activation,
            binding: comp.binding,
            revision: 14,
            selected: ManagedHdrMappingId::SoftHighlights,
            applied: Some(ManagedHdrMappingId::SoftHighlights),
            confirmed: Some(ManagedHdrMappingId::SoftHighlights),
        };
        for bad in [
            Some(ManagedHdrReceipt { revision: 13, ..valid_flip }),
            Some(ManagedHdrReceipt {
                selected: ManagedHdrMappingId::Stock,
                applied: Some(ManagedHdrMappingId::Stock),
                confirmed: Some(ManagedHdrMappingId::Stock),
                ..valid_flip
            }),
            Some(ManagedHdrReceipt { applied: Some(ManagedHdrMappingId::Stock), ..valid_flip }),
            Some(ManagedHdrReceipt { confirmed: None, ..valid_flip }),
            None,
        ] {
            let mut probe = reopened.clone();
            probe.observe_get(10, bad);
            assert!(
                !matches!(probe.presentation_state(), ManagedHdrPresentationState::Applied { .. }),
                "bad receipt must stay unconfirmed/pending: {bad:?}"
            );
        }
        // A conflict invalidates even a previously trusted presentation. A refreshed
        // preference with another writer's target is not physical flip evidence.
        let mut conflicted = reopened.clone();
        conflicted.invalidate_save();
        conflicted.refreshed_save(Ok(ManagedHdrMappingId::SoftHighlights));
        assert_eq!(conflicted.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        assert!(conflicted.next_compositor_edit().is_none());
        // Wrong scope (different connection_key / output / activation / binding) retires old pending
        // target and stays Unconfirmed even if the mismatched receipt claims Applied.
        for shifted in [
            ManagedHdrReceipt { connection_key: (2, 100, 1700, 50), ..valid_flip },
            ManagedHdrReceipt { output: 8, ..valid_flip },
            ManagedHdrReceipt { activation: 10, ..valid_flip },
            ManagedHdrReceipt { binding: 12, ..valid_flip },
        ] {
            let mut probe = reopened.clone();
            probe.observe_get(10, Some(shifted));
            assert_eq!(probe.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        }

        // Physical flip occurs on exact same scope + revision 14 -> separate fresh GET confirms Applied.
        comp.present_flip();
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Applied {
                mapping: ManagedHdrMappingId::SoftHighlights,
                current_frame: true,
            }
        );

        // Overlay obscures game on same scope -> confirmed on last eligible game frame (current_frame = false).
        comp.overlay_obscures_game();
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Applied {
                mapping: ManagedHdrMappingId::SoftHighlights,
                current_frame: false,
            }
        );

        // Dropped sample loses confirmation immediately.
        comp.drop_sample();
        reopened.observe_get(10, comp.get());
        assert!(matches!(reopened.presentation_state(), ManagedHdrPresentationState::Pending { .. }));

        // Re-confirm flip, then verify wake change, disconnect, and game switch retire Applied.
        comp.present_flip();
        reopened.observe_get(10, comp.get());
        assert!(matches!(reopened.presentation_state(), ManagedHdrPresentationState::Applied { .. }));

        let mut woke = reopened.clone();
        woke.observe_wake(11);
        assert_eq!(woke.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        woke.observe_get(10, comp.get()); // stale pre-wake receipt ignored
        assert_eq!(woke.presentation_state(), ManagedHdrPresentationState::Unconfirmed);

        let mut disconnected = reopened.clone();
        comp.disconnected = true;
        disconnected.observe_get(10, comp.get());
        assert_eq!(disconnected.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        comp.disconnected = false;

        let mut switched_game = reopened.clone();
        switched_game.observe_get(
            10,
            Some(ManagedHdrReceipt {
                binding: 12,
                revision: 20,
                selected: ManagedHdrMappingId::Stock,
                applied: Some(ManagedHdrMappingId::Stock),
                confirmed: Some(ManagedHdrMappingId::Stock),
                ..valid_flip
            }),
        );
        assert_eq!(
            switched_game.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::SoftHighlights,
                target_revision: None,
            }
        );

        // Revert to Stock: persists Stock, waits for SET + separate exact same-scope flip GET,
        // and leaves SDR DisplayColorSettings, NightModeConfig, and HDR guard untouched.
        assert_eq!(
            reopened
                .save_preference(ManagedHdrMappingId::Stock, |id, exp, des| {
                    commit_hdr_mapping_preference_at(&store_path, id, exp, des)
                })
                .unwrap(),
            ManagedHdrMappingId::Stock
        );
        assert!(!matches!(reopened.presentation_state(), ManagedHdrPresentationState::Applied { .. }));
        let (stock_base, stock_req) = reopened.next_compositor_edit().unwrap();
        assert_eq!(stock_req, ManagedHdrMappingId::Stock);
        let stock_ack = comp.set(stock_base, stock_req);
        reopened.observe_set_ack(10, stock_base, stock_req, stock_ack);
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::Stock,
                target_revision: Some(15),
            }
        );
        comp.present_flip();
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Applied {
                mapping: ManagedHdrMappingId::Stock,
                current_frame: true,
            }
        );

        // Disk readback confirms SDR, Night Mode, and HDR guard/switch were never altered.
        let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&store_path).unwrap()).unwrap();
        assert_eq!(disk["color_settings"], seeded_doc["color_settings"]);
        assert_eq!(disk["night_mode"], seeded_doc["night_mode"]);
        assert!(disk.get("hdr_mappings").is_none());
        assert_eq!(hdr_guard, color_pass::HdrColorGuard::AUTO_HDR_ACTIVE);

        // PQ, external display, and unknown capability paths are strictly no-op.
        for (feedback, scope, live) in [
            (
                RuntimeOutputFeedback {
                    managed: true,
                    hdr: Some(true),
                    direct_scanout: Some(true),
                    mapping: color_pass::OutputColorMapping::StandardPq,
                },
                LauncherOutputScope::InternalOnly,
                true,
            ),
            (
                RuntimeOutputFeedback {
                    managed: true,
                    hdr: Some(false),
                    direct_scanout: Some(true),
                    mapping: color_pass::OutputColorMapping::NativePq,
                },
                LauncherOutputScope::InternalOnly,
                true,
            ),
            (
                RuntimeOutputFeedback {
                    managed: true,
                    hdr: Some(false),
                    direct_scanout: Some(false),
                    mapping: color_pass::OutputColorMapping::Legacy,
                },
                LauncherOutputScope::External,
                true,
            ),
            (
                RuntimeOutputFeedback::default(),
                LauncherOutputScope::Unknown,
                false,
            ),
        ] {
            assert_eq!(managed_hdr_capability(feedback, scope, live), ManagedHdrCapability::Unsupported);
            let mut noop = HdrMappingReconciler::new(odin.clone(), 10, ManagedHdrCapability::Unsupported);
            assert!(!noop.load_saved(|_| panic!("unsupported path must not read store")));
            assert!(noop.save_preference(ManagedHdrMappingId::SoftHighlights, |_, _, _| {
                panic!("unsupported path must not write store")
            }).is_err());
            assert_eq!(noop.next_compositor_edit(), None);
            assert_eq!(noop.presentation_state(), ManagedHdrPresentationState::Unavailable);
        }
    }

    #[test]
    fn w53_hdr_mapping_split_columns_and_custom_preview_only_across_scales() {
        use display_ergonomics::{HdrOutputIdentity, ManagedHdrMappingId};

        let visit = Visit {
            owner: Default::default(),
            launch: 12,
            connection: None,
            epochs: (3, 4),
            page: 6,
            page_since: 7,
            viewport: egui::ViewportId::ROOT,
        };
        let opened = HdrDraft::initial(visit, 20).next(HdrAction::Toggle).unwrap();
        let soft_draft = opened.next(HdrAction::Preset(1)).unwrap();
        let custom_draft = soft_draft.next(HdrAction::Parameter(0, 12)).unwrap();

        let mut reconciler = HdrMappingReconciler::new(
            HdrOutputIdentity::odin_internal_auto_sdr(),
            20,
            ManagedHdrCapability::OdinInternalAutoSdr,
        );
        assert!(reconciler.load_saved(|_| Ok(ManagedHdrMappingId::Stock)));

        // Reviewed Soft draft on managed internal path exposes Save + split Saved/Applied rows.
        let mut soft_rows = Vec::new();
        hdr_rows(&mut soft_rows, soft_draft, true);
        hdr_managed_rows(&mut soft_rows, 0, soft_draft, &reconciler, true, false, |_| act(|_, _, _| {}));
        assert!(soft_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.as_str() == t!("Saved settings") && value.contains(t!("Standard")))));
        assert!(soft_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.as_str() == t!("Applied color mapping") && value.as_str() == t!("Display readback not confirmed"))));
        assert!(soft_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key.as_str() == "disp-hdr-mapping-save")));
        assert!(!soft_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key.as_str() == "disp-hdr-mapping-restore-stock")));

        // Custom EV draft NEVER exposes Save and keeps explicit preview-only status.
        let mut custom_rows = Vec::new();
        hdr_rows(&mut custom_rows, custom_draft, true);
        hdr_managed_rows(&mut custom_rows, 0, custom_draft, &reconciler, true, false, |_| act(|_, _, _| {}));
        assert!(!custom_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key.as_str() == "disp-hdr-mapping-save")));
        assert!(custom_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.as_str() == t!("Output status") && value.as_str() == t!("Preview only. No settings will be written."))));

        // Saved Soft + verified physical flip shows Restore Stock button and Applied readout.
        reconciler.save_preference(ManagedHdrMappingId::SoftHighlights, |_, _, d| Ok(d)).unwrap();
        reconciler.observe_get(
            20,
            Some(ManagedHdrReceipt {
                connection_key: (1, 2, 3, 4),
                output: 7,
                activation: 9,
                binding: 11,
                revision: 14,
                selected: ManagedHdrMappingId::SoftHighlights,
                applied: Some(ManagedHdrMappingId::SoftHighlights),
                confirmed: Some(ManagedHdrMappingId::SoftHighlights),
            }),
        );
        let mut applied_rows = Vec::new();
        hdr_rows(&mut applied_rows, soft_draft, true);
        hdr_managed_rows(&mut applied_rows, 0, soft_draft, &reconciler, true, false, |_| act(|_, _, _| {}));
        assert!(applied_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.as_str() == t!("Applied color mapping")
                && value.contains(t!("Soft highlights"))
                && value.contains(t!("Applied to this game")))));
        assert!(applied_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key.as_str() == "disp-hdr-mapping-restore-stock")));

        // Verify multi-scale / narrow-width / localized wrapping with a real headless texture consumer.
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let saved_text = hdr_saved_preference_readout(&reconciler, Some(ManagedHdrMappingId::SoftHighlights));
            let applied_text = hdr_presentation_readout(reconciler.presentation_state(), true);
            for scale in [1.0_f32, 1.25, 1.42, 1.5] {
                let font = w::font(16.0 * scale);
                for width in [260.0_f32, 480.0, 960.0] {
                    for text in [&saved_text, &applied_text] {
                        let galley = ui.painter().layout(text.clone(), font.clone(), Color32::WHITE, width);
                        assert!(galley.size().x <= width + 1.0 && galley.size().y > 0.0);
                    }
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m55z_hdr_custom_saturation_and_shoulder_do_not_survive_preset_reset_or_close() {
        let closed = HdrDraft::initial(super::hdr_preview_tests::visit(), 19);
        let opened = closed.next(HdrAction::Toggle).unwrap();
        let a = opened.next(HdrAction::Parameter(2, 6)).unwrap();
        let a = a.next(HdrAction::Parameter(3, 20)).unwrap();
        let b = a.next(HdrAction::Preset(1)).unwrap();
        let custom_b = b.next(HdrAction::Parameter(2, 0)).unwrap();
        let reset = custom_b.next(HdrAction::Reset).unwrap();
        let cancelled = custom_b.next(HdrAction::Toggle).unwrap();
        let reopened = cancelled.next(HdrAction::Toggle).unwrap();
        assert!(reset.open && !cancelled.open && reopened.open);
        assert_eq!(reset.steps, HDR_STD);
        assert_eq!(reopened.steps, HDR_STD);
        assert_ne!(reset.revision, reopened.revision);

        let rows = |draft: HdrDraft| {
            let mut rows = Vec::new();
            hdr_rows(&mut rows, draft, true);
            rows
        };
        assert!(matches!(&rows(cancelled)[..], [Row::Toggle { on: false, .. }]));
        for (draft, preset, sat, shoulder) in [
            (a, t!("Custom"), ("150%", 1.0), ("100%", 1.0)),
            (b, t!("Soft highlights"), ("100%", 4.0 / 6.0), ("35%", 7.0 / 20.0)),
            (custom_b, t!("Custom"), ("0%", 0.0), ("35%", 7.0 / 20.0)),
            (reset, t!("Standard"), ("100%", 4.0 / 6.0), ("0%", 0.0)),
            (reopened, t!("Standard"), ("100%", 4.0 / 6.0), ("0%", 0.0)),
        ] {
            let rows = rows(draft);
            assert!(rows.iter().any(|row| matches!(row, Row::Choice { key, value, .. }
                if key == "disp-hdr-preview-preset" && value == preset)));
            for (key_id, expected, steps) in [
                ("disp-hdr-preview-sat", sat, 7),
                ("disp-hdr-preview-shoulder", shoulder, 21),
            ] {
                let row = rows.iter().find(|row| matches!(row, Row::Choice { key, .. } if key == key_id));
                let Some(Row::Choice { value, slider_fraction, wide_slider: Some(slider),
                    at_start, at_end, .. }) = row else { panic!("missing rail {key_id}"); };
                assert_eq!((value.as_str(), *slider_fraction), (expected.0, Some(expected.1)));
                assert_eq!((*at_start, *at_end), (expected.1 == 0.0, expected.1 == 1.0));
                assert_eq!(slider.steps, steps);
                assert_eq!(slider.kind, WideSliderKind::HdrPreview {
                    generation: draft.generation, revision: draft.revision, wake: draft.wake,
                });
            }
            assert!(!rows.iter().any(|row| matches!(row, Row::Button { key, .. }
                if key == "disp-hdr-mapping-save" || key == "disp-hdr-mapping-restore-stock")));
        }
    }

}
