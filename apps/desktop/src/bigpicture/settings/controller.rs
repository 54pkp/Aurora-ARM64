//! Controller settings and calibration actions.
use super::*;
use egui::Context;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use crate::bigpicture::Playback;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn controller_save_notice(result: std::io::Result<()>) -> Option<Action> {
    result.err().map(|_| Action::Toast(
        t!("Could not save the controller setting. The previous mapping is still active.").into(),
    ))
}

/// One observation per egui context, shared by both skins and the per-game
/// overview. Never infer an actual target from the user's launch preference.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn consume_target_generation(state: &mut SettingsState, ctx: &egui::Context, generation: u64) -> bool {
    let key = egui::Id::unique("bp_inputplumber_observed_generation");
    let previous = ctx.data_mut(|d| {
        let old = d.get_temp::<u64>(key);
        if old != Some(generation) { d.insert_temp(key, generation); }
        old
    });
    let changed = previous.map_or(state.controller_cache.is_some(), |old| old != generation);
    if changed { state.controller_cache = None; }
    changed
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn sync_controller_targets(state: &mut SettingsState, count: usize, ctx: &egui::Context, due: bool) {
    use crate::bigpicture::odin::controller_target::diagnostics;
    if std::env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1") || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    if state.controller_count != Some(count) {
        diagnostics::invalidate();
    } else if due || state.controller_cache.is_none() {
        diagnostics::refresh_if_idle();
    }
    // The bus work is asynchronous. If the worker publishes after this
    // frame, its repaint will consume the advanced generation next frame.
    let _ = diagnostics::status(ctx);
    if consume_target_generation(state, ctx, diagnostics::target_generation()) {
        client::pads::soft_reprobe_controllers();
    }
}

fn refresh_controller_inventory(bp: &mut BigPicture, ctx: &egui::Context) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    crate::bigpicture::odin::controller_target::diagnostics::invalidate();
    bp.settings.controller_cache = None;
    client::refresh_controllers();
    ctx.request_repaint();
}

fn take_qam_reorder_focus(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("bp_qam_reorder_focus"))).unwrap_or(false)
}

// This is a global Steam setting, not a capability of a particular gamepad.
// The native controller model has no idle-timeout readback or writer. A passive
// row must not turn a reference screenshot's example into a local preference.
fn advanced_idle_timeout_readout(advanced: bool, lang: i18n::Lang) -> Option<Row> {
    advanced.then(|| Row::Info {
        label: i18n::steam_loc_for_lang(
            lang, "#ControllerSettings_TurnOffTimeout", "Idle Gamepad Shutdown Timeout",
        ),
        value: t!("Not available in Aurora", @lang lang).into(),
    })
}

fn reorder_unavailable() -> Row {
    Row::Info {
        label: t!("Reorder controllers").into(),
        value: t!("Connect two or more controllers to reorder player slots.").into(),
    }
}

fn order_scope_for_owner(bp: &BigPicture, ctx: &Context, owner: Option<pad_details::DevicePreferenceScope>)
    -> Option<pad_details::OrderScope>
{
    if !bp.active || bp.page() != Page::Settings || bp.settings.section != CONTROLLER
        || bp.in_game() || bp.playback != crate::bigpicture::Playback::Idle
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.osk_open() || bp.launch_dialog
        || bp.pin_modal_open() || bp.cloud_conflict.is_open() || bp.activate_product.is_open()
        || bp.settings.eject_confirm.is_some() || bp.settings.signout_guard.is_some()
        || bp.settings.controller_hub.is_some() || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.input_test.is_some() || bp.is_lock_screen_active()
        || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
        || !crate::bigpicture::handoff::focused(ctx) {
        return None;
    }
    if settings_dropdown_open(bp) && !bp.settings.listed_dropdown.opened.as_ref().is_some_and(|(origin, _)| {
        origin.section == CONTROLLER && pad_details::current_order_view().is_some_and(|v| v.owns_focus(origin.row))
    }) {
        return None;
    }
    Some(pad_details::OrderScope { owner: owner?, page: bp.page_focus_epoch,
        since: bp.page_since.to_bits(), advanced: bp.settings.gap18_advanced_parent.is_some(),
        steam: bp.is_steam_skin(), wake: current_wake_epoch(), viewport: ctx.viewport_id(),
        context: pad_details::order_context(ctx)? })
}

pub(super) fn reorder_scope(bp: &BigPicture, f: &Frame, ctx: &Context) -> Option<pad_details::OrderScope> {
    (!f.app.exiting).then(|| order_scope_for_owner(bp, ctx, preference_scope(f))).flatten()
}

fn order_neutral(bp: &BigPicture, ctx: &Context, pads: &[client::DetectedController]) -> bool {
    bp.focus.last_dir.is_none() && bp.settings.pending_step.is_none()
        && !bp.focus.current.is_some_and(|id| bp.focus.controller_press_on(id))
        && ctx.input(|i| i.keys_down.is_empty() && !i.pointer.any_down()
            && !i.pointer.any_released())
        && pads.iter().filter(|p| pad_details::addressable(pads, p)).all(|pad| {
            let l = &pad.live;
            l.raw_buttons == 0 && l.buttons == 0
                && [l.lx, l.ly, l.rx, l.ry].into_iter().all(|x| x.is_finite() && x.abs() < 0.45)
                && [l.lt, l.rt].into_iter().all(|x| x.is_finite() && x < 0.45)
        })
}

/// Keep physical source observations separate from a virtual target's HID contract.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn odin_diagnostic_rows(bp: &BigPicture, devices: &client::DetectionSnapshot, ctx: &egui::Context) -> Vec<Row> {
    use crate::bigpicture::odin::controller_target::{ArmadaControllerTarget as Target, diagnostics};
    if std::env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1") || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Vec::new();
    }
    let status = diagnostics::status(ctx);
    let info = |label: &str, value: String| Row::Info { label: label.into(), value };
    let unknown = t!("Not verified");
    let actual = status.targets.as_ref().map(|v| v.join(", ")).unwrap_or_else(|| unknown.into());
    let mut rows = vec![
        info(t!("Current InputPlumber targets"), actual),
        info("gpio-keys-paddles", status.sources[0].as_deref().unwrap_or(unknown).into()),
        info("qcom-hv-haptics", status.sources[1].as_deref().unwrap_or(unknown).into()),
        info("armada-ssc", match status.ssc { Some(true) => t!("Service active"), Some(false) => t!("Service not active"), None => unknown }.into()),
    ];
    let types = status.targets.as_deref().unwrap_or_default();
    if types.iter().any(|s| s == "xb360") && !types.iter().filter_map(|s| Target::from_armada_id(s)).any(|t| t.supports_gyro()) {
        rows.push(info(t!("Gyroscope"), t!("The xb360 target has no native gyro. This does not mean the handheld has no sensor.").into()));
        if !bp.in_game() && bp.playback == Playback::Idle && !diagnostics::active(bp) && diagnostics::can_try(&status) {
            for (key, label, target) in [
                ("odin-try-deck", t!("Try deck-uhid for 30 seconds (gyro and rear buttons)"), Target::DeckUhid),
                ("odin-try-ds5", t!("Try ds5 for 30 seconds (gyro)"), Target::Ds5),
            ] {
                rows.push(panel_button(key, icons::CONTROLLER, label, act(move |bp, f, ctx| {
                    if !diagnostics::begin(bp, target, ctx) {
                        f.actions.push(Action::Toast(t!("Target changed or was not verified. Refresh and try again.").into()));
                    }
                })));
            }
        }
    }
    if diagnostics::active(bp) {
        rows.push(panel_button("odin-finish-trial", icons::RESTORE, t!("Finish test and restore previous targets"),
            act(|bp, _, _| diagnostics::finish(bp))));
    }
    // An unrelated USB gamepad with identical VID/PID must never provide this feedback.
    let mut candidates = devices.controllers.iter().filter(|p| p.id.ends_with("#ip=odin-0")
        && pad_details::addressable(&devices.controllers, p));
    if let Some(pad) = candidates.next() && candidates.next().is_none() {
        let state = |pressed| if pressed { t!("Pressed") } else { t!("Released") };
        let p = pad.live.paddles;
        rows.push(info(t!("Rear buttons (live)"), format!("P1 {} / P2 {} / P3 {} / P4 {}", state(p[0]), state(p[1]), state(p[2]), state(p[3]))));
        if types.iter().any(|t| t == "ds5") {
            rows.push(info(t!("Rear button mapping"), t!("Plain ds5 has no native rear buttons. Source buttons can still be mapped by Aurora.").into()));
        }
        rows.push(info(t!("Gyro sample (deg/s)"), if pad.has_gyro && pad.live.has_motion {
            let [x, y, z] = pad.live.raw_gyro; format!("X {x:+.2} / Y {y:+.2} / Z {z:+.2}")
        } else { t!("No live gyro sample").into() }));

    }
    rows
}

// Only the native managed Wayland path needs this additional producer proof.
// Transport labels and pad display names are intentionally not authority.
pub(super) fn native_source_required() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DetailSourceStamp {
    generation: Option<u32>,
    native: Option<client::pads::NativeEndpoint>,
    // Independent read-only Quick Test witness; not native edit authority.
    fallback: Option<client::pads::FallbackQuickTestStamp>,
    wake: u64,
}
impl DetailSourceStamp {
    // The native endpoint API is a passive current-reader observation, not a
    // binding/edit operation. Its process epoch also detects restarted handles.
    fn capture(pad: &client::DetectedController) -> Self {
        if !native_source_required() {
            return Self { generation: None, native: None, fallback: None, wake: 0 };
        }
        let generation=client::ActionSetSummary::input_action_device_generation(&pad.id).filter(|g| *g != 0);
        let fallback=if generation.is_none() && matches!(pad.backend,"evdev"|"js") {
            client::pads::fallback_quicktest_source(pad)
        } else { None };
        Self { generation, native: client::pads::native_edit_endpoint(pad), fallback,
            wake: current_wake_epoch() }
    }
    fn proven(&self) -> bool { self.generation.is_some() || self.native.is_some() }
    fn matches(&self, current: &Self, required: bool) -> bool {
        !required || (self.proven() && self.generation == current.generation
            && self.native == current.native && self.wake == current.wake)
    }
    fn current(&self, pad: &client::DetectedController) -> bool {
        !native_source_required() || self.matches(&Self::capture(pad), true)
    }

    fn fallback_row(&self,pad:&client::DetectedController)->bool {
        self.generation.is_none() && self.wake == current_wake_epoch()
            && matches!(pad.backend,"evdev"|"js")
            && self.fallback.is_some_and(|expected|pad.live.fallback_quicktest
                .is_some_and(|stamp|stamp.at_or_after(expected)))
    }

    fn fallback_current(&self,pad:&client::DetectedController)->bool {
        self.fallback_row(pad) && self.fallback.is_some_and(|expected|
            client::pads::fallback_quicktest_source(pad).is_some_and(|stamp|stamp.at_or_after(expected)))
    }
}

// The controller child/back lifecycle already owns the Steam settings pane.
// A temporary visit binds that lifecycle to one endpoint, not the first
// controller in the current list or the desktop Controller settings page.
#[derive(Clone, PartialEq, Eq)]
struct DeviceDetailVisit {
    endpoint: pad_details::DetailEndpoint,
    source: DetailSourceStamp,
    name: String,
    lost: bool,
    scope: Option<pad_details::DevicePreferenceScope>,
    nonce: u64,
}

impl DeviceDetailVisit {
    fn can_start_test(&self, native_reader_required: bool) -> bool {
        !self.lost
            && (!native_reader_required || self.source.generation.is_some_and(|generation| generation != 0))
    }

    fn resolve_current<'a>(&self, pads: &'a [client::DetectedController]) -> Option<&'a client::DetectedController> {
        let pad = self.endpoint.resolve(pads)?;
        (!self.lost && self.source.current(pad)).then_some(pad)
    }

    fn resolve_fallback_test<'a>(&self,pads:&'a [client::DetectedController])->Option<&'a client::DetectedController>{
        let pad=self.endpoint.resolve(pads)?;
        (!self.lost && self.source.fallback_current(pad)).then_some(pad)
    }

    fn resolve_quicktest<'a>(&self,pads:&'a [client::DetectedController])->Option<&'a client::DetectedController>{
        if self.can_start_test(native_source_required()) { self.resolve_current(pads) }
        else { self.resolve_fallback_test(pads) }
    }
}

fn preference_scope(f: &Frame) -> Option<pad_details::DevicePreferenceScope> {
    let owner = crate::offline_ui::session_owner(&f.app.state)?;
    let epoch = f.app.state.launch_epoch;
    (!f.app.demo && owner != 0 && epoch != 0).then_some(pad_details::DevicePreferenceScope { owner, epoch })
}

fn next_device_visit() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn device_detail_visit_id() -> Id {
    Id::unique("bp-controller-device-detail-visit")
}

fn device_detail_visit(ctx: &egui::Context) -> Option<DeviceDetailVisit> {
    ctx.data(|data| data.get_temp(device_detail_visit_id()))
}

fn device_pulse_visit_id() -> Id { Id::unique("bp-controller-device-pulse-visit") }

fn retire_device_pulse(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<u64>(device_pulse_visit_id()));
    pad_test::ProbeAddress::clear(ctx);
}

fn pulse_belongs_to_visit(presented: Option<u64>, visit: Option<u64>) -> bool {
    presented.is_some() && presented == visit
}

// Separate the direct Details host from the ordinary Tests panel.  A visible
// row key is a focus target, not permission to substitute another connection.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct DeviceDetailTestVisit {
    owner: DeviceDetailVisit,
    generation: Option<u32>,
}

impl DeviceDetailTestVisit {
    pub(super) fn matches_host(&self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        let matches_device = |hub: &ControllerHub| hub.pane == HubPane::Details
            && hub.device.as_ref().is_some_and(|device| device.row_key() == self.owner.endpoint.card_key());
        let direct = bp.settings.controller_calibration_parent.is_none()
            && bp.settings.controller_hub.as_ref().is_some_and(matches_device);
        let selected = (native_source_required() || cfg!(test))
            && bp.settings.controller_calibration_parent.as_ref().is_some_and(|parent|
                parent.panel == ControllerPanel::Tests && parent.return_hub.as_ref().is_some_and(matches_device));
        controller_calibration_scope(bp)
            && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
            && bp.settings.gap18_advanced_parent.is_none()
            && !self.owner.lost
            && device_detail_visit(ctx).as_ref() == Some(&self.owner)
            && (direct || selected)
    }

    pub(super) fn matches_generation(&self, id: &str, generation: impl FnOnce(&str) -> Option<u32>) -> bool {
        // For the passive reader only: the actual row and fresh producer
        // snapshot are checked separately, outside the tester's own lock.
        if native_source_required() && self.generation.is_none() && self.owner.source.fallback.is_some() {
            return !self.owner.lost && self.owner.source.wake == current_wake_epoch();
        }
        (!native_source_required() || (self.owner.source.wake == current_wake_epoch()
            && self.generation.is_some()))
            && self.generation.is_none_or(|expected| generation(id) == Some(expected))
    }

    pub(super) fn resolve<'a>(&self, pads: &'a [client::DetectedController],
                              generation: impl FnOnce(&str) -> Option<u32>) -> Option<&'a client::DetectedController> {
        let pad = if native_source_required() && self.generation.is_none() && self.owner.source.fallback.is_some() {
            let pad=self.owner.endpoint.resolve(pads)?;
            (!self.owner.lost && self.owner.source.fallback_row(pad)).then_some(pad)?
        } else { self.owner.resolve_current(pads)? };
        self.matches_generation(&pad.id, generation).then_some(pad)
    }

    pub(super) fn restore_focus(&self, bp: &mut BigPicture, ctx: &egui::Context, lost: bool) {
        if !self.matches_host(bp, ctx) { return; }
        if lost {
            let mut owner = self.owner.clone();
            owner.lost = true;
            ctx.data_mut(|data| data.insert_temp(device_detail_visit_id(), owner));
            if let Some(device) = bp.settings.controller_hub.as_mut().and_then(|hub| hub.device.as_mut()) {
                device.retire();
            }
            if let Some(device) = bp.settings.controller_calibration_parent.as_mut()
                .and_then(|parent| parent.return_hub.as_mut()).and_then(|hub| hub.device.as_mut()) {
                device.retire();
            }
            let back = if current_controller_panel(bp) == Some(ControllerPanel::Tests) {
                CONTROLLER_CALIBRATION_BACK
            } else { DEVICE_BACK };
            focus_device_detail(bp, back, Some(0));
        } else {
            focus_device_detail(bp, &self.owner.endpoint.input_key(), None);
        }
    }
}

pub(super) fn focus_device_detail(bp: &mut BigPicture, key: &str, index: Option<usize>) {
    let row = controller_calibration_row_id(key);
    bp.settings.controller_calibration_transition = Some((row, index));
    bp.settings.rows_paused = Some(row);
    apply_controller_calibration_transition(bp);
}

fn detail_return_key(visit: &DeviceDetailVisit, pads: &[client::DetectedController]) -> String {
    if visit.resolve_current(pads).is_some() || visit.resolve_fallback_test(pads).is_some() {
        visit.endpoint.card_key()
    } else {
        "ctrl-refresh".into()
    }
}

// B can be consumed before the next controller inventory paint. Preserve the
// original bookmark and exact opening device independently of the cached list.
#[derive(Clone)]
struct DeviceReturnAnchor {
    device: pad_details::ControllerInstance,
    generation: Option<u32>,
    scroll: f32,
    scroll_target: f32,
}

fn device_return_anchor_id() -> Id {
    Id::unique("bp-controller-device-return-anchor")
}

impl DeviceReturnAnchor {
    fn observe(&mut self, pads: &[client::DetectedController], valid: bool,
        generation: impl FnOnce(&str) -> Option<u32>) -> bool {
        let current = self.device.observe(pads);
        if !valid || current.is_none()
            || self.generation.is_some_and(|expected| {
                current.and_then(|i| generation(&pads[i].id)) != Some(expected)
            })
        {
            self.device.retire();
            false
        } else {
            true
        }
    }
}

fn remember_device_return(bp: &BigPicture, ctx: &egui::Context, pads: &[client::DetectedController]) {
    let Some(hub) = bp.settings.controller_hub.as_ref().filter(|hub| hub.pane == HubPane::Details) else { return; };
    let Some(device) = hub.device.as_ref() else { return; };
    let generation = device.index(pads).and_then(|i|
        client::ActionSetSummary::input_action_device_generation(&pads[i].id));
    let anchor = DeviceReturnAnchor {
        device: device.clone(), generation,
        scroll: hub.root.scroll, scroll_target: hub.root.scroll_target,
    };
    ctx.data_mut(|data| data.insert_temp(device_return_anchor_id(), anchor));
}

fn take_device_return_anchor(ctx: &egui::Context) -> Option<DeviceReturnAnchor> {
    let id = device_return_anchor_id();
    ctx.data_mut(|data| {
        // Keep absence as absence; there is no default controller identity.
        let anchor = data.get_temp::<DeviceReturnAnchor>(id)?;
        data.remove::<DeviceReturnAnchor>(id);
        Some(anchor)
    })
}

fn observe_device_return(ctx: &egui::Context, pads: &[client::DetectedController], valid: bool) -> bool {
    if let Some(mut anchor) = ctx.data(|data| data.get_temp::<DeviceReturnAnchor>(device_return_anchor_id())) {
        let current = anchor.observe(pads, valid, client::ActionSetSummary::input_action_device_generation);
        ctx.data_mut(|data| data.insert_temp(device_return_anchor_id(), anchor));
        current
    } else {
        valid
    }
}

fn restore_live_device_anchor(bp: &mut BigPicture, anchor: &mut DeviceReturnAnchor,
    pads: &[client::DetectedController], valid: bool, generation: impl FnOnce(&str) -> Option<u32>) {
    if anchor.observe(pads, valid, generation) {
        hub_focus(bp, &anchor.device.row_key(), Some(HubBookmark {
            row_index: None, scroll: anchor.scroll, scroll_target: anchor.scroll_target,
        }));
    } else {
        // A removed/replaced device cannot inherit the old row index or scroll.
        hub_focus(bp, gap18_inventory::ADD, None);
    }
    apply_controller_calibration_transition(bp);
}

fn open_device_detail(bp: &mut BigPicture, ctx: &egui::Context, endpoint: &pad_details::DetailEndpoint,
    source: &DetailSourceStamp, scope: Option<pad_details::DevicePreferenceScope>) {
    if !controller_calibration_scope(bp) || bp.settings.gap18_advanced_parent.is_some()
        || bp.settings.controller_calibration_parent.is_some() || bp.settings.controller_hub.is_some()
        || bp.settings.input_test.is_some()
    {
        return;
    }
    let snapshot = client::poll_controllers();
    let Some(pad) = endpoint.resolve(&snapshot.controllers).filter(|pad| source.current(pad) || source.fallback_current(pad)) else {
        bp.settings.controller_cache = None;
        focus_device_detail(bp, if native_source_required() { gap18_inventory::ADD } else { "ctrl-refresh" }, None);
        ctx.request_repaint();
        return;
    };
    let Some(instance) = pad_details::ControllerInstance::current(&snapshot.controllers, pad) else { return; };
    if begin_device_details(bp, instance, &snapshot) {
        remember_device_return(bp, ctx, &snapshot.controllers);
        let visit = DeviceDetailVisit {
            endpoint: endpoint.clone(),
            source: source.clone(),
            name: pad_details::controller_label(pad),
            lost: false,
            scope,
            nonce: next_device_visit(),
        };
        pad_details::reconcile_device_preferences(ctx, scope, &snapshot.controllers);
        // A new detail visit cannot claim the earlier visit's ticket,
        // including when they selected the same physical descriptor.
        retire_device_pulse(ctx);
        ctx.data_mut(|data| {
            data.remove::<AliasDraft>(alias_draft_id());
            data.insert_temp(device_detail_visit_id(), visit);
        });
        ctx.request_repaint();
    }
}

fn visit_matches_hub(hub: &ControllerHub, visit: &DeviceDetailVisit) -> bool {
    hub.pane == HubPane::Details
        && hub.device.as_ref().is_some_and(|device| device.row_key() == visit.endpoint.card_key())
}

fn device_detail_is_live(bp: &BigPicture, ctx: &egui::Context, owner: &DeviceDetailVisit) -> bool {
    // A newly opened generic Tests panel never owns an old persisted
    // context visit. The live Details hub must have this exact endpoint.
    bp.settings.controller_calibration_parent.is_none()
        && bp.settings.controller_hub.as_ref().is_some_and(|hub| visit_matches_hub(hub, owner))
        && !owner.lost && controller_calibration_scope(bp)
        && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
        && bp.settings.gap18_advanced_parent.is_none() && bp.settings.input_test.is_none()
        && device_detail_visit(ctx).as_ref() == Some(owner)
        && owner.resolve_current(&client::poll_controllers().controllers).is_some()
}

fn retain_selected_detail_visit(bp: &mut BigPicture, ctx: &egui::Context,
    panel: Option<ControllerPanel>, scope: Option<pad_details::DevicePreferenceScope>) {
    let Some(mut visit) = device_detail_visit(ctx) else { return; };
    let selected = panel == Some(ControllerPanel::Tests)
        && bp.settings.controller_calibration_parent.as_ref()
            .and_then(|parent| parent.return_hub.as_ref())
            .is_some_and(|hub| visit_matches_hub(hub, &visit));
    if selected && visit.scope == scope {
        return;
    }
    retire_device_pulse(ctx);
    if let Some(reader) = bp.settings.controller_calibration_parent.as_mut().and_then(|p| p.stick_readback.take())
        && bp.focus.current.is_some_and(|id| reader.painted.contains(&Some(id))) {
        focus_device_detail(bp, CONTROLLER_CALIBRATION_BACK, Some(0));
    }
    if selected {
        visit.lost = true;
        if let Some(device) = bp.settings.controller_calibration_parent.as_mut()
            .and_then(|parent| parent.return_hub.as_mut()).and_then(|hub| hub.device.as_mut()) {
            device.retire();
        }
        ctx.data_mut(|data| {
            data.insert_temp(device_detail_visit_id(), visit);
            data.remove::<AliasDraft>(alias_draft_id());
        });
        return;
    }
    // An orphan from the previous device or generic Tests entry is never
    // a new route. If another selected hub exists, retire the old ambiguous
    // bookmark instead of allowing its same-name target to be substituted.
    if let Some(device) = bp.settings.controller_calibration_parent.as_mut()
        .and_then(|parent| parent.return_hub.as_mut())
        .and_then(|hub| hub.device.as_mut()) {
        device.retire();
    }
    ctx.data_mut(|data| {
        data.remove::<DeviceDetailVisit>(device_detail_visit_id());
        data.remove::<AliasDraft>(alias_draft_id());
    });
}

pub(super) fn controller_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, steam_skin: bool) -> Vec<Row> {
    if steam_skin && let Some(hub) = &bp.settings.controller_hub {
        pad_details::retire_order_view();
        if hub.pane == HubPane::Details {
            return device_detail_rows(bp, f, ctx);
        }
        return hub_rows(hub.profile, hub.pane, hub.template, &client::controller_settings());
    }
    let panel = current_controller_panel(bp);
    let mut return_snapshot = None;
    // The first root paint after a real child Back is the point where the
    // inventory can verify the connection again and register its actual ID.
    // Do not restore into a category/skin reset without the explicit marker.
    if steam_skin && bp.settings.controller_calibration_parent.is_none()
        && let Some(mut anchor) = take_device_return_anchor(ctx)
    {
        let marker = bp.settings.rows_paused;
        if controller_calibration_scope(bp) && (marker == Some(controller_calibration_row_id(&anchor.device.row_key()))
            || marker == Some(controller_calibration_row_id(gap18_inventory::ADD)))
        {
            let snapshot = client::poll_controllers();
            let valid = device_detail_visit(ctx).is_none_or(|visit| !visit.lost
                && visit.scope == preference_scope(f)
                && detail_return_key(&visit, &snapshot.controllers) == visit.endpoint.card_key());
            restore_live_device_anchor(bp, &mut anchor, &snapshot.controllers, valid,
                client::ActionSetSummary::input_action_device_generation);
            bp.settings.controller_cache = Some((Instant::now(), snapshot.clone()));
            return_snapshot = Some(snapshot);
        }
    }
    if steam_skin {
        retain_selected_detail_visit(bp, ctx, panel, preference_scope(f));
    }
    if let Some(panel) = panel {
        pad_details::retire_order_view();
        return controller_panel_rows(bp, ctx, panel);
    }
    let devices = return_snapshot.unwrap_or_else(|| bp.settings.observe_controllers(bp.pads, ctx).0.clone());
    pad_details::reconcile_device_preferences(ctx, preference_scope(f), &devices.controllers);
    let owner = (!f.app.exiting).then(|| preference_scope(f)).flatten();
    let rows = controller_root_rows(bp, ctx, steam_skin, &f.app.prefs, &client::controller_settings(), &devices, owner);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let rows = {
        let mut rows = rows;
        pad_test::odin_game::insert(bp, f, ctx, &mut rows);
        rows
    };
    rows
}

fn held_repeat_row(raw: u8) -> Row {
    let repeat = crate::bigpicture::input::effective_repeat_level(raw);
    choice(
        "ctrl-repeat",
        t!("Held button repeat"),
        t!("How fast the selection moves while you hold a direction."),
        speed_name(repeat).to_string(),
        repeat == 0,
        repeat == 2,
        menu_step((0u8..3).map(speed_name), Some(repeat as usize), |_, f, _, change| {
            let stored = &mut f.app.prefs.bigpicture_repeat;
            let current = crate::bigpicture::input::effective_repeat_level(*stored) as usize;
            // Merely displaying the fallback, a cancelled or invalid pick,
            // and a directional boundary are not preference migrations.
            match change {
                ChoiceChange::Pick(i) if i < 3 => *stored = i as u8,
                ChoiceChange::Step(delta) if delta != 0 => {
                    let next = change.index(3, current);
                    if next != current { *stored = next as u8; }
                }
                _ => {}
            }
        }),
    )
}

// Keep presentation independent of hardware discovery. Both skins build the
// same actionable rows from one observed snapshot, including when no pad is attached.
fn controller_root_rows(bp: &mut BigPicture, ctx: &egui::Context, steam_skin: bool,
    p: &crate::app::Prefs, cfg: &client::ControllerSettings, devices: &client::DetectionSnapshot,
    owner: Option<pad_details::DevicePreferenceScope>,
) -> Vec<Row> {
    let qam_return = take_qam_reorder_focus(ctx);
    let previous = pad_details::current_order_view();
    if qam_return {
        pad_details::retire_order_view();
        if steam_skin {
            // QAM targets this actual Advanced visit; never reopen an old ticket.
            gap18_inventory::enter(bp);
        }
    }
    let scope = order_scope_for_owner(bp, ctx, owner);
    // When this Settings visit can own reordering, consult the published
    // roster even when the display cache still shows fewer than two eligible
    // controllers. Otherwise a newly addressable second pad can remain
    // falsely unavailable until the slower inventory cache catches up.
    // Read the existing passive publisher; do not force a hardware rescan.
    let latest = scope.as_ref().map(|_| client::poll_controllers());
    let devices = latest.as_ref().unwrap_or(devices);
    let (swap, stick) = (p.bigpicture_swap_ab, p.bigpicture_stick.min(2));
    let hints = p.bigpicture_hints;
    let cal = cfg.calibration.clamped();
    let mut out = vec![
        Row::Info {
            label: t!("Controllers connected").to_string(),
            value: if steam_skin {
                pad_details::inventory_devices(&devices.controllers).count()
            } else {
                bp.pads.max(devices.controllers.len())
            }.to_string(),
        },
        controller_refresh_row(),
        choice(
            "ctrl-hints",
            t!("Button hints"),
            "",
            hints.label().into(),
            hints == ButtonHintMode::Auto,
            hints == ButtonHintMode::Keyboard,
            menu_step(ButtonHintMode::ALL.map(ButtonHintMode::label), ButtonHintMode::ALL.iter().position(|m| *m == hints), |_, f, _, change| {
                f.app.prefs.bigpicture_hints = match change {
                    ChoiceChange::Step(delta) => step_button_hints(f.app.prefs.bigpicture_hints, delta),
                    ChoiceChange::Pick(i) => ButtonHintMode::ALL[i],
                };
            }),
        ),
        toggle(
            "ctrl-swap-ab",
            t!("Swap A and B"),
            t!("For controllers that have A and B the other way round."),
            swap,
            act(|_, f, _| f.app.prefs.bigpicture_swap_ab = !f.app.prefs.bigpicture_swap_ab),
        ),
        held_repeat_row(p.bigpicture_repeat),
        choice(
            "ctrl-stick",
            t!("Stick sensitivity"),
            t!("How little you need to push the stick to move the selection."),
            level_name(stick).to_string(),
            stick == 0,
            stick == 2,
            menu_step((0u8..3).map(level_name), Some(stick as usize), |_, f, _, change| {
                let cur = f.app.prefs.bigpicture_stick.min(2) as usize;
                f.app.prefs.bigpicture_stick = change.index(3, cur) as u8;
            }),
        ),
        controller_toggle("ctrl-fam-xbox", t!("Enable Steam Input for Xbox controllers"), cfg.families.xbox, |c| &mut c.families.xbox),
        controller_toggle("ctrl-fam-ps", t!("Enable Steam Input for PlayStation controllers"), cfg.families.playstation, |c| &mut c.families.playstation),
        controller_toggle("ctrl-fam-switch", t!("Enable Steam Input for Switch Pro controllers"), cfg.families.switch_pro, |c| &mut c.families.switch_pro),
        controller_toggle("ctrl-fam-generic", t!("Enable Steam Input for generic controllers"), cfg.families.generic, |c| &mut c.families.generic),
        controller_toggle("ctrl-rumble", t!("Controller vibration (rumble)"), cal.rumble_enabled, |c| &mut c.calibration.rumble_enabled),
        toggle(
            "ctrl-osk-haptics",
            t!("Keyboard touchpad haptics"),
            t!("Subtle vibration when moving across on-screen keyboard keys with touchpads."),
            p.osk_touchpad_haptics,
            act(|_, f, _| f.app.prefs.osk_touchpad_haptics = !f.app.prefs.osk_touchpad_haptics),
        ),
        controller_toggle("ctrl-gyro", t!("Enable gyroscope & motion sensors"), cal.gyro_enabled, |c| &mut c.calibration.gyro_enabled),
    ];
    if steam_skin {
        out.extend(advanced_idle_timeout_readout(bp.settings.gap18_advanced_parent.is_some(), i18n::language()));
    }
    if !bp.in_game() {
        out.insert(2, pad_details::shortcuts(ctx, swap));
    }
    pad_test::ProbeAddress::reconcile(ctx, &devices.controllers);
    if !steam_skin {
        // Keep the legacy skin's real input tools. Steam uses the selected
        // controller's single calibration/test route instead of a second list.
        let mut tests = pad_test::rows(bp, devices);
        pad_test::annotate_test_rows(ctx, &mut tests);
        out.splice(2..2, tests);
    }

    if cal.gyro_enabled {
        let g_step = (cal.gyro_sensitivity * 4.0).round().clamp(1.0, 16.0) as usize;
        out.push(choice(
            "ctrl-gyro-sens",
            t!("Gyro sensitivity"),
            "",
            format!("{:.2}×", cal.gyro_sensitivity),
            g_step <= 1,
            g_step >= 16,
            step_act(|_, f, ctx, delta| {
                let before = client::controller_settings();
                let mut c = before.clone();
                let cur = (c.calibration.clamped().gyro_sensitivity * 4.0)
                    .round().clamp(1.0, 16.0) as usize - 1;
                let next = step_index(16, cur, delta, delta > 1) + 1;
                c.calibration.gyro_sensitivity = next as f32 / 4.0;
                commit_controller_row(f, ctx, &before, c, || true);
            }),
        ));
    }
    out.extend([
        controller_toggle("ctrl-nintendo", t!("Use Nintendo button layout"), cal.nintendo_layout, |c| &mut c.calibration.nintendo_layout),
        deadzone("ctrl-ldz", t!("Left stick deadzone"), cal.left_deadzone, |c| &mut c.left_deadzone),
        deadzone("ctrl-rdz", t!("Right stick deadzone"), cal.right_deadzone, |c| &mut c.right_deadzone),
        deadzone("ctrl-trig", t!("Trigger threshold"), cal.trigger_threshold, |c| &mut c.trigger_threshold),
        pad_details::stick_curve_row(true),
        pad_details::stick_curve_row(false),
        pad_details::trigger_threshold_row(true, false),
        pad_details::trigger_threshold_row(true, true),
        pad_details::trigger_threshold_row(false, false),
        pad_details::trigger_threshold_row(false, true),
    ]);
    // This is an explicit root Settings choice, not a per-game layout edit.
    if steam_skin && !bp.in_game() {
        out.extend([pad_details::trigger_mode_row(bp, true), pad_details::trigger_mode_row(bp, false)]);
    }
    out.extend([pad_details::rumble_intensity_row(), pad_details::ui_haptics_row()]);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let global_target = game_input::effective_global_target();
        let targets = client::pads::emulation::EmulatedDevice::ARMADA_IP_TARGETS;
        let target_idx = targets.iter().position(|d| *d == global_target).unwrap_or(0);
        let target_note = game_input::target_capability_summary(global_target);
        out.push(choice(
            "ctrl-global-virtual-target",
            t!("Default virtual controller target"),
            &target_note,
            global_target.label().to_string(),
            target_idx == 0,
            target_idx + 1 >= targets.len(),
            menu_step(targets.map(client::pads::emulation::EmulatedDevice::label), Some(target_idx), |bp, f, ctx, change| {
                let cur = game_input::effective_global_target();
                let targets = client::pads::emulation::EmulatedDevice::ARMADA_IP_TARGETS;
                let idx = targets.iter().position(|d| *d == cur).unwrap_or(0);
                let next = targets[change.index(targets.len(), idx)];
                let result = game_input::set_global_target(next);
                if next != cur && result.is_ok() { refresh_controller_inventory(bp, ctx); }
                f.actions.extend(controller_save_notice(result));
            }),
        ));
        let face_layout = game_input::global_face_layout();
        let is_nintendo = face_layout == client::pads::emulation::FaceButtonLayout::NintendoABXY;
        out.push(choice(
            "ctrl-global-face-layout",
            t!("Global face button layout"),
            t!("Default virtual controller face button labels (Xbox ABXY vs Nintendo BAYX)."),
            game_input::face_layout_label(face_layout).to_string(),
            !is_nintendo,
            is_nintendo,
            menu_step([
                game_input::face_layout_label(client::pads::emulation::FaceButtonLayout::XboxABXY),
                game_input::face_layout_label(client::pads::emulation::FaceButtonLayout::NintendoABXY),
            ], Some(is_nintendo as usize), |_, f, _, change| {
                let cur = game_input::global_face_layout();
                let layouts = [
                    client::pads::emulation::FaceButtonLayout::XboxABXY,
                    client::pads::emulation::FaceButtonLayout::NintendoABXY,
                ];
                let idx = layouts.iter().position(|l| *l == cur).unwrap_or(0);
                let next = layouts[change.index(layouts.len(), idx)];
                f.actions.extend(controller_save_notice(game_input::set_global_face_layout(next)));
            }),
        ));
    }
    let slots = pad_details::reconcile_controller_slots(&devices.controllers);
    let order_view = if let Some(scope) = scope.filter(|_| latest.is_some() && slots.len() >= 2) {
        let neutral = order_neutral(bp, ctx, &devices.controllers);
        pad_details::present_order_view(scope, &devices.controllers, ctx.cumulative_frame_nr(), neutral)
    } else {
        pad_details::retire_order_view();
        None
    };
    if let Some(old) = previous.as_ref().filter(|old| order_view.as_ref().is_none_or(|next| !next.same_presentation(old))) {
        let picker = bp.settings.listed_dropdown.opened.as_ref()
            .filter(|(origin, _)| origin.section == CONTROLLER && old.owns_focus(origin.row)).map(|(origin, _)| origin.row);
        if picker.is_some() { let _ = bp.settings.listed_dropdown.close(ctx); }
        let focused = picker.or(bp.focus.current.filter(|id| old.owns_focus(*id)));
        if let Some(id) = focused {
            let key = order_view.as_ref().and_then(|new| new.focus_remap(old, id));
            let target = controller_calibration_row_id(key.as_deref().unwrap_or("ctrl-refresh"));
            bp.focus.take_press();
            bp.settings.pending_step = None;
            bp.focus.redirect_direction(target);
            bp.settings.last_focus = Some(target);
        }
    }
    if qam_return {
        let key = order_view.as_ref().and_then(pad_details::OrderView::first_key);
        let id = controller_calibration_row_id(key.as_deref().unwrap_or("ctrl-refresh"));
        bp.focus.take_press();
        bp.settings.pending_step = None;
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(id);
        bp.settings.rows_paused = None;
    }
    if order_view.as_ref().is_some_and(|view| !view.ready()) {
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }
    let mut order_rows = order_view.as_ref().map_or_else(Vec::new, |view|
        (0..view.slot_count()).filter_map(|index| pad_details::controller_order_row(view, index)).collect());
    if order_rows.is_empty() {
        order_rows.push(if slots.len() < 2 { reorder_unavailable() } else { Row::Info {
            label: t!("Reorder controllers").into(), value: t!("Not verified").into(),
        }});
    }
    if !steam_skin && slots.len() < 2 {
        out.splice(2..2, order_rows);
    } else {
        out.extend(order_rows);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !steam_skin || bp.settings.gap18_advanced_parent.is_some() {
        let diagnostics = odin_diagnostic_rows(bp, devices, ctx);
        if !diagnostics.is_empty() {
            out.push(Row::Info { label: t!("Controller diagnostics").into(), value: String::new() });
            out.extend(diagnostics);
        }
    }
    out.extend(pad_details::back_paddle_rows());
    out.extend(calibration_reset_rows(bp, ctx, CalibrationResetTarget::Global, cfg));
    // A detected controller belongs to the connected inventory, not below the
    // global reset/desktop rows. Preserve the original capability-bound action.
    if steam_skin {
        let pads = &devices.controllers;
        let cards = personalized_inventory_cards(ctx, pads).into_iter().chain(gap18_inventory::root_actions());
        out.splice(2..2, cards);
        return out;
    }

    let mut device_cards = Vec::new();
    for (index, pad) in devices.controllers.iter().enumerate() {
        if steam_skin && controller_calibration_scope(bp) {
            let label = format!("#{} · {}", index + 1, pad_details::controller_label(pad));
            device_cards.push(match pad_details::DetailEndpoint::select(&devices.controllers, pad) {
                Some(endpoint) => {
                    let source = DetailSourceStamp::capture(pad);
                    panel_button(&endpoint.card_key(), icons::CONTROLLER, &label,
                        act(move |bp, f, ctx| open_device_detail(bp, ctx, &endpoint, &source, preference_scope(f))))
                },
                None => Row::Info {
                    label,
                    value: if pad_details::indexed_detail_backend(pad) {
                        t!("Read only")
                    } else {
                        t!("Input unavailable")
                    }.into(),
                },
            });
            continue;
        }
        device_cards.push(pad_details::device(ctx, index, &devices.controllers, &cfg.families));
        if cal.rumble_enabled && pad_details::addressable(&devices.controllers, pad)
            && client::pads::haptics::diagnostic_pulse_allowed(pad) {
            let address = pad_test::ProbeAddress::from(pad);
            device_cards.push(Row::Button {
                key: format!("ctrl-rumble-{}", pad.id),
                icon: icons::CONTROLLER,
                label: address.annotate(ctx, t!("Test vibration: {controller}", controller = format!("#{} · {}", index + 1, pad_details::controller_label(pad)))),
                danger: false,
                checked: false,
                act: act(move |_, _, ctx| { address.request(ctx); }),
            });
        }
    }
    out.extend(device_cards);
    out
}

const ALIAS_EDIT: &str = "ctrl-detail-alias-edit";
pub(super) const ALIAS_FIELD: &str = "ctrl-detail-alias-field";
const ALIAS_SAVE: &str = "ctrl-detail-alias-save";
const ALIAS_CANCEL: &str = "ctrl-detail-alias-cancel";
const ALIAS_CLEAR: &str = "ctrl-detail-alias-clear";
const ALIAS_MAX_CHARS: usize = 80;

#[derive(Clone)]
struct AliasDraft {
    visit: DeviceDetailVisit,
    target: pad_details::DevicePreferenceTarget,
    text: String,
    keyboard: Option<std::sync::Arc<std::sync::Mutex<crate::bigpicture::osk::OskState>>>,
}

fn alias_draft_id() -> Id { Id::unique("bp-controller-alias-draft") }

/// Exact source provenance is independent of the existing ConnectionKind
/// used by controller identity/binding. On Odin the reported bus or name
/// alone never proves a physical connection.
fn origin_label(origin: client::pads::transport_origin::TransportOrigin) -> &'static str {
    use client::pads::transport_origin::TransportOrigin::*;
    match origin {
        Virtual => t!("Virtual"),
        Usb => "USB",
        Bluetooth => t!("Bluetooth"),
        Unknown => t!("Unknown"),
    }
}

pub(super) fn inventory_transport_label(pad: &client::DetectedController) -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        return origin_label(pad.observed_transport_origin());
    }
    // Preserve the established non-Odin presentation.
    use client::ConnectionKind::*;
    match (pad.backend, pad.connection) {
        ("evdev" | "js", Wired) => "USB",
        ("evdev" | "js", Wireless) => t!("Bluetooth"),
        (_, Wired) => t!("Wired"),
        (_, Wireless) => t!("Wireless"),
        (_, Unknown) => t!("Unknown"),
    }
}

/// Resolve paint metadata by the very same qualified identity used by the
/// actual card and its callback. No name matching, extra polling or stale
/// separately cached transport survives a replacement/reconnect.
pub(super) fn inventory_transport_for_key(
    pads: &[client::DetectedController], key: &str,
) -> Option<&'static str> {
    let mut candidates = pad_details::inventory_devices(pads).filter(|pad| {
        pad_details::ControllerInstance::current(pads, pad)
            .is_some_and(|instance| instance.row_key() == key)
            && pad_details::DetailEndpoint::select(pads, pad).is_some()
    });
    let pad = candidates.next()?;
    if candidates.next().is_some() { return None; }
    Some(inventory_transport_label(pad))
}

#[cfg(test)]
#[test]
fn w49_inventory_transport_uses_observed_bus_not_names_or_old_keys() {
    use client::ConnectionKind::*;
    let pad = |id: &str, backend: &'static str, connection| client::DetectedController {
        id: id.into(), name: "Xbox 360 Controller".into(),
        family: client::ControllerFamily::Generic, vendor_id: 0x045e, product_id: 0x028e,
        connection, slot: None, battery_percent: None, backend, has_rumble: false,
        has_gyro: false, live: client::pads::LiveInput::default(),
    };
    let usb = pad("synthetic-usb", "evdev", Wired);
    let bt = pad("synthetic-bt", "js", Wireless);
    let generic = pad("synthetic-sdl", "SDL3", Wired);
    let wireless = pad("synthetic-wireless", "SDL3", Wireless);
    let unknown = pad("synthetic-unknown", "SDL3", Unknown);
    let pads = vec![usb.clone(), bt.clone(), generic.clone(), wireless.clone(), unknown.clone()];
    for (device, expected) in [(&usb, "USB"), (&bt, t!("Bluetooth")),
        (&generic, t!("Wired")), (&wireless,t!("Wireless")), (&unknown,t!("Unknown"))] {
        // Odin fixtures have no live sysfs provenance. A synthetic USB
        // bustype/name can no longer establish USB, Bluetooth or Virtual.
        let displayed = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            t!("Unknown")
        } else { expected };
        assert_eq!(inventory_transport_label(device), displayed);
        let key = pad_details::ControllerInstance::current(&pads, device).expect("addressable synthetic pad").row_key();
        assert_eq!(inventory_transport_for_key(&pads, &key), Some(displayed));
        assert_eq!(inventory_transport_for_key(&[], &key), None);
    }
    let old = pad_details::ControllerInstance::current(&pads, &usb).unwrap().row_key();
    let replacement = pad("synthetic-usb", "evdev", Wireless);
    assert_eq!(inventory_transport_for_key(&[replacement], &old), None);
    use client::pads::transport_origin::TransportOrigin;
    assert_eq!(origin_label(TransportOrigin::Virtual), t!("Virtual"));
    assert_eq!(origin_label(TransportOrigin::Usb), "USB");
    assert_eq!(origin_label(TransportOrigin::Bluetooth), t!("Bluetooth"));
    assert_eq!(origin_label(TransportOrigin::Unknown), t!("Unknown"));
}

// Allocate display-only ordinals once per snapshot. Preserve distinct literal
// names (including ones that already look numbered), and never display the
// internal endpoint token or use a player slot/visible row index as identity.
fn disambiguate_inventory_labels(labels: &mut [String], source_order: &[(&str, &str)]) {
    use std::collections::{BTreeMap, BTreeSet};
    let mut occupied: BTreeSet<_> = labels.iter().cloned().collect();
    let literal_ordinals: BTreeSet<_> = labels.iter().filter_map(|label| {
        let (prefix, _) = label.strip_prefix('#')?.split_once(" · ")?;
        prefix.parse::<usize>().ok().filter(|n| n.to_string() == prefix)
    }).collect();
    let mut groups = BTreeMap::<String, Vec<usize>>::new();
    for (index, label) in labels.iter().enumerate() {
        groups.entry(label.clone()).or_default().push(index);
    }
    for (label, mut indices) in groups.into_iter().filter(|(_, indices)| indices.len() > 1) {
        // Ties are not distinct addressable endpoints. They still get separate
        // captions, but the card's existing guard keeps them non-interactive.
        indices.sort_by_key(|&index| source_order[index]);
        let mut ordinal = 0usize;
        for index in indices {
            loop {
                ordinal += 1;
                if literal_ordinals.contains(&ordinal) { continue; }
                let candidate = format!("#{ordinal} · {label}");
                if occupied.insert(candidate.clone()) {
                    labels[index] = candidate;
                    break;
                }
            }
        }
    }
}

pub(super) fn personalized_inventory_labels<'a>(
    ctx: &Context, pads: &'a [client::DetectedController],
) -> Vec<(&'a client::DetectedController, String)> {
    let inventory: Vec<_> = pad_details::inventory_devices(pads).collect();
    let mut labels: Vec<_> = inventory.iter().map(|pad| pad_details::personalized_label(ctx, pad, pads)).collect();
    let source_order: Vec<_> = inventory.iter().map(|pad| (pad.backend, pad.id.as_str())).collect();
    disambiguate_inventory_labels(&mut labels, &source_order);
    inventory.into_iter().zip(labels).collect()
}

pub(super) fn personalized_inventory_cards(ctx: &Context, pads: &[client::DetectedController]) -> Vec<Row> {
    personalized_inventory_labels(ctx, pads).into_iter()
        .map(|(pad, label)| personalized_inventory_card(pad, pads, label)).collect()
}

fn personalized_inventory_card(pad: &client::DetectedController, pads: &[client::DetectedController], label: String) -> Row {
    let Some(endpoint) = pad_details::DetailEndpoint::select(pads, pad) else {
        return Row::Info { label, value: t!("Input unavailable").into() };
    };
    let Some(instance) = pad_details::ControllerInstance::current(pads, pad) else {
        return Row::Info { label, value: t!("Input unavailable").into() };
    };
    let source = DetailSourceStamp::capture(pad);
    if native_source_required() && !source.proven() && !source.fallback_current(pad) {
        return Row::Info { label, value: t!("Input unavailable").into() };
    }
    panel_button(&instance.row_key(), icons::CONTROLLER, &label, act(move |bp, f, ctx| {
        open_device_detail(bp, ctx, &endpoint, &source, preference_scope(f));
    }))
}

fn alias_authorized(bp: &BigPicture, f: &Frame, ctx: &egui::Context, visit: &DeviceDetailVisit,
    target: &pad_details::DevicePreferenceTarget) -> Option<pad_details::DevicePreferenceScope> {
    let scope = preference_scope(f)?;
    if visit.scope != Some(scope) || !device_detail_is_live(bp, ctx, visit) { return None; }
    let live = client::poll_controllers();
    let pad = visit.resolve_current(&live.controllers)?;
    pad_details::reconcile_device_preferences(ctx, Some(scope), &live.controllers);
    (pad_details::scoped_preference_target(ctx, pad, &live.controllers).as_ref() == Some(target)).then_some(scope)
}

fn edit_pref(bp: &BigPicture, f: &mut Frame, ctx: &egui::Context, visit: &DeviceDetailVisit,
    target: &pad_details::DevicePreferenceTarget, change: impl FnOnce(&mut pad_details::DevicePreference)) -> bool {
    let Some(scope) = alias_authorized(bp, f, ctx, visit, target) else {
        f.actions.push(Action::Toast(t!("Controller or account changed. Open its details again.").into()));
        return false;
    };
    match pad_details::update_device_preference(ctx, scope, target, change) {
        Ok(()) => true,
        Err(_) => {
            f.actions.push(Action::Toast(t!("Could not save controller preference. The previous setting is still active.").into()));
            false
        }
    }
}

fn new_alias_keyboard() -> std::sync::Arc<std::sync::Mutex<crate::bigpicture::osk::OskState>> {
    let mut state = crate::bigpicture::osk::OskState::local_draft();
    state.configure_private_field_pinyin(true, i18n::language() == i18n::Lang::SimplifiedChinese);
    std::sync::Arc::new(std::sync::Mutex::new(state))
}

fn personalization_rows(owner: &DeviceDetailVisit, target: pad_details::DevicePreferenceTarget,
    pref: pad_details::DevicePreference) -> Vec<Row> {
    let initial = pref.alias.clone();
    let bound = owner.clone();
    let edit_target = target.clone();
    let mut rows = vec![
        Row::Info {
            label: t!("Controller preference").into(),
            value: if matches!(&target, pad_details::DevicePreferenceTarget::Durable(_)) {
                t!("Saved for this account and controller")
            } else { t!("Current connection only; no unique hardware identity") }.into(),
        },
        panel_button(ALIAS_EDIT, icons::CONTROLLER, t!("Edit controller alias"), act(move |bp, f, ctx| {
            if alias_authorized(bp, f, ctx, &bound, &edit_target).is_some() {
                let draft = AliasDraft { visit: bound, target: edit_target, text: initial, keyboard: Some(new_alias_keyboard()) };
                ctx.data_mut(|data| data.insert_temp(alias_draft_id(), draft));
                focus_device_detail(bp, ALIAS_FIELD, None);
                ctx.request_repaint();
            }
        })),
    ];
    if !pref.alias.is_empty() {
        let bound = owner.clone();
        let clear_target = target.clone();
        rows.push(panel_button(ALIAS_CLEAR, icons::RESTORE, t!("Clear controller alias"), act(move |bp, f, ctx| {
            if edit_pref(bp, f, ctx, &bound, &clear_target, |p| p.alias.clear()) {
                focus_device_detail(bp, ALIAS_EDIT, None);
            }
        })));
    }
    let bound = owner.clone();
    rows.push(toggle("ctrl-detail-identify-allowed", t!("Allow identification vibration"),
        t!("Also requires the global rumble setting and this controller's capability."), pref.allow_identify,
        act(move |bp, f, ctx| {
            if edit_pref(bp, f, ctx, &bound, &target, |p| p.allow_identify = !p.allow_identify)
                && !pad_details::device_preference(ctx, &target).is_some_and(|p| p.allow_identify)
            {
                retire_device_pulse(ctx);
            }
        })));
    rows
}

fn cancel_alias_edit(bp: &mut BigPicture, ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<AliasDraft>(alias_draft_id()));
    focus_device_detail(bp, ALIAS_EDIT, None);
    ctx.request_repaint();
}

fn alias_editor_rows(owner: &DeviceDetailVisit, target: pad_details::DevicePreferenceTarget, draft: &AliasDraft) -> Vec<Row> {
    let owner = owner.clone();
    let edit_visit = owner.clone();
    let edit_target = target.clone();
    let save_visit = owner.clone();
    let save_target = target.clone();
    let value = draft.text.clone();
    vec![
        Row::Info { label: t!("Controller alias").into(), value: t!("Choose a name for this controller in Aurora only.").into() },
        panel_button(ALIAS_FIELD, "", &value, act(move |bp, f, ctx| {
            if alias_authorized(bp, f, ctx, &edit_visit, &edit_target).is_none() { return; }
            ctx.data_mut(|data| {
                if let Some(mut draft) = data.get_temp::<AliasDraft>(alias_draft_id()) {
                    if draft.visit == edit_visit && draft.target == edit_target {
                        draft.keyboard = Some(new_alias_keyboard());
                        data.insert_temp(alias_draft_id(), draft);
                    }
                }
            });
            focus_device_detail(bp, ALIAS_FIELD, None);
            ctx.request_repaint();
        })),
        panel_button(ALIAS_SAVE, icons::CHECK, t!("Save"), act(move |bp, f, ctx| {
            let draft = ctx.data(|data| data.get_temp::<AliasDraft>(alias_draft_id()));
            if let Some(draft) = draft.filter(|d| d.visit == save_visit && d.target == save_target && d.keyboard.is_none()) {
                if edit_pref(bp, f, ctx, &save_visit, &save_target, |p| p.set_alias(&draft.text)) {
                    ctx.data_mut(|data| data.remove::<AliasDraft>(alias_draft_id()));
                    focus_device_detail(bp, ALIAS_EDIT, None);
                }
            }
        })),
        panel_button(ALIAS_CANCEL, icons::CARET_LEFT, t!("Cancel"), act(|bp, _, ctx| {
            cancel_alias_edit(bp, ctx);
        })),
    ]
}

pub(super) fn alias_field_state(ctx: &egui::Context) -> Option<(String, bool, usize, bool)> {
    let draft = ctx.data(|data| data.get_temp::<AliasDraft>(alias_draft_id()))?;
    let (active, caret, selected) = draft.keyboard.as_ref().map_or((false, draft.text.chars().count(), false), |keyboard| {
        let state = keyboard.lock().unwrap_or_else(|e| e.into_inner());
        (true, state.caret, state.selected_all)
    });
    Some((draft.text, active, caret, selected))
}

pub(super) fn alias_keyboard_input(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) -> Option<crate::bigpicture::osk::OskInput> {
    let draft = ctx.data(|data| data.get_temp::<AliasDraft>(alias_draft_id()))?;
    if draft.keyboard.is_none() || alias_authorized(bp, f, ctx, &draft.visit, &draft.target).is_none() { return None; }
    let nav = crate::bigpicture::osk::OskInput {
        dir: bp.focus.last_dir, confirm: bp.focus.take_press(),
        x: f.x, y: f.y, lt: f.lt, rt: f.rt, lb: f.lb, rb: f.rb, ..Default::default()
    };
    bp.focus.pause_frame();
    Some(nav)
}

pub(super) fn draw_alias_keyboard(bp: &mut BigPicture, ui: &egui::Ui, f: &mut Frame, nav: crate::bigpicture::osk::OskInput) {
    use crate::bigpicture::osk;
    let Some(mut draft) = ui.ctx().data(|data| data.get_temp::<AliasDraft>(alias_draft_id())) else { return; };
    let Some(keyboard) = draft.keyboard.clone() else { return; };
    if !ui.is_enabled() || alias_authorized(bp, f, ui.ctx(), &draft.visit, &draft.target).is_none() { return; }
    let mut osk_state = keyboard.lock().unwrap_or_else(|e| e.into_inner());
    osk_state.sync_target(controller_calibration_row_id(ALIAS_FIELD), &draft.text);
    osk::edit_alias_physical(&mut osk_state, &mut draft.text, ui.ctx(), ALIAS_MAX_CHARS);
    let close = osk::edit_alias_overlay(
        &mut osk_state, &mut draft.text, ALIAS_MAX_CHARS,
        ui, &f.t, f.s, ui.ctx().content_rect(), f.now, t!("Done"), nav,
    );
    if close {
        draft.keyboard = None;
        focus_device_detail(bp, ALIAS_SAVE, None);
    } else {
        bp.focus.current = Some(controller_calibration_row_id(ALIAS_FIELD));
    }
    ui.ctx().data_mut(|data| data.insert_temp(alias_draft_id(), draft));
    ui.ctx().request_repaint();
}

const DEVICE_BACK: &str = "ctrl-w13-device-back";
const DEVICE_CALIBRATION: &str = "ctrl-w13-device-calibration";

fn details_calibration_entry_supported(visit: Option<&DeviceDetailVisit>, native_reader_required: bool) -> bool {
    // A native endpoint alone is enough for Details, not for the selected
    // calibration test's generation-bound reader. A legacy non-native visit
    // can continue to use its existing selected controller route.
    visit.map_or(!native_reader_required, |owner| owner.can_start_test(native_reader_required))
}

fn begin_device_details(
    bp: &mut BigPicture,
    instance: pad_details::ControllerInstance,
    snapshot: &client::DetectionSnapshot,
) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.controller_hub.is_some()
        || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.gap18_advanced_parent.is_some() || bp.settings.input_test.is_some()
        || instance.index(&snapshot.controllers).is_none()
    {
        return false;
    }
    let root = hub_bookmark(bp);
    bp.settings.controller_hub = Some(ControllerHub {
        profile: HubProfile::default(), pane: HubPane::Details, template: Default::default(),
        root, overview: None, device: Some(instance),
    });
    hub_focus(bp, DEVICE_BACK, None);
    true
}

pub(super) fn open_device_details(bp: &mut BigPicture, ctx: &egui::Context, instance: pad_details::ControllerInstance) {
    if !controller_calibration_scope(bp) || bp.settings.controller_hub.is_some()
        || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.gap18_advanced_parent.is_some() || bp.settings.input_test.is_some()
    {
        return;
    }
    let snapshot = client::poll_controllers();
    if begin_device_details(bp, instance, &snapshot) {
        remember_device_return(bp, ctx, &snapshot.controllers);
    } else {
        bp.settings.controller_cache = None;
        hub_focus(bp, gap18_inventory::ADD, None);
    }
    ctx.request_repaint();
}

#[cfg(test)]
pub(super) fn detail_test_fixture(
    bp: &mut BigPicture, ctx: &egui::Context, snapshot: &client::DetectionSnapshot,
    pad: &client::DetectedController, generation: Option<u32>,
) -> (pad_test::TestRequest, DeviceDetailTestVisit) {
    let endpoint = pad_details::DetailEndpoint::select(&snapshot.controllers, pad).unwrap();
    let instance = pad_details::ControllerInstance::current(&snapshot.controllers, pad).unwrap();
    assert!(begin_device_details(bp, instance, snapshot));
    let owner = DeviceDetailVisit {
        endpoint, source: DetailSourceStamp { generation, native: None, fallback: None, wake: current_wake_epoch() },
        name: pad_details::controller_label(pad), lost: false, scope: None, nonce: next_device_visit(),
    };
    ctx.data_mut(|data| data.insert_temp(device_detail_visit_id(), owner.clone()));
    let visit = DeviceDetailTestVisit { owner, generation };
    (pad_test::TestRequest::for_detail(pad, visit.clone()), visit)
}

fn open_device_calibration(bp: &mut BigPicture) -> bool {
    let Some(hub) = bp.settings.controller_hub.as_ref() else { return false; };
    let present = hub.device.as_ref().is_some_and(|device| {
        bp.settings.controller_cache.as_ref().is_some_and(|(_, snapshot)| {
            device.index(&snapshot.controllers).is_some()
        })
    });
    if hub.pane != HubPane::Details || !present { return false; }
    let Some(hub) = bp.settings.controller_hub.take() else { return false; };
    if open_controller_panel(bp, ControllerPanel::Tests) {
        bp.settings.controller_calibration_parent.as_mut().unwrap().return_hub = Some(hub);
        true
    } else {
        bp.settings.controller_hub = Some(hub);
        false
    }
}

fn restore_device_card(bp: &mut BigPicture, hub: ControllerHub) {
    let key = hub.device.as_ref().and_then(|device| {
        let (_, snapshot) = bp.settings.controller_cache.as_ref()?;
        device.index(&snapshot.controllers)?;
        Some(device.row_key())
    });
    if let Some(key) = key {
        // Snapshot order may change without changing the selected device. The
        // exact controller row ID, not the old index, owns focus restoration.
        hub_focus(bp, &key, Some(HubBookmark { row_index: None, ..hub.root }));
    } else {
        hub_focus(bp, gap18_inventory::ADD, None);
    }
}

fn device_detail_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    // Actual connection snapshot, not the inventory's settled same-count cache.
    let snapshot = client::poll_controllers();
    bp.settings.controller_cache = Some((Instant::now(), snapshot.clone()));
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
    let scope = preference_scope(f);
    pad_details::reconcile_device_preferences(ctx, scope, &snapshot.controllers);
    let mut rows = vec![panel_button(DEVICE_BACK, icons::CARET_LEFT, t!("Back to Controller"),
        act(|bp, _, ctx| {
            if back_hub(bp) && bp.settings.controller_hub.as_ref().is_none_or(|hub| hub.pane != HubPane::Details) {
                retire_device_pulse(ctx);
            }
        }))];
    let Some(index) = bp.settings.controller_hub.as_mut()
        .and_then(|hub| hub.device.as_mut())
        .and_then(|device| device.observe(&snapshot.controllers))
    else {
        retire_device_pulse(ctx);
        observe_device_return(ctx, &snapshot.controllers, false);
        ctx.data_mut(|data| {
            data.remove::<AliasDraft>(alias_draft_id());
            if let Some(mut visit) = data.get_temp::<DeviceDetailVisit>(device_detail_visit_id()) {
                visit.lost = true;
                data.insert_temp(device_detail_visit_id(), visit);
            }
        });
        rows.push(Row::Info {
            label: t!("Controller").into(), value: t!("Input unavailable").into(),
        });
        if bp.focus.current != Some(controller_calibration_row_id(DEVICE_BACK)) {
            hub_focus(bp, DEVICE_BACK, None);
        }
        return rows;
    };
    pad_test::ProbeAddress::reconcile(ctx, &snapshot.controllers);
    let pad = &snapshot.controllers[index];
    let cfg = client::controller_settings();
    let mut visit = device_detail_visit(ctx);
    let observed = visit.as_ref().map_or(!native_source_required(), |owner| owner.scope == scope
        && owner.resolve_current(&snapshot.controllers).is_some_and(|resolved| std::ptr::eq(resolved, pad)));
    let fallback_only = !observed && visit.as_ref().is_some_and(|owner|owner.scope == scope
        && owner.resolve_fallback_test(&snapshot.controllers).is_some_and(|resolved|std::ptr::eq(resolved,pad)));
    if !observe_device_return(ctx, &snapshot.controllers, observed || fallback_only) {
        retire_device_pulse(ctx);
        if let Some(device) = bp.settings.controller_hub.as_mut().and_then(|hub| hub.device.as_mut()) {
            device.retire();
        }
        if let Some(owner) = visit.as_mut() {
            owner.lost = true;
            ctx.data_mut(|data| {
                data.insert_temp(device_detail_visit_id(), owner.clone());
                data.remove::<AliasDraft>(alias_draft_id());
            });
        }
        rows.push(Row::Info { label: visit.as_ref().map(|owner| owner.name.clone())
            .unwrap_or_else(|| t!("Controller").into()), value: t!("Input unavailable").into() });
        focus_device_detail(bp, DEVICE_BACK, Some(0));
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        return rows;
    }
    if let Some(owner)=visit.as_ref().filter(|_|fallback_only) {
        // This connection proves a read-only input sample, not any editing,
        // calibration, haptic or controller configuration authority.
        retire_device_pulse(ctx);
        rows.push(Row::Info{label:t!("Controller").into(),value:owner.name.clone().into()});
        if controller_calibration_scope(bp) {
            let request=pad_test::TestRequest::for_detail(pad,DeviceDetailTestVisit{owner:owner.clone(),generation:None});
            let scope_owner=owner.clone();
            rows.push(panel_button(&owner.endpoint.input_key(),icons::CONTROLLER,t!("Test Device Inputs"),act(move |bp,f,ctx| {
                if scope_owner.scope==preference_scope(f) {
                    pad_test::activate(bp,request,ctx,f.app.prefs.bigpicture_swap_ab,f.app._rt.handle());
                }
            })));
        }
        return rows;
    }
    if let Some(owner) = visit.as_ref() {
        if let (Some(scope), Some(target)) = (scope, pad_details::scoped_preference_target(ctx, pad, &snapshot.controllers)) {
            let pref = pad_details::device_preference(ctx, &target);
            if let Some(draft) = ctx.data(|data| data.get_temp::<AliasDraft>(alias_draft_id())) {
                if draft.visit == *owner && draft.target == target && draft.visit.scope == Some(scope)
                    && bp.focus.current != Some(controller_calibration_row_id(ALIAS_EDIT)) {
                    return alias_editor_rows(owner, target, &draft);
                }
                ctx.data_mut(|data| data.remove::<AliasDraft>(alias_draft_id()));
            }
            if let Some(pref) = pref {
                if !pref.alias.is_empty() {
                    rows.push(Row::Info { label: t!("Controller alias").into(), value: pref.alias.clone() });
                }
                rows.extend(pad_details::steam_device_summary(pad, &cfg.families));
                rows.extend(personalization_rows(owner, target, pref));
            } else {
                rows.extend(pad_details::steam_device_summary(pad, &cfg.families));
                rows.push(Row::Info { label: t!("Controller preference").into(), value: t!("Unknown").into() });
            }
        } else {
            rows.extend(pad_details::steam_device_summary(pad, &cfg.families));
        }
    } else {
        rows.extend(pad_details::steam_device_summary(pad, &cfg.families));
    }
    // This one live target owns every device-calibration row in this paint.
    // The model-key override is not safe for two indistinguishable endpoints.
    let local_calibration = visit.as_ref().filter(|owner| owner.scope.is_some() && !owner.lost)
        .and_then(|_| unique_calibration_target(pad, &snapshot.controllers, current_wake_epoch(),
            client::ActionSetSummary::input_action_device_generation));
    if let Some(pulse_row) = pad_details::identify_pulse_row(ctx, scope, pad, &snapshot.controllers) {
        let address = pad_test::ProbeAddress::from(pad);
        let receipt_is_current = (!native_source_required() && visit.is_none()) || pulse_belongs_to_visit(
            ctx.data(|data| data.get_temp::<u64>(device_pulse_visit_id())), visit.as_ref().map(|owner| owner.nonce));
        let receipt = receipt_is_current.then(|| address.feedback(ctx)).flatten();
        let label = address.annotate(ctx, t!("Test a short vibration pulse").into());
        let owner = visit.clone();
        let instance = bp.settings.controller_hub.as_ref().and_then(|hub| hub.device.clone());
        rows.push(panel_button("ctrl-w13-device-pulse", icons::CONTROLLER, &label,
            act(move |bp, f, ctx| {
                if !controller_calibration_scope(bp) || bp.settings.input_test.is_some()
                    || preference_scope(f) != scope { return; }
                let live = client::poll_controllers();
                let Some(index) = bp.settings.controller_hub.as_ref().filter(|hub| hub.pane == HubPane::Details)
                    .and_then(|hub| hub.device.as_ref()).zip(instance.as_ref())
                    .and_then(|(current, captured)| current.index(&live.controllers)
                        .filter(|i| captured.index(&live.controllers) == Some(*i))) else { return; };
                let pad = &live.controllers[index];
                if let Some(owner) = owner.as_ref() {
                    if owner.scope != preference_scope(f) || !device_detail_is_live(bp, ctx, owner)
                        || !owner.resolve_current(&live.controllers).is_some_and(|endpoint| std::ptr::eq(endpoint, pad))
                    { return; }
                } else if device_detail_visit(ctx).is_some() { return; }
                pad_details::reconcile_device_preferences(ctx, scope, &live.controllers);
                let current = pad_details::identify_pulse_row(ctx, scope, pad, &live.controllers);
                if pulse_row.request_if_current(current, || address.request(ctx)) && let Some(owner) = owner.as_ref() {
                    // Admission returns this exact scoped ticket, even if a
                    // reader completes it before the following repaint.
                    ctx.data_mut(|data| data.insert_temp(device_pulse_visit_id(), owner.nonce));
                }
            })));
        if let Some(result) = receipt {
            rows.push(Row::Info {
                label: t!("Vibration test").into(),
                value: pad_test::ProbeReceipt::Feedback(result).label().into(),
            });
        }
    } else {
        retire_device_pulse(ctx);
        let identify = pad_details::scoped_preference_target(ctx, pad, &snapshot.controllers)
            .and_then(|target| pad_details::device_preference(ctx, &target)).map(|p| p.allow_identify);
        rows.push(Row::Info {
            label: t!("Vibration test").into(),
            value: if !pad.has_rumble || !pad_details::addressable(&snapshot.controllers, pad) {
                pad_test::ProbeReceipt::NoEndpoint.label()
            } else if identify.is_none() {
                t!("Unknown")
            } else if identify == Some(false) {
                t!("Identification vibration is disabled for this controller")
            } else if local_calibration.as_ref().is_some_and(|target|
                !cfg.calibration_for(&target.key).rumble_enabled) {
                t!("Game rumble is disabled")
            } else {
                pad_test::ProbeReceipt::Disabled.label()
            }.into(),
        });
    }
    rows.push(device_game_rumble_row(visit.as_ref().zip(local_calibration.as_ref()), pad.has_rumble, &cfg));
    // The backend has one global ergonomic gain and UI strength, not
    // device-specific controls. Show their independent configured readbacks
    // without presenting a device-owned action for a global mutation.
    rows.extend(pad_details::global_haptics_readout(client::pads::ergonomics().rumble));
    if let Some(owner) = visit.as_ref() {
        rows.extend(device_calibration_preference_rows(bp, ctx, owner, local_calibration.as_ref(), &cfg));
        let input = owner.endpoint.input_key();
        if controller_calibration_scope(bp)
            && owner.resolve_quicktest(&snapshot.controllers).is_some_and(|resolved| std::ptr::eq(resolved, pad)) {
            let owner = owner.clone();
            let request = pad_test::TestRequest::for_detail(pad, DeviceDetailTestVisit {
                owner: owner.clone(),
                generation: if native_source_required() { owner.source.generation }
                    else { client::ActionSetSummary::input_action_device_generation(&pad.id) },
            });
            rows.push(panel_button(&input, icons::CONTROLLER, t!("Test Device Inputs"), act(move |bp, f, ctx| {
                if owner.scope == preference_scope(f) {
                    pad_test::activate(bp, request, ctx, f.app.prefs.bigpicture_swap_ab, f.app._rt.handle());
                }
            })));
        } else if native_source_required() {
            rows.push(Row::Info { label: t!("Test Device Inputs").into(), value: t!("Input unavailable").into() });
        }
    }
    if !details_calibration_entry_supported(visit.as_ref(), native_source_required()) {
        rows.push(Row::Info { label: controller_calibration_title().into(), value: t!("Input unavailable").into() });
    } else {
        rows.push(panel_button(DEVICE_CALIBRATION, icons::CONTROLLER, controller_calibration_title(), {
            let calibration_instance = bp.settings.controller_hub.as_ref().and_then(|hub| hub.device.clone());
            act(move |bp, f, ctx| {
                if !controller_calibration_scope(bp) || bp.settings.input_test.is_some()
                    || preference_scope(f) != scope
                    || !details_calibration_entry_supported(visit.as_ref(), native_source_required()) { return; }
                let live = client::poll_controllers();
                let Some(captured) = calibration_instance.as_ref() else { return; };
                let Some(current) = bp.settings.controller_hub.as_mut().filter(|hub| hub.pane == HubPane::Details)
                    .and_then(|hub| hub.device.as_mut()) else { return; };
                if current.row_key() != captured.row_key() { return; }
                let index = current.observe(&live.controllers);
                bp.settings.controller_cache = Some((Instant::now(), live.clone()));
                let Some(index) = index.filter(|i| captured.index(&live.controllers) == Some(*i)) else {
                    ctx.request_repaint();
                    return;
                };
                if let Some(owner) = visit.as_ref() {
                    if owner.scope != preference_scope(f) || !device_detail_is_live(bp, ctx, owner)
                        || !owner.resolve_current(&live.controllers)
                            .is_some_and(|endpoint| std::ptr::eq(endpoint, &live.controllers[index])) { return; }
                } else if device_detail_visit(ctx).is_some() { return; }
                open_device_calibration(bp);
                ctx.request_repaint();
            })
        }));
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
    rows
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalCalibrationTarget {
    id: String,
    key: String,
    generation: u32,
    wake: u64,
}

// A row is backed by a publication, not a repaint of poll_controllers' cached
// roster. The two sticks have independent validity epochs: moving a stick does
// not disarm its row, but losing a side, a write grant or freshness does.
const STICK_SAMPLE_AGE: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Default)]
struct StickFeed {
    at: Option<Instant>,
    axes: [Option<[f32; 4]>; 2],
    writable: bool,
    epoch: [u64; 2],
    lost: bool,
}

impl StickFeed {
    fn fresh(&self, now: Instant) -> bool {
        !self.lost && self.at.and_then(|at| now.checked_duration_since(at))
            .is_some_and(|age| age < STICK_SAMPLE_AGE)
    }

    fn publish(&mut self, observed: Option<([Option<[f32; 4]>; 2], bool)>, now: Instant) {
        if self.lost { return; }
        let Some((axes, writable)) = observed else {
            self.lost = true;
            self.axes = [None; 2];
            self.writable = false;
            self.at = None;
            return;
        };
        for i in 0..2 {
            if !self.fresh(now) || self.axes[i].is_some() != axes[i].is_some()
                || self.writable != writable
            {
                self.epoch[i] = self.epoch[i].wrapping_add(1);
            }
        }
        self.at = Some(now);
        self.axes = axes;
        self.writable = writable;
    }

    fn allows(&self, side: usize, epoch: u64, now: Instant) -> bool {
        self.fresh(now) && self.writable && self.axes[side].is_some() && self.epoch[side] == epoch
    }

    // Called only under the feed mutex for the final, non-I/O publication.
    // A retired frame cannot authorize a write after the filesystem gate.
    fn publish_if_current(&self, side: usize, epoch: u64, now: Instant,
        wake_matches: bool, apply: &mut dyn FnMut() -> bool) -> bool {
        wake_matches && self.allows(side, epoch, now) && apply()
    }
}

pub(super) struct SelectedStickReadback {
    visit: u64,
    generation: u32,
    wake: u64,
    owner: DeviceDetailVisit,
    painted: [Option<Id>; 2],
    feed: std::sync::Arc<std::sync::Mutex<StickFeed>>,
    _reader: Box<dyn Send + Sync>,
}

impl SelectedStickReadback {
    fn attach(owner: &DeviceDetailVisit, pad: &client::DetectedController) -> Option<Self> {
        if !owner.can_start_test(native_source_required()) || owner.source.fallback.is_some() {
            return None;
        }
        let generation = client::ActionSetSummary::input_action_device_generation(&pad.id).filter(|g| *g != 0)?;
        if native_source_required() && owner.source.generation != Some(generation) { return None; }
        let wake = current_wake_epoch();
        let observer = owner.clone();
        let feed = std::sync::Arc::new(std::sync::Mutex::new(StickFeed::default()));
        let sink = feed.clone();
        let reader = client::DetectionSnapshot::observe_inputs(move |next| {
            let current = observer.resolve_current(&next.controllers).filter(|p|
                current_wake_epoch() == wake
                    && client::ActionSetSummary::input_action_device_generation(&p.id) == Some(generation));
            let observation = current.map(|p| {
                // Read evidence can still belong to one exact endpoint while a
                // second pad makes the persisted model-key setting ambiguous.
                let target = unique_calibration_target(p, &next.controllers, wake, |_| Some(generation));
                (pad_test::calibration_stick_axes(&p.live), target.is_some())
            });
            sink.lock().unwrap_or_else(|e| e.into_inner()).publish(observation, Instant::now());
        });
        Some(Self { visit: next_device_visit(), generation, wake, owner: owner.clone(),
            feed, painted: [None; 2], _reader: Box::new(reader) })
    }
}

fn selected_stick_scope(bp: &BigPicture, ctx: &Context, owner: &DeviceDetailVisit) -> bool {
    bp.active && current_controller_panel(bp) == Some(ControllerPanel::Tests)
        && bp.settings.controller_hub.is_none() && bp.settings.input_test.is_none()
        && bp.settings.gap18_advanced_parent.is_none() && !settings_dropdown_open(bp)
        && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && crate::bigpicture::handoff::focused(ctx)
        && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
        && !owner.lost && device_detail_visit(ctx).as_ref() == Some(owner)
        && bp.settings.controller_calibration_parent.as_ref().and_then(|p| p.return_hub.as_ref())
            .is_some_and(|hub| visit_matches_hub(hub, owner))
}

impl SettingsState {
    /// This observation belongs to one visible settings visit, not the launcher.
    pub(in crate::bigpicture) fn retire_selected_stick_readback(&mut self) {
        if let Some(parent) = self.controller_calibration_parent.as_mut() {
            parent.stick_readback = None;
        }
    }
}

pub(super) fn suspend_hidden_stick_readback(bp: &mut BigPicture, ctx: &Context) {
    let Some(reader) = bp.settings.controller_calibration_parent.as_ref()
        .and_then(|p| p.stick_readback.as_ref()) else { return; };
    if selected_stick_scope(bp, ctx, &reader.owner) { return; }
    let restore = bp.active && current_controller_panel(bp) == Some(ControllerPanel::Tests)
        && bp.focus.current.is_some_and(|id| reader.painted.contains(&Some(id)));
    bp.settings.retire_selected_stick_readback();
    if restore { focus_device_detail(bp, CONTROLLER_CALIBRATION_BACK, Some(0)); }
}

fn selected_stick_grant(bp: &BigPicture, f: &Frame, ctx: &Context, visit: u64,
    target: &LocalCalibrationTarget, side: usize, epoch: u64) -> bool {
    let Some(reader) = bp.settings.controller_calibration_parent.as_ref().and_then(|p| p.stick_readback.as_ref()) else {
        return false;
    };
    if f.app.exiting || reader.visit != visit || reader.owner.scope.is_none()
        || reader.owner.scope != preference_scope(f) || reader.generation != target.generation
        || reader.wake != target.wake || reader.wake != current_wake_epoch()
        || !selected_stick_scope(bp, ctx, &reader.owner)
    { return false; }
    let live = client::poll_controllers();
    let actual = reader.owner.resolve_current(&live.controllers).and_then(|pad| {
        pad_test::calibration_stick_axes(&pad.live)[side]?;
        unique_calibration_target(pad, &live.controllers, current_wake_epoch(),
            client::ActionSetSummary::input_action_device_generation)
    });
    actual.as_ref() == Some(target) && reader.feed.lock().unwrap_or_else(|e| e.into_inner())
        .allows(side, epoch, Instant::now())
}

fn step_selected_stick(before: &client::ControllerSettings, key: &str, side: usize,
    shown: client::PadCalibration, override_before: Option<client::PadCalibration>,
    delta: i32) -> Option<client::ControllerSettings> {
    if !device_calibration_matches(before, key, shown, override_before) { return None; }
    let mut cal = shown;
    let value = match side { 0 => &mut cal.left_deadzone, 1 => &mut cal.right_deadzone, _ => return None };
    let next_value = deadzone_step(*value, delta)?;
    if next_value == *value { return None; }
    *value = next_value;
    let mut next = before.clone();
    next.set_device_calibration(key.to_owned(), cal);
    Some(next)
}

fn selected_stick_rows(reader: &mut SelectedStickReadback, target: Option<&LocalCalibrationTarget>,
    cfg: &client::ControllerSettings, now: Instant) -> Vec<Row> {
    let feed = reader.feed.lock().unwrap_or_else(|e| e.into_inner());
    reader.painted = [None; 2];
    let mut rows = Vec::with_capacity(2);
    for (side, label) in [t!("Left stick deadzone"), t!("Right stick deadzone")].into_iter().enumerate() {
        let Some([rx, ry, cx, cy]) = feed.axes[side].filter(|_| feed.fresh(now)) else {
            rows.push(Row::Info { label: label.into(), value: t!("Input unavailable").into() });
            continue;
        };
        let feedback = format!("{}: X {rx:+.2}  Y {ry:+.2}   {}: X {cx:+.2}  Y {cy:+.2}",
            t!("Raw"), t!("Calibrated"));
        let epoch = feed.epoch[side];
        let Some(target) = target.filter(|t| reader.owner.scope.is_some()
            && t.generation == reader.generation && t.wake == reader.wake && feed.allows(side, epoch, now)) else {
            rows.push(Row::Info { label: label.into(), value: feedback });
            continue;
        };
        let shown = cfg.calibration_for(&target.key);
        let value = if side == 0 { shown.left_deadzone } else { shown.right_deadzone };
        let Some(readback) = deadzone_readback(value) else {
            rows.push(Row::Info { label: label.into(), value: feedback });
            continue;
        };
        let override_before = cfg.device_calibrations.get(&target.key).copied();
        let target = target.clone();
        let visit = reader.visit;
        let key = selected_stick_row_key(visit, side, epoch);
        reader.painted[side] = Some(controller_calibration_row_id(&key));
        rows.push(choice(key, label, &feedback, readback, value == 0., value == 0.5,
            step_act(move |bp, f, ctx, delta| {
                let before = client::controller_settings();
                if !selected_stick_grant(bp, f, ctx, visit, &target, side, epoch) {
                    ctx.request_repaint();
                    return;
                }
                let Some(next) = step_selected_stick(&before, &target.key, side, shown, override_before, delta) else {
                    ctx.request_repaint();
                    return;
                };
                // The standard persistence path repeats the exact grant and
                // compares the before-image. The sensor is never written here.
                let saved = crate::app::commit_controller_preferences_guarded(&before, next,
                    || selected_stick_grant(bp, f, ctx, visit, &target, side, epoch),
                    |apply| {
                        bp.settings.controller_calibration_parent.as_ref().and_then(|p| p.stick_readback.as_ref())
                            .is_some_and(|r| r.visit == visit && r.feed.lock().unwrap_or_else(|e| e.into_inner())
                                .publish_if_current(side, epoch, Instant::now(), r.wake == current_wake_epoch(), apply))
                    });
                if should_report_calibration_save_failure(&saved,
                    || selected_stick_grant(bp, f, ctx, visit, &target, side, epoch))
                {
                    f.actions.push(Action::Toast(t!("Could not confirm saved calibration. Check the controller and try again.").into()));
                }
                ctx.request_repaint();
            })));
    }
    rows
}

fn selected_stick_row_key(visit: u64, side: usize, epoch: u64) -> String {
    format!("ctrl-live-stick-{visit}-{side}-{epoch}")
}

fn unique_calibration_target(
    pad: &client::DetectedController, pads: &[client::DetectedController], wake: u64,
    generation: impl FnOnce(&str) -> Option<u32>,
) -> Option<LocalCalibrationTarget> {
    let key = client::pads::device_calibration_key(pad.vendor_id, pad.product_id, &pad.name);
    if key.is_empty() || pad.id.is_empty()
        || !matches!(pad.backend, "SDL3" | "XInput" | "evdev" | "js")
        || pads.iter().filter(|p| p.id == pad.id).count() != 1
        || pads.iter().filter(|p| client::pads::device_calibration_key(p.vendor_id,p.product_id,&p.name) == key).count() != 1
    { return None; }
    Some(LocalCalibrationTarget { id: pad.id.clone(), key, generation: generation(&pad.id).filter(|&g| g != 0)?, wake })
}

fn live_calibration_target(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    owner: &DeviceDetailVisit, target: &LocalCalibrationTarget) -> bool {
    if owner.scope.is_none() || owner.scope != preference_scope(f)
        || !device_detail_is_live(bp,ctx,owner) { return false; }
    let live = client::poll_controllers();
    owner.resolve_current(&live.controllers).and_then(|pad|
        unique_calibration_target(pad, &live.controllers, current_wake_epoch(), client::ActionSetSummary::input_action_device_generation))
        .as_ref() == Some(target)
}

fn device_calibration_matches(cfg: &client::ControllerSettings, key: &str,
    shown: client::PadCalibration, shown_override: Option<client::PadCalibration>) -> bool {
    cfg.calibration_for(key) == shown && cfg.device_calibrations.get(key).copied() == shown_override
}

fn toggle_device_rumble(cfg: &mut client::ControllerSettings, key: &str, shown: client::PadCalibration) {
    let mut next = shown;
    next.rumble_enabled = !shown.rumble_enabled;
    cfg.set_device_calibration(key.to_owned(), next);
}

// A transaction can lose its device/page grant while staging; the resulting
// error is not a save failure belonging to the current controller's view.
fn should_report_calibration_save_failure(
    saved: &std::io::Result<()>, still_current: impl FnOnce() -> bool,
) -> bool {
    saved.is_err() && still_current()
}

fn device_calibration_edit(bp: &BigPicture, f: &mut Frame, ctx: &egui::Context,
    owner: &DeviceDetailVisit, target: &LocalCalibrationTarget, shown: client::PadCalibration,
    shown_override: Option<client::PadCalibration>, edit: impl FnOnce(&mut client::ControllerSettings),
) {
    let before = client::controller_settings();
    if !device_calibration_matches(&before, &target.key, shown, shown_override)
        || !live_calibration_target(bp,f,ctx,owner,target)
    {
        f.actions.push(Action::Toast(t!("Controller or account changed. Open its details again.").into()));
        ctx.request_repaint();
        return;
    }
    let mut next = before.clone();
    edit(&mut next);
    let disables_rumble = shown.rumble_enabled && !next.calibration_for(&target.key).rumble_enabled;
    let result = crate::app::commit_controller_preferences(&before,next,
        || live_calibration_target(bp,f,ctx,owner,target));
    if should_report_calibration_save_failure(&result, || live_calibration_target(bp, f, ctx, owner, target)) {
        f.actions.push(Action::Toast(t!("Could not confirm saved calibration. Check the controller and try again.").into()));
    } else if result.is_ok() && disables_rumble && pulse_belongs_to_visit(
        ctx.data(|data| data.get_temp::<u64>(device_pulse_visit_id())), Some(owner.nonce))
    {
        retire_device_pulse(ctx);
    }
    ctx.request_repaint();
}

// The same backend accepts continuous fractions (including per-game layout
// raw values), not only the coarse 5% Settings grid. Read back the actual
// observed value; direction steps to the neighbouring grid point rather than
// rounding first and hiding a still-available endpoint.
fn deadzone_readback(value: f32) -> Option<String> {
    if !value.is_finite() || !(0.0..=0.5).contains(&value) {
        return None;
    }
    let percent = format!("{:.3}", value * 100.0);
    Some(format!("{}%", percent.trim_end_matches('0').trim_end_matches('.')))
}

fn deadzone_step(value: f32, delta: i32) -> Option<f32> {
    if !value.is_finite() || !(0.0..=0.5).contains(&value) {
        return None;
    }
    if delta == 0 { return Some(value); }
    if value == 0.5 && delta > 1 { return Some(0.0); }
    let scaled = value * 20.0;
    // Avoid floating representation noise on values already on the grid.
    let nearest = scaled.round();
    let scaled = if (scaled - nearest).abs() < 1e-5 { nearest } else { scaled };
    let next = if delta < 0 { scaled.ceil() - 1.0 } else { scaled.floor() + 1.0 };
    Some(next.clamp(0.0, 10.0) / 20.0)
}

#[cfg(test)]
#[test]
fn w48_continuous_deadzone_readback_and_endpoints_are_not_rounded_to_the_grid() {
    assert_eq!(deadzone_readback(0.024).as_deref(), Some("2.4%"));
    assert_eq!(deadzone_readback(0.49).as_deref(), Some("49%"));
    assert_eq!(deadzone_readback(0.15).as_deref(), Some("15%"));
    assert_eq!(deadzone_readback(0.5).as_deref(), Some("50%"));
    assert_eq!(deadzone_readback(0.0).as_deref(), Some("0%"));
    assert_eq!(deadzone_readback(f32::NAN), None);
    assert_eq!(deadzone_step(0.024, -1), Some(0.0));
    assert_eq!(deadzone_step(0.024, 1), Some(0.05));
    assert_eq!(deadzone_step(0.49, 1), Some(0.5));
    assert_eq!(deadzone_step(0.49, -1), Some(0.45));
    assert_eq!(deadzone_step(0.15, -1), Some(0.10));
    assert_eq!(deadzone_step(0.15, 1), Some(0.20));
    assert_eq!(deadzone_step(0.5, 2), Some(0.0));
    assert_eq!(deadzone_step(f32::INFINITY, 1), None);
}

fn device_deadzone_row(key: &str, label: &str, owner: &DeviceDetailVisit,
    target: &LocalCalibrationTarget, shown: client::PadCalibration,
    shown_override: Option<client::PadCalibration>, field: fn(&mut client::PadCalibration) -> &mut f32,
) -> Row {
    let mut read = shown;
    let cur = *field(&mut read);
    let Some(readback) = deadzone_readback(cur) else {
        return Row::Info { label: label.into(), value: t!("Unavailable").into() };
    };
    let owner = owner.clone();
    let target = target.clone();
    choice(key,label,t!("Left/Right adjusts by 5% (0%–50%)."),readback,cur==0.0,cur==0.5,
        step_act(move |bp,f,ctx,delta| {
            device_calibration_edit(bp,f,ctx,&owner,&target,shown,shown_override,|next| {
                let mut cal = shown;
                let v = field(&mut cal);
                if let Some(value) = deadzone_step(*v, delta) {
                    *v = value;
                    next.set_device_calibration(target.key.clone(),cal);
                }
            });
        }))
}

fn device_game_rumble_row(target: Option<(&DeviceDetailVisit, &LocalCalibrationTarget)>,
    has_motor: bool, cfg: &client::ControllerSettings) -> Row {
    let Some((owner, target)) = target.filter(|(owner, _)| has_motor && owner.scope.is_some() && !owner.lost) else {
        return Row::Info { label: t!("Game rumble").into(), value: t!("Input unavailable").into() };
    };
    let shown = cfg.calibration_for(&target.key);
    let shown_override = cfg.device_calibrations.get(&target.key).copied();
    let note = if shown_override.is_some() { t!("Per-controller calibration") }
        else { t!("Use global calibration") };
    let owner = owner.clone();
    let target = target.clone();
    toggle("ctrl-rumble", t!("Game rumble"), note, shown.rumble_enabled,
        act(move |bp, f, ctx| {
            device_calibration_edit(bp, f, ctx, &owner, &target, shown, shown_override, |next| {
                toggle_device_rumble(next, &target.key, shown);
            });
        }))
}

fn device_calibration_preference_rows(bp: &mut BigPicture, ctx: &Context, owner: &DeviceDetailVisit, target: Option<&LocalCalibrationTarget>,
    cfg: &client::ControllerSettings) -> Vec<Row> {
    let Some(target) = target.cloned() else {
        return vec![Row::Info { label:t!("Per-controller calibration").into(),
            value:t!("Select an available controller with a unique calibration profile.").into() }];
    };
    let shown = cfg.calibration_for(&target.key);
    let shown_override = cfg.device_calibrations.get(&target.key).copied();
    let mut rows = vec![
        Row::Info { label:t!("Per-controller calibration").into(),
            value:(if shown_override.is_some(){t!("Per-controller calibration")}else{t!("Use global calibration")}).into() },
        device_deadzone_row("ctrl-local-cal-left",t!("Left stick deadzone (this controller)"),owner,&target,shown,shown_override,|c|&mut c.left_deadzone),
        device_deadzone_row("ctrl-local-cal-right",t!("Right stick deadzone (this controller)"),owner,&target,shown,shown_override,|c|&mut c.right_deadzone),
        device_deadzone_row("ctrl-local-cal-trigger",t!("Trigger threshold (this controller)"),owner,&target,shown,shown_override,|c|&mut c.trigger_threshold),
    ];
    rows.extend(calibration_reset_rows(bp, ctx, CalibrationResetTarget::Device(owner.clone(), target.clone()), cfg));
    if shown_override.is_some() {
        let owner=owner.clone();
        rows.push(panel_button("ctrl-local-cal-inherit",icons::RESTORE,t!("Use global calibration"),act(move |bp,f,ctx| {
            device_calibration_edit(bp,f,ctx,&owner,&target,shown,shown_override,|next| {
                next.clear_device_calibration(&target.key);
            });
        })));
    }
    rows
}


#[derive(Clone, Copy, PartialEq, Eq)]
struct CalibrationResetScope {
    account: Option<pad_details::DevicePreferenceScope>,
    login: u64,
    visit: u64,
    since: u64,
    wake: u64,
    context: u64,
    steam: bool,
    in_game: bool,
}

impl CalibrationResetScope {
    fn same_page(self, bp: &BigPicture) -> bool {
        bp.active && bp.page() == Page::Settings && bp.settings.section == CONTROLLER
            && bp.page_focus_epoch == self.visit && bp.page_since.to_bits() == self.since
            && current_wake_epoch() == self.wake && bp.is_steam_skin() == self.steam
            && bp.in_game() == self.in_game
            && bp.menu.is_none() && bp.quick_access.is_none() && !bp.osk_open()
            && !bp.launch_dialog && !bp.pin_modal_open() && !bp.cloud_conflict.is_open()
            && !bp.activate_product.is_open() && !bp.is_lock_screen_active()
            && bp.settings.eject_confirm.is_none() && bp.settings.signout_guard.is_none()
            && bp.settings.controller_calibration_parent.is_none() && bp.settings.input_test.is_none()
            && !settings_dropdown_open(bp)
            && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
    }

    fn live(bp: &BigPicture, f: &Frame, ctx: &Context) -> Option<Self> {
        if f.app.exiting || f.app.demo || f.app.login.cancelling || f.app.login.signing_in.is_some()
            || ctx.viewport_id() != egui::ViewportId::ROOT || !crate::bigpicture::handoff::focused(ctx)
        { return None; }
        let scope = Self {
            account: preference_scope(f), login: f.app.state.launch_epoch, visit: bp.page_focus_epoch,
            since: bp.page_since.to_bits(), wake: current_wake_epoch(),
            context: pad_details::order_context(ctx)?, steam: bp.is_steam_skin(), in_game: bp.in_game(),
        };
        scope.same_page(bp).then_some(scope)
    }
}

#[derive(Clone, PartialEq, Eq)]
enum CalibrationResetTarget {
    Global,
    Device(DeviceDetailVisit, LocalCalibrationTarget),
}

impl CalibrationResetTarget {
    fn opener(&self) -> &'static str {
        match self { Self::Global => "ctrl-reset", Self::Device(..) => "ctrl-local-cal-reset" }
    }

    fn live(&self, bp: &BigPicture, f: &Frame, ctx: &Context) -> bool {
        match self {
            Self::Global => bp.settings.controller_hub.is_none(),
            Self::Device(owner, target) => live_calibration_target(bp, f, ctx, owner, target),
        }
    }

    fn replacement(&self, before: &client::ControllerSettings) -> client::ControllerSettings {
        let mut next = before.clone();
        match self {
            Self::Global => next.calibration = client::PadCalibration::default(),
            Self::Device(_, target) => {
                next.set_device_calibration(target.key.clone(), client::PadCalibration::default());
            }
        }
        next
    }
}

pub(super) struct CalibrationResetReview {
    scope: CalibrationResetScope,
    target: CalibrationResetTarget,
    before: client::ControllerSettings,
    nonce: u64,
    opened: u64,
    rendered: Option<u64>,
}

impl CalibrationResetReview {
    // Only a subsequent presented pass in the same visit may consume a choice.
    fn fresh(&self, scope: Option<CalibrationResetScope>, before: &client::ControllerSettings,
        nonce: u64, frame: u64) -> bool {
        scope == Some(self.scope) && nonce == self.nonce && before == &self.before
            && frame > self.opened && self.rendered.is_some_and(|last|
                frame.checked_sub(last).is_some_and(|age| age <= 1))
    }

    fn row_key(&self, confirm: bool) -> String {
        format!("{}-review-{}-{}", self.target.opener(), self.nonce, if confirm { "confirm" } else { "cancel" })
    }
}

fn focus_calibration_reset_row(bp: &mut BigPicture, key: &str) {
    let id = controller_calibration_row_id(key);
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.redirect_direction(id);
    bp.settings.last_focus = Some(id);
    bp.settings.last_row_index = None;
    bp.settings.pending_step = None;
    bp.settings.rows_paused = None;
}

pub(super) fn cancel_calibration_reset_back(bp: &mut BigPicture) -> bool {
    let Some(review) = bp.settings.calibration_reset_review.take() else { return false; };
    if !review.scope.same_page(bp) { return false; }
    focus_calibration_reset_row(bp, review.target.opener());
    true
}

pub(super) fn reconcile_calibration_reset(bp: &mut BigPicture, f: &Frame, ctx: &Context) {
    let Some(review) = bp.settings.calibration_reset_review.as_ref() else { return; };
    let frame = ctx.cumulative_frame_nr();
    let valid = CalibrationResetScope::live(bp, f, ctx) == Some(review.scope)
        && frame.checked_sub(review.rendered.unwrap_or(review.opened)).is_some_and(|age| age <= 1)
        && review.target.live(bp, f, ctx)
        && client::controller_settings() == review.before;
    if !valid {
        // Retire this review's pending edge as well as its callbacks. Do not
        // redirect focus to any opener belonging to an unverified access.
        let owns_focus = [review.row_key(false), review.row_key(true)].iter()
            .any(|key| bp.focus.current == Some(controller_calibration_row_id(key)));
        bp.settings.calibration_reset_review = None;
        if owns_focus {
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.settings.last_row_index = None;
            bp.settings.pending_step = None;
        }
    }
}

fn finish_calibration_reset(bp: &mut BigPicture, f: &mut Frame, ctx: &Context,
    nonce: u64, confirm: bool) {
    if ctx.will_discard()
        || !bp.settings.calibration_reset_review.as_ref().is_some_and(|review| review.nonce == nonce)
    { return; }
    let review = bp.settings.calibration_reset_review.take().unwrap();
    let scope = CalibrationResetScope::live(bp, f, ctx);
    if scope != Some(review.scope) || !review.target.live(bp, f, ctx) { return; }
    focus_calibration_reset_row(bp, review.target.opener());
    ctx.request_repaint();
    if !confirm || !review.fresh(scope, &client::controller_settings(), nonce, ctx.cumulative_frame_nr()) {
        return;
    }
    let next = review.target.replacement(&review.before);
    if next == review.before { return; }
    let old_rumble = match &review.target {
        CalibrationResetTarget::Global => review.before.calibration.rumble_enabled,
        CalibrationResetTarget::Device(_, target) => review.before.calibration_for(&target.key).rumble_enabled,
    };
    let new_rumble = match &review.target {
        CalibrationResetTarget::Global => next.calibration.rumble_enabled,
        CalibrationResetTarget::Device(_, target) => next.calibration_for(&target.key).rumble_enabled,
    };
    let saved = crate::app::commit_controller_preferences(&review.before, next, ||
        CalibrationResetScope::live(bp, f, ctx) == Some(review.scope) && review.target.live(bp, f, ctx));
    if should_report_calibration_save_failure(&saved, ||
        CalibrationResetScope::live(bp, f, ctx) == Some(review.scope) && review.target.live(bp, f, ctx))
    {
        f.actions.push(Action::Toast(t!("Could not confirm saved calibration. Check the controller and try again.").into()));
    } else if saved.is_ok() && old_rumble && !new_rumble && match &review.target {
        CalibrationResetTarget::Global => true,
        CalibrationResetTarget::Device(owner, _) => pulse_belongs_to_visit(
            ctx.data(|data| data.get_temp::<u64>(device_pulse_visit_id())), Some(owner.nonce)),
    } {
        retire_device_pulse(ctx);
    }
}

fn calibration_reset_rows(bp: &mut BigPicture, ctx: &Context, target: CalibrationResetTarget,
    before: &client::ControllerSettings) -> Vec<Row> {
    let label = match &target {
        CalibrationResetTarget::Global => t!("Reset global controller calibration"),
        CalibrationResetTarget::Device(..) => t!("Reset calibration for this controller"),
    };
    if let Some(review) = bp.settings.calibration_reset_review.as_mut().filter(|review| review.target == target) {
        // Use ordinary row visibility/activation, with distinct per-review action keys.
        if !ctx.will_discard() { review.rendered = Some(ctx.cumulative_frame_nr()); }
        let nonce = review.nonce;
        let scope = match &target {
            CalibrationResetTarget::Global => t!("Global calibration; per-controller overrides stay unchanged.").to_string(),
            CalibrationResetTarget::Device(owner, _) => format!("{}: {}", t!("Per-controller calibration"), owner.name),
        };
        return vec![
            Row::Info { label: label.into(), value: scope },
            panel_button(&review.row_key(false), icons::CARET_LEFT, t!("Cancel"),
                act(move |bp, f, ctx| finish_calibration_reset(bp, f, ctx, nonce, false))),
            panel_button(&review.row_key(true), icons::RESTORE, t!("Confirm reset"),
                act(move |bp, f, ctx| finish_calibration_reset(bp, f, ctx, nonce, true))),
        ];
    }
    let before = before.clone();
    vec![panel_button(target.opener(), icons::RESTORE, label, act(move |bp, f, ctx| {
        if ctx.will_discard() || bp.settings.calibration_reset_review.is_some()
            || client::controller_settings() != before || !target.live(bp, f, ctx) { return; }
        let Some(scope) = CalibrationResetScope::live(bp, f, ctx) else { return; };
        let review = CalibrationResetReview { scope, target, before, nonce: next_device_visit(),
            opened: ctx.cumulative_frame_nr(), rendered: None };
        focus_calibration_reset_row(bp, &review.row_key(false));
        bp.settings.calibration_reset_review = Some(review);
        ctx.request_repaint();
    }))]
}


fn commit_controller_row(
    f: &mut Frame, ctx: &egui::Context, before: &client::ControllerSettings,
    next: client::ControllerSettings, gate: impl FnMut() -> bool,
) {
    let disables_rumble = before.calibration.rumble_enabled && !next.calibration.rumble_enabled;
    if crate::app::commit_controller_preferences(before, next, gate).is_err() {
        f.actions.push(Action::Toast(t!("Could not confirm saved calibration. Check the controller and try again.").into()));
    } else if disables_rumble {
        retire_device_pulse(ctx);
    }
    ctx.request_repaint();
}

pub(super) fn controller_change(change: impl FnOnce(&mut client::ControllerSettings) + 'static) -> Act {
    act(move |_, f, ctx| {
        let before = client::controller_settings();
        let mut settings = before.clone();
        change(&mut settings);
        commit_controller_row(f, ctx, &before, settings, || true);
    })
}

pub(super) fn controller_toggle(key: &str, label: &str, value: bool, field: fn(&mut client::ControllerSettings) -> &mut bool) -> Row {
    toggle(
        key,
        label,
        "",
        value,
        controller_change(move |settings| {
            let current = field(settings);
            *current = !*current;
        }),
    )
}

pub(super) fn deadzone(key: &str, label: &str, value: f32, field: fn(&mut client::PadCalibration) -> &mut f32) -> Row {
    let Some(readback) = deadzone_readback(value) else {
        return Row::Info { label: label.into(), value: t!("Unavailable").into() };
    };
    choice(
        key,
        label,
        t!("Left/Right adjusts by 5% (0%–50%)."),
        readback,
        value == 0.0,
        value == 0.5,
        step_act(move |_, f, ctx, delta| {
            let before = client::controller_settings();
            let mut settings = before.clone();
            let v = field(&mut settings.calibration);
            let Some(next) = deadzone_step(*v, delta) else { return; };
            *v = next;
            commit_controller_row(f, ctx, &before, settings, || true);
        }),
    )
}

pub(super) fn controller_cloud_row() -> Row {
    Row::Info {
        label: t!("Controller layout cloud sync").into(),
        value: t!("Local layouts only; upload and restore are not supported.").into(),
    }
}

pub(super) fn controller_saved_layout_row() -> Row {
    // Global Controller settings have no current app/selection authority.
    // Point to the real per-game chooser without inventing a cloud action.
    Row::Info {
        label: t!("Saved Layouts").into(),
        value: format!("{} → {} → {} → {} → {}", t!("Game"), t!("Controller"),
            t!("Browse Layouts"), t!("Local Layouts"), t!("Saved Layouts")),
    }
}

pub(super) fn steam_controller_inventory_first(mut rows: Vec<Row>, calibration: Row) -> Vec<Row> {
    // Controller root starts with the detected-count status and refresh.
    // A connected device can also own a choice. Split at the first actual
    // global setting, never at an arbitrary device row based on widget type.
    if matches!(rows.first(), Some(Row::Info { .. }))
        && matches!(rows.get(1), Some(Row::Button { key, .. }) if key == "ctrl-refresh")
        && let Some(first_global) = rows.iter().position(|r|
            matches!(r, Row::Choice { key, .. } if key == "ctrl-shortcuts" || key == "ctrl-hints"))
    {
        let refresh = rows.remove(1);
        // Before Refresh are inventory devices and its native entry actions.
        // Functional tuning (including paddle mappings) belongs behind Advanced.
        let tail = rows.split_off(first_global - 1);
        rows.extend([refresh, calibration]);
        rows.extend(tail);
    } else {
        rows.insert(0, calibration);
    }
    rows
}

pub(super) fn controller_calibration_row_id(key: &str) -> Id {
    Id::unique(("bp-set-row", CONTROLLER, key))
}

pub(super) fn controller_calibration_title() -> &'static str {
    t!("Calibration & Test")
}

pub(super) fn controller_calibration_scope(bp: &BigPicture) -> bool {
    bp.is_steam_skin() && bp.page() == Page::Settings && bp.settings.section == CONTROLLER
        && !bp.in_game() && bp.playback == crate::bigpicture::Playback::Idle
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.launch_dialog
        && !bp.osk_open()
        && bp.settings.eject_confirm.is_none() && bp.settings.signout_guard.is_none()
}

pub(super) fn controller_calibration_active(bp: &BigPicture) -> bool {
    controller_calibration_scope(bp) && bp.settings.controller_calibration_parent.is_some()
}

// Guide cards and wizard steps already resolve the UI language. The Steam-skin
// painter and the standard row builder both consume the same display value.
pub(super) fn panel_text(text: controller_wizard::Text) -> &'static str { text }

pub(super) fn panel_title(panel: ControllerPanel) -> &'static str {
    match panel {
        ControllerPanel::Tests => controller_calibration_title(),
        ControllerPanel::Guide(_) => t!("Steam Input guide"),
        ControllerPanel::Calibration(_) => t!("Calibration and advanced settings"),
    }
}

pub(super) fn panel_entry(panel: ControllerPanel) -> &'static str {
    match panel {
        ControllerPanel::Tests => CONTROLLER_CALIBRATION_ENTRY,
        ControllerPanel::Guide(_) => "ctrl-guide-entry",
        ControllerPanel::Calibration(_) => "ctrl-wizard-entry",
    }
}

pub(super) fn panel_button(key: &str, icon: &'static str, label: &str, act: Act) -> Row {
    Row::Button { key: key.into(), icon, label: label.into(), danger: false, checked: false, act }
}

pub(super) fn current_controller_panel(bp: &BigPicture) -> Option<ControllerPanel> {
    if !controller_calibration_scope(bp) { return None; }
    bp.settings.controller_calibration_parent.as_ref().map(|p| p.panel)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WizardTestRow {
    id: Id,
    generation: Option<u32>,
    name: String,
    has_gyro: bool,
}

#[derive(Clone)]
struct WizardTestRows {
    visit: controller_wizard::WizardVisit,
    rows: Vec<WizardTestRow>,
}

fn reconcile_wizard_test_rows(
    bp: &mut BigPicture, ctx: &Context, visit: controller_wizard::WizardVisit, rows: Vec<WizardTestRow>,
) {
    let key = Id::unique(("controller-wizard-test-rows", ctx.viewport_id()));
    let previous = ctx.data_mut(|data| {
        let old = data.get_temp::<WizardTestRows>(key);
        data.insert_temp(key, WizardTestRows { visit, rows: rows.clone() });
        old
    });
    let Some(old) = previous.filter(|old| old.visit == visit && old.rows != rows) else { return };

    // A pointer started against the previous layout cannot activate the
    // re-painted row. Pad focus, however, is independent of list order.
    bp.focus.retire_drawer_pointer_for_repaint();
    let focused = bp.focus.current.or(bp.settings.last_focus);
    let Some(id) = focused else { return; };
    let mut old_matches = old.rows.iter().filter(|row| row.id == id);
    let Some(before) = old_matches.next() else { return; };
    let mut new_matches = rows.iter().filter(|row| row.id == id);
    let after = new_matches.next().filter(|_| new_matches.next().is_none());
    let prior_unique = old_matches.next().is_none();
    if prior_unique && after == Some(before) { return; }

    // A caption/capability update is not a disconnect when the same unique,
    // generation-bound endpoint still owns the row. Retire the old input
    // presentation regardless; keeping focus never carries its activation.
    bp.focus.take_press();
    bp.settings.pending_step = None;
    let same_connection = prior_unique
        && before.generation.is_some_and(|generation| generation != 0)
        && after.is_some_and(|row| row.generation == before.generation);
    let target = if same_connection { id } else { controller_calibration_row_id("ctrl-refresh") };
    bp.focus.redirect_direction(target);
    bp.settings.last_focus = Some(target);
    bp.settings.rows_paused = None;
}

pub(super) fn controller_panel_rows(bp: &mut BigPicture, ctx: &egui::Context, panel: ControllerPanel) -> Vec<Row> {
    use controller_wizard::Step;
    let mut out = Vec::new();
    let tracks_test_rows = matches!(panel, ControllerPanel::Calibration(Step::LeftStick | Step::RightStick | Step::Gyro));
    match panel {
        ControllerPanel::Tests => {
            let has_selected = bp.settings.controller_calibration_parent.as_ref()
                .and_then(|parent| parent.return_hub.as_ref())
                .and_then(|hub| hub.device.as_ref()).is_some();
            let devices = if has_selected {
                let live = client::poll_controllers();
                bp.settings.controller_cache = Some((Instant::now(), live.clone()));
                live
            } else {
                bp.settings.observe_controllers(bp.pads, ctx).0.clone()
            };
            let mut owner = device_detail_visit(ctx);
            let reader_retired = bp.settings.controller_calibration_parent.as_ref()
                .and_then(|p| p.stick_readback.as_ref()).is_some_and(|r|
                    owner.as_ref() != Some(&r.owner) || r.feed.lock().unwrap_or_else(|e| e.into_inner()).lost);
            let selected = bp.settings.controller_calibration_parent.as_mut()
                .and_then(|parent| parent.return_hub.as_mut())
                .and_then(|hub| hub.device.as_mut());
            if let Some(device) = selected {
                let native_reader_required = native_source_required();
                let selected_pad = device.observe(&devices.controllers).map(|index| &devices.controllers[index]);
                let observed = !reader_retired && selected_pad.is_some_and(|pad| {
                    owner.as_ref().map_or(!native_reader_required, |visit| {
                        visit.resolve_current(&devices.controllers).is_some_and(|resolved| std::ptr::eq(resolved, pad))
                    })
                });
                let valid = observe_device_return(ctx, &devices.controllers, observed);
                if !valid {
                    device.retire();
                    if let Some(visit) = owner.as_mut() {
                        visit.lost = true;
                        ctx.data_mut(|data| data.insert_temp(device_detail_visit_id(), visit.clone()));
                    }
                }
                // Keep the retired key only for focus recovery. An invalid
                // visit cannot create a reader or steal focus from Refresh.
                let key = device.input_key();
                if !valid && bp.focus.current.is_none() {
                    focus_device_detail(bp, CONTROLLER_CALIBRATION_BACK, Some(0));
                }
                // Build the exact real input actions from the entire roster;
                // reducing the roster first would hide ambiguity/capabilities.
                let mut tests = if valid {
                    selected_calibration_inputs(pad_test::device_rows(
                        bp, &devices, pad_test::TestOrigin::CalibrationReadOnly), &key)
                } else {
                    Vec::new()
                };
                if native_reader_required {
                    // Give the existing reader the original Details visit on
                    // the very row proved above, not an independent selection.
                    let exact = owner.as_ref().filter(|visit| valid && visit.can_start_test(true))
                        .zip(selected_pad)
                        .map(|(visit, pad)| (pad, DeviceDetailTestVisit {
                            owner: visit.clone(),
                            generation: visit.source.generation,
                        }));
                    tests = match exact {
                        Some((pad, visit)) => tests.into_iter().map(|row| match row {
                            Row::Button { key, icon, label, danger, checked, .. } =>
                                Row::Button { key, icon, label, danger, checked,
                                    act: Act::TestController(pad_test::TestRequest::for_detail(pad, visit.clone())) },
                            other => other,
                        }).collect(),
                        None => Vec::new(),
                    };
                }
                keep_selected_calibration_focus(bp, &key, !tests.is_empty());
                // This parent is the Settings editor. The separate input tester
                // and the generic calibration/wizard routes stay unchanged.
                let mut rows = calibration_rows_with_inputs(tests);
                let editable_surface = owner.as_ref().is_some_and(|o|
                    valid && selected_stick_scope(bp, ctx, o));
                let parent = bp.settings.controller_calibration_parent.as_mut().expect("selected tests parent");
                let prior_focus = parent.stick_readback.as_ref().map(|r| r.painted).unwrap_or_default();
                if let (Some(owner), Some(pad)) = (owner.as_ref().filter(|_| editable_surface), selected_pad) {
                    if parent.stick_readback.is_none() {
                        parent.stick_readback = SelectedStickReadback::attach(owner, pad);
                    }
                    let target = unique_calibration_target(pad, &devices.controllers, current_wake_epoch(),
                        client::ActionSetSummary::input_action_device_generation);
                    if let Some(reader) = parent.stick_readback.as_mut().filter(|r| &r.owner == owner) {
                        let at = rows.len().saturating_sub(1); // keep Refresh last
                        rows.splice(at..at, selected_stick_rows(reader, target.as_ref(), &client::controller_settings(), Instant::now()));
                    }
                } else { parent.stick_readback = None; }
                if bp.focus.current.is_some_and(|id| prior_focus.contains(&Some(id))
                    && !rows.iter().any(|r| matches!(r, Row::Choice { key, .. } if controller_calibration_row_id(key) == id))) {
                    focus_device_detail(bp, CONTROLLER_CALIBRATION_BACK, Some(0));
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return rows;
            }
            return controller_calibration_rows_with_context(bp, ctx, &devices);
        }
        ControllerPanel::Guide(page) => {
            let card = page.card();
            out.push(Row::Info { label: format!("{}/5 · {}", page.number(), panel_text(card.title)),
                value: panel_text(card.body).into() });
            out.push(Row::Info { label: t!("Example binding").into(), value: panel_text(card.example).into() });
        }
        ControllerPanel::Calibration(step) => {
            let tip = match step {
                Step::LeftStick | Step::RightStick => t!("Release this stick and check for drift in the live input test. Increase its deadzone only until drift stops. Adjustments change the global default immediately."),
                Step::Gyro => t!("Set the motion-capable controller on a stable surface. Open its input test and select Calibrate. No samples are taken just by opening this step."),
                Step::Haptics => t!("Game rumble and interface haptics have separate global settings. Adjustments apply immediately; opening this page does not test the motors."),
            };
            out.push(Row::Info { label: format!("{}/4 · {}", step.number(), panel_text(step.title())), value: tip.into() });
            match step {
                Step::LeftStick | Step::RightStick => {
                    let cfg = client::controller_settings().calibration;
                    out.push(if step == Step::LeftStick {
                        deadzone("ctrl-ldz", panel_text(step.title()), cfg.left_deadzone, |c| &mut c.left_deadzone)
                    } else {
                        deadzone("ctrl-rdz", panel_text(step.title()), cfg.right_deadzone, |c| &mut c.right_deadzone)
                    });
                    let devices = bp.settings.observe_controllers(bp.pads, ctx).0.clone();
                    out.extend(input_selector_rows(pad_test::device_rows(
                        bp, &devices, pad_test::TestOrigin::WizardObserve,
                    )));
                    out.push(controller_refresh_row());
                }
                Step::Gyro => {
                    out.extend(pad_test::wizard_gyro_cancel_row(bp, ctx));
                    let devices = bp.settings.observe_controllers(bp.pads, ctx).0.clone();
                    out.extend(pad_test::wizard_gyro_rows(bp, ctx, &devices));
                    out.push(controller_refresh_row());
                }
                Step::Haptics => {
                    let cal = client::controller_settings().calibration;
                    out.push(controller_toggle("ctrl-rumble", t!("Game rumble"), cal.rumble_enabled, |c| &mut c.calibration.rumble_enabled));
                    out.push(pad_details::rumble_intensity_row());
                    out.push(pad_details::ui_haptics_row());
                }
            }
        }
    }
    // Stamp the actual typed controller test row without replacing its
    // Act or reader. Step/visit identity is independent of device labels.
    if matches!(panel, ControllerPanel::Calibration(_)) {
        for row in &mut out {
            let unavailable = match row {
                Row::Button { label, act: Act::TestController(request), .. } => {
                    (!request.bind_wizard_visit(bp, ctx)).then(|| label.clone())
                }
                _ => None,
            };
            if let Some(label) = unavailable {
                // No genuine current producer generation (or host visit)
                // yet: use the existing read-only unavailable explanation,
                // not an interactive row that silently cannot start.
                *row = Row::Info { label, value: t!("Input unavailable").into() };
            }
        }
    }
    if tracks_test_rows && let Some(visit) = controller_wizard::WizardVisit::capture(
        current_controller_panel(bp), bp.page_focus_epoch, super::system::current_wake_epoch(), ctx.viewport_id(),
    ) {
        let rows = out.iter().filter_map(|row| {
            let Row::Button { act: Act::TestController(request), .. } = row else { return None };
            let (id, generation, name, has_gyro) = request.wizard_row_presentation();
            Some(WizardTestRow { id, generation, name: name.to_owned(), has_gyro })
        }).collect();
        reconcile_wizard_test_rows(bp, ctx, visit, rows);
    }
    out.push(panel_button("ctrl-wizard-next", icons::CARET_RIGHT,
        if panel.next().is_some() { t!("Next") } else { t!("Finish") }, Act::ControllerPanelNext));
    out.push(panel_button("ctrl-wizard-prev", icons::CARET_LEFT, t!("Back"), Act::BackControllerCalibration));
    out
}

pub(super) fn focus_controller_panel(bp: &mut BigPicture, panel: ControllerPanel) {
    use controller_wizard::Step;
    // Row indices count focusable rows, not leading information cards.
    let key = match panel {
        ControllerPanel::Tests => CONTROLLER_CALIBRATION_BACK,
        ControllerPanel::Guide(_) => "ctrl-wizard-next",
        ControllerPanel::Calibration(Step::LeftStick) => "ctrl-ldz",
        ControllerPanel::Calibration(Step::RightStick) => "ctrl-rdz",
        ControllerPanel::Calibration(Step::Gyro) => "ctrl-refresh",
        ControllerPanel::Calibration(Step::Haptics) => "ctrl-rumble",
    };
    let sc = bp.scroller("rows");
    sc.pos = 0.0;
    sc.target = 0.0;
    bp.settings.controller_calibration_transition = Some((controller_calibration_row_id(key),
        if matches!(panel, ControllerPanel::Calibration(Step::Gyro)) { None } else { Some(0) }));
    bp.settings.rows_paused = None;
}

pub(super) fn navigate_controller_panel(bp: &mut BigPicture, forward: bool) -> bool {
    let Some(panel) = current_controller_panel(bp) else { return false };
    if bp.settings.input_test.is_some() { return false; }
    let dest = if forward { panel.next() } else { panel.previous() };
    if let Some(dest) = dest {
        bp.settings.controller_calibration_parent.as_mut().unwrap().panel = dest;
        if matches!(panel, ControllerPanel::Calibration(_)) {
            // A different wizard step is a new painted-input owner even
            // though the outer Settings page and its scroll rail are reused.
            bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
        }
        focus_controller_panel(bp, dest);
        true
    } else {
        close_controller_calibration(bp)
    }
}

pub(super) fn open_controller_calibration(bp: &mut BigPicture) -> bool {
    open_controller_panel(bp, ControllerPanel::Tests)
}

pub(super) fn open_controller_panel(bp: &mut BigPicture, panel: ControllerPanel) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.controller_hub.is_some() || bp.settings.input_test.is_some()
    {
        return false;
    }
    let row_index = bp.settings.last_row_index;
    let sc = bp.scroller("rows");
    let (scroll, scroll_target) = (sc.pos, sc.target);
    bp.settings.controller_calibration_parent = Some(ControllerCalibrationParent { return_hub: None, stick_readback: None, panel, row_index, scroll, scroll_target });
    if matches!(panel, ControllerPanel::Calibration(_)) {
        bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
    }
    focus_controller_panel(bp, panel);
    true
}

pub(super) fn close_controller_calibration(bp: &mut BigPicture) -> bool {
    if !controller_calibration_active(bp) || bp.settings.input_test.is_some() {
        return false;
    }
    let Some(parent) = bp.settings.controller_calibration_parent.take() else { return false };
    if matches!(parent.panel, ControllerPanel::Calibration(_)) {
        bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    crate::bigpicture::odin::controller_target::diagnostics::finish(bp);
    let row = if let Some(hub) = parent.return_hub {
        if hub.pane == HubPane::Details {
            restore_device_card(bp, hub);
            return true;
        }
        bp.settings.controller_hub = Some(hub);
        controller_calibration_row_id(gap3::HUB_GUIDE)
    } else {
        controller_calibration_row_id(panel_entry(parent.panel))
    };
    bp.settings.controller_calibration_transition = Some((row, parent.row_index));
    bp.settings.rows_paused = Some(row);
    let sc = bp.scroller("rows");
    sc.pos = parent.scroll;
    sc.target = parent.scroll_target;
    true
}

pub(super) fn open_hub_guide(bp: &mut BigPicture) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.input_test.is_some()
        || bp.settings.controller_calibration_parent.is_some()
        || !bp.settings.controller_hub.as_ref().is_some_and(|h| h.pane == HubPane::Overview) {
        return false;
    }
    let hub = bp.settings.controller_hub.take();
    if open_controller_panel(bp, ControllerPanel::GUIDE) {
        bp.settings.controller_calibration_parent.as_mut().expect("opened guide").return_hub = hub;
        true
    } else {
        bp.settings.controller_hub = hub;
        false
    }
}

pub(super) fn apply_controller_calibration_transition(bp: &mut BigPicture) {
    if let Some((id, index)) = bp.settings.controller_calibration_transition.take() {
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = index;
    }
}

pub(super) fn hub_title(pane: HubPane) -> &'static str {
    match pane {
        HubPane::Overview => t!("Controller settings"),
        HubPane::Layout => t!("Button layout"),
        HubPane::Quick => t!("Quick settings"),
        HubPane::Help => t!("Layout help"),
        HubPane::Details => t!("Controller details"),
    }
}

pub(super) fn hub_button(key: &str, label: &str, action: Act) -> Row {
    Row::Button { key: key.into(), icon: icons::CONTROLLER, label: label.into(),
        danger: false, checked: false, act: action }
}

pub(super) fn hub_bookmark(bp: &mut BigPicture) -> HubBookmark {
    let row_index = bp.settings.last_row_index;
    let sc = bp.scroller("rows");
    HubBookmark { row_index, scroll: sc.pos, scroll_target: sc.target }
}

pub(super) fn hub_focus(bp: &mut BigPicture, key: &str, parent: Option<HubBookmark>) {
    let id = controller_calibration_row_id(key);
    let (index, pos, target) = parent.map(|p| (p.row_index, p.scroll, p.scroll_target))
        .unwrap_or((Some(0), 0.0, 0.0));
    bp.settings.controller_calibration_transition = Some((id, index));
    bp.settings.rows_paused = Some(id);
    let sc = bp.scroller("rows");
    sc.pos = pos;
    sc.target = target;
}

pub(super) fn open_hub(bp: &mut BigPicture) {
    if !controller_calibration_scope(bp) || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.input_test.is_some() || bp.settings.controller_hub.is_some() {
        return;
    }
    let root = hub_bookmark(bp);
    bp.settings.controller_hub = Some(ControllerHub { profile: HubProfile::default(),
        pane: HubPane::Overview, template: Default::default(), root, overview: None, device: None });
    hub_focus(bp, HUB_BACK, None);
}

pub(super) fn enter_hub_pane(bp: &mut BigPicture, pane: HubPane) {
    if !matches!(bp.settings.controller_hub.as_ref().map(|h| h.pane), Some(HubPane::Overview))
        || matches!(pane, HubPane::Overview | HubPane::Details) { return; }
    let parent = hub_bookmark(bp);
    let hub = bp.settings.controller_hub.as_mut().expect("open overview");
    hub.overview = Some(parent);
    hub.pane = pane;
    hub_focus(bp, HUB_BACK, None);
}

pub(super) fn back_hub(bp: &mut BigPicture) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.input_test.is_some() { return false; }
    if bp.settings.controller_hub.as_ref().is_some_and(|hub| hub.pane == HubPane::Details)
        && [ALIAS_FIELD, ALIAS_SAVE, ALIAS_CANCEL].into_iter().any(|key| {
            let id = controller_calibration_row_id(key);
            bp.focus.current == Some(id) || bp.settings.last_focus == Some(id)
        }) {
        // The next detail paint retires the context-bound draft before it can
        // consume another input. This B closes the editor, not the device visit.
        focus_device_detail(bp, ALIAS_EDIT, None);
        return true;
    }
    let Some(mut hub) = bp.settings.controller_hub.take() else { return false };
    let pane = hub.pane;
    if pane == HubPane::Details {
        restore_device_card(bp, hub);
    } else if pane == HubPane::Overview {
        hub_focus(bp, HUB_ENTRY, Some(hub.root));
    } else {
        let parent = hub.overview.take();
        hub.pane = HubPane::Overview;
        bp.settings.controller_hub = Some(hub);
        let source = match pane {
            HubPane::Layout => HUB_LAYOUT, HubPane::Help => GAP2_HUB_HELP, _ => HUB_QUICK,
        };
        hub_focus(bp, source, parent);
    }
    true
}

pub(super) fn hub_family_toggle(profile: HubProfile, cfg: &client::ControllerSettings) -> Row {
    match profile {
        HubProfile::SteamOs => controller_toggle("ctrl-hub-gyro", t!("Gyroscope (global)"),
            cfg.calibration.gyro_enabled, |c| &mut c.calibration.gyro_enabled),
        HubProfile::Xbox => controller_toggle("ctrl-hub-xbox", t!("Steam Input for Xbox controllers"),
            cfg.families.xbox, |c| &mut c.families.xbox),
    }
}

pub(super) fn layout_preview_mode_label(mode: client::pads::templates::BindingMode) -> &'static str {
    use client::pads::templates::BindingMode;
    match mode {
        BindingMode::JoystickMove => t!("Movement"),
        BindingMode::JoystickCamera => t!("Camera"),
        BindingMode::AsMouse => t!("Mouse"),
        BindingMode::DirectionalPad => t!("D-Pad"),
        BindingMode::WasdKeys => "WASD",
        BindingMode::ArrowKeys => t!("Arrow keys"),
        BindingMode::StandardFaceButtons => t!("Xbox (ABXY)"),
        BindingMode::NintendoSwappedFaceButtons => t!("Nintendo (BAYX)"),
        BindingMode::KeyboardActions => t!("Keyboard"),
        BindingMode::BrowserShortcuts => t!("Browser shortcuts"),
        BindingMode::BrowserNavigation => t!("Browser navigation"),
        BindingMode::MouseClicks => t!("Mouse buttons"),
        BindingMode::ScrollWheel => t!("Scroll wheel"),
        BindingMode::AnalogTriggers => t!("Triggers"),
        BindingMode::ShoulderButtons => t!("Bumpers"),
        BindingMode::GripModifiers => t!("Grip modifiers"),
        BindingMode::GyroAsMouse => t!("Gyro as mouse"),
        BindingMode::GyroAsJoystick => t!("Gyro as joystick"),
        BindingMode::SystemMenu => t!("System menu"),
        BindingMode::GameNativeDefault => t!("Game actions"),
        BindingMode::Disabled => t!("Disabled"),
    }
}

fn sanitize_preview_token(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(super) fn layout_preview_click_action_label(action: &str) -> Option<String> {
    let cleaned = sanitize_preview_token(action);
    if cleaned.is_empty() {
        return None;
    }
    let label = match cleaned.as_str() {
        "right_stick_click" => t!("Right Stick Click"),
        "mouse_left" => t!("Left mouse button"),
        "mouse_right" => t!("Right mouse button"),
        "camera_reset" => t!("Camera reset"),
        "left_shift" => t!("Left Shift"),
        "space_enter_esc_tab" => t!("Space / Enter / Esc / Tab"),
        "enter_back_tab_refresh" => t!("Enter / Back / Tab / Refresh"),
        // Preserve unknown machine tokens verbatim (sanitized), never infer an assignment.
        _ => return Some(cleaned),
    };
    Some(label.to_owned())
}

pub(super) fn layout_preview_binding_value(binding: &client::pads::templates::InputBinding) -> String {
    let mode = layout_preview_mode_label(binding.mode);
    match binding.click_action.as_deref().and_then(layout_preview_click_action_label) {
        Some(action) => format!("{mode} · {action}"),
        None => mode.to_owned(),
    }
}

pub(super) fn hub_rows(profile: HubProfile, pane: HubPane, preview: client::pads::templates::ControllerTemplateId,
    cfg: &client::ControllerSettings) -> Vec<Row> {
    use client::pads::templates::ControllerTemplateId;
    let locale = i18n::language().code();
    let back_label = if pane == HubPane::Overview { t!("Back to Controller")
        } else { t!("Back to controller settings") };
    let mut rows = vec![hub_button(HUB_BACK, back_label, act(|bp, _, _| { back_hub(bp); }))];
    match pane {
        HubPane::Details => unreachable!("device details use their live inventory renderer"),
        HubPane::Overview => {
            let profiles = [HubProfile::SteamOs, HubProfile::Xbox];
            let i = usize::from(profile == HubProfile::Xbox);
            rows.push(choice("ctrl-hub-profile", t!("Settings view"),
                t!("Browsing a view does not switch hardware."),
                ["SteamOS", "Xbox"][i].into(), i == 0, i == 1,
                menu_step(["SteamOS", "Xbox"], Some(i), move |bp, _, _, change| {
                    if let Some(h) = &mut bp.settings.controller_hub {
                        h.profile = change.item(&profiles, h.profile);
                    }
                })));
            rows.push(hub_button(HUB_LAYOUT, hub_title(HubPane::Layout),
                act(|bp, _, _| enter_hub_pane(bp, HubPane::Layout))));
            rows.push(hub_button(HUB_QUICK, hub_title(HubPane::Quick),
                act(|bp, _, _| enter_hub_pane(bp, HubPane::Quick))));
            // Keep the same help target if zoom or contrast changes mid-guide.
            rows.push(hub_button(gap3::HUB_GUIDE, panel_title(ControllerPanel::GUIDE),
                act(|bp, _, _| { open_hub_guide(bp); })));
        }
        HubPane::Layout => {
            // Preview only: a global Settings page has no app ID, so never write a per-game template.
            let templates = ControllerTemplateId::ALL;
            let i = templates.iter().position(|t| *t == preview).unwrap_or(0);
            rows.push(choice("ctrl-hub-template", t!("Preview button layout"),
                t!("Read-only. Apply a game-specific template on the game's controller page."),
                preview.name(locale).into(), i == 0, i + 1 == templates.len(),
                menu_step(templates.map(|t| t.name(locale)), Some(i), move |bp, _, _, change| {
                    if let Some(h) = &mut bp.settings.controller_hub {
                        h.template = change.item(&templates, h.template);
                    }
                })));
            let template = preview.template();
            rows.push(Row::Info { label: t!("Layout description").into(),
                value: template.description(locale).into() });
            for binding in &template.bindings {
                rows.push(Row::Info {
                    label: binding.source.label(locale).into(),
                    value: layout_preview_binding_value(binding),
                });
            }
            rows.push(controller_cloud_row());
            rows.push(controller_saved_layout_row());
            rows.push(controller_toggle("ctrl-hub-face-layout", t!("Nintendo face-button layout (global)"),
                cfg.calibration.nintendo_layout, |c| &mut c.calibration.nintendo_layout));
        }
        HubPane::Help => {
            rows.push(Row::Info { label: t!("Current button layout").into(),
                value: t!("Button layout previews the bindings. Open a game's controller page to apply a per-game layout.").into() });
            rows.push(Row::Info { label: hub_title(HubPane::Quick).into(),
                value: t!("Quick settings change the global controller configuration, not an individual game's layout.").into() });
        }
        HubPane::Quick => {
            rows.push(hub_family_toggle(profile, cfg));
            rows.push(controller_toggle("ctrl-hub-rumble", t!("Vibration (global)"),
                cfg.calibration.rumble_enabled, |c| &mut c.calibration.rumble_enabled));
            rows.push(deadzone("ctrl-hub-deadzone", t!("Left stick deadzone (global)"),
                cfg.calibration.left_deadzone, |c| &mut c.left_deadzone));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                // Separate from the view selector: this explicitly edits the real launch default.
                use client::pads::emulation::EmulatedDevice;
                let targets = EmulatedDevice::ARMADA_IP_TARGETS;
                let current = game_input::effective_global_target();
                let i = targets.iter().position(|target| *target == current).unwrap_or(0);
                rows.push(choice("ctrl-hub-launch-target", t!("Default virtual controller"),
                    t!("Used by games without an override."),
                    current.label().into(), i == 0, i + 1 == targets.len(),
                    menu_step(targets.map(EmulatedDevice::label), Some(i), move |bp, f, ctx, change| {
                        let current = game_input::effective_global_target();
                        let next = change.item(&targets, current);
                        let result = game_input::set_global_target(next);
                        if next != current && result.is_ok() { refresh_controller_inventory(bp, ctx); }
                        f.actions.extend(controller_save_notice(result));
                    })));
            }
        }
    }
    rows
}

pub(super) fn controller_refresh_row() -> Row {
    Row::Button {
        key: "ctrl-refresh".into(),
        icon: icons::REFRESH,
        label: t!("Refresh controllers").into(),
        danger: false,
        checked: false,
        act: act(|bp, _, ctx| refresh_controller_inventory(bp, ctx)),
    }
}

// Base the empty state on the real selector, not on the number of detected
// devices: a present device need not expose an addressable input endpoint.
fn input_selector_rows(tests: Vec<Row>) -> Vec<Row> {
    if tests.is_empty() {
        vec![Row::Info {
            label: t!("Test Device Inputs").into(),
            value: t!("Input unavailable").into(),
        }]
    } else {
        tests
    }
}

fn selected_calibration_inputs(tests: Vec<Row>, key: &str) -> Vec<Row> {
    tests.into_iter().filter(|row| matches!(row,
        Row::Button { key: actual, act: Act::TestController(_), .. } if actual == key)).collect()
}

#[cfg(test)]
pub(super) fn controller_calibration_rows(bp: &BigPicture, snapshot: &client::DetectionSnapshot) -> Vec<Row> {
    controller_calibration_rows_with_context(bp, &Context::default(), snapshot)
}

pub(super) fn controller_calibration_rows_with_context(
    bp: &BigPicture, ctx: &Context, snapshot: &client::DetectionSnapshot,
) -> Vec<Row> {
    calibration_rows_with_inputs(pad_test::settings_device_rows(
        bp, ctx, snapshot, pad_test::TestOrigin::CalibrationReadOnly,
    ))
}

fn keep_selected_calibration_focus(bp: &mut BigPicture, key: &str, has_input: bool) {
    // The selected target disappeared under focus. Land on Back, not another
    // controller or Refresh. Leave independently focused controls untouched.
    if !has_input && bp.focus.current == Some(controller_calibration_row_id(key)) {
        focus_device_detail(bp, CONTROLLER_CALIBRATION_BACK, Some(0));
    }
}

fn calibration_rows_with_inputs(tests: Vec<Row>) -> Vec<Row> {
    let mut rows = vec![
        Row::Button {
            key: CONTROLLER_CALIBRATION_BACK.into(),
            icon: icons::CARET_LEFT,
            label: t!("Controller").into(),
            danger: false,
            checked: false,
            act: Act::BackControllerCalibration,
        },
    ];
    rows.extend(input_selector_rows(tests));
    rows.push(controller_refresh_row());
    rows
}

#[cfg(test)]
mod ui_w06_settings_controller {
    use super::*;

    fn fixture_pad(id: &str) -> client::DetectedController {
        client::DetectedController {
            id: id.into(), name: "Twin".into(), backend: "SDL3",
            family: client::ControllerFamily::Xbox, vendor_id: 0, product_id: 0,
            connection: client::ConnectionKind::Wired, slot: None, battery_percent: None,
            has_rumble: false, has_gyro: false, live: Default::default(),
        }
    }

    #[test]
    fn m34u_inventory_final_labels_avoid_literal_prefixes() {
        let names = ["Twin", "Twin", "#1 · Twin", "#2 · Another", "Solo"];
        let keys = [("SDL3", "private-a"), ("SDL3", "private-b"), ("SDL3", "private-c"),
            ("evdev", "private-d"), ("SDL3", "private-e")];
        let mut first = names.map(str::to_owned);
        disambiguate_inventory_labels(&mut first, &keys);
        assert_eq!(first, ["#3 · Twin", "#4 · Twin", "#1 · Twin", "#2 · Another", "Solo"]);
        assert!(!first.iter().any(|s| s.contains("private") || s.contains("SDL3")));
        assert_eq!(first.iter().collect::<std::collections::BTreeSet<_>>().len(), names.len());
        for order in [[4, 3, 2, 1, 0], [1, 3, 0, 2, 4], [2, 4, 1, 0, 3]] {
            let mut reordered = order.map(|i| names[i].to_owned());
            disambiguate_inventory_labels(&mut reordered, &order.map(|i| keys[i]));
            assert_eq!(reordered, order.map(|i| first[i].clone()));
        }
    }

    #[test]
    fn m34u_inventory_cards_keep_render_order_and_exact_action_keys() {
        let ctx = egui::Context::default();
        let mut a = fixture_pad("private-a");
        a.slot = Some(4);
        let mut b = fixture_pad("private-b");
        b.slot = Some(0);
        let mut literal = fixture_pad("private-c");
        literal.name = "#1 · Twin".into();
        let mut unknown = fixture_pad("");
        unknown.name = "Twin".into();
        let mut pads = [b, a, literal, unknown];
        let expected = ["#4 · Twin", "#3 · Twin", "#1 · Twin", "#2 · Twin"];
        let read_cards = |pads: &[client::DetectedController]| {
            personalized_inventory_cards(&ctx, pads).into_iter().map(|row| match row {
                Row::Button { key, label, .. } => (Some(key), label),
                Row::Info { label, .. } => (None, label),
                _ => panic!("not a connected-inventory card"),
            }).collect::<Vec<_>>()
        };
        let before = read_cards(&pads);
        assert_eq!(before.iter().map(|(_, label)| label.as_str()).collect::<Vec<_>>(), expected);
        assert!(before[3].0.is_none(), "display ordinal must not confer an action");
        if !native_source_required() {
            for (pad, (key, _)) in pads[..3].iter().zip(&before[..3]) {
                let expected = pad_details::ControllerInstance::current(&pads, pad).unwrap().row_key();
                assert_eq!(key.as_deref(), Some(expected.as_str()));
            }
        }
        pads.swap(0, 1);
        assert_eq!(read_cards(&pads), [before[1].clone(), before[0].clone(), before[2].clone(), before[3].clone()]);
    }

    #[test]
    fn m34u_inventory_long_visible_prefix_survives_settings_card_wrap() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let base = if lang == i18n::Lang::English {
                    "Twin Controller ".repeat(5).trim_end().to_owned()
                } else {
                    "并排的同名控制器".repeat(9)
                };
                let mut labels = [base.clone(), base.clone(), format!("#1 · {base}")];
                disambiguate_inventory_labels(&mut labels, &[("SDL3", "a"), ("SDL3", "b"), ("SDL3", "c")]);
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                for scale in [1.0, 1.5] {
                    let row = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 96.0 * scale));
                    let field = gap3::gap18_inventory_field(row, scale, None).expect("inventory field");
                    let (field, _) = gap3::inventory_transport_field(field, 80.0 * scale, scale);
                    let mut painted = Vec::new();
                    let mut output = ctx.run_ui(Default::default(), |ui| {
                        for (i, label) in labels.iter().enumerate() {
                            let galley = layout_wrapped(ui.painter(), label, egui::FontId::proportional(16.0 * scale),
                                egui::Color32::WHITE, field.title.width(), 2);
                            painted.push(galley.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| g.chr)).collect::<String>());
                            ui.painter().galley(egui::pos2(field.title.left(), 24.0 + i as f32 * 96.0 * scale), galley, egui::Color32::WHITE);
                        }
                    });
                    textures.finish(&mut output);
                    for (text, expected) in painted.iter().zip(["#2", "#3", "#1"]) {
                        assert!(text.starts_with(expected), "{lang:?}/{scale}: {text:?}");
                    }
                }
            });
        }
    }

    fn fixture_page() -> BigPicture {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp
    }


    #[test]
    fn m57l_calibration_save_failure_belongs_to_the_still_current_visit() {
        let err = Err(std::io::ErrorKind::PermissionDenied.into());
        assert!(should_report_calibration_save_failure(&err, || true));
        assert!(!should_report_calibration_save_failure(&err, || false));
        assert!(!should_report_calibration_save_failure(&Ok(()), ||
            panic!("successful commits must not recheck failure feedback")));
    }

    #[test]
    fn m43l_calibration_reset_review_uses_fresh_exact_scope_and_preserves_peer() {
        let ctx = egui::Context::default();
        let mut bp = fixture_page();
        bp.active = true;
        let mut pad = fixture_pad("target");
        pad.vendor_id = 1;
        pad.product_id = 2;
        let roster = client::DetectionSnapshot { controllers: vec![pad.clone()], ..Default::default() };
        let (_, visit) = detail_test_fixture(&mut bp, &ctx, &roster, &pad, Some(7));
        let target = unique_calibration_target(&pad, &roster.controllers, current_wake_epoch(), |_| Some(7)).unwrap();
        let scope = CalibrationResetScope {
            account: Some(pad_details::DevicePreferenceScope { owner: 5, epoch: 3 }),
            login: 3, visit: bp.page_focus_epoch, since: bp.page_since.to_bits(),
            wake: current_wake_epoch(), context: 1, steam: true, in_game: false,
        };
        let mut before = client::ControllerSettings::default();
        before.calibration.left_deadzone = 0.35;
        let mut peer = client::PadCalibration::default();
        peer.right_deadzone = 0.40;
        before.set_device_calibration("peer", peer);
        let device = CalibrationResetTarget::Device(visit.owner, target.clone());
        let mut review = CalibrationResetReview { scope, target: device, before: before.clone(),
            nonce: 4, opened: 8, rendered: None };

        assert!(before.device_calibrations.get(&target.key).is_none(), "initially inherits");
        assert!(!review.fresh(Some(scope), &before, 4, 9), "unpresented choice is inert");
        review.rendered = Some(8);
        assert!(!review.fresh(Some(scope), &before, 4, 8), "opening A cannot confirm");
        assert!(!review.fresh(Some(scope), &before, 5, 9), "another review");
        assert!(!review.fresh(Some(scope), &before, 4, 10), "unpainted gap");
        for changed in [
            CalibrationResetScope { account: None, ..scope },
            CalibrationResetScope { login: 4, ..scope },
            CalibrationResetScope { visit: scope.visit.wrapping_add(1), ..scope },
            CalibrationResetScope { wake: scope.wake.wrapping_add(1), ..scope },
            CalibrationResetScope { context: 2, ..scope },
        ] {
            assert!(!review.fresh(Some(changed), &before, 4, 9));
        }
        let mut changed = before.clone();
        changed.calibration.left_deadzone = 0.27;
        assert!(!review.fresh(Some(scope), &changed, 4, 9), "CAS before image changed");
        assert!(review.fresh(Some(scope), &before, 4, 9));
        assert_ne!(review.row_key(false), review.row_key(true));

        let next = review.target.replacement(&before);
        assert_eq!(next.calibration, before.calibration);
        assert_eq!(next.device_calibrations.get(&target.key), Some(&client::PadCalibration::default()));
        assert_eq!(next.calibration_for("peer"), peer);
        let global = CalibrationResetTarget::Global.replacement(&before);
        assert_eq!(global.calibration, client::PadCalibration::default());
        assert_eq!(global.device_calibrations, before.device_calibrations);

        let expected_opener = controller_calibration_row_id(review.target.opener());
        bp.settings.calibration_reset_review = Some(review);
        assert!(super::super::consume_active_settings_back(&mut bp), "B/Escape is claimed before detail navigation");
        assert!(bp.settings.calibration_reset_review.is_none());
        assert_eq!(bp.focus.current, Some(expected_opener));
        assert!(before.device_calibrations.get(&target.key).is_none(), "Back never creates a device override");
    }

    #[test]
    fn w53_legacy_repeat_row_projects_only_the_effective_tier() {
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                for raw in [0u8, 1, 2, 3, 255] {
                    let expected = if raw <= 2 { raw } else { 1 };
                    let Row::Choice { value, at_start, at_end, step, .. } = held_repeat_row(raw)
                        else { unreachable!() };
                    assert_eq!(value, speed_name(expected));
                    assert_eq!((at_start, at_end), (expected == 0, expected == 2));
                    let menu = step.menu.unwrap();
                    assert_eq!(menu.selected, Some(expected as usize));
                    assert_eq!(menu.entries.iter().map(|entry| entry.1.as_str()).collect::<Vec<_>>(),
                        [speed_name(0), speed_name(1), speed_name(2)]);
                }
            });
        }
    }

    // The full root reads platform-specific capability fields unrelated to the
    // repeat tier. Use the existing isolated Windows demo host here; the
    // row projection and fake-clock input regressions stay cross-platform.
    #[cfg(target_os = "windows")]
    #[test]
    fn w53_legacy_repeat_tier_native_row_and_explicit_choice_match_runtime() {
        super::super::tests::with_slim_settings_host(|ctx, app| {
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(ctx);
            let id = controller_calibration_row_id("ctrl-repeat");
            assert_eq!(crate::app::Prefs::default().bigpicture_repeat, 1);
            for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
                crate::builtin::with_language(lang, || {
                    for (scale, width) in [(1.42, 440.0), (1.42 * 1.5, 620.0)] {
                        for raw in [0u8, 1, 2, 3, 255] {
                            let expected = if raw <= 2 { raw } else { 1 };
                            let mut bp = fixture_page();
                            bp.active = true;
                            apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                            bp.sync_skin_with_ctx(ctx);
                            gap18_inventory::enter(&mut bp);
                            app.prefs.bigpicture_repeat = raw;
                            let project = |bp: &mut BigPicture, prefs: &crate::app::Prefs, pads: Vec<client::DetectedController>| {
                                let devices = client::DetectionSnapshot { controllers: pads, ..Default::default() };
                                let rows = controller_root_rows(bp, ctx, true, prefs, &Default::default(), &devices, None);
                                gap18_inventory::project(settings_rows_for_skin(bp, rows, true), true)
                                    .into_iter().find(|row| matches!(row, Row::Choice { key, .. } if key == "ctrl-repeat"))
                                    .expect("actual Advanced controller row")
                            };
                            let check_row = |row: &Row| {
                                let Row::Choice { value, at_start, at_end, step, .. } = row else { unreachable!() };
                                assert_eq!(value, speed_name(expected));
                                assert_eq!((*at_start, *at_end), (expected == 0, expected == 2));
                                let menu = step.menu.as_ref().unwrap();
                                assert_eq!(menu.selected, Some(expected as usize));
                                assert_eq!(menu.entries.iter().map(|entry| entry.1.as_str()).collect::<Vec<_>>(),
                                    [speed_name(0), speed_name(1), speed_name(2)]);
                            };
                            let row = project(&mut bp, &app.prefs, vec![fixture_pad("fixture-a")]);
                            check_row(&row);
                            // Changing the synthetic connected controller must not affect global repeat.
                            check_row(&project(&mut bp, &app.prefs, vec![fixture_pad("fixture-b")]));
                            check_row(&project(&mut bp, &app.prefs, vec![]));
                            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width + 48.0, 360.0));
                            let area = screen.shrink2(vec2(18.0, 18.0));
                            bp.focus.current = Some(id);
                            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                                ..Default::default() }, |ui| {
                                let readout = held_repeat_row(app.prefs.bigpicture_repeat);
                                let mut actions = Vec::new();
                                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                                    s: scale, view: screen, pad: 24.0, now: 1.0,
                                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                                bp.focus.begin(ui, None, false);
                                let pass = SettingsRowPass { area, rows_top: area.top(), x: area.left(), width: area.width(),
                                    header_scrolls: false, reduced_motion: true, steam_skin: true, steam_launcher: true,
                                    launcher_page_scale: Some(scale), reference: None, gap_style: None, gap_group: None,
                                    gap2: false, gap2_system: false, gap7_screen: false, gap8_downloads: false,
                                    gap1b_cards: false, gap19_security: false, download_unit: None, controller_inventory: false,
                                    visible_controller_cards: 0, gap18_inventory: false, gap18_advanced: true,
                                    security_grouped: false, security_more_open: false, security_more_id: Id::NULL,
                                    skin_overlay: false, dir: None };
                                let body = W21BodyInput { native: true, active: true, scrolling: false,
                                    direction: None, clip: area.intersect(ui.clip_rect()), reveal: std::cell::Cell::new(None) };
                                let painted = pass.render(&mut bp, ui, &mut f, vec![readout], &body);
                                assert_eq!(painted.rendered_rows.iter().map(|r| r.0).collect::<Vec<_>>(), [id]);
                                assert!(painted.picked.is_none() && painted.picked_step.is_none());
                                bp.focus.end(&[], nav_id(CONTROLLER));
                                assert!(actions.is_empty());
                            });
                            textures.finish(&mut out);
                            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                                if t.galley.text().contains(speed_name(expected)) && !t.galley.elided)),
                                "real row must paint the effective value in both languages/scales");
                            assert_eq!(app.prefs.bigpicture_repeat, raw, "idle paint never rewrites raw preference");

                            let Row::Choice { label, value, step, .. } = row else { unreachable!() };
                            let origin = ListedChoiceOrigin { section: CONTROLLER, row: id, title: label,
                                value, options: step.menu.as_ref().unwrap().clone() };
                            bp.settings.listed_dropdown.route_row(ctx, origin, step, true);
                            let (opened, _) = bp.settings.listed_dropdown.opened.as_ref().unwrap();
                            assert_eq!(opened.options.selected, Some(expected as usize));
                            assert_eq!(bp.settings.listed_dropdown.close(ctx), Some((CONTROLLER, id)));
                            assert_eq!(app.prefs.bigpicture_repeat, raw, "Cancel must not dispatch a preference edit");
                            assert!(gap18_inventory::back(&mut bp));
                            assert_eq!(app.prefs.bigpicture_repeat, raw, "Back must preserve the raw legacy tier");
                            gap18_inventory::enter(&mut bp);
                            let edit = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, change| {
                                let Row::Choice { step, .. } = held_repeat_row(app.prefs.bigpicture_repeat)
                                    else { unreachable!() };
                                let mut actions = Vec::new();
                                let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                                    s: scale, view: screen, pad: 24.0, now: 2.0,
                                    x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                                (step.run)(bp, &mut f, ctx, change);
                                assert!(actions.is_empty());
                            };
                            edit(&mut bp, app, ChoiceChange::Pick(99));
                            edit(&mut bp, app, ChoiceChange::Step(0));
                            assert_eq!(app.prefs.bigpicture_repeat, raw);
                            edit(&mut bp, app, ChoiceChange::Step(-1));
                            assert_eq!(app.prefs.bigpicture_repeat, expected.saturating_sub(1));
                            app.prefs.bigpicture_repeat = raw;
                            edit(&mut bp, app, ChoiceChange::Step(1));
                            assert_eq!(app.prefs.bigpicture_repeat, (expected + 1).min(2));
                            app.prefs.bigpicture_repeat = raw;
                            edit(&mut bp, app, ChoiceChange::Pick(2));
                            assert_eq!(app.prefs.bigpicture_repeat, 2, "only an explicit Fast choice persists Fast");
                        }
                    }
                });
            }
        });
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn w53_idle_timeout_is_one_global_readout_across_hotplug_back_and_reentry() {
        // The full controller root reads existing global profile fields. Use a
        // private demo profile in a fresh process, never the developer's config.
        const CHILD: &str = "AURORA_W53_IDLE_READOUT_TEST";
        if std::env::var_os(CHILD).is_none() {
            let name = concat!(module_path!(), "::w53_idle_timeout_is_one_global_readout_across_hotplug_back_and_reentry");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1, "--test-threads=1"])
                .env(CHILD, "1").env_remove("AURORA_ODIN_SESSION").output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"), "{stdout} {}",
                String::from_utf8_lossy(&output.stderr));
            return;
        }
        let profile = client::store::begin_demo_preview(["--demo", "--no-local", "--no-auto-login"])
            .unwrap().expect("isolated private profile");
        assert_eq!(client::store::config_dir(), profile.path());
        crate::builtin::with_language(i18n::Lang::English, || {
            let mut bp = fixture_page();
            let ctx = egui::Context::default();
            let title = "Idle Gamepad Shutdown Timeout";
            let project = |bp: &mut BigPicture, pads: &[client::DetectedController]| {
                let advanced = bp.settings.gap18_advanced_parent.is_some();
                let devices = client::DetectionSnapshot { controllers: pads.to_vec(), ..Default::default() };
                // No owner/order scope, so the root cannot poll for live reorder data.
                let rows = controller_root_rows(bp, &ctx, true, &Default::default(),
                    &Default::default(), &devices, None);
                gap18_inventory::project(settings_rows_for_skin(bp, rows, true), advanced)
            };
            let mut twins = [fixture_pad("a"), fixture_pad("b")];
            let advanced = controller_calibration_row_id(gap18_inventory::ADVANCED);
            for (visit, count) in [0, 1, 2, 1, 0].into_iter().enumerate() {
                assert!(project(&mut bp, &twins[..count]).iter().all(|r|
                    !matches!(r, Row::Info { label, .. } if label == title)));
                let offset = 32.0 + visit as f32;
                let target = offset + 12.0;
                bp.settings.last_row_index = Some(visit);
                bp.scroller("rows").pos = offset;
                bp.scroller("rows").target = target;
                gap18_inventory::enter(&mut bp);
                // Match the native settings host: projecting rows alone
                // does not apply the queued focus transition.
                apply_controller_calibration_transition(&mut bp);
                let leaf_focus = bp.focus.current.expect("Advanced focus applied");
                assert_ne!(leaf_focus, advanced);
                let rows = project(&mut bp, &twins[..count]);
                let shown: Vec<_> = rows.iter().filter_map(|r| match r {
                    Row::Info { label, value } if label == title => Some(value.as_str()),
                    _ => None,
                }).collect();
                assert_eq!(shown, ["Not available in Aurora"]);
                assert!(!rows.iter().any(|r| matches!(r, Row::Choice { label, .. }
                    | Row::Button { label, .. } | Row::Toggle { label, .. } if label == title)));
                assert!(bp.settings.listed_dropdown.opened.is_none());
                assert!(gap18_inventory::back(&mut bp));
                assert_eq!(bp.focus.current, Some(leaf_focus), "Back queues focus until the parent frame");
                assert_eq!(bp.settings.controller_calibration_transition, Some((advanced, Some(visit))));
                apply_controller_calibration_transition(&mut bp);
                assert_eq!(bp.focus.current, Some(controller_calibration_row_id(gap18_inventory::ADVANCED)));
                assert_eq!(bp.settings.last_row_index, Some(visit));
                assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (offset, target));
                assert!(!gap18_inventory::back(&mut bp), "duplicate Back must not repeat the return");
                assert!(bp.settings.controller_calibration_transition.is_none());
                assert_eq!(bp.focus.current, Some(advanced));
                twins.reverse(); // Same name, different surviving connection.
            }
        });
    }

    #[test]
    fn w53_idle_timeout_native_info_wraps_zh_en_in_narrow_auto_and_manual_layouts() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut metrics = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
                let Some(Row::Info { label, value }) = advanced_idle_timeout_readout(true, lang)
                    else { continue };
                for (width, scale) in [(176.0, 1.0), (220.0, 1.25), (248.0, 1.5)] {
                    let inset = steam_skin_settings::settings_field_inset(width, scale);
                    let inner = (width - 2.0 * inset).max(1.0);
                    let font = egui::FontId::proportional(16.0 * scale);
                    let title = layout_wrapped(ui.painter(), &label, font.clone(),
                        steam_skin_settings::COLOR_INFO_LABEL, inner, usize::MAX);
                    let status = layout_wrapped(ui.painter(), &value, font,
                        steam_skin_settings::COLOR_INFO_VALUE, inner, usize::MAX);
                    let height = SettingsPageLayout::steam_wrapped_info_row_height(
                        title.size().y, status.size().y, scale);
                    let row = Rect::from_min_size(pos2(4.0, 4.0), vec2(width, height));
                    let gap = 6.0 * scale;
                    let top = row.center().y - (title.size().y + gap + status.size().y) / 2.0;
                    let origin = pos2(row.left() + inset, top);
                    let top_bounds = Rect::from_min_size(origin, title.size());
                    let bottom_bounds = Rect::from_min_size(
                        pos2(origin.x, top_bounds.bottom() + gap), status.size());
                    metrics.push((title.job.text == label && status.job.text == value,
                        !title.elided && !status.elided,
                        row.contains_rect(top_bounds) && row.contains_rect(bottom_bounds)
                            && top_bounds.bottom() < bottom_bounds.top()));
                    steam_skin_settings::paint_wrapped_settings_info(ui.painter(), row, inset, title, status, scale);
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        assert_eq!(metrics, vec![(true, true, true); 6]);
    }

    #[test]
    fn m26l_game_rumble_uses_device_override_and_inheritance_without_touching_peer() {
        let mut cfg = client::ControllerSettings::default();
        cfg.calibration.rumble_enabled = true;
        cfg.calibration.left_deadzone = 0.17;
        let global = cfg.calibration;
        let a = "1234:0001";
        let b = "1234:0002";
        let mut pad = fixture_pad("a");
        pad.vendor_id = 0x1234;
        pad.product_id = 1;
        pad.has_rumble = true;
        let pads = [pad.clone()];
        let endpoint = pad_details::DetailEndpoint::select(&pads, &pad).unwrap();
        let owner = DeviceDetailVisit { endpoint, source: DetailSourceStamp {
            generation: Some(1), native: None, fallback: None, wake: 7,
        }, name: pad.name.clone(), lost: false,
            scope: Some(pad_details::DevicePreferenceScope { owner: 1, epoch: 1 }), nonce: 1 };
        let target = unique_calibration_target(&pad, &pads, 7, |_| Some(1)).unwrap();
        assert_eq!(target.key, a);
        let shown = cfg.calibration_for(a);
        assert!(device_calibration_matches(&cfg, a, shown, None));
        let Row::Toggle { on, note, .. } =
            device_game_rumble_row(Some((&owner, &target)), true, &cfg) else { panic!() };
        assert!(on);
        assert_eq!(note, t!("Use global calibration"));
        toggle_device_rumble(&mut cfg, a, shown);
        assert_eq!(cfg.calibration, global);
        assert_eq!(cfg.calibration_for(b), global);
        assert!(!cfg.calibration_for(a).rumble_enabled);
        let Row::Toggle { on, note, .. } =
            device_game_rumble_row(Some((&owner, &target)), true, &cfg) else { panic!() };
        assert!(!on);
        assert_eq!(note, t!("Per-controller calibration"));
        assert_eq!(cfg.calibration_for(a).left_deadzone, global.left_deadzone);
        assert!(!cfg.device_calibrations.contains_key(b));
        assert!(!device_calibration_matches(&cfg, a, shown, None), "old paint cannot replay");
        let a_off = cfg.calibration_for(a);
        toggle_device_rumble(&mut cfg, a, a_off);
        assert!(cfg.calibration_for(a).rumble_enabled);
        cfg.calibration.rumble_enabled = false;
        assert!(cfg.calibration_for(a).rumble_enabled, "explicit override does not follow global");
        assert!(!cfg.calibration_for(b).rumble_enabled, "peer still inherits");
        assert!(!device_calibration_matches(&cfg, b, global, None));
        cfg.clear_device_calibration(a);
        assert!(!cfg.calibration_for(a).rumble_enabled);
        assert_eq!(cfg.calibration_for(a), cfg.calibration_for(b));
        assert!(matches!(device_game_rumble_row(None, true, &cfg), Row::Info { .. }));
        assert!(matches!(device_game_rumble_row(None, false, &cfg), Row::Info { .. }));
        assert!(matches!(device_game_rumble_row(Some((&owner, &target)), false, &cfg), Row::Info { .. }));
        let mut lost = pad.clone();
        lost.has_rumble = false;
        assert!(owner.endpoint.resolve(&[lost]).is_none(), "motor capability loss retires the exact visit");
    }

    #[test]
    fn w52_wizard_device_focus_tracks_reorder_but_retires_same_id_reconnect() {
        let ctx = Context::default();
        let mut bp = fixture_page();
        let panel = ControllerPanel::Calibration(controller_wizard::Step::RightStick);
        let visit = controller_wizard::WizardVisit::capture(Some(panel), 1, 0, ctx.viewport_id()).unwrap();
        let key = controller_calibration_row_id(&pad_details::controller_test_row_key(&fixture_pad("same-id")));
        let other = controller_calibration_row_id(&pad_details::controller_test_row_key(&fixture_pad("other")));
        let row = |id, generation| WizardTestRow { id, generation: Some(generation), name: "twin".into(), has_gyro: false };
        bp.focus.current = Some(key);
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![row(key, 7), row(other, 8)]);
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![row(other, 8), row(key, 7)]);
        assert_eq!(bp.focus.current, Some(key));
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![row(other, 8), row(key, 9)]);
        let refresh = controller_calibration_row_id("ctrl-refresh");
        assert_eq!(bp.focus.current, Some(refresh));
        assert_eq!(bp.settings.last_focus, Some(refresh));
        // Even if the user explicitly picked the new generation, a later
        // removal must not move that selection onto the remaining twin.
        bp.focus.current = Some(key);
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![row(other, 8)]);
        assert_eq!(bp.focus.current, Some(refresh));
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![row(key, 10), row(other, 8)]);
        assert_eq!(bp.focus.current, Some(refresh));
    }


    #[test]
    fn m46u_wizard_reorder_keeps_qualified_device_when_its_caption_refreshes() {
        let ctx = Context::default();
        let mut bp = fixture_page();
        let panel = ControllerPanel::Calibration(controller_wizard::Step::RightStick);
        let visit = controller_wizard::WizardVisit::capture(Some(panel), 1, 0, ctx.viewport_id()).unwrap();
        let target = controller_calibration_row_id(&pad_details::controller_test_row_key(&fixture_pad("selected")));
        let peer = controller_calibration_row_id(&pad_details::controller_test_row_key(&fixture_pad("other")));
        let old = WizardTestRow { id: target, generation: Some(7), name: "Twin".into(), has_gyro: false };
        let sibling = WizardTestRow { id: peer, generation: Some(8), name: "Twin".into(), has_gyro: false };
        let renamed = WizardTestRow { name: "Twin Controller".into(), ..old.clone() };
        bp.focus.current = Some(target);
        bp.settings.last_focus = Some(target);
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![old, sibling.clone()]);
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![sibling.clone(), renamed.clone()]);
        assert_eq!(bp.focus.current, Some(target), "same qualified connection owns the repainted row");
        assert_eq!(bp.settings.last_focus, Some(target));
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![sibling.clone()]);
        let refresh = controller_calibration_row_id("ctrl-refresh");
        assert_eq!(bp.focus.current, Some(refresh));
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![sibling, renamed]);
        assert_eq!(bp.focus.current, Some(refresh), "a removed target cannot inherit its old focus");
    }

    #[test]
    fn m46u_wizard_never_retains_a_duplicated_live_row_identity() {
        let ctx = Context::default();
        let mut bp = fixture_page();
        let panel = ControllerPanel::Calibration(controller_wizard::Step::Gyro);
        let visit = controller_wizard::WizardVisit::capture(Some(panel), 1, 0, ctx.viewport_id()).unwrap();
        let target = controller_calibration_row_id(&pad_details::controller_test_row_key(&fixture_pad("selected")));
        let row = WizardTestRow { id: target, generation: Some(7), name: "Twin".into(), has_gyro: true };
        let other_generation = WizardTestRow { generation: Some(9), ..row.clone() };
        bp.focus.current = Some(target);
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![row.clone()]);
        reconcile_wizard_test_rows(&mut bp, &ctx, visit, vec![other_generation, row]);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id("ctrl-refresh")));
    }


    #[test]
    fn m27u_gyro_wizard_back_returns_to_deadzone_and_replacement_retires_last_focus() {
        let ctx = Context::default();
        let mut bp = fixture_page();
        let gyro_panel = ControllerPanel::Calibration(controller_wizard::Step::Gyro);
        assert!(open_controller_panel(&mut bp, gyro_panel));
        apply_controller_calibration_transition(&mut bp);
        let gyro_visit = controller_wizard::WizardVisit::capture(
            current_controller_panel(&bp), bp.page_focus_epoch, current_wake_epoch(), ctx.viewport_id(),
        ).unwrap();
        assert!(gyro_visit.admits(controller_wizard::TestOrigin::WizardGyro, Some(gyro_visit)));

        // When focus was cleared on return from an input test and the focused
        // gyro controller is replaced with a new generation, last_focus must
        // redirect to Refresh instead of inheriting the replacement card.
        let pad_key = controller_calibration_row_id(&pad_details::controller_test_row_key(&fixture_pad("gyro-a")));
        let row = |generation| WizardTestRow {
            id: pad_key, generation: Some(generation), name: "Gyro Pad".into(), has_gyro: true,
        };
        bp.focus.current = None;
        bp.settings.last_focus = Some(pad_key);
        reconcile_wizard_test_rows(&mut bp, &ctx, gyro_visit, vec![row(7)]);
        reconcile_wizard_test_rows(&mut bp, &ctx, gyro_visit, vec![row(8)]);
        let refresh = controller_calibration_row_id("ctrl-refresh");
        assert_eq!(bp.focus.current, Some(refresh));
        assert_eq!(bp.settings.last_focus, Some(refresh));

        // B/Back from Gyro step returns to Right Stick deadzone and retires
        // the old Gyro WizardVisit admission.
        assert!(navigate_controller_panel(&mut bp, false));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(current_controller_panel(&bp), Some(ControllerPanel::Calibration(controller_wizard::Step::RightStick)));
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id("ctrl-rdz")));
        let after_back = controller_wizard::WizardVisit::capture(
            current_controller_panel(&bp), bp.page_focus_epoch, current_wake_epoch(), ctx.viewport_id(),
        );
        assert!(!gyro_visit.admits(controller_wizard::TestOrigin::WizardGyro, after_back));
    }

    #[test]
    fn m43b_stick_editor_rejects_unconfirmed_axes_expired_publication_and_old_grant() {
        let mut live = client::LiveInput::default();
        let mut feed = StickFeed::default();
        let t0 = Instant::now();
        assert_eq!(pad_test::calibration_stick_axes(&live), [None, None]);
        live.pad_test.axes = [Some(true), Some(true), Some(true), Some(true), None, None];
        live.raw_lx = 0.10; live.raw_ly = -0.30;
        live.lx = 0.0; live.ly = -0.20;
        live.raw_rx = 0.74; live.raw_ry = 0.20; live.rx = 0.60; live.ry = 0.05;
        let axes = pad_test::calibration_stick_axes(&live);
        assert_eq!(axes, [Some([0.10, -0.30, 0., -0.20]), Some([0.74, 0.20, 0.60, 0.05])]);
        feed.publish(Some((axes, true)), t0);
        let orig = feed.epoch;
        assert!(feed.allows(0, orig[0], t0) && feed.allows(1, orig[1], t0));
        live.ry = f32::NAN;
        let missing = pad_test::calibration_stick_axes(&live);
        assert_eq!(missing, [axes[0], None]);
        feed.publish(Some((missing, true)), t0);
        assert!(feed.allows(0, orig[0], t0));
        assert!(!feed.allows(1, orig[1], t0));
        feed.publish(Some((axes, true)), t0);
        assert!(!feed.allows(1, orig[1], t0), "old control cannot spend a recovered side");
        let t1 = t0 + STICK_SAMPLE_AGE;
        assert!(!feed.allows(0, orig[0], t1));
        feed.publish(Some((axes, false)), t1);
        assert!(feed.fresh(t1) && feed.axes == axes, "exact pad may be observed when model-key writes are ambiguous");
        assert!(!feed.publish_if_current(0, feed.epoch[0], t1, true, &mut || panic!("ambiguous")));
        feed.publish(Some((axes, true)), t1);
        assert!(!feed.publish_if_current(0, orig[0], t1, true, &mut || panic!("old visit")));
        assert!(!feed.publish_if_current(0, feed.epoch[0], t1, false, &mut || panic!("wake")));
        assert!(feed.publish_if_current(0, feed.epoch[0], t1, true, &mut || true));
        feed.publish(None, t1);
        feed.publish(Some((axes, true)), t1);
        assert!(!feed.fresh(t1), "disconnect cannot rebind this visit to a same-name pad");
    }

    #[test]
    fn m43b_selected_stick_step_only_changes_displayed_side_on_original_override() {
        let mut cfg = client::ControllerSettings::default();
        cfg.calibration.left_deadzone = 0.13;
        cfg.calibration.right_deadzone = 0.41;
        let mut peer = cfg.calibration;
        peer.rumble_enabled = !peer.rumble_enabled;
        cfg.set_device_calibration("other", peer);
        let first = step_selected_stick(&cfg, "selected", 1, cfg.calibration_for("selected"), None, -1).unwrap();
        assert_eq!(first.calibration, cfg.calibration);
        assert_eq!(first.calibration_for("other"), peer);
        let mut expected = cfg.calibration; expected.right_deadzone = 0.40;
        assert_eq!(first.calibration_for("selected"), expected);
        assert!(step_selected_stick(&first, "selected", 0, cfg.calibration, None, 1).is_none());
        let both = step_selected_stick(&first, "selected", 0, expected, Some(expected), 1).unwrap();
        expected.left_deadzone = 0.15;
        assert_eq!(both.calibration_for("selected"), expected);
        assert_eq!(both.calibration, cfg.calibration);
        assert_eq!(both.calibration_for("other"), peer);
        assert!(step_selected_stick(&both, "selected", 1, expected, None, 1).is_none());
    }

    #[test]
    fn m43b_selected_calibration_rows_keep_read_only_test_separate_and_restore_parent() {
        let ctx = egui::Context::default();
        let mut bp = fixture_page();
        bp.active = true;
        let mut pad = fixture_pad("present");
        pad.vendor_id = 1; pad.product_id = 2;
        let roster = client::DetectionSnapshot { controllers: vec![pad.clone()], ..Default::default() };
        let (_, v) = detail_test_fixture(&mut bp, &ctx, &roster, &pad, Some(10));
        let mut owner = v.owner;
        owner.scope = Some(pad_details::DevicePreferenceScope { owner: 11, epoch: 2 });
        ctx.data_mut(|d| d.insert_temp(device_detail_visit_id(), owner.clone()));
        bp.settings.controller_cache = Some((Instant::now(), roster.clone()));
        assert!(!selected_stick_scope(&bp, &ctx, &owner), "Details Quick Test is not the selected calibration parent");
        assert!(open_device_calibration(&mut bp));
        assert!(selected_stick_scope(&bp, &ctx, &owner));
        let now = Instant::now();
        let mut feed = StickFeed::default();
        feed.publish(Some(([Some([0., 0., 0., 0.]), Some([0.5, 0.2, 0.4, 0.1])], true)), now);
        let mut reader = SelectedStickReadback { visit: 15, generation: 10, wake: 3, owner: owner.clone(),
            painted: [None; 2], feed: std::sync::Arc::new(std::sync::Mutex::new(feed)), _reader: Box::new(()) };
        let target = unique_calibration_target(&pad, &roster.controllers, 3, |_| Some(10)).unwrap();
        let cfg = client::ControllerSettings::default();
        let rows = selected_stick_rows(&mut reader, Some(&target), &cfg, now);
        let [Row::Choice { key: l, note: ln, .. }, Row::Choice { key: r, note: rn, .. }] = rows.as_slice()
            else { panic!("both proven sides should be adjustable") };
        assert_ne!(l, r); assert_ne!(ln, rn);
        assert_eq!(reader.painted, [Some(controller_calibration_row_id(l)), Some(controller_calibration_row_id(r))]);
        assert!(selected_stick_rows(&mut reader, None, &cfg, now).iter().all(|r| matches!(r, Row::Info { .. })));
        reader.owner.scope = None;
        assert!(selected_stick_rows(&mut reader, Some(&target), &cfg, now).iter().all(|r| matches!(r, Row::Info { .. })));
        reader.owner = owner.clone();
        let weak = std::sync::Arc::downgrade(&reader.feed);
        bp.settings.controller_calibration_parent.as_mut().unwrap().stick_readback = Some(reader);
        assert!(close_controller_calibration(&mut bp));
        assert!(weak.upgrade().is_none(), "parent exit drops its subscription and sample");
        assert!(!selected_stick_scope(&bp, &ctx, &owner));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(&owner.endpoint.card_key())));

        // Reopening creates a new visit. Cross-page navigation must drop even
        // if the Settings parent never has a chance to paint another frame.
        let (_, reopened) = detail_test_fixture(&mut bp, &ctx, &roster, &pad, Some(10));
        assert_ne!(reopened.owner.nonce, owner.nonce);
        assert!(open_device_calibration(&mut bp));
        let feed = std::sync::Arc::new(std::sync::Mutex::new(StickFeed::default()));
        let weak = std::sync::Arc::downgrade(&feed);
        bp.settings.controller_calibration_parent.as_mut().unwrap().stick_readback = Some(
            SelectedStickReadback { visit: 16, generation: 10, wake: 3, owner: reopened.owner,
                painted: [None; 2], feed, _reader: Box::new(()) });
        bp.open(Page::Tab(crate::bigpicture::Tab::Home), 1.0);
        assert!(!matches!(bp.page(), Page::Settings));
        assert!(weak.upgrade().is_none(), "no subscription follows a different page");
    }

    #[test]
    fn w30_ordinary_calibration_target_rejects_duplicate_model_and_changed_generation() {
        let mut a = fixture_pad("a");
        a.vendor_id=0x1234; a.product_id=1;
        let mut b = fixture_pad("b");
        b.vendor_id=0x1234; b.product_id=2;
        let target = unique_calibration_target(&a,&[a.clone(),b.clone()],7, |_| Some(1)).unwrap();
        assert_eq!(target.key,"1234:0001");
        assert_ne!(unique_calibration_target(&a,&[a.clone(),b.clone()],7, |_| Some(2)).unwrap(),target);
        assert_ne!(unique_calibration_target(&a,&[a.clone(),b.clone()],8, |_| Some(1)).unwrap(),target);
        assert!(unique_calibration_target(&a,&[a.clone(),b.clone()],7, |_| None).is_none());
        b.product_id=1;
        assert!(unique_calibration_target(&a,&[a.clone(),b],7, |_| Some(1)).is_none());
        assert!(unique_calibration_target(&a,&[a.clone(),a.clone()],7, |_| Some(1)).is_none());
    }

    #[test]
    fn w50_native_detail_source_requires_the_painted_generation_and_wake() {
        let stamp = |generation, wake| DetailSourceStamp { generation, native: None, fallback: None, wake };
        let first = stamp(Some(7), 11);
        assert!(first.matches(&stamp(Some(7), 11), true));
        assert!(!first.matches(&stamp(Some(8), 11), true)); // same ID/model, new connection
        assert!(!first.matches(&stamp(Some(7), 12), true)); // new wake
        assert!(!first.matches(&stamp(None, 11), true)); // producer no longer knows
        assert!(!stamp(None, 11).matches(&stamp(None, 11), true));
        assert!(!stamp(None, 11).matches(&first, true)); // do not adopt later generation
        assert!(first.matches(&stamp(Some(8), 12), false)); // native-only change
        assert!(!pulse_belongs_to_visit(Some(10), Some(11)));
        assert!(!pulse_belongs_to_visit(None, None));
        assert!(pulse_belongs_to_visit(Some(11), Some(11)));
    }

    #[test]
    fn w52_details_calibration_entry_requires_the_original_native_reader() {
        let ctx = egui::Context::default();
        let mut bp = fixture_page();
        let snapshot = client::DetectionSnapshot { controllers: vec![fixture_pad("a")],
            ..Default::default() };
        let (_, mut visit) = detail_test_fixture(&mut bp, &ctx, &snapshot, &snapshot.controllers[0], None);

        assert!(!details_calibration_entry_supported(None, true));
        assert!(!details_calibration_entry_supported(Some(&visit.owner), true));
        assert!(details_calibration_entry_supported(Some(&visit.owner), false));
        // No native generation and no fallback proof cannot admit a passive
        // reader. The formal calibration gate retains the old contract.
        assert!(visit.owner.resolve_fallback_test(&snapshot.controllers).is_none());
        assert!(visit.owner.source.fallback.is_none());
        visit.owner.source.generation = Some(0);
        assert!(!details_calibration_entry_supported(Some(&visit.owner), true));
        visit.owner.source.generation = Some(17);
        assert!(details_calibration_entry_supported(Some(&visit.owner), true));
        visit.owner.lost = true;
        assert!(!details_calibration_entry_supported(Some(&visit.owner), true));
        assert!(!details_calibration_entry_supported(Some(&visit.owner), false));
    }

    #[test]
    fn w52_selected_calibration_loss_retargets_only_the_disappearing_input() {
        let mut bp = fixture_page();
        let selected = pad_details::controller_test_row_key(&fixture_pad("selected"));
        let other = controller_calibration_row_id(&pad_details::controller_test_row_key(&fixture_pad("other")));
        let selected_row = controller_calibration_row_id(&selected);
        let back = controller_calibration_row_id(CONTROLLER_CALIBRATION_BACK);
        bp.focus.current = Some(other);
        keep_selected_calibration_focus(&mut bp, &selected, false);
        assert_eq!(bp.focus.current, Some(other));
        bp.focus.current = Some(selected_row);
        keep_selected_calibration_focus(&mut bp, &selected, true);
        assert_eq!(bp.focus.current, Some(selected_row));
        keep_selected_calibration_focus(&mut bp, &selected, false);
        assert_eq!(bp.focus.current, Some(back));
        assert_eq!(bp.settings.rows_paused, Some(back));
        assert_eq!(bp.settings.last_row_index, Some(0));
    }

    #[test]
    fn w50_selected_calibration_reader_keeps_detail_host_and_retires_back_to_safe_row() {
        let ctx = egui::Context::default();
        let mut bp = fixture_page();
        let snapshot = client::DetectionSnapshot { controllers: vec![fixture_pad("a"), fixture_pad("b")],
            ..Default::default() };
        bp.settings.controller_cache = Some((Instant::now(), snapshot.clone()));
        let (_, visit) = detail_test_fixture(&mut bp, &ctx, &snapshot, &snapshot.controllers[1], Some(17));
        assert!(visit.matches_host(&bp, &ctx));
        assert!(open_device_calibration(&mut bp));
        assert!(visit.matches_host(&bp, &ctx), "selected reader retains the exact Details visit");
        visit.restore_focus(&mut bp, &ctx, false);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(&visit.owner.endpoint.input_key())));
        visit.restore_focus(&mut bp, &ctx, true);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(CONTROLLER_CALIBRATION_BACK)));
        assert!(!visit.matches_host(&bp, &ctx), "lost visit may not re-arm after a matching ID returns");
        assert!(close_controller_calibration(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(gap18_inventory::ADD)));
    }

    #[test]
    fn ui_w13_details_calibration_back_targets_instance_not_same_name_or_old_index() {
        let mut bp = fixture_page();
        let mut snapshot = client::DetectionSnapshot::default();
        snapshot.controllers = vec![fixture_pad("twin-a"), fixture_pad("twin-b")];
        let instance = pad_details::ControllerInstance::current(&snapshot.controllers, &snapshot.controllers[1]).unwrap();
        let target = controller_calibration_row_id(&instance.row_key());
        bp.settings.last_row_index = Some(1);
        bp.settings.controller_cache = Some((Instant::now(), snapshot.clone()));
        assert!(begin_device_details(&mut bp, instance, &snapshot));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(DEVICE_BACK)));
        assert!(open_device_calibration(&mut bp));
        assert_eq!(current_controller_panel(&bp), Some(ControllerPanel::Tests));
        snapshot.controllers.swap(0, 1);
        bp.settings.controller_cache = Some((Instant::now(), snapshot));
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert!(bp.settings.controller_hub.is_none());
        assert_eq!(current_controller_panel(&bp), None);
        assert_eq!(bp.focus.current, Some(target));
        assert_eq!(bp.settings.last_row_index, None);
    }

    #[test]
    fn ui_w13_disappearing_controller_never_returns_focus_to_the_remaining_twin() {
        let mut bp = fixture_page();
        let mut snapshot = client::DetectionSnapshot::default();
        snapshot.controllers = vec![fixture_pad("twin-a"), fixture_pad("twin-b")];
        let instance = pad_details::ControllerInstance::current(&snapshot.controllers, &snapshot.controllers[1]).unwrap();
        assert!(begin_device_details(&mut bp, instance, &snapshot));
        snapshot.controllers.pop();
        bp.settings.controller_cache = Some((Instant::now(), snapshot));
        assert!(!open_device_calibration(&mut bp));
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(gap18_inventory::ADD)));
    }

    #[test]
    fn w36_device_back_revalidates_live_generation_and_restores_original_scroll() {
        let mut bp = fixture_page();
        let mut snap = client::DetectionSnapshot::default();
        snap.controllers = vec![fixture_pad("twin-a"), fixture_pad("twin-b")];
        let instance = pad_details::ControllerInstance::current(&snap.controllers, &snap.controllers[1]).unwrap();
        let ctx = egui::Context::default();
        assert!(take_device_return_anchor(&ctx).is_none());
        ctx.data_mut(|data| data.insert_temp(device_return_anchor_id(), DeviceReturnAnchor {
            device: instance.clone(), generation: Some(7), scroll: 79.0, scroll_target: 103.0,
        }));
        let mut anchor = take_device_return_anchor(&ctx).expect("the opening device was recorded");
        assert_eq!(anchor.device.row_key(), instance.row_key());
        assert_eq!(anchor.generation, Some(7));
        assert!(take_device_return_anchor(&ctx).is_none());
        bp.settings.controller_cache = Some((Instant::now(), snap.clone()));
        assert!(begin_device_details(&mut bp, instance, &snap));
        assert!(consume_active_settings_back(&mut bp));
        snap.controllers.swap(0, 1);
        restore_live_device_anchor(&mut bp, &mut anchor, &snap.controllers, true, |_| Some(7));
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(&anchor.device.row_key())));
        assert_eq!(bp.settings.last_row_index, None);
        assert_eq!(bp.scroller("rows").pos, 79.0);
        assert_eq!(bp.scroller("rows").target, 103.0);
        restore_live_device_anchor(&mut bp, &mut anchor, &snap.controllers, true, |_| Some(8));
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(gap18_inventory::ADD)));
        assert_eq!(bp.scroller("rows").pos, 0.0);
        restore_live_device_anchor(&mut bp, &mut anchor, &snap.controllers, true, |_| Some(7));
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(gap18_inventory::ADD)));
    }

    #[test]
    fn w52_dock_link_generic_tests_never_inherit_retired_detail_visit() {
        let ctx = egui::Context::default();
        let mut bp = fixture_page();
        let pad = fixture_pad("old-detail");
        let snap = client::DetectionSnapshot { controllers: vec![pad.clone()], ..Default::default() };
        let (_, owner) = detail_test_fixture(&mut bp, &ctx, &snap, &pad, Some(7));
        assert!(owner.matches_host(&bp, &ctx));
        bp.settings.controller_cache = Some((Instant::now(), snap));
        assert!(back_hub(&mut bp));
        // Back and a newly opened generic Tests can occur without an
        // intervening inventory paint. The old context is not a host.
        assert!(device_detail_visit(&ctx).is_some());
        assert!(open_controller_panel(&mut bp, ControllerPanel::Tests));
        assert!(!owner.matches_host(&bp, &ctx));
        retain_selected_detail_visit(&mut bp, &ctx, Some(ControllerPanel::Tests), None);
        assert!(device_detail_visit(&ctx).is_none());
        assert!(bp.settings.controller_calibration_parent.as_ref().unwrap().return_hub.is_none());
    }

    #[test]
    fn w52_dock_link_selected_tests_retain_only_original_endpoint_and_scope() {
        let ctx = egui::Context::default();
        let mut bp = fixture_page();
        let pad = fixture_pad("original");
        let twin = fixture_pad("same-visible-name");
        let snap = client::DetectionSnapshot { controllers: vec![pad.clone(), twin.clone()], ..Default::default() };
        let (_, owner) = detail_test_fixture(&mut bp, &ctx, &snap, &pad, Some(7));
        bp.settings.controller_cache = Some((Instant::now(), snap.clone()));
        assert!(open_device_calibration(&mut bp));
        retain_selected_detail_visit(&mut bp, &ctx, Some(ControllerPanel::Tests), None);
        assert!(owner.matches_host(&bp, &ctx));
        assert_eq!(device_detail_visit(&ctx).unwrap().endpoint, owner.owner.endpoint);
        let parent = bp.settings.controller_calibration_parent.as_mut().unwrap();
        parent.return_hub.as_mut().unwrap().device =
            pad_details::ControllerInstance::current(&snap.controllers, &twin);
        retain_selected_detail_visit(&mut bp, &ctx, Some(ControllerPanel::Tests), None);
        assert!(device_detail_visit(&ctx).is_none());
        assert!(!owner.matches_host(&bp, &ctx));
        let replaced = bp.settings.controller_calibration_parent.as_ref().unwrap()
            .return_hub.as_ref().unwrap().device.as_ref().unwrap();
        assert!(replaced.index(&snap.controllers).is_none());

        let ctx = egui::Context::default();
        let mut bp = fixture_page();
        let (_, owner) = detail_test_fixture(&mut bp, &ctx, &snap, &pad, Some(7));
        bp.settings.controller_cache = Some((Instant::now(), snap.clone()));
        assert!(open_device_calibration(&mut bp));
        retain_selected_detail_visit(&mut bp, &ctx, Some(ControllerPanel::Tests),
            Some(pad_details::DevicePreferenceScope { owner: 41, epoch: 2 }));
        assert!(device_detail_visit(&ctx).unwrap().lost);
        assert!(!owner.matches_host(&bp, &ctx));
        let retired = bp.settings.controller_calibration_parent.as_ref().unwrap()
            .return_hub.as_ref().unwrap().device.as_ref().unwrap();
        assert!(retired.index(&snap.controllers).is_none());
    }

    #[test]
    fn w36_selected_calibration_input_rows_keep_only_the_matching_key() {
        let bp = fixture_page();
        let mut snapshot = client::DetectionSnapshot { controllers: vec![fixture_pad("a"), fixture_pad("b")], ..Default::default() };
        let key_a = pad_details::controller_test_row_key(&snapshot.controllers[0]);
        let key_b = pad_details::controller_test_row_key(&snapshot.controllers[1]);
        let rows = selected_calibration_inputs(pad_test::device_rows(&bp, &snapshot,
            pad_test::TestOrigin::CalibrationReadOnly), &key_b);
        assert!(matches!(rows.as_slice(), [Row::Button {key, act: Act::TestController(_), ..}] if key == &key_b));
        // A duplicate ID in the full roster must remain unaddressable.
        snapshot.controllers.push(fixture_pad("b"));
        let rows = calibration_rows_with_inputs(selected_calibration_inputs(pad_test::device_rows(&bp, &snapshot,
            pad_test::TestOrigin::CalibrationReadOnly), &key_b));
        assert!(rows.iter().any(|row| matches!(row, Row::Info {label,value}
            if label == t!("Test Device Inputs") && value == t!("Input unavailable"))));
        assert!(!rows.iter().any(|row| matches!(row, Row::Button {key,..} if key == &key_a || key == &key_b)));
    }

    #[test]
    fn connected_device_choice_does_not_start_advanced_settings() {
        let picker = |key| choice(key, "Selector", "", "1".into(), true, false,
            menu_step(["1", "2"], Some(0), |_, _, _, _| {}));
        let rows = vec![Row::Info { label: "Controllers".into(), value: "1".into() },
            controller_refresh_row(), picker("fixture-connected-device"),
            picker("ctrl-order-pad-a"), picker("ctrl-hints")];
        let rows = steam_controller_inventory_first(rows, hub_button("fixture-calibration", "",
            Act::BackControllerCalibration));
        let refresh = rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == "ctrl-refresh")).unwrap();
        let pos = |name: &str| rows.iter().position(|r| matches!(r, Row::Choice { key, .. } if key == name)).unwrap();
        assert!(pos("fixture-connected-device") < refresh);
        assert!(pos("ctrl-order-pad-a") < refresh);
        assert!(pos("ctrl-hints") > refresh);
    }

    #[test]
    fn w26_alias_back_returns_to_edit_on_the_same_device_details() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let pad = client::DetectedController {
            id: "sdl-41-8".into(), name: "Pad".into(), family: client::ControllerFamily::Xbox,
            vendor_id: 0x45e, product_id: 0x28e, connection: client::ConnectionKind::Wireless,
            slot: Some(0), battery_percent: None, backend: "SDL3", has_rumble: true,
            has_gyro: false, live: Default::default(),
        };
        let snapshot = client::DetectionSnapshot { controllers: vec![pad.clone()], ..Default::default() };
        let instance = pad_details::ControllerInstance::current(&snapshot.controllers, &pad).unwrap();
        assert!(begin_device_details(&mut bp, instance, &snapshot));
        focus_device_detail(&mut bp, ALIAS_FIELD, None);
        assert!(back_hub(&mut bp));
        assert!(bp.settings.controller_hub.as_ref().is_some_and(|hub| hub.pane == HubPane::Details));
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(ALIAS_EDIT)));
    }

    #[test]
    fn w52_alias_cancel_discards_the_edited_draft_on_the_same_device_visit() {
        let ctx = egui::Context::default();
        let mut bp = fixture_page();
        let snapshot = client::DetectionSnapshot {
            controllers: vec![fixture_pad("alias-cancel-synthetic")], ..Default::default()
        };
        let (_, visit) = detail_test_fixture(&mut bp, &ctx, &snapshot, &snapshot.controllers[0], None);
        let target = pad_details::DevicePreferenceTarget::Connection(visit.owner.endpoint.clone());
        let draft = AliasDraft { visit: visit.owner.clone(), target, text: "未保存🧪".into(),
            keyboard: Some(new_alias_keyboard()) };
        ctx.data_mut(|d| d.insert_temp(alias_draft_id(), draft));
        focus_device_detail(&mut bp, ALIAS_FIELD, None);
        assert_eq!(alias_field_state(&ctx).unwrap().0, "未保存🧪");

        cancel_alias_edit(&mut bp, &ctx);
        assert!(alias_field_state(&ctx).is_none());
        assert!(device_detail_visit(&ctx).is_some_and(|owner| owner == visit.owner));
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(ALIAS_EDIT)));
    }

    #[test]
    fn device_detail_back_uses_the_opening_id_not_the_old_row_number() {        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let pad = client::DetectedController {
            id: "sdl-41".into(), name: "Pad".into(), family: client::ControllerFamily::Xbox,
            vendor_id: 0x45e, product_id: 0x28e, connection: client::ConnectionKind::Wireless,
            slot: Some(0), battery_percent: None, backend: "SDL3", has_rumble: true,
            has_gyro: false, live: Default::default(),
        };
        let mut visit = DeviceDetailVisit {
            endpoint: pad_details::DetailEndpoint::select(std::slice::from_ref(&pad), &pad).unwrap(),
            source: DetailSourceStamp { generation: None, native: None, fallback: None, wake: current_wake_epoch() },
            name: pad.name.clone(),
            lost: false,
            scope: None,
            nonce: 1,
        };
        let mut twin = pad.clone();
        twin.id = "sdl-42".into();
        let mut reordered = pad.clone();
        reordered.slot = Some(1);
        bp.settings.last_row_index = Some(4);
        bp.scroller("rows").pos = 79.0;
        assert!(open_controller_panel(&mut bp, ControllerPanel::Tests));
        assert!(consume_active_settings_back(&mut bp));
        let key = detail_return_key(&visit, &[twin.clone(), reordered]);
        assert_eq!(key, visit.endpoint.card_key());
        focus_device_detail(&mut bp, &key, None);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(&key)));
        assert_eq!(bp.settings.last_row_index, None);
        assert_eq!(bp.scroller("rows").pos, 79.0);
        assert_eq!(detail_return_key(&visit, &[twin]), "ctrl-refresh");
        visit.lost = true;
        assert_eq!(detail_return_key(&visit, &[pad]), "ctrl-refresh");
    }

    #[test]
    fn input_selector_has_no_action_without_a_real_target() {
        let rows = input_selector_rows(Vec::new());
        assert!(matches!(rows.as_slice(), [Row::Info { label, value }]
            if label == t!("Test Device Inputs") && value == t!("Input unavailable")));
        let rows = input_selector_rows(vec![controller_refresh_row()]);
        assert!(matches!(rows.as_slice(), [Row::Button { key, .. }] if key == "ctrl-refresh"));
    }
}

#[cfg(test)]
mod persist_feedback_tests {
    use super::*;

    #[test]
    fn new_target_generation_invalidates_even_at_fixed_controller_count() {
        let ctx = egui::Context::default();
        let mut state = SettingsState::default();
        assert!(!consume_target_generation(&mut state, &ctx, 3));
        state.controller_cache = Some((Instant::now(), Default::default()));
        state.controller_count = Some(2);
        assert!(!consume_target_generation(&mut state, &ctx, 3));
        assert!(state.controller_cache.is_some());
        assert!(consume_target_generation(&mut state, &ctx, 4));
        assert!(state.controller_cache.is_none());
        assert_eq!(state.controller_count, Some(2));
        assert!(!consume_target_generation(&mut state, &ctx, 4));
    }

    #[test]
    fn controller_write_failure_emits_a_toast_and_success_is_quiet() {
        let err = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(controller_save_notice(Err(err)), Some(Action::Toast(text)) if !text.is_empty()));
        assert!(controller_save_notice(Ok(())).is_none());
    }
}

#[cfg(test)]
mod qam_reorder_tests {
    use super::*;

    #[test]
    fn reorder_choice_is_retained_in_steam_advanced_not_the_device_inventory() {
        let picker = |key| choice(key, "P1", "", "P1".into(), true, false,
            menu_step(["P1", "P2"], Some(0), |_, _, _, _| {}));
        let grouped = |advanced| {
            let rows = vec![
                Row::Info { label: "Controllers".into(), value: "2".into() },
                controller_refresh_row(), picker("ctrl-order-pad-a"), picker("ctrl-shortcuts"), picker("ctrl-hints"),
            ];
            gap18_inventory::project(steam_controller_inventory_first(rows,
                hub_button("fixture-calibration", "", act(|_, _, _| {}))), advanced)
        };
        let has_order = |rows: &[Row]| rows.iter().any(|r|
            matches!(r, Row::Choice { key, .. } if key == "ctrl-order-pad-a"));
        assert!(!has_order(&grouped(false)));
        assert!(has_order(&grouped(true)));
        assert!(!grouped(false).iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "ctrl-hints")));
    }

    #[test]
    fn both_skins_expose_all_paddles_and_atomic_edits_preserve_game_overrides() {
        use client::pads::reorder::{Paddle, PaddleAction, PaddleConfig, PaddleMapping};
        // Isolate the client's process-wide snapshot and profile, as on the real
        // path; don't replace files in a developer's own config or poll devices.
        const CHILD: &str = "AURORA_W24A_PADDLE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = concat!(module_path!(), "::both_skins_expose_all_paddles_and_atomic_edits_preserve_game_overrides");
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1, "--test-threads=1"])
                .env(CHILD, "1").env_remove("AURORA_ODIN_SESSION").output().unwrap();
            let out = String::from_utf8_lossy(&child.stdout);
            assert!(child.status.success() && out.contains("1 passed"), "{out} {}", String::from_utf8_lossy(&child.stderr));
            return;
        }
        let profile = client::store::begin_demo_preview(["--demo", "--no-local", "--no-auto-login"])
            .unwrap().expect("isolated private config");
        assert_eq!(client::store::config_dir(), profile.path());
        let path = profile.path().join("paddle_config.json");
        let binding = PaddleMapping::new(PaddleAction::R3, PaddleAction::L3, PaddleAction::Rb, PaddleAction::Lb);
        let mut initial = PaddleConfig::default();
        initial.set_app_override(570, binding).unwrap();
        client::pads::reload_paddle_config(initial.clone()).unwrap();
        let original = std::fs::read(&path).unwrap();

        for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
            let steam = skin.is_steam_game_mode();
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            bp.skin.set_skin(skin);
            bp.sync_skin_with_ctx(&ctx);
            let rows = controller_root_rows(&mut bp, &ctx, steam, &Default::default(),
                &Default::default(), &Default::default(), None);
            let pos = |needle: &str| rows.iter().position(|r| matches!(r,
                Row::Choice { key, .. } | Row::Button { key, .. } if key == needle)).unwrap();
            let (curve, trigger, first, last, reset) = (pos("ctrl-curve-left"), pos("ctrl-trig-soft"),
                pos("ctrl-paddle-1"), pos("ctrl-paddle-4"), pos("ctrl-reset"));
            assert!(curve < first && trigger < first && first + 3 == last && last < reset);
            assert_eq!([trigger, trigger + 1, trigger + 2, trigger + 3],
                [pos("ctrl-trig-soft"), pos("ctrl-trig-full"), pos("ctrl-trig-right-soft"), pos("ctrl-trig-right-full")]);
            assert!(!rows.iter().any(|row| matches!(row,
                Row::Info { label, .. } if label == t!("Controller layout cloud sync"))));
            let rows = settings_rows_for_skin(&bp, rows, steam);
            let rows = if steam { gap18_inventory::project(rows, true) } else { rows };
            let mode_keys: Vec<_> = rows.iter().filter_map(|row| match row {
                Row::Choice { key, step, .. } if key.starts_with("ctrl-trigger-mode-") => {
                    assert_eq!(step.menu.as_ref().unwrap().entries.len(), 4);
                    Some(key.as_str())
                }
                _ => None,
            }).collect();
            if steam {
                assert_eq!(mode_keys, ["ctrl-trigger-mode-left", "ctrl-trigger-mode-right"]);
            } else {
                assert!(mode_keys.is_empty(), "do not add the native picker to the frozen skin");
            }
            assert!(!rows.iter().any(|row| matches!(row,
                Row::Info { label, .. } if label == t!("Controller layout cloud sync"))));
            let keys: Vec<_> = rows.iter().filter_map(|r| match r {
                Row::Choice { key, step, .. } if key.starts_with("ctrl-paddle-") => {
                    assert_eq!(step.menu.as_ref().unwrap().entries.len(), PaddleAction::ALL.len());
                    Some(key.as_str())
                }
                _ => None,
            }).collect();
            assert_eq!(keys, ["ctrl-paddle-1", "ctrl-paddle-2", "ctrl-paddle-3", "ctrl-paddle-4"]);
        }
        assert_eq!(std::fs::read(&path).unwrap(), original, "rendering alone must not persist");
        for (i, paddle) in Paddle::ALL.into_iter().enumerate() {
            pad_details::save_global_paddle(paddle, ChoiceChange::Pick(i + 1)).unwrap();
            let disk = PaddleConfig::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(disk.global.get(paddle), PaddleAction::ALL[i + 1]);
            assert_eq!(disk.per_game, initial.per_game);
            assert_eq!(disk, client::pads::paddle_config());
        }
        // Atomic writer rejects invalid profiles without replacing the last good file
        // or publishing a different binding to an active client.
        let before = std::fs::read(&path).unwrap();
        let active = client::pads::paddle_config();
        let mut invalid = active.clone();
        invalid.version += 1;
        assert!(client::pads::reload_paddle_config(invalid).is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert_eq!(client::pads::paddle_config(), active);
    }

    #[test]
    fn qam_reorder_request_is_one_shot_and_unavailable_message_is_read_only() {
        let ctx = egui::Context::default();
        assert!(!take_qam_reorder_focus(&ctx));
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique("bp_qam_reorder_focus"), true));
        assert!(take_qam_reorder_focus(&ctx));
        assert!(!take_qam_reorder_focus(&ctx));
        assert!(matches!(reorder_unavailable(), Row::Info { value, .. }
            if value == t!("Connect two or more controllers to reorder player slots.")));
    }
}
