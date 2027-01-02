//! Download and storage settings.
use super::*;
use super::super::Tab;
use super::system::save_settings_json;
use crate::bigpicture::steam_skin::SpPalette;
use crate::builtin::downloads::{DownloadRateUnit, RegionProbeStatus, download_rate};
use crate::builtin::settings::{UpdateDefaultReview, automatic_gate_detail, automatic_gate_label, update_default_detail};

use download_rate::{CAP_INPUT_MAX_BYTES, MAX_CAP_KIB, MIN_CAP_KIB, cap_input_is_bounded, rate_decimal_separator};
pub(super) mod queue_readout;

use client::peer_content::{
    PeerContentMode as HostMode, PeerContentOp as HostOp, PeerContentObservation,
    PeerContentReceipt, PeerContentResult, PeerContentViewReceipt,
};

const OUTBOUND_MODES: [HostMode; 4] = [
    HostMode::Off, HostMode::SameUser, HostMode::Friends, HostMode::AnyUser,
];

fn host_mode_label(mode: HostMode) -> &'static str {
    match mode {
        HostMode::Off => t!("Off"),
        HostMode::SameUser => t!("Only my own devices"),
        HostMode::Friends => t!("Friends"),
        HostMode::AnyUser => t!("Any user"),
    }
}

fn outbound_receipt_matches(receipt: &PeerContentReceipt, owner: model::SteamId,
    login: u64, id: u64, op: HostOp) -> bool {
    receipt.owner == owner && receipt.login_epoch == login
        && receipt.request_id == id && receipt.op == op
}

#[cfg(test)]
#[test]
fn m55b_outbound_receipt_must_match_exact_current_request() {
    let good = PeerContentReceipt { owner: 7, login_epoch: 13, request_id: 24,
        op: HostOp::Read, result: PeerContentResult::Unavailable(
            client::peer_content::PeerContentReason::ManagedHostUnavailable) };
    assert!(outbound_receipt_matches(&good,7,13,24,HostOp::Read));
    assert!(!outbound_receipt_matches(&good,8,13,24,HostOp::Read));
    assert!(!outbound_receipt_matches(&good,7,14,24,HostOp::Read));
    assert!(!outbound_receipt_matches(&good,7,13,23,HostOp::Read));
    assert!(!outbound_receipt_matches(&good,7,13,24,HostOp::Set(HostMode::Off)));
}

struct HostPanelPending {
    id: u64,
    op: HostOp,
    reply: tokio::sync::oneshot::Receiver<PeerContentViewReceipt>,
}

struct HostTransferPanel {
    scope: DownloadScope,
    page: (u64, u64),
    viewport: egui::ViewportId,
    ctx: egui::Context,
    seen_frame: u64,
    lease: std::sync::Arc<()>,
    revision: u64,
    pending: Option<HostPanelPending>,
    observation: Option<PeerContentObservation>,
    draft: Option<HostMode>,
    refresh_expected: Option<HostMode>,
    verified_write: bool,
    unavailable: bool,
}

thread_local! {
    static OUTBOUND_HOST_PANEL: std::cell::RefCell<Option<HostTransferPanel>> =
        const { std::cell::RefCell::new(None) };
}
fn host_panel_key() -> Id { Id::unique("dl-outbound-host-panel-context") }

impl HostTransferPanel {
    fn same_scope(&self, scope: DownloadScope) -> bool {
        scope.region_ready() && (self.scope.owner,self.scope.login_epoch,self.scope.epoch)
            == (scope.owner,scope.login_epoch,scope.epoch)
    }
    fn painted(&mut self, scope: DownloadScope) -> bool {
        let frame = self.ctx.cumulative_frame_nr();
        if !self.same_scope(scope) || self.ctx.viewport_id() != self.viewport
            || !(frame == self.seen_frame || self.seen_frame.checked_add(1) == Some(frame))
        { return false; }
        self.seen_frame = frame;
        true
    }
    fn current_action(&self, bp: &BigPicture, ctx: &egui::Context,
        lease: &std::sync::Weak<()>, revision: u64) -> bool {
        (bp.page_focus_epoch,bp.page_since.to_bits()) == self.page
            && ctx.viewport_id() == self.viewport && ctx.cumulative_frame_nr() == self.seen_frame
            && self.revision == revision && lease.ptr_eq(&std::sync::Arc::downgrade(&self.lease))
            && ctx.data(|d| d.get_temp::<std::sync::Weak<()>>(host_panel_key()))
                .is_some_and(|w| w.ptr_eq(lease))
    }
    fn start(&mut self, client: &client::Client, op: HostOp, reviewed: Option<PeerContentObservation>) {
        self.observation = None;
        self.draft = None;
        self.verified_write = false;
        self.revision = self.revision.wrapping_add(1);
        self.pending = client.try_peer_content_view(self.scope.owner,self.scope.login_epoch,op,reviewed)
            .map(|(id,reply)| HostPanelPending { id,op,reply });
        self.unavailable = self.pending.is_none();
    }
    fn poll(&mut self, client: &client::Client) {
        use tokio::sync::oneshot::error::TryRecvError;
        if self.observation.as_ref().is_some_and(|obs| !obs.current()) {
            self.observation = None;
            self.draft = None;
            self.verified_write = false;
            self.unavailable = true;
            self.revision = self.revision.wrapping_add(1);
        }
        if self.ctx.current_pass_index() != 0 || self.ctx.will_discard() { return; }
        let Some(pending) = self.pending.as_mut() else { return; };
        let reply = match pending.reply.try_recv() {
            Err(TryRecvError::Empty) => {
                self.ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            value => value.ok(),
        };
        let (id, op) = (pending.id, pending.op);
        self.pending = None;
        self.revision = self.revision.wrapping_add(1);
        self.unavailable = true;
        if let Some(reply) = reply.filter(|r| outbound_receipt_matches(
            &r.receipt,self.scope.owner,self.scope.login_epoch,id,op)) {
            match (op,reply.receipt.result) {
                (HostOp::Read, PeerContentResult::Observed(mode)) => {
                    // Only an actor-produced observation with both leases
                    // still current can display a verified value or a picker.
                    if let Some(obs) = reply.observation.filter(|o| o.current() && o.mode() == mode) {
                        self.verified_write = self.refresh_expected.take() == Some(mode);
                        self.observation = Some(obs);
                        self.unavailable = false;
                    }
                }
                (HostOp::Set(want), PeerContentResult::Applied(actual)) if actual == want => {
                    // Distinct post-confirmation read, never show the selected
                    // value or even Applied alone as the next displayed value.
                    self.refresh_expected = Some(want);
                    self.start(client,HostOp::Read,None);
                }
                _ => { self.refresh_expected = None; }
            }
        } else { self.refresh_expected = None; }
        self.ctx.request_repaint();
    }
}

fn host_row_action(scope: DownloadScope, bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    scope.region_ready() && scope.owns_row(bp,f) && !f.app.demo && !f.app.exiting
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
}

fn host_transfer_rows(f: &mut Frame, scope: DownloadScope, launcher: bool) -> Vec<Row> {
    if !launcher || !scope.region_ready() || f.app.demo || f.app.exiting {
        OUTBOUND_HOST_PANEL.with(|p| { p.borrow_mut().take(); });
        return if launcher { vec![unavailable_download_choice("dl-outbound-scope",
            t!("Allow transfers from this device to"),
            t!("Sign in and connect to an authorized managed host to read this computer's outbound setting."),
            t!("Not verified").into())] } else { Vec::new() };
    }
    let mut rows = Vec::new();
    OUTBOUND_HOST_PANEL.with(|cell| {
        let mut holder = cell.borrow_mut();
        if holder.as_mut().is_some_and(|s| !s.painted(scope)) { holder.take(); }
        if let Some(s) = holder.as_mut() {
            s.poll(&f.app.client);
            if s.observation.is_some() { s.ctx.request_repaint_after(Duration::from_millis(500)); }
        }
        let title = t!("Allow transfers from this device to");
        let note = t!("Who can receive game files from this computer; not incoming download permission.");
        if let Some(panel) = holder.as_ref() {
            if let Some(observation) = panel.observation.as_ref() {
                let current = observation.mode();
                if observation.writable() {
                    let selected = panel.draft.unwrap_or(current);
                    let before = format!("{}: {}",t!("Last verified read"),host_mode_label(current));
                    let lease = std::sync::Arc::downgrade(&panel.lease);
                    let revision = panel.revision;
                    let caption = if panel.verified_write { format!("{note} {before}. {}",t!("Verified")) }
                        else { format!("{note} {before}") };
                    rows.push(choice("dl-outbound-scope", title, &caption,
                        host_mode_label(selected).into(), selected == OUTBOUND_MODES[0],
                        selected == OUTBOUND_MODES[3], menu_step(OUTBOUND_MODES.map(host_mode_label),
                            OUTBOUND_MODES.iter().position(|m| *m == selected),
                            move |bp,f,ctx,change| {
                                if !host_row_action(scope,bp,f,ctx) { return; }
                                OUTBOUND_HOST_PANEL.with(|p| {
                                    let mut p = p.borrow_mut();
                                    let Some(p) = p.as_mut().filter(|p| p.current_action(bp,ctx,&lease,revision))
                                        else { return; };
                                    if p.pending.is_some() || p.observation.as_ref().is_none_or(|o| !o.writable() || o.mode()!=current) { return; }
                                    let next = change.item(&OUTBOUND_MODES, selected);
                                    p.draft = (next!=current).then_some(next);
                                    p.revision=p.revision.wrapping_add(1);
                                });
                                ctx.request_repaint();
                            })));
                    if let Some(want) = panel.draft {
                        let lease = std::sync::Arc::downgrade(&panel.lease);
                        let revision = panel.revision;
                        rows.push(action_row("dl-outbound-confirm",icons::DOWNLOAD,
                            &format!("{}: {}", t!("Confirm"),host_mode_label(want)),
                            act(move |bp,f,ctx| {
                                if !host_row_action(scope,bp,f,ctx) { return; }
                                OUTBOUND_HOST_PANEL.with(|p| {
                                    let mut p=p.borrow_mut();
                                    let Some(p)=p.as_mut().filter(|p|p.current_action(bp,ctx,&lease,revision)) else {return;};
                                    if p.pending.is_some() || p.draft!=Some(want) { return; }
                                    let Some(read)=p.observation.as_ref().filter(|r|r.writable() && r.mode()!=want).cloned() else {return;};
                                    p.refresh_expected=None;
                                    p.start(&f.app.client,HostOp::Set(want),Some(read));
                                });
                                ctx.request_repaint();
                            })));
                        let lease = std::sync::Arc::downgrade(&panel.lease);
                        rows.push(action_row("dl-outbound-cancel",icons::DOWNLOAD,t!("Cancel"),act(move|bp,f,ctx|{
                            if !host_row_action(scope,bp,f,ctx) {return;}
                            OUTBOUND_HOST_PANEL.with(|p|{
                                if let Some(p)=p.borrow_mut().as_mut().filter(|p|p.current_action(bp,ctx,&lease,revision)){
                                    p.draft=None;p.revision=p.revision.wrapping_add(1);
                                }
                            });ctx.request_repaint();
                        })));
                    }
                } else {
                    rows.push(unavailable_download_choice("dl-outbound-scope",title,
                        &format!("{note} {}",t!("Read-only")),host_mode_label(current).into()));
                }
            } else {
                let value = if panel.pending.is_some() { t!("Loading…") }
                    else { t!("Not verified") };
                let caption = if panel.unavailable { format!("{note} {}",t!("Managed host unavailable or setting not confirmed.")) }
                    else { note.to_owned() };
                rows.push(unavailable_download_choice("dl-outbound-scope",title,&caption,value.into()));
            }
        } else {
            rows.push(unavailable_download_choice("dl-outbound-scope",title,
                &format!("{note} {}",t!("No verified managed host read; read required.")),t!("Not verified").into()));
        }
        if holder.as_ref().is_none_or(|p| p.pending.is_none()) {
            rows.push(action_row("dl-outbound-read",icons::REFRESH,t!("Read local network transfer setting"),
                act(move |bp,f,ctx| {
                    if !host_row_action(scope,bp,f,ctx) { return; }
                    OUTBOUND_HOST_PANEL.with(|cell|{
                        let lease=std::sync::Arc::new(());
                        ctx.data_mut(|d|d.insert_temp(host_panel_key(),std::sync::Arc::downgrade(&lease)));
                        let mut panel=HostTransferPanel {
                            scope,page:(bp.page_focus_epoch,bp.page_since.to_bits()),viewport:ctx.viewport_id(),
                            ctx:ctx.clone(),seen_frame:ctx.cumulative_frame_nr(),lease,revision:0,
                            pending:None,observation:None,draft:None,refresh_expected:None,verified_write:false,unavailable:false,
                        };
                        panel.start(&f.app.client,HostOp::Read,None);
                        *cell.borrow_mut()=Some(panel);
                    });
                    ctx.request_repaint();
                })));
        }
    });
    rows
}

pub(super) fn downloads_rows(f: &mut Frame, flags: AppFlags, steam_launcher: bool) -> Vec<Row> {
    let read_queue = steam_launcher && client::STANDALONE_ARM;
    let demo = f.app.demo;
    let view = DownloadScope::observe(f);
    let mut queue_rows = None;
    let mut preference_rows = None;
    let mut snapshot = with_downloads(f, |d, cx| {
        preference_rows = Some(queue_readout::preferences(d, cx.state));
        // One typed extension + State snapshot for the readout. It has no
        // access to the mutable Ctx, including the existing region probe.
        if read_queue {
            queue_rows = Some(queue_readout::read(d, cx.state, demo));
        }
        let (regions, status, catalog_request) = d.tv_regions(cx);
        DownloadSnapshot { settings: d.tv_settings(), regions, status, view, catalog_request }
    });
    // Advance the reviewed settings origin even when the provider vanishes.
    // A returned value identical to an earlier snapshot must not revive a
    // picker opened before the intervening refresh/loss.
    let view = view.record_preferences(snapshot.as_ref().map(|s| &s.settings));
    if let Some(snapshot) = &mut snapshot { snapshot.view = view; }
    let scope = steam_launcher.then_some(view);
    let extension_available = snapshot.is_some();
    let last_known = view.last_known(snapshot.as_ref().map(|s| &s.settings));
    let default = super::super::screens::with_library(f.app, f.actions, |lib, _| lib.global_update_default_review());
    let mut rows = download_settings_rows(flags.auto_updates, default, snapshot, scope, last_known.as_ref());
    if extension_available && view.region_ready() {
        rows.push(action_row("dl-refresh-regions", icons::REFRESH, t!("Refresh download regions"),
            act(move |bp, f, ctx| {
                if !view.owns_region_row(bp, f) { return; }
                with_downloads(f, |d, cx| {
                    if !d.tv_refresh_regions(cx) {
                        cx.toast(t!("Wait 60 seconds between region measurement attempts."));
                    }
                });
                ctx.request_repaint();
            })));
    }
    if let Some(readout) = preference_rows { rows.extend(readout); }
    if let Some(scope) = scope.filter(|s| s.online && s.owner != 0 && extension_available && !demo) {
        rows.push(action_row("dl-retry-preferences", icons::REFRESH, t!("Retry current download settings request"),
            act(move |bp, f, ctx| {
                if !scope.owns_policy_row(bp, f) || f.app.exiting
                    || ctx.current_pass_index() != 0 || ctx.will_discard()
                { return; }
                with_downloads(f, |d, cx| d.tv_retry_preferences(cx));
                ctx.request_repaint();
            })));
    }
    rows.extend(host_transfer_rows(f, view, steam_launcher));
    if read_queue {
        rows.extend(queue_rows.unwrap_or_else(queue_readout::unavailable));
    }
    rows
}

struct DownloadSnapshot {
    settings: DownloadSettings,
    regions: Vec<(String, String)>,
    status: RegionProbeStatus,
    view: DownloadScope,
    catalog_request: Option<u64>,
}

// UI-only state. No account identifier is included in exposed menu keys, and
// changing account or connection clears the advanced foldout.
#[derive(Clone, Copy)]
struct DownloadScope {
    owner: model::SteamId,
    online: bool,
    // Actor login/reconnect generation; distinct from the UI focus key.
    login_epoch: u64,
    epoch: u64,
    expanded: bool,
    queue_origin: Option<DownloadPolicyOrigin>,
    queue_epoch: u64,
    preference_origin: Option<DownloadPreferenceOrigin>,
    preference_epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DownloadPreferenceOrigin {
    limit: (bool, u32, bool),
    window: (bool, u8, u8),
}

impl DownloadPreferenceOrigin {
    fn from_settings(s: &DownloadSettings) -> Self {
        Self {
            limit: (s.limit_bandwidth, s.limit_kbps, s.show_bits),
            window: (s.schedule, s.schedule_from, s.schedule_to),
        }
    }
}

// A queue policy is global to the current account; a pending UI gesture is
// not. Keep the actor's job/revision, not an AppID or a volatile speed sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DownloadPolicyOrigin {
    worker: Option<(model::AppId, u64)>,
    worker_pause: Option<DownloadPolicyPause>,
    queue_revision: Option<u64>,
    catalog_ready: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DownloadPolicyPause {
    status_bit: Option<bool>,
    gameplay: bool,
    storage: bool,
}

impl DownloadPolicyOrigin {
    fn read(state: &client::State) -> Option<Self> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use client::download::held::CancelTarget;
            let queue_revision = match state.held.queued_target() {
                Some(CancelTarget::Queued { revision }) => Some(revision),
                _ => None,
            };
            let worker = state.held.worker();
            // These facts only retire gestures, never authorize controls or
            // supply metrics. An existing worker ID survives manual pause.
            let worker_pause = worker.map(|(app, _)| DownloadPolicyPause {
                status_bit: state.downloads.get(&app)
                    .filter(|d| d.app_id == app && d.error.is_none() && matches!(d.phase,
                        model::DownloadPhase::Preparing | model::DownloadPhase::Checking
                        | model::DownloadPhase::Downloading))
                    .map(|d| d.paused),
                gameplay: state.held.paused_for_game(app),
                storage: state.held.paused.as_ref().is_some_and(|(id, _)| *id == app),
            });
            Some(Self {
                worker, worker_pause,
                queue_revision,
                catalog_ready: state.held.catalog_ready,
            })
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let _ = state;
            // No published native queue on this target; not an empty/ready queue.
            None
        }
    }
}

thread_local! {
    static VIEW_SCOPE: std::cell::Cell<Option<DownloadScope>> = const { std::cell::Cell::new(None) };
    // UI-only settings values, never a location catalog or proof of delivery.
    static LAST_DOWNLOAD_SETTINGS: std::cell::RefCell<Option<(model::SteamId, u64, DownloadSettings)>> =
        const { std::cell::RefCell::new(None) };
}

impl DownloadScope {
    fn next(previous: Option<Self>, owner: model::SteamId, online: bool, login_epoch: u64) -> Self {
        if let Some(old) = previous
            && (old.owner, old.online, old.login_epoch) == (owner, online, login_epoch)
        {
            return old;
        }
        Self {
            owner, online, login_epoch,
            // Zero is never a live region request scope, including on first visit or wrap.
            epoch: previous.map_or(1, |old| old.epoch.wrapping_add(1).max(1)), expanded: false,
            queue_origin: None, queue_epoch: 0, preference_origin: None, preference_epoch: 0,
        }
    }

    fn with_queue_origin(mut self, origin: Option<DownloadPolicyOrigin>) -> Self {
        if self.queue_origin != origin {
            self.queue_origin = origin;
            self.queue_epoch = self.queue_epoch.wrapping_add(1);
        }
        self
    }

    fn with_preference_origin(mut self, origin: Option<DownloadPreferenceOrigin>) -> Self {
        if self.preference_origin != origin {
            self.preference_origin = origin;
            self.preference_epoch = self.preference_epoch.wrapping_add(1);
        }
        self
    }

    fn record_preferences(self, settings: Option<&DownloadSettings>) -> Self {
        let next = self.with_preference_origin(settings.map(DownloadPreferenceOrigin::from_settings));
        VIEW_SCOPE.with(|view| view.set(Some(next)));
        next
    }

    fn accepts_policy_origin(self, current: Self) -> bool {
        (self.owner, self.online, self.login_epoch, self.epoch, self.queue_epoch, self.queue_origin,
            self.preference_epoch, self.preference_origin)
            == (current.owner, current.online, current.login_epoch, current.epoch,
                current.queue_epoch, current.queue_origin, current.preference_epoch,
                current.preference_origin)
    }

    fn observe(f: &Frame<'_>) -> Self {
        VIEW_SCOPE.with(|view| {
            let state = &f.app.state;
            let online = state.online() && state.phase == client::state::Phase::LoggedIn
                && state.account != "demo" && !f.app.demo;
            let origin = (client::STANDALONE_ARM && state.steam_id != 0
                && state.phase == client::state::Phase::LoggedIn && state.account != "demo" && !f.app.demo)
                .then(|| DownloadPolicyOrigin::read(state)).flatten();
            let scope = Self::next(view.get(), state.steam_id, online, state.launch_epoch)
                .with_queue_origin(origin);
            view.set(Some(scope));
            scope
        })
    }

    fn owns_row(self, bp: &BigPicture, f: &Frame<'_>) -> bool {
        bp.is_steam_skin() && self.owns_download_page(bp, f)
    }

    fn owns_policy_row(self, bp: &BigPicture, f: &Frame<'_>) -> bool {
        self.owner != 0 && self.login_epoch != 0 && !f.app.demo
            && self.owns_row(bp, f) && self.accepts_policy_origin(Self::observe(f))
    }

    fn owns_download_page(self, bp: &BigPicture, f: &Frame<'_>) -> bool {
        let current = Self::observe(f);
        !bp.in_game() && bp.page() == Page::Settings && bp.settings.section == DOWNLOADS
            && (self.owner, self.online, self.login_epoch, self.epoch)
                == (current.owner, current.online, current.login_epoch, current.epoch)
    }

    fn owns_region_row(self, bp: &BigPicture, f: &Frame<'_>) -> bool {
        self.region_ready() && self.owns_download_page(bp, f)
    }

    fn region_ready(self) -> bool {
        self.owner != 0 && self.login_epoch != 0 && self.online
    }

    fn last_known(self, current: Option<&DownloadSettings>) -> Option<DownloadSettings> {
        LAST_DOWNLOAD_SETTINGS.with(|cache| {
            let mut cache = cache.borrow_mut();
            if self.owner == 0 || self.login_epoch == 0 {
                *cache = None;
                return None;
            }
            if cache.as_ref().is_some_and(|(owner, epoch, _)| (*owner, *epoch) != (self.owner, self.login_epoch)) {
                *cache = None;
            }
            if let Some(settings) = current {
                *cache = Some((self.owner, self.login_epoch, settings.clone()));
            }
            cache.as_ref().map(|(_, _, settings)| settings.clone())
        })
    }

    fn key(self, id: &str) -> String {
        format!("{}:{id}", self.epoch)
    }

    fn policy_key(self, id: &str) -> String {
        format!("{}:{}:{}:{id}", self.epoch, self.queue_epoch, self.preference_epoch)
    }
}

// Listed menus commit a new choice by index. A directional preview, stale
// index, or reselect of the active value must not dispatch a settings write.
fn new_pick(change: ChoiceChange, count: usize, selected: Option<usize>) -> Option<usize> {
    let ChoiceChange::Pick(index) = change else { return None };
    (index < count && selected != Some(index)).then_some(index)
}

fn update_policy_row(review: Option<UpdateDefaultReview>, gate: bool, scope: DownloadScope) -> Row {
    let note = if gate { update_default_detail() }
        else { t!("Automatic updates are blocked by the permission switch. Changing the default does not enable them.") };
    let Some(review) = review else {
        return unavailable_download_choice("dl-auto-updates", t!("Game update timing"),
            note, t!("Unavailable").to_string());
    };
    let labels = [
        t!("Only update when I choose or launch a game"),
        t!("Automatic updates"),
    ];
    let selected = usize::from(review.automatic);
    let entries = [("manual", labels[0]), ("automatic", labels[1])].into_iter()
        .map(|(id, label)| (scope.key(&format!("default:{}:{id}", review.revision)), label.to_string()));
    choice(
        "dl-auto-updates", t!("Game update timing"),
        note,
        labels[selected].to_string(), selected == 0, selected == 1,
        keyed_menu_step(entries, Some(selected), move |bp, f, ctx, change| {
            let Some(next) = new_pick(change, 2, Some(selected)) else { return; };
            if !scope.owns_row(bp, f) || f.app.demo || f.app.exiting
                || ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
            // A preference is not permission. The existing AppFlags hard
            // gate and its SetAutoDownloads consumer are entirely separate.
            super::super::screens::with_library(f.app, f.actions, |lib, _|
                lib.compare_global_update_default(review, next == 1));
            ctx.request_repaint();
        }),
    )
}

fn update_gate_row(gate: bool, scope: DownloadScope) -> Row {
    toggle("dl-auto-gate", automatic_gate_label(), automatic_gate_detail(), gate,
        act(move |bp, f, ctx| {
            if !scope.owns_row(bp, f) || f.app.demo || f.app.exiting
                || ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
            // Only this explicit gate control can change the original
            // persisted AppFlags/actor permission; a default selection never can.
            let flags = f.app.shared_flags();
            let Ok(mut flags) = flags.lock() else { return; };
            if flags.auto_updates == gate {
                flags.auto_updates = !gate;
                ctx.request_repaint();
            }
        }))
}

fn download_settings_rows(
    auto_updates: bool, default: Option<UpdateDefaultReview>, snapshot: Option<DownloadSnapshot>, scope: Option<DownloadScope>,
    last_known: Option<&DownloadSettings>,
) -> Vec<Row> {
    assemble_download_rows(auto_updates, default, snapshot, scope, last_known, true, append_platform_download_rows)
}

fn assemble_download_rows(
    auto_updates: bool, default: Option<UpdateDefaultReview>, snapshot: Option<DownloadSnapshot>, scope: Option<DownloadScope>,
    last_known: Option<&DownloadSettings>, cap_editor: bool,
    independent: impl FnOnce(&mut Vec<Row>, bool),
) -> Vec<Row> {
    let mut out = vec![scope.map_or_else(|| toggle(
        "dl-auto-updates",
        automatic_gate_label(),
        automatic_gate_detail(),
        auto_updates,
        flag(|x| &mut x.auto_updates),
    ), |scope| update_policy_row(default, auto_updates, scope))];
    if let Some(scope) = scope {
        out.push(action_row(
            "dl-update-exceptions", icons::BOOKS, t!("Set a game's update policy in Library"),
            act(move |bp, f, ctx| {
                if scope.owns_row(bp, f) {
                    // Don't choose a game or write a preference on the user's
                    // behalf; Library gives access to Manage > Updates.
                    bp.open(Page::Tab(Tab::Library), f.now);
                    ctx.request_repaint();
                }
            }),
        ));
        out.push(update_gate_row(auto_updates, scope));
    }
    if let Some(snapshot) = snapshot {
        append_extension_download_rows(&mut out, snapshot, scope, cap_editor);
    } else {
        append_missing_download_rows(&mut out, last_known, scope);
    }
    if let Some(scope) = scope {
        // Keep the foldout focusable when opening/closing. This is not a
        // persisted setting and does not send a command to the backend.
        let label = if scope.expanded { t!("Hide advanced download settings") }
            else { t!("Show advanced download settings") };
        let row = action_row("dl-advanced", icons::DOWNLOAD, label, act(move |bp, f, ctx| {
            if !scope.owns_row(bp, f) { return; }
            VIEW_SCOPE.with(|view| {
                if let Some(mut current) = view.get() {
                    current.expanded = !current.expanded;
                    view.set(Some(current));
                }
            });
            ctx.request_repaint();
        }));
        let before = out.iter().position(|row| {
            matches!(row, Row::Choice { key, .. } if key == "dl-advanced-connections")
        }).unwrap_or(out.len());
        out.insert(before, row);
    }
    // These prefs use their own provider, not the downloads extension.
    independent(&mut out, scope.is_none_or(|view| view.expanded));
    out
}

pub(super) fn native_region_badge(id:&str,caption:&str)->String {
    let discriminator=id.strip_prefix("host:").unwrap_or(id);
    format!("[{discriminator}] {caption}")
}

pub(super) type RegionBadges=std::collections::BTreeMap<String,String>;

struct RegionBadgeWitness {
    options:ChoiceOptions,
    locale:String,
    badges:RegionBadges,
}

thread_local! {
    // The actual region row builder publishes its exact current presentation,
    // consumed once by that row's dropdown route. No preference, backend
    // state, or input identity is added. Empty/revoked rows clear it.
    static REGION_BADGE_WITNESS:std::cell::RefCell<Option<RegionBadgeWitness>>=const{std::cell::RefCell::new(None)};
}

pub(super) fn take_native_region_badges(options:&ChoiceOptions)->Option<RegionBadges> {
    let locale=i18n::language().steam_name().to_owned();
    REGION_BADGE_WITNESS.with(|w|w.borrow_mut().take())
        .filter(|w|w.options==*options && w.locale==locale).map(|w|w.badges)
}

fn native_region_catalog_projection(regions: Vec<(String, String)>) -> (Vec<(String, String)>,RegionBadges) {
    let mut seen = std::collections::BTreeSet::new();
    seen.insert("auto".to_string());
    let catalog: Vec<_> = std::iter::once(("auto".to_string(), t!("Automatic (recommended)").to_string()))
        .chain(regions.into_iter().filter(|(id, _)| !id.is_empty() && seen.insert(id.clone()))
            .map(|(id, name)| {
                let name = name.trim();
                let caption = if name.is_empty() { id.clone() } else { name.to_owned() };
                (id, caption)
            })).collect();
    let mut counts = std::collections::BTreeMap::new();
    for (_, caption) in &catalog {
        *counts.entry(caption.clone()).or_insert(0usize) += 1;
    }
    let mut badges=RegionBadges::new();
    let catalog=catalog.into_iter().map(|(id, mut caption)| {
        if id != "auto" && counts.get(&caption).copied().unwrap_or(0) > 1 {
            // Same-name entries must remain distinguishable even if their
            // titles are clipped. Use the actual stable identity, not the
            // transient measurement rank; keep the command key unchanged.
            badges.insert(id.clone(),caption.clone());
            caption = native_region_badge(&id,&caption);
        }
        (id, caption)
    }).collect();
    (catalog,badges)
}

#[cfg(test)]
fn native_region_catalog(regions:Vec<(String,String)>)->Vec<(String,String)>{
    native_region_catalog_projection(regions).0
}

// The shared choice renderer needs a listed model to keep the selector
// shape. An empty entry list cannot commit, including stale modal callbacks.
fn unavailable_download_choice(key: &str, label: &str, note: &str, value: String) -> Row {
    if key=="dl-region" {REGION_BADGE_WITNESS.with(|w|w.borrow_mut().take());}
    choice(key, label, note, value, true, true, StepAct {
        menu: Some(ChoiceOptions { entries: Vec::new(), selected: None, denied: None }),
        run: Box::new(|_, _, _, _| {}),
    })
}

fn native_region_row(saved: String, regions: Vec<(String, String)>, scope: DownloadScope, status: RegionProbeStatus, catalog_request: Option<u64>) -> Row {
    REGION_BADGE_WITNESS.with(|w|w.borrow_mut().take());
    let (catalog,badged_ids)=native_region_catalog_projection(regions);
    let selected = catalog.iter().position(|(id, _)| *id == saved);
    let label = t!("Download region");
    let value = selected.map_or_else(|| t!("Not verified").to_owned(), |index| catalog[index].1.clone());
    if !scope.region_ready() || (catalog.len() == 1 && selected == Some(0)) {
        return unavailable_download_choice("dl-region", label, status.label(), value);
    }

    let entries = catalog.iter().map(|(id, name)| {
        let key = catalog_request.map_or_else(|| scope.key(id), |request| scope.key(&format!("region-request:{request}:{id}")));
        (key, name.clone())
    }).collect::<Vec<_>>();
    if catalog_request.is_some() && !badged_ids.is_empty() {
        let badges=catalog.iter().zip(&entries).filter_map(|((id,_),(key,_))|
            badged_ids.get(id).map(|base|(key.clone(),base.clone()))).collect();
        let witness=RegionBadgeWitness{
            options:ChoiceOptions{entries:entries.clone(),selected,denied:None},
            locale:i18n::language().steam_name().to_owned(),badges,
        };
        REGION_BADGE_WITNESS.with(|w|*w.borrow_mut()=Some(witness));
    }
    choice(
        "dl-region", label, status.label(),
        value, selected == Some(0), selected == Some(catalog.len() - 1),
        keyed_menu_step(entries, selected, move |bp, f, ctx, change| {
            let Some(index) = new_pick(change, catalog.len(), selected) else { return };
            if !scope.owns_region_row(bp, f) { return; }
            let chosen = &catalog[index].0;
            with_downloads(f, |d, cx| {
                if d.tv_select_region(cx, scope.owner, scope.login_epoch, &saved, chosen, catalog_request) {
                    ctx.request_repaint();
                }
            });
        }),
    )
}

fn append_missing_download_rows(out: &mut Vec<Row>, known: Option<&DownloadSettings>, scope: Option<DownloadScope>) {
    let why = if known.is_some() { t!("Downloads unavailable; last known value") }
        else { t!("Downloads unavailable; current value unknown") };
    let display = |value: Option<String>| value.unwrap_or_else(|| t!("Unavailable").into());
    let ignored = || act(|_, _, _| {});
    let region = known.map(|s| {
        if s.region == "auto" { t!("Automatic (recommended)").to_owned() } else { t!("Not verified").to_owned() }
    });
    out.push(toggle_enabled("dl-while-playing", t!("Allow downloads while playing"), why,
        known.is_some_and(|s| s.while_playing), false, ignored()));
    out.push(unavailable_download_choice("dl-region", t!("Download region"), why, display(region)));
    out.push(toggle_enabled("dl-limit-bw", t!("Limit bandwidth"), why,
        known.is_some_and(|s| s.limit_bandwidth), false, ignored()));
    if let Some(s) = known.filter(|s| s.limit_bandwidth) {
        out.push(unavailable_download_choice("dl-speed", t!("Speed limit"), why, DownloadRateUnit::for_bits(s.show_bits).display(s.limit_kbps, i18n::language())));
    }
    let schedule = if client::STANDALONE_ARM { t!("Queue automatic updates only between") }
        else { t!("Only auto-update games between") };
    out.push(toggle_enabled("dl-schedule", schedule, why,
        known.is_some_and(|s| s.schedule), false, ignored()));
    if let Some(s) = known.filter(|s| s.schedule) {
        out.push(unavailable_download_choice("dl-from", t!("From"), why, hour(s.schedule_from)));
        out.push(unavailable_download_choice("dl-to", t!("To"), why, hour(s.schedule_to)));
    }
    if scope.is_none_or(|view| view.expanded) {
        let key = if scope.is_some() { "dl-advanced-connections" } else { "dl-connections" };
        out.push(unavailable_download_choice(key, t!("Parallel connections"), why,
            display(known.map(|s| s.connections.to_string()))));
    }
    out.push(toggle_enabled("dl-bits", t!("Show speeds in bits per second"), why,
        known.is_some_and(|s| s.show_bits), false, ignored()));
}

const DOWNLOAD_CAP_ROW: &str = "dl-speed";

#[derive(Clone, Copy)]
pub(super) struct DownloadCapOffer {
    scope: DownloadScope,
    before: u32,
    unit: DownloadRateUnit,
    lang: i18n::Lang,
}

#[derive(Debug, PartialEq, Eq)]
enum DownloadCapConfirmation {
    Stale,
    Invalid,
    Readback(String),
}

impl DownloadCapOffer {
    pub(super) fn editable(self) -> bool {
        self.scope.online && self.scope.owner != 0 && self.scope.login_epoch != 0
            && self.scope.preference_origin.is_some()
            && (MIN_CAP_KIB..=MAX_CAP_KIB).contains(&self.before)
    }

    pub(super) fn display(self) -> String {
        self.unit.display(self.before, self.lang)
    }

    fn matches(self, settings: &DownloadSettings) -> bool {
        self.scope.preference_origin == Some(DownloadPreferenceOrigin::from_settings(settings))
            && settings.limit_bandwidth && settings.limit_kbps == self.before
            && self.unit == DownloadRateUnit::for_bits(settings.show_bits)
    }

    // Apply once to the matching local provider, then re-read local settings.
    // Delivery to the engine is a separate receipt, never inferred here.
    fn confirm(self, text: &str, mut latest: DownloadSettings,
        write_read: impl FnOnce(DownloadSettings) -> DownloadSettings) -> DownloadCapConfirmation {
        if !self.matches(&latest) { return DownloadCapConfirmation::Stale; }
        let Some(after) = self.unit.parse(text, self.lang) else {
            return DownloadCapConfirmation::Invalid;
        };
        let edit = DownloadEdit::Limit { before: self.before, after, show_bits: latest.show_bits };
        if edit.apply(&mut latest) {
            latest = write_read(latest);
        }
        DownloadCapConfirmation::Readback(
            DownloadRateUnit::for_bits(latest.show_bits).display(latest.limit_kbps, self.lang),
        )
    }
}

type CapFrame = (egui::ViewportId, u64, u64);

fn cap_frame(ctx: &egui::Context) -> CapFrame {
    (ctx.viewport_id(), ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CapVisit(u64, u64, egui::ViewportId);

impl CapVisit {
    fn current(bp: &BigPicture, ctx: &egui::Context) -> Self {
        Self(bp.page_focus_epoch, bp.page_since.to_bits(), ctx.viewport_id())
    }
}

pub(super) struct DownloadCapEditor {
    offer: DownloadCapOffer,
    visit: CapVisit,
    id: Id,
    // A captured batch can be consumed only by this editor's real draw pass.
    input: Option<(CapFrame, super::super::osk::OskInput)>,
    keyboard: super::super::osk::OskState,
    text: String,
    invalid: bool,
}

impl DownloadCapEditor {
    fn new(offer: DownloadCapOffer, visit: CapVisit, id: Id) -> Self {
        let mut keyboard = super::super::osk::OskState::game_draft();
        let text = offer.unit.decimal(offer.before, offer.lang);
        keyboard.sync_target(id, &text);
        keyboard.selected_all = true;
        Self { offer, visit, id, input: None, keyboard, text, invalid: false }
    }

    fn take_input(&mut self, frame: CapFrame) -> Option<super::super::osk::OskInput> {
        self.input.take().filter(|(at, _)| *at == frame).map(|(_, nav)| nav)
    }
}

fn cap_page(bp: &BigPicture) -> bool {
    bp.active && bp.is_steam_skin() && !bp.in_game() && bp.page() == Page::Settings
        && bp.settings.section == DOWNLOADS
}

pub(super) fn cap_editor_visible(bp: &BigPicture) -> bool {
    cap_page(bp) && bp.settings.download_cap_editor.is_some()
}

pub(super) fn reserve_cap_back(bp: &mut BigPicture) -> bool {
    if !cap_editor_visible(bp) { return false; }
    // This root entry point has no Context; the next capture discards the draft
    // and owns that whole input batch rather than navigating to another row.
    bp.settings.download_cap_back_pending = true;
    true
}

fn cap_row_id() -> Id {
    Id::unique(("bp-set-row", DOWNLOADS, DOWNLOAD_CAP_ROW))
}

fn restore_cap_row(bp: &mut BigPicture, ctx: &egui::Context, visit: CapVisit, row_exists: bool) {
    bp.settings.download_cap_back_pending = false;
    bp.settings.download_cap_fenced_on = Some((ctx.viewport_id(), ctx.cumulative_frame_nr()));
    bp.focus.suppress_drawer_pointer();
    if cap_page(bp) && visit == CapVisit::current(bp, ctx) {
        // If the toggle itself changed, the numeric row no longer exists.
        let row = if row_exists { cap_row_id() }
            else { Id::unique(("bp-set-row", DOWNLOADS, "dl-limit-bw")) };
        restore_listed_choice(bp, DOWNLOADS, row);
    }
    ctx.request_repaint();
}

pub(super) fn open_cap_editor(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, offer: DownloadCapOffer) {
    if !cap_page(bp) || offer.lang != i18n::language()
        || !offer.editable() || !offer.scope.owns_policy_row(bp, f) || f.app.exiting
        || ctx.current_pass_index() != 0 || ctx.will_discard() || bp.settings.download_cap_editor.is_some()
        || bp.settings.download_cap_fenced_on == Some((ctx.viewport_id(), ctx.cumulative_frame_nr()))
    { return; }
    let current = with_downloads(f, |d, _| d.tv_settings());
    if !current.as_ref().is_some_and(|live| offer.matches(live)) { return; }

    let visit = CapVisit::current(bp, ctx);
    let id = cap_row_id().with((visit.0, visit.1, visit.2, ctx.cumulative_frame_nr()));
    bp.settings.download_cap_back_pending = false;
    bp.settings.download_cap_editor = Some(DownloadCapEditor::new(offer, visit, id));
    bp.focus.suppress_drawer_pointer();
    ctx.request_repaint();
}

pub(super) fn capture_cap_editor(bp: &mut BigPicture, ctx: &egui::Context,
    presses: &mut Vec<(super::super::Press, bool)>, foreground: bool, focused: bool) -> bool {
    use super::super::{Press, osk::OskInput};
    let fenced = bp.settings.download_cap_fenced_on == Some((ctx.viewport_id(), ctx.cumulative_frame_nr()));
    let Some(visit) = bp.settings.download_cap_editor.as_ref().map(|edit| edit.visit) else {
        if fenced && foreground { presses.clear(); }
        return fenced && foreground;
    };
    let back = bp.settings.download_cap_back_pending || ctx.input(|i| i.key_pressed(egui::Key::Escape))
        || presses.iter().any(|(press, _)| matches!(press, Press::B | Press::ToggleOsk));
    if !foreground {
        // Do not fence or refocus a higher-priority existing owner.
        bp.settings.download_cap_editor = None;
        bp.settings.download_cap_back_pending = false;
        return false;
    }
    if !focused || !cap_page(bp) || visit != CapVisit::current(bp, ctx) || back {
        bp.settings.download_cap_editor = None;
        restore_cap_row(bp, ctx, visit, true);
        presses.clear();
        return true;
    }
    let mut nav = OskInput::default();
    if ctx.current_pass_index() == 0 && !ctx.will_discard() {
        for (press, from_keys) in presses.iter().copied() {
            // Direct keyboard Enter is handled by the local OSK. Do not
            // replay the keyboard repeat synthesized into the root batch.
            if !(from_keys && press == Press::A) { nav.handle_press(press, from_keys); }
        }
        if let Some(editor) = &mut bp.settings.download_cap_editor {
            editor.input = Some((cap_frame(ctx), nav));
        }
    }
    presses.clear();
    true
}

// One cap-edit input batch is a transaction. The generic OSK can normalize
// physical input, so first reject unsupported raw events and retain the last
// bounded draft (including its selection). A rejected batch never submits.
fn edit_cap_frame(
    editor: &mut DownloadCapEditor, ctx: &egui::Context,
    draw: impl FnOnce(&mut super::super::osk::OskState) -> Vec<super::super::osk::OverlayAction>,
) -> (bool, bool, bool) {
    use super::super::osk;
    let before = (editor.text.clone(), editor.keyboard.caret, editor.keyboard.selected_all);
    let mut rejected = false;
    ctx.input_mut(|input| input.events.retain(|event| {
        if matches!(event, egui::Event::Paste(text) | egui::Event::Text(text)
            if !cap_input_is_bounded(text))
        {
            rejected = true;
            false
        } else { true }
    }));
    let (changed, _) = osk::edit_physical_segment(&mut editor.keyboard, &mut editor.text, ctx, true, false, false, false);
    editor.invalid &= !changed;
    rejected |= !cap_input_is_bounded(&editor.text);
    let actions = draw(&mut editor.keyboard);
    // Cancellation always outranks confirmation. Consume the rejected input
    // even when Cancel is present, but never resurrect its discarded visit.
    let cancel = actions.iter().any(|action| matches!(action, osk::OverlayAction::Hide | osk::OverlayAction::Escape));
    let mut confirm = false;
    if !cancel && !rejected {
        for action in actions {
            let result = osk::apply_overlay_action(&mut editor.keyboard, &mut editor.text, action, Some(CAP_INPUT_MAX_BYTES), false);
            editor.invalid &= !result.changed;
            if result.submitted { confirm = true; break; }
        }
    }
    rejected |= !cap_input_is_bounded(&editor.text);
    if rejected {
        (editor.text, editor.keyboard.caret, editor.keyboard.selected_all) = before;
        editor.invalid = true;
        confirm = false;
        ctx.request_repaint();
    }
    (confirm, cancel, rejected)
}

pub(super) fn draw_cap_editor(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, screen: Rect) {
    use super::super::osk;
    let ctx = ui.ctx();
    let Some(mut editor) = bp.settings.download_cap_editor.take() else { return; };
    let visit = editor.visit;
    let offer = editor.offer;
    let live = with_downloads(f, |d, _| d.tv_settings());
    let current = DownloadScope::observe(f).record_preferences(live.as_ref());
    if f.app.exiting || f.app.demo || !cap_page(bp) || visit != CapVisit::current(bp, ctx)
        || offer.lang != i18n::language()
        || !primitives::rect_is_finite(screen) || !screen.is_positive()
        || !offer.scope.accepts_policy_origin(current) || !live.as_ref().is_some_and(|s| offer.matches(s))
    {
        restore_cap_row(bp, ctx, visit, live.as_ref().is_some_and(|s| s.limit_bandwidth));
        return;
    }
    let nav = editor.take_input(cap_frame(ctx));
    let active = nav.is_some() && ui.is_enabled() && ctx.current_pass_index() == 0 && !ctx.will_discard();
    let (mut confirm, cancel, rejected) = if active && let Some(nav) = nav {
        edit_cap_frame(&mut editor, ctx, |keyboard|
            osk::draw_overlay(keyboard, ui, &f.t, f.s, screen, f.now, t!("Confirm"), nav))
    } else {
        // No root input receipt on the opening frame. Paint the field but
        // do not accept either the opening click or a pending key release.
        ctx.request_repaint();
        (false, false, false)
    };
    // Overlay layout itself can request a rerun. A discarded pass is
    // never a valid source of an affirmative write.
    confirm &= !ctx.will_discard() && cap_draft_rect(ui, f.s, screen).is_some();
    if cancel {
        restore_cap_row(bp, ctx, visit, true);
        return;
    }
    if confirm {
        let result = with_downloads(f, |d, cx| {
            offer.confirm(&editor.text, d.tv_settings(), |next| {
                d.tv_apply(cx, next);
                d.tv_settings()
            })
        });
        match result {
            Some(DownloadCapConfirmation::Readback(actual)) => {
                f.actions.push(Action::Toast(format!("{}: {actual}", t!("Speed limit"))));
                restore_cap_row(bp, ctx, visit, true);
                return;
            }
            Some(DownloadCapConfirmation::Invalid) => {
                // Keep this visit's draft available for correction. Nothing
                // was written; Back still discards its whole input batch.
                editor.invalid = true;
                f.actions.push(Action::Toast(format!("{}: {}–{}", t!("Invalid value"),
                    offer.unit.decimal(MIN_CAP_KIB, offer.lang), offer.unit.display(MAX_CAP_KIB, offer.lang))));
                ctx.request_repaint();
            }
            Some(DownloadCapConfirmation::Stale) | None => {
                restore_cap_row(bp, ctx, visit, false);
                return;
            }
        }
    }

    paint_cap_draft(&mut editor, ui, f, screen, active && !rejected);
    bp.settings.download_cap_editor = Some(editor);
}

fn cap_panel_size(available_width: f32, gap: f32, scale: f32) -> Option<(f32, f32)> {
    let height = (74.0 * scale).min(gap - 8.0);
    let width = (380.0 * scale).min(available_width - 16.0);
    (height >= 44.0 && width >= 144.0).then_some((width, height))
}

fn cap_panel_bounds(screen: Rect, keyboard: Option<Rect>, scale: f32) -> Option<Rect> {
    let keyboard = keyboard.map(|r| r.intersect(screen)).filter(|r| r.is_positive());
    let (top, bottom) = keyboard.map_or((screen.top(), screen.center().y), |r| {
        if r.top() - screen.top() >= screen.bottom() - r.bottom() {
            (screen.top(), r.top())
        } else {
            (r.bottom(), screen.bottom())
        }
    });
    let (width, height) = cap_panel_size(screen.width(), bottom - top, scale)?;
    let pos = pos2(screen.center().x - width * 0.5, (top + bottom - height) * 0.5);
    Some(Rect::from_min_size(pos, vec2(width, height)))
}

fn cap_draft_rect(ui: &Ui, scale: f32, screen: Rect) -> Option<Rect> {
    cap_panel_bounds(screen, super::super::osk::painted_keyboard_rect(ui.ctx()),
        primitives::sanitize_scale(scale))
}

fn paint_cap_draft(editor: &mut DownloadCapEditor, ui: &Ui, f: &Frame, screen: Rect, active: bool) {
    use super::super::osk;
    let ctx = ui.ctx();
    let scale = primitives::sanitize_scale(f.s);
    let Some(bounds) = cap_draft_rect(ui, f.s, screen) else { return; };
    let width = bounds.width();
    let height = bounds.height();
    let pos = bounds.min;
    egui::Area::new(editor.id.with("draft")).order(egui::Order::Foreground)
        .fixed_pos(pos).show(ctx, |panel| {
            let (rect, _) = panel.allocate_exact_size(vec2(width, height), egui::Sense::hover());
            let p = panel.painter().with_clip_rect(rect);
            p.rect_filled(rect, paint::radius(4.0 * scale), Color32::from_rgb(35, 38, 46));
            let title = if editor.invalid { t!("Invalid value") } else { t!("Speed limit") };
            let label = format!("{title} ({})", editor.offer.unit.label());
            let inset = (10.0 * scale).min(height * 0.13);
            let label_height = (22.0 * scale).min(height * 0.34);
            let font = w::font((16.0 * scale).min(label_height));
            paint::line(&p, pos2(rect.left() + inset, rect.top() + inset), Align2::LEFT_TOP,
                &label, font.clone(), SpPalette::HIGH_EMPHASIS, width - 2.0 * inset);
            let field = Rect::from_min_max(pos2(rect.left() + inset, rect.top() + label_height + inset),
                rect.right_bottom() - vec2(inset, inset));
            p.rect_filled(field, paint::radius(2.0 * scale), Color32::from_rgb(14, 20, 27));
            let inner = field.shrink2(vec2(inset, 0.0));
            let response = panel.interact(field, editor.id, if active { egui::Sense::click() } else { egui::Sense::hover() });
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, active, &label));
            if active && response.clicked() && let Some(at) = response.interact_pointer_pos() {
                editor.keyboard.caret = osk::library_launcher_caret_at(&p, inner, &editor.text, font.clone(),
                    SpPalette::HIGH_EMPHASIS, editor.keyboard.caret, at);
                editor.keyboard.selected_all = false;
            }
            osk::paint_single_line_field(&p, inner, &editor.text, "", font, &f.t,
                f.now, true, editor.keyboard.caret, editor.keyboard.selected_all);
        });
}

// The listed native picker refreshes its origin each frame, but its callback
// must still authorize the reviewed value at the actual extension write. Keep
// each edit narrow: a simultaneous region/queue/other preference is not lost.
#[derive(Clone, Copy)]
enum DownloadEdit {
    WhilePlaying(bool),
    LimitEnabled { enabled: bool, kib: u32 },
    Limit { before: u32, after: u32, show_bits: bool },
    ScheduleEnabled { enabled: bool, from: u8, to: u8 },
    ScheduleHours { from: u8, to: u8, next_from: u8, next_to: u8 },
    Connections { before: u32, after: u32 },
    ShowBits(bool),
}

impl DownloadEdit {
    fn queue_sensitive(self) -> bool {
        matches!(self, Self::LimitEnabled { .. } | Self::Limit { .. }
            | Self::ScheduleEnabled { .. } | Self::ScheduleHours { .. } | Self::Connections { .. })
    }

    fn apply(self, current: &mut DownloadSettings) -> bool {
        match self {
            Self::WhilePlaying(old) if current.while_playing == old => current.while_playing = !old,
            Self::LimitEnabled { enabled, kib }
                if (current.limit_bandwidth, current.limit_kbps) == (enabled, kib) && (MIN_CAP_KIB..=MAX_CAP_KIB).contains(&kib) => current.limit_bandwidth = !enabled,
            Self::Limit { before, after, show_bits }
                if current.limit_bandwidth && current.limit_kbps == before && before != after
                    && current.show_bits == show_bits
                    && (MIN_CAP_KIB..=MAX_CAP_KIB).contains(&after) => current.limit_kbps = after,
            Self::ScheduleEnabled { enabled, from, to }
                if (current.schedule, current.schedule_from, current.schedule_to) == (enabled, from, to)
                    && from < 24 && to < 24 => current.schedule = !enabled,
            Self::ScheduleHours { from, to, next_from, next_to }
                if current.schedule && (current.schedule_from, current.schedule_to) == (from, to)
                    && ((from != next_from) ^ (to != next_to)) && next_from < 24 && next_to < 24 => {
                current.schedule_from = next_from;
                current.schedule_to = next_to;
            }
            Self::Connections { before, after }
                if current.connections == before && before != after && (4..=48).contains(&after) => current.connections = after,
            Self::ShowBits(old) if current.show_bits == old => current.show_bits = !old,
            _ => return false,
        }
        true
    }
}

fn bounded_download_pick<T: Copy + Ord>(presets: &[T], current: T, change: ChoiceChange) -> Option<T> {
    let target = match change {
        ChoiceChange::Pick(index) => presets.get(index).copied(),
        ChoiceChange::Step(delta) if delta < 0 => presets.iter().rev().copied().find(|value| *value < current),
        ChoiceChange::Step(delta) if delta > 0 => presets.iter().copied().find(|value| *value > current),
        ChoiceChange::Step(_) => None,
    }?;
    (target != current).then_some(target)
}

fn download_hour_pick(current: u8, change: ChoiceChange) -> Option<u8> {
    const HOURS: [u8; 24] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23];
    (current < 24).then_some(())?;
    bounded_download_pick(&HOURS, current, change)
}

fn commit_download_edit(scope: Option<DownloadScope>, bp: &mut BigPicture, f: &mut Frame,
    ctx: &egui::Context, edit: DownloadEdit) {
    if let Some(scope) = scope {
        let owned = if edit.queue_sensitive() { scope.owns_policy_row(bp, f) }
            else { scope.owns_row(bp, f) };
        if !owned || f.app.exiting || ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
    }
    with_downloads(f, |d, cx| {
        let mut latest = d.tv_settings();
        if edit.queue_sensitive() && let Some(scope) = scope
            && scope.preference_origin != Some(DownloadPreferenceOrigin::from_settings(&latest))
        { return; }
        if edit.apply(&mut latest) {
            d.tv_apply(cx, latest); // persists the actual window and publishes/reschedules the policy
            ctx.request_repaint();
        }
    });
}

fn scoped_download_edit(scope: Option<DownloadScope>, edit: DownloadEdit) -> Act {
    act(move |bp, f, ctx| commit_download_edit(scope, bp, f, ctx, edit))
}

fn append_extension_download_rows(out: &mut Vec<Row>, snapshot: DownloadSnapshot, scope: Option<DownloadScope>, cap_editor: bool) {
    let DownloadSnapshot { settings: s, regions, status, view, catalog_request } = snapshot;
    out.extend([
        toggle(
            "dl-while-playing",
            t!("Allow downloads while playing"),
            t!("When disabled, Aurora pauses its own downloads while a game is running."),
            s.while_playing,
            scoped_download_edit(scope, DownloadEdit::WhilePlaying(s.while_playing)),
        ),
        native_region_row(s.region.clone(), regions, view, status, catalog_request),
        toggle("dl-limit-bw", t!("Limit bandwidth"), "", s.limit_bandwidth, scoped_download_edit(scope, DownloadEdit::LimitEnabled { enabled: s.limit_bandwidth, kib: s.limit_kbps })),
    ]);
    if s.limit_bandwidth && let Some(scope) = scope.filter(|_| cap_editor) {
        out.push(action_row(DOWNLOAD_CAP_ROW, "", t!("Speed limit"), Act::OpenDownloadCap(DownloadCapOffer {
            scope, before: s.limit_kbps, unit: DownloadRateUnit::for_bits(s.show_bits),
            lang: i18n::language(),
        })));
    } else if s.limit_bandwidth {
        let speeds: &'static [u32] = if client::STANDALONE_ARM {
            &[256, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000]
        } else { &SPEEDS_KBPS };
        let before = s.limit_kbps;
        let unit = DownloadRateUnit::for_bits(s.show_bits);
        let lang = i18n::language();
        let radix = rate_decimal_separator(lang);
        out.push(choice(
            "dl-speed",
            t!("Speed limit"),
            "",
            unit.display(before, lang),
            before <= speeds[0],
            before >= speeds[speeds.len() - 1],
            keyed_menu_step(speeds.iter().map(|&speed| (
                view.policy_key(&format!("limit:{before}:{speed}:{}:{radix}", unit.label())), unit.display(speed, lang))),
            speeds.iter().position(|speed| *speed == before), move |bp, f, ctx, change| {
                if let Some(after) = bounded_download_pick(speeds, before, change) {
                    commit_download_edit(scope, bp, f, ctx, DownloadEdit::Limit { before, after, show_bits: s.show_bits });
                }
            }),
        ));
    }
    let label = if client::STANDALONE_ARM {
        t!("Queue automatic updates only between")
    } else {
        t!("Only auto-update games between")
    };
    let note = if s.schedule && s.schedule_from == s.schedule_to {
        t!("Equal hours block all new automatic updates.")
    } else if client::STANDALONE_ARM {
        t!("Local time. Existing downloads continue. No scheduled wake.")
    } else {
        ""
    };
    out.push(toggle("dl-schedule", label, note, s.schedule, scoped_download_edit(scope, DownloadEdit::ScheduleEnabled { enabled: s.schedule, from: s.schedule_from, to: s.schedule_to })));
    if s.schedule {
        out.push(choice(
            "dl-from",
            t!("From"),
            "",
            hour(s.schedule_from),
            s.schedule_from == 0,
            s.schedule_from == 23,
            keyed_menu_step((0u8..24).map(|h| (view.policy_key(&format!("from:{}:{}:{h}", s.schedule_from, s.schedule_to)), hour(h))),
                Some(s.schedule_from as usize), move |bp, f, ctx, change| {
                    if let Some(next_from) = download_hour_pick(s.schedule_from, change) {
                        commit_download_edit(scope, bp, f, ctx, DownloadEdit::ScheduleHours {
                            from: s.schedule_from, to: s.schedule_to, next_from, next_to: s.schedule_to,
                        });
                    }
                }),
        ));
        out.push(choice(
            "dl-to",
            t!("To"),
            "",
            hour(s.schedule_to),
            s.schedule_to == 0,
            s.schedule_to == 23,
            keyed_menu_step((0u8..24).map(|h| (view.policy_key(&format!("to:{}:{}:{h}", s.schedule_from, s.schedule_to)), hour(h))),
                Some(s.schedule_to as usize), move |bp, f, ctx, change| {
                    if let Some(next_to) = download_hour_pick(s.schedule_to, change) {
                        commit_download_edit(scope, bp, f, ctx, DownloadEdit::ScheduleHours {
                            from: s.schedule_from, to: s.schedule_to, next_from: s.schedule_from, next_to,
                        });
                    }
                }),
        ));
    }
    if scope.is_none_or(|view| view.expanded) {
        let before = s.connections;
        out.push(choice(
            if scope.is_some() { "dl-advanced-connections" } else { "dl-connections" },
            t!("Parallel connections"),
            "",
            before.to_string(),
            before <= CONNECTIONS[0],
            before >= CONNECTIONS[CONNECTIONS.len() - 1],
            keyed_menu_step(CONNECTIONS.map(|count| (view.policy_key(&format!("connections:{before}:{count}")), count.to_string())),
                CONNECTIONS.iter().position(|count| *count == before), move |bp, f, ctx, change| {
                    if let Some(after) = bounded_download_pick(&CONNECTIONS, before, change) {
                        commit_download_edit(scope, bp, f, ctx, DownloadEdit::Connections { before, after });
                    }
                }),
        ));
    }
    out.push(toggle(
        "dl-bits",
        t!("Show speeds in bits per second"),
        "",
        s.show_bits,
        scoped_download_edit(scope, DownloadEdit::ShowBits(s.show_bits)),
    ));
}

fn append_platform_download_rows(out: &mut Vec<Row>, show_advanced: bool) {
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    out.push(toggle(
        "dl-steam-gameplay",
        t!("Allow downloads during gameplay"),
        t!("Let Steam update other games and download shaders while you play. Off uses less memory."),
        client::gameplay_downloads(),
        act(|_, _, _| {
            client::set_gameplay_downloads(!client::gameplay_downloads());
            client::apply_steam_prefs();
        }),
    ));
    if !show_advanced { return; }
    // Shader pre-caching & Vulkan pre-compilation.
    let locked = client::steam_settings_locked();
    if let Some(precache) = client::steam_setting(client::SteamSetting::ShaderPreCaching) {
        let note = locked
            .map(|why| i18n::tr_dyn(why).to_string())
            .unwrap_or_else(|| t!("Download shaders already compiled for your GPU and driver, so games stutter less.").into());
        out.push(toggle_enabled(
            "dl-shader-precache",
            t!("Enable shader pre-caching"),
            &note,
            precache,
            locked.is_none(),
            act(move |_, _, _| {
                let _ = client::set_steam_setting(client::SteamSetting::ShaderPreCaching, !precache);
            }),
        ));
    } else if !client::STANDALONE_ARM {
        out.push(Row::Info { label: t!("Enable shader pre-caching").into(), value: t!("Unavailable").into() });
    }
    #[cfg(not(windows))]
    {
        let precompile = client::shaders::precompile();
        out.push(toggle(
            "dl-shader-precompile",
            t!("Compile shaders before a game starts"),
            t!("Compile missing Vulkan shaders on launch instead of running Steam's background shader worker."),
            precompile,
            act(move |_, _, _| {
                client::shaders::set_precompile(!precompile);
                client::apply_steam_prefs();
            }),
        ));
        if !precompile
            && let Some(bg) = client::steam_setting(client::SteamSetting::ShaderBackgroundProcessing)
        {
            let note = locked
                .map(|why| i18n::tr_dyn(why).to_string())
                .unwrap_or_else(|| t!("Steam compiles downloaded shaders while it's open and idle.").into());
            out.push(toggle_enabled(
                "dl-shader-bg",
                t!("Allow background processing of Vulkan shaders"),
                &note,
                bg,
                locked.is_none(),
                act(move |_, _, _| {
                    let _ = client::set_steam_setting(client::SteamSetting::ShaderBackgroundProcessing, !bg);
                }),
            ));
        } else if !precompile && !client::STANDALONE_ARM {
            out.push(Row::Info { label: t!("Allow background processing of Vulkan shaders").into(),
                value: t!("Unavailable").into() });
        }
    }
    #[cfg(windows)]
    if let Some(bg) = client::steam_setting(client::SteamSetting::ShaderBackgroundProcessing) {
        let note = locked
            .map(|why| i18n::tr_dyn(why).to_string())
            .unwrap_or_else(|| t!("Steam compiles downloaded shaders while it's open and idle.").into());
        out.push(toggle_enabled(
            "dl-shader-bg",
            t!("Allow background processing of Vulkan shaders"),
            &note,
            bg,
            locked.is_none(),
            act(move |_, _, _| {
                let _ = client::set_steam_setting(client::SteamSetting::ShaderBackgroundProcessing, !bg);
            }),
        ));
    } else if !client::STANDALONE_ARM {
        out.push(Row::Info { label: t!("Allow background processing of Vulkan shaders").into(),
            value: t!("Unavailable").into() });
    }
}

#[cfg(test)]
mod extension_availability_tests {
    use super::*;

    #[test]
    fn w36_download_limit_and_hour_picks_are_bounded_and_reviewed() {
        let presets = [256, 500, 1_000, 100_000];
        use ChoiceChange::{Pick, Step};
        assert_eq!(bounded_download_pick(&presets, 712, Step(-1)), Some(500));
        assert_eq!(bounded_download_pick(&presets, 712, Step(1)), Some(1_000));
        assert_eq!(bounded_download_pick(&presets, 256, Step(-1)), None);
        assert_eq!(bounded_download_pick(&presets, 100_000, Step(2)), None);
        assert_eq!(bounded_download_pick(&presets, 712, Step(0)), None);
        assert_eq!(bounded_download_pick(&presets, 712, Pick(99)), None);
        assert_eq!(bounded_download_pick(&presets, 500, Pick(1)), None);
        assert_eq!(bounded_download_pick(&presets, 712, Pick(0)), Some(256));
        assert_eq!(download_hour_pick(23, Step(2)), None);
        assert_eq!(download_hour_pick(0, Step(-1)), None);
        assert_eq!(download_hour_pick(23, Pick(0)), Some(0));
        assert_eq!(download_hour_pick(0, Pick(23)), Some(23));
        for bad in [Step(0), Pick(24), Pick(usize::MAX), Pick(0)] {
            assert_eq!(download_hour_pick(0, bad), None);
        }
        assert_eq!(download_hour_pick(24, Pick(0)), None);
        let en = i18n::Lang::English;
        assert_eq!(DownloadRateUnit::Kilobytes.display(256, en), "262.144 KB/s");
        assert_eq!(DownloadRateUnit::Kilobits.display(100_000, en), "819200 Kbps");
    }

    #[test]
    fn w52_download_cap_unit_preserves_every_representable_native_rate() {
        let en = i18n::Lang::English;
        for kib in 256..=100_000 {
            for unit in [DownloadRateUnit::Kilobits, DownloadRateUnit::Kilobytes] {
                assert_eq!(unit.parse(&unit.decimal(kib, en), en), Some(kib));
            }
        }
        assert_eq!(DownloadRateUnit::Kilobits.display(712, en), "5832.704 Kbps");
        assert_eq!(DownloadRateUnit::Kilobytes.display(712, en), "729.088 KB/s");
        assert_eq!(DownloadRateUnit::Kilobytes.parse("1001", en), Some(977));
        for invalid in ["", " ", ".5", "1.", "-1", "+1", "NaN", "1e3", "1,2", "1000.0001",
            "262.143", "102400.001"] {
            assert_eq!(DownloadRateUnit::Kilobytes.parse(invalid, en), None, "{invalid}");
        }
        for invalid in ["2097.151", "819200.001"] {
            assert_eq!(DownloadRateUnit::Kilobits.parse(invalid, en), None, "{invalid}");
        }
    }

    #[test]
    fn w53_region_unknown_selection_never_exposes_saved_id() {
        for saved in ["41","host:fixture.example.com"] {
            let cfg=DownloadSettings{region:saved.into(),..Default::default()};
            let mut rows=Vec::new();
            append_missing_download_rows(&mut rows,Some(&cfg),None);
            assert!(rows.iter().any(|row|matches!(row,Row::Choice{key,value,..}
                if key=="dl-region" && value==t!("Not verified") && value!=saved)));
        }
    }

    #[test]
    fn w52_unavailable_download_cap_retains_native_units_and_noncommitting_choice() {
        let scope = DownloadScope::next(None, 17, true, 9);
        for scope in [None, Some(scope)] {
            for bits in [false, true] {
                let settings = DownloadSettings {
                    limit_bandwidth: true, limit_kbps: 712, show_bits: bits, ..Default::default()
                };
                let mut rows = Vec::new();
                let lang = i18n::language();
                append_missing_download_rows(&mut rows, Some(&settings), scope);
                let mut speed = rows.iter().filter(|row| matches!(row, Row::Choice { key, .. } if key == "dl-speed"));
                let Row::Choice { value, at_start, at_end, step, .. } = speed.next().expect("last-known cap row") else {
                    unreachable!()
                };
                assert_eq!(value, &DownloadRateUnit::for_bits(bits).display(712, lang));
                let menu = step.menu.as_ref().expect("retained selector shape");
                assert!(*at_start && *at_end && menu.entries.is_empty() && menu.selected.is_none());
                assert!(speed.next().is_none());
            }
            let mut rows = Vec::new();
            append_missing_download_rows(&mut rows, None, scope);
            assert!(!rows.iter().any(|row| matches!(row, Row::Choice { key, .. } if key == "dl-speed")));
        }
    }

    fn cap_offer_for(settings: &DownloadSettings) -> DownloadCapOffer {
        let view = DownloadScope::next(None, 17, true, 9)
            .with_preference_origin(Some(DownloadPreferenceOrigin::from_settings(settings)));
        let rows = download_settings_rows(true, Some(UpdateDefaultReview { automatic: true, revision: 1 }), Some(DownloadSnapshot {
            settings: settings.clone(), regions: vec![], status: RegionProbeStatus::Empty, view, catalog_request: None,
        }), Some(view), None);
        rows.into_iter().find_map(|row| match row {
            Row::Button { key, act: Act::OpenDownloadCap(offer), .. } if key == DOWNLOAD_CAP_ROW =>
                Some(DownloadCapOffer { lang: i18n::Lang::English, ..offer }),
            _ => None,
        }).expect("the Steam launcher cap is a real editor, not a preset")
    }


    #[test]
    fn m56w_midnight_window_cancelled_cap_and_unit_reentry_keep_canonical_policy() {
        use crate::builtin::downloads::admits_update;
        let lang = i18n::Lang::French;
        let mut s = DownloadSettings { region:"fixture".into(), connections:12,
            schedule:true, schedule_from:23, schedule_to:0,
            limit_bandwidth:true, limit_kbps:712, show_bits:false, ..Default::default() };
        let observe = |prior: Option<DownloadScope>, state:&DownloadSettings| {
            DownloadScope::next(prior, 17, true, 9)
                .with_preference_origin(Some(DownloadPreferenceOrigin::from_settings(state)))
        };
        let make_offer = |scope:DownloadScope, state:&DownloadSettings| DownloadCapOffer {
            scope, before:state.limit_kbps, unit:DownloadRateUnit::for_bits(state.show_bits), lang,
        };
        let admission = |state:&DownloadSettings, hm| {
            admits_update(state.schedule.then_some((state.schedule_from,state.schedule_to)),hm)
        };
        let a = observe(None,&s);
        let old = make_offer(a,&s);
        assert!(old.editable());
        assert_eq!(old.display(),"729,088 KB/s");
        assert!(admission(&s,"23:59"));
        assert!(!admission(&s,"00:00"),"end midnight is excluded");
        assert_eq!(old.confirm("",s.clone(), |_| panic!("empty cap wrote")),DownloadCapConfirmation::Invalid);
        // Cancel discards the invalid draft; no provider callback has run.
        assert_eq!(s.limit_kbps,712);
        let end = DownloadEdit::ScheduleHours {from:23,to:0,next_from:23,
            next_to:download_hour_pick(0,ChoiceChange::Pick(1)).unwrap()};
        assert!(end.apply(&mut s));
        assert!(!end.apply(&mut s));
        let b=observe(Some(a),&s);
        assert!(!a.accepts_policy_origin(b));
        assert!(admission(&s,"00:59") && !admission(&s,"01:00"));
        assert_eq!(old.confirm("729,088",s.clone(), |_| panic!("old window offer wrote")),DownloadCapConfirmation::Stale);
        assert!(DownloadEdit::ShowBits(false).apply(&mut s));
        assert_eq!(s.limit_kbps,712);
        let c=observe(Some(b),&s);
        let bits=make_offer(c,&s);
        assert_eq!(bits.display(),"5832,704 Kbps");
        assert_eq!(old.confirm("729,088",s.clone(), |_| panic!("old unit offer wrote")),DownloadCapConfirmation::Stale);
        assert_eq!(bits.confirm("",s.clone(), |_| panic!("empty bit draft wrote")),DownloadCapConfirmation::Invalid);
        // A failed/abandoned edit and return to the exact old value cannot
        // resurrect a retired list/editor generation.
        assert!(DownloadEdit::ShowBits(true).apply(&mut s));
        let d=observe(Some(c),&s);
        assert!(DownloadEdit::ScheduleHours{from:23,to:1,next_from:23,next_to:0}.apply(&mut s));
        let returned=observe(Some(d),&s);
        assert!(old.matches(&s));
        assert!(!a.accepts_policy_origin(returned));
        assert_ne!(a.policy_key("to:23:0:1"),returned.policy_key("to:23:0:1"));
        assert_eq!(make_offer(returned,&s).display(),"729,088 KB/s");
        assert!(DownloadEdit::ShowBits(false).apply(&mut s));
        let current=observe(Some(returned),&s);
        let fresh=make_offer(current,&s);
        let mut writes=0;
        let mut seen=None;
        let result=fresh.confirm("8008",s.clone(), |next| {
            writes+=1;
            assert_eq!(next.limit_kbps,977,"8008 Kbps is a ceiling, not rounded up");
            assert_eq!((next.schedule_from,next.schedule_to),(23,0));
            assert_eq!((next.region.as_str(),next.connections),("fixture",12));
            // The selected value is not itself the returned authoritative value.
            let actual=DownloadSettings {limit_kbps:976,..next};
            seen=Some(actual.clone());actual
        });
        assert_eq!(writes,1);
        assert_eq!(result,DownloadCapConfirmation::Readback("7995,392 Kbps".into()));
        s=seen.unwrap();
        let final_scope=observe(Some(current),&s);
        assert!(!current.accepts_policy_origin(final_scope));
        assert_eq!(make_offer(final_scope,&s).display(),"7995,392 Kbps");
        assert_eq!(fresh.confirm("8008",s.clone(), |_| panic!("stale draft wrote twice")),DownloadCapConfirmation::Stale);
        assert!(admission(&s,"23:59") && !admission(&s,"00:00"));
        assert_eq!(s.limit_kbps,976);
    }

    #[test]
    fn m56w_clear_cap_cancel_and_reopen_after_midnight_and_unit_change() {
        use super::super::super::{Press,osk::OverlayAction};
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        bp.open_settings_at(DOWNLOADS,0.0);
        apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
        bp.sync_skin_with_ctx(&ctx);
        bp.active=true;
        let mut settings=DownloadSettings {schedule:true,schedule_from:23,schedule_to:0,
            limit_bandwidth:true,limit_kbps:712,show_bits:false,..Default::default()};
        let old=cap_offer_for(&settings);
        let visit=CapVisit::current(&bp,&ctx);
        let mut draft=DownloadCapEditor::new(old,visit,cap_row_id());
        let mut frame=ctx.run_ui(egui::RawInput::default(),|ui|{
            assert_eq!(edit_cap_frame(&mut draft,ui.ctx(), |_|vec![OverlayAction::SelectAll,OverlayAction::Backspace]),(false,false,false));
            assert!(draft.text.is_empty());
            assert_eq!(old.confirm(&draft.text,settings.clone(), |_|panic!("blank draft wrote")),DownloadCapConfirmation::Invalid);
            draft.invalid=true;
            assert_eq!(edit_cap_frame(&mut draft,ui.ctx(), |_|vec![OverlayAction::Submit,OverlayAction::Hide]),(false,true,false));
        });
        textures.finish(&mut frame);
        bp.settings.download_cap_editor=Some(draft);
        assert!(consume_active_settings_back(&mut bp));
        let mut presses=vec![(Press::A,false),(Press::B,false)];
        assert!(capture_cap_editor(&mut bp,&ctx,&mut presses,true,true));
        assert!(presses.is_empty() && bp.settings.download_cap_editor.is_none());
        assert_eq!(bp.focus.current,Some(cap_row_id()));
        assert_eq!((settings.limit_kbps,settings.show_bits,settings.schedule_to),(712,false,0));
        assert!(DownloadEdit::ScheduleHours{from:23,to:0,next_from:23,next_to:1}.apply(&mut settings));
        assert!(DownloadEdit::ShowBits(false).apply(&mut settings));
        bp.open_settings_at(GENERAL,1.0);
        bp.open_settings_at(DOWNLOADS,2.0);
        let fresh=cap_offer_for(&settings);
        let reopened=DownloadCapEditor::new(fresh,CapVisit::current(&bp,&ctx),cap_row_id());
        assert!(!reopened.invalid && reopened.keyboard.selected_all);
        assert_eq!(reopened.text,"5832.704");
        assert_eq!(fresh.display(),"5832.704 Kbps");
        assert_eq!(old.confirm("729.088",settings.clone(), |_|panic!("retired draft wrote")),DownloadCapConfirmation::Stale);
        assert_eq!((settings.limit_kbps,settings.schedule_from,settings.schedule_to),(712,23,1));
    }

    #[test]
    fn w52_cap_confirms_arbitrary_rate_once_and_shows_only_the_reread() {
        let old = DownloadSettings {
            limit_bandwidth: true, limit_kbps: 500, show_bits: false, region: "42".into(), ..Default::default()
        };
        let offer = cap_offer_for(&old);
        assert!(offer.editable());
        assert_eq!(offer.display(), "512 KB/s");
        let mut writes = 0;
        let result = offer.confirm("729.088", old.clone(), |next| {
            writes += 1;
            assert_eq!(next.limit_kbps, 712);
            assert_eq!(next.region, "42");
            // Fake an authoritative adjusted result, distinct from the draft.
            DownloadSettings { limit_kbps: 713, ..next }
        });
        assert_eq!(writes, 1);
        assert_eq!(result, DownloadCapConfirmation::Readback("730.112 KB/s".into()));

        let actual = DownloadSettings { limit_kbps: 712, ..old };
        assert_eq!(offer.confirm("729.088", actual.clone(), |_| panic!("old offer wrote again")),
            DownloadCapConfirmation::Stale);
        let fresh = cap_offer_for(&actual);
        assert_eq!(fresh.display(), "729.088 KB/s");
        assert_eq!(fresh.confirm("729.088", actual, |_| panic!("unchanged input wrote")),
            DownloadCapConfirmation::Readback("729.088 KB/s".into()));
    }

    #[test]
    fn w52_cap_rejects_invalid_or_obsolete_numeric_drafts() {
        let old = DownloadSettings { limit_bandwidth: true, limit_kbps: 712, show_bits: false, ..Default::default() };
        let offer = cap_offer_for(&old);
        for text in ["", " ", "-1", "NaN", "1e3", "262.143", "102400.001"] {
            assert_eq!(offer.confirm(text, old.clone(), |_| panic!("invalid cap wrote")),
                DownloadCapConfirmation::Invalid, "{text}");
        }
        let bits = DownloadSettings { show_bits: true, ..old.clone() };
        assert_eq!(offer.confirm("1.25", bits.clone(), |_| panic!("old unit wrote")),
            DownloadCapConfirmation::Stale);
        let new_offer = cap_offer_for(&bits);
        assert_eq!(new_offer.display(), "5832.704 Kbps");
        assert_eq!(new_offer.confirm("5832.704", bits, |_| panic!("changing unit rewrote rate")),
            DownloadCapConfirmation::Readback("5832.704 Kbps".into()));
        let returned = offer.scope.with_preference_origin(None)
            .with_preference_origin(offer.scope.preference_origin);
        assert!(!offer.scope.accepts_policy_origin(returned), "a vanished provider cannot rearm the old session");
    }

    #[test]
    fn w52_cap_localizes_decimal_without_accepting_grouping_or_changing_units() {
        use i18n::Lang::{English, French, Russian, SimplifiedChinese, Spanish};
        let kbytes = DownloadRateUnit::Kilobytes;
        for lang in [French, Spanish, Russian] {
            assert_eq!(kbytes.decimal(712, lang), "729,088");
            assert_eq!(kbytes.parse("729,088", lang), Some(712));
            assert_eq!(kbytes.parse("729.088", lang), Some(712));
            assert_eq!(kbytes.parse("262,144", lang), Some(256));
            assert_eq!(kbytes.parse("102400", lang), Some(100_000));
            for bad in ["262,143", "102400,001", "1,2.3", "1,2,3", "1 024", "1\u{202f}024,3",
                "1\u{a0}024,3", "1,", "1000,0001", "+1,2", "1e0", "1,2 KB/s"]
            {
                assert_eq!(kbytes.parse(bad, lang), None, "{bad}");
            }
        }
        assert_eq!(kbytes.parse("729,088", English), None);
        assert_eq!(kbytes.parse("729,088", SimplifiedChinese), None);
        let fullwidth = "\u{ff17}\u{ff12}\u{ff19}\u{ff0e}\u{ff10}\u{ff18}\u{ff18}";
        assert_eq!(kbytes.parse(fullwidth, SimplifiedChinese), Some(712));
        assert_eq!(kbytes.parse(fullwidth, English), None);
        assert_eq!(kbytes.parse("\u{ff11}\u{ff0e}.5", SimplifiedChinese), None);
        let old = DownloadSettings {
            limit_bandwidth: true, limit_kbps: 500, show_bits: true, ..Default::default()
        };
        let offer = DownloadCapOffer { lang: French, ..cap_offer_for(&old) };
        assert_eq!(offer.display(), "4096 Kbps");
        assert_eq!(offer.confirm("5832,7.04", old.clone(), |_| panic!("invalid draft wrote")),
            DownloadCapConfirmation::Invalid);
        assert_eq!(offer.confirm("5832,704", old, |after| {
            assert_eq!(after.limit_kbps, 712);
            assert!(after.show_bits);
            after
        }), DownloadCapConfirmation::Readback("5832,704 Kbps".into()));
    }

    #[test]
    fn w52_cap_real_ceiling_restores_exact_kib_after_unlimited_and_unit_switch() {
        let en = i18n::Lang::English;
        let bytes = DownloadRateUnit::Kilobytes;
        let bits = DownloadRateUnit::Kilobits;
        assert_eq!(bytes.parse("262.144", en), Some(256));
        assert_eq!(bits.parse("2097.152", en), Some(256));
        assert_eq!(bytes.parse("1001", en), Some(977)); // 1,000,448 B/s, not 1,001,472
        assert_eq!(bits.parse("8008", en), Some(977));
        assert_eq!(bytes.parse("102400", en), Some(MAX_CAP_KIB));
        assert_eq!(bits.parse("819200", en), Some(MAX_CAP_KIB));
        assert_eq!(bytes.parse("729.088\r\n900", en), None);
        assert_eq!(bytes.parse(&format!("{}729.088", " ".repeat(4096)), en), None);

        let mut settings = DownloadSettings { limit_bandwidth: true, limit_kbps: 977,
            show_bits: false, ..Default::default() };
        assert!(DownloadEdit::LimitEnabled { enabled: true, kib: 977 }.apply(&mut settings));
        assert!(!settings.limit_bandwidth);
        assert!(DownloadEdit::ShowBits(false).apply(&mut settings));
        assert_eq!(settings.limit_kbps, 977);
        assert!(DownloadEdit::LimitEnabled { enabled: false, kib: 977 }.apply(&mut settings));
        assert_eq!(cap_offer_for(&settings).display(), "8003.584 Kbps");
    }

    #[test]
    fn w52_cap_draft_150pct_keeps_narrow_field_clear_of_keyboard() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 240.0));
        let keyboard = Rect::from_min_max(pos2(0.0, 90.0), screen.max);
        let field = cap_panel_bounds(screen, Some(keyboard), 1.5).expect("narrow numeric panel");
        assert!(screen.contains_rect(field));
        assert_eq!(field.width(), 304.0);
        assert!(field.height() >= 44.0 && field.bottom() < keyboard.top());
        assert!(cap_panel_bounds(screen, Some(screen), 1.5).is_none());
    }

    #[test]
    fn w53_cap_invalid_paste_retains_prior_selection_and_blocks_same_frame_submit() {
        use super::super::super::osk::{self, OskInput};
        let settings = DownloadSettings { limit_bandwidth: true, limit_kbps: 500,
            show_bits: false, ..Default::default() };
        for (lang, draft, scale) in [
            (i18n::Lang::English, "729.088", 1.0),
            (i18n::Lang::SimplifiedChinese, "\u{ff17}\u{ff12}\u{ff19}\u{ff0e}\u{ff10}\u{ff18}\u{ff18}", 1.5),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            bp.open_settings_at(DOWNLOADS, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp.active = true;
            let offer = DownloadCapOffer { lang, ..cap_offer_for(&settings) };
            let mut editor = DownloadCapEditor::new(offer, CapVisit::current(&bp, &ctx), cap_row_id());
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let theme = ui::Theme::default();
            let mut time = 1.0;
            let mut drive = |editor: &mut DownloadCapEditor, events, nav| {
                time += 0.3;
                let mut outcome = (false, false, false);
                let mut out = ctx.run_ui(egui::RawInput { focused: true,
                    screen_rect: Some(screen), time: Some(time), events, ..Default::default()
                }, |ui| {
                    outcome = edit_cap_frame(editor, &ctx, |keyboard|
                        osk::draw_overlay(keyboard, ui, &theme, scale, screen, time, "Confirm", nav));
                });
                textures.finish(&mut out);
                outcome
            };
            let neutral = OskInput::default();
            drive(&mut editor, vec![], neutral);
            drive(&mut editor, vec![], neutral);
            assert_eq!(drive(&mut editor, vec![egui::Event::Paste(draft.into())], neutral), (false, false, false));
            assert_eq!(editor.text, draft);
            let submit = OskInput { rt: true, ..Default::default() };
            for (bad, all, caret) in [
                ("900\n800".to_owned(), false, 3),
                ("9".repeat(CAP_INPUT_MAX_BYTES + 1), true, draft.chars().count()),
                ("\u{ff19}".repeat(11), false, 2),
            ] {
                drive(&mut editor, vec![], neutral);
                editor.keyboard.caret = caret;
                editor.keyboard.selected_all = all;
                let result = drive(&mut editor, vec![egui::Event::Paste(bad)], submit);
                assert_eq!(result, (false, false, true));
                assert_eq!((editor.text.as_str(), editor.keyboard.caret, editor.keyboard.selected_all),
                    (draft, caret, all));
                assert!(editor.invalid);
            }
            drive(&mut editor, vec![], neutral);
            let outcome = drive(&mut editor, vec![], submit);
            assert_eq!(outcome, (true, false, false));
            let mut writes = 0;
            let result = offer.confirm(&editor.text, settings.clone(), |next| {
                writes += 1;
                assert_eq!(next.limit_kbps, 712);
                next
            });
            assert_eq!(writes, 1);
            assert!(matches!(result, DownloadCapConfirmation::Readback(_)));
            drive(&mut editor, vec![], neutral);
            editor.keyboard.selected_all = true;
            let clear = OskInput { x: true, ..Default::default() };
            assert_eq!(drive(&mut editor, vec![], clear), (false, false, false));
            assert!(editor.text.is_empty(), "deliberate clearing is not a rejected paste");
            assert_eq!(offer.confirm(&editor.text, settings.clone(), |_| panic!("empty draft wrote")),
                DownloadCapConfirmation::Invalid);
        }
    }

    #[test]
    fn w53_cap_rejected_draft_retires_on_cover_and_navigation() {
        use super::super::super::Press;
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(DOWNLOADS, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp.active = true;
        let offer = cap_offer_for(&DownloadSettings {
            limit_bandwidth: true, limit_kbps: 500, ..Default::default()
        });
        let make_retired = |bp: &BigPicture| {
            let mut editor = DownloadCapEditor::new(offer, CapVisit::current(bp, &ctx), cap_row_id());
            editor.text = "729.088".into();
            editor.invalid = true;
            editor
        };
        bp.settings.download_cap_editor = Some(make_retired(&bp));
        let focus = bp.focus.current;
        let mut press = vec![(Press::A, false)];
        assert!(!capture_cap_editor(&mut bp, &ctx, &mut press, false, true));
        assert!(bp.settings.download_cap_editor.is_none());
        assert_eq!(bp.focus.current, focus, "cover must not refocus a hidden draft");
        bp.settings.download_cap_editor = Some(make_retired(&bp));
        bp.open_settings_at(GENERAL, 1.0);
        let mut press = vec![(Press::A, false)];
        capture_cap_editor(&mut bp, &ctx, &mut press, true, true);
        assert!(bp.settings.download_cap_editor.is_none());
        bp.open_settings_at(DOWNLOADS, 2.0);
        let fresh = DownloadCapEditor::new(offer, CapVisit::current(&bp, &ctx), cap_row_id());
        assert_eq!(fresh.text, offer.unit.decimal(500, offer.lang));
        assert!(!fresh.invalid);
    }


    #[test]
    fn w52_cap_back_wins_over_confirm_and_stale_input_cannot_reenter() {
        use super::super::super::{Press, osk::OskInput};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(DOWNLOADS, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp.active = true;
        let visit = CapVisit::current(&bp, &ctx);
        let offer = cap_offer_for(&DownloadSettings {
            limit_bandwidth: true, limit_kbps: 712, show_bits: false, ..Default::default()
        });
        let mut old = DownloadCapEditor::new(offer, visit, cap_row_id());
        old.text = "not a rate".into();
        old.invalid = true; // a rejected draft still belongs to this modal
        let at = cap_frame(&ctx);
        old.input = Some((at, OskInput { confirm: true, ..Default::default() }));
        assert!(old.take_input((at.0, at.1 + 1, at.2)).is_none());
        assert!(old.take_input(at).is_none(), "rejecting a stale receipt consumes it");
        bp.settings.download_cap_editor = Some(old);
        assert!(consume_active_settings_back(&mut bp));
        let mut simultaneous = vec![(Press::A, false)];
        assert!(capture_cap_editor(&mut bp, &ctx, &mut simultaneous, true, true));
        assert!(simultaneous.is_empty());
        assert!(bp.settings.download_cap_editor.is_none());
        assert_eq!(bp.focus.current, Some(cap_row_id()));
        assert_eq!(bp.page(), Page::Settings);
        let mut old = vec![(Press::B, false)];
        assert!(capture_cap_editor(&mut bp, &ctx, &mut old, true, true));
        assert!(old.is_empty(), "the same frame cannot navigate the parent");
    }

    #[test]
    fn w52_download_pref_generation_retires_replaced_and_returned_snapshots() {
        let first = DownloadScope::next(None, 17, true, 9);
        let original = DownloadSettings { limit_bandwidth: true, limit_kbps: 712,
            schedule: true, schedule_from: 23, schedule_to: 7, ..Default::default() };
        let witness = Some(DownloadPreferenceOrigin::from_settings(&original));
        let a = first.with_preference_origin(witness);
        assert!(a.accepts_policy_origin(a.with_preference_origin(witness)));
        let missing = a.with_preference_origin(None);
        let returned = missing.with_preference_origin(witness);
        assert!(!a.accepts_policy_origin(missing));
        assert!(!a.accepts_policy_origin(returned));
        let mut bits = original.clone();
        bits.show_bits = !bits.show_bits;
        let changed = a.with_preference_origin(Some(DownloadPreferenceOrigin::from_settings(&bits)));
        assert!(!a.accepts_policy_origin(changed));
        assert!(!a.accepts_policy_origin(changed.with_preference_origin(witness)));
        assert_ne!(a.policy_key("from:23:7:0"), returned.policy_key("from:23:7:0"));
        let before = bits.limit_kbps;
        assert!(!DownloadEdit::Limit { before, after: 1000, show_bits: original.show_bits }.apply(&mut bits));
        assert_eq!(bits.limit_kbps, before);
    }

    #[test]
    fn w36_download_edits_compare_live_field_and_window_without_overwriting_region() {
        let mut settings = DownloadSettings { region: "42".into(), limit_bandwidth: true,
            limit_kbps: 712, schedule: true, schedule_from: 23, schedule_to: 7,
            show_bits: false, connections: 8, ..Default::default() };
        let speed = DownloadEdit::Limit { before: 712, after: 1_000, show_bits: false };
        let window = DownloadEdit::ScheduleHours { from: 23, to: 7, next_from: 0, next_to: 7 };
        settings.region = "43".into(); // a distinct current region change is preserved
        settings.connections = 16;
        assert!(speed.apply(&mut settings));
        assert_eq!((settings.limit_kbps, settings.connections, settings.region.as_str()), (1_000, 16, "43"));
        assert!(!speed.apply(&mut settings)); // old repeat cannot replay
        assert!(DownloadEdit::ShowBits(false).apply(&mut settings));
        assert_eq!(settings.limit_kbps, 1_000); // bit display is not a cap conversion
        settings.limit_bandwidth = false;
        assert!(!DownloadEdit::Limit { before: 1_000, after: 256, show_bits: true }.apply(&mut settings));
        assert!(!DownloadEdit::LimitEnabled { enabled: true, kib: 1_000 }.apply(&mut settings));
        settings.schedule_to = 6;
        assert!(!window.apply(&mut settings)); // other boundary changed after opening
        assert_eq!((settings.schedule_from, settings.schedule_to), (23, 6));
        assert!(DownloadEdit::ScheduleHours { from: 23, to: 6, next_from: 23, next_to: 23 }.apply(&mut settings));
        assert_eq!((settings.schedule_from, settings.schedule_to), (23, 23)); // explicit closed window, not wrapped to zero
        assert!(!DownloadEdit::ScheduleHours { from: 23, to: 23, next_from: 0, next_to: 6 }.apply(&mut settings));
        settings.schedule = false;
        assert!(!DownloadEdit::ScheduleHours { from: 23, to: 23, next_from: 0, next_to: 23 }.apply(&mut settings));
        assert_eq!((settings.region.as_str(), settings.limit_kbps, settings.connections), ("43", 1_000, 16));
    }

    #[test]
    fn w52_download_window_back_restores_the_real_boundary_row() {
        let settings = DownloadSettings {
            schedule: true, schedule_from: 23, schedule_to: 6, ..Default::default()
        };
        for (key, selected) in [("dl-from", 23), ("dl-to", 6)] {
            let scope = DownloadScope::next(None, 17, true, 9)
                .with_preference_origin(Some(DownloadPreferenceOrigin::from_settings(&settings)));
            let rows = download_settings_rows(true, Some(UpdateDefaultReview { automatic: true, revision: 1 }), Some(DownloadSnapshot {
                settings: settings.clone(), regions: vec![], status: RegionProbeStatus::Empty, view: scope, catalog_request: None,
            }), Some(scope), None);
            let mut choice = rows.into_iter().find_map(|row| match row {
                Row::Choice { key: name, label, value, step, .. } if name == key => Some((label, value, step)),
                _ => None,
            });
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(DOWNLOADS, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp.active = true;
            let id = Id::unique(("bp-set-row", DOWNLOADS, key));
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |_| {
                let Some((title, value, step)) = choice.take() else { return; };
                assert_eq!(step.menu.as_ref().and_then(|menu| menu.selected), Some(selected));
                super::super::dropdowns::route_listed_setting_row(
                    &mut bp, &ctx, id, &title, &value, true, true, step,
                );
                assert!(bp.settings.listed_dropdown.is_open());
                assert!(consume_active_settings_back(&mut bp));
                assert!(!bp.settings.listed_dropdown.is_open());
                assert_eq!(bp.focus.current, Some(id));
                assert_eq!(bp.page(), Page::Settings);
                assert_eq!(bp.settings.section, DOWNLOADS);
            });
            textures.finish(&mut out);
            assert!(choice.is_none());
        }
        assert_eq!((settings.schedule_from, settings.schedule_to), (23, 6));
    }

    #[test]
    fn m46q_download_schedule_equal_window_explains_closed_admission() {
        let base = DownloadSettings {
            schedule: true, schedule_from: 23, schedule_to: 23, ..Default::default()
        };
        for (enabled, stop_hour) in [(true, 23), (false, 23), (true, 6)] {
            let settings = DownloadSettings { schedule: enabled, schedule_to: stop_hour, ..base.clone() };
            let scope = DownloadScope::next(None, 17, true, 9)
                .with_preference_origin(Some(DownloadPreferenceOrigin::from_settings(&settings)));
            let mut rows = Vec::new();
            append_extension_download_rows(&mut rows, DownloadSnapshot {
                settings: settings.clone(), regions: Vec::new(), status: RegionProbeStatus::Empty,
                view: scope, catalog_request: None,
            }, Some(scope), false);
            let (on, note) = rows.iter().find_map(|row| match row {
                Row::Toggle { key, note, on, .. } if key == "dl-schedule" => Some((*on, note)),
                _ => None,
            }).expect("the current schedule row");
            let closed = enabled && stop_hour == 23;
            assert_eq!(on, enabled);
            assert_eq!(note == t!("Equal hours block all new automatic updates."), closed);
            for (id, expected, time) in [("dl-from", 23, "23:00"), ("dl-to", stop_hour, if closed { "23:00" } else { "06:00" })] {
                let endpoint = rows.iter().find_map(|row| match row {
                    Row::Choice { key, value, step, .. } if key == id => Some((value.as_str(), step.menu.as_ref().and_then(|it| it.selected))),
                    _ => None,
                });
                assert_eq!(endpoint, enabled.then_some((time, Some(expected as usize))), "{id}");
            }
        }
    }

    #[test]
    fn w52_download_window_picks_reach_real_half_open_scheduler() {
        use crate::builtin::downloads::admits_update;
        let mut settings = DownloadSettings {
            schedule: true, schedule_from: 22, schedule_to: 6, ..Default::default()
        };
        let set_from = |current: &DownloadSettings, pick| -> Option<DownloadEdit> {
            Some(DownloadEdit::ScheduleHours {
                from: current.schedule_from,
                to: current.schedule_to,
                next_from: download_hour_pick(current.schedule_from, ChoiceChange::Pick(pick))?,
                next_to: current.schedule_to,
            })
        };
        for (pick, samples) in [
            (23, [("22:59", false), ("23:00", true), ("00:00", true), ("06:00", false)]),
            (1, [("00:59", false), ("01:00", true), ("05:59", true), ("06:00", false)]),
            (6, [("05:59", false), ("06:00", false), ("21:00", false), ("23:59", false)]),
        ] {
            let choice = set_from(&settings, pick).expect("actual new hour");
            assert!(choice.apply(&mut settings));
            assert!(!choice.apply(&mut settings), "the old origin cannot replay");
            assert_eq!((settings.schedule_from, settings.schedule_to), (pick as u8, 6));
            for (hh_mm, expected) in samples {
                assert_eq!(admits_update(Some((settings.schedule_from, settings.schedule_to)), hh_mm),
                    expected, "{hh_mm}");
            }
        }
        assert!(set_from(&settings, 24).is_none());
        assert!(set_from(&settings, 6).is_none());
        assert_eq!((settings.schedule_from, settings.schedule_to), (6, 6));
    }

    #[test]
    fn w36_download_menu_origin_retires_old_enum_and_window_pair() {
        let first = DownloadScope::next(None, 17, true, 9);
        let original = DownloadSettings { schedule: true, schedule_from: 23, schedule_to: 7,
            limit_bandwidth: true, limit_kbps: 712, ..Default::default() };
        let rows = |settings: DownloadSettings, view: DownloadScope| {
            assemble_download_rows(true, Some(UpdateDefaultReview { automatic: true, revision: 1 }), Some(DownloadSnapshot { settings, regions: vec![], status: RegionProbeStatus::Empty, view, catalog_request: None }),
                Some(view), None, false, |_, _| {})
        };
        let menu = |rows: &[Row], name: &str| rows.iter().find_map(|r| match r {
            Row::Choice { key, step, .. } if key == name => step.menu.clone(),
            _ => None,
        }).expect("real listed choice");
        let a = rows(original.clone(), first);
        let from = menu(&a, "dl-from");
        assert_eq!(from.entries.len(), 24);
        assert_eq!(from.selected, Some(23));
        assert_eq!(from.entries[0].1, "00:00");
        assert_eq!(from.entries[23].1, "23:00");
        assert_eq!(menu(&a, "dl-speed").selected, None); // custom rate is not silently preset zero
        let mut changed = original.clone(); changed.schedule_to = 6;
        assert_ne!(from, menu(&rows(changed, first), "dl-from"));
        let relogin = DownloadScope::next(Some(first), 17, true, 10);
        assert_ne!(menu(&a, "dl-speed"), menu(&rows(original.clone(), relogin), "dl-speed"));
        let mut changed_rate = original.clone(); changed_rate.limit_kbps = 713;
        assert_ne!(menu(&a, "dl-speed"), menu(&rows(changed_rate, first), "dl-speed"));
        let mut bits = original.clone(); bits.show_bits = !bits.show_bits;
        let original_menu = menu(&a, "dl-speed");
        let switched = rows(bits.clone(), first);
        let switched_menu = menu(&switched, "dl-speed");
        assert_eq!(bits.limit_kbps, original.limit_kbps);
        assert_eq!(switched_menu.selected, original_menu.selected);
        assert_eq!(switched_menu.entries.len(), original_menu.entries.len());
        for ((before_key, before_label), (after_key, after_label)) in
            original_menu.entries.iter().zip(&switched_menu.entries)
        {
            assert_ne!(before_key, after_key, "an old unit cannot pick a preset");
            assert!(before_label.ends_with(DownloadRateUnit::for_bits(original.show_bits).label()));
            assert!(after_label.ends_with(DownloadRateUnit::for_bits(bits.show_bits).label()));
        }
        assert!(switched.iter().any(|row| matches!(row, Row::Choice { key, value, .. }
            if key == "dl-speed" && value ==
                &DownloadRateUnit::for_bits(bits.show_bits).display(712, i18n::language()))));
    }

    #[test]
    fn w41_policy_choice_retires_on_exact_queue_or_job_replacement_without_changing_saved_settings() {
        let ready = DownloadPolicyPause { status_bit: Some(false), gameplay: false, storage: false };
        let pending = DownloadPolicyOrigin {
            worker: Some((41, 12)), worker_pause: Some(ready),
            queue_revision: Some(8), catalog_ready: true,
        };
        let a = DownloadScope::next(None, 17, true, 9).with_queue_origin(Some(pending));
        assert!(a.accepts_policy_origin(a.with_queue_origin(Some(pending))));
        let replacement = a.with_queue_origin(Some(DownloadPolicyOrigin {
            worker: Some((41, 13)), ..pending
        }));
        let next_app = replacement.with_queue_origin(Some(DownloadPolicyOrigin {
            worker: Some((42, 14)), queue_revision: Some(9), ..pending
        }));
        let same_rows_reissued = next_app.with_queue_origin(Some(DownloadPolicyOrigin {
            worker: Some((42, 14)), queue_revision: Some(10), ..pending
        }));
        let catalog_pending = a.with_queue_origin(Some(DownloadPolicyOrigin {
            catalog_ready: false, ..pending
        }));
        let returned = replacement.with_queue_origin(Some(pending));
        let paused = a.with_queue_origin(Some(DownloadPolicyOrigin {
            worker_pause: Some(DownloadPolicyPause { status_bit: Some(true), ..ready }), ..pending
        }));
        let held_pause = a.with_queue_origin(Some(DownloadPolicyOrigin {
            worker_pause: Some(DownloadPolicyPause { gameplay: true, ..ready }), ..pending
        }));
        let resumed = paused.with_queue_origin(Some(pending));
        let old = DownloadSettings {
            limit_bandwidth: true, limit_kbps: 500, schedule: true,
            schedule_from: 23, schedule_to: 7, ..Default::default()
        };
        let choices = |scope| {
            let mut rows = Vec::new();
            append_extension_download_rows(&mut rows, DownloadSnapshot {
                settings: old.clone(), regions: vec![], status: RegionProbeStatus::Empty, view: scope, catalog_request: None,
            }, Some(scope), false);
            ["dl-speed", "dl-from", "dl-to"].map(|name| rows.iter().find_map(|row| match row {
                Row::Choice { key, step, .. } if key == name => step.menu.clone(),
                _ => None,
            }).expect("actual menu"))
        };
        let focus_keys = |scope| {
            let mut rows = Vec::new();
            append_extension_download_rows(&mut rows, DownloadSnapshot {
                settings: old.clone(), regions: vec![], status: RegionProbeStatus::Empty, view: scope, catalog_request: None,
            }, Some(scope), false);
            rows.into_iter().filter_map(|row| match row {
                Row::Choice { key, .. } if key == "dl-speed" || key == "dl-from" || key == "dl-to" => Some(key),
                _ => None,
            }).collect::<Vec<_>>()
        };
        for stale in [replacement, next_app, same_rows_reissued, catalog_pending, returned, paused, held_pause, resumed] {
            assert!(!a.accepts_policy_origin(stale));
            assert_ne!(choices(a), choices(stale));
            assert_eq!(focus_keys(a), focus_keys(stale));
            assert_eq!(a.key("region"), stale.key("region"));
        }
        assert_eq!((old.limit_kbps, old.schedule_from, old.schedule_to), (500, 23, 7));
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w43_non_native_download_policy_has_no_native_queue_origin() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 17;
        state.launch_epoch = 9;
        state.download_queue = vec![41, 42];
        assert_eq!(DownloadPolicyOrigin::read(&state), None);
    }

    #[test]
    fn ui_w07_downloads_policy_uses_two_choices_and_keeps_exception_navigation() {
        let scope = DownloadScope::next(None, 17, true, 1);
        for auto in [false, true] {
            let rows = assemble_download_rows(auto, Some(UpdateDefaultReview { automatic: auto, revision: 1 }), None, Some(scope), None, false, |_, show_advanced| assert!(!show_advanced));
            assert!(matches!(&rows[0], Row::Choice { key, step, .. } if key == "dl-auto-updates"
                && step.menu.as_ref().is_some_and(|menu| menu.entries.len() == 2 && menu.selected == Some(usize::from(auto)))));
            assert!(matches!(&rows[1], Row::Button { key, .. } if key == "dl-update-exceptions"));
            assert!(matches!(&rows[2], Row::Toggle { key, on, enabled: true, .. } if key == "dl-auto-gate" && *on == auto));
        }
    }

    #[test]
    fn w52_download_default_and_gate_are_independent_reviewed_controls() {
        let scope = DownloadScope::next(None, 17, true, 1);
        for gate in [false, true] {
            for automatic in [false, true] {
                let review = UpdateDefaultReview { automatic, revision: 12 };
                let rows = assemble_download_rows(gate, Some(review), None, Some(scope), None, false, |_, _| {});
                let Row::Choice { key, step, .. } = &rows[0] else { panic!("real default choice"); };
                assert_eq!(key, "dl-auto-updates");
                let menu = step.menu.as_ref().unwrap();
                assert_eq!(menu.selected, Some(usize::from(automatic)));
                assert!(matches!(&rows[2], Row::Toggle { key, on, .. } if key == "dl-auto-gate" && *on == gate));
                assert_eq!(new_pick(ChoiceChange::Pick(usize::from(automatic)), 2, menu.selected), None);
                assert_eq!(new_pick(ChoiceChange::Step(1), 2, menu.selected), None);
                let replaced = update_policy_row(Some(UpdateDefaultReview { revision: 13, ..review }), gate, scope);
                let Row::Choice { step, .. } = replaced else { panic!("real changed choice"); };
                assert_ne!(step.menu.as_ref().unwrap().entries, menu.entries);
            }
        }
        let unavailable = update_policy_row(None, true, scope);
        assert!(matches!(unavailable, Row::Choice { value, step, .. } if value == t!("Unavailable")
            && step.menu.as_ref().is_some_and(|m| m.entries.is_empty() && m.selected.is_none())));
    }

    #[test]
    fn ui_w07_downloads_region_keeps_provider_identity_and_skips_reselect_or_directional_selection() {
        let catalog = native_region_catalog(vec![
            ("41".into(), "Same name".into()), ("42".into(), "Same name".into()),
            ("41".into(), "Duplicate".into()), ("auto".into(), "Duplicate automatic".into()),
            ("".into(), "Missing ID".into()),
        ]);
        assert_eq!(catalog.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["auto", "41", "42"]);
        assert_eq!(new_pick(ChoiceChange::Pick(2), catalog.len(), Some(1)), Some(2));
        for action in [ChoiceChange::Pick(1), ChoiceChange::Pick(3), ChoiceChange::Step(1)] {
            assert_eq!(new_pick(action, catalog.len(), Some(1)), None);
        }
        let scope = DownloadScope::next(None, 17, true, 1);
        let row = native_region_row("old".into(), catalog, scope, RegionProbeStatus::Measured, None);
        assert!(matches!(row, Row::Choice { step, .. } if step.menu.as_ref().is_some_and(|menu|
            menu.selected.is_none() && menu.entries.len() == 3)));
    }

    #[test]
    fn w52_region_catalog_native_row_remains_selectable_and_keyed_across_final_reorder() {
        let scope = DownloadScope::next(None, 17, true, 1);
        let early = native_region_row("41".into(), vec![("41".into(), "Same name".into())],
            scope, RegionProbeStatus::CatalogChecking, Some(91));
        let final_row = native_region_row("41".into(), vec![
            ("42".into(), "Same name".into()), ("41".into(), "Same name".into())],
            scope, RegionProbeStatus::Measured, Some(91));
        let Row::Choice { step: early, .. } = early else { panic!("native region row"); };
        let Row::Choice { step: final_step, .. } = final_row else { panic!("native region row"); };
        let early = early.menu.unwrap();
        let final_menu = final_step.menu.unwrap();
        assert_eq!(early.selected, Some(1));
        assert_eq!(final_menu.selected, Some(2));
        assert_eq!(early.entries[1].0, final_menu.entries[2].0, "same stable cell identity across reorder");
        assert_ne!(early.entries[1].0, final_menu.entries[1].0, "same caption cannot retarget");
        let next = native_region_row("41".into(), vec![("41".into(), "Same name".into())],
            scope, RegionProbeStatus::CatalogChecking, Some(92));
        let Row::Choice { step, .. } = next else { panic!("native region row"); };
        assert_ne!(step.menu.unwrap().entries[1].0, early.entries[1].0, "new identical catalog has new request key");
        let empty = native_region_row("auto".into(), vec![("auto".into(), "Automatic".into())],
            scope, RegionProbeStatus::CatalogChecking, Some(91));
        assert!(matches!(empty, Row::Choice { step, .. } if step.menu.as_ref().is_some_and(|menu| menu.entries.is_empty())));
    }

    #[test]
    fn w53_native_region_locale_retires_old_picker_input_and_keeps_exact_cells() {
        use crate::bigpicture::Press;
        use crate::builtin::downloads::native_download_region_entry;
        use i18n::Lang::{English, SimplifiedChinese};
        let rows = [41, 42].map(|id| model::DownloadRegion {
            cell_id: id, code: "hgh".into(), name: "Hangzhou (HGH)".into(), ..Default::default()
        });
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(720.0, 480.0));
        let source = Id::unique(("bp-set-row", DOWNLOADS, "dl-region"));
        let scope = DownloadScope::next(None, 17, true, 1);
        let mut bp = BigPicture::default();
        bp.open_settings_at(DOWNLOADS, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let mut time = 1.0;
        let mut drive = |bp: &mut BigPicture, lang, open, scale,
            mut presses: Vec<(Press, bool)>, events: Vec<egui::Event>| {
            crate::builtin::with_language(lang, || {
                time += 0.2;
                let mut picked = None;
                let mut presentation = None;
                let mut returned = None;
                let mut out = ctx.run_ui(egui::RawInput { focused: true,
                    screen_rect: Some(screen), time: Some(time), events, ..Default::default()
                }, |ui| {
                    let frame = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                    let entries = rows.iter().filter_map(|r| native_download_region_entry(r, lang)).collect();
                    if let Row::Choice { label, value, step, .. } = native_region_row(
                        "41".into(), entries, scope, RegionProbeStatus::Measured, Some(91))
                    {
                        presentation = step.menu.as_ref().map(|m| (value.clone(), m.entries.clone(), m.selected));
                        route_listed_setting_row(bp, &ctx, source, &label, &value, true, open, step);
                    }
                    if let Some((section, row, result)) =
                        bp.settings.listed_dropdown.draw(ui, screen, scale, &frame, None)
                    {
                        returned = Some((section, row));
                        restore_listed_choice(bp, section, row);
                        // Observe the real selected key only. Never run the writer.
                        picked = result.and_then(|(step, index)| step.menu
                            .and_then(|menu| menu.entries.get(index).cloned()));
                    }
                });
                textures.finish(&mut out);
                if let Some(pair) = returned { assert_eq!(pair, (DOWNLOADS, source)); }
                (picked, presentation.expect("real region selector"))
            })
        };
        let (pick, en) = drive(&mut bp, English, true, 1.0, vec![], vec![]);
        assert_eq!(pick, None);
        assert_eq!(en.0, "[41] Hangzhou (HGH)");
        assert_eq!(en.2, Some(1));
        assert_eq!(en.0, en.1[1].1);
        assert_eq!(drive(&mut bp, English, false, 1.0, vec![], vec![]).0, None);
        assert!(bp.settings.listed_dropdown.is_open());
        let (pick, zh) = drive(&mut bp, SimplifiedChinese, false, 1.5,
            vec![(Press::A, false)], vec![]);
        assert_eq!(pick, None, "old controller input cannot use translated rows");
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(source));
        assert_eq!(zh.0, "[41] 中国 - 杭州");
        assert_eq!(zh.0, zh.1[1].1);
        assert_eq!(zh.2, Some(1));
        assert_eq!(zh.1[2].1, "[42] 中国 - 杭州");
        assert_eq!(en.1.iter().map(|e| &e.0).collect::<Vec<_>>(),
            zh.1.iter().map(|e| &e.0).collect::<Vec<_>>());

        // A fresh review can select the second exact cell, not the translated label.
        assert_eq!(drive(&mut bp, SimplifiedChinese, true, 1.5, vec![], vec![]).0, None);
        assert_eq!(drive(&mut bp, SimplifiedChinese, false, 1.5, vec![], vec![]).0, None);
        assert_eq!(drive(&mut bp, SimplifiedChinese, false, 1.5, vec![(Press::Move(Dir::Down), false)], vec![]).0, None);
        let (pick, _) = drive(&mut bp, SimplifiedChinese, false, 1.5, vec![(Press::A, false)], vec![]);
        assert_eq!(pick, Some((scope.key("region-request:91:42"), "[42] 中国 - 杭州".into())));

        // A contact that began on the earlier English list cannot commit on
        // its release after a different locale changes the presented snapshot.
        assert_eq!(drive(&mut bp, English, true, 1.0, vec![], vec![]).0, None);
        assert_eq!(drive(&mut bp, English, false, 1.0, vec![], vec![]).0, None);
        let pos = screen.center();
        let button = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE
        };
        assert_eq!(drive(&mut bp, English, false, 1.0, vec![],
            vec![egui::Event::PointerMoved(pos), button(true)]).0, None);
        assert!(bp.settings.listed_dropdown.is_open());
        let (pick, zh) = drive(&mut bp, SimplifiedChinese, false, 1.5, vec![], vec![button(false)]);
        assert_eq!(pick, None);
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(source));
        assert_eq!(zh.0, "[41] 中国 - 杭州", "no backend write occurred");
        assert_eq!(drive(&mut bp, SimplifiedChinese, true, 1.5, vec![], vec![]).0, None);
        assert_eq!(drive(&mut bp, SimplifiedChinese, false, 1.5, vec![], vec![]).0, None);
        let (pick, zh) = drive(&mut bp, SimplifiedChinese, false, 1.5,
            vec![(Press::B, false), (Press::A, false)], vec![]);
        assert_eq!(pick, None);
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(source));
        assert_eq!(zh.2, Some(1));
    }


    #[test]
    fn m27y_region_same_caption_stays_distinguishable_through_reload_and_last_pick() {
        use crate::bigpicture::Press;

        let make_rows = |order: &[&str]| {
            let caption = "Synthetic long same-name download region";
            order.iter().map(|id| (id.to_string(), caption.to_owned())).collect()
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(720.0, 480.0));
        let source = Id::unique(("bp-set-row", DOWNLOADS, "dl-region"));
        let scope = DownloadScope::next(Some(DownloadScope::next(None, 8, true, 1)), 17, true, 1);
        let final_id = "42";
        let mut bp = BigPicture::default();
        bp.open_settings_at(DOWNLOADS, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let mut time = 1.0;
        let mut drive = |bp: &mut BigPicture, open: bool, order: &[&str], request: u64,
            scale: f32, mut presses: Vec<(Press, bool)>| {
            time += 0.2;
            let mut picked = None;
            let mut output = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(time), ..Default::default()
            }, |ui| {
                let frame = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                let Row::Choice { label, value, step, .. } = native_region_row(
                    "41".into(), make_rows(order), scope, RegionProbeStatus::CatalogAvailable, Some(request)
                ) else { panic!("expected the real native download region choice"); };
                route_listed_setting_row(bp, &ctx, source, &label, &value, true, open, step);
                if let Some((section, row, result)) =
                    bp.settings.listed_dropdown.draw(ui, screen, scale, &frame, None)
                {
                    assert_eq!((section, row), (DOWNLOADS, source));
                    restore_listed_choice(bp, section, row);
                    picked = result.map(|(step, index)| {
                        // Observe the presented ID; do not call a backend writer.
                        let menu = step.menu.expect("reviewed region menu");
                        let (id, caption) = &menu.entries[index];
                        (id.clone(), caption.clone())
                    });
                }
            });
            textures.finish(&mut output);
            picked
        };
        let rows = ["41", final_id];
        assert_eq!(drive(&mut bp, true, &rows, 91, 1.0, vec![]), None);
        assert_eq!(drive(&mut bp, false, &rows, 91, 1.5, vec![]), None);
        assert!(bp.settings.listed_dropdown.is_open());
        assert_eq!(drive(&mut bp, false, &rows, 91, 1.5, vec![(Press::Move(Dir::Down), false)]), None);
        let sorted = [final_id, "41"];
        let picked = drive(&mut bp, false, &sorted, 91, 1.5, vec![(Press::A, false)])
            .expect("last presented entry remains selectable after same-request reorder");
        assert_eq!(picked.0, scope.key("region-request:91:42"));
        assert!(picked.1.starts_with("[42] "), "the leading ID survives a clipped long caption");
        assert_eq!(bp.focus.current, Some(source));

        assert_eq!(drive(&mut bp, true, &rows, 91, 1.5, vec![]), None);
        assert_eq!(drive(&mut bp, false, &rows, 91, 1.5, vec![]), None);
        assert_eq!(drive(&mut bp, false, &rows, 91, 1.5, vec![(Press::B, false), (Press::A, false)]), None);
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(source));

        assert_eq!(drive(&mut bp, true, &rows, 91, 1.0, vec![]), None);
        assert_eq!(drive(&mut bp, false, &rows, 91, 1.0, vec![]), None);
        assert_eq!(drive(&mut bp, false, &rows, 92, 1.0, vec![(Press::A, false)]), None);
        assert!(!bp.settings.listed_dropdown.is_open(), "a fresh request retires the earlier choice");

        // A catalog that makes a previously unique caption ambiguous must
        // not convert a confirm reviewed before that late update.
        let early = ["41"];
        assert_eq!(drive(&mut bp, true, &early, 93, 1.0, vec![]), None);
        assert_eq!(drive(&mut bp, false, &early, 93, 1.0, vec![]), None);
        assert_eq!(drive(&mut bp, false, &rows, 93, 1.0, vec![(Press::A, false)]), None);
        assert!(bp.settings.listed_dropdown.is_open(),"verified homonym revision preserves the actual picker");
        // The new homonym caption on the still-selected cell is visible,
        // but the old press did not act. Back still returns without writing.
        let (origin,opened)=bp.settings.listed_dropdown.opened.as_ref().unwrap();
        let selected=origin.options.selected.unwrap();
        assert_eq!(origin.options.entries[selected].0,scope.key("region-request:93:41"));
        assert_eq!(bp.settings.listed_dropdown.focus.current,
            Some(source.with(("listed-options",DOWNLOADS,*opened)).with(selected)));
        assert_eq!(drive(&mut bp,false,&rows,93,1.0,vec![(Press::B,false),(Press::A,false)]),None);
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current,Some(source));
        let final_catalog = native_region_catalog(make_rows(&sorted));
        assert_eq!(final_catalog[1].0, "42");
        assert!(final_catalog[1].1.starts_with("[42] "));
        assert_eq!(final_catalog[2].0, "41");
        assert!(final_catalog[2].1.starts_with("[41] "));
    }

    #[test]
    fn m35g_region_badge_witness_is_actual_builder_output_not_literal_caption() {
        let scope=DownloadScope::next(None,17,true,1);
        let build=|a:&str,b:&str,request:u64|{
            let row=native_region_row("41".into(),vec![("42".into(),b.into()),("41".into(),a.into())],
                scope,RegionProbeStatus::Measured,Some(request));
            let Row::Choice{step,..}=row else{panic!("synthetic native region choice")};
            step.menu.unwrap()
        };
        let actual=build("Same","Same",91);
        let badge=take_native_region_badges(&actual).unwrap();
        assert_eq!(badge.get(&scope.key("region-request:91:41")).map(String::as_str),Some("Same"));
        assert_eq!(badge.get(&scope.key("region-request:91:42")).map(String::as_str),Some("Same"));
        assert!(take_native_region_badges(&actual).is_none(),"witness is one-shot");
        let literal=build("[41] Same","[42] Same",91);
        assert_eq!(actual,literal,"identical displayed strings can have different provenance");
        assert!(take_native_region_badges(&literal).is_none(),"real raw labels are not generated badges");
        let new=build("Same","Same",92);
        assert!(take_native_region_badges(&actual).is_none(),"different request cannot use current witness");
        assert!(take_native_region_badges(&new).is_none(),"mismatched consumer retires witness");
        let regenerated=build("Same","Same",92);
        assert!(take_native_region_badges(&regenerated).is_some());
    }

    #[test]
    fn m35g_native_region_late_homonym_keeps_exact_focus_and_retires_old_input() {
        use crate::bigpicture::Press;
        use crate::builtin::downloads::native_download_region_entry;
        use i18n::Lang::{English,SimplifiedChinese};
        let data=[41,42].map(|id|model::DownloadRegion{
            cell_id:id,code:"hgh".into(),name:"Hangzhou (HGH)".into(),..Default::default()
        });
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(720.0,480.0));
        let source=Id::unique(("bp-set-row",DOWNLOADS,"dl-region"));
        let scope=DownloadScope::next(None,17,true,1);
        let exact=scope.key("region-request:91:41");
        for lang in [English,SimplifiedChinese] {
            for scale in [1.0,1.5] {
                crate::builtin::with_language(lang,||{
                    let ctx=egui::Context::default();
                    let mut textures=crate::test_textures::FrameTextures::default();
                    ctx.options_mut(|opts|opts.max_passes=1.try_into().unwrap());
                    ui::install_fonts(&ctx);
                    let mut bp=BigPicture::default();
                    bp.open_settings_at(DOWNLOADS,0.0);
                    apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
                    bp.sync_skin_with_ctx(&ctx);
                    let focus_key=|bp:&BigPicture|->Option<String>{
                        let (origin,opened)=bp.settings.listed_dropdown.opened.as_ref()?;
                        let sheet=source.with(("listed-options",DOWNLOADS,*opened));
                        origin.options.entries.iter().enumerate().find_map(|(i,(key,_))|
                            (bp.settings.listed_dropdown.focus.current==Some(sheet.with(i))).then(||key.clone()))
                    };
                    let mut time=1.0;
                    let mut drive=|bp:&mut BigPicture,open:bool,final_read:bool,request:u64,
                        mut presses:Vec<(Press,bool)>,events:Vec<egui::Event>|{
                        time+=0.2;
                        let mut picked=None;
                        let mut returned=None;
                        let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                            time:Some(time),events,..Default::default()},|ui|{
                            let frame=capture_settings_dropdown(bp,&ctx,&mut presses,true,true);
                            let order=if final_read{vec![&data[1],&data[0]]}else{vec![&data[0]]};
                            let entries=order.into_iter().filter_map(|r|native_download_region_entry(r,lang)).collect();
                            let status=if final_read{RegionProbeStatus::Measured}else{RegionProbeStatus::CatalogAvailable};
                            if let Row::Choice{label,value,step,..}=native_region_row("auto".into(),entries,scope,status,Some(request)){
                                route_listed_setting_row(bp,&ctx,source,&label,&value,true,open,step);
                            }
                            if let Some((section,row,result))=bp.settings.listed_dropdown.draw(ui,screen,scale,&frame,None){
                                returned=Some((section,row));
                                restore_listed_choice(bp,section,row);
                                // Observe the exact real choice only, never invoke its writer.
                                picked=result.and_then(|(step,index)|step.menu.and_then(|menu|menu.entries.get(index).cloned()));
                            }
                        });
                        textures.finish(&mut out);
                        if let Some(pair)=returned{assert_eq!(pair,(DOWNLOADS,source));}
                        picked
                    };
                    assert_eq!(drive(&mut bp,true,false,91,vec![],vec![]),None);
                    assert_eq!(drive(&mut bp,false,false,91,vec![],vec![]),None);
                    assert_eq!(drive(&mut bp,false,false,91,vec![(Press::Move(Dir::Down),false)],vec![]),None);
                    assert_eq!(focus_key(&bp).as_deref(),Some(exact.as_str()));
                    // Same request final comes with an old A and reversed
                    // physical order. No pick; new true captions and focus.
                    assert_eq!(drive(&mut bp,false,true,91,vec![(Press::A,false)],vec![]),None);
                    assert!(bp.settings.listed_dropdown.is_open());
                    assert_eq!(focus_key(&bp).as_deref(),Some(exact.as_str()));
                    let origin=&bp.settings.listed_dropdown.opened.as_ref().unwrap().0;
                    assert_eq!(origin.options.entries[2].0,exact);
                    assert!(origin.options.entries[2].1.starts_with("[41] "));
                    assert!(origin.options.entries[1].1.starts_with("[42] "));
                    assert_eq!(drive(&mut bp,false,true,91,vec![],vec![]),None);
                    let picked=drive(&mut bp,false,true,91,vec![(Press::A,false)],vec![]).expect("new explicit A after paint");
                    assert_eq!(picked.0,exact);
                    assert!(picked.1.starts_with("[41] "));
                    assert_eq!(bp.focus.current,Some(source));

                    // An older held contact is retired through release when
                    // the same-request verified catalogue changes. A later
                    // B plus A returns without producing any writer.
                    assert_eq!(drive(&mut bp,true,false,91,vec![],vec![]),None);
                    assert_eq!(drive(&mut bp,false,false,91,vec![],vec![]),None);
                    assert_eq!(drive(&mut bp,false,false,91,vec![(Press::Move(Dir::Down),false)],vec![]),None);
                    let pos=screen.center();
                    let button=|pressed|egui::Event::PointerButton{pos,pressed,
                        button:egui::PointerButton::Primary,modifiers:egui::Modifiers::NONE};
                    assert_eq!(drive(&mut bp,false,false,91,vec![],vec![egui::Event::PointerMoved(pos),button(true)]),None);
                    assert!(bp.settings.listed_dropdown.is_open());
                    let before=focus_key(&bp).expect("actual cell focus before final");
                    assert_eq!(drive(&mut bp,false,true,91,vec![(Press::A,false)],vec![button(false)]),None);
                    assert!(bp.settings.listed_dropdown.is_open());
                    assert_eq!(focus_key(&bp),Some(before));
                    assert_eq!(drive(&mut bp,false,true,91,vec![],vec![]),None);
                    assert_eq!(drive(&mut bp,false,true,91,vec![(Press::B,false),(Press::A,false)],vec![]),None);
                    assert!(!bp.settings.listed_dropdown.is_open());
                    assert_eq!(bp.focus.current,Some(source));
                });
            }
        }
    }

    #[test]
    fn m36t_region_first_scope_and_rollover_keep_the_request_key_live() {
        let first = DownloadScope::next(None, 17, true, 1);
        assert_ne!(first.epoch, 0);
        let key = "region-request:91:41";
        assert_eq!(DownloadScope::next(Some(first), 17, true, 1).key(key), first.key(key));
        let next_login = DownloadScope::next(Some(first), 17, true, 2);
        assert_ne!(next_login.key(key), first.key(key));
        let last = DownloadScope { epoch: u64::MAX, ..next_login };
        let next = DownloadScope::next(Some(last), 18, true, 3);
        assert_ne!(next.epoch, 0);
        assert_ne!(next.key(key), last.key(key));
        assert!(!DownloadScope::next(Some(next), 0, true, 0).region_ready());
        assert!(!DownloadScope::next(Some(next), 18, false, 3).region_ready());
    }

    #[test]
    fn ui_w07_downloads_scope_changes_invalidate_options_and_foldout() {
        let mut first = DownloadScope::next(None, 17, true, 1);
        first.expanded = true;
        assert!(DownloadScope::next(Some(first), 17, true, 1).expanded);
        let replaced = DownloadScope::next(Some(first), 17, true, 2);
        assert!(!replaced.expanded && replaced.epoch != first.epoch);
        let other = DownloadScope::next(Some(first), 18, true, 3);
        assert!(!other.expanded);
        assert_ne!(first.key("41"), other.key("41"));
        let offline = DownloadScope::next(Some(other), 18, false, 0);
        assert_ne!(other.key("41"), offline.key("41"));
    }

    #[test]
    fn missing_downloads_keeps_independent_actions_and_inert_control_shapes() {
        for auto in [false, true] {
            let saved = DownloadSettings { region: "41".into(), while_playing: true, ..Default::default() };
            let rows = assemble_download_rows(auto, None, None, None, Some(&saved), false, |out, _| {
                out.push(toggle("independent-platform-pref", "fixture", "", true, act(|_, _, _| {})));
            });
            assert!(matches!(&rows[0], Row::Toggle { key, enabled: true, on, .. } if key == "dl-auto-updates" && *on == auto));
            assert!(matches!(&rows[1], Row::Toggle { key, enabled: false, on: true, .. } if key == "dl-while-playing"));
            assert!(matches!(&rows[2], Row::Choice { key, value, step, .. } if key == "dl-region"
                && value == t!("Not verified") && value != saved.region.as_str()
                && step.menu.as_ref().is_some_and(|menu| menu.entries.is_empty())));
            assert!(matches!(rows.last(), Some(Row::Toggle { key, enabled: true, .. }) if key == "independent-platform-pref"));

            let first = assemble_download_rows(auto, None, None, None, None, false, |_, _| {});
            assert!(matches!(&first[2], Row::Choice { value, step, .. } if value == t!("Unavailable")
                && step.menu.as_ref().is_some_and(|menu| menu.entries.is_empty())));
        }
    }

    #[test]
    fn missing_region_catalog_keeps_real_auto_only_recovery_and_offline_observation() {
        let current = DownloadScope::next(None, 17, true, 1);
        for saved in ["41", "host:cdn.example", "auto"] {
            let settings = DownloadSettings { region: saved.into(), ..Default::default() };
            let snapshot = DownloadSnapshot { settings, regions: vec![], status: RegionProbeStatus::Empty, view: current, catalog_request: None };
            let rows = assemble_download_rows(true, None, Some(snapshot), None, None, false, |_, _| {});
            assert!(rows.iter().any(|r| matches!(r, Row::Choice { key, value, step, .. }
                if key == "dl-region" && step.menu.as_ref().is_some_and(|menu| {
                    if saved == "auto" {
                        value == t!("Automatic (recommended)") && menu.entries.is_empty()
                    } else {
                        value == t!("Not verified") && value != saved
                            && menu.entries.len() == 1 && menu.selected.is_none()
                            && menu.entries[0].0 == current.key("auto")
                    }
                }))));
            assert!(rows.iter().any(|r| matches!(r, Row::Toggle { key, enabled: true, .. } if key == "dl-limit-bw")));
        }
        let offline = DownloadScope::next(Some(current), 17, false, 1);
        let row = native_region_row("41".into(), vec![("41".into(), "Known".into())], offline, RegionProbeStatus::Offline, None);
        assert!(matches!(row, Row::Choice { value, note, step, .. } if value == "Known" && note == t!("Offline")
            && step.menu.as_ref().is_some_and(|menu| menu.entries.is_empty())));
    }
}

use crate::bigpicture::manage::{drive_option, disambiguate_drive_labels};

#[test]
fn volume_caption_does_not_replace_the_persisted_library_key() {
    let path = std::path::Path::new("/run/media/armada/EG8Y7/SteamLibrary");
    let locale = hardware_info::DisplayLocale::current();
    let (key, sd) = drive_option(path, None, hardware_info::StorageKind::MicroSd, locale);
    assert_eq!(key, path.display().to_string());
    assert!(sd.starts_with("EG8Y7 · ") && !sd.contains("SteamLibrary"));
    let (_, internal) = drive_option(path, None, hardware_info::StorageKind::InternalStorage, locale);
    assert_eq!(internal, hardware_info::StorageKind::InternalStorage.label(locale));
}


use std::sync::{Arc, Mutex, mpsc};
use std::sync::atomic::{AtomicBool, Ordering};

const STORAGE_SCAN: &str = "bp-storage-scan";
const STORAGE_MOUNTS: &str = "bp-storage-mounts";
const STORAGE_VIEW: &str = "bp-storage-volume-view";
const MOUNT_CHECK_INTERVAL: Duration = Duration::from_millis(750);
const SCAN_TIMEOUT: Duration = Duration::from_secs(45);
// Renew before authority expires, but never admit a retained presentation.
const STORAGE_REFRESH_AGE: Duration = Duration::from_secs(12);
const PICTURE_SCAN: &str = "bp-storage-picture-scan";
static VOLUME_SCAN_ACTIVE: AtomicBool = AtomicBool::new(false);
// A retired or slow deep scan must not hold the first-screen metadata lane.
static FIRST_VOLUME_SCAN_ACTIVE: AtomicBool = AtomicBool::new(false);
static PICTURE_SCAN_ACTIVE: AtomicBool = AtomicBool::new(false);

struct ScanLease(&'static AtomicBool);
impl ScanLease {
    fn acquire(active: &'static AtomicBool) -> Option<Self> {
        active.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok()?;
        Some(Self(active))
    }
}
impl Drop for ScanLease {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}

#[derive(Clone, Eq, PartialEq)]
struct ScanScope {
    visit: u64,
    owner: u64,
    login: u64,
    session_owner: Option<u64>,
    demo: bool,
    inventory_rev: u64,
    libraries: Vec<(PathBuf, local::ContentSummary)>,
    mounts: Option<Arc<str>>,
}

type VolumeIdentities = std::collections::BTreeMap<PathBuf, storage_details::MountInstance>;
use local::storage_breakdown::{VolumeAccountSnapshot, VolumeStorageUsage};

#[cfg(target_os = "linux")]
use crate::bigpicture::screens::media::StorageMediaContent;
// Native probes exist only on Linux; keep the offline synthetic host able to
// exercise the exact same versioned path-set comparison on other platforms.
#[cfg(not(target_os = "linux"))]
type StorageMediaContent = [Vec<(PathBuf, (u64, u64, u64, i64, i64, (i64, i64)))>; 2];

type MediaContentByRoot = std::collections::BTreeMap<PathBuf, Arc<StorageMediaContent>>;

struct MediaAgreement {
    claimed: Arc<StorageMediaContent>,
    // Compare complete key sets once per immutable browse readout, never once
    // per paint. A weak handle keeps neither the retired browse snapshot nor
    // file handles alive and cannot bless a recycled address.
    last: Mutex<Option<(std::sync::Weak<StorageMediaContent>, bool)>>,
}

impl MediaAgreement {
    fn new(claimed: Arc<StorageMediaContent>) -> Self {
        Self { claimed, last: Mutex::new(None) }
    }

    fn agrees(&self, live: Option<&Arc<StorageMediaContent>>) -> bool {
        let Some(live) = live else { return false; };
        let mut last = self.last.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((previous, same)) = last.as_ref()
            && previous.ptr_eq(&Arc::downgrade(live)) { return *same; }
        let same = *self.claimed == **live;
        *last = Some((Arc::downgrade(live), same));
        same
    }
}

#[derive(Clone)]
struct AccountedVolume {
    mount: storage_details::MountInstance,
    usage: VolumeStorageUsage,
    // Display evidence for every exact member of this accounted volume;
    // distinct from the legacy free-space/action gate on one root.
    app_usage_complete: bool,
    // Owner/login tuple that authorized verified media reclassification in
    // `usage`. Any owner mismatch downgrades media_state to Unverified.
    media_owner: Option<(u64, u64)>,
    media_agreement: Option<Arc<MediaAgreement>>,
    // Strictly verified read-only tool/runtime rows for THIS exact root only.
    // Never enters `cached_copies` or `CopyProjection`.
    runtimes: Arc<[local::StorageRuntimeEntry]>,
}
type VolumeReadouts = Arc<std::collections::BTreeMap<PathBuf, AccountedVolume>>;

// The backend proves which roots share a sample. Bind each of those exact
// paths to its own unchanged root identity, never to a size or row index.
#[cfg(test)]
fn bind_volume_readouts(
    volumes: Vec<VolumeAccountSnapshot>, before: &VolumeIdentities, after: &VolumeIdentities,
) -> VolumeReadouts {
    bind_volume_readouts_with_context(volumes, before, after, None, &std::collections::BTreeMap::new())
}

#[cfg(test)]
fn bind_volume_readouts_with_context(
    volumes: Vec<VolumeAccountSnapshot>,
    before: &VolumeIdentities,
    after: &VolumeIdentities,
    media_owner: Option<(u64, u64)>,
    runtimes_by_root: &std::collections::BTreeMap<PathBuf, Vec<local::StorageRuntimeEntry>>,
) -> VolumeReadouts {
    bind_volume_readouts_with_media(volumes, before, after, media_owner, runtimes_by_root, &MediaContentByRoot::new())
}

fn bind_volume_readouts_with_media(
    volumes: Vec<VolumeAccountSnapshot>,
    before: &VolumeIdentities,
    after: &VolumeIdentities,
    media_owner: Option<(u64, u64)>,
    runtimes_by_root: &std::collections::BTreeMap<PathBuf, Vec<local::StorageRuntimeEntry>>,
    media_content: &MediaContentByRoot,
) -> VolumeReadouts {
    let mut claims = std::collections::BTreeMap::new();
    for volume in &volumes {
        for root in &volume.roots { *claims.entry(root).or_insert(0usize) += 1; }
    }
    let mut readouts = std::collections::BTreeMap::new();
    for volume in &volumes {
        let Some(mount) = volume.roots.first().and_then(|root| after.get(root)) else { continue; };
        if !volume.roots.iter().all(|root| claims.get(root) == Some(&1)
            && after.get(root).is_some_and(|current|
                current.mount == mount.mount && before.get(root) == Some(current)))
        {
            continue;
        }
        let complete = volume.app_usage_complete && volume.usage.categories.is_some();
        let bound_owner = volume.usage.categories
            .is_some_and(|c| c.media_state == local::storage_breakdown::VolumeMediaState::Verified)
            .then_some(media_owner)
            .flatten();
        // Only evidence from the single request in this backend-proven group.
        // Equal totals, a nearby library or another mount are never a substitute.
        let mut witnesses = volume.roots.iter().filter_map(|root| media_content.get(root));
        let media_agreement = witnesses.next().filter(|_| bound_owner.is_some() && witnesses.next().is_none())
            .map(|receipt| Arc::new(MediaAgreement::new(Arc::clone(receipt))));
        for root in &volume.roots {
            let Some(current) = after.get(root) else { continue; };
            let runtimes: Arc<[local::StorageRuntimeEntry]> = if complete {
                Arc::from(
                    runtimes_by_root
                        .get(root)
                        .into_iter()
                        .flatten()
                        .filter(|rt| rt.library == *root)
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            } else {
                Arc::from([])
            };
            readouts.insert(root.clone(), AccountedVolume {
                mount: current.clone(),
                usage: volume.usage,
                app_usage_complete: complete,
                media_owner: bound_owner,
                media_agreement: media_agreement.clone(),
                runtimes,
            });
        }
    }
    Arc::new(readouts)
}

fn sampled_volume_usage_for_owner(
    sample: &AccountedVolume,
    current_owner: Option<(u64, u64)>,
    live: Option<&Arc<StorageMediaContent>>,
) -> VolumeStorageUsage {
    let mut usage = sampled_volume_owner_baseline(sample, current_owner);
    if let Some(ref mut categories) = usage.categories
        && categories.media_state == local::storage_breakdown::VolumeMediaState::Verified
        && !sample.media_agreement.as_ref().is_some_and(|evidence| evidence.agrees(live))
    {
        categories.media_state = local::storage_breakdown::VolumeMediaState::Unverified;
    }
    usage
}

fn sampled_volume_owner_baseline(sample: &AccountedVolume, current_owner: Option<(u64,u64)>) -> VolumeStorageUsage {
    let mut usage = sample.usage;
    if let Some(ref mut categories) = usage.categories
        && categories.media_state == local::storage_breakdown::VolumeMediaState::Verified
        && (sample.media_owner.is_none() || sample.media_owner != current_owner)
    {
        categories.media_state = local::storage_breakdown::VolumeMediaState::Unverified;
    }
    usage
}

fn sampled_volume_readout<'a>(
    readouts: &'a VolumeReadouts, receipt: Instant, selected: &storage_details::VolumeKey,
) -> Option<&'a AccountedVolume> {
    if receipt != selected.receipt { return None; }
    readouts.get(&selected.root).filter(|row| row.mount == selected.mount)
}

fn sampled_volume(
    readouts: &VolumeReadouts, receipt: Instant, selected: &storage_details::VolumeKey,
) -> Option<VolumeStorageUsage> {
    sampled_volume_readout(readouts, receipt, selected).map(|row| row.usage)
}

fn retain_measured_storage_copies(
    legacy_free: Option<u64>, readout: Option<&AccountedVolume>,
) -> bool {
    legacy_free.is_some() || readout.is_some_and(|row| row.app_usage_complete)
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type InstallDriveIdentity = local::odin_storage::LibraryId;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
type InstallDriveIdentity = PathBuf;
type InstallDriveIdentities = std::collections::BTreeMap<PathBuf, InstallDriveIdentity>;
type ScanOutput = Result<(Vec<StorageEntry>, Option<u64>, Vec<local::LibraryCandidate>,
    VolumeIdentities, InstallDriveIdentities, VolumeReadouts), ()>;

enum ProbePhase {
    Idle,
    Scanning(mpsc::Receiver<ScanOutput>),
    Failed,
    Ready {
        cache_size: Option<u64>, identities: VolumeIdentities, installable: InstallDriveIdentities,
        readouts: VolumeReadouts,
    },
}

#[derive(Clone)]
struct RetainedVolume {
    receipt: Instant,
    entries: Arc<Vec<StorageEntry>>,
    identities: VolumeIdentities,
    readouts: VolumeReadouts,
}

// Paint-only first-screen observations. Never promoted to storage_cache or
// candidate/install authority: auxiliary categories and reviewed copy actions
// require the subsequent complete scan.
type FirstVolumeOutput = Result<(Instant, Vec<StorageEntry>, VolumeIdentities), ()>;
struct FirstVolumeProbe {
    started: Instant,
    phase: FirstVolumePhase,
}
enum FirstVolumePhase {
    Idle,
    Scanning(mpsc::Receiver<FirstVolumeOutput>),
    Ready(RetainedVolume),
    Failed,
}
impl FirstVolumeProbe {
    fn new(now: Instant) -> Self { Self { started: now, phase: FirstVolumePhase::Idle } }
    fn visible(&self, now: Instant) -> Option<&RetainedVolume> {
        match &self.phase {
            FirstVolumePhase::Ready(observed)
                if now.checked_duration_since(observed.receipt)
                    .is_some_and(|age| age < STORAGE_REFRESH_AGE)
                    && !observed.identities.is_empty() => Some(observed),
            _ => None,
        }
    }
    fn poll(&mut self, now: Instant) {
        let reply = match &self.phase {
            FirstVolumePhase::Scanning(_) if now.saturating_duration_since(self.started) >= SCAN_TIMEOUT =>
                Some(Err(())),
            FirstVolumePhase::Scanning(rx) => match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
                Err(mpsc::TryRecvError::Empty) => None,
            },
            _ => None,
        };
        if let Some(reply) = reply {
            self.phase = match reply {
                Ok((receipt, entries, identities)) if !identities.is_empty()
                    && now.checked_duration_since(receipt).is_some_and(|age| age < STORAGE_REFRESH_AGE)
                    => FirstVolumePhase::Ready(RetainedVolume {
                    receipt, entries: Arc::new(entries), identities, readouts: Default::default(),
                }),
                _ => FirstVolumePhase::Failed,
            };
        }
    }
}

struct StorageProbe {
    scope: ScanScope,
    ticket: Instant,
    phase: ProbePhase,
    // Render-only, never published into settings.storage_cache.
    retained: Option<RetainedVolume>,
    first: FirstVolumeProbe,
}

fn retire_volume_authority(
    scan: &mut StorageProbe, cache: &mut Option<(Instant, Vec<StorageEntry>, u64)>,
    scope: ScanScope, now: Instant,
) {
    let same = scan.scope == scope;
    let retained = if same {
        match (&scan.phase, cache.take()) {
            (ProbePhase::Ready { identities, readouts, .. }, Some((receipt, entries, _)))
                if receipt == scan.ticket && !identities.is_empty() => Some(RetainedVolume {
                    receipt, entries: Arc::new(entries), identities: identities.clone(), readouts: readouts.clone(),
                }),
            _ => None,
        }
    } else {
        // Owner/session/visit/inventory/mount change is NOT an ordinary refresh.
        *cache = None;
        None
    };
    scan.retained = retained;
    scan.scope = scope;
    scan.ticket = now.max(scan.ticket + Duration::from_nanos(1));
    scan.phase = ProbePhase::Idle;
    // The new exact scope owns a new receiver; late old metadata cannot
    // reappear even when the same library path is reused.
    scan.first = FirstVolumeProbe::new(now);
}

enum PicturePhase {
    Idle, Scanning(mpsc::Receiver<Option<u64>>), Ready(u64), Failed,
}
struct PictureProbe {
    scope: (u64, u64, u64, Option<u64>),
    ticket: Instant,
    phase: PicturePhase,
}

fn picture_value(bp: &BigPicture, f: &Frame, ctx: &egui::Context, now: Instant) -> String {
    let key = Id::unique(PICTURE_SCAN);
    if bp.settings.cache_clearing || f.app.demo {
        ctx.data_mut(|d| d.remove::<Arc<Mutex<PictureProbe>>>(key));
        return if bp.settings.cache_clearing { t!("Clearing…").into() } else { t!("Unknown").into() };
    }
    let scope = (bp.page_since.to_bits(), f.app.state.steam_id,
        f.app.state.launch_epoch, crate::offline_ui::session_owner(&f.app.state));
    let state = ctx.data(|d| d.get_temp::<Arc<Mutex<PictureProbe>>>(key)).unwrap_or_else(|| {
        let p = Arc::new(Mutex::new(PictureProbe { scope, ticket: now, phase: PicturePhase::Idle }));
        ctx.data_mut(|d| d.insert_temp(key, Arc::clone(&p)));
        p
    });
    let mut probe = state.lock().unwrap_or_else(|e| e.into_inner());
    if probe.scope != scope || matches!(probe.phase, PicturePhase::Ready(_))
        && now.saturating_duration_since(probe.ticket) >= STORAGE_DETAILS_MAX_AGE
    {
        probe.scope = scope;
        probe.ticket = now;
        probe.phase = PicturePhase::Idle;
    }
    if matches!(probe.phase, PicturePhase::Idle) {
        if now.saturating_duration_since(probe.ticket) >= SCAN_TIMEOUT {
            probe.phase = PicturePhase::Failed;
        } else if let Some(lease) = ScanLease::acquire(&PICTURE_SCAN_ACTIVE) {
            let (tx, rx) = mpsc::channel();
            let wake = ctx.clone();
            f.app._rt.spawn_blocking(move || {
                let _lease = lease;
                let _ = tx.send(measured_picture_cache().ok());
                wake.request_repaint_of(egui::ViewportId::ROOT);
            });
            probe.phase = PicturePhase::Scanning(rx);
        }
    }
    poll_picture_probe(&mut probe, now);
    ctx.request_repaint_after(MOUNT_CHECK_INTERVAL);
    match &probe.phase {
        PicturePhase::Ready(bytes) => ui::bytes(*bytes),
        PicturePhase::Failed => t!("Unknown").into(),
        _ => t!("Scanning…").into(),
    }
}

fn poll_picture_probe(probe: &mut PictureProbe, now: Instant) {
    let reply = match &probe.phase {
        PicturePhase::Scanning(_) if now.saturating_duration_since(probe.ticket) >= SCAN_TIMEOUT => Some(None),
        PicturePhase::Scanning(rx) => match rx.try_recv() {
            Ok(value) => Some(value),
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
            Err(mpsc::TryRecvError::Empty) => None,
        },
        _ => None,
    };
    if let Some(reply) = reply {
        probe.ticket = now;
        probe.phase = reply.map_or(PicturePhase::Failed, PicturePhase::Ready);
    }
}

#[cfg(target_os = "linux")]
fn read_storage_mounts() -> Option<Arc<str>> {
    // Only a procfs table, not a synchronous traversal of a removable filesystem.
    std::fs::read_to_string("/proc/self/mountinfo").ok().map(Arc::from)
}

#[cfg(not(target_os = "linux"))]
fn read_storage_mounts() -> Option<Arc<str>> {
    Some(Arc::from(""))
}

fn storage_mounts(ctx: &egui::Context, now: Instant, refresh: bool) -> Option<Arc<str>> {
    let key = Id::unique(STORAGE_MOUNTS);
    if let Some((at, mounts)) = ctx.data(|d| d.get_temp::<(Instant, Option<Arc<str>>)>(key))
        && !refresh && now.saturating_duration_since(at) < MOUNT_CHECK_INTERVAL
    {
        return mounts;
    }
    let mounts = read_storage_mounts();
    ctx.data_mut(|d| d.insert_temp(key, (now, mounts.clone())));
    mounts
}

fn storage_probe_state(ctx: &egui::Context) -> Option<Arc<Mutex<StorageProbe>>> {
    ctx.data(|d| d.get_temp(Id::unique(STORAGE_SCAN)))
}

fn same_receipt_scope(a: &ScanScope, b: &ScanScope, expected: Instant, actual: Instant) -> bool {
    expected == actual && a == b
}

fn reset_storage_probe(bp: &mut BigPicture, ctx: &egui::Context) {
    bp.settings.storage_cache = None;
    bp.settings.storage_rx = None;
    ctx.data_mut(|d| {
        d.remove::<Arc<Mutex<StorageProbe>>>(Id::unique(STORAGE_SCAN));
        d.remove::<Arc<Mutex<PictureProbe>>>(Id::unique(PICTURE_SCAN));
        d.remove::<Arc<CandidateSnapshot>>(Id::unique(LIBRARY_CANDIDATES));
    });
    ctx.request_repaint();
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum RootStorageState {
    Scanning,
    Refreshing,
    Preview,
    Failed,
    Empty,
    Ready,
}

fn root_storage_state(phase: &ProbePhase, available: Option<&[StorageEntry]>) -> RootStorageState {
    match (phase, available) {
        (ProbePhase::Failed, _) => RootStorageState::Failed,
        (ProbePhase::Ready { .. }, Some([])) => RootStorageState::Empty,
        (ProbePhase::Ready { .. }, Some(_)) => RootStorageState::Ready,
        _ => RootStorageState::Scanning,
    }
}

fn first_scope_eligible(scope: &ScanScope) -> bool {
    // Local drive capacity need not wait for CM login if the local loader
    // has already identified current roots. Owner identity still fences the
    // whole receipt, and the title list has a separate positive-session gate.
    !scope.demo && scope.inventory_rev != 0 && scope.mounts.is_some() && !scope.libraries.is_empty()
        && !scope.libraries.windows(2).any(|pair| pair[0].0 == pair[1].0)
}

fn first_inventory_visible(scope: &ScanScope) -> bool {
    scope.owner != 0 && scope.session_owner == Some(scope.owner)
}

fn current_storage_scan_scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    now: Instant, refresh_mounts: bool) -> ScanScope
{
    storage_scan_scope_from_mounts(bp, f, storage_mounts(ctx, now, refresh_mounts))
}

fn storage_scan_scope_from_mounts(bp: &BigPicture, f: &Frame, mounts: Option<Arc<str>>) -> ScanScope {
    let mut libraries = storage_summaries(f);
    libraries.sort_by(|(a, _), (b, _)| a.cmp(b));
    ScanScope {
        visit: bp.page_since.to_bits(), owner: f.app.state.steam_id, login: f.app.state.launch_epoch,
        session_owner: crate::offline_ui::session_owner(&f.app.state), demo: f.app.demo,
        inventory_rev: f.app.local_rev, libraries, mounts,
    }
}

fn update_storage_probe(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, now: Instant)
    -> RootStorageState
{
    if bp.settings.cache_clearing {
        return RootStorageState::Scanning;
    }
    let scope = current_storage_scan_scope(bp, f, ctx, now, false);
    let state = storage_probe_state(ctx).unwrap_or_else(|| {
        let state = Arc::new(Mutex::new(StorageProbe {
            scope: scope.clone(),
            ticket: now,
            phase: ProbePhase::Idle,
            retained: None,
            first: FirstVolumeProbe::new(now),
        }));
        ctx.data_mut(|d| d.insert_temp(Id::unique(STORAGE_SCAN), Arc::clone(&state)));
        state
    });
    let mut scan = state.lock().unwrap_or_else(|e| e.into_inner());
    let ready = matches!(&scan.phase, ProbePhase::Ready { .. });
    if scan.scope != scope || (ready &&
        (now.saturating_duration_since(scan.ticket) >= STORAGE_REFRESH_AGE
            || bp.settings.storage_cache.is_none()))
    {
        retire_volume_authority(&mut scan, &mut bp.settings.storage_cache, scope, now);
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        ctx.data_mut(|d| d.remove::<Arc<CandidateSnapshot>>(Id::unique(LIBRARY_CANDIDATES)));
    }
    if matches!(&scan.phase, ProbePhase::Idle) && scan.scope.inventory_rev == 0 {
        // LocalState starts at Default while its own async loader runs.
        // Do not pass that provisional empty list to a disk worker.
        if f.app.demo || now.saturating_duration_since(scan.ticket) > SCAN_TIMEOUT {
            scan.phase = ProbePhase::Failed;
        } else {
            ctx.request_repaint_after(MOUNT_CHECK_INTERVAL);
            return RootStorageState::Scanning;
        }
    }
    if scan.retained.is_none() && matches!(&scan.phase, ProbePhase::Idle | ProbePhase::Scanning(_))
        && first_scope_eligible(&scan.scope)
    {
        if matches!(&scan.first.phase, FirstVolumePhase::Ready(_)) && scan.first.visible(now).is_none() {
            scan.first = FirstVolumeProbe::new(now);
        }
        if matches!(&scan.first.phase, FirstVolumePhase::Idle) {
            if now.saturating_duration_since(scan.first.started) >= SCAN_TIMEOUT {
                scan.first.phase = FirstVolumePhase::Failed;
            } else if let Some(rx) = start_first_volume_probe(f, ctx.clone(), &scan.scope) {
                scan.first.phase = FirstVolumePhase::Scanning(rx);
            }
        }
        // Worker may finish during this very pass. Use an actual poll time,
        // not the earlier frame timestamp, for observation age.
        let poll_now = Instant::now().max(now);
        let previous = scan.first.visible(poll_now).is_some();
        scan.first.poll(poll_now);
        if !previous && scan.first.visible(poll_now).is_some() {
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
    }
    if matches!(&scan.phase, ProbePhase::Idle) {
        bp.settings.storage_cache = None;
        if f.app.demo || scan.scope.mounts.is_none()
            || scan.scope.libraries.windows(2).any(|pair| pair[0].0 == pair[1].0)
            || now.saturating_duration_since(scan.ticket) >= SCAN_TIMEOUT
        {
            scan.phase = ProbePhase::Failed;
            scan.retained = None;
        } else if let Some(rx) = start_storage_probe(f, ctx.clone(), scan.scope.clone()) {
            // Keep the original waiting deadline: a retired worker may still
            // own the global lease until its actual blocking call finishes.
            scan.phase = ProbePhase::Scanning(rx);
        }
    }
    let result = match &scan.phase {
        ProbePhase::Scanning(_) if now.saturating_duration_since(scan.ticket) >= SCAN_TIMEOUT => Some(Err(())),
        ProbePhase::Scanning(rx) => match rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
            Err(mpsc::TryRecvError::Empty) => None,
        },
        _ => None,
    };
    if let Some(result) = result {
        scan.retained = None;
        scan.first = FirstVolumeProbe::new(now);
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        scan.phase = match result {
            Ok((entries, cache_size, candidates, identities, installable, readouts)) => {
                // The volume scan never supplies the independent picture-stat value.
                debug_assert!(cache_size.is_none());
                // The receiver belongs to this single generation and is dropped
                // before accepting a replacement root list or mount table.
                let receipt = Instant::now().max(scan.ticket + Duration::from_nanos(1));
                let candidates = Arc::new(CandidateSnapshot {
                    roots: f.app.local.libraries.clone(), receipt, candidates,
                });
                scan.ticket = receipt;
                bp.settings.storage_cache = Some((receipt, entries, cache_size.unwrap_or(0)));
                ctx.data_mut(|d| d.insert_temp(Id::unique(LIBRARY_CANDIDATES), Arc::clone(&candidates)));
                ProbePhase::Ready { cache_size, identities, installable, readouts }
            }
            Err(()) => ProbePhase::Failed,
        };
    }
    ctx.request_repaint_after(MOUNT_CHECK_INTERVAL);
    let usable = usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now()).map(|(_, entries)| entries);
    debug_assert!(!matches!(&scan.phase, ProbePhase::Ready { cache_size: Some(_), .. }),
        "picture cache stat must not hold volume authority");
    if matches!(&scan.phase, ProbePhase::Idle | ProbePhase::Scanning(_)) {
        if scan.retained.is_some() { return RootStorageState::Refreshing; }
        if scan.first.visible(Instant::now().max(now)).is_some() { return RootStorageState::Preview; }
    }
    root_storage_state(&scan.phase, usable)
}

fn storage_receipt_current(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, receipt: Instant,
    root: Option<&std::path::Path>, max_age: Duration,
) -> bool {
    if f.app.demo || bp.page() != Page::Settings || bp.settings.section != STORAGE
        || bp.settings.cache_clearing
    {
        return false;
    }
    let now = Instant::now();
    if now.saturating_duration_since(receipt) > max_age { return false; }
    let Some(state) = storage_probe_state(ctx) else { return false };
    let scan = state.lock().unwrap_or_else(|e| e.into_inner());
    let current = current_storage_scan_scope(bp, f, ctx, now, true);
    matches!(&scan.phase, ProbePhase::Ready { .. })
        && same_receipt_scope(&scan.scope, &current, receipt, scan.ticket)
        && bp.settings.storage_cache.as_ref().is_some_and(|(at, entries, _)| *at == receipt
            && root.is_none_or(|root| entries.iter().any(|entry|
                entry.path == root && storage_details::entry_is_observed(entry))))
}

fn live_storage_receipt(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, receipt: Instant, root: &std::path::Path,
) -> bool {
    storage_receipt_current(bp, f, ctx, receipt, Some(root), STORAGE_DETAILS_MAX_AGE)
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct StorageCardScope {
    viewport: egui::ViewportId, frame: u64, pass: u64, visit: u64,
    owner: model::SteamId, login: u64, inventory: u64,
}
impl StorageCardScope {
    fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Self {
        Self { viewport: ctx.viewport_id(), frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr(),
            visit: bp.page_since.to_bits(), owner: f.app.state.steam_id, login: f.app.state.launch_epoch,
            inventory: f.app.local_rev }
    }
}
type StorageCards = std::sync::Arc<std::collections::HashMap<Id, storage_details::StorageCopyCard>>;
type StorageFirstCards = std::sync::Arc<std::collections::BTreeMap<String, storage_details::StorageFirstCard>>;

fn storage_first_cards_key(ctx: &egui::Context) -> Id {
    Id::unique(("w51-storage-first-readout-paint", ctx.viewport_id()))
}

pub(super) fn storage_first_cards(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> StorageFirstCards {
    let current = StorageCardScope::current(bp, f, ctx);
    read_storage_first_cards(ctx, current)
        .filter(|_| !f.app.demo && bp.is_steam_skin()
            && bp.page() == Page::Settings && bp.settings.section == STORAGE)
        .unwrap_or_default()
}

fn read_storage_first_cards(ctx: &egui::Context, current: StorageCardScope) -> Option<StorageFirstCards> {
    let key = storage_first_cards_key(ctx);
    ctx.data(|data| data.get_temp::<(StorageCardScope, StorageFirstCards)>(key))
        .filter(|(scope, _)| *scope == current).map(|(_, cards)| cards)
}

fn store_storage_first_cards(ctx: &egui::Context, current: StorageCardScope, cards: StorageFirstCards) {
    let key = storage_first_cards_key(ctx);
    ctx.data_mut(|data| data.insert_temp(key, (current, cards)));
}

fn clear_storage_first_cards(ctx: &egui::Context) {
    let key = storage_first_cards_key(ctx);
    ctx.data_mut(|data| data.remove::<(StorageCardScope, StorageFirstCards)>(key));
}

fn storage_cards_key(ctx: &egui::Context) -> Id {
    Id::unique(("w48-storage-copy-paint", ctx.viewport_id()))
}

// Resolve the viewport before locking egui data; no Context re-entry while
// reading, publishing, or retiring a frame's presentation-only cards.
fn read_storage_cards(ctx: &egui::Context, current: StorageCardScope) -> Option<StorageCards> {
    let key = storage_cards_key(ctx);
    ctx.data(|data| data.get_temp::<(StorageCardScope,StorageCards)>(key))
        .filter(|(scope,_)| *scope == current)
        .map(|(_,cards)| cards)
}

fn store_storage_cards(ctx: &egui::Context, current: StorageCardScope, cards: StorageCards) {
    let key = storage_cards_key(ctx);
    ctx.data_mut(|data| data.insert_temp(key, (current, cards)));
}

fn clear_storage_cards(ctx: &egui::Context) {
    let key = storage_cards_key(ctx);
    ctx.data_mut(|data| data.remove::<(StorageCardScope,StorageCards)>(key));
}

pub(super) fn storage_copy_cards(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> StorageCards {
    let current = StorageCardScope::current(bp, f, ctx);
    read_storage_cards(ctx, current)
        .filter(|_| !f.app.demo && bp.is_steam_skin()
            && bp.page() == Page::Settings && bp.settings.section == STORAGE)
        .unwrap_or_default()
}

#[test]
fn w50_storage_cards_real_context_read_publish_clear_and_scope() {
    let ctx = egui::Context::default();
    let scope = StorageCardScope { viewport: ctx.viewport_id(), frame: ctx.cumulative_frame_nr(),
        pass: ctx.cumulative_pass_nr(), visit: 1, owner: 7, login: 2, inventory: 3 };
    let other_key = Id::unique(("w48-storage-copy-paint", egui::ViewportId::from_hash_of("w50-storage-other")));
    assert_ne!(storage_cards_key(&ctx), other_key);
    let cards: StorageCards = Default::default();
    let first: StorageFirstCards = Default::default();
    clear_storage_cards(&ctx);
    clear_storage_first_cards(&ctx);
    assert!(read_storage_first_cards(&ctx, scope).is_none());
    store_storage_first_cards(&ctx, scope, first.clone());
    assert!(std::sync::Arc::ptr_eq(&read_storage_first_cards(&ctx, scope).unwrap(), &first));
    assert!(read_storage_cards(&ctx, scope).is_none());
    store_storage_cards(&ctx, scope, cards.clone());
    assert!(std::sync::Arc::ptr_eq(&read_storage_cards(&ctx, scope).unwrap(), &cards));
    for stale in [
        StorageCardScope { frame: scope.frame + 1, ..scope },
        StorageCardScope { pass: scope.pass + 1, ..scope },
        StorageCardScope { visit: scope.visit + 1, ..scope },
        StorageCardScope { owner: scope.owner + 1, ..scope },
        StorageCardScope { login: scope.login + 1, ..scope },
        StorageCardScope { inventory: scope.inventory + 1, ..scope },
        StorageCardScope { viewport: egui::ViewportId::from_hash_of("w50-storage-other"), ..scope },
    ] {
        assert!(read_storage_cards(&ctx, stale).is_none());
        assert!(read_storage_first_cards(&ctx, stale).is_none());
    }
    clear_storage_first_cards(&ctx);
    assert!(read_storage_first_cards(&ctx, scope).is_none());
    assert!(read_storage_cards(&ctx, scope).is_some(), "first/readiness caches are independent");
    let other = StorageCardScope { viewport: egui::ViewportId::from_hash_of("w50-storage-other"), ..scope };
    ctx.data_mut(|data| data.insert_temp(other_key, (other, cards.clone())));
    clear_storage_cards(&ctx);
    assert!(read_storage_cards(&ctx, scope).is_none());
    assert!(ctx.data(|data| data.get_temp::<(StorageCardScope,StorageCards)>(other_key))
        .is_some_and(|(found, stored)| found == other && std::sync::Arc::ptr_eq(&stored, &cards)));
}

// Local usage was read for the most-recent local account (or first fallback),
// not necessarily the active client account. Never display another account's
// LastPlayed date. Same-copy identity and current manifest size must also agree.
fn copy_played_date(cached: &storage_details::CachedCopy, root: &std::path::Path,
    candidates: &[&model::InstalledGame], matching_owner: bool, now_unix: Option<u64>) -> Option<u64>
{
    if !matching_owner { return None; }
    let first = *candidates.first()?;
    let matches = |g: &model::InstalledGame| g.app_id == cached.app_id && g.library == root
        && g.install_dir == cached.install_dir && g.size_on_disk == cached.base_bytes
        && g.last_played == first.last_played;
    if !candidates.iter().all(|g| matches(g)) { return None; }
    first.last_played.filter(|&date| date > 0 && now_unix.is_some_and(|now| date <= now))
}

#[test]
fn w48_storage_date_requires_current_owner_and_exact_copy_without_future_or_ambiguity() {
    let root = PathBuf::from("/synthetic/current");
    let cached = storage_details::CachedCopy { app_id: 42, name: "Fixture".into(),
        base_bytes: 100, install_dir: root.join("common/game") };
    let game = model::InstalledGame { app_id: 42, library: root.clone(), name: cached.name.clone(),
        install_dir: cached.install_dir.clone(), size_on_disk: 100, last_played: Some(1000),
        last_updated: None, last_update_bytes: None, playtime_minutes: None, state: model::InstallState::Installed };
    assert_eq!(copy_played_date(&cached,&root,&[&game],true,Some(2000)),Some(1000));
    assert_eq!(copy_played_date(&cached,&root,&[&game],false,Some(2000)),None);
    assert_eq!(copy_played_date(&cached,&root,&[&game],true,Some(999)),None);
    let mut same_name_other = game.clone();
    same_name_other.install_dir = root.join("common/other");
    assert_eq!(copy_played_date(&cached,&root,&[&same_name_other],true,Some(2000)),None);
    assert_eq!(copy_played_date(&cached,&root,&[&game,&same_name_other],true,Some(2000)),None);
    let mut changed = game.clone();
    changed.last_played = Some(1500);
    assert_eq!(copy_played_date(&cached,&root,&[&game,&changed],true,Some(2000)),None);
}

#[derive(Clone, Copy)]
enum PlayedPhase { First, Ready, Retained }

// Reuse the scope/receipt already admitted by update_storage_probe in this
// frame. No new mount sample, disk scan, or date query is permitted here.
fn played_receipt_current(
    scan: &StorageProbe, current: StorageCardScope, volume: &storage_details::VolumeKey,
    phase: PlayedPhase, now: Instant,
) -> bool {
    let scope = &scan.scope;
    if scope.demo || current.owner == 0 || current.login == 0 || current.inventory == 0
        || scope.owner != current.owner || scope.session_owner != Some(current.owner)
        || scope.login != current.login || scope.inventory_rev != current.inventory
        || scope.visit != current.visit || scope.mounts.is_none()
        || scope.libraries.iter().filter(|(root, _)| root == &volume.root).count() != 1
        || now.checked_duration_since(volume.receipt).is_none_or(|age| age > STORAGE_DETAILS_MAX_AGE)
    {
        return false;
    }
    let matches = |observed: &RetainedVolume| observed.receipt == volume.receipt
        && observed.identities.get(&volume.root) == Some(&volume.mount);
    match phase {
        PlayedPhase::First => first_scope_eligible(scope) && scan.retained.is_none()
            && matches!(&scan.phase, ProbePhase::Idle | ProbePhase::Scanning(_))
            && scan.first.visible(now).is_some_and(matches),
        PlayedPhase::Ready => scan.ticket == volume.receipt
            && matches!(&scan.phase, ProbePhase::Ready { identities, .. }
                if identities.get(&volume.root) == Some(&volume.mount)),
        // Ordinary same-scope refresh may keep the current readout within
        // its original age bound, but it cannot resurrect an expired date.
        PlayedPhase::Retained => matches!(&scan.phase, ProbePhase::Idle | ProbePhase::Scanning(_))
            && scan.retained.as_ref().is_some_and(matches),
    }
}

// The *same map* determines ranked order and dates shown on both types of
// cards; nothing is cached or emitted under another owner or copy.
fn storage_played_dates(bp: &BigPicture, f: &Frame, ctx: &egui::Context, projection: &storage_details::CopyProjection<'_>,
    volume: Option<&storage_details::VolumeKey>, phase: PlayedPhase) -> storage_top_apps::PlayedDates
{
    if !bp.is_steam_skin() || f.app.demo { return Default::default(); }
    let entry = projection.entry;
    let Some(volume) = volume.filter(|v| v.root == entry.path) else { return Default::default(); };
    let current = StorageCardScope::current(bp, f, ctx);
    let witnessed = storage_probe_state(ctx).is_some_and(|state| {
        let scan = state.lock().unwrap_or_else(|e| e.into_inner());
        played_receipt_current(&scan, current, volume, phase, Instant::now())
    });
    if !witnessed { return Default::default(); }
    let local_usage_owner = f.app.local.accounts.iter().find(|a| a.most_recent)
        .or(f.app.local.accounts.first()).map(|a| a.steam_id);
    let matching_owner = current.login != 0 && current.login == f.app.state.launch_epoch
        && current.inventory == f.app.local_rev && crate::offline_ui::session_owner(&f.app.state)
        .is_some_and(|owner| Some(owner) == local_usage_owner && owner == current.owner);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|t| t.as_secs());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let installed = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let installed = &f.app.local.games;
    let mut current_games = std::collections::BTreeMap::<model::AppId,Vec<&model::InstalledGame>>::new();
    if matching_owner {
        for g in installed.iter().filter(|g| g.library == entry.path) {
            current_games.entry(g.app_id).or_default().push(g);
        }
    }
    project_copy_dates(projection, current_games, matching_owner, now)
}

pub(super) fn project_copy_dates(projection: &storage_details::CopyProjection<'_>,
    installed_index: std::collections::BTreeMap<model::AppId,Vec<&model::InstalledGame>>,
    matching_owner: bool, now: Option<u64>) -> storage_top_apps::PlayedDates
{
    let entry = projection.entry;
    installed_index.into_iter().filter_map(|(app_id, games)| {
        let cached = projection.get(app_id)?;
        let date = copy_played_date(cached, &entry.path, &games, matching_owner, now)?;
        Some((app_id, date))
    }).collect()
}

fn publish_storage_first_cards(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    cards: Vec<storage_details::StorageFirstCard>, dates: &storage_top_apps::PlayedDates)
{
    if !bp.is_steam_skin() || f.app.demo { return; }
    let current = StorageCardScope::current(bp, f, ctx);
    let mut map = std::collections::BTreeMap::new();
    for mut card in cards {
        card.observe_played(dates.get(&card.app_id).copied());
        map.insert(card.row_key(), card);
    }
    store_storage_first_cards(ctx, current, std::sync::Arc::new(map));
}

fn publish_storage_copy_cards(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    projection: &storage_details::CopyProjection<'_>, selected: &storage_details::ReadOnlyLibrarySelection, rows: &[Row],
    titles: storage_top_apps::VolumeTitles<'_>, dates: &storage_top_apps::PlayedDates)
{
    if !bp.is_steam_skin() || f.app.demo || selected.volume().is_none() { return; }
    // Still the same Ready scan; first-screen readouts use a separate cache.
    let current = StorageCardScope::current(bp, f, ctx);
    let cards = project_storage_copy_cards(projection, selected, rows, titles, dates);
    store_storage_cards(ctx, current, cards);
}

pub(super) fn project_storage_copy_cards(projection: &storage_details::CopyProjection<'_>,
    selected: &storage_details::ReadOnlyLibrarySelection, rows: &[Row],
    titles: storage_top_apps::VolumeTitles<'_>, dates: &storage_top_apps::PlayedDates) -> StorageCards
{
    let mut cards = std::collections::HashMap::new();
    for row in rows {
        let Row::Button { act: Act::InspectStorageCopy(copy), .. } = row else { continue };
        if &copy.volume != selected { continue; }
        if let Some(mut card) = storage_details::indexed_storage_card(projection, copy, dates.get(&copy.app_id).copied()) {
            titles.apply(copy.app_id, &mut card.title);
            cards.insert(copy.row_id(), card);
        }
    }
    std::sync::Arc::new(cards)
}

pub(super) fn storage_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    // Scan transitions or a changed scope never re-use a prior rendered card.
    clear_storage_cards(ctx);
    clear_storage_first_cards(ctx);
    storage_details::clear_root_capacity(ctx);
    if let Some(visit) = recorded_storage_visit(bp, f, ctx) {
        if bp.settings.storage_rank_back == Some((visit.scope, true))
            && recorded_storage_control_current(bp, f, ctx, visit.scope)
        {
            close_recorded_storage(bp, ctx, visit);
        } else {
            // A covered or unfocused frame cannot defer its input to a later
            // visit. The read-only view still uses the existing scan receipt.
            bp.settings.storage_rank_back = Some((visit.scope, false));
            let state = update_storage_probe(bp, f, ctx, Instant::now());
            return recorded_storage_rows(bp, f, ctx, visit, state);
        }
    }
    let _ = current_install_root_preference(bp, f, ctx);
    poll_install_drive_edit(bp, f, ctx);
    let now = Instant::now();
    let state = update_storage_probe(bp, f, ctx, now);
    let mut out = Vec::new();
    let selected = match state {
        RootStorageState::Ready => {
            usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())
                .and_then(|(receipt, entries)| append_storage_volume(&mut out, bp, f, ctx, receipt, entries, None))
        }
        RootStorageState::Preview => {
            let preview = storage_probe_state(ctx).and_then(|state| {
                state.lock().unwrap_or_else(|e| e.into_inner()).first.visible(Instant::now()).cloned()
            });
            if let Some(preview) = preview {
                append_first_storage_volume(&mut out, bp, f, ctx, &preview);
            } else {
                out.push(Row::Info { label: t!("Library folders").into(), value: t!("Scanning…").into() });
            }
            let value = if bp.settings.storage_prefs_loaded {
                install_drive_value::<InstallDriveIdentity>(&[], bp.settings.storage_prefs.default_library_path.as_deref(), &[], &[])
            } else { t!("Scanning…").into() };
            out.push(unavailable_install_drive(t!("Scanning…"), value));
            None
        }
        RootStorageState::Refreshing => {
            let retained = storage_probe_state(ctx).and_then(|state| {
                state.lock().unwrap_or_else(|e| e.into_inner()).retained.clone()
            });
            if let Some(retained) = retained {
                append_storage_volume(&mut out, bp, f, ctx, retained.receipt,
                    &retained.entries, Some(&retained));
                out.push(Row::Info { label: t!("Library folders").into(), value: t!("Scanning…").into() });
            } else {
                let value = if bp.settings.storage_prefs_loaded {
                    install_drive_value::<InstallDriveIdentity>(&[], bp.settings.storage_prefs.default_library_path.as_deref(), &[], &[])
                } else { t!("Scanning…").into() };
                out.push(unavailable_install_drive(t!("Scanning…"), value));
            }
            None
        }
        other => {
            out.push(Row::Info {
                label: t!("Library folders").into(),
                value: match other {
                    RootStorageState::Scanning => t!("Scanning…"),
                    RootStorageState::Failed => t!("Could not scan storage. Try refreshing."),
                    RootStorageState::Empty => t!("None found"),
                    RootStorageState::Ready | RootStorageState::Refreshing | RootStorageState::Preview => unreachable!(),
                }.into(),
            });
            if other == RootStorageState::Empty {
                append_confirmed_empty_volume_notice(&mut out, bp, f, ctx);
            }
            let note = if other == RootStorageState::Scanning {
                t!("Scanning…").to_owned()
            } else {
                default_install_drive_unavailable_note()
            };
            let value = if bp.settings.storage_prefs_loaded {
                install_drive_value::<InstallDriveIdentity>(&[],
                    bp.settings.storage_prefs.default_library_path.as_deref(), &[], &[])
            } else if other == RootStorageState::Scanning { t!("Scanning…").into() }
            else { t!("Unavailable").into() };
            out.push(unavailable_install_drive(&note, value));
            None
        }
    };
    let scanning = matches!(state, RootStorageState::Scanning | RootStorageState::Refreshing | RootStorageState::Preview);
    if close_stale_install_drive_menu(bp, ctx, &out) && !scanning {
        f.actions.push(Action::Toast(default_install_drive_unavailable_note()));
    }

    out.push(Row::Info {
        label: t!("Picture cache").into(),
        value: picture_value(bp, f, ctx, now),
    });
    if !bp.settings.cache_clearing && !f.app.demo {
        out.push(action_row("storage-clear-cache", icons::TRASH, t!("Clear picture cache"),
            act(|bp, f, ctx| start_picture_cache_clear(bp, f, ctx))));
    }
    if !scanning && !f.app.demo {
        out.push(action_row("storage-refresh", icons::REFRESH, t!("Refresh storage info"), act(|bp, f, ctx| {
            reset_storage_probe(bp, ctx);
            f.actions.push(Action::ReloadLocal);
        })));
    }
    if matches!(state, RootStorageState::Empty | RootStorageState::Ready) {
        append_add_library_rows(&mut out, ctx, &f.app.local.libraries);
    }
    if scanning {
        out.push(Row::Info { label: t!("Restore game backup").into(),
            value: if f.app.state.restoring.is_some() { t!("Restoring…").into() }
                else { t!("Scanning…").into() } });
    } else {
        append_storage_restore_row(&mut out, bp, f, selected);
    }
    // Independent presentation choice. Keep the volume tabs, volume sort,
    // selected-drive actions and the existing storage/accounting flows.
    let entry_at = out.iter().position(|r| matches!(r, Row::StorageTabs { .. }))
        .map_or(0, |i| i + 1);
    out.insert(entry_at, recorded_storage_entry(bp, f, ctx, false));
    out
}

const RECORDED_STORAGE_ENTRY: &str = "storage-recorded-across-libraries";
const RECORDED_STORAGE_APP_PREFIX: &str = "storage-recorded-rank-app-";
const RECORDED_STORAGE_LIMIT: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedRankCopy {
    root: PathBuf,
    bytes: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedRankApp {
    app_id: model::AppId,
    title: String,
    bytes: u128,
    copies: Vec<RecordedRankCopy>,
}

#[derive(Default)]
struct RecordedStorageRank {
    apps: Vec<RecordedRankApp>,
    verified: usize,
    expected: usize,
    unresolved: usize,
}

fn recorded_storage_projection(
    receipt: Instant, roots: &[PathBuf], entries: &[StorageEntry],
    identities: &VolumeIdentities, readouts: &VolumeReadouts,
) -> RecordedStorageRank {
    let mut rank = RecordedStorageRank { expected: roots.len(), ..Default::default() };
    let mut apps = std::collections::BTreeMap::<model::AppId, RecordedRankApp>::new();
    // Stable name and per-copy ordering are independent of input row order.
    let mut ordered: Vec<_> = roots.iter().collect();
    ordered.sort();
    for (i, root) in ordered.iter().enumerate() {
        if i > 0 && ordered[i - 1] == *root { continue; }
        if roots.iter().filter(|other| *other == *root).count() != 1 { continue; }
        let mut rows = entries.iter().filter(|entry| &entry.path == *root);
        let Some(entry) = rows.next().filter(|_| rows.next().is_none()) else { continue; };
        let Some(mount) = identities.get(*root) else { continue; };
        // Two names for one physical root are an ambiguous copy cohort,
        // not two installations. Windows may lack dev/inode, so canonical
        // identity is independently necessary.
        if identities.iter().any(|(other, proof)| other != *root
            && (proof.canonical == mount.canonical
                || (mount.inode != 0 && proof.inode == mount.inode && proof.dev == mount.dev)))
        {
            continue;
        }
        let key = storage_details::VolumeKey { root: (*root).clone(), mount: mount.clone(), receipt };
        let Some(sample) = sampled_volume_readout(readouts, receipt, &key) else { continue; };
        if !sample.app_usage_complete || sample.usage.categories.is_none()
            || entry.breakdown.library != entry.path
        {
            continue;
        }
        // A complete physical volume can share its capacity across distinct
        // roots. Do NOT create the legacy free-space/action sentinel on
        // secondary roots: use the existing pure accounted-inventory gate.
        let Some((games, _omitted)) = storage_top_apps::accounted_detail_games(entry, true) else { continue; };
        if entry.breakdown.games_bytes > 0 && entry.cached_copies.is_empty() {
            // Without recorded game inventory, no total can be asserted.
            // Physical bytes can also include runtimes; don't guess which
            // bytes belong to missing app copies and don't import runtimes.
            continue;
        }
        if entry.breakdown.games_bytes == 0 && !entry.cached_copies.is_empty() {
            // A cached manifest is not proof that a now-empty exact root has
            // those games. The shared projector deliberately withholds them.
            rank.unresolved = rank.unresolved.saturating_add(entry.cached_copies.len());
        }
        rank.verified += 1;
        // Index this immutable root's recorded copies once. Reject a
        // crossed directory or lexical parent before claiming any of its
        // bytes, without checking filesystem paths or rescanning per app.
        let mut valid_paths = std::collections::BTreeMap::<model::AppId, bool>::new();
        for copy in &entry.cached_copies {
            let valid = copy.install_dir != entry.path && copy.install_dir.starts_with(&entry.path)
                && !copy.install_dir.components().any(|part| matches!(part, std::path::Component::ParentDir));
            valid_paths.entry(copy.app_id).and_modify(|all| *all &= valid).or_insert(valid);
        }
        let mut seen = std::collections::BTreeSet::new();
        for game in games {
            if valid_paths.get(&game.app_id) != Some(&true) || !seen.insert(game.app_id) { continue; }
            let app = apps.entry(game.app_id).or_insert_with(|| RecordedRankApp {
                app_id: game.app_id, title: game.name.clone(), bytes: 0, copies: Vec::new(),
            });
            app.bytes = app.bytes.saturating_add(game.bytes);
            app.copies.push(RecordedRankCopy { root: entry.path.clone(), bytes: game.bytes });
        }
        if entry.breakdown.games_bytes > 0 {
            // Identical repeated records were deduplicated by the shared
            // projector. Only missing distinct IDs (including conflicts or
            // invalid identities) make the displayed rank incomplete.
            rank.unresolved = rank.unresolved.saturating_add(valid_paths.len().saturating_sub(seen.len()));
        }
    }
    rank.apps = apps.into_values().collect();
    rank.apps.sort_by(|a,b| b.bytes.cmp(&a.bytes).then(a.app_id.cmp(&b.app_id)));
    rank.apps.truncate(RECORDED_STORAGE_LIMIT);
    rank
}

#[derive(Clone)]
struct RecordedStorageVisit {
    scope: storage_details::StorageRootFocusScope,
    frame: u64,
    selected_app: Option<model::AppId>,
    opener_scroll: (f32, f32),
    // The current row receipt only authorizes expanding a text readout.
    presented: Option<(Instant, Vec<model::AppId>)>,
}

fn recorded_storage_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-storage-recorded-rank-visit", ctx.viewport_id()))
}
fn recorded_storage_row(key: &str) -> Id { Id::unique(("bp-set-row", STORAGE, key)) }
fn recorded_storage_app_key(id: model::AppId) -> String { format!("{RECORDED_STORAGE_APP_PREFIX}{id}") }

// Only the read-only ranking has Back first and no other actionable rows
// except the AppID-keyed disclosures. The root uses the same key to open it.
pub(super) fn recorded_rank_back_id(rows: &[Row]) -> Option<Id> {
    let (Row::Button { key, icon, act: Act::Effect(_), .. }, tail) = rows.split_first()? else {
        return None;
    };
    (key == RECORDED_STORAGE_ENTRY && *icon == icons::ARROW_LEFT && tail.iter().all(|row| match row {
        Row::Info { .. } => true,
        Row::Button { key, act: Act::Effect(_), .. } => key.starts_with(RECORDED_STORAGE_APP_PREFIX),
        _ => false,
    })).then(|| recorded_storage_row(RECORDED_STORAGE_ENTRY))
}

fn recorded_storage_visit(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) -> Option<RecordedStorageVisit> {
    let key = recorded_storage_key(ctx);
    let scope = storage_volume_visit(bp, f, ctx);
    let frame = ctx.cumulative_frame_nr();
    let result = ctx.data_mut(|d| {
        let mut visit = d.get_temp::<RecordedStorageVisit>(key)?;
        if visit.scope != scope || bp.settings.storage_rank_back.map(|(owner, _)| owner) != Some(scope)
            || (frame != visit.frame && frame != visit.frame.wrapping_add(1))
        {
            d.remove::<RecordedStorageVisit>(key);
            return None;
        }
        visit.frame = frame;
        d.insert_temp(key, visit.clone());
        Some(visit)
    });
    if result.is_none() { bp.settings.storage_rank_back = None; }
    result
}

pub(super) fn reserve_recorded_storage_back(bp: &mut BigPicture) -> bool {
    let Some((scope, _)) = bp.settings.storage_rank_back else { return false; };
    if scope.visit != bp.page_focus_epoch || scope.opened != bp.page_since.to_bits()
        || bp.settings.section != STORAGE || bp.in_game() || bp.is_lock_screen_active()
        || !listed_dropdown_root(bp) || !bp.w21_settings_body_confirm_scope()
    {
        return false;
    }
    // Consume repeated edges as one dismissal, never popping the Settings root.
    bp.settings.storage_rank_back = Some((scope, true));
    true
}

fn close_recorded_storage(bp: &mut BigPicture, ctx: &egui::Context, visit: RecordedStorageVisit) {
    let key = recorded_storage_key(ctx);
    ctx.data_mut(|d| d.remove::<RecordedStorageVisit>(key));
    bp.settings.storage_rank_back = None;
    bp.scroller("rows").pos = visit.opener_scroll.0;
    bp.scroller("rows").target = visit.opener_scroll.1;
    let focus = recorded_storage_row(RECORDED_STORAGE_ENTRY);
    bp.settings.storage_return_expected = Some(focus);
    bp.settings.pending_step = None;
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.redirect_direction(focus);
    bp.preferred = Some(focus);
    bp.settings.last_focus = Some(focus);
    ctx.request_repaint();
}

fn recorded_storage_control_current(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    scope: storage_details::StorageRootFocusScope) -> bool
{
    bp.page() == Page::Settings && bp.settings.section == STORAGE
        && !f.app.exiting && !bp.in_game()
        && bp.settings.storage_detail_parent.is_none() && !settings_dropdown_visible(bp)
        && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open()
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none() && crate::bigpicture::handoff::focused(ctx)
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && storage_volume_visit(bp, f, ctx) == scope
}

fn recorded_storage_entry(bp: &BigPicture, f: &Frame, ctx: &egui::Context, open: bool) -> Row {
    let scope = storage_volume_visit(bp, f, ctx);
    let title = if open { format!("{} · {}", t!("Back"), t!("Recorded across libraries")) }
        else { format!("{} · {}", t!("Recorded across libraries"), t!("Read-only")) };
    action_row(RECORDED_STORAGE_ENTRY, if open { icons::ARROW_LEFT } else { icons::INFO }, &title,
        act(move |bp, f, ctx| {
            if !recorded_storage_control_current(bp, f, ctx, scope) { return; }
            let key = recorded_storage_key(ctx);
            let current = recorded_storage_visit(bp, f, ctx);
            if current.is_some() != open { return; } // stale toggle closure
            // Do not leave a preference write waiting behind a read-only view.
            let edit_key = install_drive_edit_key(ctx);
            if !open && ctx.data(|d| d.get_temp::<InstallDriveEdit>(edit_key)).is_some() { return; }
            if let Some(visit) = current {
                close_recorded_storage(bp, ctx, visit);
                return;
            }
            let scroll = *bp.scroller("rows");
            let visit = RecordedStorageVisit {
                scope, frame: ctx.cumulative_frame_nr(), selected_app: None,
                opener_scroll: (scroll.pos, scroll.target), presented: None,
            };
            ctx.data_mut(|d| d.insert_temp(key, visit));
            bp.settings.storage_rank_back = Some((scope, false));
            bp.settings.storage_return_expected = None;
            bp.scroller("rows").pos = 0.0;
            bp.scroller("rows").target = 0.0;
            let focus = recorded_storage_row(RECORDED_STORAGE_ENTRY);
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.focus.redirect_direction(focus);
            bp.preferred = Some(focus);
            bp.settings.last_focus = Some(focus);
            ctx.request_repaint();
        }))
}

fn current_recorded_storage_rank(bp: &BigPicture, f: &Frame, ctx: &egui::Context, state: RootStorageState)
    -> Result<(Instant, RecordedStorageRank), &'static str>
{
    // The root also calls an unusable Ready inventory "Scanning". Only a
    // fresh, same-request Ready response may distinguish that from work in flight.
    let no_receipt = match state {
        RootStorageState::Refreshing | RootStorageState::Preview => return Err(t!("Scanning…")),
        RootStorageState::Failed => return Err(t!("Unavailable")),
        RootStorageState::Scanning => t!("Scanning…"),
        RootStorageState::Ready | RootStorageState::Empty => t!("Unavailable"),
    };
    let now = Instant::now();
    let (receipt, entries) = fresh_storage_cache(&bp.settings, now).ok_or(no_receipt)?;
    let probe = storage_probe_state(ctx).ok_or(no_receipt)?;
    // Consume the observation already made by this frame's Storage host.
    // An absent/aged mount receipt is not permission to start a fresh
    // filesystem operation from the ranking view.
    let mounts = ctx.data(|d| d.get_temp::<(Instant, Option<Arc<str>>)>(Id::unique(STORAGE_MOUNTS)))
        .filter(|(at, _)| now.checked_duration_since(*at).is_some_and(|age| age < MOUNT_CHECK_INTERVAL))
        .and_then(|(_, mounts)| mounts);
    let expected = storage_scan_scope_from_mounts(bp, f, mounts);
    let scan = probe.lock().unwrap_or_else(|e| e.into_inner());
    let ProbePhase::Ready { identities, readouts, .. } = &scan.phase else { return Err(no_receipt); };
    if expected.mounts.is_none() || !same_receipt_scope(&scan.scope, &expected, receipt, scan.ticket) {
        return Err(t!("Unavailable"));
    }
    let roots = &f.app.local.libraries;
    if !storage_entries_match_roots(entries, roots) { return Err(t!("Unknown")); }
    Ok((receipt, recorded_storage_projection(receipt, roots, entries, identities, readouts)))
}

pub(in crate::bigpicture) fn recorded_storage_status_label() -> &'static str {
    t!("Recorded across libraries")
}

pub(in crate::bigpicture) fn recorded_storage_status_row(status: Option<&str>) -> Row {
    let read_only = t!("Read-only");
    Row::Info {
        label: recorded_storage_status_label().into(),
        value: status.map_or_else(|| read_only.into(), |status| format!("{status} · {read_only}")),
    }
}

fn recorded_storage_rows(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context,
    mut visit: RecordedStorageVisit, state: RootStorageState) -> Vec<Row>
{
    let mut out = vec![recorded_storage_entry(bp, f, ctx, true)];
    let key = recorded_storage_key(ctx);
    // A preview/retained refresh is useful for the volume labels but is
    // never a current aggregate receipt. No stale totals survive this view.
    let current = current_recorded_storage_rank(bp, f, ctx, state);
    visit.presented = current.as_ref().ok().map(|(receipt, rank)| (*receipt,
        rank.apps.iter().map(|a| a.app_id).collect()));
    let selection_gone = visit.selected_app.is_some_and(|id|
        visit.presented.as_ref().is_none_or(|(_, ids)| !ids.contains(&id)));
    if selection_gone { visit.selected_app = None; }
    if bp.focus.current.is_some_and(|focus| {
        // The previous selection may be lost without a surviving AppID.
        // On disappearance the only guaranteed live read-only row is Back.
        let old = ctx.data(|d| d.get_temp::<RecordedStorageVisit>(key));
        old.and_then(|v| v.presented).is_some_and(|(_, ids)| ids.iter().any(|&id|
            recorded_storage_row(&recorded_storage_app_key(id)) == focus
            && visit.presented.as_ref().is_none_or(|(_, current)| !current.contains(&id))))
    }) {
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        let focus = recorded_storage_row(RECORDED_STORAGE_ENTRY);
        bp.focus.redirect_direction(focus);
        bp.settings.last_focus = Some(focus);
    }
    ctx.data_mut(|d| d.insert_temp(key, visit.clone()));

    let (receipt, rank) = match current {
        Ok(rank) => rank,
        Err(status) => {
            // One passive read-only status, no AppID or disclosure receipt.
            out.push(recorded_storage_status_row(Some(status)));
            return out;
        }
    };
    let complete = rank.verified == rank.expected && rank.unresolved == 0;
    let empty_status = rank.apps.is_empty().then(|| if complete { t!("None found") } else { t!("Unknown") });
    out.push(recorded_storage_status_row(empty_status));
    out.push(Row::Info { label: t!("Library folders").into(), value: format!("{}/{}{}",
        rank.verified, rank.expected, if complete { String::new() }
            else { format!(" · {}", t!("Scan incomplete")) }) });
    if rank.unresolved != 0 {
        out.push(Row::Info { label: t!("Duplicate or unknown entries").into(), value: rank.unresolved.to_string() });
    }
    let titles = storage_top_apps::VolumeTitles::current(&f.app.state, bp.is_steam_skin() && !f.app.demo);
    for mut app in rank.apps {
        titles.apply(app.app_id, &mut app.title);
        let id = app.app_id;
        let scope = visit.scope;
        let expanded = visit.selected_app == Some(id);
        // Keep both recorded quantity and incomplete-coverage warning
        // ahead of a potentially long/elided localized app title, even
        // when the overall list heading has scrolled away.
        let title = if complete { app.title } else { format!("{} · {}", t!("Scan incomplete"), app.title) };
        let label = format!("{} · {}: {} · {}",
            storage_top_apps::recorded_bytes_label(app.bytes), t!("Copies"), app.copies.len(), title);
        let row_key = recorded_storage_app_key(id);
        out.push(Row::Button {
            key: row_key.clone(), icon: icons::INFO, label, danger: false, checked: expanded,
            act: act(move |bp, f, ctx| {
                if !recorded_storage_control_current(bp, f, ctx, scope) { return; }
                let Some(mut visit) = recorded_storage_visit(bp, f, ctx) else { return; };
                if visit.presented.as_ref().is_none_or(|(at, ids)| *at != receipt || !ids.contains(&id))
                    || (visit.selected_app == Some(id)) != expanded { return; }
                // Expansion only displays the per-root recorded sizes below;
                // there is no root/copy action and no mutable storage grant.
                visit.selected_app = (!expanded).then_some(id);
                let visit_key = recorded_storage_key(ctx);
                ctx.data_mut(|d| d.insert_temp(visit_key, visit));
                let focus = recorded_storage_row(&recorded_storage_app_key(id));
                bp.focus.take_press();
                bp.focus.redirect_direction(focus);
                bp.settings.last_focus = Some(focus);
                ctx.request_repaint();
            }),
        });
        if expanded {
            for copy in app.copies {
                out.push(Row::Info { label: copy.root.display().to_string(),
                    value: storage_top_apps::recorded_bytes_label(copy.bytes) });
            }
        }
    }
    out
}

const DEFAULT_INSTALL_DRIVE_ROW: &str = "storage-default-drive";

fn default_install_drive_unavailable_note() -> String {
    format!("{} · {}", t!("Drive unavailable"), t!("Refresh storage info"))
}

fn unavailable_install_drive(note: &str, value: String) -> Row {
    // The shared Steam renderer can open Some(empty). Keep the row as a
    // disabled, focusable value, but supply no menu while editing is unsafe.
    choice(DEFAULT_INSTALL_DRIVE_ROW, t!("Default install drive"), note, value,
        true, true, step_act(|_, _, _, _| {}))
}

fn close_stale_install_drive_menu(bp: &mut BigPicture, ctx: &egui::Context, rows: &[Row]) -> bool {
    let Some((origin, _)) = &bp.settings.listed_dropdown.opened else { return false };
    if origin.section != STORAGE
        || origin.row != Id::unique(("bp-set-row", STORAGE, DEFAULT_INSTALL_DRIVE_ROW))
    {
        return false;
    }
    let still_current = rows.iter().any(|row| matches!(row,
        Row::Choice { key, label, value, step, .. }
            if key == DEFAULT_INSTALL_DRIVE_ROW && label == &origin.title && value == &origin.value
                && step.menu.as_ref().is_some_and(|menu| !menu.entries.is_empty() && menu == &origin.options)
    ));
    if still_current { return false; }
    let Some((section, row)) = bp.settings.listed_dropdown.close(ctx) else { return false };
    restore_listed_choice(bp, section, row);
    true
}

#[derive(Clone)]
struct InstallDriveChoice<T> {
    root: PathBuf,
    label: String,
    identity: T,
    receipt: Instant,
}

fn install_drive_catalog<T: Clone>(
    receipt: Instant, entries: &[StorageEntry], labels: &[(String, String)],
    admitted: &std::collections::BTreeMap<PathBuf, T>,
) -> Vec<InstallDriveChoice<T>> {
    entries.iter().zip(labels).filter_map(|(entry, (_, label))| {
        if !storage_details::entry_is_observed(entry) || entry.path.to_str().is_none()
            || entries.iter().filter(|other| other.path == entry.path).count() != 1 { return None; }
        Some(InstallDriveChoice { root: entry.path.clone(), label: label.clone(),
            identity: admitted.get(&entry.path)?.clone(), receipt })
    }).collect()
}

fn install_drive_selected<T>(catalog: &[InstallDriveChoice<T>], saved: Option<&str>) -> Option<usize> {
    let saved = saved?;
    let mut found = catalog.iter().enumerate().filter(|(_, choice)| choice.root.to_str() == Some(saved));
    let (index, _) = found.next()?;
    found.next().is_none().then_some(index)
}

fn install_drive_value<T>(catalog: &[InstallDriveChoice<T>], saved: Option<&str>,
    entries: &[StorageEntry], labels: &[(String, String)]) -> String {
    if let Some(selected) = install_drive_selected(catalog, saved) {
        return catalog[selected].label.clone();
    }
    match saved {
        Some(saved) => {
            let label = exact_storage_preference(entries, Some(saved))
                .and_then(|i| labels.get(i)).map(|(_, label)| label.as_str());
            label.map_or_else(|| t!("Drive unavailable").to_owned(),
                |label| format!("{label} · {}", t!("Drive unavailable")))
        }
        None => t!("Automatic").into(),
    }
}

fn install_drive_receipt_matches<T: PartialEq>(choice: &InstallDriveChoice<T>, receipt: Instant,
    admitted: &std::collections::BTreeMap<PathBuf, T>) -> bool {
    choice.receipt == receipt && admitted.get(&choice.root) == Some(&choice.identity)
}

fn install_drive_edit_allowed(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    let own_picker = bp.settings.listed_dropdown.opened.as_ref().is_some_and(|(origin, _)|
        origin.section == STORAGE && origin.row == Id::unique(("bp-set-row", STORAGE, DEFAULT_INSTALL_DRIVE_ROW)));
    !f.app.demo && !f.app.exiting && !bp.in_game()
        && (!settings_dropdown_visible(bp) || own_picker)
        && bp.settings.storage_detail_parent.is_none()
        && bp.page() == Page::Settings && bp.settings.section == STORAGE
        && bp.settings.storage_prefs_loaded && !bp.settings.cache_clearing
        && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open()
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none()
        && !storage_job_active(ctx, EJECT_JOB) && !storage_job_active(ctx, CACHE_JOB)
        && crate::bigpicture::handoff::focused(ctx)
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
}

fn install_drive_current(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    choice: &InstallDriveChoice<InstallDriveIdentity>) -> bool {
    if !install_drive_edit_allowed(bp, f, ctx)
        || !live_storage_receipt(bp, f, ctx, choice.receipt, &choice.root) { return false; }
    let Some(state) = storage_probe_state(ctx) else { return false };
    let scan = state.lock().unwrap_or_else(|err| err.into_inner());
    matches!(&scan.phase, ProbePhase::Ready { installable, .. }
        if install_drive_receipt_matches(choice, scan.ticket, installable))
}

enum InstallDrivePick {
    Ignore,
    Reject,
    Save(StorageUiPrefs),
}

fn resolve_install_drive_pick<T>(
    catalog: &[InstallDriveChoice<T>], selected: Option<usize>, change: ChoiceChange,
    mut current: impl FnMut(&InstallDriveChoice<T>) -> bool,
    recheck: impl FnOnce(&InstallDriveChoice<T>) -> bool,
) -> InstallDrivePick {
    // Only an exact confirmed option may write; stale ordinals and step
    // actions cannot silently choose another disk.
    let ChoiceChange::Pick(index) = change else { return InstallDrivePick::Ignore };
    let Some(target) = catalog.get(index) else { return InstallDrivePick::Reject };
    let Some(root) = target.root.to_str() else { return InstallDrivePick::Reject };
    if !current(target) { return InstallDrivePick::Reject; }
    if selected == Some(index) { return InstallDrivePick::Ignore; }
    if !recheck(target) || !current(target) { return InstallDrivePick::Reject; }
    InstallDrivePick::Save(StorageUiPrefs { default_library_path: Some(root.to_owned()) })
}

fn default_drive_rejected(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) {
    f.actions.push(Action::Toast(default_install_drive_unavailable_note()));
    if bp.page() == Page::Settings && bp.settings.section == STORAGE && !f.app.demo && !f.app.exiting {
        // Release the stale dropdown's receipt and return to a fresh probe.
        // Refresh is read-only; neither the saved preference nor a fallback
        // library is assigned as part of this rejection.
        reset_storage_probe(bp, ctx);
        f.actions.push(Action::ReloadLocal);
    }
}

#[derive(Clone)]
struct InstallDriveEdit {
    scope: (model::SteamId, u64, u64),
    receipt: Instant,
    expected: StorageUiPrefs,
    desired: StorageUiPrefs,
    target: Option<InstallDriveChoice<InstallDriveIdentity>>,
    checked: Arc<std::sync::OnceLock<bool>>,
    revoked: Arc<AtomicBool>,
}
fn install_drive_edit_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-storage-preference-edit", ctx.viewport_id()))
}
fn install_drive_edit_scope(bp: &BigPicture, f: &Frame) -> (model::SteamId, u64, u64) {
    (f.app.state.steam_id, f.app.state.launch_epoch, bp.page_since.to_bits())
}
fn preference_edit_matches<T: PartialEq>(scope: T, expected_scope: T, expected: &StorageUiPrefs,
    current: &StorageUiPrefs, revoked: bool) -> bool {
    !revoked && scope == expected_scope && expected == current
}

fn install_drive_edit_current(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    edit: &InstallDriveEdit) -> bool {
    install_drive_edit_allowed(bp, f, ctx)
        && preference_edit_matches(edit.scope, install_drive_edit_scope(bp, f), &edit.expected,
            &bp.settings.storage_prefs, edit.revoked.load(Ordering::Acquire))
        && storage_receipt_current(bp, f, ctx, edit.receipt, None, STORAGE_DETAILS_MAX_AGE)
        && edit.target.as_ref().is_none_or(|target| install_drive_current(bp, f, ctx, target))
}

fn poll_install_drive_edit(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) {
    let key = install_drive_edit_key(ctx);
    let Some(edit) = ctx.data(|data| data.get_temp::<InstallDriveEdit>(key)) else { return; };
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
    let current = install_drive_edit_current(bp, f, ctx, &edit);
    // An observed loss of scope/permission remains revoked even if the same
    // value/drive returns before the preflight worker finishes.
    if !current { edit.revoked.store(true, Ordering::Release); }
    let Some(&checked) = edit.checked.get() else {
        if !edit.revoked.load(Ordering::Acquire) {
            ctx.request_repaint_after(MOUNT_CHECK_INTERVAL);
        }
        return;
    };
    ctx.data_mut(|data| data.remove::<InstallDriveEdit>(key));
    // No worker writes. The retained current UI boundary is the final,
    // existing atomic-save step; stale/failed results cannot change disk.
    if !checked || !current || edit.revoked.load(Ordering::Acquire) {
        f.actions.push(Action::Toast(default_install_drive_unavailable_note()));
        return;
    }
    let admitted = if let Some(target) = edit.target.as_ref() {
        // Reuse the receipt/selection decision at the actual commit point.
        matches!(resolve_install_drive_pick(std::slice::from_ref(target), None, ChoiceChange::Pick(0),
            |target| install_drive_current(bp, f, ctx, target), |_| checked),
            InstallDrivePick::Save(prefs) if prefs == edit.desired)
    } else { edit.desired.default_library_path.is_none() };
    if !admitted { f.actions.push(Action::Toast(default_install_drive_unavailable_note())); return; }
    match save_storage_prefs_to_disk(&edit.desired) {
        Ok(()) => bp.settings.storage_prefs = edit.desired,
        Err(_) => f.actions.push(Action::Toast(t!("Could not save settings.").into())),
    }
    ctx.request_repaint();
}

fn install_drive_menu_target<T: Clone>(catalog: &[InstallDriveChoice<T>], index: usize)
    -> Option<(Option<InstallDriveChoice<T>>, StorageUiPrefs)> {
    if index == 0 { return Some((None, StorageUiPrefs::default())); }
    let target = catalog.get(index - 1)?.clone();
    let path = target.root.to_str()?.to_owned();
    Some((Some(target), StorageUiPrefs { default_library_path: Some(path) }))
}

fn install_drive_only_read_only(
    receipt: Instant, entries: &[StorageEntry], identities: &VolumeIdentities, readouts: &VolumeReadouts,
) -> bool {
    if entries.is_empty() { return false; }
    // Use the same exact, unique current roots as the volume rows. If any
    // library lacks a matching mount or measured capacity, do not turn an
    // empty writable catalog into an assertion that all drives are read-only.
    let keys = paint_volume_keys(receipt, entries, identities, Some(readouts));
    keys.len() == entries.len() && keys.iter().all(|(_, key)| {
        mountinfo_line_is_read_only(&key.mount.mount)
            && sampled_volume(readouts, receipt, key).is_some_and(|usage| usage.capacity.is_some())
    })
}

fn ready_install_drive_row<T: 'static>(
    receipt: Instant, catalog: Vec<InstallDriveChoice<T>>, saved: Option<&str>, value: String,
    blocked: bool, only_read_only: bool,
    run: impl FnOnce(Vec<InstallDriveChoice<T>>, &mut BigPicture, &mut Frame, &egui::Context, ChoiceChange) + 'static,
) -> Row {
    if blocked {
        return unavailable_install_drive(&default_install_drive_unavailable_note(), value);
    }
    if saved.is_none() && catalog.is_empty() {
        let note = if only_read_only { t!("All library folders are read-only.") }
            else { t!("No verified writable library folder.") };
        return unavailable_install_drive(note, value);
    }
    let selected = if saved.is_none() { Some(0) } else { install_drive_selected(&catalog, saved).map(|i| i + 1) };
    let note = if saved.is_some() && selected.is_none() { default_install_drive_unavailable_note() }
        else { t!("Preferred Aurora library folder for new game installations.").to_owned() };
    let menu_scope = Id::new(("storage-default", receipt, saved));
    let mut choices = vec![(format!("{menu_scope:?}:automatic"), t!("Automatic").to_owned())];
    choices.extend(catalog.iter().map(|choice| (
        format!("{:?}", menu_scope.with(&choice.root)), choice.label.clone(),
    )));
    choice(DEFAULT_INSTALL_DRIVE_ROW, t!("Default install drive"), &note, value,
        selected == Some(0), selected == Some(choices.len() - 1),
        keyed_menu_step(choices, selected, move |bp, f, ctx, change| run(catalog, bp, f, ctx, change)))
}

fn append_default_install_drive(
    out: &mut Vec<Row>, bp: &BigPicture, f: &Frame, ctx: &egui::Context, receipt: Instant,
    entries: &[StorageEntry], labels: &[(String, String)],
) {
    let edit_key = install_drive_edit_key(ctx);
    let blocked = !install_drive_edit_allowed(bp, f, ctx)
        || ctx.data(|data| data.get_temp::<InstallDriveEdit>(edit_key)).is_some();
    let expected = bp.settings.storage_prefs.clone();
    let saved = expected.default_library_path.as_deref();
    // Readout remains independent from temporary write permission. Acquire
    // both the catalog and the explanation from the same Ready receipt.
    let (catalog, only_read_only) = storage_probe_state(ctx).and_then(|state| {
        let scan = state.lock().unwrap_or_else(|err| err.into_inner());
        match &scan.phase {
            ProbePhase::Ready { identities, installable, readouts, .. } if scan.ticket == receipt => {
                let catalog = install_drive_catalog(receipt, entries, labels, installable);
                let only_read_only = !blocked && saved.is_none() && catalog.is_empty()
                    && install_drive_only_read_only(receipt, entries, identities, readouts);
                Some((catalog, only_read_only))
            }
            _ => None,
        }
    }).unwrap_or_default();
    let value = if bp.settings.storage_prefs_loaded {
        install_drive_value(&catalog, saved, entries, labels)
    } else { t!("Unavailable").into() };
    let scope = install_drive_edit_scope(bp, f);
    let expected_for_edit = expected.clone();
    out.push(ready_install_drive_row(receipt, catalog, saved, value, blocked, only_read_only,
        move |catalog, bp, f, ctx, change| {
            let ChoiceChange::Pick(index) = change else { return; };
            let Some((target, desired)) = install_drive_menu_target(&catalog, index) else {
                default_drive_rejected(bp, f, ctx); return;
            };
            let edit = InstallDriveEdit { scope, receipt, expected: expected_for_edit, desired,
                target, checked: Arc::new(std::sync::OnceLock::new()),
                revoked: Arc::new(AtomicBool::new(false)) };
            if !install_drive_edit_current(bp, f, ctx, &edit) {
                default_drive_rejected(bp, f, ctx); return;
            }
            let key = install_drive_edit_key(ctx);
            if edit.expected == edit.desired || ctx.data(|data| data.get_temp::<InstallDriveEdit>(key)).is_some() { return; }
            ctx.data_mut(|data| data.insert_temp(key, edit.clone()));
            let wake = ctx.clone();
            f.app._rt.spawn_blocking(move || {
                let ok = edit.target.as_ref().is_none_or(|target| recheck_install_drive(&target.root, &target.identity));
                let _ = edit.checked.set(ok);
                wake.request_repaint();
            });
        }));
}

fn order_steam_volume_keys(
    keys: &mut [(usize, storage_details::VolumeKey)], entries: &[StorageEntry],
) {
    use hardware_info::StorageKind::{ExternalUsb, InternalStorage, MicroSd};
    let rank = |index: usize| match entries[index].mount_summary.kind {
        InternalStorage => 0,
        MicroSd => 1,
        ExternalUsb => 2,
    };
    // UI order is independent of the scanner's library-path/arrival order.
    keys.sort_by(|(a, left), (b, right)| rank(*a).cmp(&rank(*b)).then_with(|| left.root.cmp(&right.root)));
}

fn exact_storage_preference(entries: &[StorageEntry], saved: Option<&str>) -> Option<usize> {
    // A visible or first drive is not evidence of a configured install target.
    let saved = saved?;
    let mut matches = entries.iter().enumerate().filter(|(_, entry)| entry.path.to_str() == Some(saved));
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

fn first_volume_keys(preview: &RetainedVolume) -> Vec<(usize, storage_details::VolumeKey)> {
    let mut counts = std::collections::BTreeMap::new();
    for entry in preview.entries.iter() {
        *counts.entry(entry.path.as_path()).or_insert(0usize) += 1;
    }
    // First-screen tabs need a verified mount, not a completed measurement.
    // Do not feed this projection into the live key/operation gates.
    let mut keys: Vec<_> = preview.entries.iter().enumerate().filter_map(|(index, entry)| {
        let path = entry.path.as_path();
        if path.as_os_str().is_empty() || path.components().any(|c| c == std::path::Component::ParentDir)
            || counts.get(path) != Some(&1) || entry.breakdown.library != path
        {
            return None;
        }
        let mount = preview.identities.get(path)?;
        Some((index, storage_details::VolumeKey {
            root: entry.path.clone(), mount: mount.clone(), receipt: preview.receipt,
        }))
    }).collect();
    order_steam_volume_keys(&mut keys, &preview.entries);
    keys
}

fn append_first_storage_volume(out: &mut Vec<Row>, bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    preview: &RetainedVolume)
{
    let locale = hardware_info::DisplayLocale::current();
    let entries = &preview.entries;
    let mut options: Vec<_> = entries.iter().map(|entry| drive_option(
        &entry.path, entry.verified_removable_mount.as_deref(), entry.mount_summary.kind, locale,
    )).collect();
    disambiguate_drive_labels(&mut options);
    let default = exact_storage_preference(entries, bp.settings.storage_prefs.default_library_path.as_deref());
    let keys = first_volume_keys(preview);
    let scope = storage_volume_visit(bp, f, ctx);
    if bp.is_steam_skin() {
        let labeled: Vec<_> = keys.iter().map(|(i, key)| (key.clone(), options[*i].1.clone())).collect();
        remember_storage_volume_labels(ctx, scope, &labeled, bp.settings.storage_volume_view.as_ref());
    }
    let (chosen, unavailable_notice) = presented_storage_volume_with_availability(bp, f, ctx, &keys, default, None);
    let Some((index, selected)) = chosen
        else {
            let value = unavailable_notice.map_or_else(
                || t!("Scanning…").into(),
                |notice| format!("{} · {}", notice.label, t!("Drive unavailable")),
            );
            out.push(Row::Info { label: t!("Storage volume").into(), value });
            return;
        };
    let selected_ro = mountinfo_line_is_read_only(&selected.mount.mount);
    if bp.is_steam_skin() {
        let tabs = keys.iter().map(|(i, key)| storage_details::VolumeTab {
            kind: entries[*i].mount_summary.kind,
            read_only: mountinfo_line_is_read_only(&key.mount.mount),
            key: key.clone(), title: options[*i].1.clone(), preferred: default == Some(*i),
            capacity: storage_details::volume_capacity_caption(&entries[*i])
                .unwrap_or_else(|| t!("Unknown").to_owned()),
        }).collect();
        out.push(Row::StorageTabs { tabs, selected: selected.clone() });
        if let Some(notice) = unavailable_notice {
            out.push(Row::Info {
                label: format!("{} · {}", t!("Storage volume"), t!("Drive unavailable")),
                value: format!("{} → {}", notice.label, options[*index].1),
            });
        }
        if selected_ro {
            out.push(Row::Info {
                label: t!("Storage volume").into(),
                value: t!("This drive is read-only").into(),
            });
        }
    } else {
        let mut caption = storage_details::volume_caption(&options[*index].1, &entries[*index]);
        if selected_ro {
            caption.push_str(" · ");
            caption.push_str(t!("Read-only"));
        }
        out.push(Row::Info { label: t!("Storage volume").into(), value: caption });
    }
    if !storage_details::entry_is_observed(&entries[*index]) {
        if bp.is_steam_skin() {
            out.push(Row::Info { label: t!("Storage volume").into(), value: t!("Scanning…").into() });
        }
        return;
    }
    let titles = storage_top_apps::VolumeTitles::current(&f.app.state, bp.is_steam_skin() && !f.app.demo);
    let projection = storage_details::CopyProjection::new(&entries[*index]);
    let played = storage_played_dates(bp, f, ctx, &projection, Some(selected), PlayedPhase::First);
    let cards = storage_details::append_first_observed_rows(out, ctx, selected, &entries[*index], bp.is_steam_skin(), titles, &played);
    publish_storage_first_cards(bp, f, ctx, cards, &played);
}

fn accounted_volume_title(label: &str, usage: Option<VolumeStorageUsage>, read_only: bool) -> String {
    let capacity = usage.and_then(storage_details::accounted_capacity_caption)
        .unwrap_or_else(|| t!("Unknown").to_owned());
    if read_only {
        format!("{label} · {capacity} · {}", t!("Read-only"))
    } else {
        format!("{label} · {capacity}")
    }
}

fn compat_storage_details_row(
    exact_key: Option<&storage_details::VolumeKey>,
    entry: &StorageEntry,
    drive_label: &str,
    scanning: bool,
) -> Row {
    if let Some(key) = exact_key {
        storage_details_entry_row_for(
            storage_details::ReadOnlyLibrarySelection::from_volume(key),
            entry,
            drive_label,
        )
    } else {
        Row::Info {
            label: format!("{} · {drive_label} · {}", t!("Library details"), entry.path.display()),
            value: if scanning { t!("Scanning…").into() } else { t!("Drive unavailable").into() },
        }
    }
}

pub(in crate::bigpicture) fn storage_drive_health_label() -> &'static str {
    t!("Drive health")
}

pub(in crate::bigpicture) fn storage_drive_health_row(
    mount: &hardware_info::StorageMountSummary,
    capacity: Option<local::storage_breakdown::VolumeCapacity>,
    refreshing: bool,
    locale: hardware_info::DisplayLocale,
) -> Row {
    let value = if refreshing {
        t!("Scanning…").into()
    } else {
        // The summary is descriptive. Its library-specific free-space
        // sentinel can be absent even on a verified co-volume secondary
        // root. Only the exact current capacity can prove zero available.
        let mut observed = mount.clone();
        let capacity = capacity.filter(|cap| cap.used().is_some());
        observed.total_bytes = capacity.map_or(0, |cap| cap.total);
        observed.available_bytes = capacity.map_or(0, |cap| cap.available);
        observed.format_drive_health_badge(locale)
    };
    Row::Info { label: storage_drive_health_label().into(), value }
}

fn append_storage_volume(
    out: &mut Vec<Row>, bp: &BigPicture, f: &Frame, ctx: &egui::Context, receipt: Instant,
    entries: &[StorageEntry], retained: Option<&RetainedVolume>,
) -> Option<(Instant, PathBuf)> {
    let readouts = if let Some(retained) = retained {
        retained.readouts.clone()
    } else { live_volume_readouts(ctx, receipt).unwrap_or_default() };
    let locale = hardware_info::DisplayLocale::current();
    let mut options: Vec<_> = entries.iter().map(|entry| drive_option(
        &entry.path, entry.verified_removable_mount.as_deref(), entry.mount_summary.kind, locale,
    )).collect();
    disambiguate_drive_labels(&mut options);
    let paths: Vec<_> = entries.iter().map(|e| e.path.clone()).collect();
    let view_key = Id::unique(STORAGE_VIEW);
    let def = bp.settings.storage_prefs.default_library_path.as_deref();
    let default = exact_storage_preference(entries, def);
    let indexed = retained.map_or_else(|| volume_keys(ctx, receipt, entries),
        |retained| paint_volume_keys(receipt, entries, &retained.identities, Some(&readouts)));
    // The non-tab presentation uses the same receipt and exact mount binding
    // for every caption and the selected breakdown, not a path lookup.
    let legacy_usage = |index| indexed_usage(&indexed, &readouts, receipt, index);
    let legacy_read_only = |index| indexed.iter().find(|(candidate, _)| *candidate == index)
        .is_some_and(|(_, key)| mountinfo_line_is_read_only(&key.mount.mount));
    let (index, key, compat_fallback) = if bp.is_steam_skin() {
        let scope = storage_volume_visit(bp, f, ctx);
        let labeled: Vec<_> = indexed.iter().map(|(i, key)| (key.clone(), options[*i].1.clone())).collect();
        remember_storage_volume_labels(ctx, scope, &labeled, bp.settings.storage_volume_view.as_ref());
        // A visible subset or retained preview cannot prove a missing mount.
        let completed = (retained.is_none() && indexed.len() == entries.len()
            && storage_notice_receipt_current(ctx, receipt)).then_some(receipt);
        let (chosen, unavailable_notice) =
            presented_storage_volume_with_availability(bp, f, ctx, &indexed, default, completed);
        let Some(chosen) = chosen else {
            let value = unavailable_notice.map_or_else(
                || if retained.is_some() { t!("Scanning…").into() } else { t!("Drive unavailable").into() },
                |notice| format!("{} · {}", notice.label, t!("Drive unavailable")),
            );
            out.push(Row::Info { label: t!("Storage volume").into(), value });
            if retained.is_some() {
                out.push(unavailable_install_drive(t!("Scanning…"), t!("Scanning…").into()));
            } else { append_default_install_drive(out, bp, f, ctx, receipt, entries, &options); }
            return None;
        };
        let tabs = indexed.iter().map(|(i, key)| {
            let entry = &entries[*i];
            let capacity = sampled_volume(&readouts, receipt, key)
                .and_then(storage_details::accounted_capacity_caption)
                .unwrap_or_else(|| t!("Unknown").to_owned());
            storage_details::VolumeTab {
                kind: entry.mount_summary.kind,
                read_only: mountinfo_line_is_read_only(&key.mount.mount),
                key: key.clone(), title: options[*i].1.clone(), capacity,
                preferred: default == Some(*i),
            }
        }).collect();
        out.push(Row::StorageTabs { tabs, selected: chosen.1.clone() });
        if let Some(notice) = unavailable_notice {
            out.push(Row::Info {
                label: format!("{} · {}", t!("Storage volume"), t!("Drive unavailable")),
                value: format!("{} → {}", notice.label, options[chosen.0].1),
            });
        }
        if mountinfo_line_is_read_only(&chosen.1.mount.mount) {
            out.push(Row::Info {
                label: t!("Storage volume").into(),
                value: t!("This drive is read-only").into(),
            });
        }
        (chosen.0, Some(chosen.1.clone()), None)
    } else {
        let current = ctx.data(|d| d.get_temp::<PathBuf>(view_key));
        let fallback_from = current.as_ref()
            .filter(|root| !paths.iter().any(|p| p == *root))
            .cloned();
        let chosen = current.as_ref().and_then(|root| paths.iter().position(|p| p == root))
            .or(default).unwrap_or(0);
        (chosen, None, fallback_from)
    };
    let entry = entries.get(index)?;
    let title = options[index].1.clone();
    let compat_key = if !bp.is_steam_skin() {
        let mut matches = indexed.iter().filter(|(candidate, _)| *candidate == index);
        matches.next().filter(|_| matches.next().is_none()).map(|(_, key)| key.clone())
    } else {
        None
    };
    if !bp.is_steam_skin() && entries.len() > 1 && retained.is_none() {
        let ids = paths.clone();
        let previews = options.iter().zip(entries).enumerate().map(|(i, ((_, label), volume))| (
            storage_details::entry_key(&volume.path),
            accounted_volume_title(label, legacy_usage(i), legacy_read_only(i)),
        )).collect::<Vec<_>>();
        out.push(choice("storage-volume", t!("Storage volume"), "",
            accounted_volume_title(&title, legacy_usage(index), legacy_read_only(index)),
            index == 0, index + 1 == paths.len(),
            keyed_menu_step(previews, Some(index), move |bp, f, ctx, change| {
                let next = change.index(ids.len(), index);
                // Selection is presentation only. Revalidate the actual publish
                // generation before consuming any deferred/dropdown action.
                let still_current = usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())
                    .is_some_and(|(at, observed)| at == receipt && observed.iter().any(|e| e.path == ids[next]));
                if still_current {
                    ctx.data_mut(|d| d.insert_temp(view_key, ids[next].clone()));
                    ctx.request_repaint();
                }
            })));
    } else if !bp.is_steam_skin() {
        out.push(Row::Info { label: t!("Storage volume").into(),
            value: accounted_volume_title(&title, legacy_usage(index), legacy_read_only(index)) });
    }
    if let Some(lost) = compat_fallback {
        out.push(Row::Info {
            label: format!("{} · {}", t!("Storage volume"), t!("Drive unavailable")),
            value: format!("{} → {title}", lost.display()),
        });
    }
    if compat_key.as_ref().is_some_and(|k| mountinfo_line_is_read_only(&k.mount.mount)) {
        out.push(Row::Info {
            label: t!("Storage volume").into(),
            value: t!("This drive is read-only").into(),
        });
    }
    let selected = key.as_ref().map_or_else(
        || storage_details::ReadOnlyLibrarySelection::from_visible_row(receipt, &entry.path),
        storage_details::ReadOnlyLibrarySelection::from_volume,
    );
    let media_owner = storage_media_owner(f);
    let sample = key.as_ref().or(compat_key.as_ref())
        .and_then(|key| sampled_volume_readout(&readouts, receipt, key));
    // Media navigation keeps its independent owner and legacy action proof.
    let (media, live_content) = if retained.is_none() && bp.is_steam_skin() {
        storage_media_rows_with_content(bp, f, ctx, &selected)
    } else { (Vec::new(), None) };
    let snapshot = sample.map_or(storage_details::VolumeSnapshot::Unavailable, |sample|
        storage_details::VolumeSnapshot::Accounted {
            receipt,
            entries,
            usage: sampled_volume_usage_for_owner(sample, media_owner, live_content.as_ref()),
            app_usage_complete: sample.app_usage_complete,
            runtimes: &sample.runtimes,
        });
    let titles = storage_top_apps::VolumeTitles::current(&f.app.state, bp.is_steam_skin() && !f.app.demo);
    let projection = storage_details::CopyProjection::new(entry);
    let played = storage_played_dates(bp, f, ctx, &projection, key.as_ref(),
        if retained.is_some() { PlayedPhase::Retained } else { PlayedPhase::Ready });
    let valid = storage_details::append_observed_rows_phase(out, ctx, &selected, snapshot,
        |copy| Act::InspectStorageCopy(copy.clone()), titles, retained.is_some(), &media, &played,
        Some(&projection), |row| storage_media_display_row(row, &selected, storage_media_owner(f)));
    if !valid {
        if retained.is_some() { out.push(unavailable_install_drive(t!("Scanning…"), t!("Scanning…").into())); }
        else { append_default_install_drive(out, bp, f, ctx, receipt, entries, &options); }
        return None;
    }
    let drive_label = entry.mount_summary.kind.label(locale);
    if bp.is_steam_skin() {
        publish_storage_copy_cards(bp, f, ctx, &projection, &selected, out, titles, &played);
        if retained.is_some() {
            for action in StorageMediaAction::BROWSE {
                out.push(Row::Info { label: action.label().into(), value: t!("Scanning…").into() });
            }
        }
    }
    if bp.is_steam_skin() {
        out.push(storage_details_entry_row_for(selected, entry, drive_label));
    } else {
        out.push(compat_storage_details_row(
            compat_key.as_ref().filter(|_| retained.is_none() && sample.is_some()),
            entry,
            drive_label,
            retained.is_some(),
        ));
    }
    if retained.is_some() {
        let value = if bp.settings.storage_prefs_loaded {
            install_drive_value::<InstallDriveIdentity>(&[], def, entries, &options)
        } else { t!("Scanning…").into() };
        out.push(unavailable_install_drive(t!("Scanning…"), value));
    } else { append_default_install_drive(out, bp, f, ctx, receipt, entries, &options); }

    if storage_job_active(ctx, EJECT_JOB) {
        out.push(Row::Info { label: t!("Eject removable drive").into(), value: t!("Ejecting…").into() });
    } else if retained.is_none() {
        append_eject_row(out, receipt, entry, drive_label);
    } else if entry.verified_removable_mount.is_some() {
        out.push(Row::Info { label: t!("Eject removable drive").into(), value: t!("Scanning…").into() });
    }
    out.push(storage_drive_health_row(&entry.mount_summary,
        sample.and_then(|row| row.usage.capacity), retained.is_some(), locale));
    let residue_complete = retained.is_none()
        && sample.is_some_and(|row| row.app_usage_complete && row.usage.categories.is_some());
    let residue = storage_details::ResidueReadout::from_entry(entry, residue_complete);
    out.push(Row::Info {
        label: t!("Orphaned shader & compatdata").into(),
        value: if retained.is_some() { t!("Scanning…").into() } else { residue.root_summary() },
    });
    Some((receipt, entry.path.clone()))
}

use storage_details::{StorageMediaAction, StorageMediaRow};

fn storage_media_owner(f: &Frame) -> Option<(u64, u64)> {
    let owner = crate::offline_ui::session_owner(&f.app.state)?;
    let login = f.app.state.launch_epoch;
    (!f.app.demo && login != 0).then_some((owner, login))
}

fn media_selection_observed(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    selected: &storage_details::ReadOnlyLibrarySelection, now: Instant) -> bool
{
    let Some((owner, login)) = storage_media_owner(f) else { return false; };
    let Some(key) = selected.volume() else { return false; };
    if !storage_details_scope(bp) || !f.app.local.libraries.contains(&key.root)
        || f.app.local.steam_root.as_os_str().is_empty()
        || now.checked_duration_since(key.receipt).is_none_or(|age| age > STORAGE_DETAILS_MAX_AGE)
    { return false; }
    let Some(state) = storage_probe_state(ctx) else { return false; };
    let mounts = storage_mounts(ctx, now, false);
    let scan = state.lock().unwrap_or_else(|e| e.into_inner());
    scan.scope.owner == owner && scan.scope.login == login
        && scan.scope.visit == bp.page_since.to_bits() && scan.scope.inventory_rev == f.app.local_rev
        && scan.scope.mounts == mounts && scan.ticket == key.receipt
        && matches!(&scan.phase, ProbePhase::Ready { identities, .. }
            if identities.get(&key.root) == Some(&key.mount))
        && bp.settings.storage_cache.as_ref().is_some_and(|(at, entries, _)|
            selected.resolve(Some(*at), entries, storage_entry_root).is_ok_and(storage_details::entry_is_observed))
}

#[cfg(target_os = "linux")]
fn storage_media_scope(f: &Frame, selected: &storage_details::ReadOnlyLibrarySelection)
    -> Option<crate::bigpicture::screens::media::StorageMediaScope>
{
    let (owner, login) = storage_media_owner(f)?;
    let key = selected.volume()?;
    Some(crate::bigpicture::screens::media::StorageMediaScope {
        owner, login, root: key.root.clone(), steam_root: f.app.local.steam_root.clone(),
        dev: key.mount.dev, inode: key.mount.inode, mount: key.mount.mount.clone(), receipt: key.receipt,
    })
}

#[cfg(target_os = "linux")]
fn storage_media_kind(action: StorageMediaAction) -> Option<crate::bigpicture::screens::media::StorageMediaKind> {
    use crate::bigpicture::screens::media::StorageMediaKind as K;
    Some(match action {
        StorageMediaAction::Screenshots => K::Screenshots,
        StorageMediaAction::Recordings => K::Recordings,
        StorageMediaAction::Background => K::Background,
        StorageMediaAction::RecordingSettings => return None,
    })
}

// Passive on both root and selected-copy Details. The normal root row reader
// determines browsing; asking whether two classifications align never starts
// a scan, reads a directory, or grants permission.
fn passive_storage_media_content(
    f: &Frame, ctx: &egui::Context, selected: &storage_details::ReadOnlyLibrarySelection, now: Instant,
) -> Option<Arc<StorageMediaContent>> {
    #[cfg(target_os = "linux")]
    { crate::bigpicture::screens::media::cached_storage_media_content(ctx, &storage_media_scope(f, selected)?, now) }
    #[cfg(not(target_os = "linux"))]
    { let _ = (f, ctx, selected, now); None }
}

fn storage_media_rows(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    selected: &storage_details::ReadOnlyLibrarySelection) -> Vec<StorageMediaRow>
{
    storage_media_rows_with_content(bp, f, ctx, selected).0
}

fn storage_media_rows_with_content(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    selected: &storage_details::ReadOnlyLibrarySelection) -> (Vec<StorageMediaRow>, Option<Arc<StorageMediaContent>>)
{
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut live_content = None;
    let available = media_selection_observed(bp, f, ctx, selected, Instant::now());
    let unavailable = if available { t!("Unavailable") } else { t!("Storage changed") };
    let mut rows = StorageMediaAction::BROWSE.into_iter().map(|action|
        storage_details::storage_media_row(action, &[], false, unavailable)).collect::<Vec<_>>();
    #[cfg(target_os = "linux")]
    if available && let Some(scope) = storage_media_scope(f, selected) {
        use crate::bigpicture::screens::media::{StorageMediaKind as K, StorageMediaState,
            storage_media_snapshot};
        let (quantities, states, content) = storage_media_snapshot(ctx, &scope);
        live_content = content;
        let quantities = quantities.into_iter()
            .map(|(kind, count, bytes)| {
                let action = match kind {
                    K::Screenshots => StorageMediaAction::Screenshots,
                    K::Recordings => StorageMediaAction::Recordings,
                    K::Background => StorageMediaAction::Background,
                };
                (action, count, bytes)
            }).collect::<Vec<_>>();
        for row in &mut rows {
            let Some(kind) = storage_media_kind(row.action) else { continue; };
            let state = states[match kind { K::Screenshots => 0, K::Recordings => 1, K::Background => 2 }];
            let reason = match state {
                StorageMediaState::Scanning => t!("Scanning…"),
                StorageMediaState::Busy => t!("Recording or saving…"),
                StorageMediaState::NoAuthorizedContent => t!("No authorized review content"),
                StorageMediaState::Unavailable | StorageMediaState::Ready => t!("Unavailable"),
            };
            let observed = if state == StorageMediaState::Ready { quantities.as_slice() } else { &[] };
            *row = storage_details::storage_media_row(row.action, observed, state == StorageMediaState::Ready, reason);
            // For these two indexed kinds this specifically means that the
            // directory is absent or on a different mount. Keep browse disabled.
            if state == StorageMediaState::NoAuthorizedContent && kind != K::Background {
                row.measured = Some((0, 0));
            }
        }
    }
    rows.push(storage_details::storage_media_row(StorageMediaAction::RecordingSettings, &[],
        available, if available { "" } else { unavailable }));
    (rows, live_content)
}

pub(super) fn storage_media_display_row(row: &StorageMediaRow,
    selected: &storage_details::ReadOnlyLibrarySelection, origin: Option<(u64, u64)>) -> Row
{
    if !row.enabled {
        return Row::Info { label: row.action.label().into(), value: row.value() };
    }
    let action = row.action;
    let selection = selected.clone();
    let value = row.value();
    let label = if value.is_empty() { action.label().to_owned() }
        else { format!("{} · {value}", action.label()) };
    Row::Button {
        key: action.row_key(selected), icon: icons::CAMERA, label, danger: false, checked: false,
        act: act(move |bp, f, ctx| {
            if origin.is_some() && storage_media_owner(f) == origin {
                activate_storage_media(bp, f, ctx, &selection, action, false);
            }
        }),
    }
}

#[derive(Clone)]
struct StorageMediaReturn {
    owner: u64,
    login: u64,
    steam_root: PathBuf,
    volume: storage_details::VolumeKey,
    action: StorageMediaAction,
    detail: bool,
    parent: Option<StorageDetailParent>,
    stack: Vec<Page>,
    tab: Tab,
    opened_visit: u64,
    returned: Option<(u64, Instant)>,
    pos: f32,
    target: f32,
}

fn direct_storage_media_return(
    origin: &[Page], current: &[Page], opened_visit: u64, current_visit: u64, slide: f32,
) -> bool {
    origin == current && current.last() == Some(&Page::Settings)
        && current_visit == opened_visit.wrapping_add(1) && slide < 0.0
}

fn storage_media_return_id(ctx: &egui::Context) -> Id {
    Id::unique(("w34-storage-media-return", ctx.viewport_id()))
}

fn store_storage_media_return(ctx: &egui::Context, saved: StorageMediaReturn) {
    let key = storage_media_return_id(ctx);
    ctx.data_mut(|data| data.insert_temp(key, saved));
}

#[test]
fn w50_storage_media_return_real_context_store_uses_current_viewport() {
    let ctx = egui::Context::default();
    let id = storage_media_return_id(&ctx);
    let other = Id::unique(("w34-storage-media-return", egui::ViewportId::from_hash_of("w50-media-other")));
    let volume = test_volume_key("/fixture/volume", 7, Instant::now());
    let saved = StorageMediaReturn { owner: 9, login: 3, steam_root: PathBuf::from("/fixture/steam"),
        volume: volume.clone(), action: StorageMediaAction::RecordingSettings, detail: false, parent: None,
        stack: vec![Page::Settings], tab: Tab::Home, opened_visit: 11, returned: None, pos: 4.0, target: 8.0 };
    store_storage_media_return(&ctx, saved);
    assert!(ctx.data(|data| data.get_temp::<StorageMediaReturn>(other)).is_none());
    let found = ctx.data(|data| data.get_temp::<StorageMediaReturn>(id)).unwrap();
    assert_eq!((found.owner, found.login, found.opened_visit), (9, 3, 11));
    assert_eq!(found.volume, volume);
    assert_eq!(found.action, StorageMediaAction::RecordingSettings);
    assert!(found.returned.is_none());
    assert_eq!((found.pos, found.target), (4.0, 8.0));
    ctx.data_mut(|data| data.remove::<StorageMediaReturn>(id));
    assert!(ctx.data(|data| data.get_temp::<StorageMediaReturn>(id)).is_none());
}

fn activate_storage_media(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    selected: &storage_details::ReadOnlyLibrarySelection, action: StorageMediaAction, detail: bool) -> bool
{
    if ctx.will_discard() || ctx.current_pass_index() != 0 || !crate::bigpicture::handoff::focused(ctx)
        || bp.pin_modal_open() || settings_dropdown_visible(bp)
        || !storage_details_scope(bp) || !storage_selection_is_live(bp, f, ctx, selected)
        || !media_selection_observed(bp, f, ctx, selected, Instant::now())
        || !storage_media_rows(bp, f, ctx, selected).iter().any(|row| row.action == action && row.enabled)
    { return false; }
    let Some((owner, login)) = storage_media_owner(f) else { return false; };
    let Some(volume) = selected.volume().cloned() else { return false; };
    let parent = bp.settings.storage_detail_parent.clone();
    if detail {
        if !parent.as_ref().is_some_and(|p| p.copy.is_none() && p.selected == *selected) { return false; }
    } else {
        let Some((receipt, entries)) = usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())
            else { return false; };
        let keys = volume_keys(ctx, receipt, entries);
        let default = exact_storage_preference(entries, bp.settings.storage_prefs.default_library_path.as_deref());
        if parent.is_some() || choose_volume(&keys, bp.settings.storage_volume_view.as_ref(), default)
            .is_none_or(|(_, key)| *key != volume) { return false; }
    }
    // Recheck the real inode/device and covering mount immediately before navigation.
    if !storage_exact_volume_current(ctx, &volume) { return false; }
    let (pos, target) = { let scroll = bp.scroller(if detail { "storage-details" } else { "rows" });
        (scroll.pos, scroll.target) };
    let stack = bp.stack.clone();
    let tab = bp.tab;
    let depth = stack.len();
    bp.focus.take_press();
    let opened = if action == StorageMediaAction::RecordingSettings {
        bp.open(Page::Settings, f.now);
        let opened = bp.stack.len() == depth + 1 && bp.page() == Page::Settings;
        if opened { bp.settings.open_at(GAME_RECORDING); }
        opened
    } else {
        #[cfg(target_os = "linux")]
        { storage_media_scope(f, selected).zip(storage_media_kind(action)).is_some_and(|(scope, kind)|
            crate::bigpicture::screens::media::open_storage_media(bp, f, ctx, &scope, kind)) }
        #[cfg(not(target_os = "linux"))]
        { false }
    };
    if !opened { return false; }
    bp.settings.storage_detail_parent = None;
    let saved = StorageMediaReturn { owner, login, steam_root: f.app.local.steam_root.clone(), volume,
        action, detail, parent, stack, tab, opened_visit: bp.page_focus_epoch, returned: None, pos, target };
    store_storage_media_return(ctx, saved);
    ctx.request_repaint();
    true
}

/// Only a real Back to the original Settings parent can arm a restoration.
/// Re-scan the selected instance and obtain a fresh receipt; never re-use the
/// old media action/ticket or fall through to a replacement disk/account.
pub(super) fn restore_storage_media_visit(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) {
    let id = storage_media_return_id(ctx);
    let Some(mut saved) = ctx.data(|data| data.get_temp::<StorageMediaReturn>(id)) else { return; };
    let discard = || ctx.data_mut(|data| data.remove::<StorageMediaReturn>(id));
    if storage_media_owner(f) != Some((saved.owner, saved.login))
        || f.app.local.steam_root != saved.steam_root || bp.tab != saved.tab
    { discard(); return; }
    if saved.returned.is_none() {
        if bp.stack.len() > saved.stack.len() && bp.stack.starts_with(&saved.stack) { return; }
        if !direct_storage_media_return(&saved.stack, &bp.stack, saved.opened_visit, bp.page_focus_epoch, bp.slide)
        { discard(); return; }
        bp.settings.open_at(STORAGE);
        bp.settings.storage_volume_view = Some(saved.volume.clone());
        remember_storage_volume_intent(ctx, storage_volume_visit(bp, f, ctx), &saved.volume);
        bp.focus.current = Some(nav_id(STORAGE));
        saved.returned = Some((bp.page_focus_epoch, Instant::now()));
        ctx.data_mut(|data| data.insert_temp(id, saved.clone()));
        ctx.request_repaint();
        return;
    }
    let (visit, started) = saved.returned.unwrap();
    if bp.stack != saved.stack || bp.page_focus_epoch != visit || bp.settings.section != STORAGE
        || !storage_details_scope(bp)
    { discard(); return; }
    let timeout = Instant::now().saturating_duration_since(started) > SCAN_TIMEOUT + STORAGE_DETAILS_MAX_AGE;
    let Some((receipt, entries)) = usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())
        else { if timeout { discard(); } return; };
    let Some((_, key)) = volume_keys(ctx, receipt, entries).into_iter().find(|(_, key)| key.same_instance(&saved.volume))
        else { discard(); return; };
    if bp.settings.storage_volume_view.as_ref().is_none_or(|view| !view.same_instance(&saved.volume)) {
        discard(); return;
    }
    let selected = storage_details::ReadOnlyLibrarySelection::from_volume(&key);
    let enabled = storage_media_rows(bp, f, ctx, &selected).iter().any(|row| row.action == saved.action && row.enabled);
    if !enabled && !timeout {
        ctx.request_repaint_after(Duration::from_millis(250));
        return;
    }
    discard();
    bp.focus.take_press();
    bp.settings.storage_volume_view = Some(key);
    let row = if saved.detail && enabled
        && enter_storage_details(bp, &f.app.local.libraries, Instant::now(), selected.clone())
    {
        // The child is a new receipt; retain the original root's parent scroll.
        if let (Some(previous), Some(current)) = (saved.parent.as_ref(), bp.settings.storage_detail_parent.as_mut()) {
            current.row_index = previous.row_index;
            current.pos = previous.pos;
            current.target = previous.target;
        }
        let row = saved.action.detail_id(&selected);
        bp.settings.storage_transition_focus = Some((row, None));
        row
    } else if enabled {
        saved.action.root_id(&selected)
    } else {
        selected.row_id()
    };
    let reopened_detail = bp.settings.storage_detail_parent.is_some();
    let (pos, target) = if saved.detail && !reopened_detail {
        saved.parent.as_ref().map_or((0.0, 0.0), |parent| (parent.pos, parent.target))
    } else { (saved.pos, saved.target) };
    let scroll = bp.scroller(if reopened_detail { "storage-details" } else { "rows" });
    if pos.is_finite() && target.is_finite() {
        scroll.pos = pos.max(0.0);
        scroll.target = target.max(0.0);
    }
    bp.focus.redirect_direction(row);
    bp.settings.last_focus = Some(row);
    bp.settings.rows_paused = None;
    ctx.request_repaint();
}

#[test]
fn w34_storage_media_back_requires_actual_parent_and_fresh_visit() {
    let origin = [Page::Game(42), Page::Settings];
    assert!(direct_storage_media_return(&origin, &origin, 11, 12, -1.0));
    assert!(!direct_storage_media_return(&origin, &[Page::Game(43), Page::Settings], 11, 12, -1.0));
    assert!(!direct_storage_media_return(&origin, &origin, 11, 12, 1.0));
    assert!(!direct_storage_media_return(&origin, &origin, 11, 13, -1.0));
    assert!(!direct_storage_media_return(&origin, &[Page::Game(42), Page::Settings, Page::Settings], 11, 12, -1.0));
}

#[test]
fn w34_storage_media_mount_receipt_and_same_login_scope_are_not_an_ordinal() {
    let now = Instant::now();
    let original = test_volume_key("/fixture/card", 7, now);
    let fresh = test_volume_key("/fixture/card", 7, now + Duration::from_millis(1));
    let replaced = test_volume_key("/fixture/card", 8, now + Duration::from_millis(1));
    assert!(original.same_instance(&fresh));
    assert_ne!(original, fresh);
    assert!(!original.same_instance(&replaced));
    let old = storage_details::ReadOnlyLibrarySelection::from_volume(&original);
    let next = storage_details::ReadOnlyLibrarySelection::from_volume(&fresh);
    assert_ne!(StorageMediaAction::Screenshots.root_id(&old), StorageMediaAction::Screenshots.root_id(&next));
    let scope = ScanScope { visit: 1, owner: 7, login: 9, session_owner: Some(7), demo: false, inventory_rev: 1, libraries: vec![], mounts: None };
    assert!(!same_receipt_scope(&scope, &ScanScope { login: 10, ..scope.clone() }, now, now));
    assert!(!same_receipt_scope(&scope, &ScanScope { owner: 8, ..scope.clone() }, now, now));
}

fn volume_keys(ctx: &egui::Context, receipt: Instant, entries: &[StorageEntry])
    -> Vec<(usize, storage_details::VolumeKey)>
{
    let Some(state) = storage_probe_state(ctx) else { return Vec::new() };
    let scan = state.lock().unwrap_or_else(|err| err.into_inner());
    if scan.ticket != receipt { return Vec::new(); }
    let ProbePhase::Ready { identities, readouts, .. } = &scan.phase else { return Vec::new() };
    paint_volume_keys(receipt, entries, identities, Some(readouts))
}

fn live_volume_readouts(ctx: &egui::Context, receipt: Instant) -> Option<VolumeReadouts> {
    let state = storage_probe_state(ctx)?;
    let scan = state.lock().unwrap_or_else(|err| err.into_inner());
    let ProbePhase::Ready { readouts, .. } = &scan.phase else { return None; };
    (scan.ticket == receipt).then(|| readouts.clone())
}

#[cfg(test)]
fn volume_keys_from_identities(receipt: Instant, entries: &[StorageEntry], identities: &VolumeIdentities)
    -> Vec<(usize, storage_details::VolumeKey)>
{
    paint_volume_keys(receipt, entries, identities, None)
}

fn indexed_usage(
    keys: &[(usize, storage_details::VolumeKey)], readouts: &VolumeReadouts, receipt: Instant, index: usize,
) -> Option<VolumeStorageUsage> {
    let (_, key) = keys.iter().find(|(candidate, _)| *candidate == index)?;
    sampled_volume(readouts, receipt, key)
}

// This includes paint-only roots. Action handlers must still require the
// legacy per-root proof and must never use membership in this list alone.
fn paint_volume_keys(
    receipt: Instant, entries: &[StorageEntry], identities: &VolumeIdentities,
    readouts: Option<&VolumeReadouts>,
) -> Vec<(usize, storage_details::VolumeKey)> {
    let mut counts = std::collections::BTreeMap::new();
    for entry in entries {
        *counts.entry(entry.path.as_path()).or_insert(0usize) += 1;
    }
    let mut keys: Vec<_> = entries.iter().enumerate().filter_map(|(index, entry)| {
        let root = entry.path.as_path();
        if counts.get(root) != Some(&1) { return None; }
        let key = storage_details::VolumeKey {
            root: entry.path.clone(), mount: identities.get(root)?.clone(), receipt,
        };
        let visible = match readouts {
            Some(readouts) => sampled_volume(readouts, receipt, &key).is_some(),
            None => storage_details::entry_is_observed(entry),
        };
        visible.then_some((index, key))
    }).collect();
    order_steam_volume_keys(&mut keys, entries);
    keys
}

fn choose_volume<'a>(
    keys: &'a [(usize, storage_details::VolumeKey)],
    current: Option<&storage_details::VolumeKey>,
    default: Option<usize>,
) -> Option<&'a (usize, storage_details::VolumeKey)> {
    current.and_then(|current| keys.iter().find(|(_, key)| key.same_instance(current)))
        .or_else(|| default.and_then(|index| keys.iter().find(|(i, _)| *i == index)))
        .or_else(|| keys.first())
}

fn storage_volume_visit(bp: &BigPicture, f: &Frame, ctx: &egui::Context)
    -> storage_details::StorageRootFocusScope
{
    storage_details::StorageRootFocusScope {
        visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(),
        owner: crate::offline_ui::session_owner(&f.app.state),
        login: f.app.state.launch_epoch, connection: f.app.state.connection_attempt,
        viewport: ctx.viewport_id(),
    }
}

fn storage_volume_intent_id(scope: storage_details::StorageRootFocusScope) -> Id {
    Id::unique(("w52-storage-volume-intent", scope.viewport))
}

fn remember_storage_volume_intent(
    ctx: &egui::Context, scope: storage_details::StorageRootFocusScope,
    key: &storage_details::VolumeKey,
) {
    ctx.data_mut(|data| data.insert_temp(storage_volume_intent_id(scope), (scope, key.clone())));
}

fn storage_volume_intent(ctx: &egui::Context, scope: storage_details::StorageRootFocusScope)
    -> Option<storage_details::VolumeKey>
{
    ctx.data(|data| data.get_temp::<(storage_details::StorageRootFocusScope, storage_details::VolumeKey)>(
        storage_volume_intent_id(scope)))
        .filter(|(observed, _)| *observed == scope).map(|(_, key)| key)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct StorageVolumeUnavailableNotice {
    scope: storage_details::StorageRootFocusScope,
    origin: storage_details::VolumeKey,
    label: String,
}

fn storage_volume_unavailable_id(scope: storage_details::StorageRootFocusScope) -> Id {
    Id::unique(("w53-storage-volume-unavailable", scope.viewport))
}

fn remember_storage_volume_unavailable(
    ctx: &egui::Context,
    scope: storage_details::StorageRootFocusScope,
    origin: &storage_details::VolumeKey,
    label: String,
) {
    ctx.data_mut(|data| data.insert_temp(
        storage_volume_unavailable_id(scope),
        StorageVolumeUnavailableNotice { scope, origin: origin.clone(), label },
    ));
}

fn storage_volume_unavailable(
    ctx: &egui::Context,
    scope: storage_details::StorageRootFocusScope,
) -> Option<StorageVolumeUnavailableNotice> {
    ctx.data(|data| data.get_temp::<StorageVolumeUnavailableNotice>(storage_volume_unavailable_id(scope)))
        .filter(|notice| notice.scope == scope)
}

fn clear_storage_volume_unavailable(
    ctx: &egui::Context,
    scope: storage_details::StorageRootFocusScope,
) {
    ctx.data_mut(|data| data.remove::<StorageVolumeUnavailableNotice>(storage_volume_unavailable_id(scope)));
}

fn storage_volume_label_id(scope: storage_details::StorageRootFocusScope) -> Id {
    Id::unique(("w53-storage-volume-labels", scope.viewport))
}

// A pathname can be reused by a different mount. Remember the label of
// the exact presented instance, and only keep this visit's current labels
// plus an actually painted/explicitly requested/unavailable predecessor.
type StorageVolumeLabels=(storage_details::StorageRootFocusScope, Vec<(storage_details::VolumeKey,String)>);
fn remember_storage_volume_labels(
    ctx: &egui::Context,
    scope: storage_details::StorageRootFocusScope,
    entries: &[(storage_details::VolumeKey, String)],
    painted: Option<&storage_details::VolumeKey>,
) {
    let mut labels = if painted.is_some() {
        ctx.data(|data| data.get_temp::<StorageVolumeLabels>(storage_volume_label_id(scope)))
            .filter(|(saved, _)| *saved == scope).map(|(_, labels)| labels).unwrap_or_default()
    } else { Vec::new() };
    let intent = painted.and_then(|_| storage_volume_intent(ctx, scope));
    let notice = painted.and_then(|_| storage_volume_unavailable(ctx, scope));
    labels.retain(|(old, _)| entries.iter().any(|(key, _)| key.same_instance(old))
        || painted.is_some_and(|key| key.same_instance(old))
        || intent.as_ref().is_some_and(|key| key.same_instance(old))
        || notice.as_ref().is_some_and(|notice| notice.origin.same_instance(old)));
    for (key, label) in entries {
        if let Some(existing) = labels.iter_mut().find(|(old, _)| old.same_instance(key)) {
            *existing = (key.clone(), label.clone());
        } else {
            labels.push((key.clone(), label.clone()));
        }
    }
    ctx.data_mut(|data| data.insert_temp(storage_volume_label_id(scope), (scope, labels)));
}

fn remembered_storage_volume_label(
    ctx: &egui::Context,
    scope: storage_details::StorageRootFocusScope,
    key: &storage_details::VolumeKey,
) -> Option<String> {
    // A stale host view or a namesake replacement must not create a label,
    // especially across owner/visit changes. Only previously observed labels.
    let (_, labels) = ctx.data(|data| data.get_temp::<StorageVolumeLabels>(storage_volume_label_id(scope)))
        .filter(|(saved, _)| *saved == scope)?;
    let mut matches = labels.into_iter().filter(|(prior, _)| prior.same_instance(key));
    let (_, label) = matches.next()?;
    matches.next().is_none().then_some(label)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PresentedStorageVolume<'a> {
    chosen: Option<&'a (usize, storage_details::VolumeKey)>,
    // Presentation-only fallback origin within the same visit when a selected
    // volume disappears or is replaced by a different mount at the same path.
    unavailable_origin: Option<storage_details::VolumeKey>,
}

// The host remembers every painted tab, including a scan-only fallback.
// That is continuity, not a user override of the configured default.
// A manual tab or a verified Back restores only its exact mount instance.
fn resolve_presented_storage_volume<'a>(
    keys: &'a [(usize, storage_details::VolumeKey)],
    intent: Option<&storage_details::VolumeKey>, preferred: Option<usize>,
    painted: Option<&storage_details::VolumeKey>,
) -> PresentedStorageVolume<'a> {
    let exact = |expected: &storage_details::VolumeKey| {
        let mut same = keys.iter().filter(|(_, key)| key.same_instance(expected));
        same.next().filter(|_| same.next().is_none())
    };
    let unavailable_origin = match intent {
        Some(expected) if exact(expected).is_none() => Some(expected.clone()),
        None => painted.filter(|prev| exact(prev).is_none()).cloned(),
        _ => None,
    };
    let chosen = intent.and_then(exact)
        .or_else(|| preferred.and_then(|index| keys.iter().find(|(i, _)| *i == index)))
        .or_else(|| painted.and_then(exact))
        .or_else(|| keys.first());
    PresentedStorageVolume { chosen, unavailable_origin }
}

#[cfg(test)]
fn choose_presented_storage_volume<'a>(
    keys: &'a [(usize, storage_details::VolumeKey)],
    intent: Option<&storage_details::VolumeKey>, preferred: Option<usize>,
    painted: Option<&storage_details::VolumeKey>,
) -> Option<&'a (usize, storage_details::VolumeKey)> {
    resolve_presented_storage_volume(keys, intent, preferred, painted).chosen
}

// This is only a read of the probe already accepted during storage_rows;
// do not refresh mountinfo, start a probe or infer authority from a path.
fn storage_notice_ticket_matches(phase:&ProbePhase,ticket:Instant,receipt:Instant)->bool{
    matches!(phase,ProbePhase::Ready{..}) && ticket==receipt
}

fn storage_notice_receipt_current(ctx: &egui::Context, receipt: Instant) -> bool {
    storage_probe_state(ctx).is_some_and(|probe| {
        let scan = probe.lock().unwrap_or_else(|e| e.into_inner());
        storage_notice_ticket_matches(&scan.phase,scan.ticket,receipt)
    })
}

fn empty_storage_notice_row(notice:&StorageVolumeUnavailableNotice)->Row {
    Row::Info { label: t!("Storage volume").into(),
        value: format!("{} · {}", notice.label, t!("Drive unavailable")) }
}

fn append_confirmed_empty_volume_notice(
    out:&mut Vec<Row>, bp:&BigPicture, f:&Frame, ctx:&egui::Context,
) {
    if !bp.is_steam_skin() {return;}
    let Some((receipt,entries))=usable_storage_cache(&bp.settings,&f.app.local.libraries,Instant::now())
        else{return;};
    if !entries.is_empty() || !storage_notice_receipt_current(ctx,receipt){return;}
    // Same decision as a populated settled receipt, but with no fallback
    // tab whatsoever. The original Library folders/None found row stays.
    let (_,notice)=presented_storage_volume_with_availability(bp,f,ctx,&[],None,Some(receipt));
    if let Some(notice)=notice {out.push(empty_storage_notice_row(&notice));}
}

// Exact passive row identity for its real Storage renderer. A text match
// alone cannot convert a cold/failing/retained scan, or another visit, into
// a last-volume notice.
pub(super) fn confirmed_empty_volume_notice_matches(
    bp:&BigPicture, f:&Frame, ctx:&egui::Context, label:&str, value:&str,
)->bool {
    if !bp.is_steam_skin() || label!=t!("Storage volume"){return false;}
    let Some((receipt,entries))=usable_storage_cache(&bp.settings,&f.app.local.libraries,Instant::now()) else{return false;};
    if !entries.is_empty() || !storage_notice_receipt_current(ctx,receipt){return false;}
    let Some(notice)=storage_volume_unavailable(ctx,storage_volume_visit(bp,f,ctx)) else{return false;};
    if receipt<=notice.origin.receipt{return false;}
    matches!(empty_storage_notice_row(&notice),Row::Info{label:expected_label,value:expected_value}
        if label==expected_label.as_str() && value==expected_value.as_str())
}

fn presented_storage_volume_with_availability<'a>(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    keys: &'a [(usize, storage_details::VolumeKey)], preferred: Option<usize>,
    completed_receipt: Option<Instant>,
) -> (Option<&'a (usize, storage_details::VolumeKey)>, Option<StorageVolumeUnavailableNotice>) {
    let painted = bp.settings.storage_volume_view.as_ref();
    if !bp.is_steam_skin() {
        return (choose_volume(keys, painted, preferred), None);
    }
    let scope = storage_volume_visit(bp, f, ctx);
    // Keep the existing read-only copy/detail return on its mount while its
    // origin is still pending. The exact receipt and copy checks remain.
    let returning = bp.settings.storage_copy_return.as_ref()
        .filter(|origin| origin.matches(scope))
        .and_then(|origin| origin.returning_volume());
    storage_volume_availability_in_visit(ctx,scope,keys,preferred,painted,returning,completed_receipt)
}

fn storage_volume_availability_in_visit<'a>(
    ctx:&egui::Context, scope:storage_details::StorageRootFocusScope,
    keys:&'a [(usize,storage_details::VolumeKey)], preferred:Option<usize>,
    painted:Option<&storage_details::VolumeKey>, returning:Option<&storage_details::VolumeKey>,
    completed_receipt:Option<Instant>,
)->(Option<&'a (usize,storage_details::VolumeKey)>,Option<StorageVolumeUnavailableNotice>){
    // Opening a new section clears its host view, even for the same page.
    let intent = if painted.is_some() {
        storage_volume_intent(ctx, scope)
    } else {
        ctx.data_mut(|data| data.remove::<(storage_details::StorageRootFocusScope, storage_details::VolumeKey)>(
            storage_volume_intent_id(scope)));
        clear_storage_volume_unavailable(ctx, scope);
        if keys.is_empty() && returning.is_none(){
            ctx.data_mut(|data|data.remove::<StorageVolumeLabels>(storage_volume_label_id(scope)));
        }
        None
    };
    let decision=resolve_presented_storage_volume(keys,returning.or(intent.as_ref()),preferred,painted);
    // Preview/retained/incomplete and failed scans do not prove an absence
    // or a recovery. Hide any old notice until another complete receipt.
    let Some(receipt)=completed_receipt.filter(|receipt|keys.iter().all(|(_,key)|
        key.receipt==*receipt && keys.iter().filter(|(_,other)|other.same_instance(key)).count()==1))
        else{return (decision.chosen,None);};
    let existing=storage_volume_unavailable(ctx,scope);
    if let Some(lost)=decision.unavailable_origin.filter(|key|receipt>key.receipt) {
        let label=remembered_storage_volume_label(ctx,scope,&lost)
            .or_else(||existing.as_ref().filter(|notice|notice.origin.same_instance(&lost)).map(|notice|notice.label.clone()));
        if let Some(label)=label {
            remember_storage_volume_unavailable(ctx,scope,&lost,label.clone());
            return (decision.chosen,Some(StorageVolumeUnavailableNotice{scope,origin:lost,label}));
        }
    }
    let notice=existing.and_then(|notice|{
        let returned=keys.iter().filter(|(_,key)|key.same_instance(&notice.origin)).count()==1;
        if returned {
            clear_storage_volume_unavailable(ctx,scope);
            None
        }else if receipt>notice.origin.receipt{Some(notice)}else{None}
    });
    (decision.chosen,notice)
}

#[cfg(test)]
fn test_volume_key(root: &str, instance: u64, receipt: Instant) -> storage_details::VolumeKey {
    let root = PathBuf::from(root);
    storage_details::VolumeKey { mount: storage_details::MountInstance {
        canonical: root.clone(), dev: 1, inode: instance, mount: format!("{instance} mount"),
    }, root, receipt }
}

#[test]
fn w15_storage_tabs_single_empty_and_same_label_roots_never_use_an_ordinal_as_identity() {
    let receipt = Instant::now();
    let next = receipt + Duration::from_millis(1);
    let a = test_volume_key("/card-one/Games", 20, receipt);
    let b = test_volume_key("/card-two/Games", 21, receipt);
    assert!(choose_volume(&[], Some(&b), Some(1)).is_none());
    assert_eq!(choose_volume(&[(0, a.clone())], None, None).map(|(_, key)| key.clone()), Some(a.clone()));
    assert_ne!(a.tab_id(), b.tab_id());
    let reobserved = test_volume_key("/card-two/Games", 21, next);
    assert_ne!(b.tab_id(), reobserved.tab_id());
    let same = [(0, a.clone()), (1, reobserved.clone())];
    assert_eq!(choose_volume(&same, Some(&b), Some(0)).map(|(_, key)| key), Some(&reobserved));
    let replaced = test_volume_key("/card-two/Games", 99, next);
    let remount = [(0, a.clone()), (1, replaced)];
    assert_eq!(choose_volume(&remount, Some(&b), Some(0)).map(|(_, key)| key), Some(&a));
    assert!(!b.same_instance(&remount[1].1));
}

#[test]
fn w52_storage_ready_restores_preferred_after_preview_and_hotplug() {
    let at = Instant::now();
    let complete = at + Duration::from_millis(10);
    let first = test_volume_key("/fixture/internal", 11, at);
    let internal = test_volume_key("/fixture/internal", 11, complete);
    let preferred = test_volume_key("/fixture/card", 21, complete);
    let preview = [(0, first.clone())];
    let both = [(0, internal.clone()), (1, preferred.clone())];

    assert_eq!(choose_presented_storage_volume(&preview, None, None, None), Some(&preview[0]));
    let upgraded = resolve_presented_storage_volume(&both, None, Some(1), Some(&first));
    assert_eq!(upgraded.chosen, Some(&both[1]));
    assert!(upgraded.unavailable_origin.is_none(), "preview fallback upgrade is not an unavailable drive");
    assert_eq!(choose_presented_storage_volume(&both, Some(&first), Some(1), Some(&first)), Some(&both[0]));

    let unplugged = [(0, internal.clone())];
    let fallback = resolve_presented_storage_volume(&unplugged, None, None, Some(&preferred));
    assert_eq!(fallback.chosen, Some(&unplugged[0]), "remaining drive A stays browsable when B disappears");
    assert_eq!(fallback.unavailable_origin, Some(preferred.clone()), "fallback preserves unavailable B origin");
    let last=resolve_presented_storage_volume(&[],None,None,Some(&preferred));
    assert!(last.chosen.is_none(),"settled last loss cannot invent any fallback tab");
    assert_eq!(last.unavailable_origin,Some(preferred.clone()));
    let replacement = test_volume_key("/fixture/card", 22, complete);
    let returned = [(7, internal.clone()), (3, replacement.clone())];
    assert_eq!(choose_presented_storage_volume(&returned, None, Some(3), Some(&first)), Some(&returned[1]));
    // A same-path replacement is not a manual override of a different default,
    // and never silently satisfies the old mount's intent or action ticket.
    let replaced_pick = resolve_presented_storage_volume(&returned, Some(&preferred), Some(7), Some(&first));
    assert_eq!(replaced_pick.chosen, Some(&returned[0]));
    assert_eq!(replaced_pick.unavailable_origin, Some(preferred.clone()));
    assert!(!replacement.same_instance(&preferred));
    assert!(!selected_volume_matches(&returned, Some(&preferred), Some(7), &preferred));
    assert!(!selected_volume_matches(&returned, Some(&preferred), Some(7), &replacement));

    // Only a verified exact mountinfo record proves read-only; missing write
    // proof, rw mounts, and malformed/non-Linux mount strings never fake ro.
    let ro_mount = "42 1 8:1 / /run/media/card ro,nosuid,nodev - ext4 /dev/sda1 rw,relatime";
    let sb_ro_mount = "43 1 8:2 / /run/media/card2 rw,nosuid,nodev - ext4 /dev/sda2 ro,errors=remount-ro";
    let rw_mount = "44 1 8:3 / /run/media/card3 rw,nosuid,nodev - ext4 /dev/sda3 rw,errors=remount-ro";
    let malformed = "45 1 8:4 / /run/media/card4 ro,rw - ext4 /dev/sda4 rw";
    assert!(mountinfo_line_is_read_only(ro_mount));
    assert!(mountinfo_line_is_read_only(sb_ro_mount));
    assert!(!mountinfo_line_is_read_only(rw_mount));
    assert!(!mountinfo_line_is_read_only(malformed));
    assert!(!mountinfo_line_is_read_only("fixture-1"));
    assert!(!mountinfo_line_is_read_only(""));

    let ro_root = PathBuf::from("/run/media/card/Steam");
    let rw_unproved_root = PathBuf::from("/run/media/card3/Steam");
    let ro_key = storage_details::VolumeKey {
        root: ro_root.clone(),
        receipt: complete,
        mount: storage_details::MountInstance {
            canonical: ro_root.clone(), dev: 8, inode: 101, mount: ro_mount.to_owned(),
        },
    };
    let rw_key = storage_details::VolumeKey {
        root: rw_unproved_root.clone(),
        receipt: complete,
        mount: storage_details::MountInstance {
            canonical: rw_unproved_root.clone(), dev: 8, inode: 102, mount: rw_mount.to_owned(),
        },
    };
    let ro_tab = storage_details::VolumeTab {
        key: ro_key.clone(), title: "Card RO".into(), capacity: "8.0 GB free / 16.0 GB".into(),
        preferred: false, read_only: mountinfo_line_is_read_only(&ro_key.mount.mount),
        kind: hardware_info::StorageKind::MicroSd,
    };
    let rw_tab = storage_details::VolumeTab {
        key: rw_key.clone(), title: "Card RW".into(), capacity: "8.0 GB free / 16.0 GB".into(),
        preferred: false, read_only: mountinfo_line_is_read_only(&rw_key.mount.mount),
        kind: hardware_info::StorageKind::MicroSd,
    };
    assert!(ro_tab.read_only && ro_tab.subtitle().contains(t!("Read-only")) && ro_tab.accessible_label().contains(t!("Read-only")));
    assert!(!rw_tab.read_only && !rw_tab.subtitle().contains(t!("Read-only")) && !rw_tab.accessible_label().contains(t!("Read-only")));

    // Verified ro drive remains browsable in VolumeTab but is never falsely
    // admitted into the writable install-drive catalog when not admitted.
    let make_observed = |root: &PathBuf| StorageEntry {
        path: root.clone(), free_bytes: Some(8), summary: Default::default(),
        breakdown: local::storage_breakdown::LibraryStorageBreakdown {
            library: root.clone(), free_space_bytes: Some(8), ..Default::default()
        },
        per_game: Default::default(), cached_copies: vec![], orphaned: Default::default(),
        mount_summary: Default::default(), verified_removable_mount: None,
    };
    let ro_entries = [make_observed(&ro_root), make_observed(&rw_unproved_root)];
    let labels = [
        (ro_root.display().to_string(), "Card RO".to_owned()),
        (rw_unproved_root.display().to_string(), "Card RW".to_owned()),
    ];
    let admitted = std::collections::BTreeMap::<PathBuf, u64>::new();
    assert!(install_drive_catalog(complete, &ro_entries, &labels, &admitted).is_empty(),
        "missing write proof never turns rw into ro and never fakes writable readiness for ro");
}

#[test]
fn w52_storage_explicit_tab_intent_is_scoped_and_not_a_receipt() {
    let ctx = egui::Context::default();
    let origin = storage_details::StorageRootFocusScope { visit: 7, opened: 2, owner: Some(9),
        login: 10, connection: Some(12), viewport: egui::ViewportId::ROOT };
    let at = Instant::now();
    let old = test_volume_key("/fixture/internal", 11, at);
    let fresh = test_volume_key("/fixture/internal", 11, at + Duration::from_millis(1));
    let lost_b = test_volume_key("/fixture/card", 21, at);
    let replaced_b = test_volume_key("/fixture/card", 22, at + Duration::from_millis(1));
    remember_storage_volume_intent(&ctx, origin, &old);
    remember_storage_volume_unavailable(&ctx, origin, &lost_b, "EG8Y7".into());
    assert_eq!(storage_volume_intent(&ctx, origin), Some(old.clone()));
    assert_eq!(
        storage_volume_unavailable(&ctx, origin),
        Some(StorageVolumeUnavailableNotice { scope: origin, origin: lost_b.clone(), label: "EG8Y7".into() }),
    );
    for changed in [
        storage_details::StorageRootFocusScope { visit: 8, ..origin },
        storage_details::StorageRootFocusScope { opened: 3, ..origin },
        storage_details::StorageRootFocusScope { owner: Some(42), ..origin },
        storage_details::StorageRootFocusScope { login: 11, ..origin },
        storage_details::StorageRootFocusScope { connection: None, ..origin },
        storage_details::StorageRootFocusScope { viewport: egui::ViewportId::from_hash_of("other"), ..origin },
    ] {
        assert!(storage_volume_intent(&ctx, changed).is_none());
        assert!(storage_volume_unavailable(&ctx, changed).is_none());
    }
    let keys = [(0, fresh.clone())];
    assert!(fresh.same_instance(&old));
    assert_ne!(old.tab_id(), fresh.tab_id());
    assert_eq!(choose_presented_storage_volume(&keys, Some(&old), None, None), Some(&keys[0]));
    assert!(!selected_volume_matches(&keys, Some(&old), None, &old));

    // Offline B keeps A browsable while marking B as the unavailable origin
    // without creating any live receipt or action ticket for B.
    let offline = resolve_presented_storage_volume(&keys, Some(&lost_b), None, Some(&lost_b));
    assert_eq!(offline.chosen, Some(&keys[0]));
    assert_eq!(offline.unavailable_origin, Some(lost_b.clone()));
    assert!(!selected_volume_matches(&keys, Some(&lost_b), None, &lost_b));

    // Same-path replacement instance cannot clear or inherit old B's action.
    let with_replacement = [(0, fresh), (1, replaced_b.clone())];
    let after_replace = resolve_presented_storage_volume(&with_replacement, Some(&lost_b), Some(0), Some(&lost_b));
    assert_eq!(after_replace.chosen, Some(&with_replacement[0]));
    assert_eq!(after_replace.unavailable_origin, Some(lost_b.clone()));
    assert!(!replaced_b.same_instance(&lost_b));
    assert_ne!(replaced_b.tab_id(), lost_b.tab_id());
    assert!(!selected_volume_matches(&with_replacement, Some(&lost_b), Some(0), &lost_b));
    assert!(!selected_volume_matches(&with_replacement, Some(&lost_b), Some(0), &replaced_b));

    // The remembered label is keyed by exact physical mount, not path or
    // the replacement's newer receipt.
    remember_storage_volume_labels(&ctx,origin,&[(lost_b.clone(),"Old label".into())],Some(&lost_b));
    remember_storage_volume_labels(&ctx,origin,&[(replaced_b.clone(),"Replacement label".into())],Some(&lost_b));
    assert_eq!(remembered_storage_volume_label(&ctx,origin,&lost_b).as_deref(),Some("Old label"));
    assert_eq!(remembered_storage_volume_label(&ctx,origin,&replaced_b).as_deref(),Some("Replacement label"));
    assert!(remembered_storage_volume_label(&ctx,storage_details::StorageRootFocusScope{owner:Some(33),..origin},&lost_b).is_none());

    // Explicit live selection clears the scoped unavailable notice.
    clear_storage_volume_unavailable(&ctx, origin);
    assert!(storage_volume_unavailable(&ctx, origin).is_none());
}

#[test]
fn w53_storage_last_volume_notice_requires_settled_exact_same_visit_and_keeps_no_fallback() {
    let ctx=egui::Context::default();
    let scope=storage_details::StorageRootFocusScope{visit:7,opened:2,owner:Some(9),
        login:10,connection:Some(12),viewport:egui::ViewportId::ROOT};
    let at=Instant::now();
    let later=at+Duration::from_millis(20);
    let restored_at=later+Duration::from_millis(20);
    let old=test_volume_key("/fixture/card",7,at);
    let same=test_volume_key("/fixture/card",7,restored_at);
    let replacement=test_volume_key("/fixture/card",8,restored_at);
    let prior_label="Synthetic old drive";
    remember_storage_volume_labels(&ctx,scope,&[(old.clone(),prior_label.into())],Some(&old));
    remember_storage_volume_intent(&ctx,scope,&old);
    // Partial/failed/preview path is deliberately not a completed receipt.
    assert!(storage_volume_availability_in_visit(&ctx,scope,&[],None,Some(&old),None,None).1.is_none());
    assert!(storage_volume_availability_in_visit(&ctx,scope,&[],None,Some(&old),None,Some(at)).1.is_none());
    assert!(storage_volume_unavailable(&ctx,scope).is_none());

    let (selected,notice)=storage_volume_availability_in_visit(&ctx,scope,&[],None,Some(&old),None,Some(later));
    assert!(selected.is_none());
    let notice=notice.expect("successfully settled missing last exact mount");
    assert_eq!(notice.origin,old);
    assert_eq!(notice.label,prior_label);
    let Row::Info{label,value}=empty_storage_notice_row(&notice)else{panic!("passive readout only");};
    assert_eq!(label,t!("Storage volume"));
    assert!(value.contains(prior_label) && value.contains(t!("Drive unavailable")));
    assert_eq!(storage_volume_availability_in_visit(&ctx,scope,&[],None,Some(&old),None,Some(later)).1,Some(notice.clone()));
    assert!(storage_volume_availability_in_visit(&ctx,scope,&[],None,Some(&old),None,None).1.is_none(),
        "failed/retrying scan hides old loss claim, not a fresh absent receipt");

    remember_storage_volume_labels(&ctx,scope,&[(replacement.clone(),"Different drive same path".into())],Some(&old));
    let replacements=[(0,replacement.clone())];
    let (pick,still_old)=storage_volume_availability_in_visit(&ctx,scope,&replacements,None,Some(&old),None,Some(restored_at));
    assert_eq!(pick,Some(&replacements[0]));
    assert_eq!(still_old,Some(notice.clone()),"replacement cannot clear or rename the old loss");
    assert!(!replacement.same_instance(&old));
    let ambiguous=[(0,replacement.clone()),(1,replacement.clone())];
    assert!(storage_volume_availability_in_visit(&ctx,scope,&ambiguous,None,Some(&old),None,Some(restored_at)).1.is_none(),
        "ambiguous or incomplete current projection cannot publish absence");
    let fresh=[(0,same.clone())];
    let (pick,cleared)=storage_volume_availability_in_visit(&ctx,scope,&fresh,None,Some(&replacement),None,Some(restored_at));
    assert_eq!(pick,Some(&fresh[0]));
    assert!(cleared.is_none() && storage_volume_unavailable(&ctx,scope).is_none());

    // Actual explicit live selection uses the same existing clear helper.
    let _=storage_volume_availability_in_visit(&ctx,scope,&[],None,Some(&old),None,Some(later));
    remember_storage_volume_intent(&ctx,scope,&replacement);
    clear_storage_volume_unavailable(&ctx,scope);
    assert!(storage_volume_availability_in_visit(&ctx,scope,&replacements,None,Some(&replacement),None,Some(restored_at)).1.is_none());
    // Neither a different owner nor a newly opened (painted=None) section
    // can reuse a historical exact label as its own unavailable origin.
    let other=storage_details::StorageRootFocusScope{owner:Some(99),..scope};
    assert!(storage_volume_availability_in_visit(&ctx,other,&[],None,Some(&old),None,Some(later)).1.is_none());
    let (_,cold)=storage_volume_availability_in_visit(&ctx,scope,&[],None,None,None,Some(later));
    assert!(cold.is_none());
}

#[test]
fn w32_storage_shortcut_exact_mount_inode_device_and_cover_rechecked() {
    let receipt = Instant::now();
    let key = test_volume_key("/one/Games", 12, receipt);
    let identity = (key.mount.canonical.clone(), key.mount.dev, key.mount.inode);
    assert!(storage_mount_matches(&key, Some(identity.clone()), Some(&key.mount.mount)));
    assert!(!storage_mount_matches(&key, None, Some(&key.mount.mount)));
    assert!(!storage_mount_matches(&key, Some(identity.clone()), None));
    assert!(!storage_mount_matches(&key, Some(identity.clone()), Some("replacement mount")));
    assert!(!storage_mount_matches(&key, Some((identity.0.clone(), identity.1+1, identity.2)), Some(&key.mount.mount)));
    assert!(!storage_mount_matches(&key, Some((identity.0.clone(), identity.1, identity.2+1)), Some(&key.mount.mount)));
    assert!(!storage_mount_matches(&key, Some((PathBuf::from("/other"), identity.1, identity.2)), Some(&key.mount.mount)));
}

#[test]
fn w15_storage_copy_readout_returns_same_card_but_never_auto_manages_a_duplicate() {
    use std::path::Path;
    let receipt = Instant::now();
    let a = test_volume_key("/one/Games", 12, receipt);
    let mut copy = storage_details::StorageCopyRow {
        volume: storage_details::ReadOnlyLibrarySelection::from_volume(&a),
        app_id: 42,
        install_dir: PathBuf::from("/one/Games/common/A"),
    };
    let first = (42, a.root.as_path(), Path::new("/one/Games/common/A"));
    let other = (42, Path::new("/two/Games"), Path::new("/two/Games/common/A"));
    assert!(exact_single_copy([first].into_iter(), &copy));
    assert!(!exact_single_copy([other].into_iter(), &copy));
    assert!(!exact_single_copy([first, other].into_iter(), &copy));
    assert!(!exact_single_copy([first, first].into_iter(), &copy));
    let old = copy.clone();
    copy.volume = storage_details::ReadOnlyLibrarySelection::from_volume(
        &test_volume_key("/one/Games", 12, receipt + Duration::from_millis(1)));
    assert!(old.same_card(&copy));
    assert_ne!(old.row_id(), copy.row_id());
    copy.volume = storage_details::ReadOnlyLibrarySelection::from_volume(
        &test_volume_key("/one/Games", 13, receipt + Duration::from_millis(1)));
    assert!(!old.same_card(&copy));
}

#[test]
fn w50_storage_tab_transition_clears_deep_scroll_and_old_focus_together() {
    let at = Instant::now();
    let previous = test_volume_key("/old/Games", 12, at);
    let next = test_volume_key("/new/Games", 13, at);
    let mut bp = BigPicture::default();
    bp.settings.storage_volume_view = Some(previous.clone());
    bp.settings.storage_volume_tab_ids = vec![previous.tab_id(), next.tab_id()];
    bp.settings.last_focus = Some(previous.tab_id());
    bp.settings.last_row_index = Some(90);
    bp.settings.rows_paused = Some(previous.tab_id());
    bp.settings.pending_step = Some((previous.tab_id(), 1));
    bp.focus.current = Some(previous.tab_id());
    let scroll = bp.scroller("rows");
    scroll.pos = 2360.0;
    scroll.target = 2480.0;
    apply_storage_tab_transition(&mut bp, next.clone());
    assert_eq!(bp.settings.storage_volume_view, Some(next.clone()));
    assert_eq!(bp.focus.current, Some(next.tab_id()));
    assert_eq!(bp.settings.last_focus, Some(next.tab_id()));
    assert!(bp.settings.last_row_index.is_none());
    assert!(bp.settings.rows_paused.is_none());
    assert!(bp.settings.pending_step.is_none());
    assert!(bp.settings.storage_volume_tab_ids.is_empty());
    assert!(bp.settings.storage_copy_return.is_none());
    let scroll = bp.scroller("rows");
    assert_eq!((scroll.pos, scroll.target), (0.0, 0.0));
}

fn volume_key_observed(ctx: &egui::Context, key: &storage_details::VolumeKey) -> bool {
    let Some(state) = storage_probe_state(ctx) else { return false };
    let scan = state.lock().unwrap_or_else(|err| err.into_inner());
    scan.ticket == key.receipt
        && matches!(&scan.phase, ProbePhase::Ready { identities, .. }
            if identities.get(&key.root) == Some(&key.mount))
}

// Exact currently selected live volume, not just any volume sharing a
// fresh full-scan receipt. This also fences a deferred old copy-row intent.
fn storage_root_selection_current(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, volume: &storage_details::VolumeKey,
) -> bool {
    if !storage_details_scope(bp) || bp.settings.storage_detail_parent.is_some()
        || !storage_selection_is_live(bp, f, ctx, &storage_details::ReadOnlyLibrarySelection::from_volume(volume))
    {
        return false;
    }
    let Some((receipt, entries)) = usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())
        else { return false; };
    let keys = volume_keys(ctx, receipt, entries);
    let preferred = exact_storage_preference(entries, bp.settings.storage_prefs.default_library_path.as_deref());
    selected_volume_matches(&keys, bp.settings.storage_volume_view.as_ref(), preferred, volume)
}

// Duplicate volume identities are not valid navigation or action targets.
fn selected_volume_matches(
    keys: &[(usize, storage_details::VolumeKey)],
    current: Option<&storage_details::VolumeKey>, preferred: Option<usize>,
    expected: &storage_details::VolumeKey,
) -> bool {
    choose_volume(keys, current, preferred).is_some_and(|(_, chosen)| chosen == expected)
        && keys.iter().filter(|(_, key)| key == expected).count() == 1
}

/// Retained snapshots only permit a matching, view-local navigation/sort.
/// They never become an authoritative cache or a copy/drive/media receipt.
fn retained_storage_view_matches(
    scan: &StorageProbe, scope: &ScanScope, now: Instant,
    current: Option<&storage_details::VolumeKey>, preferred_root: Option<&str>,
    before: &storage_details::VolumeKey, after: Option<&storage_details::VolumeKey>,
) -> bool {
    if scan.scope != *scope || scope.demo || !matches!(&scan.phase, ProbePhase::Idle | ProbePhase::Scanning(_))
        || now.checked_duration_since(scan.ticket).is_none_or(|age| age >= SCAN_TIMEOUT)
    {
        return false;
    }
    let Some(retained) = scan.retained.as_ref() else { return false };
    let keys = paint_volume_keys(retained.receipt, &retained.entries, &retained.identities,
        Some(&retained.readouts));
    let preferred = exact_storage_preference(&retained.entries, preferred_root);
    selected_volume_matches(&keys, current, preferred, before)
        && after.is_none_or(|after| keys.iter().filter(|(_, key)| key == after).count() == 1
            && after.receipt == before.receipt)
}

fn retained_storage_view_current(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, before: &storage_details::VolumeKey,
    after: Option<&storage_details::VolumeKey>,
) -> bool {
    if !storage_details_scope(bp) || bp.settings.storage_detail_parent.is_some()
        || bp.settings.cache_clearing || f.app.demo { return false; }
    let now = Instant::now();
    let scope = current_storage_scan_scope(bp, f, ctx, now, true);
    let Some(state) = storage_probe_state(ctx) else { return false };
    let scan = state.lock().unwrap_or_else(|e| e.into_inner());
    retained_storage_view_matches(&scan, &scope, now, bp.settings.storage_volume_view.as_ref(),
        bp.settings.storage_prefs.default_library_path.as_deref(), before, after)
}

/// Pure sort state is qualified by the phase that actually presented it.
pub(super) fn storage_root_sort_current(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, volume: &storage_details::VolumeKey,
    retained: bool,
) -> bool {
    if retained {
        retained_storage_view_current(bp, f, ctx, volume, None)
    } else {
        storage_root_selection_current(bp, f, ctx, volume)
    }
}

pub(super) fn choose_storage_tab(
    bp: &mut BigPicture, f: &Frame, ctx: &egui::Context,
    before: storage_details::VolumeKey, after: storage_details::VolumeKey,
) {
    if before == after || before.receipt != after.receipt || !storage_details_scope(bp)
        || bp.settings.storage_detail_parent.is_some() || bp.settings.cache_clearing || f.app.demo
    {
        return;
    }
    // First-screen tabs are presentation only. They can move the view, not
    // publish a cache receipt, select a default install drive or authorize a copy.
    if first_storage_view_current(bp, f, ctx, &before, Some(&after))
        || retained_storage_view_current(bp, f, ctx, &before, Some(&after))
    {
        let scope = storage_volume_visit(bp, f, ctx);
        remember_storage_volume_intent(ctx, scope, &after);
        clear_storage_volume_unavailable(ctx, scope);
        apply_storage_tab_transition(bp, after);
        ctx.request_repaint();
        return;
    }
    if !storage_receipt_current(bp, f, ctx, after.receipt, None, STORAGE_DETAILS_MAX_AGE) { return; }
    let Some((receipt, entries)) = usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())
        else { return };
    if receipt != before.receipt { return; }
    let keys = volume_keys(ctx, receipt, entries);
    let default = exact_storage_preference(entries, bp.settings.storage_prefs.default_library_path.as_deref());
    if !selected_volume_matches(&keys, bp.settings.storage_volume_view.as_ref(), default, &before)
        || keys.iter().filter(|(_, key)| key == &after).count() != 1
    {
        return;
    }
    // Do not touch default_library_path, prefs, actions, or the probe worker.
    let scope = storage_volume_visit(bp, f, ctx);
    remember_storage_volume_intent(ctx, scope, &after);
    clear_storage_volume_unavailable(ctx, scope);
    apply_storage_tab_transition(bp, after);
    ctx.request_repaint();
}

// The first receipt is presentation-only. Sorting and switching share the
// exact selected mount/generation/owner/visit fence; neither is an operation.
fn first_storage_view_matches(scan: &StorageProbe, scope: &ScanScope, now: Instant,
    current: Option<&storage_details::VolumeKey>, preferred_root: Option<&str>,
    before: &storage_details::VolumeKey, after: Option<&storage_details::VolumeKey>) -> bool
{
    if scan.scope != *scope || !first_scope_eligible(scope) || scan.retained.is_some()
        || !matches!(&scan.phase, ProbePhase::Idle | ProbePhase::Scanning(_))
        || now.checked_duration_since(scan.ticket).is_none_or(|age| age >= SCAN_TIMEOUT)
    { return false; }
    let Some(preview) = scan.first.visible(now) else { return false };
    let keys = first_volume_keys(preview);
    let preferred = exact_storage_preference(&preview.entries, preferred_root);
    if !selected_volume_matches(&keys, current, preferred, before) { return false; }
    if let Some(after) = after {
        return after.receipt == before.receipt && keys.iter().filter(|(_, key)| key == after).count() == 1;
    }
    // Pure sort only exists for real recorded base items, and only when
    // this scope's inventory is allowed to be shown.
    first_inventory_visible(scope) && keys.iter().find(|(_, key)| key == before)
        .is_some_and(|(index, _)| storage_details::entry_is_observed(&preview.entries[*index])
            && !storage_top_apps::first_volume_games(&preview.entries[*index]).is_empty())
}

fn first_storage_view_current(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    before: &storage_details::VolumeKey, after: Option<&storage_details::VolumeKey>) -> bool
{
    if !storage_details_scope(bp) || bp.settings.storage_detail_parent.is_some()
        || bp.settings.cache_clearing || f.app.demo { return false; }
    let now = Instant::now();
    let scope = current_storage_scan_scope(bp, f, ctx, now, true);
    let Some(state) = storage_probe_state(ctx) else { return false };
    let scan = state.lock().unwrap_or_else(|e| e.into_inner());
    first_storage_view_matches(&scan, &scope, now, bp.settings.storage_volume_view.as_ref(),
        bp.settings.storage_prefs.default_library_path.as_deref(), before, after)
}

pub(super) fn storage_first_sort_current(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    before: &storage_details::VolumeKey) -> bool
{
    first_storage_view_current(bp, f, ctx, before, None)
}

// Only called after the two exact-volume receipt checks above. Change the
// view, scroll endpoints and focus together, before the new volume paints.
fn apply_storage_tab_transition(bp: &mut BigPicture, after: storage_details::VolumeKey) {
    let id=after.tab_id();
    bp.focus.take_press();
    bp.focus.clear_page_geometry();
    bp.focus.suppress_drawer_pointer();
    bp.settings.storage_volume_view=Some(after);
    bp.settings.storage_copy_return=None;
    bp.settings.pending_step=None;
    bp.settings.last_row_index=None;
    bp.settings.rows_paused=None;
    bp.settings.storage_volume_tab_ids.clear();
    bp.focus.redirect_direction(id);
    bp.settings.last_focus=Some(id);
    let scroll=bp.scroller("rows");
    scroll.pos=0.0;
    scroll.target=0.0;
}

pub(super) fn with_downloads<R>(f: &mut Frame, g: impl FnOnce(&mut Downloads, &mut extensions::Ctx) -> R) -> Option<R> {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state,
        local: &app.local,
        theme: &app.prefs.theme,
        zoom: app.prefs.zoom,
        client: &app.client,
        actions: &mut *f.actions,
    };
    app.registry.with_ext::<Downloads, R>("downloads", env, g)
}

// Share a bounded, read-only preference lookup between Storage and Install.
// Failed or stale reads are unknown, not proof of Automatic.
#[derive(Clone)]
struct StoragePrefsLoad {
    scope: (model::SteamId, u64, u64),
    result: Arc<std::sync::OnceLock<std::io::Result<StorageUiPrefs>>>,
}

fn read_storage_prefs() -> std::io::Result<StorageUiPrefs> {
    let path = client::store::config_dir_for_read().join(STORAGE_PREFS_FILENAME);
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(std::io::Error::other),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(StorageUiPrefs::default()),
        Err(err) => Err(err),
    }
}

pub(in crate::bigpicture) fn current_install_root_preference(
    bp: &mut BigPicture, f: &Frame, ctx: &egui::Context,
) -> Option<Option<String>> {
    if f.app.demo || f.app.exiting { return None; }
    if bp.settings.storage_prefs_loaded {
        return Some(bp.settings.storage_prefs.default_library_path.clone());
    }
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return None; }
    let key = Id::unique(("bp-storage-preference-load", ctx.viewport_id()));
    let scope = (f.app.state.steam_id, f.app.state.launch_epoch, bp.page_since.to_bits());
    if let Some(job) = ctx.data(|data| data.get_temp::<StoragePrefsLoad>(key)) {
        if let Some(result) = job.result.get() {
            if job.scope == scope {
                if let Ok(prefs) = result {
                    bp.settings.storage_prefs = prefs.clone();
                    bp.settings.storage_prefs_loaded = true;
                    ctx.data_mut(|data| data.remove::<StoragePrefsLoad>(key));
                    return Some(prefs.default_library_path.clone());
                }
                return None; // retry on a new visit, not every frame
            }
            ctx.data_mut(|data| data.remove::<StoragePrefsLoad>(key));
        } else { return None; } // one outstanding read, even across visits
    }
    let result = Arc::new(std::sync::OnceLock::new());
    ctx.data_mut(|data| data.insert_temp(key, StoragePrefsLoad { scope, result: result.clone() }));
    let wake = ctx.clone();
    f.app._rt.spawn_blocking(move || {
        let _ = result.set(read_storage_prefs());
        wake.request_repaint();
    });
    None
}

fn save_storage_prefs_to_path(path: &std::path::Path, prefs: &StorageUiPrefs) -> std::io::Result<()> {
    save_settings_json(path, serde_json::to_string_pretty(prefs))
}

pub(super) fn save_storage_prefs_to_disk(prefs: &StorageUiPrefs) -> std::io::Result<()> {
    save_storage_prefs_to_path(&client::store::config_dir().join(STORAGE_PREFS_FILENAME), prefs)
}

#[test]
fn default_drive_save_failure_warns_without_changing_session_drive() {
    let prefs = StorageUiPrefs { default_library_path: Some("selected-library".into()) };
    super::system::check_settings_save_receipt("storage", |p| save_storage_prefs_to_path(p, &prefs), |json| {
        let saved: StorageUiPrefs = serde_json::from_str(json).unwrap();
        assert_eq!(saved.default_library_path, prefs.default_library_path);
    });
    assert_eq!(prefs.default_library_path.as_deref(), Some("selected-library"));
}

pub(super) fn summarize_libraries(
    libraries: &[PathBuf],
    copies: &[model::InstalledGame],
    is_soundtrack: impl Fn(&model::InstalledGame) -> bool,
) -> Vec<(PathBuf, local::ContentSummary)> {
    libraries
        .iter()
        .map(|lib| {
            let summary = local::summarize_installed_with(
                copies.iter().filter(|g| &g.library == lib),
                &is_soundtrack,
            );
            (lib.clone(), summary)
        })
        .collect()
}

pub(super) fn storage_summaries(f: &Frame) -> Vec<(PathBuf, local::ContentSummary)> {
    // An app can have a real copy on each drive. The library grid has
    // already collapsed those copies to one tile.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let copies = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let copies = &f.app.local.games;
    summarize_libraries(&f.app.local.libraries, copies, |game| {
        crate::builtin::is_soundtrack_app(&f.app.state, &f.app.local, game.app_id)
    })
}

pub(super) fn format_storage_detail(summary: local::ContentSummary, free_bytes: Option<u64>) -> String {
    let size = ui::bytes(summary.bytes());
    let installed = if summary.soundtracks == 0 {
        t!("{n} games · {size}", n = summary.games, size = size)
    } else {
        t!(
            "{n} games · {m} soundtracks · {size}",
            n = summary.games,
            m = summary.soundtracks,
            size = size
        )
    };
    let free_text = free_bytes
        .map(|b| t!("{free} free", free = ui::bytes(b)))
        .unwrap_or_else(|| "—".into());
    format!("{installed} · {free_text}")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MountCoverage<'a> {
    Missing,
    Unique(&'a str),
    Ambiguous,
    Unavailable,
}

impl<'a> MountCoverage<'a> {
    fn unique(self) -> Option<&'a str> {
        match self { Self::Unique(line) => Some(line), _ => None }
    }
}

/// A readable table is not necessarily a trustworthy negative observation.
/// Require the structure the kernel emits, a namespace root, and unique mount
/// IDs; a malformed/truncated table cannot prove that a drive disappeared.
fn mountinfo_options_parts(line: &str) -> Option<(u64, (u32, u32), PathBuf, &str, &str)> {
    let mut fields = line.split_ascii_whitespace();
    let id = fields.next()?.parse::<u64>().ok()?;
    let _parent = fields.next()?.parse::<u64>().ok()?;
    let (major, minor) = fields.next()?.split_once(':')?;
    let device = (major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?);
    let root = fields.next()?;
    let point = fields.next()?;
    if id == 0 || !root.starts_with('/') || !point.starts_with('/') { return None; }
    let mount_options = fields.next()?;
    fields.by_ref().find(|field| *field == "-")?;
    let _filesystem = fields.next()?;
    let _source = fields.next()?;
    let super_options = fields.next()?;
    if fields.next().is_some() { return None; }
    // Decode the kernel's four pathname escapes exactly once. Decode the
    // escaped backslash last so a literal \040 remains literal.
    let point = PathBuf::from(point.replace("\\040", " ").replace("\\011", "\t")
        .replace("\\012", "\n").replace("\\134", "\\"));
    Some((id, device, point, mount_options, super_options))
}

fn mountinfo_record(line: &str) -> Option<(u64, (u32, u32), PathBuf)> {
    let (id, device, point, _, _) = mountinfo_options_parts(line)?;
    Some((id, device, point))
}

fn mount_opts_read_only(opts: &str) -> Option<bool> {
    let mut ro = false;
    let mut rw = false;
    for opt in opts.split(',') {
        match opt {
            "ro" => ro = true,
            "rw" => rw = true,
            _ => {}
        }
    }
    match (ro, rw) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// Prove read-only strictly from an exact parsed `/proc/self/mountinfo` record.
/// Missing, non-Linux, malformed, or merely unproved-writable mounts return false.
pub(super) fn mountinfo_line_is_read_only(line: &str) -> bool {
    let Some((_, _, _, mount_opts, super_opts)) = mountinfo_options_parts(line) else {
        return false;
    };
    matches!(
        (mount_opts_read_only(mount_opts), mount_opts_read_only(super_opts)),
        (Some(true), Some(_)) | (Some(_), Some(true))
    )
}

fn covering_mount<'a>(mounts: Option<&'a str>, path: &std::path::Path) -> MountCoverage<'a> {
    let Some(mounts) = mounts else { return MountCoverage::Unavailable; };
    let mut best: Option<(usize, MountCoverage<'a>)> = None;
    let mut seen = std::collections::HashSet::new();
    let mut root_seen = false;
    for line in mounts.lines() {
        let Some((id, _, point)) = mountinfo_record(line) else { return MountCoverage::Unavailable; };
        if !seen.insert(id) { return MountCoverage::Unavailable; }
        root_seen |= point == std::path::Path::new("/");
        if !path.starts_with(&point) { continue; }
        let length = point.components().count();
        // Under /run/media the underlying system mount is not a substitute:
        // removal can leave a folder at exactly the old path.
        if path.starts_with("/run/media") && (!point.starts_with("/run/media") || length < 5) {
            continue;
        }
        if best.is_none_or(|(size, _)| length > size) {
            best = Some((length, MountCoverage::Unique(line)));
        } else if best.is_some_and(|(size, _)| length == size) {
            // Same-path overmounts at the deepest observable path are NOT
            // absence. A strictly deeper unique mount can supersede them.
            best = Some((length, MountCoverage::Ambiguous));
        }
    }
    if !root_seen { return MountCoverage::Unavailable; }
    best.map_or(MountCoverage::Missing, |(_, coverage)| coverage)
}

/// Eject authority is an exact mount point, not just a covering path. A
/// merely covering ancestor (e.g. the system filesystem under /mnt) is
/// never a replacement identity for the previously verified removable mount.
fn eject_mount<'a>(mounts: Option<&'a str>, mount: &std::path::Path) -> MountCoverage<'a> {
    match covering_mount(mounts, mount) {
        MountCoverage::Unique(line) if mountinfo_record(line).is_some_and(|(_, _, point)| point != mount) =>
            MountCoverage::Missing,
        coverage => coverage,
    }
}

fn require_eject_identity(mounts: Option<&str>, mount: &std::path::Path, identity: &str) -> std::io::Result<()> {
    match eject_mount(mounts, mount) {
        MountCoverage::Unique(line) if line == identity => Ok(()),
        MountCoverage::Ambiguous => Err(std::io::Error::other("mount coverage ambiguous")),
        MountCoverage::Unavailable => Err(std::io::Error::other("mount table unavailable")),
        _ => Err(std::io::Error::other("mount changed")),
    }
}

fn confirm_eject_absent(mounts: Option<&str>, mount: &std::path::Path, identity: &str) -> std::io::Result<()> {
    let Some((prior_id, prior_device, point)) = mountinfo_record(identity) else {
        return Err(std::io::Error::other("invalid original mount identity"));
    };
    if point != mount {
        return Err(std::io::Error::other("invalid original mount point"));
    }
    match eject_mount(mounts, mount) {
        MountCoverage::Missing => {
            // Exact-path absence alone does not prove the reviewed device
            // is no longer mounted. A moved mount, or a fresh mount of the
            // same major:minor device elsewhere, stays unconfirmed.
            let table = mounts.ok_or_else(|| std::io::Error::other("mount table unavailable"))?;
            if table.lines().any(|line| mountinfo_record(line).is_some_and(|(id, device, _)|
                id == prior_id || device == prior_device))
            {
                return Err(std::io::Error::other("original mount or device remains in namespace"));
            }
            Ok(())
        }
        MountCoverage::Unique(_) => Err(std::io::Error::other("target remains mounted or was replaced")),
        MountCoverage::Ambiguous => Err(std::io::Error::other("mount coverage ambiguous")),
        MountCoverage::Unavailable => Err(std::io::Error::other("mount table unavailable")),
    }
}

#[cfg(target_os = "linux")]
fn storage_root_identity(path: &std::path::Path, mounts: &str) -> Option<(PathBuf, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_dir() { return None; }
    let canonical = path.canonicalize().ok()?;
    covering_mount(Some(mounts), &canonical).unique()?;
    Some((canonical, metadata.dev(), metadata.ino()))
}

#[cfg(not(target_os = "linux"))]
fn storage_root_identity(path: &std::path::Path, _mounts: &str) -> Option<(PathBuf, u64, u64)> {
    std::fs::symlink_metadata(path).ok()?.is_dir().then_some((path.canonicalize().ok()?, 0, 0))
}

fn measured_picture_cache() -> std::io::Result<u64> {
    use std::io::ErrorKind;
    let files = match std::fs::read_dir(crate::image_cache::dir()) {
        Ok(files) => files,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let started = Instant::now();
    files.into_iter().try_fold(0u64, |total, entry| {
        if started.elapsed() >= SCAN_TIMEOUT {
            return Err(std::io::Error::new(ErrorKind::TimedOut, "picture cache observation expired"));
        }
        let entry = entry?;
        if !entry.file_type()?.is_file() { return Ok(total); }
        Ok(total.saturating_add(entry.metadata()?.len()))
    })
}

// Install candidates need an existing writable library, not just a registered
// path or a readable parent mount. This probe runs in the existing scan worker.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn observe_install_drive(root: &std::path::Path, mount: Option<&storage_details::MountInstance>)
    -> Option<InstallDriveIdentity> {
    let mount = mount?;
    let (_, _, expected_mount) = mountinfo_record(&mount.mount)?;
    let (identity, _) = local::odin_storage::preview(root, Some(&expected_mount)).ok()?;
    if identity.canonical_root() != mount.canonical || identity.mount_point() != expected_mount
        || identity.check(root, &identity).is_err() { return None; }
    Some(identity)
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn observe_install_drive(root: &std::path::Path, _mount: Option<&storage_details::MountInstance>)
    -> Option<InstallDriveIdentity> {
    // Keep the legacy non-Linux path conservative; never probe a parent when
    // the selected directory is gone or claim a Linux mount instance here.
    let meta = std::fs::symlink_metadata(root).ok()?;
    if !meta.is_dir() || meta.permissions().readonly() { return None; }
    fs4::available_space(root).ok()?;
    root.canonicalize().ok()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn recheck_install_drive(root: &std::path::Path, expected: &InstallDriveIdentity) -> bool {
    local::odin_storage::recheck(root, Some(expected)).is_ok()
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn recheck_install_drive(root: &std::path::Path, expected: &InstallDriveIdentity) -> bool {
    observe_install_drive(root, None).as_ref() == Some(expected)
}

fn first_root_identity(path: &std::path::Path, mounts: &str) -> Option<(PathBuf, u64, u64)> {
    if path.as_os_str().is_empty() || path.components().any(|c| c == std::path::Component::ParentDir) {
        return None;
    }
    let absolute = std::path::absolute(path).ok()?;
    if !absolute.ancestors().all(|ancestor| std::fs::symlink_metadata(ancestor)
        .is_ok_and(|m| m.is_dir() && !local::is_symlink_or_reparse(&m))) {
        return None;
    }
    storage_root_identity(path, mounts)
}

fn first_volume_capacity(free: Option<u64>, total: Option<u64>) -> (Option<u64>, u64) {
    match (free, total) {
        (_, Some(0)) => (None, 0),
        (Some(free), Some(total)) if free > total => (None, 0),
        (free, total) => (free, total.unwrap_or(0)),
    }
}

fn observe_first_volume(
    path: &std::path::Path, mounts: &str,
) -> Option<(Option<u64>, u64, storage_details::MountInstance)> {
    let apps = path.join("steamapps");
    let root = first_root_identity(path, mounts)?;
    let apps_id = first_root_identity(&apps, mounts)?;
    let mount = covering_mount(Some(mounts), &root.0).unique()?;
    if covering_mount(Some(mounts), &apps_id.0).unique()? != mount {
        return None;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let attested = {
        // The pinned read-only identity handles valid Btrfs subvolumes with a
        // different st_dev, but still rejects foreign mounts and stale removable paths.
        let id = local::odin_storage::LibraryId::for_launch(path).ok()?;
        let (_, _, mount_point) = mountinfo_record(mount)?;
        if id.canonical_root() != root.0.as_path() || id.mount_point() != mount_point.as_path() {
            return None;
        }
        id
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if root.1 != apps_id.1 {
        return None;
    }
    let capacity = fs4::statvfs(&apps).ok();
    let (free, total) = first_volume_capacity(
        capacity.as_ref().map(|sample| sample.available_space()),
        capacity.as_ref().map(|sample| sample.total_space()),
    );
    if first_root_identity(path, mounts).as_ref() != Some(&root)
        || first_root_identity(&apps, mounts).as_ref() != Some(&apps_id)
        || read_storage_mounts().as_deref() != Some(mounts)
    { return None; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if local::odin_storage::LibraryId::for_launch(path).ok().as_ref() != Some(&attested) {
        return None;
    }
    Some((free, total, storage_details::MountInstance {
        canonical: root.0, dev: root.1, inode: root.2, mount: mount.to_owned(),
    }))
}

fn start_first_volume_probe(f: &Frame, ctx: egui::Context, scope: &ScanScope)
    -> Option<mpsc::Receiver<FirstVolumeOutput>>
{
    let lease = ScanLease::acquire(&FIRST_VOLUME_SCAN_ACTIVE)?;
    let (tx, rx) = mpsc::channel();
    let scope = scope.clone();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let installed = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let installed = &f.app.local.games;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let incomplete = f.app.local.incomplete_scans.clone();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let incomplete = Vec::<PathBuf>::new();
    let mut copies = std::collections::BTreeMap::<PathBuf, Vec<_>>::new();
    if first_inventory_visible(&scope) {
        for game in installed {
            copies.entry(game.library.clone()).or_default().push(storage_details::CachedCopy {
                app_id: game.app_id, name: game.name.clone(), base_bytes: game.size_on_disk,
                install_dir: game.install_dir.clone(),
            });
        }
    }
    f.app._rt.spawn_blocking(move || {
        let _lease = lease;
        let started = Instant::now();
        let result = (|| {
            let mounts = scope.mounts.as_deref().ok_or(())?;
            if read_storage_mounts().as_deref() != Some(mounts) { return Err(()); }
            let mut entries = Vec::new();
            let mut identities = VolumeIdentities::new();
            for (path, summary) in scope.libraries {
                if started.elapsed() >= SCAN_TIMEOUT { return Err(()); }
                let Some((free, total, identity)) = observe_first_volume(&path, mounts) else { continue };
                let kind = hardware_info::classify_storage_kind(&path);
                let cached = copies.remove(&path).unwrap_or_default();
                // An incomplete app-manifest scan says nothing about an already
                // attested disk. It does prevent using any recorded inventory here.
                let (summary, cached_copies) = if incomplete.contains(&path) {
                    (Default::default(), Vec::new())
                } else {
                    (summary, cached)
                };
                identities.insert(path.clone(), identity);
                let breakdown = local::storage_breakdown::LibraryStorageBreakdown {
                    library: path.clone(), free_space_bytes: free, ..Default::default()
                };
                let mount_summary = hardware_info::StorageMountSummary {
                    label: path.display().to_string(), mount_point: path.display().to_string(),
                    kind, total_bytes: total, available_bytes: free.unwrap_or(0), filesystem: String::new(),
                };
                // The caption reads optional free_space_bytes, never the summary
                // sentinel; auxiliary measurements are not part of this receipt.
                entries.push(StorageEntry { path, free_bytes: free, summary, breakdown,
                    per_game: Default::default(), cached_copies, orphaned: Default::default(),
                    mount_summary, verified_removable_mount: None });
            }
            if started.elapsed() >= SCAN_TIMEOUT || read_storage_mounts().as_deref() != Some(mounts) {
                return Err(());
            }
            Ok((started, entries, identities))
        })();
        let _ = tx.send(result);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    Some(rx)
}

// Match the backend's checked steamapps mount without scanning any contents.
fn accounting_root_identity(
    path: &std::path::Path, mounts: &str,
) -> Option<(storage_details::MountInstance, (PathBuf, u64, u64))> {
    let (canonical, dev, inode) = first_root_identity(path, mounts)?;
    let apps = first_root_identity(&path.join("steamapps"), mounts)?;
    let mount = covering_mount(Some(mounts), &canonical).unique()?;
    if covering_mount(Some(mounts), &apps.0).unique()? != mount { return None; }
    Some((storage_details::MountInstance { canonical, dev, inode, mount: mount.to_owned() }, apps))
}

fn start_storage_probe(f: &Frame, ctx: egui::Context, scope: ScanScope) -> Option<mpsc::Receiver<ScanOutput>> {
    let lease = ScanLease::acquire(&VOLUME_SCAN_ACTIVE)?;
    let (tx, rx) = mpsc::channel();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let installed = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let installed = &f.app.local.games;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let incomplete = f.app.local.incomplete_scans.clone();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let incomplete = Vec::<PathBuf>::new();
    let mut installed_by_lib = std::collections::BTreeMap::<PathBuf, Vec<_>>::new();
    for game in installed {
        installed_by_lib.entry(game.library.clone()).or_default().push(storage_details::CachedCopy {
            app_id: game.app_id,
            name: game.name.clone(),
            base_bytes: game.size_on_disk,
            install_dir: game.install_dir.clone(),
        });
    }
    let mut runtimes_by_lib = std::collections::BTreeMap::<PathBuf, Vec<local::StorageRuntimeEntry>>::new();
    for rt in &f.app.local.storage_runtimes {
        if !incomplete.contains(&rt.library) {
            runtimes_by_lib.entry(rt.library.clone()).or_default().push(rt.clone());
        }
    }
    let steam_root = f.app.local.steam_root.clone();
    let media_owner = storage_media_owner(f);
    f.app._rt.spawn_blocking(move || {
        let _lease = lease;
        let started = Instant::now();
        let result = (|| {
            let mounts = scope.mounts.as_deref().ok_or(())?;
            if read_storage_mounts().as_deref() != Some(mounts) { return Err(()); }
            #[cfg(target_os = "linux")]
            let proc_mounts = std::fs::read_to_string("/proc/mounts").ok();
            #[cfg(not(target_os = "linux"))]
            let proc_mounts: Option<String> = None;

            let roots: Vec<_> = scope.libraries.iter().map(|(path, _)| path.clone()).collect();
            let candidates = local::discover_writable_library_candidates(&roots);
            let mut requests = Vec::new();
            let mut prior = std::collections::BTreeMap::new();
            for path in &roots {
                if started.elapsed() >= SCAN_TIMEOUT { return Err(()); }
                if incomplete.contains(path) { continue; }
                if let Some(witness) = accounting_root_identity(path, mounts) {
                    let ids = installed_by_lib.get(path).into_iter().flatten().map(|copy| copy.app_id).collect();
                    prior.insert(path.clone(), witness);
                    requests.push((path.clone(), ids));
                }
            }
            #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
            let mut media_requests = Vec::new();
            #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
            let mut media_content = MediaContentByRoot::new();
            #[cfg(target_os = "linux")]
            if let Some((owner, login)) = media_owner
                && !steam_root.as_os_str().is_empty()
            {
                let mut probed_mounts = std::collections::HashSet::<String>::new();
                for (path, (mount_inst, _)) in &prior {
                    if started.elapsed() >= SCAN_TIMEOUT { return Err(()); }
                    if !probed_mounts.insert(mount_inst.mount.clone()) {
                        continue;
                    }
                    let media_scope = crate::bigpicture::screens::media::StorageMediaScope {
                        owner,
                        login,
                        root: path.clone(),
                        steam_root: steam_root.clone(),
                        dev: mount_inst.dev,
                        inode: mount_inst.inode,
                        mount: mount_inst.mount.clone(),
                        receipt: started,
                    };
                    let claim = match crate::bigpicture::screens::media::storage_media_accounting_files(&media_scope) {
                        Some((files, content)) => {
                            media_content.insert(path.clone(), content);
                            local::storage_breakdown::VolumeMediaClaim::Verified(files)
                        }
                        None => local::storage_breakdown::VolumeMediaClaim::Unverified,
                    };
                    media_requests.push(local::storage_breakdown::RootMediaRequest {
                        root: path.clone(),
                        claim,
                    });
                }
            } else if !scope.demo {
                for path in prior.keys() {
                    media_requests.push(local::storage_breakdown::RootMediaRequest {
                        root: path.clone(),
                        claim: local::storage_breakdown::VolumeMediaClaim::Unverified,
                    });
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = &steam_root;
            let accounted = local::storage_breakdown::libraries_accounted_storage_with_media(&requests, &media_requests);
            let mut details = std::collections::BTreeMap::new();
            if accounted.libraries.len() != requests.len() { return Err(()); }
            for (detailed, (path, _)) in accounted.libraries.into_iter().zip(&requests) {
                if &detailed.breakdown.library != path || details.insert(path.clone(), detailed).is_some() {
                    return Err(());
                }
            }
            let before = prior.iter().map(|(root, (mount, _))| (root.clone(), mount.clone())).collect();
            let mut identities = VolumeIdentities::new();
            for (root, witness) in &prior {
                if started.elapsed() >= SCAN_TIMEOUT { return Err(()); }
                if accounting_root_identity(root, mounts).as_ref() == Some(witness) {
                    identities.insert(root.clone(), witness.0.clone());
                }
            }
            let readouts = bind_volume_readouts_with_media(
                accounted.volumes, &before, &identities, media_owner, &runtimes_by_lib, &media_content,
            );
            let mut installable = InstallDriveIdentities::new();
            let mut entries = Vec::with_capacity(scope.libraries.len());
            for (path, summary) in scope.libraries {
                if started.elapsed() >= SCAN_TIMEOUT { return Err(()); }
                let cached_copies = installed_by_lib.remove(&path).unwrap_or_default();
                // Keep the original per-root inventory gate. The view-only
                // volume capacity never creates a free_bytes permission sentinel.
                let sample = readouts.get(&path);
                let mut detailed = sample.and_then(|_| details.remove(&path)).unwrap_or_default();
                if sample.is_none_or(|row| !row.app_usage_complete || row.usage.categories.is_none())
                    || detailed.breakdown.library != path
                {
                    detailed.orphaned.evidence = local::storage_breakdown::OrphanedStorageEvidence::Unverified;
                }
                let total_bytes = sample.and_then(|sample| sample.usage.capacity).map_or(0, |cap| cap.total);
                let breakdown = detailed.breakdown;
                let free_bytes = breakdown.free_space_bytes;
                let kind = hardware_info::classify_storage_kind(&path);
                let filesystem = proc_mounts.as_deref()
                    .and_then(|mounts| hardware_info::parse_proc_mounts_fs(mounts, &path)).unwrap_or_default();
                let verified_removable_mount = free_bytes.and_then(|_| proc_mounts.as_deref())
                    .and_then(|mounts| local::storage_ops::find_verified_removable_mount_in_proc_mounts(mounts, &path))
                    .filter(|mp| std::fs::symlink_metadata(mp).is_ok_and(|m| m.is_dir()));
                if free_bytes.is_some() {
                    if let Some(proof) = observe_install_drive(&path, identities.get(&path)) {
                        installable.insert(path.clone(), proof);
                    }
                }
                let mount_summary = hardware_info::StorageMountSummary {
                    label: path.display().to_string(), mount_point: path.display().to_string(),
                    kind, total_bytes, available_bytes: free_bytes.unwrap_or(0), filesystem,
                };
                entries.push(StorageEntry {
                    path, free_bytes, summary, breakdown, per_game: detailed.per_game,
                    // Complete paint-only copies may be retained for a secondary root.
                    // Every Action/Manage/Install caller still needs the original proof.
                    cached_copies: if retain_measured_storage_copies(free_bytes, sample) {
                        cached_copies
                    } else {
                        Vec::new()
                    },
                    orphaned: detailed.orphaned, mount_summary, verified_removable_mount,
                });
            }
            if started.elapsed() >= SCAN_TIMEOUT || read_storage_mounts().as_deref() != Some(mounts) {
                return Err(());
            }
            // No picture-cache traversal, even if that independent worker is blocked.
            Ok((entries, None, candidates, identities, installable, readouts))
        })();
        let _ = tx.send(result);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    Some(rx)
}

const LIBRARY_CANDIDATES: &str = "bp-storage-library-candidates";
const LIBRARY_SELECTION: &str = "bp-storage-library-selection";
const LIBRARY_REVIEW: &str = "bp-storage-library-review";
const ADD_LIBRARY: &str = "storage-add-aurora-library";

#[derive(Clone)]
struct LibraryReview {
    candidate: local::LibraryCandidate,
    visit: f64,
    owner: u64,
    receipt: Instant,
}

struct CandidateSnapshot {
    roots: Vec<PathBuf>,
    receipt: Instant,
    candidates: Vec<local::LibraryCandidate>,
}

fn append_add_library_rows(out: &mut Vec<Row>, ctx: &egui::Context, roots: &[PathBuf]) {
    let cached = ctx.data(|d| d.get_temp::<std::sync::Arc<CandidateSnapshot>>(Id::unique(LIBRARY_CANDIDATES)));
    let Some(snapshot) = cached.filter(|snapshot| snapshot.roots.len() == roots.len()
        && roots.iter().all(|r| snapshot.roots.contains(r))) else {
        out.push(Row::Info { label: t!("Add Aurora game library").into(), value: t!("Checking available volumes...").into() });
        return;
    };
    let candidates = &snapshot.candidates;
    let receipt = snapshot.receipt;
    if candidates.is_empty() {
        out.push(Row::Info { label: t!("Add Aurora game library").into(),
            value: t!("No new writable volume is available.").into() });
        return;
    }
    let key = Id::unique(LIBRARY_SELECTION);
    let selection = ctx.data(|d| d.get_temp::<PathBuf>(key));
    let index = candidates.iter().position(|c| selection.as_ref() == Some(&c.path)).unwrap_or(0);
    let selected = candidates[index].clone();
    let label = |c: &local::LibraryCandidate| format!("{} ({})", c.path.display(),
        t!("{free} free", free = ui::bytes(c.available_bytes)));
    let entries: Vec<_> = candidates.iter().map(|c| (c.path.display().to_string(), label(c))).collect();
    let paths: Vec<_> = candidates.iter().map(|c| c.path.clone()).collect();
    out.push(choice("storage-aurora-volume", t!("Target volume"), "", label(&selected),
        index == 0, index + 1 == paths.len(), keyed_menu_step(entries, Some(index), move |_, _, ctx, change| {
            let i = change.index(paths.len(), index);
            ctx.data_mut(|d| d.insert_temp(key, paths[i].clone()));
        })));
    out.push(action_row(ADD_LIBRARY, icons::FOLDER, t!("Add Aurora game library"), act(move |bp, f, ctx| {
        if !storage_receipt_current(bp, f, ctx, receipt, None, STORAGE_DETAILS_MAX_AGE) { return; }
        ctx.data_mut(|d| d.insert_temp(Id::unique(LIBRARY_REVIEW), LibraryReview {
            candidate: selected, visit: bp.page_since, owner: f.app.state.steam_id, receipt,
        }));
        focus_library_review_cancel(bp);
        ctx.request_repaint();
    })));
}

fn review_cancel_id() -> Id { Id::unique("bp-add-library-cancel") }
fn review_add_id() -> Id { Id::unique("bp-add-library-confirm") }
fn add_library_row_id() -> Id { Id::unique(("bp-set-row", STORAGE, ADD_LIBRARY)) }

fn focus_library_review_cancel(bp: &mut BigPicture) {
    let id = review_cancel_id();
    bp.focus.redirect_direction(id);
    bp.settings.last_focus = Some(id);
    bp.preferred = Some(id);
}

fn library_review_owns_focus(bp: &BigPicture) -> bool {
    matches!(bp.page(), Page::Settings) && bp.settings.section == STORAGE
        && [bp.settings.last_focus, bp.focus.current].into_iter().flatten()
            .any(|id| id == review_cancel_id() || id == review_add_id())
}

fn dismiss_library_review(bp: &mut BigPicture) -> bool {
    if !library_review_owns_focus(bp) { return false; }
    let origin = add_library_row_id();
    bp.focus.redirect_direction(origin);
    bp.settings.last_focus = Some(origin);
    bp.settings.rows_paused = Some(origin);
    bp.preferred = Some(origin);
    true
}

enum ReviewResult {
    Waiting,
    Cancelled,
    Submitted(std::io::Result<()>),
}

fn review_choice(cancel: bool, add: bool, submit: impl FnOnce() -> std::io::Result<()>) -> ReviewResult {
    if cancel { ReviewResult::Cancelled }
    else if add { ReviewResult::Submitted(submit()) }
    else { ReviewResult::Waiting }
}

fn show_add_library_review(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, steam_skin: bool) -> bool {
    let key = Id::unique(LIBRARY_REVIEW);
    let Some(review) = ui.ctx().data(|d| d.get_temp::<LibraryReview>(key)) else { return false };
    if review.visit != bp.page_since || review.owner != f.app.state.steam_id || !library_review_owns_focus(bp) {
        // Direct B already restored the original row, or the visit ended. Never replay this review.
        ui.ctx().data_mut(|d| d.remove::<LibraryReview>(key));
        return false;
    }
    let current = storage_receipt_current(bp, f, ui.ctx(), review.receipt, None, REVIEW_MAX_AGE);
    let candidate = review.candidate;
    let cancel_id = review_cancel_id();
    let add_id = review_add_id();
    if ![Some(cancel_id), Some(add_id)].contains(&bp.focus.current) { focus_library_review_cancel(bp); }
    bp.preferred = Some(cancel_id);

    let s = f.s;
    let bounds = f.view.intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(bounds);
    let bg = if steam_skin { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let fg = if steam_skin { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    let inset = (24.0 * s).min(bounds.width() * 0.06);
    let width = (bounds.width() - 2.0 * inset).clamp(1.0, 680.0 * s);
    let card = Rect::from_center_size(bounds.center(), vec2(width, (350.0 * s).min(bounds.height())));
    let radius = paint::radius(6.0 * s);
    p.rect_filled(bounds, CornerRadius::ZERO, Color32::from_black_alpha(180));
    p.rect_filled(card, radius, bg);
    let text_width = (card.width() - 2.0 * inset).max(1.0);
    let mut top = card.top() + inset;
    let free = t!("{free} free", free = ui::bytes(candidate.available_bytes));
    let lines = [
        (t!("Add Aurora game library"), w::font_bold(24.0 * s)),
        (candidate.path.to_str().unwrap_or(""), w::font(20.0 * s)),
        (free.as_str(), w::font(18.0 * s)),
        (if current { t!("Only Aurora's local library list will be updated. Steam files will not be changed.") }
            else { t!("Storage changed. Open the review again.") }, w::font(18.0 * s)),
    ];
    let h = (50.0 * s).min(card.height() * 0.25);
    let y = card.bottom() - inset - h;
    let text_clip = Rect::from_min_max(card.min, pos2(card.right(), y - 4.0 * s));
    let body_painter = p.with_clip_rect(text_clip.intersect(bounds));
    for (line, font) in lines {
        let shape = layout_wrapped(&body_painter, line, font, fg, text_width, usize::MAX);
        let height = shape.size().y;
        body_painter.galley(pos2(card.left() + inset, top), shape, fg);
        top += height + 4.0 * s;
    }
    // Do not let A commit an unreadable target on an unusually small viewport.
    let can_confirm = current && top <= y;
    let half = (text_width * 0.5 - 5.0 * s).max(1.0);
    let mut button = |id, x, label| {
        let rect = Rect::from_min_size(pos2(x, y), vec2(half, h));
        let hit = bp.focus.item(ui, id, rect, bounds, Place::Bar);
        p.rect_filled(rect, radius, if hit.focused { f.t.accent } else { f.t.surface_hover });
        p.text(rect.center(), Align2::CENTER_CENTER, label, w::font_semibold(18.0 * s),
            if hit.focused { f.t.on_accent } else { fg });
        hit.activated
    };
    let cancelled = button(cancel_id, card.left() + inset, t!("Cancel"));
    let add = can_confirm && button(add_id, card.right() - inset - half, t!("Add library"));
    bp.settings.last_focus = bp.focus.current;
    let decision = review_choice(cancelled || ui.input(|i| i.key_pressed(egui::Key::Escape)), add, || {
        candidate.add_aurora_library_isolated()
    });
    match decision {
        ReviewResult::Waiting => return true,
        ReviewResult::Cancelled => {}
        ReviewResult::Submitted(Ok(())) => {
            reset_storage_probe(bp, ui.ctx());
            f.actions.push(Action::ReloadLocal);
            f.actions.push(Action::Toast(t!("Aurora game library added.").into()));
        }
        ReviewResult::Submitted(Err(e)) => {
            f.actions.push(Action::Toast(format!("{}: {e}", t!("Could not add Aurora game library"))));
        }
    }
    dismiss_library_review(bp);
    ui.ctx().data_mut(|d| d.remove::<LibraryReview>(key));
    true
}

#[cfg(test)]
mod add_library_flow_tests {
    use super::*;

    #[test]
    fn review_defaults_to_cancel_and_controller_back_restores_the_add_row() {
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Settings);
        bp.settings.open_at(STORAGE);
        focus_library_review_cancel(&mut bp);
        assert_eq!(bp.focus.current, Some(review_cancel_id()));
        assert_eq!(bp.preferred, Some(review_cancel_id()));
        // Real settings B routing must claim this press before any page pop.
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(bp.focus.current, Some(add_library_row_id()));
        assert_eq!(bp.page(), Page::Settings);
        assert!(!library_review_owns_focus(&bp));
    }

    #[test]
    fn idle_or_cancel_never_enters_the_disk_write_branch() {
        let fail = || -> std::io::Result<()> { panic!("unexpected library write") };
        assert!(matches!(review_choice(false, false, fail), ReviewResult::Waiting));
        assert!(matches!(review_choice(true, false, fail), ReviewResult::Cancelled));
        assert!(matches!(review_choice(true, true, fail), ReviewResult::Cancelled));
        let mut submitted = 0;
        assert!(matches!(review_choice(false, true, || { submitted += 1; Ok(()) }), ReviewResult::Submitted(Ok(()))));
        assert_eq!(submitted, 1);
    }

    #[test]
    fn no_candidate_is_read_only_in_both_skins() {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique(LIBRARY_CANDIDATES),
            std::sync::Arc::new(CandidateSnapshot { roots: Vec::new(), receipt: Instant::now(), candidates: Vec::new() })));
        let mut rows = Vec::new();
        append_add_library_rows(&mut rows, &ctx, &[]);
        assert!(matches!(&rows[..], [Row::Info { value, .. }] if value == t!("No new writable volume is available.")));
    }
}

const RESTORE_REVIEW: &str = "bp-storage-restore-review";
const RESTORE_ROW: &str = "storage-restore-backup";
const REVIEW_MAX_AGE: Duration = Duration::from_secs(120);

#[derive(Clone)]
struct StagedRestore {
    folder: PathBuf,
    info: local::manage::BackupInfo,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    target: local::odin_storage::LibraryId,
}

type RestoreReply = Result<Option<StagedRestore>, &'static str>;

#[derive(Clone)]
struct RestoreReview {
    root: PathBuf,
    receipt: Instant,
    visit: u64,
    owner: u64,
    preview: Option<RestoreReply>,
    pending: Option<Arc<Mutex<mpsc::Receiver<RestoreReply>>>>,
}

fn restore_row_id() -> Id { Id::unique(("bp-set-row", STORAGE, RESTORE_ROW)) }
fn restore_control(name: &str) -> Id { Id::unique((RESTORE_REVIEW, name)) }

fn restore_owns_focus(bp: &BigPicture) -> bool {
    bp.page() == Page::Settings && bp.settings.section == STORAGE
        && [bp.focus.current, bp.settings.last_focus].into_iter().flatten()
            .any(|id| ["choose", "cancel", "confirm"].into_iter().any(|name| id == restore_control(name)))
}

fn dismiss_restore_review(bp: &mut BigPicture) -> bool {
    if !restore_owns_focus(bp) { return false; }
    let origin = restore_row_id();
    bp.focus.redirect_direction(origin);
    bp.settings.last_focus = Some(origin);
    bp.settings.rows_paused = Some(origin);
    bp.preferred = Some(origin);
    true
}

fn append_storage_restore_row(
    out: &mut Vec<Row>, bp: &BigPicture, f: &Frame, target: Option<(Instant, PathBuf)>,
) {
    let label = t!("Restore game backup");
    let not_ready = bp.settings.cache_clearing || f.app.demo;
    if let Some((receipt, root)) = target.filter(|_| !not_ready && f.app.state.restoring.is_none()) {
        out.push(action_row(RESTORE_ROW, icons::RESTORE, label, act(move |bp, f, ctx| {
            if f.app.state.restoring.is_some() || !live_storage_receipt(bp, f, ctx, receipt, &root) { return; }
            let review = RestoreReview { root, receipt, visit: bp.page_since.to_bits(),
                owner: f.app.state.steam_id, preview: None, pending: None };
            ctx.data_mut(|d| d.insert_temp(Id::unique(RESTORE_REVIEW), review));
            let cancel = restore_control("cancel");
            bp.focus.redirect_direction(cancel);
            bp.preferred = Some(cancel);
            bp.settings.last_focus = Some(cancel);
            ctx.request_repaint();
        })));
    } else {
        let value = if f.app.state.restoring.is_some() { t!("Restoring…") }
            else { t!("Select an available drive") };
        out.push(Row::Info { label: label.into(), value: value.into() });
    }
}

fn prepare_restore(f: &Frame, ctx: &egui::Context, root: PathBuf) -> Arc<Mutex<mpsc::Receiver<RestoreReply>>> {
    let (tx, rx) = mpsc::channel();
    let wake = ctx.clone();
    f.app._rt.spawn_blocking(move || {
        let result = (|| {
            // The platform folder picker returns to this same Settings review;
            // opening it never registers a path or leaves Game Mode.
            let Some(folder) = rfd::FileDialog::new().pick_folder() else { return Ok(None) };
            let info = local::manage::inspect_backup(&folder).map_err(|_| t!("Could not read the backup folder"))?;
            if info.app_id == 0 { return Err(t!("Could not read the backup folder")); }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let target = local::odin_storage::scanned_library(&root).map_err(|_| t!("Drive unavailable"))?;
            let free = local::manage::available_space(&root).ok_or_else(|| t!("Drive unavailable"))?;
            if free < info.total_bytes { return Err(t!("Not enough free space on this drive.")); }
            Ok(Some(StagedRestore {
                folder, info,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                target,
            }))
        })();
        let _ = tx.send(result);
        wake.request_repaint_of(egui::ViewportId::ROOT);
    });
    Arc::new(Mutex::new(rx))
}

fn restore_conflict(f: &Frame, root: &std::path::Path, app: model::AppId) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let installed = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let installed = &f.app.local.games;
    let s = &f.app.state;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if s.launching == Some(app) || s.download_held(app)
        || s.held.worker().is_some_and(|(id, _)| id == app)
        || s.cloud_syncing.contains(&app) {
        return true;
    }
    s.restoring.is_some() || s.playing == Some(app) || s.download_queue.contains(&app)
        || s.downloads.get(&app).is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
        || s.moving.contains_key(&app) || s.backing_up.contains_key(&app)
        || installed.iter().any(|g| g.app_id == app && g.library == root)
}

fn show_restore_review(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, steam_skin: bool) -> bool {
    let key = Id::unique(RESTORE_REVIEW);
    let Some(mut review) = ui.ctx().data(|d| d.get_temp::<RestoreReview>(key)) else { return false };
    if review.visit != bp.page_since.to_bits() || review.owner != f.app.state.steam_id
        || !restore_owns_focus(bp)
    {
        ui.ctx().data_mut(|d| d.remove::<RestoreReview>(key));
        return false;
    }
    let reply = review.pending.as_ref().and_then(|rx| match rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Disconnected) => Some(Err(t!("Could not read the backup folder"))),
        Err(mpsc::TryRecvError::Empty) => None,
    });
    if let Some(result) = reply {
        review.pending = None;
        review.preview = Some(result);
        bp.focus.redirect_direction(restore_control("cancel"));
    }
    let matches_receipt = storage_receipt_current(bp, f, ui.ctx(), review.receipt, Some(&review.root), REVIEW_MAX_AGE);
    let staged = review.preview.as_ref().and_then(|v| v.as_ref().ok()).and_then(Option::as_ref);
    let collision = staged.is_some_and(|draft| restore_conflict(f, &review.root, draft.info.app_id));
    let status = if !matches_receipt { t!("Storage changed. Open the review again.").to_owned() }
        else if review.pending.is_some() { t!("Checking backup folder…").to_owned() }
        else if collision { t!("This game is already installed in this library folder or is busy.").to_owned() }
        else if let Some(stage) = staged {
            format!("{} · {}\n{}", stage.info.name, ui::bytes(stage.info.total_bytes), stage.folder.display())
        } else if let Some(Err(error)) = &review.preview { (*error).to_owned() }
        else { t!("Choose an Aurora or Steam backup folder. No files are written until you confirm.").to_owned() };

    let bounds = f.view.intersect(ui.clip_rect());
    if !bounds.is_positive() { return true; }
    let s = f.s;
    let p = ui.painter().with_clip_rect(bounds);
    let bg = if steam_skin { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let fg = if steam_skin { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    let card = Rect::from_center_size(bounds.center(), vec2(
        (bounds.width() * 0.94).min(680.0 * s), (bounds.height() * 0.96).min(345.0 * s),
    ));
    let inset = (25.0 * s).min(card.height() * 0.09).min(card.width() * 0.0625);
    let gap = 8.0 * s;
    let h = (50.0 * s).min(card.height() * 0.24);
    let y = card.bottom() - inset - h;
    let width = (card.width() - 2.0 * inset).max(1.0);
    let body = p.with_clip_rect(Rect::from_min_max(card.min, pos2(card.right(), y - gap)));
    p.rect_filled(bounds, CornerRadius::ZERO, Color32::from_black_alpha(180));
    p.rect_filled(card, paint::radius(6.0 * s), bg);
    let mut top = card.top() + inset;
    let target = format!("{}: {}", t!("Restore to library folder"), review.root.display());
    for (line, font) in [(t!("Restore game backup"), w::font_bold(24.0 * s)),
        (target.as_str(), w::font(19.0 * s)), (status.as_str(), w::font(18.0 * s))]
    {
        let shape = layout_wrapped(&body, line, font, fg, width, usize::MAX);
        let height = shape.size().y;
        body.galley(pos2(card.left() + inset, top), shape, fg);
        top += height + gap;
    }
    let cancel_id = restore_control("cancel");
    bp.preferred = Some(cancel_id);
    let enabled = matches_receipt && review.pending.is_none() && ui.is_enabled();
    let mut button = |index: f32, name, label, available: bool| {
        let button_width = ((width - 2.0 * gap) / 3.0).max(1.0);
        let rect = Rect::from_min_size(pos2(card.left() + inset + index * (button_width + gap), y), vec2(button_width, h));
        let hit = available.then(|| bp.focus.item(ui, restore_control(name), rect, bounds, Place::Bar));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        p.rect_filled(rect, paint::radius(4.0 * s), if focused { f.t.accent } else { f.t.surface_hover });
        paint::line(&p, rect.center(), Align2::CENTER_CENTER, label, w::font_semibold(17.0 * s),
            if !available { f.t.text_dim } else if focused { f.t.on_accent } else { fg }, rect.width());
        hit.is_some_and(|h| h.activated)
    };
    let choose = button(0.0, "choose", t!("Choose folder…"), enabled);
    let cancel = button(1.0, "cancel", t!("Cancel"), ui.is_enabled());
    let confirm = button(2.0, "confirm", t!("Restore"), enabled && staged.is_some() && !collision && top <= y);
    bp.settings.last_focus = bp.focus.current;
    match review_choice(cancel || ui.input(|i| i.key_pressed(egui::Key::Escape)), confirm, || {
        let Some(staged) = staged else {
            return Err(std::io::Error::other("missing restore review"));
        };
        // Command is enqueue-only; worker owns verification and terminal result.
        f.app.client.send(client::Command::RestoreGame {
            backup_dir: staged.folder.clone(), dest_library: review.root.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            selection: (staged.target.clone(), staged.info.clone()),
        });
        Ok(())
    }) {
        ReviewResult::Waiting => {
            if choose {
                review.preview = None;
                review.pending = Some(prepare_restore(f, ui.ctx(), review.root.clone()));
                bp.focus.redirect_direction(cancel_id);
                bp.settings.last_focus = Some(cancel_id);
            }
            ui.ctx().data_mut(|d| d.insert_temp(key, review));
            return true;
        }
        ReviewResult::Submitted(Ok(())) => reset_storage_probe(bp, ui.ctx()),
        ReviewResult::Submitted(Err(_)) | ReviewResult::Cancelled => {}
    }
    dismiss_restore_review(bp);
    ui.ctx().data_mut(|d| d.remove::<RestoreReview>(key));
    true
}

const CACHE_JOB: &str = "bp-storage-cache-job";
const EJECT_JOB: &str = "bp-storage-eject-job";
const EJECT_TICKET: &str = "bp-storage-eject-ticket";

#[derive(Clone)]
struct StorageJob {
    owner: u64,
    visit: u64,
    reply: Arc<Mutex<mpsc::Receiver<std::io::Result<()>>>>,
}

impl StorageJob {
    fn belongs_to(&self, owner: u64, visit: u64) -> bool {
        self.owner == owner && self.visit == visit
    }
}

fn storage_job_active(ctx: &egui::Context, name: &str) -> bool {
    ctx.data(|d| d.get_temp::<StorageJob>(Id::unique(name)).is_some())
}

fn start_storage_job(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, key: &str,
    run: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) {
    let (tx, rx) = mpsc::channel();
    ctx.data_mut(|d| d.insert_temp(Id::unique(key), StorageJob {
        owner: f.app.state.steam_id, visit: bp.page_since.to_bits(),
        reply: Arc::new(Mutex::new(rx)),
    }));
    let wake = ctx.clone();
    f.app._rt.spawn_blocking(move || {
        let _ = tx.send(run());
        wake.request_repaint_of(egui::ViewportId::ROOT);
    });
}

fn poll_storage_jobs(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) {
    for (name, success, failure) in [
        (CACHE_JOB, t!("Picture cache cleared"), t!("Could not clear picture cache")),
        (EJECT_JOB, t!("Removable drive ejected"), t!("Could not confirm that the drive was ejected")),
    ] {
        let key = Id::unique(name);
        let Some(job) = ctx.data(|d| d.get_temp::<StorageJob>(key)) else { continue };
        let result = match job.reply.lock().unwrap_or_else(|e| e.into_inner()).try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(MOUNT_CHECK_INTERVAL);
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => Err(std::io::Error::other("storage worker ended")),
        };
        ctx.data_mut(|d| d.remove::<StorageJob>(key));
        if name == CACHE_JOB {
            bp.settings.cache_clearing = false;
            reset_storage_probe(bp, ctx);
        }
        // Never advertise an old worker's result as the current user's/visit's.
        if !job.belongs_to(f.app.state.steam_id, bp.page_since.to_bits()) {
            continue;
        }
        if name == EJECT_JOB {
            refresh_eject_probe(bp, ctx);
            if result.is_ok() {
                f.actions.push(Action::ReloadLocal);
            }
        }
        f.actions.push(Action::Toast(if result.is_ok() { success } else { failure }.into()));
    }
}

fn start_picture_cache_clear(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) {
    if f.app.demo || bp.settings.cache_clearing || storage_job_active(ctx, CACHE_JOB) {
        return;
    }
    ctx.forget_all_images();
    bp.settings.cache_clearing = true;
    reset_storage_probe(bp, ctx);
    start_storage_job(bp, f, ctx, CACHE_JOB, || {
        // Preserve the existing picture-cache target; never accept a caller
        // path or let a directory link stand in for the application's cache.
        let path = crate::image_cache::dir();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path)?,
            Ok(_) => return Err(std::io::Error::other("invalid picture cache directory")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        std::fs::create_dir_all(&path)
    });
}

fn refresh_eject_probe(bp: &mut BigPicture, ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<(Instant, Option<Arc<str>>)>(Id::unique(STORAGE_MOUNTS)));
    reset_storage_probe(bp, ctx);
}

fn eject_observation_failure(coverage: MountCoverage<'_>) -> String {
    match coverage {
        MountCoverage::Unavailable | MountCoverage::Ambiguous => t!("Unavailable").into(),
        _ => t!("Storage changed").into(),
    }
}

#[derive(Clone)]
struct EjectReview {
    receipt: Instant,
    root: PathBuf,
    mount: PathBuf,
    identity: String,
}

fn append_eject_row(out: &mut Vec<Row>, receipt: Instant, entry: &StorageEntry, drive_label: &str) {
    let Some(mount) = entry.verified_removable_mount.clone() else { return };
    let kind = match entry.mount_summary.kind {
        hardware_info::StorageKind::InternalStorage => return,
        hardware_info::StorageKind::MicroSd => local::storage_ops::StorageDriveKind::MicroSd,
        hardware_info::StorageKind::ExternalUsb => local::storage_ops::StorageDriveKind::ExternalUsb,
    };
    let root = entry.path.clone();
    let key = storage_details::entry_key(&root) + "-eject";
    let label = format!("{drive_label} ({})", mount.display());
    out.push(Row::Button {
        key, icon: icons::DRIVES, label: format!("{} · {drive_label}", t!("Eject removable drive")),
        danger: true, checked: false,
        act: act(move |bp, f, ctx| {
            if storage_job_active(ctx, EJECT_JOB) { return; }
            let table = read_storage_mounts();
            let coverage = eject_mount(table.as_deref(), &mount);
            let MountCoverage::Unique(identity) = coverage else {
                refresh_eject_probe(bp, ctx);
                f.actions.push(Action::Toast(eject_observation_failure(coverage)));
                return;
            };
            if !live_storage_receipt(bp, f, ctx, receipt, &root) {
                refresh_eject_probe(bp, ctx);
                f.actions.push(Action::Toast(t!("Storage changed").into()));
                return;
            }
            ctx.data_mut(|d| d.insert_temp(Id::unique(EJECT_TICKET), EjectReview {
                receipt, root: root.clone(), mount: mount.clone(), identity: identity.to_owned(),
            }));
            bp.settings.eject_back_pending = false;
            ctx.data_mut(|d| d.remove::<EjectModalView>(eject_view_id()));
            bp.settings.eject_confirm = Some(EjectConfirmState {
                drive_id: storage_details::entry_key(&root), drive_label: label, mount_point: mount,
                kind, focus_confirm: false, error: None,
            });
        }),
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct EjectViewGeometry {
    bounds: Rect,
    body: Rect,
    cancel: Rect,
    confirm: Rect,
    text_scale: f32,
    pixels_per_point: f32,
    content_height: f32,
}

struct EjectModalLayout {
    card: Rect,
    geometry: EjectViewGeometry,
    body: Vec<std::sync::Arc<egui::Galley>>,
    footer: [std::sync::Arc<egui::Galley>; 2],
    gap: f32,
}

fn eject_modal_layout(
    p: &egui::Painter,
    bounds: Rect,
    s: f32,
    text_scale: f32,
    title: &str,
    label: &str,
    path: &str,
    error: Option<&str>,
    actions: [&str; 2],
) -> Option<EjectModalLayout> {
    if !bounds.is_finite() || !bounds.is_positive() {
        return None;
    }
    let card_max = bounds.shrink2(vec2(
        (24.0 * s).min(bounds.width() * 0.05),
        (24.0 * s).min(bounds.height() * 0.05),
    ));
    let width = card_max.width().min(540.0 * s);
    let side = (28.0 * s).min(width * 0.07);
    let gap = (10.0 * s).min(card_max.height() * 0.05).min(width * 0.05);
    let pad_y = (24.0 * s).min(card_max.height() * 0.08);
    let inner_w = width - 2.0 * side;
    let track_w = (8.0 * s).min(inner_w * 0.05);
    let font = |size, strong| {
        if strong { w::font_bold(size * s * text_scale) } else { w::font(size * s * text_scale) }
    };
    let galley = |value, font, max_width| {
        storage_details::storage_text_galley(p, value, font, max_width)
    };
    let text_width = inner_w - track_w - gap;
    if text_width < 1.0 {
        return None;
    }
    // Keep those three facts independent: an error never replaces the label
    // or exact path. The full title and metadata share one scroll clip.
    let mut body = vec![
        galley(title, font(24.0, true), text_width),
        galley(label, font(19.0, false), text_width),
        galley(path, font(19.0, false), text_width),
    ];
    if let Some(error) = error {
        body.push(galley(error, font(19.0, false), text_width));
    }
    let content_height = body.iter().map(|g| g.size().y).sum::<f32>()
        + gap * body.len().saturating_sub(1) as f32;
    let cell_pad = (9.0 * s).min(inner_w * 0.04);
    let pair_w = (inner_w - gap) * 0.5;
    let measure_actions = |width, pixels| {
        actions.map(|label| galley(label, w::font_semibold(pixels), width - 2.0 * cell_pad))
    };
    let action_size = 20.0 * s * text_scale;
    let pair = measure_actions(pair_w, action_size);
    let row_height = |g: &egui::Galley| (46.0 * s).max(g.size().y + 2.0 * gap);
    let pair_h = row_height(&pair[0]).max(row_height(&pair[1]));
    let fits = |g: &[std::sync::Arc<egui::Galley>; 2], w: f32| {
        g.iter().all(|g| g.size().x <= (w - 2.0 * cell_pad).max(1.0))
    };
    let room = card_max.height() - 2.0 * pad_y - gap;
    let body_floor = (30.0 * s).min(room * 0.16).max(1.0);
    let (stack, mut footer, mut first_h, mut second_h, mut footer_h) = if !fits(&pair, pair_w) || pair.iter().any(|g| g.rows.len() > 1) {
        let stack = measure_actions(inner_w, action_size);
        let first_h = row_height(&stack[0]);
        let second_h = row_height(&stack[1]);
        let total = first_h + gap + second_h;
        if fits(&stack, inner_w) && total + body_floor <= room {
            (true, stack, first_h, second_h, total)
        } else {
            (false, pair, pair_h, pair_h, pair_h)
        }
    } else {
        (false, pair, pair_h, pair_h, pair_h)
    };
    if !stack && (!fits(&footer, pair_w) || footer_h + body_floor > room) {
        // Only in exceptionally tight viewports, fit the short action words.
        // Do not shrink, clip or abbreviate the reviewed identity and error.
        for fraction in [0.9, 0.8, 0.7, 0.6, 0.55] {
            let compact = measure_actions(pair_w, action_size * fraction);
            let h = row_height(&compact[0]).max(row_height(&compact[1]));
            if fits(&compact, pair_w) && h + body_floor <= room {
                footer = compact;
                (first_h, second_h, footer_h) = (h, h, h);
                break;
            }
        }
    }
    if !fits(&footer, if stack { inner_w } else { pair_w }) || footer_h + body_floor > room {
        // A viewport too small to paint both controls fully is not actionable.
        return None;
    }
    let height = (content_height + gap + footer_h + 2.0 * pad_y)
        .max((250.0 * s).min(card_max.height()))
        .min(card_max.height());
    let card = Rect::from_center_size(card_max.center(), vec2(width, height));
    let left = card.left() + side;
    let footer_top = card.bottom() - pad_y - footer_h;
    let cell_width = if stack { inner_w } else { pair_w };
    let cancel = Rect::from_min_size(pos2(left, footer_top), vec2(cell_width, first_h));
    let confirm = Rect::from_min_size(
        if stack { pos2(left, cancel.bottom() + gap) } else { pos2(cancel.right() + gap, footer_top) },
        vec2(cell_width, second_h),
    );
    let body_clip = Rect::from_min_max(
        pos2(left, card.top() + pad_y), pos2(left + inner_w, footer_top - gap),
    );
    Some(EjectModalLayout {
        card, body, footer, gap,
        geometry: EjectViewGeometry {
            bounds, body: body_clip, cancel, confirm, text_scale,
            pixels_per_point: p.ctx().pixels_per_point(), content_height,
        },
    })
}

#[derive(Clone, Default)]
struct EjectModalView {
    geometry: Option<EjectViewGeometry>,
    blocked_frame: Option<u64>,
    retired_pointer: bool,
    retired_submit_key: bool,
    offset: f32,
}

impl EjectModalView {
    fn admit(
        &mut self, geometry: Option<EjectViewGeometry>, frame: u64,
        pointer_down: bool, pointer_edge: bool, submit_key: bool,
    ) -> bool {
        if self.geometry != geometry {
            self.geometry = geometry;
            self.blocked_frame = Some(frame);
            self.retired_pointer |= pointer_down || pointer_edge;
            self.retired_submit_key |= submit_key;
            // After a reflow, start at the same full identity, not an old
            // error-scrolled pixel offset now referring to a different line.
            self.offset = 0.0;
        }
        let old_edge = self.retired_pointer || self.retired_submit_key;
        self.retired_pointer &= pointer_down || pointer_edge;
        self.retired_submit_key &= submit_key;
        geometry.is_some() && self.blocked_frame != Some(frame) && !old_edge
    }
}

fn eject_view_id() -> Id { Id::unique("bp-storage-eject-view") }

fn restore_eject_opener(bp: &mut BigPicture, drive_id: &str) {
    let key = format!("{drive_id}-eject");
    let origin = Id::unique(("bp-set-row", STORAGE, key.as_str()));
    bp.focus.redirect_direction(origin);
    bp.settings.last_focus = Some(origin);
    bp.settings.rows_paused = Some(origin);
    bp.preferred = Some(origin);
}

fn dismiss_eject_view(bp: &mut BigPicture, ui: &Ui, drive_id: &str) {
    ui.ctx().data_mut(|d| {
        d.remove::<EjectReview>(Id::unique(EJECT_TICKET));
        d.remove::<EjectModalView>(eject_view_id());
    });
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    restore_eject_opener(bp, drive_id);
    ui.ctx().request_repaint();
}

fn consume_eject_view_back(bp: &mut BigPicture, ui: &Ui, drive_id: &str) -> bool {
    let reserved = std::mem::take(&mut bp.settings.eject_back_pending);
    let escape = ui.is_enabled()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if !reserved && !escape {
        return false;
    }
    dismiss_eject_view(bp, ui, drive_id);
    true
}



#[cfg(test)]
mod eject_view_tests {
    use super::*;

    #[test]
    fn w52_eject_measures_full_identity_and_error_with_a_fixed_footer() {
        let samples = [
            ("Eject removable drive", "Same volume", "The drive is still in use. ".repeat(14), ["Cancel", "Eject"]),
            ("弹出可移动驱动器", "同名扩展储存卷", "此可移动存储卷仍有应用在使用，请先关闭。".repeat(12), ["取消", "弹出"]),
            ("Извлечь съёмный диск", "Одинаковое имя", "Приложение всё ещё использует этот диск. ".repeat(12), ["Отмена", "Извлечь"]),
            ("Éjecter le périphérique amovible", "Même volume", "Une application utilise encore ce volume amovible. ".repeat(12), ["Annuler", "Éjecter"]),
            ("Expulsar unidad extraíble", "Mismo volumen", "Una aplicación todavía utiliza esta unidad extraíble. ".repeat(12), ["Cancelar", "Expulsar"]),
        ];
        let context = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&context);
        for (title, label, failure, buttons) in samples {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for size in [vec2(1024.0, 576.0), vec2(360.0, 220.0), vec2(248.0, 184.0)] {
                    let bounds = Rect::from_min_size(pos2(13.0, 21.0), size);
                    let paths = [
                        format!("/fixture/{}/same-name-A", "x".repeat(240)),
                        format!("/fixture/{}/same-name-B", "x".repeat(240)),
                    ];
                    let mut out = context.run_ui(
                        egui::RawInput { screen_rect: Some(bounds), focused: true, ..Default::default() },
                        |ui| for path in &paths {
                            let layout = eject_modal_layout(
                                ui.painter(), bounds, scale, scale, title, label, path, Some(&failure), buttons,
                            ).expect("complete footer at these scaled viewport sizes");
                            let g = layout.geometry;
                            assert!(bounds.contains_rect(layout.card));
                            assert!(layout.card.contains_rect(g.body));
                            assert!(layout.card.contains_rect(g.cancel) && layout.card.contains_rect(g.confirm));
                            assert!(g.cancel.top() >= g.body.bottom() && g.confirm.top() >= g.body.bottom());
                            assert!(!g.cancel.intersect(g.confirm).is_positive());
                            for (row, full) in layout.body.iter().zip([title, label, path.as_str(), failure.as_str()]) {
                                assert_eq!(row.job.text, full);
                                assert!(!row.elided);
                                assert!(row.size().x <= g.body.width());
                            }
                            assert!(layout.body[2].rows.len() > 1 && layout.body[3].rows.len() > 1);
                            let last_h = layout.body.last().unwrap().size().y;
                            assert!(g.content_height >= last_h);
                            // Clamp at the bottom: the final error baseline
                            // becomes visible without moving either action.
                            let bottom = g.body.top() - (g.content_height - g.body.height()).max(0.0) + g.content_height;
                            assert!(bottom <= g.body.bottom() + 0.01);
                            for (row, button) in layout.footer.iter().zip([g.cancel, g.confirm]) {
                                assert!(!row.elided && row.size().x <= button.width() && row.size().y <= button.height());
                            }
                        },
                    );
                    textures.finish(&mut out);
                }
            }
        }
    }

    #[test]
    fn w52_eject_reflow_retires_the_old_contact_and_submit_across_passes() {
        let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(232.0, 160.0));
        let base = EjectViewGeometry {
            bounds: r, body: r, cancel: r, confirm: r, text_scale: 1.0,
            pixels_per_point: 1.0, content_height: 410.0,
        };
        let moved = EjectViewGeometry { text_scale: 1.5, ..base };
        let mut state = EjectModalView::default();
        assert!(!state.admit(Some(base), 1, false, false, false));
        assert!(!state.admit(Some(base), 1, false, false, false));
        assert!(state.admit(Some(base), 2, false, false, false));
        state.offset = 370.0;
        assert!(!state.admit(Some(moved), 3, true, true, true));
        assert_eq!(state.offset, 0.0);
        assert!(!state.admit(Some(moved), 4, true, false, true));
        assert!(!state.admit(Some(moved), 5, false, true, true));
        assert!(!state.admit(Some(moved), 6, false, false, false));
        assert!(state.admit(Some(moved), 7, true, true, false));
        assert!(!state.admit(None, 8, true, false, false));
        assert!(!state.admit(Some(base), 9, false, true, false));
    }

    #[test]
    fn w52_eject_controller_back_clears_preview_and_returns_to_exact_opener() {
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Settings);
        bp.settings.open_at(STORAGE);
        let mount = PathBuf::from("/fixture/not-a-real-volume");
        bp.settings.eject_confirm = Some(EjectConfirmState {
            drive_id: "fixture-right".into(), drive_label: "same-name".into(), mount_point: mount.clone(),
            kind: local::storage_ops::StorageDriveKind::ExternalUsb, focus_confirm: true, error: None,
        });
        bp.focus.current = Some(Id::unique("bp-set-eject-confirm"));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let ticket_id = Id::unique(EJECT_TICKET);
        ctx.data_mut(|d| {
            d.insert_temp(ticket_id, EjectReview {
                receipt: Instant::now(), root: mount.clone(), mount: mount.clone(), identity: "synthetic".into(),
            });
            d.insert_temp(eject_view_id(), EjectModalView::default());
        });
        // Drive the real Back owner; this exercises no mount or eject branch.
        assert!(consume_active_settings_back(&mut bp));
        assert!(consume_active_settings_back(&mut bp)); // duplicate coalesces in the same pending bit
        assert_eq!(bp.page(), Page::Settings);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            if let Some(modal) = bp.settings.eject_confirm.take() {
                assert!(consume_eject_view_back(&mut bp, ui, &modal.drive_id));
            }
            assert!(!bp.settings.eject_back_pending);
        });
        textures.finish(&mut out);
        let exact = Id::unique(("bp-set-row", STORAGE, "fixture-right-eject"));
        assert_eq!(bp.focus.current, Some(exact));
        assert_eq!(bp.settings.last_focus, Some(exact));
        assert_eq!(bp.preferred, Some(exact));
        assert_eq!(bp.settings.rows_paused, Some(exact));
        assert_eq!(bp.page(), Page::Settings);
        assert!(bp.settings.eject_confirm.is_none());
        assert!(ctx.data(|d| d.get_temp::<EjectReview>(ticket_id)).is_none());
        assert!(ctx.data(|d| d.get_temp::<EjectModalView>(eject_view_id())).is_none());
    }
}


pub(super) fn show_eject_confirm_modal(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    steam_skin: bool,
) -> bool {
    poll_storage_jobs(bp, f, ui.ctx());
    if show_add_library_review(bp, ui, f, steam_skin) { return true; }
    if show_restore_review(bp, ui, f, steam_skin) { return true; }
    let Some(mut modal) = bp.settings.eject_confirm.take() else {
        return false;
    };
    use super::super::steam_ui::settings_paint;
    let screen = ui.ctx().content_rect();
    let bounds = screen.intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(bounds);
    if bounds.is_finite() && bounds.is_positive() {
        p.rect_filled(bounds, CornerRadius::ZERO, Color32::from_black_alpha(175));
    }
    if consume_eject_view_back(bp, ui, &modal.drive_id) {
        return true;
    }

    let s = primitives::sanitize_scale(f.s);
    let text_scale = settings_paint::text_scale_factor(settings_paint::native_text_scale_pct(ui.ctx()));
    let bg = if steam_skin { steam_skin_settings::COLOR_CONTENT_BG } else { f.t.surface };
    let text_col = if steam_skin { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    let dim_col = if steam_skin { steam_skin_settings::COLOR_TEXT_SECONDARY } else { f.t.text_dim };
    let radius = if steam_skin { CornerRadius::same(4) } else { paint::radius(14.0 * s) };
    let path = modal.mount_point.to_string_lossy();
    // The model retains its original reviewed label. Remove the legacy
    // appended path only in the view so it can be displayed in its own row.
    let path_suffix = format!(" ({path})");
    let label = modal.drive_label.strip_suffix(path_suffix.as_str()).unwrap_or(&modal.drive_label);
    let layout = eject_modal_layout(
        &p, bounds, s, text_scale, t!("Eject removable drive"), label, &path,
        modal.error.as_deref(), [t!("Cancel"), t!("Eject")],
    );
    let view_id = eject_view_id();
    let mut view = ui.ctx().data(|d| d.get_temp::<EjectModalView>(view_id)).unwrap_or_default();
    let frame = ui.ctx().cumulative_frame_nr();
    let (pointer_down, pointer_edge, submit_key) = ui.input(|i| {
        let primary = egui::PointerButton::Primary;
        (i.pointer.button_down(primary), i.pointer.button_pressed(primary) || i.pointer.button_released(primary),
            i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space))
    });
    let actionable = view.admit(layout.as_ref().map(|l| l.geometry), frame, pointer_down, pointer_edge, submit_key);
    if !actionable {
        // Retire the old edge while still registering the fresh geometry
        // for the next independent physical press.
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    let Some(layout) = layout else {
        ui.ctx().data_mut(|d| d.insert_temp(view_id, view));
        bp.settings.eject_confirm = Some(modal);
        return true;
    };
    let geo = layout.geometry;
    p.rect_filled(layout.card, radius, bg);
    p.rect_stroke(layout.card, radius, egui::Stroke::new(1.5, f.t.border), egui::StrokeKind::Inside);
    let max_offset = (geo.content_height - geo.body.height()).max(0.0);
    let drag = (max_offset > 0.0 && ui.is_enabled()).then(||
        ui.interact(geo.body, view_id.with("body"), egui::Sense::drag()));
    if max_offset > 0.0 && actionable && ui.is_enabled() {
        let wheel = if ui.rect_contains_pointer(geo.body) {
            ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y))
        } else { 0.0 };
        let page = ui.input_mut(|i| {
            let modifiers = egui::Modifiers::NONE;
            let down = i.consume_key(modifiers, egui::Key::PageDown);
            let up = i.consume_key(modifiers, egui::Key::PageUp);
            ((if down { 1.0 } else { 0.0 }) - (if up { 1.0 } else { 0.0 })) * geo.body.height() * 0.85
        });
        let drag = drag.map_or(0.0, |response| response.drag_delta().y);
        let delta = f.stick_scroll - wheel + page - drag;
        if delta.is_finite() {
            view.offset = (view.offset + delta).clamp(0.0, max_offset);
        }
    }
    view.offset = view.offset.clamp(0.0, max_offset);
    let body_painter = p.with_clip_rect(geo.body);
    let mut y = geo.body.top() - view.offset;
    for (index, row) in layout.body.into_iter().enumerate() {
        let h = row.size().y;
        let color = match index {
            0 => text_col,
            3 => f.t.danger,
            _ => dim_col,
        };
        if y < geo.body.bottom() && y + h > geo.body.top() {
            body_painter.galley(pos2(geo.body.left(), y), row, color);
        }
        y += h + layout.gap;
    }
    if max_offset > 0.0 {
        let h = geo.body.height();
        let thumb = (h * h / geo.content_height).max(8.0 * s).min(h);
        let y = geo.body.top() + (h - thumb) * view.offset / max_offset;
        let w = (3.0 * s).min(geo.body.width() * 0.03);
        p.rect_filled(
            Rect::from_min_size(pos2(geo.body.right() - w, y), vec2(w, thumb)),
            CornerRadius::same(2), dim_col,
        );
    }
    ui.ctx().data_mut(|d| d.insert_temp(view_id, view));

    let cancel_id = Id::unique("bp-set-eject-cancel");
    let confirm_id = Id::unique("bp-set-eject-confirm");
    if bp.focus.current != Some(cancel_id) && bp.focus.current != Some(confirm_id) {
        bp.focus.current = Some(if modal.focus_confirm { confirm_id } else { cancel_id });
    }
    bp.preferred = Some(cancel_id);
    let cancel_hit = bp.focus.item(ui, cancel_id, geo.cancel, bounds, Place::Bar);
    let confirm_hit = bp.focus.item(ui, confirm_id, geo.confirm, bounds, Place::Bar);
    modal.focus_confirm = confirm_hit.focused;

    let cancel_fill = if cancel_hit.focused { f.t.accent } else { f.t.surface_hover };
    let confirm_fill = if confirm_hit.focused { f.t.danger } else { f.t.surface_hover };
    p.rect_filled(geo.cancel, radius, cancel_fill);
    p.rect_filled(geo.confirm, radius, confirm_fill);
    let [cancel_label, confirm_label] = layout.footer;
    let center_text = |rect: Rect, galley: std::sync::Arc<egui::Galley>, color| {
        p.galley(rect.center() - galley.size() * 0.5, galley, color);
    };
    center_text(geo.cancel, cancel_label, if cancel_hit.focused { f.t.on_accent } else { text_col });
    center_text(geo.confirm, confirm_label, if confirm_hit.focused { Color32::WHITE } else { f.t.danger });

    let ticket_key = Id::unique(EJECT_TICKET);
    if actionable && cancel_hit.activated {
        dismiss_eject_view(bp, ui, &modal.drive_id);
        return true;
    }
    if actionable && confirm_hit.activated {

        let ticket = ui.ctx().data(|d| d.get_temp::<EjectReview>(ticket_key));
        ui.ctx().data_mut(|d| d.remove::<EjectReview>(ticket_key));
        let Some(ticket) = ticket.filter(|ticket| ticket.mount == modal.mount_point) else {
            refresh_eject_probe(bp, ui.ctx());
            f.actions.push(Action::Toast(t!("Storage changed").into()));
            return true;
        };
        let table = read_storage_mounts();
        let coverage = eject_mount(table.as_deref(), &ticket.mount);
        if coverage != MountCoverage::Unique(ticket.identity.as_str()) {
            refresh_eject_probe(bp, ui.ctx());
            f.actions.push(Action::Toast(eject_observation_failure(coverage)));
            return true;
        }
        if !live_storage_receipt(bp, f, ui.ctx(), ticket.receipt, &ticket.root) {
            refresh_eject_probe(bp, ui.ctx());
            f.actions.push(Action::Toast(t!("Storage changed").into()));
            return true;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let installed_games = &f.app.local.installations;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let installed_games = &f.app.local.games;

        let running_on_drive: Vec<u32> = f
            .app
            .state
            .playing
            .into_iter()
            .filter(|&app_id| {
                installed_games
                    .iter()
                    .any(|g| g.app_id == app_id && g.library.starts_with(&modal.mount_point))
            })
            .collect();
        let active_dl = active_download_id(&f.app.state);
        #[cfg(target_os = "linux")]
        let proc_mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        #[cfg(not(target_os = "linux"))]
        let proc_mounts = String::new();
        let is_symlink = std::fs::symlink_metadata(&modal.mount_point)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true);
        let drive_info = local::storage_ops::StorageDriveInfo {
            id: modal.drive_id.clone(),
            label: modal.drive_label.clone(),
            mount_point: modal.mount_point.clone(),
            kind: modal.kind,
            total_bytes: 0,
            available_bytes: 0,
            writable: true,
            mounted: true,
            filesystem: String::new(),
        };
        match local::storage_ops::plan_removable_drive_eject(
            &drive_info,
            &proc_mounts,
            &running_on_drive,
            active_dl,
            true,
            is_symlink,
        ) {
            Ok(plan) => {
                // /proc/mounts could have changed since the exact mountinfo
                // review. Never let an ancestor returned by its planner
                // stand in for the reviewed removable target.
                if plan.mount_point != ticket.mount {
                    refresh_eject_probe(bp, ui.ctx());
                    f.actions.push(Action::Toast(t!("Storage changed").into()));
                    return true;
                }
                #[cfg(target_os = "linux")]
                {
                    let argv = plan.argv;
                    let mount = ticket.mount;
                    let identity = ticket.identity;
                    refresh_eject_probe(bp, ui.ctx());
                    start_storage_job(bp, f, ui.ctx(), EJECT_JOB, move || {
                        let current = read_storage_mounts();
                        require_eject_identity(current.as_deref(), &mount, &identity)?;
                        let (program, args) = argv.split_first().ok_or_else(|| std::io::Error::other("no eject command"))?;
                        if !std::process::Command::new(program).args(args).status()?.success() {
                            return Err(std::io::Error::other("eject failed"));
                        }
                        let current = read_storage_mounts();
                        confirm_eject_absent(current.as_deref(), &mount, &identity)
                    });
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = (plan, ticket);
                    f.actions.push(Action::Toast(t!("Unavailable").into()));
                }
                return true;
            }
            Err(err) => {
                ui.ctx().data_mut(|d| d.insert_temp(ticket_key, ticket));
                modal.error = Some(err.to_string());
                modal.focus_confirm = false;
                bp.focus.current = Some(cancel_id);
            }
        }
    }
    bp.settings.eject_confirm = Some(modal);
    true
}

fn fresh_storage_cache(settings: &SettingsState, now: Instant) -> Option<(Instant, &[StorageEntry])> {
    if settings.storage_rx.is_some() || settings.cache_clearing { return None; }
    let (receipt, entries, _) = settings.storage_cache.as_ref()?;
    now.checked_duration_since(*receipt)
        .filter(|age| *age <= STORAGE_DETAILS_MAX_AGE)
        .map(|_| (*receipt, entries.as_slice()))
}

fn storage_entries_match_roots(entries: &[StorageEntry], current_roots: &[PathBuf]) -> bool {
    entries.len() == current_roots.len()
        && entries.iter().all(|entry| current_roots.iter().filter(|root| **root == entry.path).count() == 1)
        && current_roots.iter().all(|root| entries.iter().filter(|entry| entry.path == *root).count() == 1)
}

pub(super) fn usable_storage_cache<'a>(
    settings: &'a SettingsState, current_roots: &[PathBuf], now: Instant,
) -> Option<(Instant, &'a [StorageEntry])> {
    let (receipt, entries) = fresh_storage_cache(settings, now)?;
    storage_entries_match_roots(entries, current_roots).then_some((receipt, entries))
}

pub(super) fn storage_entry_root(entry: &StorageEntry) -> &std::path::Path {
    entry.path.as_path()
}

pub(super) fn storage_top_app_rows(entries: &[StorageEntry]) -> Vec<Row> {
    ranked_storage_rows(entries, false)
}

fn ranked_storage_rows(entries: &[StorageEntry], steam: bool) -> Vec<Row> {
    storage_top_apps::project(entries).into_iter().map(|app| {
        let heading = storage_top_apps::rank_heading(app.name, &storage_top_apps::recorded_bytes_label(app.measured_rank()),
            t!("Recorded across libraries").as_ref(), steam);
        let mut aux = Vec::new();
        for (label, bytes) in [t!("Shader cache"), t!("Compatdata"), t!("Workshop")]
            .into_iter().zip(app.aux_rank())
        {
            if bytes > 0 {
                aux.push(format!("{label} {}", storage_top_apps::recorded_bytes_label(bytes)));
            }
        }
        let aux = if aux.is_empty() { String::new() } else { format!(" · {}", aux.join(" / ")) };
        Row::Button {
            key: storage_top_apps::row_key(app.app_id),
            icon: icons::DRIVES,
            label: format!(
                "{} · {}: {}{} ({} / {})",
                heading,
                t!("Copies"),
                app.copy_count,
                aux,
                t!("Manage"),
                t!("Move"),
            ),
            danger: false,
            checked: false,
            act: Act::ManageStorageApp(app.app_id),
        }
    }).collect()
}

pub(super) fn open_storage_top_app_with(
    bp: &mut BigPicture, id: model::AppId, now: f64, clear_old_visit: impl FnOnce(&mut BigPicture),
) -> bool {
    if id == 0 || bp.page() != Page::Settings || bp.settings.section != STORAGE
        || bp.settings.storage_detail_parent.is_some()
    {
        return false;
    }
    bp.open(Page::GameManage(id), now);
    // The aggregate supplied only an AppID; it does not inherit an SD/internal
    // mount picked on another Launcher visit. The real Manage page still owns
    // its existing explicit Slot picker and all operation authorization.
    let opened = bp.page() == Page::GameManage(id);
    if opened {
        clear_old_visit(bp);
    }
    opened
}

pub(super) fn open_storage_top_app(bp: &mut BigPicture, id: model::AppId, now: f64) -> bool {
    open_storage_top_app_with(bp, id, now, |_bp| {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            _bp.slot = Default::default();
        }
    })
}

pub(super) fn storage_details_entry_row(receipt: Instant, entry: &StorageEntry, drive_label: &str) -> Row {
    storage_details_entry_row_for(
        storage_details::ReadOnlyLibrarySelection::from_visible_row(receipt, &entry.path),
        entry, drive_label,
    )
}

fn storage_details_entry_row_for(
    selected: storage_details::ReadOnlyLibrarySelection, entry: &StorageEntry, drive_label: &str,
) -> Row {
    Row::Button {
        key: selected.row_key(),
        icon: icons::DRIVES,
        label: format!("{} · {drive_label} · {}", t!("Library details"), entry.path.display()),
        danger: false,
        checked: false,
        act: Act::EnterStorageDetails(selected),
    }
}

fn storage_details_route_scope(bp: &BigPicture) -> bool {
    let usable = matches!(bp.page(), Page::Settings) && bp.settings.section == STORAGE
        && !bp.osk_open() && !bp.settings.network_details.is_open()
        && !bp.settings.steam_theme_nav.is_open() && bp.settings.eject_confirm.is_none()
        && bp.settings.signout_guard.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let usable = usable && bp.settings.wifi_modal.is_none();
    usable
}

pub(super) fn storage_details_scope(bp: &BigPicture) -> bool {
    bp.is_steam_skin() && storage_details_route_scope(bp)
}

pub(super) fn storage_details_open(bp: &BigPicture) -> bool {
    storage_details_route_scope(bp)
        && bp.settings.storage_detail_parent.as_ref()
            .is_some_and(|parent| parent.steam_skin == bp.is_steam_skin())
}

pub(super) fn stamp_storage_detail_session(bp: &mut BigPicture, f: &Frame) {
    if let Some(parent) = bp.settings.storage_detail_parent.as_mut() {
        if parent.owner.is_none() {
            parent.owner = crate::offline_ui::session_owner(&f.app.state);
        }
        if parent.login.is_none() && f.app.state.launch_epoch != 0 {
            parent.login = Some(f.app.state.launch_epoch);
        }
    }
}

pub(super) fn enter_storage_details(
    bp: &mut BigPicture, current_roots: &[PathBuf], now: Instant,
    selected: storage_details::ReadOnlyLibrarySelection,
) -> bool {
    if !storage_details_route_scope(bp) || bp.settings.storage_detail_parent.is_some() {
        return false;
    }
    // Non-Steam compat layout must supply a provable exact VolumeKey
    // (root + mount instance + receipt) rather than a bare path token.
    if !bp.is_steam_skin() && selected.volume().is_none() {
        return false;
    }
    let Some((receipt, entries)) = usable_storage_cache(&bp.settings, current_roots, now) else { return false };
    if selected.resolve(Some(receipt), entries, storage_entry_root).is_err() {
        return false;
    }
    let old_index = bp.settings.last_row_index;
    let scroll = bp.scroller("rows");
    let finite = |value: f32| if value.is_finite() { value.max(0.0) } else { 0.0 };
    let parent = StorageDetailParent {
        opened_at: Instant::now(),
        selected,
        copy: None,
        copy_rank: None,
        row_index: old_index,
        pos: finite(scroll.pos),
        target: finite(scroll.target),
        steam_skin: bp.is_steam_skin(),
        owner: None,
        login: None,
    };
    bp.settings.storage_detail_parent = Some(parent);
    bp.settings.storage_transition_focus = Some((storage_details::back_id(), Some(0)));
    let scroll = bp.scroller("storage-details");
    scroll.pos = 0.0;
    scroll.target = 0.0;
    true
}

pub(super) fn close_storage_details(bp: &mut BigPicture) -> bool {
    // This is the shared storage Back hook, before the launcher's page pop (both skins).
    if dismiss_library_review(bp) || dismiss_restore_review(bp) { return true; }
    if !storage_details_open(bp) {
        return false;
    }
    let Some(parent) = bp.settings.storage_detail_parent.take() else { return false };
    let row = parent.copy.as_ref().map_or_else(|| parent.selected.row_id(), |copy| copy.row_id());
    bp.settings.storage_transition_focus = Some((row, parent.row_index));
    bp.settings.storage_return_expected = Some(row);
    bp.settings.rows_paused = Some(row);
    let scroll = bp.scroller("rows");
    scroll.pos = parent.pos;
    scroll.target = parent.target;
    if let Some(anchor) = StorageCopyReturn::detail_refresh(bp, parent) {
        bp.settings.storage_copy_return = Some(anchor);
    }
    true
}

pub(super) fn apply_storage_transition_focus(bp: &mut BigPicture) {
    if let Some((id, index)) = bp.settings.storage_transition_focus.take() {
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = index;
    }
}

pub(super) fn check_storage_return_row(bp: &mut BigPicture, rows: &[Row]) {
    let Some(expected) = bp.settings.storage_return_expected.take() else { return };
    let exists = rows.iter().any(|row| match row {
        Row::Button { key, act: Act::Effect(_), .. } if key == RECORDED_STORAGE_ENTRY =>
            expected == recorded_storage_row(RECORDED_STORAGE_ENTRY),
        Row::Button { act: Act::EnterStorageDetails(selected), .. } =>
            selected.row_id() == expected,
        Row::Button { act: Act::InspectStorageCopy(copy), .. } => copy.row_id() == expected,
        _ => false,
    });
    if !exists {
        // If the root vanished or is currently rescanning after TTL/rev
        // invalidation, hold neutral Storage focus rather than another
        // library's actionable row. Any armed same-mount DetailRefresh anchor
        // waits for the settled fresh receipt.
        let neutral = nav_id(STORAGE);
        bp.focus.take_press();
        bp.focus.current = Some(neutral);
        bp.settings.last_focus = Some(neutral);
        bp.settings.last_row_index = None;
        bp.settings.rows_paused = None;
    }
}

pub(super) fn storage_selection_is_live(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    selected: &storage_details::ReadOnlyLibrarySelection,
) -> bool {
    live_storage_receipt(bp, f, ctx, selected.receipt(), selected.root())
        && selected.volume().is_some_and(|key| volume_key_observed(ctx, key))
}

pub(super) fn storage_details_selection_is_live(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    selected: &storage_details::ReadOnlyLibrarySelection,
) -> bool {
    let Some(key) = selected.volume() else { return false; };
    if !storage_details_route_scope(bp)
        || !storage_receipt_current(bp, f, ctx, key.receipt, None, STORAGE_DETAILS_MAX_AGE)
    {
        return false;
    }
    let Some(state) = storage_probe_state(ctx) else { return false; };
    let scan = state.lock().unwrap_or_else(|e| e.into_inner());
    scan.ticket == key.receipt
        && matches!(&scan.phase, ProbePhase::Ready { identities, readouts, .. }
            if identities.get(&key.root) == Some(&key.mount)
                && sampled_volume_readout(readouts, key.receipt, key).is_some())
}

fn observed_storage_copy(
    copy: &storage_details::StorageCopyRow, receipt: Instant, entries: &[StorageEntry],
) -> bool {
    copy.volume.resolve(Some(receipt), entries, storage_entry_root).ok()
        .filter(|entry| storage_details::entry_is_observed(entry))
        .and_then(|entry| storage_top_apps::unambiguous_copy(entry, copy.app_id))
        .is_some_and(|current| current.install_dir == copy.install_dir)
}

pub(super) fn inspect_storage_copy(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, copy: storage_details::StorageCopyRow,
) {
    if bp.settings.storage_detail_parent.is_some()
        || !live_storage_receipt(bp, f, ctx, copy.volume.receipt(), copy.volume.root())
        || !usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())
            .is_some_and(|(at, entries)| observed_storage_copy(&copy, at, entries))
    {
        return;
    }
    if !bp.is_steam_skin() {
        // The legacy view keeps its Manage route, but never retargets an
        // observed card onto another installation.
        if storage_manage_copy_is_current(bp, f, &copy) {
            open_storage_top_app(bp, copy.app_id, f.now);
        }
    } else if copy.volume.volume().is_some_and(|volume|
        storage_root_selection_current(bp, f, ctx, volume))
    {
        let rank = storage_copy_rank(bp, f, ctx, &copy);
        if enter_storage_details(bp, &f.app.local.libraries, Instant::now(), copy.volume.clone())
            && let Some(parent) = bp.settings.storage_detail_parent.as_mut()
        {
            parent.copy_rank = rank;
            parent.copy = Some(copy);
            stamp_storage_detail_session(bp, f);
            ctx.request_repaint();
        }
    }
}

fn exact_single_copy<'a>(
    copies: impl Iterator<Item = (model::AppId, &'a std::path::Path, &'a std::path::Path)>,
    request: &storage_details::StorageCopyRow,
) -> bool {
    let mut matching = copies.filter(|(id, _, _)| *id == request.app_id);
    let exact = matching.next().is_some_and(|(_, root, dir)|
        root == request.volume.root() && dir == request.install_dir.as_path());
    exact && matching.next().is_none()
}

fn storage_manage_copy_is_current(bp: &BigPicture, f: &Frame, copy: &storage_details::StorageCopyRow) -> bool {
    if f.app.demo || f.app.state.steam_id == 0 || f.app.state.phase != client::state::Phase::LoggedIn {
        return false;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let installs = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let installs = &f.app.local.games;
    // The established Manage host has a primary-copy path and a generic
    // copy picker, not a public exact-copy setter. Do not offer this handoff
    // for an ambiguous AppID or when that host would use a different copy.
    exact_single_copy(installs.iter().map(|g| (g.app_id, g.library.as_path(), g.install_dir.as_path())), copy)
        && bp.installation(f.app, copy.app_id).is_some_and(|g|
            g.library.as_path() == copy.volume.root() && g.install_dir == copy.install_dir)
}

// Only an exact received copy on the actual selected volume can open a
// review. This does not perform a filesystem operation or issue a command.
fn storage_shortcut_source(
    bp: &BigPicture, f: &mut Frame, ctx: &egui::Context, copy: &storage_details::StorageCopyRow,
) -> Option<(model::InstalledGame, bool)> {
    if f.app.exiting || f.app.demo || bp.in_game() || !storage_details_scope(bp)
        || bp.settings.storage_detail_parent.is_some() || bp.pin_modal_open()
        || bp.is_lock_screen_active() || bp.cloud_conflict.is_open() || bp.launch_dialog
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.game_gear_menu.is_some()
        || !crate::bigpicture::handoff::focused(ctx)
        || crate::offline_ui::session_owner(&f.app.state).is_none() || f.app.state.launch_epoch == 0
        || storage_job_active(ctx, EJECT_JOB)
        || !storage_selection_is_live(bp, f, ctx, &copy.volume)
        || !storage_manage_copy_is_current(bp, f, copy) {
        return None;
    }
    let (receipt, entries) = usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())?;
    if !observed_storage_copy(copy, receipt, entries) { return None; }
    let keys = volume_keys(ctx, receipt, entries);
    let preferred = exact_storage_preference(entries, bp.settings.storage_prefs.default_library_path.as_deref());
    let selected = &choose_volume(&keys, bp.settings.storage_volume_view.as_ref(), preferred)?.1;
    if copy.volume.volume() != Some(selected) { return None; }
    let game = bp.installation(f.app, copy.app_id)?.clone();
    if !matches!(game.state, model::InstallState::Installed | model::InstallState::UpdateRequired)
        || crate::builtin::is_soundtrack_app(&f.app.state, &f.app.local, game.app_id)
        || local::is_soundtrack(&game) {
        return None;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if f.app.local.incomplete_scans.contains(&game.library)
        || f.app.state.download_held(game.app_id)
        || crate::builtin::downloads::held_ui::worker_active(&f.app.state, game.app_id)
        || local::odin_storage::scanned_library(&game.library).is_err()
    { return None; }
    let move_available = keys.iter().any(|(_, key)| key.root != selected.root
        && key.mount.canonical != selected.mount.canonical && f.app.local.libraries.contains(&key.root));
    if !crate::bigpicture::screens::with_library(f.app, f.actions, |library, cx|
        !library.is_app_busy(cx, game.app_id) && !library.launch_dialog_pending()).unwrap_or(false) {
        return None;
    }
    Some((game, move_available && cfg!(all(target_os = "linux", target_arch = "aarch64"))))
}

pub(super) fn storage_shortcut_capabilities(
    bp: &BigPicture, f: &mut Frame, ctx: &egui::Context, copy: &storage_details::StorageCopyRow,
) -> (bool, bool) {
    storage_shortcut_source(bp, f, ctx, copy).map_or((false, false), |(_, can_move)| (true, can_move))
}

enum StorageReturnKind {
    ManageCopy {
        owner: model::SteamId,
        login: u64,
        copy: storage_details::StorageCopyRow,
        rank: Option<usize>,
        pos: f32,
        target: f32,
    },
    DetailRefresh {
        visit: u64,
        opened: u64,
        steam_skin: bool,
        owner: Option<model::SteamId>,
        login: Option<u64>,
        selected: storage_details::ReadOnlyLibrarySelection,
        copy: Option<storage_details::StorageCopyRow>,
        row_index: Option<usize>,
        pos: f32,
        target: f32,
    },
}

pub(super) struct StorageCopyReturn {
    kind: StorageReturnKind,
}

impl StorageCopyReturn {
    fn manage_copy(
        owner: model::SteamId, login: u64, copy: storage_details::StorageCopyRow,
        rank: Option<usize>, pos: f32, target: f32,
    ) -> Self {
        Self { kind: StorageReturnKind::ManageCopy { owner, login, copy, rank, pos, target } }
    }

    fn detail_refresh(bp: &BigPicture, parent: StorageDetailParent) -> Option<Self> {
        parent.selected.volume()?;
        Some(Self {
            kind: StorageReturnKind::DetailRefresh {
                visit: bp.page_focus_epoch,
                opened: bp.page_since.to_bits(),
                steam_skin: parent.steam_skin,
                owner: parent.owner,
                login: parent.login,
                selected: parent.selected,
                copy: parent.copy,
                row_index: parent.row_index,
                pos: parent.pos,
                target: parent.target,
            },
        })
    }

    pub(super) fn is_compat_detail_return(&self) -> bool {
        matches!(self.kind, StorageReturnKind::DetailRefresh { steam_skin: false, .. })
    }

    fn matches(&self, scope: storage_details::StorageRootFocusScope) -> bool {
        match &self.kind {
            StorageReturnKind::ManageCopy { owner, login, .. } => {
                *owner != 0 && *login != 0
                    && scope.owner == Some(*owner) && scope.login == *login
            }
            StorageReturnKind::DetailRefresh { visit, opened, owner, login, .. } => {
                *visit == scope.visit && *opened == scope.opened
                    && owner.is_none_or(|expected| scope.owner == Some(expected))
                    && login.is_none_or(|expected| scope.login == expected)
            }
        }
    }

    fn returning_volume(&self) -> Option<&storage_details::VolumeKey> {
        match &self.kind {
            StorageReturnKind::ManageCopy { copy, .. } => copy.volume.volume(),
            StorageReturnKind::DetailRefresh { selected, .. } => selected.volume(),
        }
    }
}

#[test]
fn m24g_storage_return_requires_current_signed_in_owner_and_login() {
    let key = test_volume_key("/fixture/original", 7, Instant::now());
    let copy = storage_details::StorageCopyRow {
        volume: storage_details::ReadOnlyLibrarySelection::from_volume(&key),
        app_id: 42, install_dir: key.root.join("Fixture"),
    };
    let origin = StorageCopyReturn::manage_copy(11, 15, copy, Some(2), 800.0, 820.0);
    let scope = storage_details::StorageRootFocusScope { visit: 1, opened: 2,
        owner: Some(11), login: 15, connection: Some(18), viewport: egui::ViewportId::ROOT };
    assert!(origin.matches(scope));
    assert!(!origin.matches(storage_details::StorageRootFocusScope { login: 16, ..scope }));
    assert!(!origin.matches(storage_details::StorageRootFocusScope { owner: Some(12), ..scope }));
    assert!(!origin.matches(storage_details::StorageRootFocusScope { owner: None, ..scope }));
    assert!(!origin.matches(storage_details::StorageRootFocusScope { login: 0, ..scope }));
}

fn storage_copy_rank(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    copy: &storage_details::StorageCopyRow) -> Option<usize> {
    let scope = storage_volume_visit(bp, f, ctx);
    ctx.data(|d| d.get_temp::<storage_details::StorageRootFocusVisit>(
        storage_details::StorageRootFocusVisit::key(ctx)))
        .and_then(|prior| prior.prior_rows(scope, ctx.cumulative_frame_nr())?.copy_rank(copy.row_id()))
}

fn storage_mount_matches(key: &storage_details::VolumeKey,
    observed: Option<(PathBuf, u64, u64)>, covering: Option<&str>) -> bool
{
    observed.is_some_and(|(canonical, dev, inode)| canonical == key.mount.canonical
        && dev == key.mount.dev && inode == key.mount.inode)
        && covering == Some(key.mount.mount.as_str())
}

fn storage_exact_mount_current(ctx: &egui::Context, copy: &storage_details::StorageCopyRow) -> bool {
    let Some(key) = copy.volume.volume() else { return false; };
    storage_exact_volume_current(ctx, key)
}

fn storage_exact_volume_current(ctx: &egui::Context, key: &storage_details::VolumeKey) -> bool {
    let Some(mounts) = storage_mounts(ctx, Instant::now(), true) else { return false; };
    let identity = storage_root_identity(&key.root, &mounts);
    let covering = identity.as_ref().and_then(|(root, _, _)| covering_mount(Some(&mounts), root).unique());
    storage_mount_matches(key, identity, covering)
}

pub(super) fn open_storage_shortcut_review(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, copy: storage_details::StorageCopyRow,
    owner: model::SteamId, login: u64, moving: bool,
) -> bool {
    if ctx.current_pass_index() != 0 || ctx.will_discard() || !bp.w21_settings_body_confirm_scope()
        || bp.focus.current != Some(copy.row_id()) || crate::offline_ui::session_owner(&f.app.state) != Some(owner)
        || login == 0 || login != f.app.state.launch_epoch { return false; }
    let Some((game, can_move)) = storage_shortcut_source(bp, f, ctx, &copy) else { return false; };
    if moving && !can_move || !storage_exact_mount_current(ctx, &copy) { return false; }
    let rank = storage_copy_rank(bp, f, ctx, &copy);
    let (pos, target) = { let scroll = bp.scroller("rows"); (scroll.pos, scroll.target) };
    let depth = bp.stack.len();
    bp.focus.take_press();
    bp.focus.set_first_page_entry(false);
    let opened = if moving {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let Ok(volume) = local::odin_storage::scanned_library(&game.library) else { return false; };
            if !storage_exact_mount_current(ctx, &copy) { return false; }
            bp.open_storage_move_picker(f, ctx, &game, volume)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { false }
    } else {
        let request = crate::bigpicture::manage::GearUninstallRequest::for_copy(owner, &game);
        if !storage_exact_mount_current(ctx, &copy) { return false; }
        bp.open_gear_uninstall_review(request, f.now);
        bp.stack.len() > depth && bp.page() == Page::GameManage(game.app_id)
    };
    if !opened { return false; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { bp.slot = Default::default(); } // only the proven unique primary copy
    bp.settings.storage_volume_view = copy.volume.volume().cloned();
    bp.settings.storage_copy_return = Some(StorageCopyReturn::manage_copy(owner, login, copy, rank, pos, target));
    true
}

fn find_unique_detail_return_row(
    rows: &[Row],
    old_selected: &storage_details::ReadOnlyLibrarySelection,
    old_copy: Option<&storage_details::StorageCopyRow>,
) -> Option<(Id, storage_details::VolumeKey)> {
    let old_key = old_selected.volume()?;
    if let Some(old_copy) = old_copy {
        let mut matches = rows.iter().filter_map(|row| match row {
            Row::Button { act: Act::InspectStorageCopy(copy), .. }
                if copy.app_id == old_copy.app_id && copy.install_dir == old_copy.install_dir =>
            {
                let key = copy.volume.volume()?;
                (key.same_instance(old_key) && key.receipt >= old_key.receipt)
                    .then(|| (copy.row_id(), key.clone()))
            }
            _ => None,
        });
        matches.next().filter(|_| matches.next().is_none())
    } else {
        let mut matches = rows.iter().filter_map(|row| match row {
            Row::Button { act: Act::EnterStorageDetails(selected), .. } => {
                let key = selected.volume()?;
                (key.same_instance(old_key) && key.receipt >= old_key.receipt)
                    .then(|| (selected.row_id(), key.clone()))
            }
            _ => None,
        });
        matches.next().filter(|_| matches.next().is_none())
    }
}

fn settle_storage_detail_return(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    scope: storage_details::StorageRootFocusScope,
    probe_settled: bool,
    projected: Option<&storage_details::StorageRootFocusRows>,
    rows: &[Row],
) -> bool {
    let Some(origin) = bp.settings.storage_copy_return.as_ref() else { return false; };
    let StorageReturnKind::DetailRefresh { steam_skin, .. } = &origin.kind else {
        return false;
    };
    let valid = origin.matches(scope) && *steam_skin == bp.is_steam_skin()
        && bp.page() == Page::Settings && bp.settings.section == STORAGE;
    if valid && !probe_settled {
        // Keep the one-shot anchor armed while the root rescans after expiry
        // or revision change; never auto-open details or activate a row.
        return false;
    }
    let Some(origin) = bp.settings.storage_copy_return.take() else { return false; };
    let StorageReturnKind::DetailRefresh { selected, copy, row_index, pos, target, .. } = origin.kind else {
        return false;
    };
    if !valid {
        return false;
    }
    if let Some((matched_id, matched_key)) = find_unique_detail_return_row(rows, &selected, copy.as_ref()) {
        // A one-shot Back is an input boundary even on a warm receipt:
        // apply_storage_transition_focus may already have restored the same
        // row, but the old detail gesture must not reach its newly active root.
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        bp.settings.pending_step = None;
        bp.settings.storage_return_expected = None;
        bp.settings.storage_transition_focus = None;
        if bp.is_steam_skin() {
            remember_storage_volume_intent(ctx, scope, &matched_key);
            bp.settings.storage_volume_view = Some(matched_key);
        }
        let scroll = bp.scroller("rows");
        if pos.is_finite() && target.is_finite() {
            scroll.pos = pos.max(0.0);
            scroll.target = target.max(0.0);
        } else {
            scroll.pos = 0.0;
            scroll.target = 0.0;
        }
        bp.focus.redirect_direction(matched_id);
        bp.settings.last_focus = Some(matched_id);
        bp.settings.last_row_index = row_index;
        bp.settings.rows_paused = Some(matched_id);
        ctx.request_repaint();
        return true;
    }
    // Original physical mount did not return (unplugged, replaced at the same
    // path, duplicate, or scan empty/failed). Never inherit focus or scroll
    // onto a replacement mount or another drive's actionable row.
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.settings.pending_step = None;
    bp.settings.storage_return_expected = None;
    bp.settings.storage_transition_focus = None;
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    let scroll = bp.scroller("rows");
    scroll.pos = 0.0;
    scroll.target = 0.0;
    let same_mount_tab = copy.as_ref().and_then(|_| {
        let old_key = selected.volume()?;
        projected.and_then(|p| p.selected.as_ref())
            .filter(|current| current.same_instance(old_key) && current.receipt >= old_key.receipt)
            .and_then(|_| projected.and_then(|p| p.selected_tab()))
    });
    let fallback = same_mount_tab.unwrap_or_else(|| nav_id(STORAGE));
    bp.focus.redirect_direction(fallback);
    bp.settings.last_focus = Some(fallback);
    ctx.request_repaint();
    true
}

fn storage_probe_settled(bp: &BigPicture, f: &Frame, ctx: &egui::Context, now: Instant) -> bool {
    storage_probe_state(ctx).is_some_and(|probe| {
        let scan = probe.lock().unwrap_or_else(|e| e.into_inner());
        let available = usable_storage_cache(&bp.settings, &f.app.local.libraries, now)
            .filter(|(receipt, _)| *receipt == scan.ticket).map(|(_, entries)| entries);
        matches!(root_storage_state(&scan.phase, available), RootStorageState::Ready
            | RootStorageState::Empty | RootStorageState::Failed)
    })
}

pub(super) fn restore_storage_detail_return_compat(
    bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, rows: &[Row],
) -> bool {
    let scope = storage_volume_visit(bp, f, ctx);
    let settled = storage_probe_settled(bp, f, ctx, Instant::now());
    settle_storage_detail_return(bp, ctx, scope, settled, None, rows)
}

// Consume a return only after the root takes input ownership and an actual
// full-scan result is available. Preview/retained rows cannot settle it.
pub(super) fn restore_storage_copy_anchor(bp: &mut BigPicture, f: &Frame,
    ctx: &egui::Context, projected: &storage_details::StorageRootFocusRows, rows: &[Row]) -> bool {
    let Some(origin) = bp.settings.storage_copy_return.as_ref() else { return false; };
    let scope = storage_volume_visit(bp, f, ctx);
    let ready = storage_probe_settled(bp, f, ctx, Instant::now());
    if matches!(origin.kind, StorageReturnKind::DetailRefresh { .. }) {
        return settle_storage_detail_return(bp, ctx, scope, ready, Some(projected), rows);
    }
    let valid = origin.matches(scope);
    if valid && !ready { return false; }
    let Some(origin) = bp.settings.storage_copy_return.take() else { return false; };
    let StorageReturnKind::ManageCopy { copy, rank, pos, target, .. } = origin.kind else {
        return false;
    };
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.settings.pending_step = None;
    bp.settings.storage_return_expected = None;
    bp.settings.storage_transition_focus = None;
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    let keep_volume = valid && copy.volume.volume().zip(projected.selected.as_ref())
        .is_some_and(|(old, selected)| old.same_instance(selected));
    if keep_volume && let Some(selected) = projected.selected.as_ref() {
        // Keep the user's original selected volume on subsequent frames too,
        // not merely while this one-shot bookmark happened to be present.
        remember_storage_volume_intent(ctx, scope, selected);
    }
    if projected.selected.is_none() {
        let exact_notice_shown=valid && storage_volume_unavailable(ctx,scope).is_some_and(|notice|{
            let Row::Info{label:expected_label,value:expected_value}=empty_storage_notice_row(&notice) else{return false;};
            rows.iter().any(|row|matches!(row,Row::Info{label,value} if label==&expected_label && value==&expected_value))
        });
        // The historical view is not a current tab/action ticket. Retain
        // only if this exact return and settled passive loss are visible,
        // so repeated empty paints retain their same-visit label.
        if !exact_notice_shown {bp.settings.storage_volume_view = None;}
    }
    let scroll = bp.scroller("rows");
    if keep_volume && pos.is_finite() && target.is_finite() {
        scroll.pos = pos.max(0.0);
        scroll.target = target.max(0.0);
    } else {
        scroll.pos = 0.0;
        scroll.target = 0.0;
    }
    let row = valid.then(|| projected.copy_return_focus(&copy, rank)).flatten();
    let id = row.unwrap_or_else(|| nav_id(STORAGE));
    bp.focus.redirect_direction(id);
    bp.settings.last_focus = Some(id);
    ctx.request_repaint();
    true
}

fn observed_storage_summary(entry: &StorageEntry) -> String {
    format_storage_detail(entry.summary, entry.breakdown.free_space_bytes
        .filter(|_| entry.breakdown.library == entry.path))
}

pub(super) fn storage_details_view(
    settings: &SettingsState, current_roots: &[PathBuf], now: Instant,
    selected: &storage_details::ReadOnlyLibrarySelection,
) -> Option<(Instant, storage_details::DetailView)> {
    usable_storage_cache(settings, current_roots, now)?;
    let storage_details::VolumeSnapshot::Ready { receipt, entries } =
        storage_volume_snapshot(settings, current_roots, now, selected)
    else {
        return None;
    };
    let entry = entries.first()?;
    let (mut games, _) = storage_top_apps::detail_games(entry);
    games.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.app_id.cmp(&b.app_id)));
    Some((receipt, storage_details::DetailView {
        library: entry.path.display().to_string(),
        summary: observed_storage_summary(entry),
        games,
    }))
}

/// Observe only the receipt the user opened; a newer pass must be opened anew.
fn storage_volume_snapshot<'a>(
    settings: &'a SettingsState, current_roots: &[PathBuf], now: Instant,
    selected: &storage_details::ReadOnlyLibrarySelection,
) -> storage_details::VolumeSnapshot<'a> {
    use storage_details::{Unavailable, VolumeSnapshot};
    let root = selected.root();
    if root.as_os_str().is_empty()
        || root.components().any(|c| matches!(c, std::path::Component::ParentDir))
        || !current_roots.iter().any(|candidate| candidate.as_path() == root)
    {
        return VolumeSnapshot::RootMissing;
    }
    if current_roots.iter().enumerate().any(|(i, root)| current_roots[..i].contains(root)) {
        return VolumeSnapshot::Duplicate;
    }
    if settings.storage_rx.is_some() {
        return VolumeSnapshot::Scanning;
    }
    if settings.cache_clearing {
        return VolumeSnapshot::Unavailable;
    }
    let Some((receipt, entries, _)) = settings.storage_cache.as_ref() else {
        return VolumeSnapshot::Unavailable;
    };
    if now.checked_duration_since(*receipt).is_none_or(|age| age > STORAGE_DETAILS_MAX_AGE) {
        return VolumeSnapshot::Expired;
    }
    if entries.iter().enumerate().any(|(i, entry)| {
        entries[..i].iter().any(|other| other.path == entry.path)
    }) {
        return VolumeSnapshot::Duplicate;
    }
    let entry = match selected.resolve(Some(*receipt), entries, storage_entry_root) {
        Ok(entry) => entry,
        Err(Unavailable::NoUsableSnapshot) => return VolumeSnapshot::Unavailable,
        Err(Unavailable::SnapshotChanged) => return VolumeSnapshot::Expired,
        Err(Unavailable::RootMissing) => return VolumeSnapshot::RootMissing,
        Err(Unavailable::DuplicateRoot) => return VolumeSnapshot::Duplicate,
    };
    if entries.len() != current_roots.len()
        || entries.iter().any(|entry| !current_roots.contains(&entry.path))
    {
        return VolumeSnapshot::Unavailable;
    }
    VolumeSnapshot::Ready { receipt: *receipt, entries: std::slice::from_ref(entry) }
}

#[cfg(test)]
mod volume_snapshot_tests {
    use super::*;
    use storage_details::VolumeSnapshot;

    fn entry(path: &std::path::Path) -> StorageEntry {
        StorageEntry {
            path: path.to_owned(), free_bytes: None, summary: Default::default(),
            breakdown: Default::default(), per_game: Default::default(), cached_copies: vec![],
            orphaned: Default::default(), mount_summary: Default::default(),
            verified_removable_mount: None,
        }
    }


    fn w53_storage_fixture(test: &str) -> bool {
        const CHILD: &str = "AURORA_W53_M29ZW_STORAGE_FIXTURE";
        const DONE: &str = "M29ZW_STORAGE_FIXTURE_DONE";
        if std::env::var_os(CHILD).is_some() { return true; }
        let home = tempfile::tempdir().unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", &format!("{module}::{test}"), "--nocapture",
            "--skip", "--demo", "--skip", "--no-local", "--skip", "--no-auto-login"])
            .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
        for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
            "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
            child.env(key, home.path());
        }
        let out = child.output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
        false
    }

    fn w53_storage_key(root: &std::path::Path, receipt: Instant, inode: u64) -> storage_details::VolumeKey {
        storage_details::VolumeKey {
            root: root.to_owned(), receipt,
            mount: storage_details::MountInstance { canonical: root.to_owned(), dev: 8, inode,
                mount: format!("41 1 8:1 / {} ro,nosuid,nodev - ext4 /dev/synthetic ro", root.display()) },
        }
    }

    fn w53_storage_probe(ctx: &egui::Context, bp: &BigPicture, at: Instant,
        keys: &[storage_details::VolumeKey], usage: local::storage_breakdown::VolumeStorageUsage)
    {
        let mounts: Arc<str> = Arc::from(keys.iter().map(|key| key.mount.mount.as_str())
            .collect::<Vec<_>>().join("\n"));
        let scope = ScanScope { visit: bp.page_since.to_bits(), owner: 71, login: 37,
            session_owner: Some(71), demo: true, inventory_rev: 1,
            libraries: keys.iter().map(|key| (key.root.clone(), Default::default())).collect(),
            mounts: Some(mounts.clone()) };
        let identities = keys.iter().map(|key| (key.root.clone(), key.mount.clone())).collect();
        let readouts = Arc::new(keys.iter().map(|key| (key.root.clone(),
            AccountedVolume {
                mount: key.mount.clone(), usage, app_usage_complete: true,
                media_owner: None, media_agreement: None, runtimes: Arc::from([]),
            })).collect());
        ctx.data_mut(|data| {
            data.insert_temp(Id::unique(STORAGE_MOUNTS), (at, Some(mounts)));
            data.insert_temp(Id::unique(STORAGE_SCAN), Arc::new(Mutex::new(StorageProbe {
                scope, ticket: at, phase: ProbePhase::Ready {
                    cache_size: None, identities, installable: Default::default(), readouts,
                }, retained: None, first: FirstVolumeProbe::new(at),
            })));
        });
    }

    #[test]
    fn w53_storage_rows_recorded_cross_library_rank_is_read_only_and_receipt_bound() {
        if !w53_storage_fixture("w53_storage_rows_recorded_cross_library_rank_is_read_only_and_receipt_bound") { return; }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let init = egui::Context::default();
        let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(init), None);
        assert!(app.demo && app.local.games.is_empty(), "fixture cannot spawn real Storage workers");
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.account = "synthetic-owner".into();
        app.state.steam_id = 71;
        app.state.launch_epoch = 37;
        app.local_rev = 1;
        let roots = [PathBuf::from("/fixture/a/SteamLibrary"), PathBuf::from("/fixture/b/SteamLibrary")];
        app.local.libraries = roots.to_vec();

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for (scale, screen_w) in [(1.0, 1280.0), (1.42, 740.0), (1.5, 530.0)] {
                    let ctx = egui::Context::default();
                    ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
                    ui::install_fonts_with(&ctx, false);
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut bp = BigPicture::default();
                    bp.open_settings_at(STORAGE, 1.0);
                    bp.skin.set_skin(ActiveSkin::SteamGameMode);
                    apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                    bp.sync_skin_with_ctx(&ctx);
                    let screen = Rect::from_min_size(pos2(0.0,0.0), egui::vec2(screen_w,1000.0));
                    let title = if lang == i18n::Lang::English { "Synthetic long title ".repeat(8) }
                        else { "\u{6E38}\u{620F}\u{7684}\u{957F}\u{672C}\u{5730}\u{5316}\u{6807}\u{9898}".repeat(9) };
                    let make = |root: &PathBuf, copies: &[(model::AppId,u64)], primary:bool| {
                        let mut e = entry(root);
                        e.breakdown.library = root.clone();
                        e.breakdown.games_bytes = copies.iter().map(|(_,bytes)| *bytes).sum();
                        e.free_bytes = primary.then_some(500);
                        e.breakdown.free_space_bytes = e.free_bytes;
                        e.mount_summary.total_bytes = 1000;
                        e.cached_copies = copies.iter().map(|(id,bytes)| storage_details::CachedCopy {
                            app_id:*id, base_bytes:*bytes,
                            name:if *id==42 { title.clone() } else { format!("App {id}") },
                            install_dir:root.join(format!("steamapps/common/{id}")),
                        }).collect();
                        e
                    };
                    let a = make(&roots[0], &[(42,60),(7,100)], true);
                    let b = make(&roots[1], &[(42,70),(99,130)], false);
                    let entries = vec![a.clone(), b.clone()];
                    let usage = VolumeStorageUsage {
                        capacity: local::storage_breakdown::VolumeCapacity::measured(1000,500),
                        categories:Some(local::storage_breakdown::VolumeCategoryTotals { games:360,
                            dlc:Some(0), ..Default::default() }),
                    };

                    // Only in-memory roots/mounts. The injected mount cache
                    // is always younger than the normal mount refresh guard.
                    // No storage path exists, is opened, mounted or scanned.
                    let keys = |at| {
                        let a = w53_storage_key(&roots[0], at, 100);
                        let mut b = w53_storage_key(&roots[1], at, 200);
                        b.mount.mount = a.mount.mount.clone(); // same physical volume, different exact root
                        [a,b]
                    };
                    let seed = |bp:&mut BigPicture, app:&crate::app::SteamApp, entries:Vec<StorageEntry>,
                        at:Instant, identities:VolumeIdentities, phase:ProbePhase, retained:Option<RetainedVolume>,
                        cache:bool| {
                        let scope_mounts:Arc<str> = Arc::from("synthetic mount receipt");
                        let mut libraries = app.local.libraries.iter().cloned().map(|r|(r,Default::default()))
                            .collect::<Vec<_>>();
                        libraries.sort_by(|(a,_),(b,_)|a.cmp(b));
                        let scope=ScanScope { visit:bp.page_since.to_bits(), owner:app.state.steam_id,
                            login:app.state.launch_epoch, session_owner:crate::offline_ui::session_owner(&app.state),
                            demo:app.demo, inventory_rev:app.local_rev, libraries, mounts:Some(scope_mounts.clone()) };
                        // The synthetic Ready phase independently owns its
                        // identities. Non-ready phases cannot inherit them.
                        if let ProbePhase::Ready { identities: received,.. } = &phase { assert_eq!(received,&identities); }
                        bp.settings.storage_cache = cache.then_some((at, entries,0));
                        ctx.data_mut(|d| {
                            d.insert_temp(Id::unique(STORAGE_MOUNTS),(Instant::now(),Some(scope_mounts)));
                            d.insert_temp(Id::unique(STORAGE_SCAN),Arc::new(Mutex::new(StorageProbe {
                                scope, ticket:at, phase, retained, first:FirstVolumeProbe::new(at),
                            })));
                        });
                    };
                    let make_ready = |at, variant| {
                        let [ka,kb] = keys(at);
                        let mut identities=VolumeIdentities::from([(ka.root.clone(),ka.mount.clone()),(kb.root.clone(),kb.mount.clone())]);
                        let mut readouts=std::collections::BTreeMap::from([
                            (ka.root.clone(),AccountedVolume { mount:ka.mount, usage, app_usage_complete:true,
                                media_owner:None, media_agreement:None, runtimes:Arc::from([]) }),
                            (kb.root.clone(),AccountedVolume { mount:kb.mount, usage, app_usage_complete:true,
                                media_owner:None, media_agreement:None, runtimes:Arc::from([]) }),
                        ]);
                        match variant {
                            1 => readouts.get_mut(&roots[1]).unwrap().app_usage_complete=false,
                            2 => { readouts.remove(&roots[1]); },
                            3 => identities.get_mut(&roots[1]).unwrap().inode+=1, // same path, stale prior mount sample
                            4 => { let alias=identities[&roots[0]].clone(); identities.insert(roots[1].clone(),alias); },
                            _ => (),
                        }
                        let readouts=Arc::new(readouts);
                        (identities.clone(), ProbePhase::Ready { cache_size:None, identities,
                            installable:Default::default(), readouts:readouts.clone() },readouts)
                    };
                    let mut draw = |bp:&mut BigPicture, app:&mut crate::app::SteamApp,
                        click:Option<&str>| -> Vec<Row> {
                        let mut rows=None;
                        let mut actions=Vec::new();
                        // Keep any otherwise expiring fixture mount cache
                        // current without consulting a real mount table.
                        ctx.data_mut(|d|d.insert_temp(Id::unique(STORAGE_MOUNTS),
                            (Instant::now(), Some(Arc::<str>::from("synthetic mount receipt")))));
                        let mut output=ctx.run_ui(egui::RawInput { screen_rect:Some(screen), focused:true,
                            ..Default::default() }, |ui| {
                            bp.focus.begin(ui,None,false);
                            let mut f=Frame { app, actions:&mut actions, t:ui::Theme::default(), s:scale,
                                view:screen,pad:20.0,now:1.0,x:false,y:false,lt:false,rt:false,
                                lb:false,rb:false,start:false,stick_scroll:0.0 };
                            let mut actual=storage_rows(bp,&mut f,ui.ctx());
                            if let Some(id)=click {
                                let requested=actual.iter().position(|r| matches!(r, Row::Button {key,..} if key==id));
                                if let Some(index)=requested {
                                    if let Row::Button {act:Act::Effect(effect),..}=actual.remove(index) {
                                        effect(bp,&mut f,ui.ctx());
                                    } else { panic!("rank interactions must be ordinary read-only effects"); }
                                } else { panic!("missing actual rank control: {id}"); }
                            }
                            rows=Some(actual);
                        });
                        textures.finish(&mut output);
                        assert!(actions.is_empty(), "the real fixture never submits disk or system actions");
                        rows.unwrap()
                    };
                    let app42=recorded_storage_app_key(42);
                    let app99=recorded_storage_app_key(99);
                    let app7=recorded_storage_app_key(7);
                    let ranked_keys=|rows:&[Row]| rows.iter().filter_map(|row|match row {
                        Row::Button { key, act:Act::Effect(_),.. } if key.starts_with("storage-recorded-rank-app-")=>Some(key.clone()),
                        _=>None,
                    }).collect::<Vec<_>>();
                    let label=|rows:&[Row],key:&str| rows.iter().find_map(|r|match r {
                        Row::Button {key:k,label,..} if k==key=>Some(label.clone()), _=>None,
                    }).unwrap();
                    let has_info=|rows:&[Row],heading:&str,value:&str| rows.iter().any(|r|matches!(r,
                        Row::Info {label,value:v} if label==heading && v.contains(value)));

                    let assert_single_rank_status = |rows: &[Row], status: &str| {
                        let notes: Vec<_> = rows.iter().filter_map(|r| match r {
                            Row::Info { label, value } if label == recorded_storage_status_label() => Some(value.as_str()),
                            _ => None,
                        }).collect();
                        assert_eq!(notes.len(), 1, "the only localized status is one focus/reveal target");
                        assert!(notes[0].contains(status) && notes[0].contains(t!("Read-only")),
                            "expected {status:?} and a read-only note, got {:?}", notes[0]);
                        assert!(ranked_keys(rows).is_empty(), "no stale AppID or action is available");
                    };

                    let at=Instant::now();
                    let (identities,phase,readouts)=make_ready(at,0);
                    let baseline=recorded_storage_projection(at,&roots,&entries,&identities,&readouts);
                    assert_eq!(baseline.apps.iter().map(|a|(a.app_id,a.bytes,a.copies.len())).collect::<Vec<_>>(),
                        [(42,130,2),(99,130,1),(7,100,1)]);
                    seed(&mut bp,&app,entries.clone(),at,identities,phase,None,true);
                    let original=draw(&mut bp,&mut app,None);
                    assert!(original.iter().any(|r|matches!(r,Row::StorageTabs {selected,..} if selected.root==roots[0])));
                    assert!(original.iter().any(|r|matches!(r,Row::Button {act:Act::InspectStorageCopy(copy),..} if copy.app_id==42)));
                    assert!(!original.iter().any(|r|matches!(r,Row::Button {act:Act::InspectStorageCopy(copy),..} if copy.app_id==99)));
                    assert!(ranked_keys(&original).is_empty());
                    bp.scroller("rows").pos=27.0;
                    bp.scroller("rows").target=31.0;
                    draw(&mut bp,&mut app,Some(RECORDED_STORAGE_ENTRY));
                    let actual=draw(&mut bp,&mut app,None);
                    assert_eq!(ranked_keys(&actual),[app42.clone(),app99.clone(),app7.clone()]);
                    let shared=label(&actual,&app42);
                    assert!(shared.starts_with(&format!("{} · {}: 2 · ",storage_top_apps::recorded_bytes_label(130),t!("Copies"))));
                    assert!(shared.ends_with(&title));
                    assert!(has_info(&actual,t!("Library folders"),"2/2"));
                    assert!(actual.iter().all(|r|matches!(r,Row::Info{..}|Row::Button{act:Act::Effect(_),..})),
                        "rank view has only textual expansions and Back, no capacity or disk actions");
                    let projection=storage_details::StorageRootFocusRows::from_rows(&actual);
                    let focus42=recorded_storage_row(&app42);
                    assert!(projection.contains(focus42));
                    draw(&mut bp,&mut app,Some(&app42));
                    let detail=draw(&mut bp,&mut app,None);
                    assert!(has_info(&detail,&roots[0].display().to_string(),&storage_top_apps::recorded_bytes_label(60)));
                    assert!(has_info(&detail,&roots[1].display().to_string(),&storage_top_apps::recorded_bytes_label(70)));
                    assert!(detail.iter().all(|r|matches!(r,Row::Info{..}|Row::Button{act:Act::Effect(_),..})));
                    assert_eq!(bp.focus.current,Some(focus42));

                    // No legacy action proof is granted to the complete
                    // co-volume secondary root. Partial/missing/mismatched
                    // current evidence on it cannot reuse its old bytes.
                    for variant in [1,2,3] {
                        let at=Instant::now();
                        let (identities,phase,_)=make_ready(at,variant);
                        seed(&mut bp,&app,entries.clone(),at,identities,phase,None,true);
                        let partial=draw(&mut bp,&mut app,None);
                        assert_eq!(ranked_keys(&partial),[app7.clone(),app42.clone()]);
                        assert!(label(&partial,&app42).starts_with(&format!("{} · {}: 1 · ",
                            storage_top_apps::recorded_bytes_label(60),t!("Copies"))));
                        assert!(has_info(&partial,t!("Library folders"),t!("Scan incomplete")));
                        assert!(label(&partial,&app42).contains(t!("Scan incomplete")));
                        assert!(has_info(&partial,t!("Library folders"),"1/2"));
                        assert!(!partial.iter().any(|r|matches!(r,Row::Info {label,..} if label==&roots[1].display().to_string())));
                        let next=storage_details::StorageRootFocusRows::from_rows(&partial);
                        assert_eq!(next.focus_after_change(Some(&projection),Some(focus42)),Some(focus42));
                    }

                    // A completely observed secondary root can also have
                    // an absent or contradictory inventory; neither counts.
                    let mut missing=entries.clone();
                    missing[1].cached_copies.clear();
                    let at=Instant::now();
                    let (identities,phase,_)=make_ready(at,0);
                    seed(&mut bp,&app,missing,at,identities,phase,None,true);
                    assert_eq!(ranked_keys(&draw(&mut bp,&mut app,None)),[app7.clone(),app42.clone()]);
                    let mut conflicting=entries.clone();
                    let mut conflict=conflicting[1].cached_copies[0].clone();
                    conflict.base_bytes=700;
                    conflicting[1].cached_copies.push(conflict);
                    let at=Instant::now();
                    let (identities,phase,_)=make_ready(at,0);
                    seed(&mut bp,&app,conflicting,at,identities,phase,None,true);
                    let conflict=draw(&mut bp,&mut app,None);
                    assert_eq!(ranked_keys(&conflict),[app99.clone(),app7.clone(),app42.clone()]);
                    assert!(has_info(&conflict,t!("Duplicate or unknown entries"),"1"));
                    assert!(label(&conflict,&app42).starts_with(&format!("{} · {}: 1 · ",
                        storage_top_apps::recorded_bytes_label(60),t!("Copies"))));
                    let mut duplicated=entries.clone();
                    let identical=duplicated[1].cached_copies[0].clone();
                    duplicated[1].cached_copies.push(identical);
                    let at=Instant::now();
                    let (identities,phase,_)=make_ready(at,0);
                    seed(&mut bp,&app,duplicated,at,identities,phase,None,true);
                    let identical=draw(&mut bp,&mut app,None);
                    assert_eq!(ranked_keys(&identical),[app42.clone(),app99.clone(),app7.clone()]);
                    assert_eq!(label(&identical,&app42),shared);
                    assert!(!has_info(&identical,t!("Library folders"),t!("Scan incomplete")));

                    // Aliased root identity is never counted twice.
                    let at=Instant::now();
                    let (identities,phase,_)=make_ready(at,4);
                    seed(&mut bp,&app,entries.clone(),at,identities,phase,None,true);
                    let alias=draw(&mut bp,&mut app,None);
                    assert!(ranked_keys(&alias).is_empty());
                    assert_single_rank_status(&alias, t!("Unknown"));
                    assert_eq!(bp.focus.current,Some(recorded_storage_row(RECORDED_STORAGE_ENTRY)));

                    // While the actual host has a previous paint-only
                    // receipt, the aggregate refuses it as an authority.
                    let previous=Instant::now();
                    let (old_ids,_,old_readouts)=make_ready(previous,0);
                    let retained=RetainedVolume { receipt:previous, entries:Arc::new(entries.clone()),
                        identities:old_ids,readouts:old_readouts };
                    let (_tx,rx)=mpsc::channel::<ScanOutput>();
                    seed(&mut bp,&app,entries.clone(),Instant::now(),Default::default(),
                        ProbePhase::Scanning(rx),Some(retained),false);
                    let scanning=draw(&mut bp,&mut app,None);
                    assert!(ranked_keys(&scanning).is_empty());
                    assert_single_rank_status(&scanning, t!("Scanning…"));
                    seed(&mut bp,&app,entries.clone(),Instant::now(),Default::default(),
                        ProbePhase::Failed,None,false);
                    let failed=draw(&mut bp,&mut app,None);
                    assert!(ranked_keys(&failed).is_empty());
                    assert_single_rank_status(&failed, t!("Unavailable"));

                    let at=Instant::now();
                    let (identities,phase,_)=make_ready(at,0);
                    seed(&mut bp,&app,entries.clone(),at,identities,phase,None,false);
                    let missing_receipt=draw(&mut bp,&mut app,None);
                    assert!(ranked_keys(&missing_receipt).is_empty());
                    let at=Instant::now();
                    let (identities,phase,_)=make_ready(at,0);
                    seed(&mut bp,&app,vec![a.clone(),a.clone()],at,identities,phase,None,true);
                    let duplicated_root=draw(&mut bp,&mut app,None);
                    assert_single_rank_status(&duplicated_root, t!("Unknown"));

                    // The same contradictory rows from another request are not
                    // even evidence of an unknown result for this request.
                    let previous = at - Duration::from_secs(1);
                    assert_ne!(previous, at);
                    bp.settings.storage_cache.as_mut().unwrap().0 = previous;
                    assert_single_rank_status(&draw(&mut bp,&mut app,None), t!("Unavailable"));

                    let at=Instant::now();
                    let (identities,phase,_)=make_ready(at,0);
                    let empty=roots.iter().map(|root|make(root,&[],false)).collect();
                    seed(&mut bp,&app,empty,at,identities,phase,None,true);
                    let empty=draw(&mut bp,&mut app,None);
                    assert_single_rank_status(&empty, t!("None found"));
                    assert!(ranked_keys(&empty).is_empty());

                    let at=Instant::now();
                    let (identities,phase,_)=make_ready(at,0);
                    seed(&mut bp,&app,entries.clone(),at,identities,phase,None,true);
                    let recovered=draw(&mut bp,&mut app,None);
                    assert_eq!(ranked_keys(&recovered),[app42.clone(),app99.clone(),app7.clone()]);
                    assert!(recovered.iter().any(|row| matches!(row,
                        Row::Button { key, checked: false, .. } if key == &app42)));
                    draw(&mut bp,&mut app,Some(&app42));
                    let freshly_expanded = draw(&mut bp,&mut app,None);
                    assert!(freshly_expanded.iter().any(|row| matches!(row,
                        Row::Button { key, checked: true, .. } if key == &app42)));
                    assert!(has_info(&freshly_expanded,&roots[1].display().to_string(),&storage_top_apps::recorded_bytes_label(70)));
                    draw(&mut bp,&mut app,Some(RECORDED_STORAGE_ENTRY));
                    assert_eq!((bp.scroller("rows").pos,bp.scroller("rows").target),(27.0,31.0));
                    assert_eq!(bp.focus.current,Some(recorded_storage_row(RECORDED_STORAGE_ENTRY)));
                    let returned=draw(&mut bp,&mut app,None);
                    assert!(ranked_keys(&returned).is_empty());
                    assert!(returned.iter().any(|r|matches!(r,Row::StorageTabs {selected,..} if selected.root==roots[0])));
                    check_storage_return_row(&mut bp, &returned);
                    assert_eq!(bp.focus.current,Some(recorded_storage_row(RECORDED_STORAGE_ENTRY)));
                    assert!(!reserve_recorded_storage_back(&mut bp));

                    // B and bridged Escape reach the same context-free root.
                    // Repeated input before the next paint cannot pop Settings.
                    draw(&mut bp,&mut app,Some(RECORDED_STORAGE_ENTRY));
                    draw(&mut bp,&mut app,Some(&app42));
                    assert!(consume_active_settings_back(&mut bp));
                    assert!(consume_active_settings_back(&mut bp));
                    let returned=draw(&mut bp,&mut app,None);
                    assert!(ranked_keys(&returned).is_empty());
                    assert!(returned.iter().any(|r|matches!(r,Row::StorageTabs {..})));
                    check_storage_return_row(&mut bp, &returned);
                    assert_eq!(bp.page(),Page::Settings);
                    assert_eq!(bp.settings.section,STORAGE);
                    assert_eq!(bp.focus.current,Some(recorded_storage_row(RECORDED_STORAGE_ENTRY)));
                    assert_eq!((bp.scroller("rows").pos,bp.scroller("rows").target),(27.0,31.0));
                    assert!(bp.settings.storage_rank_back.is_none());
                    assert!(!reserve_recorded_storage_back(&mut bp));

                    // A new launch/owner is not the previous ranking visit.
                    draw(&mut bp,&mut app,Some(RECORDED_STORAGE_ENTRY));
                    assert!(consume_active_settings_back(&mut bp));
                    app.state.launch_epoch=38;
                    app.state.steam_id=72;
                    let reentered=draw(&mut bp,&mut app,None);
                    assert!(ranked_keys(&reentered).is_empty());
                    let visit_key=recorded_storage_key(&ctx);
                    assert!(ctx.data(|d|d.get_temp::<RecordedStorageVisit>(visit_key)).is_none());
                    assert!(bp.settings.storage_rank_back.is_none());
                    assert!(bp.settings.storage_return_expected.is_none());
                    assert_eq!((bp.scroller("rows").pos,bp.scroller("rows").target),(0.0,0.0),
                        "a stale Back may not restore the previous owner's scroll");
                    app.state.launch_epoch=37;
                    app.state.steam_id=71;
                    draw(&mut bp,&mut app,Some(RECORDED_STORAGE_ENTRY));
                    assert!(bp.settings.storage_rank_back.is_some());
                    bp.settings.open_at(SYSTEM);
                    assert!(bp.settings.storage_rank_back.is_none());
                    assert!(!reserve_recorded_storage_back(&mut bp));
                }
            });
        }
        println!("M29ZW_STORAGE_FIXTURE_DONE");
    }

    #[test]
    fn w53_storage_copy_return_counts_unique_projection_ids_once() {
        if !w53_storage_fixture("w53_storage_copy_return_counts_unique_projection_ids_once") { return; }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
        assert!(app.demo && app.local.games.is_empty());
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.account = "synthetic-owner".into();
        app.state.steam_id = 71;
        app.state.launch_epoch = 37;
        let roots = [PathBuf::from("/fixture/a/SteamLibrary"), PathBuf::from("/fixture/b/SteamLibrary")];
        app.local.libraries = roots.to_vec();
        let mut bp = BigPicture::default();
        bp.open_settings_at(STORAGE, 1.0);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(900.0, 620.0));
        for total in [100u32, 2_000] {
            let now = Instant::now();
            let original = w53_storage_key(&roots[0], now, 1);
            let other = w53_storage_key(&roots[1], now, 2);
            bp.settings.storage_cache = Some((now, roots.iter().map(|r| entry(r)).collect(), 0));
            w53_storage_probe(&ctx, &bp, now, &[original.clone(), other.clone()], Default::default());
            let mk_copy = |key: &storage_details::VolumeKey, app_id, leaf: String| {
                storage_details::StorageCopyRow { app_id, install_dir: key.root.join(leaf),
                    volume: storage_details::ReadOnlyLibrarySelection::from_volume(key) }
            };
            let make_rows = |selected: &storage_details::VolumeKey, copies: &[storage_details::StorageCopyRow]| {
                let mut rows = vec![Row::StorageTabs {
                    tabs: [selected, if selected.root == other.root { &original } else { &other }].into_iter().map(|key| storage_details::VolumeTab {
                        key: key.clone(), title: "Steam Library".into(), capacity: "Known".into(),
                        read_only: true, preferred: false, kind: hardware_info::StorageKind::InternalStorage,
                    }).collect(), selected: selected.clone(),
                }];
                rows.extend(copies.iter().map(|copy| Row::Button {
                    key: copy.row_key(), icon: icons::DRIVES, label: "Same name".into(),
                    danger: false, checked: false, act: Act::InspectStorageCopy(copy.clone()),
                }));
                rows
            };
            let old = mk_copy(&original, 42, "original".into());
            let mut copies: Vec<_> = (0..total - 1).map(|i| mk_copy(&original, i + 100, format!("game-{i}"))).collect();
            copies.insert((total / 2) as usize, old.clone());
            let rank = (total / 2) as usize;
            let mut run = |selected: &storage_details::VolumeKey, expected, copies: &[storage_details::StorageCopyRow], pending| {
                let rows = make_rows(selected, copies);
                let projection = storage_details::StorageRootFocusRows::from_rows(&rows);
                bp.settings.storage_copy_return = Some(StorageCopyReturn::manage_copy(71, 37, old.clone(), Some(rank), 31.0, 49.0));
                let _ = storage_details::take_copy_return_work();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                    ..Default::default() }, |ui| {
                    let mut actions = Vec::new();
                    let frame = Frame { app: &mut app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                        view: screen, pad: 20.0, now: 1.0, x: false, y: false, lt: false, rt: false,
                        lb: false, rb: false, start: false, stick_scroll: 0.0 };
                    let (_tx, rx) = mpsc::channel();
                    if pending {
                        bp.settings.storage_rx = Some(rx);
                        assert!(!restore_storage_copy_anchor(&mut bp, &frame, &ctx, &projection, &rows));
                        assert!(bp.settings.storage_copy_return.is_some());
                        assert_eq!(storage_details::take_copy_return_work(), (0, 0));
                        bp.settings.storage_rx = None;
                    }
                    bp.focus.begin(ui, None, true);
                    assert!(restore_storage_copy_anchor(&mut bp, &frame, &ctx, &projection, &rows));
                    assert!(bp.settings.storage_copy_return.is_none());
                    assert_eq!(bp.focus.current, Some(expected));
                    assert!(!bp.focus.take_press());
                    assert!(actions.is_empty());
                });
                textures.finish(&mut out);
                let (reads, lookups) = storage_details::take_copy_return_work();
                assert_eq!(reads, copies.len() + 2, "read all projected IDs once");
                assert!(lookups <= copies.len() + 3, "unique membership lookup per viable candidate");
                assert_eq!(bp.scroller("rows").target, if selected.same_instance(&original) { 49.0 } else { 0.0 });
            };
            copies.swap(rank, total as usize - 1);
            run(&original, old.row_id(), &copies, true);
            copies.pop();
            let next = copies[rank].row_id();
            run(&original, next, &copies, false);
            copies.push(mk_copy(&original, 42, "same-root-replacement".into()));
            run(&original, next, &copies, false);
            copies.pop();
            copies.extend([old.clone(), old.clone()]);
            run(&original, next, &copies, false);
            copies.truncate(total as usize - 1);
            let remounted = w53_storage_key(&roots[0], now, 3);
            let mut replaced_mount: Vec<_> = copies.iter().map(|copy|
                mk_copy(&remounted, copy.app_id, copy.install_dir.file_name().unwrap().to_string_lossy().into_owned())).collect();
            replaced_mount.push(mk_copy(&remounted, 42, "original".into()));
            run(&remounted, replaced_mount[rank].row_id(), &replaced_mount, false);
            let moved = mk_copy(&other, 42, "other".into());
            let moved_rows = [moved.clone()];
            // The unrelated root is a focus hint only, never the old copy.
            run(&other, moved.row_id(), &moved_rows, false);
        }
        println!("M29ZW_STORAGE_FIXTURE_DONE");
    }

    #[test]
    fn w53_storage_detail_scroll_keeps_exact_extent_without_measuring_all_rows() {
        if !w53_storage_fixture("w53_storage_detail_scroll_keeps_exact_extent_without_measuring_all_rows") { return; }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        use super::super::super::steam_ui::settings_paint;
        use local::storage_breakdown::{VolumeCapacity, VolumeCategoryTotals, VolumeStorageUsage};
        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let roots = [PathBuf::from("/fixture/a/SteamLibrary"), PathBuf::from("/fixture/b/SteamLibrary")];
        for (total, lang) in [(100u32, i18n::Lang::SimplifiedChinese), (2_000, i18n::Lang::French)] {
            i18n::set_language(lang);
            let now = Instant::now();
            let key = w53_storage_key(&roots[0], now, 1);
            let other = w53_storage_key(&roots[1], now, 2);
            let mut bp = BigPicture::default();
            bp.open_settings_at(STORAGE, 1.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            let mut a = entry(&roots[0]);
            a.breakdown.library = roots[0].clone();
            a.breakdown.free_space_bytes = Some(0);
            a.breakdown.games_bytes = u64::from(total) * 250;
            a.cached_copies = (1..=total).map(|app_id| storage_details::CachedCopy {
                app_id, name: if app_id % 9 == 0 {
                    format!("一段很长的显示名称 {app_id} Édition française avec un nom qui occupe plusieurs lignes")
                } else { format!("Synthetic game {app_id}") },
                base_bytes: u64::from(app_id) * 430,
                install_dir: roots[0].join(format!("game-{app_id}")),
            }).collect();
            a.cached_copies.push(storage_details::CachedCopy {
                app_id: 1, name: "Conflicting copy".into(), base_bytes: 215,
                install_dir: roots[0].join("conflict"),
            });
            let mut b = entry(&roots[1]);
            b.breakdown.library = roots[1].clone();
            b.breakdown.free_space_bytes = Some(0);
            b.breakdown.games_bytes = 200;
            b.cached_copies = vec![storage_details::CachedCopy {
                app_id: 2, name: "Wrong root — do not draw".into(), base_bytes: 200,
                install_dir: roots[1].join("other-library-app"),
            }];
            bp.settings.storage_cache = Some((now, vec![a, b], 0));
            let sample = VolumeStorageUsage {
                capacity: VolumeCapacity::measured(2_000_000, 0),
                categories: Some(VolumeCategoryTotals { games: u64::from(total) * 250,
                    dlc: Some(0), ..Default::default() }),
            };
            w53_storage_probe(&ctx, &bp, now, &[key.clone(), other.clone()], sample);
            assert!(enter_storage_details(&mut bp, &roots, now,
                storage_details::ReadOnlyLibrarySelection::from_volume(&key)));
            apply_storage_transition_focus(&mut bp);
            let mut frame = |bp: &mut BigPicture, pct, width, stick, anchor, valid, check_extent| {
                settings_paint::publish_native_text_scale(&ctx, pct);
                let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(width, 560.0));
                let _ = storage_details::take_detail_work();
                let mut outcome = None;
                let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen),
                    ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                    if let Some(anchor) = anchor { bp.focus.redirect_direction(anchor); }
                    assert_eq!(draw_storage_details_body(bp, ui, screen, 18.0, 1.0,
                        &roots, now, false, valid, None, None, &[], stick, storage_details::DetailPresentation::default()), (false, None));
                    let geometry = storage_details::test_detail_geometry(&ctx);
                    let work = storage_details::take_detail_work();
                    if check_extent {
                        assert_eq!(storage_details::test_detail_full_extent(ui),
                            Some(true));
                    }
                    if anchor.is_some() {
                        assert_eq!(bp.focus.current, anchor);
                        assert!(bp.focus.focused().is_some(), "off-screen exact anchor remains registered");
                    }
                    outcome = Some((geometry, work));
                });
                textures.finish(&mut out);
                let texts: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                    _ => None,
                }).collect();
                assert!(!texts.iter().any(|text| text.contains("Wrong root") || text.contains("Conflicting copy")));
                if !valid { assert!(!texts.iter().any(|text| text.contains("Synthetic game"))); }
                outcome.unwrap()
            };
            let (base, cold) = frame(&mut bp, 100, 830.0, 0.0, None, true, true);
            let (count, extent, anchor) = base.unwrap();
            assert_eq!(count, total as usize - 1);
            assert_eq!(cold[0], 1);
            assert_eq!(cold[1], count + cold[3]);
            assert!(cold[2] < 24 && cold[3] < 24, "{cold:?}");
            bp.scroller("storage-details").pos = 900.0;
            bp.scroller("storage-details").target = 900.0;
            let (inertia, hot) = frame(&mut bp, 100, 830.0, 55.0, anchor, true, false);
            assert_eq!(inertia.unwrap().1, extent);
            assert_eq!(hot[0], 0);
            assert_eq!(hot[1], hot[3], "hot frames lay out just their visible game rows");
            assert!(hot[2] < 24 && hot[3] > 0 && hot[3] < 24, "{hot:?}");
            assert!(bp.scroller("storage-details").target > extent - 700.0,
                "host reveal reaches the full extent for the exact far anchor");
            // The scroller can now inspect the final viewport normally.
            let end_scroll = bp.scroller("storage-details").target;
            bp.scroller("storage-details").pos = end_scroll;
            let (end, end_work) = frame(&mut bp, 100, 830.0, 0.0, None, true, false);
            assert_eq!(end.unwrap().1, extent);
            assert_eq!(end_work[0], 0);
            assert!(end_work[2] < 24 && end_work[3] > 0 && end_work[3] < 24, "{end_work:?}");
            // Reflow uses the real local prefix and is the only list rescan.
            let (narrow, reflow) = frame(&mut bp, 150, 310.0, 0.0, None, true, false);
            assert!(narrow.unwrap().1 > extent);
            assert_eq!(reflow[0], 0);
            assert_eq!(reflow[1], count + reflow[3]);
            let (invalid, work) = frame(&mut bp, 150, 310.0, 0.0, None, false, false);
            assert!(invalid.is_none());
            assert_eq!(work, [0; 4], "invalid evidence cannot use old game measurements");
            assert_eq!(bp.focus.current, Some(storage_details::back_id()));
            // Independently measured zero available bytes was valid above;
            // an absent capacity is unknown and cannot certify the cached list.
            w53_storage_probe(&ctx, &bp, now, &[key, other], VolumeStorageUsage::default());
            let (unknown, work) = frame(&mut bp, 150, 310.0, 0.0, None, true, true);
            assert_eq!(unknown.unwrap().0, 0);
            assert_eq!(work, [1, 0, 0, 0]);
        }
        println!("M29ZW_STORAGE_FIXTURE_DONE");
    }

    #[test]
    fn w38_default_install_drive_catalog_excludes_removed_and_unproved_candidates() {
        let now = Instant::now();
        let a = PathBuf::from("/fixture/internal");
        let b = PathBuf::from("/fixture/removed");
        let c = PathBuf::from("/fixture/read-only");
        let mut a_entry = entry(&a);
        a_entry.breakdown.library = a.clone();
        a_entry.breakdown.free_space_bytes = Some(8);
        let mut c_entry = entry(&c);
        c_entry.breakdown.library = c.clone();
        c_entry.breakdown.free_space_bytes = Some(8);
        let entries = [a_entry, entry(&b), c_entry];
        let labels = [(a.display().to_string(), "Internal".into()),
            (b.display().to_string(), "Removed".into()), (c.display().to_string(), "Read only".into())];
        let admitted = std::collections::BTreeMap::from([(a.clone(), 1), (b.clone(), 2)]);
        let catalog = install_drive_catalog(now, &entries, &labels, &admitted);
        assert_eq!(catalog.iter().map(|choice| &choice.root).collect::<Vec<_>>(), vec![&a]);
        let saved = b.display().to_string();
        assert_eq!(install_drive_selected(&catalog, Some(&saved)), None);
        let value = install_drive_value(&catalog, Some(&saved), &entries, &labels);
        assert!(value.starts_with("Removed") && value.contains(t!("Drive unavailable")));
    }

    #[test]
    fn w53_default_install_drive_explains_disabled_automatic_until_writable_receipt() {
        let at = Instant::now();
        let a = w53_storage_key(std::path::Path::new("/fixture/card/SteamLibrary"), at, 11);
        let b = w53_storage_key(std::path::Path::new("/fixture/usb/SteamLibrary"), at, 12);
        let observed = |key: &storage_details::VolumeKey| {
            let mut e = entry(&key.root);
            e.breakdown.library = key.root.clone();
            e.breakdown.free_space_bytes = Some(8);
            e.free_bytes = Some(8);
            e
        };
        let entries = [observed(&a), observed(&b)];
        let labels = [(a.root.display().to_string(), "Card".into()), (b.root.display().to_string(), "USB".into())];
        let identities = VolumeIdentities::from([(a.root.clone(), a.mount.clone()), (b.root.clone(), b.mount.clone())]);
        let sample = |key: &storage_details::VolumeKey, capacity| AccountedVolume {
            mount: key.mount.clone(), usage: VolumeStorageUsage { capacity, ..Default::default() },
            app_usage_complete: false, media_owner: None, media_agreement: None, runtimes: Arc::from([]),
        };
        let capacity = local::storage_breakdown::VolumeCapacity::measured(16, 8);
        let reads = |first, second| Arc::new(std::collections::BTreeMap::from(
            [(a.root.clone(), first), (b.root.clone(), second)]));
        let read_only = reads(sample(&a, capacity), sample(&b, capacity));
        let unknown_capacity = reads(sample(&a, capacity), sample(&b, None));
        let mut older = b.clone();
        older.mount.inode -= 1;
        let stale = reads(sample(&a, capacity), sample(&older, capacity));
        let mut rw_identities = identities.clone();
        rw_identities.get_mut(&b.root).unwrap().mount =
            format!("42 1 8:2 / {} rw,nosuid,nodev - ext4 /dev/synthetic rw", b.root.display());
        let rw = storage_details::VolumeKey { mount: rw_identities[&b.root].clone(), ..b.clone() };
        let writable_unknown = reads(sample(&a, capacity), sample(&rw, capacity));
        assert!(!install_drive_only_read_only(at, &[], &identities, &read_only));
        assert!(!install_drive_only_read_only(at, &[observed(&a), observed(&a)], &identities, &read_only));

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let unadmitted = std::collections::BTreeMap::<PathBuf, u64>::new();
                for (mounts, readouts, note) in [
                    (&identities, &read_only, t!("All library folders are read-only.")),
                    (&identities, &unknown_capacity, t!("No verified writable library folder.")),
                    (&identities, &stale, t!("No verified writable library folder.")),
                    (&rw_identities, &writable_unknown, t!("No verified writable library folder.")),
                ] {
                    let catalog = install_drive_catalog(at, &entries, &labels, &unadmitted);
                    let value = install_drive_value(&catalog, None, &entries, &labels);
                    let only_ro = install_drive_only_read_only(at, &entries, mounts, readouts);
                    let row = ready_install_drive_row(at, catalog, None, value, false, only_ro,
                        |_, _, _, _, _| panic!("the disabled row cannot invoke a picker"));
                    assert!(matches!(row, Row::Choice { key, note: shown, value, at_start: true, at_end: true, step, .. }
                        if key == DEFAULT_INSTALL_DRIVE_ROW && shown == note
                            && value == t!("Automatic") && step.menu.is_none()));
                }

                let scanned = unavailable_install_drive(t!("Scanning…"), t!("Automatic").into());
                assert!(matches!(scanned, Row::Choice { note, step, .. }
                    if note == t!("Scanning…") && step.menu.is_none()));
                let blocked = ready_install_drive_row::<u64>(at, vec![], None, t!("Automatic").into(), true, true,
                    |_, _, _, _, _| panic!("blocked editing cannot invoke a picker"));
                assert!(matches!(blocked, Row::Choice { note, step, .. }
                    if note == default_install_drive_unavailable_note() && step.menu.is_none()));

                let saved = b.root.to_str().unwrap();
                let catalog = install_drive_catalog(at, &entries, &labels, &unadmitted);
                let value = install_drive_value(&catalog, Some(saved), &entries, &labels);
                let saved_row = ready_install_drive_row(at, catalog, Some(saved), value, false, true, |_, _, _, _, _| {});
                assert!(matches!(saved_row, Row::Choice { note, value, step, .. }
                    if note == default_install_drive_unavailable_note() && value.contains(t!("Drive unavailable"))
                        && step.menu.as_ref().is_some_and(|menu| menu.selected.is_none()
                            && menu.entries.len() == 1 && menu.entries[0].1 == t!("Automatic"))));

                let refreshed = at + Duration::from_millis(1);
                let admitted = std::collections::BTreeMap::from([(b.root.clone(), 2u64)]);
                let catalog = install_drive_catalog(refreshed, &entries, &labels, &admitted);
                let value = install_drive_value(&catalog, None, &entries, &labels);
                let restored = ready_install_drive_row(refreshed, catalog, None, value, false, false, |_, _, _, _, _| {});
                assert!(matches!(restored, Row::Choice { key, note, value, at_start: true, at_end: false, step, .. }
                    if key == DEFAULT_INSTALL_DRIVE_ROW && note == t!("Preferred Aurora library folder for new game installations.")
                        && value == t!("Automatic") && step.menu.as_ref().is_some_and(|menu| menu.selected == Some(0)
                            && menu.entries.len() == 2 && menu.entries[0].1 == t!("Automatic") && menu.entries[1].1 == "USB")));
            });
        }
    }

    #[test]
    fn w52_default_install_drive_old_preflight_cannot_restore_a_revoked_edit() {
        let expected = StorageUiPrefs { default_library_path: Some("/fixture/old".to_owned()) };
        let replacement = StorageUiPrefs { default_library_path: Some("/fixture/new".to_owned()) };
        let initial = (1u64, 2u64, 3u64);
        assert!(preference_edit_matches(initial, initial, &expected, &expected, false));
        assert!(!preference_edit_matches(initial, initial, &expected, &replacement, false));
        assert!(!preference_edit_matches(initial, (1, 4, 3), &expected, &expected, false));
        assert!(!preference_edit_matches(initial, (1, 2, 4), &expected, &expected, false));
        assert!(!preference_edit_matches(initial, initial, &expected, &expected, true));
    }

    #[test]
    fn w52_default_install_drive_automatic_is_independent_of_one_volume_and_exact_path() {
        let root = PathBuf::from("/fixture/single");
        let receipt = Instant::now();
        let one = InstallDriveChoice { root: root.clone(), label: "Fixture".into(), identity: 1, receipt };
        let (target, automatic) = install_drive_menu_target(std::slice::from_ref(&one), 0).unwrap();
        assert!(target.is_none() && automatic.default_library_path.is_none());
        let (target, explicit) = install_drive_menu_target(std::slice::from_ref(&one), 1).unwrap();
        assert_eq!(target.unwrap().root, root);
        assert_eq!(explicit.default_library_path.as_deref(), root.to_str());
        assert!(install_drive_menu_target(std::slice::from_ref(&one), 2).is_none());
        assert_eq!(install_drive_selected(&[one.clone(), one.clone()], root.to_str()), None);
        assert!(install_drive_menu_target::<i32>(&[], 0).unwrap().1.default_library_path.is_none());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let invalid = PathBuf::from(std::ffi::OsString::from_vec(b"/fixture/\xff".to_vec()));
            let lossy = invalid.to_string_lossy().into_owned();
            let bad = InstallDriveChoice { root: invalid, ..one };
            assert_eq!(install_drive_selected(std::slice::from_ref(&bad), Some(&lossy)), None);
            assert!(install_drive_menu_target(std::slice::from_ref(&bad), 1).is_none());
        }
    }

    #[test]
    fn w38_default_install_drive_confirmation_rechecks_receipt_and_admission() {
        let old = Instant::now();
        let now = old + STORAGE_DETAILS_MAX_AGE + Duration::from_secs(1);
        let previous = PathBuf::from("/fixture/previous").display().to_string();
        let root = PathBuf::from("/fixture/reviewed");
        let catalog = [InstallDriveChoice {
            root: root.clone(), label: "Reviewed".into(), identity: 8, receipt: old,
        }];
        let saved = StorageUiPrefs { default_library_path: Some(previous.clone()) };
        let live = std::collections::BTreeMap::from([(root.clone(), 8)]);
        let removed = std::collections::BTreeMap::new();
        let replaced = std::collections::BTreeMap::from([(root.clone(), 9)]);
        for (receipt, admitted) in [(now, &live), (old, &removed), (old, &replaced)] {
            let outcome = resolve_install_drive_pick(&catalog, None, ChoiceChange::Pick(0),
                |target| install_drive_receipt_matches(target, receipt, admitted),
                |_| panic!("stale or missing device must never reach native preflight"));
            assert!(matches!(outcome, InstallDrivePick::Reject));
            assert_eq!(saved.default_library_path.as_deref(), Some(previous.as_str()));
        }
        assert!(matches!(resolve_install_drive_pick(&catalog, None, ChoiceChange::Pick(8),
            |_| panic!("unknown ordinal must not choose a disk"),
            |_| panic!("unknown ordinal must not preflight")), InstallDrivePick::Reject));
        assert!(matches!(resolve_install_drive_pick(&catalog, None, ChoiceChange::Step(1),
            |_| panic!("stepping must not choose a disk"),
            |_| panic!("stepping must not preflight")), InstallDrivePick::Ignore));
        assert!(matches!(resolve_install_drive_pick(&catalog, None, ChoiceChange::Pick(0),
            |_| true, |_| false), InstallDrivePick::Reject)); // unplug during native recheck
        let mut checked = 0;
        let expired_after_probe = resolve_install_drive_pick(&catalog, None, ChoiceChange::Pick(0),
            |_| { checked += 1; checked == 1 }, |_| true);
        assert!(matches!(expired_after_probe, InstallDrivePick::Reject));
        assert_eq!(checked, 2);
        let outcome = resolve_install_drive_pick(&catalog, None, ChoiceChange::Pick(0),
            |target| install_drive_receipt_matches(target, old, &live), |_| true);
        let InstallDrivePick::Save(candidate) = outcome else { panic!("current, admitted disk may be selected") };
        let reviewed = root.display().to_string();
        assert_eq!(candidate.default_library_path.as_deref(), Some(reviewed.as_str()));
        // No storage or settings writes occur in this fixture.
        assert_eq!(saved.default_library_path.as_deref(), Some(previous.as_str()));
    }

    #[test]
    fn w38_default_install_drive_stale_menu_disables_confirm_and_returns_to_the_origin() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let row = Id::unique(("bp-set-row", STORAGE, DEFAULT_INSTALL_DRIVE_ROW));
        let mut bp = BigPicture::default();
        bp.open_settings_at(STORAGE, 0.5);
        let menu = |keys: &[&str]| choice(DEFAULT_INSTALL_DRIVE_ROW, "Default install drive", "", "Previous".into(),
            false, false, keyed_menu_step(keys.iter().map(|&key| (key.to_owned(), "Candidate".into())),
                None, |_, _, _, _| panic!("no persistence sink in the isolated fixture")));
        for expired in [unavailable_install_drive("Refresh", "Previous".into()), menu(&["next:internal"])] {
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let Row::Choice { label, value, step, .. } = menu(&["old:internal", "old:removed"])
                    else { return };
                let Some(options) = step.menu.clone() else { return };
                let origin = ListedChoiceOrigin { section: STORAGE, row, title: label, value, options };
                bp.settings.listed_dropdown.route_row(&ctx, origin, step, true);
                let opened = bp.settings.listed_dropdown.is_open();
                let stayed = !close_stale_install_drive_menu(&mut bp, &ctx, &[menu(&["old:internal", "old:removed"])]);
                let closed = close_stale_install_drive_menu(&mut bp, &ctx, std::slice::from_ref(&expired));
                let input_block = bp.settings.listed_dropdown.closed_this_frame(&ctx);
                let confirm = SettingsDropdownFrame { confirm: true, ..Default::default() };
                let no_pick = bp.settings.listed_dropdown.draw(ui, ui.max_rect(), 1.0, &confirm, None).is_none();
                result = Some((opened, stayed, closed, input_block, no_pick));
            });
            textures.finish(&mut output);
            assert_eq!(result, Some((true, true, true, true, true)));
            assert!(!bp.settings.listed_dropdown.is_open());
            assert_eq!(bp.focus.current, Some(row));
        }
        let Row::Choice { at_start, at_end, step, .. } = unavailable_install_drive("Refresh", "Previous".into())
            else { panic!("expected disabled setting row") };
        assert!(at_start && at_end && step.menu.is_none(), "no actionable confirmation can be opened");
    }

    #[test]
    fn w13_probe_does_not_claim_no_volumes_or_cache_bytes_without_a_receipt() {
        let idle = ProbePhase::Idle;
        let ready = ProbePhase::Ready { cache_size: None, identities: Default::default(), installable: Default::default(), readouts: Default::default() };
        assert_eq!(root_storage_state(&idle, None), RootStorageState::Scanning);
        assert_eq!(root_storage_state(&ProbePhase::Failed, Some(&[])), RootStorageState::Failed);
        assert_eq!(root_storage_state(&ready, None), RootStorageState::Scanning);
        assert_eq!(root_storage_state(&ready, Some(&[])), RootStorageState::Empty);
        assert_eq!(root_storage_state(&ready, Some(&[entry(std::path::Path::new("/fixture/internal"))])), RootStorageState::Ready);
        let ticket=Instant::now();
        assert!(storage_notice_ticket_matches(&ready,ticket,ticket));
        assert!(!storage_notice_ticket_matches(&ProbePhase::Failed,ticket,ticket));
        assert!(!storage_notice_ticket_matches(&idle,ticket,ticket));
        assert!(!storage_notice_ticket_matches(&ready,ticket,ticket+Duration::from_millis(1)));
    }

    #[test]
    fn w28_eject_same_path_overmount_never_means_absent_and_deeper_unique_wins() {
        let root = "1 0 0:1 / / rw - ext4 /dev/root rw";
        let first = "20 1 8:1 / /run/media/fixture/card rw - ext4 /dev/card rw";
        let second = "21 1 8:2 / /run/media/fixture/card rw - ext4 /dev/replacement rw";
        let deeper = "30 21 8:3 / /run/media/fixture/card/sub rw - ext4 /dev/sub rw";
        let card = std::path::Path::new("/run/media/fixture/card");
        let library = card.join("SteamLibrary");
        let sub = card.join("sub").join("SteamLibrary");
        for rows in [[first, second, deeper], [deeper, second, first]] {
            let table = format!("{root}\n{}\n{}\n{}", rows[0], rows[1], rows[2]);
            assert_eq!(covering_mount(Some(&table), &library), MountCoverage::Ambiguous);
            assert_eq!(covering_mount(Some(&table), &sub), MountCoverage::Unique(deeper));
            assert_eq!(eject_mount(Some(&table), card), MountCoverage::Ambiguous);
            assert!(require_eject_identity(Some(&table), card, first).is_err());
            assert!(confirm_eject_absent(Some(&table), card, first).is_err());
        }
        let nested_layer = "31 30 8:4 / /run/media/fixture/card/sub rw - ext4 /dev/sub2 rw";
        let table = format!("{root}\n{first}\n{deeper}\n{nested_layer}");
        assert_eq!(covering_mount(Some(&table), &sub), MountCoverage::Ambiguous);
    }

    #[test]
    fn w28_eject_unavailable_or_incomplete_snapshot_cannot_prove_disappearance() {
        let root = "1 0 0:1 / / rw - ext4 /dev/root rw";
        let original = "20 1 8:1 / /run/media/fixture/card rw - ext4 /dev/card rw";
        let card = std::path::Path::new("/run/media/fixture/card");
        let malformed = format!("{root}\n20 1 8:1 / /run/media/fixture/card");
        let no_root = "21 1 8:2 / /run/media/fixture/other rw - ext4 /dev/new rw";
        let duplicated = format!("{root}\n{root}");
        let fake_permission_error = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let rejected: std::io::Result<&str> = Err(fake_permission_error);
        for table in [rejected.ok(), Some(""), Some(malformed.as_str()), Some(no_root), Some(duplicated.as_str())] {
            assert_eq!(covering_mount(table, card), MountCoverage::Unavailable);
            assert!(require_eject_identity(table, card, original).is_err());
            assert!(confirm_eject_absent(table, card, original).is_err());
        }
    }

    #[test]
    fn w28_eject_exact_original_disappearance_requires_identity_not_replacement_or_move() {
        let root = "1 0 0:1 / / rw - ext4 /dev/root rw";
        let original = "20 1 8:1 / /run/media/fixture/card rw - ext4 /dev/card rw";
        let replacement = "21 1 8:1 / /run/media/fixture/card rw - ext4 /dev/card rw";
        let moved = "20 1 8:1 / /run/media/fixture/other rw - ext4 /dev/card rw";
        let card = std::path::Path::new("/run/media/fixture/card");
        let initial = format!("{root}\n{original}");
        assert!(require_eject_identity(Some(&initial), card, original).is_ok());
        assert!(confirm_eject_absent(Some(&initial), card, original).is_err());
        let replaced = format!("{root}\n{replacement}");
        assert!(require_eject_identity(Some(&replaced), card, original).is_err());
        assert!(confirm_eject_absent(Some(&replaced), card, original).is_err());
        let moved_table = format!("{root}\n{moved}");
        assert_eq!(eject_mount(Some(&moved_table), card), MountCoverage::Missing);
        assert!(confirm_eject_absent(Some(&moved_table), card, original).is_err());
        let remounted_elsewhere = format!("{root}\n31 1 8:1 / /run/media/fixture/elsewhere rw - ext4 /dev/card rw");
        assert_eq!(eject_mount(Some(&remounted_elsewhere), card), MountCoverage::Missing);
        assert!(confirm_eject_absent(Some(&remounted_elsewhere), card, original).is_err());
        assert_eq!(covering_mount(Some(root), card), MountCoverage::Missing);
        assert!(require_eject_identity(Some(root), card, original).is_err());
        assert!(confirm_eject_absent(Some(root), card, original).is_ok());
        assert!(confirm_eject_absent(Some(root), card, root).is_err());

        // /mnt is also a removable candidate. Its system ancestor cannot
        // stand in for the reviewed mount, nor may its metadata be used.
        let external = std::path::Path::new("/mnt/card");
        let mnt_mount = "25 1 8:1 / /mnt/card rw - ext4 /dev/card rw";
        let nested = external.join("SteamLibrary");
        assert_eq!(covering_mount(Some(root), &nested), MountCoverage::Unique(root));
        assert_eq!(eject_mount(Some(root), external), MountCoverage::Missing);
        assert!(require_eject_identity(Some(root), external, mnt_mount).is_err());
        assert!(confirm_eject_absent(Some(root), external, mnt_mount).is_ok());
        let run_media_parent = "4 1 0:5 / /run/media/fixture rw - tmpfs tmpfs rw";
        let table = format!("{root}\n{run_media_parent}");
        assert_eq!(covering_mount(Some(&table), card), MountCoverage::Missing);
    }

    #[test]
    fn w28_eject_mountinfo_path_escapes_are_decoded_once_and_prefix_is_component_safe() {
        let root = "1 0 0:1 / / rw - ext4 /dev/root rw";
        let original = r"20 1 8:1 / /run/media/fixture/card\040space\011tab\012line\134040 rw shared:7 - ext4 /dev/card rw";
        let card = PathBuf::from("/run/media/fixture/card space\ttab\nline\\040");
        let table = format!("{root}\n{original}");
        assert_eq!(mountinfo_record(original), Some((20, (8, 1), card.clone())));
        assert_eq!(covering_mount(Some(&table), &card.join("SteamLibrary")), MountCoverage::Unique(original));
        assert_eq!(eject_mount(Some(&table), &card), MountCoverage::Unique(original));
        assert!(require_eject_identity(Some(&table), &card, original).is_ok());
        let wrongly_decoded = PathBuf::from("/run/media/fixture/card space\ttab\nline ");
        assert_eq!(covering_mount(Some(&table), &wrongly_decoded), MountCoverage::Missing);
        let sibling = PathBuf::from("/run/media/fixture/card space\ttab\nline\\040extra");
        assert_eq!(covering_mount(Some(&table), &sibling), MountCoverage::Missing);
        assert!(confirm_eject_absent(Some(root), &card, original).is_ok());
    }

    #[test]
    fn w13_scan_ticket_rejects_unplug_remount_and_replaced_worker_before_accepting_retries() {
        let internal = PathBuf::from("/fixture/internal");
        let card = PathBuf::from("/run/media/fixture/card/SteamLibrary");
        let root = "1 0 0:1 / / rw - ext4 /dev/root rw";
        let removable = String::from(root) + "\n20 1 8:1 / /run/media/fixture/card rw - ext4 /dev/card rw";
        let remounted = String::from(root) + "\n21 1 8:1 / /run/media/fixture/card rw - ext4 /dev/card rw";
        assert!(covering_mount(Some(&removable), &card).unique().unwrap().starts_with("20 "));
        assert_eq!(covering_mount(Some(root), &card), MountCoverage::Missing, "leftover folder is not the removed drive");
        assert!(covering_mount(Some(&remounted), &card).unique().unwrap().starts_with("21 "));
        let wrong_prefix = PathBuf::from("/run/media/fixture/card2/SteamLibrary");
        assert_eq!(covering_mount(Some(&removable), &wrong_prefix), MountCoverage::Missing);
        let layered = removable.clone() + "\n" + remounted.lines().last().unwrap();
        assert_eq!(covering_mount(Some(&layered), &card), MountCoverage::Ambiguous, "ambiguous overmount is not absence");
        let scope = ScanScope { visit: 11, owner: 7, login: 4, session_owner: Some(7), demo: false, inventory_rev: 1, libraries: vec![
            (internal, Default::default()), (card.clone(), Default::default()),
        ], mounts: Some(Arc::from(removable)) };
        let mut detached = scope.clone();
        detached.mounts = Some(Arc::from(root));
        let mut returned = scope.clone();
        returned.mounts = Some(Arc::from(remounted));

        let old = Instant::now();
        let next = old + Duration::from_millis(10);
        assert!(same_receipt_scope(&scope, &scope, old, old));
        assert!(!same_receipt_scope(&scope, &detached, old, old));
        assert!(!same_receipt_scope(&scope, &returned, old, old));
        let mut inventory_replaced = scope.clone();
        inventory_replaced.inventory_rev += 1;
        assert!(!same_receipt_scope(&scope, &inventory_replaced, old, old));
        let mut relogged = scope.clone();
        relogged.login += 1;
        assert!(!same_receipt_scope(&scope, &relogged, old, old));
        assert!(!same_receipt_scope(&returned, &returned, old, next));
        let (stale_tx, stale_rx) = mpsc::channel::<ScanOutput>();
        let (fresh_tx, fresh_rx) = mpsc::channel::<ScanOutput>();
        let mut probe = StorageProbe { scope, ticket: old, phase: ProbePhase::Scanning(stale_rx), retained: None, first: FirstVolumeProbe::new(old) };
        let prior = std::mem::replace(&mut probe.phase, ProbePhase::Failed);
        let ProbePhase::Scanning(old_worker) = prior else { panic!("initial mock worker"); };
        assert!(stale_tx.send(Err(())).is_ok());
        assert!(old_worker.try_recv().unwrap().is_err());
        drop(old_worker);
        assert_eq!(root_storage_state(&probe.phase, None), RootStorageState::Failed);

        let old_identity = storage_details::MountInstance {
            canonical: card.clone(), dev: 1, inode: 7,
            mount: covering_mount(probe.scope.mounts.as_deref(), &card).unique().unwrap().to_owned(),
        };
        let new_identity = storage_details::MountInstance {
            mount: covering_mount(returned.mounts.as_deref(), &card).unique().unwrap().to_owned(),
            ..old_identity.clone()
        };
        assert_ne!(old_identity, new_identity);

        probe.phase = ProbePhase::Scanning(fresh_rx);
        probe.ticket = next;
        probe.scope = returned;
        assert!(stale_tx.send(Ok((vec![entry(&card)], Some(0), vec![],
            VolumeIdentities::from([(card.clone(), old_identity.clone())]), InstallDriveIdentities::new(), Default::default()))).is_err());
        assert!(fresh_tx.send(Ok((vec![entry(&card)], Some(7), vec![],
            VolumeIdentities::from([(card.clone(), new_identity.clone())]), InstallDriveIdentities::new(), Default::default()))).is_ok());
        let ProbePhase::Scanning(rx) = &probe.phase else { panic!("retry mock worker"); };
        let (entries, size, candidates, identities, installable, readouts) = rx.try_recv().unwrap().unwrap();
        assert_eq!(entries[0].path, card);
        assert_eq!(size, Some(7));
        assert!(candidates.is_empty());
        assert_eq!(identities.len(), 1);
        assert_eq!(identities.get(&card), Some(&new_identity));
        assert_ne!(identities.get(&card), Some(&old_identity));

        let key = storage_details::VolumeKey {
            root: card.clone(), mount: new_identity, receipt: next,
        };
        probe.phase = ProbePhase::Ready { cache_size: size, identities, installable, readouts };
        let state = Arc::new(Mutex::new(probe));
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique(STORAGE_SCAN), Arc::clone(&state)));
        assert!(volume_key_observed(&ctx, &key));

        // The mount-coverage side also permits a scan with no attested
        // identity. This is a separate result, not the remount receipt above.
        let (unverified_tx, unverified_rx) = mpsc::channel::<ScanOutput>();
        assert!(unverified_tx.send(Ok((vec![entry(&card)], Some(7), vec![],
            VolumeIdentities::new(), InstallDriveIdentities::new(), Default::default()))).is_ok());
        let (entries, size, candidates, identities, installable, readouts) = unverified_rx.try_recv().unwrap().unwrap();
        assert_eq!(entries[0].path, card);
        assert_eq!(size, Some(7));
        assert!(candidates.is_empty());
        assert!(identities.is_empty());
        state.lock().unwrap().phase = ProbePhase::Ready { cache_size: size, identities, installable, readouts };
        assert!(!volume_key_observed(&ctx, &key));
    }

    fn sample_volume_fixture(total: u64, available: u64) -> VolumeStorageUsage {
        VolumeStorageUsage {
            capacity: local::storage_breakdown::VolumeCapacity::measured(total, available),
            categories: None,
        }
    }

    fn sample_mount_fixture(root: &PathBuf, inode: u64, mount: &str) -> storage_details::MountInstance {
        storage_details::MountInstance { canonical: root.clone(), dev: 7, inode, mount: mount.to_owned() }
    }

    #[test]
    fn m34d_storage_media_receipts_bind_per_kind_content_to_the_accounted_mount() {
        use local::storage_breakdown::{VolumeCapacity, VolumeCategoryTotals, VolumeMediaState as State};
        let a = PathBuf::from("/synthetic/shared/A");
        let b = PathBuf::from("/synthetic/shared/B");
        let card = PathBuf::from("/synthetic/card");
        let owner = Some((41, 9));
        let mounts = VolumeIdentities::from([
            (a.clone(), sample_mount_fixture(&a, 10, "shared")),
            (b.clone(), sample_mount_fixture(&b, 11, "shared")),
            (card.clone(), sample_mount_fixture(&card, 12, "card")),
        ]);
        let volume = |roots, bytes| VolumeAccountSnapshot { roots, app_usage_complete: true,
            usage: VolumeStorageUsage { capacity: VolumeCapacity::measured(100_000, 50_000),
                categories: Some(VolumeCategoryTotals { games: 20_000, music: bytes,
                    media_state: State::Verified, ..Default::default() }) } };
        let key = |path: &str, ino| (PathBuf::from(path), (7u64, ino, 4096u64, 3i64, 4i64, (5i64, 6i64)));
        let first = key("/synthetic/one.png", 18);
        let second = key("/synthetic/two.png", 19);
        let captured: Arc<StorageMediaContent> = Arc::new([vec![first.clone()], vec![]]);
        let empty: Arc<StorageMediaContent> = Default::default();
        let changed = Arc::new([vec![first.clone(), second.clone()], vec![]]);
        let equal_size_replaced = Arc::new([vec![second.clone()], vec![]]);
        let same_path_new_version = Arc::new([vec![(first.0.clone(), (7,18,4096,3,4,(5,7)))], vec![]]);
        let moved_kind = Arc::new([vec![], vec![first.clone()]]);
        // Two category claims reference the same file, but the ledger counts it only once.
        let overlap = Arc::new([vec![first.clone()], vec![first]]);
        let bind = |witnesses: MediaContentByRoot, card_bytes| bind_volume_readouts_with_media(
            vec![volume(vec![a.clone(), b.clone()], 4096), volume(vec![card.clone()], card_bytes)],
            &mounts, &mounts, owner, &Default::default(), &witnesses);
        let readouts = bind(MediaContentByRoot::from([(a.clone(), captured.clone()), (card.clone(), empty.clone())]), 0);
        let sample = &readouts[&a];
        let state = |s: &AccountedVolume, who, live: Option<&Arc<StorageMediaContent>>|
            sampled_volume_usage_for_owner(s, who, live).categories.unwrap().media_state;
        let same_snapshot = Arc::new((*captured).clone()); // independent immutable enumeration
        assert_eq!(state(sample, owner, Some(&same_snapshot)), State::Verified);
        for live in [Some(&changed), Some(&equal_size_replaced), Some(&same_path_new_version), Some(&moved_kind), None] {
            assert_eq!(state(sample, owner, live), State::Unverified);
        }
        assert_eq!(state(sample, owner, Some(&same_snapshot)), State::Verified);
        assert!(Arc::ptr_eq(sample.media_agreement.as_ref().unwrap(), readouts[&b].media_agreement.as_ref().unwrap()));
        assert_eq!(state(&readouts[&b], owner, Some(&captured)), State::Verified);
        assert_eq!(state(&readouts[&card], owner, Some(&captured)), State::Unverified);
        assert_eq!(state(&readouts[&card], owner, Some(&empty)), State::Verified);
        assert_eq!(sampled_volume_usage_for_owner(&readouts[&card], owner, Some(&empty)).categories.unwrap().music, 0);
        for who in [None, Some((42,9)), Some((41,10))] {
            assert_eq!(state(sample, who, Some(&captured)), State::Unverified);
        }
        let overlap_samples = bind(MediaContentByRoot::from([(a.clone(), overlap.clone())]), 4096);
        let bytes = sampled_volume_usage_for_owner(&overlap_samples[&a], owner, Some(&overlap));
        assert_eq!(bytes.categories.unwrap().media_state, State::Verified);
        assert_eq!(bytes.categories.unwrap().music, 4096, "use the ledger, not 8192 browse bytes");
        assert_eq!(state(&overlap_samples[&card], owner, Some(&overlap)), State::Unverified,
            "no claim on this mount even with the same byte count and identical live content");
        let duplicates = bind(MediaContentByRoot::from([(a.clone(), captured.clone()), (b.clone(), captured.clone())]), 0);
        assert_eq!(state(&duplicates[&a], owner, Some(&captured)), State::Unverified);
    }

    #[test]
    fn w52_two_roots_one_accounted_volume_are_selectable_without_copy_authority() {
        let a = PathBuf::from("/fixture/volume/a");
        let b = PathBuf::from("/fixture/volume/b");
        let identities = VolumeIdentities::from([
            (a.clone(), sample_mount_fixture(&a, 1, "mount7")),
            (b.clone(), sample_mount_fixture(&b, 2, "mount7")),
        ]);
        let usage = sample_volume_fixture(120, 0);
        let readouts = bind_volume_readouts(vec![VolumeAccountSnapshot {
            roots: vec![a.clone(), b.clone()], usage, app_usage_complete: false,
        }], &identities, &identities);
        let receipt = Instant::now();
        let entries = [entry(&b), entry(&a)];
        let keys = paint_volume_keys(receipt, &entries, &identities, Some(&readouts));
        assert_eq!(keys.len(), 2);
        assert!(keys.iter().all(|(i, key)| key.root == entries[*i].path
            && sampled_volume(&readouts, receipt, key) == Some(usage)));
        assert!(entries.iter().all(|e| !storage_details::entry_is_observed(e)
            && e.cached_copies.is_empty() && e.verified_removable_mount.is_none()));
    }

    #[test]
    fn w52_equal_capacity_mounts_never_coalesce_or_cross_wire() {
        let a = PathBuf::from("/fixture/mount-a/root");
        let b = PathBuf::from("/fixture/mount-b/root");
        let identities = VolumeIdentities::from([
            (a.clone(), sample_mount_fixture(&a, 7, "mount-a")),
            (b.clone(), sample_mount_fixture(&b, 7, "mount-b")),
        ]);
        let mut first = sample_volume_fixture(120, 0);
        first.categories = Some(local::storage_breakdown::VolumeCategoryTotals::default());
        let second = sample_volume_fixture(120, 0);
        let readouts = bind_volume_readouts(vec![
            VolumeAccountSnapshot { roots: vec![b.clone()], usage: second, app_usage_complete: false },
            VolumeAccountSnapshot { roots: vec![a.clone()], usage: first, app_usage_complete: true },
        ], &identities, &identities);
        let receipt = Instant::now();
        let key = storage_details::VolumeKey { root: b.clone(), mount: identities[&b].clone(), receipt };
        assert_eq!(sampled_volume(&readouts, receipt, &key), Some(second));
        let cross_wired = storage_details::VolumeKey { mount: identities[&a].clone(), ..key };
        assert_eq!(sampled_volume(&readouts, receipt, &cross_wired), None);
        let cross_group = bind_volume_readouts(vec![VolumeAccountSnapshot {
            roots: vec![a,b], usage: first, app_usage_complete: true,
        }], &identities, &identities);
        assert!(cross_group.is_empty());
    }

    #[test]
    fn w52_late_receipt_and_replaced_root_cannot_repopulate_selected_card() {
        let a = PathBuf::from("/fixture/volume/a");
        let b = PathBuf::from("/fixture/volume/b");
        let before = VolumeIdentities::from([
            (a.clone(), sample_mount_fixture(&a, 1, "mount")),
            (b.clone(), sample_mount_fixture(&b, 2, "mount")),
        ]);
        let mut after = before.clone();
        after.get_mut(&b).unwrap().inode += 1;
        let sample = VolumeAccountSnapshot {
            roots: vec![a,b.clone()], usage: sample_volume_fixture(120, 100), app_usage_complete: false,
        };
        let old = bind_volume_readouts(vec![sample.clone()], &before, &before);
        let new = bind_volume_readouts(vec![sample], &before, &after);
        assert!(new.is_empty());
        let receipt = Instant::now();
        let old_b = storage_details::VolumeKey { root: b.clone(), mount: before[&b].clone(), receipt };
        assert!(sampled_volume(&old, receipt, &old_b).is_some());
        assert_eq!(sampled_volume(&old, receipt + Duration::from_nanos(1), &old_b), None);
        let remounted = storage_details::VolumeKey { mount: after[&b].clone(), ..old_b };
        assert_eq!(sampled_volume(&old, receipt, &remounted), None);
    }

    #[test]
    fn shared_volume_copy_inventory_requires_the_exact_complete_accounting_receipt() {
        let first = PathBuf::from("/fixture/a/Games");
        let second = PathBuf::from("/fixture/b/Games");
        let mount = |path: &PathBuf, inode| storage_details::MountInstance {
            canonical: path.clone(), dev: 11, inode, mount: "fixture-volume".into(),
        };
        let identities = VolumeIdentities::from([
            (first.clone(), mount(&first, 1)), (second.clone(), mount(&second, 2)),
        ]);
        let mut usage = sample_volume_fixture(120, 0);
        usage.categories = Some(local::storage_breakdown::VolumeCategoryTotals::default());
        let receipt = Instant::now();
        let selected = storage_details::VolumeKey { root: second.clone(),
            mount: identities[&second].clone(), receipt };
        let bind = |usage, app_usage_complete| bind_volume_readouts(vec![VolumeAccountSnapshot {
            roots: vec![first.clone(), second.clone()], usage, app_usage_complete,
        }], &identities, &identities);
        let complete = bind(usage, true);
        assert!(retain_measured_storage_copies(None, sampled_volume_readout(&complete, receipt, &selected)));
        for readouts in [bind(usage, false), bind(sample_volume_fixture(120, 0), true)] {
            let sample = sampled_volume_readout(&readouts, receipt, &selected);
            assert!(sample.is_some(), "valid capacity independently remains readable");
            assert!(!retain_measured_storage_copies(None, sample));
        }
        let changed = storage_details::VolumeKey { mount: mount(&second, 3), ..selected.clone() };
        assert!(sampled_volume_readout(&complete, receipt, &changed).is_none());
        assert!(sampled_volume_readout(&complete, receipt + Duration::from_nanos(1), &selected).is_none());
        assert!(!retain_measured_storage_copies(None, None));
        assert!(retain_measured_storage_copies(Some(0), None), "measured zero remains a valid legacy sentinel");
    }

    #[test]
    fn m24s_storage_summary_tracks_current_receipt_mount_and_library_once() {
        let a = PathBuf::from("/fixture/drive/shared-1");
        let b = PathBuf::from("/fixture/drive/shared-2");
        let other = PathBuf::from("/fixture/another-drive");
        let mut identities = VolumeIdentities::from([
            (a.clone(), sample_mount_fixture(&a, 1, "shared-mount")),
            (b.clone(), sample_mount_fixture(&b, 2, "shared-mount")),
            (other.clone(), sample_mount_fixture(&other, 1, "other-mount")),
        ]);
        let at = Instant::now();
        let initial = bind_volume_readouts(vec![
            VolumeAccountSnapshot { roots: vec![a.clone(), b.clone()],
                usage: sample_volume_fixture(200, 80), app_usage_complete: false },
            VolumeAccountSnapshot { roots: vec![other.clone()],
                usage: VolumeStorageUsage::default(), app_usage_complete: false },
        ], &identities, &identities);
        let entries = [entry(&b), entry(&other), entry(&a)];
        let first = paint_volume_keys(at, &entries, &identities, Some(&initial));
        for index in [0, 2] {
            assert_eq!(indexed_usage(&first, &initial, at, index), Some(sample_volume_fixture(200, 80)));
        }
        assert_eq!(indexed_usage(&first, &initial, at, 1), Some(VolumeStorageUsage::default()));
        let next = at + Duration::from_nanos(1);
        assert!(indexed_usage(&first, &initial, next, 0).is_none());

        // Same spelling, new mount, an old response and a duplicate row
        // cannot combine with the fresh selected-volume model.
        identities.get_mut(&b).unwrap().inode += 1;
        let replaced = paint_volume_keys(next, &entries, &identities, Some(&initial));
        assert!(indexed_usage(&replaced, &initial, next, 0).is_none());
        let latest = bind_volume_readouts(vec![
            VolumeAccountSnapshot { roots: vec![b.clone()], usage: sample_volume_fixture(64, 9),
                app_usage_complete: false },
        ], &identities, &identities);
        let updated = paint_volume_keys(next, &entries, &identities, Some(&latest));
        assert_eq!(indexed_usage(&updated, &latest, next, 0), Some(sample_volume_fixture(64, 9)));
        assert!(indexed_usage(&updated, &latest, next, 2).is_none());
        let duplicate = [entry(&b), entry(&b)];
        assert!(paint_volume_keys(next, &duplicate, &identities, Some(&latest)).is_empty());
    }

    #[test]
    fn w52_played_dates_accept_only_current_phase_owner_login_inventory_and_exact_mount() {
        let now = Instant::now();
        let root = PathBuf::from("/fixture/recent");
        let scope = ScanScope { visit: 1, owner: 7, login: 2, session_owner: Some(7), demo: false,
            inventory_rev: 3, libraries: vec![(root.clone(), Default::default())],
            mounts: Some(Arc::from("fixture mount")) };
        let mount = sample_mount_fixture(&root, 4, "fixture mount");
        let identities = VolumeIdentities::from([(root.clone(), mount.clone())]);
        let key = storage_details::VolumeKey { root: root.clone(), mount, receipt: now };
        let current = StorageCardScope { viewport: egui::ViewportId::ROOT, frame: 1, pass: 1,
            visit: scope.visit, owner: scope.owner, login: scope.login, inventory: scope.inventory_rev };
        let mut scan = StorageProbe { scope: scope.clone(), ticket: now, retained: None,
            first: FirstVolumeProbe::new(now), phase: ProbePhase::Ready { cache_size: None,
                identities: identities.clone(), installable: Default::default(), readouts: Default::default() } };
        assert!(played_receipt_current(&scan, current, &key, PlayedPhase::Ready, now));
        for stale in [
            StorageCardScope { owner: 8, ..current },
            StorageCardScope { login: 0, ..current },
            StorageCardScope { login: 9, ..current },
            StorageCardScope { inventory: 4, ..current },
            StorageCardScope { visit: 3, ..current },
        ] {
            assert!(!played_receipt_current(&scan, stale, &key, PlayedPhase::Ready, now));
        }
        let new_mount = storage_details::VolumeKey {
            mount: sample_mount_fixture(&root, 5, "fixture mount"), ..key.clone() };
        assert!(!played_receipt_current(&scan, current, &new_mount, PlayedPhase::Ready, now));
        let future = storage_details::VolumeKey { receipt: now + Duration::from_secs(1), ..key.clone() };
        assert!(!played_receipt_current(&scan, current, &future, PlayedPhase::Ready, now));
        assert!(!played_receipt_current(&scan, current, &key, PlayedPhase::Ready,
            now + STORAGE_DETAILS_MAX_AGE + Duration::from_nanos(1)));
        assert!(!played_receipt_current(&scan, current, &key, PlayedPhase::First, now));
        scan.scope.session_owner = None;
        assert!(!played_receipt_current(&scan, current, &key, PlayedPhase::Ready, now));
        scan.scope = scope.clone();
        let observed = RetainedVolume { receipt: now, entries: Arc::new(vec![entry(&root)]),
            identities, readouts: Default::default() };
        scan.phase = ProbePhase::Idle;
        scan.first.phase = FirstVolumePhase::Ready(observed.clone());
        assert!(played_receipt_current(&scan, current, &key, PlayedPhase::First, now));
        assert!(!played_receipt_current(&scan, current, &key, PlayedPhase::First, now + STORAGE_REFRESH_AGE));
        scan.retained = Some(observed);
        assert!(!played_receipt_current(&scan, current, &key, PlayedPhase::First, now));
        assert!(played_receipt_current(&scan, current, &key, PlayedPhase::Retained, now + STORAGE_REFRESH_AGE));
        assert!(!played_receipt_current(&scan, current, &key, PlayedPhase::Retained,
            now + STORAGE_DETAILS_MAX_AGE + Duration::from_nanos(1)));
        scan.scope.login += 1;
        assert!(!played_receipt_current(&scan, current, &key, PlayedPhase::Retained, now + STORAGE_REFRESH_AGE));
    }

    #[test]
    fn w50_refresh_preserves_only_same_scope_paint_and_single_flight() {
        let now = Instant::now();
        let root = PathBuf::from("/fixture/internal");
        let scope = ScanScope { visit: 1, owner: 7, login: 2, session_owner: Some(7), demo: false,
            inventory_rev: 3, libraries: vec![(root.clone(), Default::default())],
            mounts: Some(Arc::from("fixture mount")) };
        let identity = storage_details::MountInstance {
            canonical: root.clone(), dev: 1, inode: 4, mount: "fixture mount".into(),
        };
        let identities = VolumeIdentities::from([(root.clone(), identity.clone())]);
        let mut scan = StorageProbe { scope: scope.clone(), ticket: now, retained: None,
            first: FirstVolumeProbe::new(now), phase: ProbePhase::Ready { cache_size: None, identities, installable: Default::default(), readouts: Default::default() } };
        let mut observed = entry(&root);
        observed.breakdown.library = root.clone();
        observed.breakdown.free_space_bytes = Some(8);
        observed.free_bytes = Some(8);
        let mut cache = Some((now, vec![observed], 0));
        let old = storage_details::VolumeKey { root, mount: identity, receipt: now };
        let refresh = now + STORAGE_REFRESH_AGE;
        retire_volume_authority(&mut scan, &mut cache, scope.clone(), refresh);
        assert!(cache.is_none());
        assert!(matches!(scan.phase, ProbePhase::Idle));
        let retained = scan.retained.as_ref().expect("old presentation remains");
        assert_eq!(retained.receipt, old.receipt);
        assert_eq!(volume_keys_from_identities(retained.receipt, &retained.entries,
            &retained.identities).first().map(|(_,key)| key), Some(&old));
        let ctx = egui::Context::default();
        let state = Arc::new(Mutex::new(scan));
        ctx.data_mut(|d| d.insert_temp(Id::unique(STORAGE_SCAN), Arc::clone(&state)));
        assert!(!volume_key_observed(&ctx, &old));
        let retained_entries = Arc::clone(&state.lock().unwrap().retained.as_ref().unwrap().entries);
        assert!(volume_keys(&ctx, old.receipt, &retained_entries).is_empty());
        let mut scan = state.lock().unwrap();
        retire_volume_authority(&mut scan, &mut cache, ScanScope { session_owner: None, ..scope }, refresh);
        assert!(scan.retained.is_none());
        assert!(cache.is_none());

        static VOLUME: AtomicBool = AtomicBool::new(false);
        static IMAGE: AtomicBool = AtomicBool::new(false);
        let volume = ScanLease::acquire(&VOLUME).unwrap();
        let _picture = ScanLease::acquire(&IMAGE).unwrap();
        assert!(ScanLease::acquire(&VOLUME).is_none());
        assert!(ScanLease::acquire(&IMAGE).is_none());
        drop(volume);
        assert!(ScanLease::acquire(&VOLUME).is_some());
    }

    #[test]
    fn w51_retained_refresh_switch_and_sort_are_same_scope_presentation_only() {
        let now = Instant::now();
        let a = test_volume_key("/fixture/one/Games", 1, now);
        let b = test_volume_key("/fixture/two/Games", 2, now);
        use local::storage_breakdown::VolumeCapacity;

        let total = 10_000_000_000;
        let old_available = 123_456_789;
        let healthy_available = 8_000_000_000;
        let make_entry = |key: &storage_details::VolumeKey| {
            let mut observed = entry(&key.root);
            observed.breakdown.library = key.root.clone();
            let available = if key.root == a.root { old_available } else { healthy_available };
            observed.breakdown.free_space_bytes = Some(available);
            observed.free_bytes = Some(available);
            observed.mount_summary.total_bytes = total;
            observed.mount_summary.available_bytes = available;
            observed
        };
        let scope = ScanScope { visit: 1, owner: 7, login: 2, session_owner: Some(7), demo: false,
            inventory_rev: 3, libraries: vec![(a.root.clone(), Default::default()), (b.root.clone(), Default::default())],
            mounts: Some(Arc::from("fixture mount")) };
        let identities = VolumeIdentities::from([(a.root.clone(), a.mount.clone()), (b.root.clone(), b.mount.clone())]);
        let mut cache = Some((now, vec![make_entry(&a), make_entry(&b)], 0));
        let mut scan = StorageProbe { scope: scope.clone(), ticket: now, retained: None,
            first: FirstVolumeProbe::new(now), phase: ProbePhase::Ready { cache_size: None,
                readouts: Arc::new(identities.iter().map(|(root, mount)| (root.clone(),
                    AccountedVolume {
                        mount: mount.clone(), usage: VolumeStorageUsage::default(),
                        app_usage_complete: false, media_owner: None, media_agreement: None, runtimes: Arc::from([]),
                    })).collect()),
                identities, installable: Default::default() } };
        let health = |entry: &StorageEntry, capacity, refreshing, locale| {
            let Row::Info { label, value } =
                storage_drive_health_row(&entry.mount_summary, capacity, refreshing, locale)
            else { panic!("drive health must remain passive"); };
            assert_eq!(label, storage_drive_health_label());
            value
        };
        let refresh = now + STORAGE_REFRESH_AGE;
        retire_volume_authority(&mut scan, &mut cache, scope.clone(), refresh);
        assert!(cache.is_none(), "old scan is no longer authoritative");
        assert!(retained_storage_view_matches(&scan, &scope, refresh, Some(&a), None, &a, Some(&b)));
        assert!(retained_storage_view_matches(&scan, &scope, refresh, Some(&b), None, &b, None));
        assert!(!retained_storage_view_matches(&scan, &scope, refresh, Some(&b), None, &a, None),
            "old volume sort/copy must not follow the new selected tab");
        let replacement = storage_details::VolumeKey { mount: storage_details::MountInstance {
            inode: 99, ..b.mount.clone() }, ..b.clone() };
        assert!(!retained_storage_view_matches(&scan, &scope, refresh, Some(&a), None, &a, Some(&replacement)));
        let new_receipt = storage_details::VolumeKey { receipt: refresh, ..b.clone() };
        assert!(!retained_storage_view_matches(&scan, &scope, refresh, Some(&a), None, &a, Some(&new_receipt)));
        for changed in [ScanScope { login: 8, ..scope.clone() }, ScanScope { visit: 8, ..scope.clone() },
            ScanScope { inventory_rev: 8, ..scope.clone() }, ScanScope { mounts: None, ..scope.clone() }] {
            assert!(!retained_storage_view_matches(&scan, &changed, refresh, Some(&a), None, &a, Some(&b)));
        }
        assert!(!retained_storage_view_matches(&scan, &scope, refresh + SCAN_TIMEOUT, Some(&a), None, &a, Some(&b)));
        let retained = scan.retained.as_ref().unwrap();
        let keys = volume_keys_from_identities(retained.receipt, &retained.entries, &retained.identities);
        assert!(!selected_volume_matches(&keys, Some(&b), None, &a));
        assert!(selected_volume_matches(&keys, Some(&b), None, &b));
        let old_a = &retained.entries[0];
        let other_b = &retained.entries[1];
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let locale = hardware_info::DisplayLocale::current();
                let low = health(old_a, VolumeCapacity::measured(total, old_available), false, locale);
                assert!(low.contains(hardware_info::DriveHealthLevel::LowSpace.label(locale))
                    && low.contains("99%") && low.contains("123 MB"));
                assert_eq!(health(old_a, VolumeCapacity::measured(total, old_available), true, locale), t!("Scanning…"));
                assert_eq!(health(other_b, VolumeCapacity::measured(total, healthy_available), true, locale), t!("Scanning…"));
                let healthy = health(old_a, VolumeCapacity::measured(total, healthy_available), false, locale);
                assert!(healthy.contains(hardware_info::DriveHealthLevel::Healthy.label(locale))
                    && healthy.contains("20%") && healthy.contains("8.0 GB") && !healthy.contains("123 MB"));
                let zero = health(old_a, VolumeCapacity::measured(total, 0), false, locale);
                assert!(zero.contains(hardware_info::DriveHealthLevel::LowSpace.label(locale))
                    && zero.contains("100%") && zero.contains("0 MB"));
                for unobserved in [old_a, other_b] {
                    let text = health(unobserved, None, false, locale);
                    assert!(text.contains(hardware_info::DriveHealthLevel::Unavailable.label(locale))
                        && !text.contains('%') && !text.contains("0 MB") && !text.contains("123 MB"));
                }
            });
        }
        // The old A mount doesn't supply a sample for B, a replaced A, or
        // a new ticket. An unplugged A is no longer among the chosen keys.
        let a_replacement = storage_details::VolumeKey { mount: storage_details::MountInstance {
            inode: 99, ..a.mount.clone() }, ..a.clone() };
        let a_next = storage_details::VolumeKey { receipt: refresh, ..a.clone() };
        assert!(sampled_volume_readout(&retained.readouts, now, &a).is_some());
        assert!(sampled_volume_readout(&retained.readouts, now, &a_replacement).is_none());
        assert!(sampled_volume_readout(&retained.readouts, now, &a_next).is_none());
        assert!(!selected_volume_matches(&[(1, b.clone())], Some(&a), None, &a));
        let duplicate = vec![(0, b.clone()), (1, b.clone())];
        assert!(!selected_volume_matches(&duplicate, Some(&b), None, &b));
        // The exact same retained receipt does not become a live write/copy lease.
        let ctx = egui::Context::default();
        let state = Arc::new(Mutex::new(scan));
        ctx.data_mut(|data| data.insert_temp(Id::unique(STORAGE_SCAN), Arc::clone(&state)));
        assert!(!volume_key_observed(&ctx, &a));
        assert!(!volume_key_observed(&ctx, &b));
    }

    #[test]
    fn w51_storage_first_switch_sort_is_exact_and_never_admits_copy() {
        let now = Instant::now();
        let a = test_volume_key("/fixture/one/Games", 1, now);
        let b = test_volume_key("/fixture/two/Games", 2, now);
        let make_entry = |key: &storage_details::VolumeKey| {
            let mut observed = entry(&key.root);
            observed.breakdown.library = key.root.clone();
            observed.breakdown.free_space_bytes = Some(8);
            observed.free_bytes = Some(8);
            observed.mount_summary.total_bytes = 100;
            observed.cached_copies = vec![storage_details::CachedCopy { app_id: 42,
                name: "Same title".into(), base_bytes: 10, install_dir: key.root.join("fixture") }];
            observed
        };
        let scope = ScanScope { visit: 1, owner: 7, login: 2, session_owner: Some(7), demo: false,
            inventory_rev: 3, libraries: vec![(a.root.clone(), Default::default()), (b.root.clone(), Default::default())],
            mounts: Some(Arc::from("fixture mount")) };
        let identities = VolumeIdentities::from([(a.root.clone(), a.mount.clone()), (b.root.clone(), b.mount.clone())]);
        let (_deep_tx, deep_rx) = mpsc::channel::<ScanOutput>();
        let mut scan = StorageProbe { scope: scope.clone(), ticket: now,
            phase: ProbePhase::Scanning(deep_rx), retained: None,
            first: FirstVolumeProbe { started: now, phase: FirstVolumePhase::Ready(RetainedVolume {
                receipt: now, entries: Arc::new(vec![make_entry(&a), make_entry(&b)]), identities, readouts: Default::default(),
            }) } };
        assert!(first_storage_view_matches(&scan, &scope, now, Some(&a), None, &a, Some(&b)));
        assert!(first_storage_view_matches(&scan, &scope, now, Some(&b), None, &b, Some(&a)));
        assert!(first_storage_view_matches(&scan, &scope, now, Some(&b), None, &b, None));
        assert!(!first_storage_view_matches(&scan, &scope, now, Some(&b), None, &a, None));
        let replacement = storage_details::VolumeKey { mount: storage_details::MountInstance {
            inode: 99, ..b.mount.clone() }, ..b.clone() };
        assert!(!first_storage_view_matches(&scan, &scope, now, Some(&a), None, &a, Some(&replacement)));
        let new_receipt = storage_details::VolumeKey { receipt: now + Duration::from_millis(1), ..b.clone() };
        assert!(!first_storage_view_matches(&scan, &scope, now, Some(&a), None, &a, Some(&new_receipt)));
        assert!(!first_storage_view_matches(&scan, &scope, now + STORAGE_REFRESH_AGE, Some(&a), None, &a, None));
        for changed in [
            ScanScope { login: 9, ..scope.clone() },
            ScanScope { inventory_rev: 9, ..scope.clone() },
            ScanScope { visit: 9, ..scope.clone() },
            ScanScope { mounts: Some(Arc::from("replacement")), ..scope.clone() },
        ] {
            assert!(!first_storage_view_matches(&scan, &changed, now, Some(&a), None, &a, Some(&b)));
        }
        if let FirstVolumePhase::Ready(preview) = &mut scan.first.phase {
            let mut duplicate = preview.entries.as_ref().clone();
            duplicate.push(make_entry(&b));
            preview.entries = Arc::new(duplicate);
        }
        assert!(!first_storage_view_matches(&scan, &scope, now, Some(&a), None, &a, Some(&b)));
        let ctx = egui::Context::default();
        ctx.data_mut(|data| data.insert_temp(Id::unique(STORAGE_SCAN), Arc::new(Mutex::new(scan))));
        assert!(!volume_key_observed(&ctx, &a) && !volume_key_observed(&ctx, &b));
    }

    #[test]
    fn w52_library_drives_first_identity_keeps_unknown_capacity_without_authority() {
        use hardware_info::StorageKind::{InternalStorage, MicroSd};
        let now = Instant::now();
        let card = test_volume_key("/fixture/a-card", 11, now);
        let internal = test_volume_key("/fixture/z-internal", 12, now);
        let absent = test_volume_key("/fixture/absent", 13, now);
        let mut card_entry = entry(&card.root);
        card_entry.breakdown.library = card.root.clone();
        card_entry.breakdown.free_space_bytes = Some(6);
        card_entry.mount_summary.kind = MicroSd;
        let mut internal_entry = entry(&internal.root);
        internal_entry.breakdown.library = internal.root.clone();
        internal_entry.mount_summary.kind = InternalStorage;
        let mut absent_entry = entry(&absent.root);
        absent_entry.breakdown.library = absent.root.clone();
        let previews = RetainedVolume {
            receipt: now,
            entries: Arc::new(vec![card_entry.clone(), internal_entry.clone(), absent_entry]),
            identities: VolumeIdentities::from([
                (card.root.clone(), card.mount.clone()), (internal.root.clone(), internal.mount.clone()),
            ]),
            readouts: Default::default(),
        };
        let first = first_volume_keys(&previews);
        assert_eq!(first, vec![(1, internal.clone()), (0, card.clone())]);
        assert!(storage_details::volume_capacity_caption(&internal_entry).is_none());
        assert_eq!(volume_keys_from_identities(now, &previews.entries, &previews.identities),
            vec![(0, card.clone())]);
        assert_eq!(choose_presented_storage_volume(&first, Some(&card), Some(1), None), first.get(1));

        internal_entry.breakdown.free_space_bytes = Some(40);
        let later = now + Duration::from_millis(1);
        let ready = volume_keys_from_identities(later, &[card_entry, internal_entry], &previews.identities);
        assert!(ready[0].1.same_instance(&internal));
        assert_ne!(ready[0].1, internal);
        assert_eq!(choose_presented_storage_volume(&ready, Some(&card), Some(1), None), ready.get(1));
    }

    #[test]
    fn w52_library_drives_capacity_and_default_require_evidence() {
        assert_eq!(first_volume_capacity(None, Some(100)), (None, 100));
        assert_eq!(first_volume_capacity(Some(0), Some(100)), (Some(0), 100));
        assert_eq!(first_volume_capacity(Some(8), None), (Some(8), 0));
        assert_eq!(first_volume_capacity(Some(8), Some(0)), (None, 0));
        assert_eq!(first_volume_capacity(Some(9), Some(8)), (None, 0));
        let internal = entry(std::path::Path::new("internal"));
        let card = entry(std::path::Path::new("card"));
        let entries = [internal.clone(), card];
        assert_eq!(exact_storage_preference(&entries, None), None);
        assert_eq!(exact_storage_preference(&entries, Some("removed")), None);
        assert_eq!(exact_storage_preference(&entries, Some("card")), Some(1));
        assert_eq!(exact_storage_preference(&[internal.clone(), internal], Some("internal")), None);
    }

    #[test]
    fn w50_storage_first_receipt_is_scoped_passive_and_independent_of_deep_scan() {
        let now = Instant::now();
        let root = PathBuf::from("/fixture/internal");
        let scope = ScanScope { visit: 1, owner: 7, login: 2, session_owner: Some(7), demo: false,
            inventory_rev: 3, libraries: vec![(root.clone(), Default::default())],
            mounts: Some(Arc::from("fixture mount")) };
        assert!(first_scope_eligible(&scope) && first_inventory_visible(&scope));
        let offline = ScanScope { session_owner: None, ..scope.clone() };
        assert!(first_scope_eligible(&offline), "known local capacity does not wait on account login");
        assert!(!first_inventory_visible(&offline), "unconfirmed owner cannot display recorded titles");
        let wrong_owner = ScanScope { session_owner: Some(8), ..scope.clone() };
        assert!(!first_inventory_visible(&wrong_owner));
        assert!(!first_scope_eligible(&ScanScope { inventory_rev: 0, ..scope.clone() }));
        let key = test_volume_key("/fixture/internal", 9, now);
        let mut observed = entry(&root);
        observed.breakdown.library = root.clone();
        observed.breakdown.free_space_bytes = Some(40);
        observed.free_bytes = Some(40);
        observed.mount_summary.total_bytes = 100;
        let (first_tx, first_rx) = mpsc::channel();
        let (_deep_tx, deep_rx) = mpsc::channel::<ScanOutput>();
        let mut scan = StorageProbe { scope: scope.clone(), ticket: now,
            phase: ProbePhase::Scanning(deep_rx), retained: None,
            first: FirstVolumeProbe { started: now, phase: FirstVolumePhase::Scanning(first_rx) } };
        first_tx.send(Ok((now, vec![observed.clone()], VolumeIdentities::from([
            (root.clone(), key.mount.clone())])))).unwrap();
        scan.first.poll(now);
        let preview = scan.first.visible(now).unwrap();
        assert_eq!(first_volume_keys(preview), vec![(0, key.clone())]);
        assert!(scan.first.visible(now + STORAGE_REFRESH_AGE).is_none());
        assert_eq!(root_storage_state(&scan.phase, None), RootStorageState::Scanning);
        let ctx = egui::Context::default();
        let state = Arc::new(Mutex::new(scan));
        ctx.data_mut(|d| d.insert_temp(Id::unique(STORAGE_SCAN), Arc::clone(&state)));
        assert!(!volume_key_observed(&ctx, &key), "early paint can never grant copy/drive authority");
        assert!(volume_keys(&ctx, now, &[observed]).is_empty());
        let mut scan = state.lock().unwrap();
        let (late_tx, late_rx) = mpsc::channel::<FirstVolumeOutput>();
        scan.first.phase = FirstVolumePhase::Scanning(late_rx);
        let mut cache = None;
        retire_volume_authority(&mut scan, &mut cache, ScanScope { login: 8, ..scope }, now);
        assert!(late_tx.send(Err(())).is_err(), "retired receiver cannot publish under new login");
        assert!(scan.first.visible(now).is_none() && cache.is_none());
        let (expired_tx, expired_rx) = mpsc::channel();
        scan.first.phase = FirstVolumePhase::Scanning(expired_rx);
        expired_tx.send(Ok((now, vec![entry(&root)], VolumeIdentities::from([
            (root, key.mount)])))).unwrap();
        scan.first.poll(now + STORAGE_REFRESH_AGE);
        assert!(scan.first.visible(now + STORAGE_REFRESH_AGE).is_none(),
            "polling a delayed result must not renew its evidence age");
        static DEEP: AtomicBool = AtomicBool::new(false);
        static FIRST: AtomicBool = AtomicBool::new(false);
        let _deep = ScanLease::acquire(&DEEP).unwrap();
        let _first = ScanLease::acquire(&FIRST).unwrap();
        assert!(ScanLease::acquire(&DEEP).is_none() && ScanLease::acquire(&FIRST).is_none(),
            "each lane is independent but single-flight");
    }

    #[test]
    fn w50_picture_receipt_is_independent_and_late_or_missing_is_never_zero() {
        let now = Instant::now();
        let (tx, rx) = mpsc::channel::<Option<u64>>();
        let mut picture = PictureProbe { scope: (1, 7, 2, Some(7)), ticket: now,
            phase: PicturePhase::Scanning(rx) };
        let volume_ready = ProbePhase::Ready { cache_size: None, identities: Default::default(),
            installable: Default::default(), readouts: Default::default() };
        poll_picture_probe(&mut picture, now);
        assert!(matches!(picture.phase, PicturePhase::Scanning(_)));
        assert_eq!(root_storage_state(&volume_ready, Some(&[])), RootStorageState::Empty);
        tx.send(Some(0)).unwrap();
        poll_picture_probe(&mut picture, now + Duration::from_millis(10));
        assert!(matches!(picture.phase, PicturePhase::Ready(0)));

        let (late_tx, late_rx) = mpsc::channel::<Option<u64>>();
        picture.phase = PicturePhase::Scanning(late_rx);
        picture.ticket = now;
        late_tx.send(Some(7)).unwrap();
        poll_picture_probe(&mut picture, now + SCAN_TIMEOUT);
        assert!(matches!(picture.phase, PicturePhase::Failed));
        let (unknown_tx, unknown_rx) = mpsc::channel::<Option<u64>>();
        picture.phase = PicturePhase::Scanning(unknown_rx);
        picture.ticket = now;
        unknown_tx.send(None).unwrap();
        poll_picture_probe(&mut picture, now);
        assert!(matches!(picture.phase, PicturePhase::Failed));
    }

    #[test]
    fn w13_restore_cancel_reclaims_focus_without_submitting_and_old_completion_drops() {
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Settings);
        bp.settings.open_at(STORAGE);
        let cancel = restore_control("cancel");
        bp.focus.current = Some(cancel);
        bp.settings.last_focus = Some(cancel);
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(bp.focus.current, Some(restore_row_id()));
        assert!(!restore_owns_focus(&bp));
        let mut writes = 0;
        let result = review_choice(true, true, || { writes += 1; Ok(()) });
        assert!(matches!(result, ReviewResult::Cancelled));
        assert_eq!(writes, 0);

        let (_tx, rx) = mpsc::channel();
        let job = StorageJob { owner: 7, visit: 23, reply: Arc::new(Mutex::new(rx)) };
        assert!(job.belongs_to(7, 23));
        assert!(!job.belongs_to(7, 24));
        assert!(!job.belongs_to(8, 23));
    }

    #[test]
    fn w35_storage_details_header_scale_and_back_keep_both_volume_tickets() {
        use super::super::super::steam_ui::settings_paint;
        let now = Instant::now();
        let roots = [PathBuf::from("/fixture/internal"), PathBuf::from("/fixture/removable")];
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
        let mut bp = BigPicture::default();
        bp.open_settings_at(STORAGE, 0.0);
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp.settings.storage_cache = Some((now, roots.iter().map(|r| entry(r)).collect(), 0));
        let v = 1.25;
        for pct in [100_u8, 125, 150] {
            settings_paint::publish_native_text_scale(&ctx, pct);
            for (index, root) in roots.iter().enumerate() {
                let selection = storage_details::ReadOnlyLibrarySelection::from_visible_row(now, root);
                let pos = 22.0 + 10.0 * index as f32;
                let old_target = pos + 12.0;
                bp.settings.last_row_index = Some(index);
                let scroll = bp.scroller("rows");
                scroll.pos = pos;
                scroll.target = old_target;
                assert!(enter_storage_details(&mut bp, &roots, now, selection.clone()));
                apply_storage_transition_focus(&mut bp);
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                    draw_cached_storage_details(&mut bp, ui, screen, 20.0, v, &roots, now);
                });
                textures.finish(&mut output);
                let heading = output.shapes.iter().find_map(|entry| match &entry.shape {
                    egui::Shape::Text(text) if text.galley.job.text == t!("Library details") => Some(text),
                    _ => None,
                }).expect("real Storage details header");
                let size = heading.galley.job.sections[0].format.font_id.size;
                assert!((size - 38.0 * v * f32::from(pct) / 100.0).abs() < 0.01);
                assert_eq!(bp.settings.storage_detail_parent.as_ref().unwrap().selected, selection);
                assert!(consume_active_settings_back(&mut bp));
                apply_storage_transition_focus(&mut bp);
                assert_eq!(bp.focus.current, Some(selection.row_id()));
                assert_eq!(bp.settings.last_row_index, Some(index));
                assert_eq!(bp.scroller("rows").pos, pos);
                assert_eq!(bp.scroller("rows").target, old_target);
                assert_eq!(bp.page(), Page::Settings);
            }
        }

        // Non-Steam compat layout: provable exact VolumeKey on Drive B (including
        // verified read-only mount) reuses read-only details & Back without Manage;
        // unavailable/bare tokens produce read-only info or reject entry; same-path
        // replacement mount never inherits old B's receipt.
        let rw_mount = "41 1 8:1 / /fixture/internal rw,nosuid,nodev - ext4 /dev/sda1 rw,relatime";
        let ro_mount = "42 1 8:2 / /fixture/removable ro,nosuid,nodev - ext4 /dev/sda2 rw,relatime";
        let mounts_table: Arc<str> = Arc::from(format!("1 0 8:0 / / rw,relatime - ext4 /dev/root rw\n{rw_mount}\n{ro_mount}\n"));
        let make_live = |root: &PathBuf, app_id: model::AppId, name: &str| {
            let mut item = entry(root);
            item.free_bytes = Some(500);
            item.breakdown.library = root.clone();
            item.breakdown.games_bytes = 120;
            item.breakdown.free_space_bytes = Some(500);
            item.mount_summary.total_bytes = 1000;
            item.cached_copies = vec![storage_details::CachedCopy {
                app_id, name: name.to_owned(), base_bytes: 120,
                install_dir: root.join(format!("steamapps/common/{app_id}")),
            }];
            item
        };
        let entry_a = make_live(&roots[0], 10, "Internal Game");
        let entry_b = make_live(&roots[1], 77, "Compat ReadOnly Game");
        let key_a_t0 = storage_details::VolumeKey {
            root: roots[0].clone(), receipt: now,
            mount: storage_details::MountInstance {
                canonical: roots[0].clone(), dev: 8, inode: 100, mount: rw_mount.to_owned(),
            },
        };
        let key_b_t0 = storage_details::VolumeKey {
            root: roots[1].clone(), receipt: now,
            mount: storage_details::MountInstance {
                canonical: roots[1].clone(), dev: 8, inode: 200, mount: ro_mount.to_owned(),
            },
        };
        let usage_sample = local::storage_breakdown::VolumeStorageUsage {
            capacity: local::storage_breakdown::VolumeCapacity::measured(1000, 500),
            categories: Some(local::storage_breakdown::VolumeCategoryTotals {
                games: 120, dlc: Some(0), music: 0, shaders: 0, compatdata: 0, workshop: 0,
                ..Default::default()
            }),
        };
        let install_probe = |at: Instant, key_a: &storage_details::VolumeKey, key_b: &storage_details::VolumeKey, visit_bits: u64| {
            let identities = VolumeIdentities::from([
                (key_a.root.clone(), key_a.mount.clone()),
                (key_b.root.clone(), key_b.mount.clone()),
            ]);
            let readouts: VolumeReadouts = Arc::new(std::collections::BTreeMap::from([
                (key_a.root.clone(), AccountedVolume {
                    mount: key_a.mount.clone(), usage: usage_sample, app_usage_complete: true,
                    media_owner: None, media_agreement: None, runtimes: Arc::from([]),
                }),
                (key_b.root.clone(), AccountedVolume {
                    mount: key_b.mount.clone(), usage: usage_sample, app_usage_complete: true,
                    media_owner: None, media_agreement: None, runtimes: Arc::from([]),
                }),
            ]));
            let scope = ScanScope {
                visit: visit_bits, owner: 0, login: 0, session_owner: None, demo: false,
                inventory_rev: 1,
                libraries: vec![(roots[0].clone(), Default::default()), (roots[1].clone(), Default::default())],
                mounts: Some(mounts_table.clone()),
            };
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique(STORAGE_MOUNTS), (at, Some(mounts_table.clone())));
                d.insert_temp(Id::unique(STORAGE_SCAN), Arc::new(Mutex::new(StorageProbe {
                    scope, ticket: at,
                    phase: ProbePhase::Ready { cache_size: None, identities, installable: Default::default(), readouts },
                    retained: None, first: FirstVolumeProbe::new(at),
                })));
            });
        };

        bp.skin.set_skin(ActiveSkin::AuroraDefault);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::AuroraDefault, None);
        bp.sync_skin_with_ctx(&ctx);
        assert!(!bp.is_steam_skin());
        bp.settings.storage_cache = Some((now, vec![entry_a.clone(), entry_b.clone()], 0));
        install_probe(now, &key_a_t0, &key_b_t0, bp.page_since.to_bits());

        // Unavailable/scanning compat rows emit read-only Info instead of a dead button.
        assert!(matches!(compat_storage_details_row(None, &entry_b, "MicroSD", false),
            Row::Info { value, .. } if value == t!("Drive unavailable")));
        assert!(matches!(compat_storage_details_row(None, &entry_b, "MicroSD", true),
            Row::Info { value, .. } if value == t!("Scanning…")));
        let bare_compat = storage_details::ReadOnlyLibrarySelection::from_visible_row(now, &roots[1]);
        assert!(!enter_storage_details(&mut bp, &roots, now, bare_compat),
            "compat layout must reject bare path selection without exact VolumeKey");

        let Row::Button { act: Act::EnterStorageDetails(compat_sel_b), .. } =
            compat_storage_details_row(Some(&key_b_t0), &entry_b, "MicroSD", false)
        else { panic!("provable VolumeKey must produce a real compat EnterStorageDetails row"); };
        assert_eq!(compat_sel_b.volume(), Some(&key_b_t0));
        bp.settings.last_row_index = Some(3);
        bp.scroller("rows").pos = 48.0;
        bp.scroller("rows").target = 64.0;
        assert!(enter_storage_details(&mut bp, &roots, now, compat_sel_b.clone()));
        assert!(storage_details_open(&bp));
        apply_storage_transition_focus(&mut bp);
        settings_paint::publish_native_text_scale(&ctx, 100);
        let compat_screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 960.0));
        let mut compat_out = ctx.run_ui(egui::RawInput { screen_rect: Some(compat_screen), focused: true, ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            draw_cached_storage_details(&mut bp, ui, compat_screen, 20.0, 1.0, &roots, now);
        });
        let compat_texts: Vec<String> = compat_out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
            _ => None,
        }).collect();
        textures.finish(&mut compat_out);
        assert!(compat_texts.contains(&t!("Library details").to_owned()));
        assert!(compat_texts.contains(&t!("This drive is read-only").to_owned()));
        assert!(compat_texts.contains(&"Compat ReadOnly Game".to_owned()));
        assert!(!compat_texts.contains(&t!("Manage").to_owned()), "compat details stays strictly read-only");
        assert!(consume_active_settings_back(&mut bp));
        apply_storage_transition_focus(&mut bp);
        assert!(!storage_details_open(&bp));
        assert_eq!(bp.focus.current, Some(compat_sel_b.row_id()));
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (48.0, 64.0));
        let compat_rows_t0 = vec![compat_storage_details_row(Some(&key_b_t0), &entry_b, "MicroSD", false)];
        check_storage_return_row(&mut bp, &compat_rows_t0);
        assert_eq!(bp.focus.current, Some(compat_sel_b.row_id()));

        // Same-path replacement mount at /fixture/removable (different inode) cannot
        // reuse old B's ticket in compat layout.
        let replaced_t0 = storage_details::VolumeKey {
            mount: storage_details::MountInstance { inode: 999, ..key_b_t0.mount.clone() },
            ..key_b_t0.clone()
        };
        let replaced_sel = storage_details::ReadOnlyLibrarySelection::from_volume(&replaced_t0);
        assert!(enter_storage_details(&mut bp, &roots, now, replaced_sel));
        apply_storage_transition_focus(&mut bp);
        let mut mismatch_out = ctx.run_ui(egui::RawInput { screen_rect: Some(compat_screen), focused: true, ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            draw_cached_storage_details(&mut bp, ui, compat_screen, 20.0, 1.0, &roots, now);
        });
        let mismatch_texts: Vec<String> = mismatch_out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
            _ => None,
        }).collect();
        textures.finish(&mut mismatch_out);
        assert!(!mismatch_texts.contains(&"Compat ReadOnly Game".to_owned()),
            "same-path replacement mount must not read old mount's details");
        assert!(consume_active_settings_back(&mut bp));
        bp.settings.storage_copy_return = None;
        bp.settings.storage_return_expected = None;
        bp.settings.storage_transition_focus = None;

        // Logical-clock TTL expiration & one-shot same-mount return anchor:
        // exceed TTL in Steam details -> stale A rejected -> B arms pending anchor ->
        // Scanning holds neutral focus -> unique new same-mount receipt recovers new
        // row & scroll without auto-opening or passing stale A -> same-path replacement
        // refuses recovery and resets to neutral Storage rail.
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let t0 = now;
        let sel_b_t0 = storage_details::ReadOnlyLibrarySelection::from_volume(&key_b_t0);
        bp.settings.storage_cache = Some((t0, vec![entry_a.clone(), entry_b.clone()], 0));
        install_probe(t0, &key_a_t0, &key_b_t0, bp.page_since.to_bits());
        bp.settings.last_row_index = Some(4);
        bp.scroller("rows").pos = 72.0;
        bp.scroller("rows").target = 84.0;
        assert!(enter_storage_details(&mut bp, &roots, t0, sel_b_t0.clone()));
        apply_storage_transition_focus(&mut bp);

        let expired_at = t0 + STORAGE_DETAILS_MAX_AGE + Duration::from_secs(1);
        ctx.data_mut(|d| d.insert_temp(Id::unique(STORAGE_MOUNTS), (expired_at, Some(mounts_table.clone()))));
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, expired_at, &sel_b_t0), VolumeSnapshot::Expired));
        bp.focus.current = Some(Id::unique("stale-detail-row"));
        let mut expired_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            draw_cached_storage_details(&mut bp, ui, screen, 20.0, 1.0, &roots, expired_at);
        });
        let expired_texts: Vec<String> = expired_out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
            _ => None,
        }).collect();
        textures.finish(&mut expired_out);
        assert!(storage_details_open(&bp), "stale A on non-back row must not fire on expired details");
        assert!(expired_texts.contains(&t!("Storage changed").to_owned()));
        assert!(expired_texts.contains(&t!("Refresh storage info").to_owned()));
        assert!(!expired_texts.contains(&"Compat ReadOnly Game".to_owned()));

        // Press B on expired details: closes details and arms one-shot same-mount anchor.
        assert!(consume_active_settings_back(&mut bp));
        apply_storage_transition_focus(&mut bp);
        assert!(!storage_details_open(&bp));
        assert!(bp.settings.storage_copy_return.is_some());
        assert!(!enter_storage_details(&mut bp, &roots, expired_at, sel_b_t0.clone()),
            "expired old ticket cannot re-open details");

        let return_scope = storage_details::StorageRootFocusScope {
            visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(),
            owner: None, login: 0, connection: None, viewport: ctx.viewport_id(),
        };
        // While root is rescanning (no volume rows yet), hold neutral focus and keep anchor waiting.
        check_storage_return_row(&mut bp, &[]);
        assert_eq!(bp.focus.current, Some(nav_id(STORAGE)));
        assert!(!settle_storage_detail_return(&mut bp, &ctx, return_scope, false, None, &[]));
        assert!(bp.settings.storage_copy_return.is_some(), "anchor waits while scan is in flight");
        assert!(!storage_details_open(&bp));

        // Root finishes rescanning with a unique fresh receipt on the SAME mount instance.
        let t1 = expired_at;
        let key_a_t1 = storage_details::VolumeKey { receipt: t1, ..key_a_t0.clone() };
        let key_b_t1 = storage_details::VolumeKey { receipt: t1, ..key_b_t0.clone() };
        let sel_a_t1 = storage_details::ReadOnlyLibrarySelection::from_volume(&key_a_t1);
        let sel_b_t1 = storage_details::ReadOnlyLibrarySelection::from_volume(&key_b_t1);
        assert_ne!(sel_b_t1.row_id(), sel_b_t0.row_id());
        let fresh_rows = vec![
            storage_details_entry_row_for(sel_a_t1, &entry_a, "Internal"),
            storage_details_entry_row_for(sel_b_t1.clone(), &entry_b, "MicroSD"),
        ];
        // Prime a stale press to verify recovery quarantines old A without auto-opening.
        let mut stale_press_frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
        });
        textures.finish(&mut stale_press_frame);
        assert!(settle_storage_detail_return(&mut bp, &ctx, return_scope, true, None, &fresh_rows));
        assert!(bp.settings.storage_copy_return.is_none(), "one-shot anchor consumed on settle");
        assert_eq!(bp.focus.current, Some(sel_b_t1.row_id()));
        assert_eq!(bp.settings.last_row_index, Some(4));
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (72.0, 84.0));
        assert!(!storage_details_open(&bp), "recovery must not auto-open details");
        assert!(!bp.focus.take_press(), "stale A press must be cleared on recovery");

        // Contrast: same-path replacement mount after TTL expiry refuses recovery,
        // clears scroll, settles on neutral Storage rail, and consumes stale A.
        bp.settings.storage_cache = Some((t1, vec![entry_a.clone(), entry_b.clone()], 0));
        install_probe(t1, &key_a_t1, &key_b_t1, bp.page_since.to_bits());
        assert!(enter_storage_details(&mut bp, &roots, t1, sel_b_t1));
        apply_storage_transition_focus(&mut bp);
        assert!(consume_active_settings_back(&mut bp));
        apply_storage_transition_focus(&mut bp);
        let t2 = t1 + STORAGE_DETAILS_MAX_AGE + Duration::from_secs(1);
        let key_b_replaced = storage_details::VolumeKey {
            receipt: t2,
            mount: storage_details::MountInstance { inode: 888, ..key_b_t1.mount.clone() },
            ..key_b_t1.clone()
        };
        let sel_b_replaced = storage_details::ReadOnlyLibrarySelection::from_volume(&key_b_replaced);
        let replaced_rows = vec![storage_details_entry_row_for(sel_b_replaced.clone(), &entry_b, "MicroSD")];
        let mut stale_press_frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
        });
        textures.finish(&mut stale_press_frame);
        assert!(settle_storage_detail_return(&mut bp, &ctx, return_scope, true, None, &replaced_rows));
        assert!(bp.settings.storage_copy_return.is_none());
        assert_eq!(bp.focus.current, Some(nav_id(STORAGE)));
        assert_ne!(bp.focus.current, Some(sel_b_replaced.row_id()));
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (0.0, 0.0));
        assert!(!storage_details_open(&bp));
        assert!(!bp.focus.take_press());
    }

    #[test]
    fn m30n_storage_accounted_media_reclassifies_once_per_live_volume() {
        use local::storage_breakdown::{
            AccountedMediaFile, RootMediaRequest, VolumeCapacity, VolumeCategoryTotals,
            VolumeMediaClaim, VolumeMediaState, VolumeStorageUsage,
            libraries_accounted_storage_with_media,
        };
        use storage_details::{
            ReadOnlyLibrarySelection, StorageMediaAction, VolumeSnapshot, storage_media_row,
        };

        // 1. Real local volume ledger with two library roots on one live volume,
        //    synthetic music, screenshots, recordings, deduplicated hardlinks,
        //    cross-root hardlink, overlapping classification, and real zero.
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root_a = base.join("LibA");
        let root_b = base.join("LibB");
        let media_dir = base.join("OwnerMedia");
        std::fs::create_dir_all(root_a.join("steamapps/common/GameA")).unwrap();
        std::fs::create_dir_all(root_a.join("steamapps/music/OST")).unwrap();
        std::fs::create_dir_all(root_b.join("steamapps/common/GameB")).unwrap();
        std::fs::create_dir_all(&media_dir).unwrap();

        let write_synced = |p: &std::path::Path, fill: u8, len: usize| {
            use std::io::Write;
            let mut f = std::fs::File::create(p).unwrap();
            f.write_all(&vec![fill; len]).unwrap();
            f.sync_all().unwrap();
        };
        let game_a_file = root_a.join("steamapps/common/GameA/payload.bin");
        let music_file = root_a.join("steamapps/music/OST/theme.flac");
        let game_b_file = root_b.join("steamapps/common/GameB/payload.bin");
        let shot1 = media_dir.join("shot1.png");
        let shot1_dup = media_dir.join("shot1_dup.png");
        let clip1 = media_dir.join("clip1.mp4");
        let music_hardlink = media_dir.join("theme_link.flac");

        // Use >= 4 KiB non-zero synced files so Btrfs inline extents never trip
        // `allocation_is_ambiguous` (`st_blocks == 0`).
        write_synced(&game_a_file, 0xAA, 8192);
        write_synced(&music_file, 0xBB, 4096);
        write_synced(&game_b_file, 0xCC, 4096);
        write_synced(&shot1, 0x11, 8192);
        std::fs::hard_link(&shot1, &shot1_dup).unwrap();
        write_synced(&clip1, 0x22, 4096);
        std::fs::hard_link(&music_file, &music_hardlink).unwrap();

        let reqs = vec![(root_a.clone(), Vec::new()), (root_b.clone(), Vec::new())];
        let baseline = libraries_accounted_storage_with_media(&reqs, &[]);
        assert_eq!(baseline.volumes.len(), 1, "two roots on one volume count capacity once");
        assert_eq!(baseline.volumes[0].roots, vec![root_a.clone(), root_b.clone()]);
        let base_cap = baseline.volumes[0].usage.capacity.expect("live volume capacity");
        let base_cats = baseline.volumes[0].usage.categories.expect("baseline categories");
        assert_eq!(base_cats.games, 12288);
        assert_eq!(base_cats.music, 4096);
        assert_eq!(base_cats.media_state, VolumeMediaState::MusicOnly);
        // Legacy free-space/action gate stays on primary root only.
        assert!(baseline.libraries[0].breakdown.free_space_bytes.is_some());
        assert!(baseline.libraries[1].breakdown.free_space_bytes.is_none());

        let media_claim = RootMediaRequest {
            root: root_a.clone(),
            claim: VolumeMediaClaim::Verified(vec![
                AccountedMediaFile { path: shot1.clone(), expected_bytes: 8192 },
                AccountedMediaFile { path: shot1_dup.clone(), expected_bytes: 8192 },
                AccountedMediaFile { path: clip1.clone(), expected_bytes: 4096 },
                AccountedMediaFile { path: music_hardlink.clone(), expected_bytes: 4096 },
            ]),
        };
        let verified = libraries_accounted_storage_with_media(&reqs, std::slice::from_ref(&media_claim));
        assert_eq!(verified.volumes.len(), 1);
        let ver_cap = verified.volumes[0].usage.capacity.expect("verified capacity");
        assert_eq!(ver_cap.total, base_cap.total, "same volume total is never doubled across two roots");
        let ver_cats = verified.volumes[0].usage.categories.expect("verified categories");
        assert_eq!(ver_cats.games, 12288);
        // 4096 music + 8192 shot1 + 4096 clip1 = 16384 (shot1_dup and music_hardlink deduplicated once).
        assert_eq!(ver_cats.music, 16384);
        assert_eq!(ver_cats.media_state, VolumeMediaState::Verified);
        assert!(verified.volumes[0].app_usage_complete, "media-only dedup does not break app attribution");

        // Cross-root hardlink in common: shared payload counted once, media still exact.
        let cross_root = root_b.join("steamapps/common/GameB/shared_from_a.bin");
        std::fs::hard_link(&game_a_file, &cross_root).unwrap();
        let with_cross = libraries_accounted_storage_with_media(&reqs, std::slice::from_ref(&media_claim));
        let cross_cats = with_cross.volumes[0].usage.categories.expect("cross-root dedup categories");
        assert_eq!(cross_cats.games, 12288, "cross-root hardlink counted once");
        assert_eq!(cross_cats.music, 16384);
        assert!(!with_cross.volumes[0].app_usage_complete);
        std::fs::remove_file(&cross_root).unwrap();

        // Overlapping classification (media file hardlinked to steamapps/common):
        // must fail closed (`categories == None`) rather than double-count.
        let overlap_shot = media_dir.join("overlap_game.png");
        std::fs::hard_link(&game_a_file, &overlap_shot).unwrap();
        let overlap_claim = RootMediaRequest {
            root: root_a.clone(),
            claim: VolumeMediaClaim::Verified(vec![
                AccountedMediaFile { path: overlap_shot.clone(), expected_bytes: 8192 },
            ]),
        };
        let overlapped = libraries_accounted_storage_with_media(&reqs, &[overlap_claim]);
        assert!(overlapped.volumes[0].usage.capacity.is_some());
        assert!(overlapped.volumes[0].usage.categories.is_none(), "cross-category hardlink stays Unknown");
        std::fs::remove_file(&overlap_shot).unwrap();

        // Unverified media claim leaves Media & Non-Steam Unknown without zeroing.
        let unverified = libraries_accounted_storage_with_media(
            &reqs,
            &[RootMediaRequest { root: root_a.clone(), claim: VolumeMediaClaim::Unverified }],
        );
        assert_eq!(
            unverified.volumes[0].usage.categories.unwrap().media_state,
            VolumeMediaState::Unverified
        );

        // Real zero: clean library with no music and verified empty media list.
        let root_zero = base.join("LibZero");
        std::fs::create_dir_all(root_zero.join("steamapps/common")).unwrap();
        let zero_snap = libraries_accounted_storage_with_media(
            &[(root_zero.clone(), Vec::new())],
            &[RootMediaRequest { root: root_zero.clone(), claim: VolumeMediaClaim::Verified(Vec::new()) }],
        );
        let zero_cats = zero_snap.volumes[0].usage.categories.expect("real zero categories");
        assert_eq!(zero_cats.music, 0);
        assert_eq!(zero_cats.media_state, VolumeMediaState::Verified);

        // 2. Real report host + UI bar/stripes/permissions verification across
        //    same-volume two roots, another volume, old receipt, remount,
        //    account switch, Ready -> invalidated, and real zero.
        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let receipt = Instant::now();
        let a = PathBuf::from("/fixture/vol1/LibA");
        let b = PathBuf::from("/fixture/vol1/LibB");
        let other_vol = PathBuf::from("/fixture/vol2/Card");
        let identities = VolumeIdentities::from([
            (a.clone(), sample_mount_fixture(&a, 11, "mount-vol1")),
            (b.clone(), sample_mount_fixture(&b, 12, "mount-vol1")),
            (other_vol.clone(), sample_mount_fixture(&other_vol, 21, "mount-vol2")),
        ]);
        let vol1_usage = VolumeStorageUsage {
            capacity: VolumeCapacity::measured(100_000, 20_000),
            categories: Some(VolumeCategoryTotals {
                games: 40_000,
                dlc: Some(5_000),
                music: 4_000, // 644 music + 2338 verified screenshots + 1018 verified recordings
                shaders: 5_000,
                compatdata: 3_000,
                workshop: 2_000,
                media_state: VolumeMediaState::Verified,
            }),
        };
        let vol2_zero_usage = VolumeStorageUsage {
            capacity: VolumeCapacity::measured(50_000, 10_000),
            categories: Some(VolumeCategoryTotals {
                games: 10_000,
                dlc: Some(0),
                music: 0,
                shaders: 0,
                compatdata: 0,
                workshop: 0,
                media_state: VolumeMediaState::Verified,
            }),
        };
        let owner_a = Some((77_u64, 5_u64));
        let vol1_content: Arc<StorageMediaContent> = Arc::new([
            vec![("/fixture/shot-a".into(), (11, 1, 9_000, 1, 0, (1, 0))),
                 ("/fixture/shot-b".into(), (11, 2, 999, 1, 0, (1, 0)))],
            vec![("/fixture/clip".into(), (11, 3, 8_888, 1, 0, (1, 0)))],
        ]);
        let empty: Arc<StorageMediaContent> = Default::default();
        let receipt_inputs = MediaContentByRoot::from([
            (a.clone(), vol1_content.clone()), (other_vol.clone(), empty.clone()),
        ]);
        let readouts = bind_volume_readouts_with_media(
            vec![
                VolumeAccountSnapshot {
                    roots: vec![a.clone(), b.clone()],
                    usage: vol1_usage,
                    app_usage_complete: true,
                },
                VolumeAccountSnapshot {
                    roots: vec![other_vol.clone()],
                    usage: vol2_zero_usage,
                    app_usage_complete: true,
                },
            ],
            &identities,
            &identities,
            owner_a,
            &std::collections::BTreeMap::new(), &receipt_inputs,
        );

        let mut entry_a = entry(&a);
        entry_a.breakdown.library = a.clone();
        entry_a.free_bytes = Some(20_000);
        entry_a.breakdown.free_space_bytes = Some(20_000);
        entry_a.breakdown.games_bytes = 30_000;
        entry_a.cached_copies.push(storage_details::CachedCopy {
            app_id: 101,
            name: "Primary Game".into(),
            base_bytes: 30_000,
            install_dir: a.join("steamapps/common/PrimaryGame"),
        });
        let mut entry_b = entry(&b);
        entry_b.breakdown.library = b.clone();
        entry_b.free_bytes = None; // secondary root on same volume: no legacy action sentinel
        entry_b.breakdown.free_space_bytes = None;
        entry_b.breakdown.games_bytes = 10_000;
        entry_b.cached_copies.push(storage_details::CachedCopy {
            app_id: 102,
            name: "Secondary Game".into(),
            base_bytes: 10_000,
            install_dir: b.join("steamapps/common/SecondaryGame"),
        });
        let mut entry_other = entry(&other_vol);
        entry_other.breakdown.library = other_vol.clone();
        entry_other.free_bytes = Some(10_000);
        entry_other.breakdown.free_space_bytes = Some(10_000);
        entry_other.breakdown.games_bytes = 10_000;
        // Accounting a sibling root is read-only, never a legacy action receipt.
        let mut crossed = entry_b.clone();
        crossed.breakdown.library = a.clone();
        assert!(storage_top_apps::accounted_detail_games(&crossed, true).is_none());
        assert!(storage_top_apps::copy_by_app(&entry_b).is_empty());
        let entries = [entry_a, entry_b, entry_other];

        let key_a = storage_details::VolumeKey { root: a.clone(), mount: identities[&a].clone(), receipt };
        let key_b = storage_details::VolumeKey { root: b.clone(), mount: identities[&b].clone(), receipt };
        let key_other = storage_details::VolumeKey {
            root: other_vol.clone(),
            mount: identities[&other_vol].clone(),
            receipt,
        };
        let (media_color, other_color) = storage_details::media_and_other_colors();

        // Separate-sample rows (including Background status/reserved) must NOT be summed onto Media.
        let ready_media = [
            storage_media_row(StorageMediaAction::Screenshots, &[(StorageMediaAction::Screenshots, 2, 9_999)], true, ""),
            storage_media_row(StorageMediaAction::Recordings, &[(StorageMediaAction::Recordings, 1, 8_888)], true, ""),
            storage_media_row(StorageMediaAction::Background, &[(StorageMediaAction::Background, 1, 10_800)], false, t!("Recording or saving…")),
            storage_media_row(StorageMediaAction::RecordingSettings, &[], true, ""),
        ];
        let mut invalidated_media = ready_media.clone();
        invalidated_media[0] = storage_media_row(StorageMediaAction::Screenshots, &[], false, t!("Scanning…"));

        let mut render_snapshot = |key: &storage_details::VolumeKey,
                                   snap_receipt: Instant,
                                   current_owner: Option<(u64, u64)>,
                                   media_rows: &[storage_details::StorageMediaRow],
                                   live: Option<&Arc<StorageMediaContent>>| {
            let mut rows = Vec::new();
            let mut valid = false;
            let mut cap_values = None;
            let mut cap_total = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ui_ctx = ui.ctx();
                let selected = ReadOnlyLibrarySelection::from_volume(key);
                let sample = sampled_volume_readout(&readouts, snap_receipt, key);
                let snapshot = sample.map_or(VolumeSnapshot::Unavailable, |sample| VolumeSnapshot::Accounted {
                    receipt: snap_receipt,
                    entries: &entries,
                    usage: sampled_volume_usage_for_owner(sample, current_owner, live),
                    app_usage_complete: sample.app_usage_complete,
                    runtimes: &sample.runtimes,
                });
                valid = storage_details::append_observed_rows_phase(
                    &mut rows,
                    ui_ctx,
                    &selected,
                    snapshot,
                    |copy| Act::InspectStorageCopy(copy.clone()),
                    Default::default(),
                    false,
                    media_rows,
                    &Default::default(),
                    None,
                    |row| storage_media_display_row(row, &selected, current_owner),
                );
                if let Some(rc) = storage_details::root_capacity(ui_ctx, key) {
                    cap_values = Some(rc.values());
                    cap_total = rc.total();
                }
            });
            textures.finish(&mut out);
            (valid, rows, cap_values, cap_total)
        };

        // Primary root A & secondary root B on same volume: identical capacity (100_000) & categories,
        // exact Media (4_000) and Non-Steam (26_000) stripes, per-root permissions unchanged.
        let (ok_a, rows_a, vals_a, tot_a) = render_snapshot(&key_a, receipt, owner_a, &ready_media, Some(&vol1_content));
        let (ok_b, rows_b, vals_b, tot_b) = render_snapshot(&key_b, receipt, owner_a, &ready_media, Some(&vol1_content));
        assert!(ok_a && ok_b);
        let expected_vals = [Some(40_000), Some(5_000), Some(5_000), Some(4_000), Some(26_000), Some(20_000)];
        assert_eq!(vals_a, Some(expected_vals));
        assert_eq!(vals_b, Some(expected_vals));
        assert_eq!((tot_a, tot_b), (Some(100_000), Some(100_000)));
        assert_eq!(expected_vals.into_iter().flatten().sum::<u64>(), 100_000);
        // Verify exact painted StorageBar stripes for Media and Non-Steam residual.
        let Some(Row::StorageBar { segments, .. }) = rows_a.first() else {
            panic!("missing StorageBar row");
        };
        let media_seg = segments.iter().find(|&&(_, c)| c == media_color).map(|&(f, _)| f).unwrap();
        let other_seg = segments.iter().find(|&&(_, c)| c == other_color).map(|&(f, _)| f).unwrap();
        assert!((media_seg - 0.04).abs() < 1e-5, "media stripe must reflect 4_000 / 100_000");
        assert!((other_seg - 0.26).abs() < 1e-5, "non-steam stripe must reflect 26_000 / 100_000");
        // Primary root keeps game button; secondary root stays read-only (no game copy button).
        assert!(rows_a.iter().any(|r| matches!(r, Row::Button { act: Act::InspectStorageCopy(c), .. } if c.app_id == 101)));
        assert!(!rows_b.iter().any(|r| matches!(r, Row::Button { act: Act::InspectStorageCopy(_), .. })));
        assert!(rows_b.iter().any(|r| matches!(r, Row::Info { label, .. } if label == "Secondary Game")));
        // Disabled Background row stays passive Info (never granted navigation button).
        assert!(rows_a.iter().any(|r| matches!(r, Row::Info { label, .. } if label == StorageMediaAction::Background.label())));

        // A ready browse action is not evidence for an older classification.
        let mut changed_files = (*vol1_content).clone();
        changed_files[0].push(("/fixture/shot-after-scan".into(), (11, 8, 4096, 2, 0, (2, 0))));
        let changed_files = Arc::new(changed_files);
        let mut changed_rows = ready_media.clone();
        changed_rows[0] = storage_media_row(StorageMediaAction::Screenshots,
            &[(StorageMediaAction::Screenshots, 3, 14_095)], true, "");
        let (valid, painted, changed_cap, _) = render_snapshot(&key_a, receipt, owner_a, &changed_rows, Some(&changed_files));
        assert!(valid);
        let cap = changed_cap.unwrap();
        assert_eq!(&cap[..3], &expected_vals[..3]);
        assert_eq!(&cap[3..5], &[None, None]);
        assert_eq!(cap[5], expected_vals[5]);
        assert!(painted.iter().any(|row| matches!(row, Row::Button { key, .. }
            if *key == StorageMediaAction::Screenshots.row_key(&ReadOnlyLibrarySelection::from_volume(&key_a)))));
        let Some(Row::StorageBar { segments, .. }) = painted.first() else { panic!("bar"); };
        assert!(!segments.iter().any(|&(_, c)| c == media_color || c == other_color));
        let (_, _, restored, _) = render_snapshot(&key_a, receipt, owner_a, &ready_media, Some(&vol1_content));
        assert_eq!(restored, Some(expected_vals));

        // Another volume (Vol 2) has confirmed real zero Media (0) and never inherits Vol 1's media.
        let (ok_other, _, vals_other, tot_other) = render_snapshot(&key_other, receipt, owner_a, &[], Some(&empty));
        assert!(ok_other);
        assert_eq!(tot_other, Some(50_000));
        assert_eq!(vals_other, Some([Some(10_000), Some(0), Some(0), Some(0), Some(30_000), Some(10_000)]));

        // Old receipt -> rejected.
        let (ok_old, _, vals_old, _) = render_snapshot(&key_a, receipt + Duration::from_nanos(1), owner_a, &ready_media, Some(&vol1_content));
        assert!(!ok_old && vals_old.is_none());

        // Remounted drive (changed inode) -> rejected.
        let remounted = storage_details::VolumeKey {
            mount: storage_details::MountInstance { inode: 999, ..key_a.mount.clone() },
            ..key_a.clone()
        };
        let (ok_remount, _, vals_remount, _) = render_snapshot(&remounted, receipt, owner_a, &ready_media, Some(&vol1_content));
        assert!(!ok_remount && vals_remount.is_none());

        // Account switch / relogin / signed-out -> Media & Non-Steam become Unknown (never leaks owner A).
        for wrong_owner in [Some((88, 5)), Some((77, 6)), None] {
            let (ok_acct, rows_acct, vals_acct, _) = render_snapshot(&key_a, receipt, wrong_owner, &[], Some(&vol1_content));
            assert!(ok_acct);
            let vals = vals_acct.unwrap();
            assert_eq!(vals[3], None, "media must stay Unknown for another account");
            assert_eq!(vals[4], None, "non-steam residual must stay Unknown for another account");
            assert_eq!(vals[5], Some(20_000));
            let Some(Row::StorageBar { segments, .. }) = rows_acct.first() else { panic!("bar"); };
            assert!(!segments.iter().any(|&(_, c)| c == media_color || c == other_color));
        }

        // Ready -> invalidated (live media transitions to Scanning/Unavailable) -> Media & Non-Steam Unknown.
        let (ok_inv, rows_inv, vals_inv, _) = render_snapshot(&key_a, receipt, owner_a, &invalidated_media, None);
        assert!(ok_inv);
        let vals = vals_inv.unwrap();
        assert_eq!(vals[0], Some(40_000));
        assert_eq!(vals[3], None);
        assert_eq!(vals[4], None);
        assert_eq!(vals[5], Some(20_000));
        let Some(Row::StorageBar { segments, .. }) = rows_inv.first() else { panic!("bar"); };
        assert!(!segments.iter().any(|&(_, c)| c == media_color || c == other_color));
    }

    #[test]
    fn m30n_storage_ready_ranks_verified_runtime_without_game_actions() {
        use local::storage_breakdown::{VolumeCapacity, VolumeCategoryTotals, VolumeStorageUsage};
        use storage_details::{ReadOnlyLibrarySelection, StorageCopyRow, VolumeSnapshot};
        use storage_top_apps::RootOrder;

        const MIB: u64 = 1024 * 1024;
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root_a = base.join("VolShared/LibA");
        let root_b = base.join("VolShared/LibB");
        let root_bad = base.join("VolShared/LibBad");
        for dir in [
            root_a.join("steamapps/common/Steamworks Shared"),
            root_a.join("steamapps/common/SteamLinuxRuntime_sniper"),
            root_a.join("steamapps/common/OrdinaryGame"),
            root_b.join("steamapps/common/Steamworks Shared"),
            root_b.join("steamapps/common/SiblingGame"),
            root_bad.join("steamapps/common/Steamworks Shared"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let write_acf = |root: &std::path::Path, id: u32, name: &str, folder: &str, size: u64| {
            let body = format!(
                "\"AppState\" {{ \"appid\" \"{id}\" \"name\" \"{name}\" \"installdir\" \"{folder}\" \"StateFlags\" \"4\" \"SizeOnDisk\" \"{size}\" }}"
            );
            std::fs::write(root.join("steamapps").join(format!("appmanifest_{id}.acf")), body).unwrap();
        };
        write_acf(&root_a, 228980, "Steamworks Common Redistributables", "Steamworks Shared", 560 * MIB);
        write_acf(&root_a, 1628350, "Steam Linux Runtime 3.0 (sniper)", "SteamLinuxRuntime_sniper", 445 * MIB);
        write_acf(&root_a, 7001, "Ordinary Game", "OrdinaryGame", 500 * MIB);
        // Same-name runtime on sibling root B with different size (999 MiB) must never bleed into root A.
        write_acf(&root_b, 228980, "Steamworks Common Redistributables", "Steamworks Shared", 999 * MIB);
        write_acf(&root_b, 7002, "Sibling Game", "SiblingGame", 120 * MIB);
        // Corrupt manifest alongside valid runtime on root_bad marks scan incomplete & emits zero runtimes.
        write_acf(&root_bad, 228980, "Steamworks Common Redistributables", "Steamworks Shared", 560 * MIB);
        std::fs::write(root_bad.join("steamapps/appmanifest_9999.acf"), "\"AppState\" { \"appid\"").unwrap();

        let (games_a, runtimes_a, complete_a) = local::scan_library_with_runtimes(&root_a);
        let (games_b, runtimes_b, complete_b) = local::scan_library_with_runtimes(&root_b);
        let (_games_bad, runtimes_bad, complete_bad) = local::scan_library_with_runtimes(&root_bad);
        assert!(complete_a && complete_b && !complete_bad);
        assert!(runtimes_bad.is_empty(), "corrupt library scan must suppress runtime readouts");
        // Library page (`scan_library` / `games`) still hides runtimes completely.
        assert_eq!(games_a.iter().map(|g| g.app_id).collect::<Vec<_>>(), vec![7001]);
        assert_eq!(local::scan_library(&root_a).iter().map(|g| g.app_id).collect::<Vec<_>>(), vec![7001]);
        assert_eq!(games_b.iter().map(|g| g.app_id).collect::<Vec<_>>(), vec![7002]);
        assert_eq!(runtimes_a.len(), 2);
        assert_eq!(runtimes_b.len(), 1);

        let receipt = Instant::now();
        let identities = VolumeIdentities::from([
            (root_a.clone(), sample_mount_fixture(&root_a, 101, "mount-shared")),
            (root_b.clone(), sample_mount_fixture(&root_b, 102, "mount-shared")),
        ]);
        let total_cap = 4 * 1024 * MIB;
        let used_games = (560 + 500 + 445 + 999 + 120) * MIB;
        let usage = VolumeStorageUsage {
            capacity: VolumeCapacity::measured(total_cap, total_cap - used_games),
            categories: Some(VolumeCategoryTotals {
                games: used_games,
                dlc: Some(0),
                music: 0,
                shaders: 0,
                compatdata: 0,
                workshop: 0,
                ..Default::default()
            }),
        };
        let mut runtimes_by_root = std::collections::BTreeMap::new();
        // Deliberately mix a foreign-root runtime into root_a's input to confirm strict root filtering.
        let mut mixed_a = runtimes_a.clone();
        mixed_a.extend(runtimes_b.clone());
        runtimes_by_root.insert(root_a.clone(), mixed_a);
        runtimes_by_root.insert(root_b.clone(), runtimes_b.clone());
        let readouts = bind_volume_readouts_with_context(
            vec![VolumeAccountSnapshot {
                roots: vec![root_a.clone(), root_b.clone()],
                usage,
                app_usage_complete: true,
            }],
            &identities,
            &identities,
            None,
            &runtimes_by_root,
        );
        assert_eq!(readouts[&root_a].runtimes.len(), 2, "foreign-root runtime filtered out");
        assert!(readouts[&root_a].runtimes.iter().all(|rt| rt.library == root_a));

        let mut entry_a = entry(&root_a);
        entry_a.breakdown.library = root_a.clone();
        entry_a.free_bytes = Some(total_cap - used_games);
        entry_a.breakdown.free_space_bytes = Some(total_cap - used_games);
        entry_a.breakdown.games_bytes = (560 + 500 + 445) * MIB;
        entry_a.cached_copies = games_a.iter().map(|g| storage_details::CachedCopy {
            app_id: g.app_id,
            name: g.name.clone(),
            base_bytes: g.size_on_disk,
            install_dir: g.install_dir.clone(),
        }).collect();
        let mut entry_b = entry(&root_b);
        entry_b.breakdown.library = root_b.clone();
        entry_b.free_bytes = None;
        entry_b.breakdown.free_space_bytes = None;
        entry_b.breakdown.games_bytes = (999 + 120) * MIB;
        entry_b.cached_copies = games_b.iter().map(|g| storage_details::CachedCopy {
            app_id: g.app_id,
            name: g.name.clone(),
            base_bytes: g.size_on_disk,
            install_dir: g.install_dir.clone(),
        }).collect();
        // A measured capacity cannot authorize a catalogue from another root.
        let mut crossed = entry_a.clone();
        crossed.breakdown.library = root_b.clone();
        assert!(storage_top_apps::project(std::slice::from_ref(&crossed)).is_empty());
        assert!(storage_top_apps::accounted_detail_runtimes(&crossed, true, &runtimes_a).is_none());
        let entries = [entry_a.clone(), entry_b];

        // Global top apps (`project`) never includes runtimes.
        let top = storage_top_apps::project(&entries);
        assert_eq!(top.iter().map(|a| a.app_id).collect::<Vec<_>>(), vec![7001]);

        let key_a = storage_details::VolumeKey {
            root: root_a.clone(),
            mount: identities[&root_a].clone(),
            receipt,
        };
        let sel_a = ReadOnlyLibrarySelection::from_volume(&key_a);
        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();

        let mut render = |order: RootOrder, snap_receipt: Instant, complete: bool| {
            let mut rows = Vec::new();
            let mut valid = false;
            let mut cards_len = 0usize;
            let mut card_has_game = false;
            let mut runtime_detail_blocked = false;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ui_ctx = ui.ctx();
                storage_details::set_root_order_for_test(ui_ctx, &key_a, order);
                let sample = sampled_volume_readout(&readouts, snap_receipt, &key_a);
                let snapshot = sample.map_or(VolumeSnapshot::Unavailable, |sample| VolumeSnapshot::Accounted {
                    receipt: snap_receipt,
                    entries: &entries,
                    usage: sample.usage,
                    app_usage_complete: complete,
                    runtimes: &sample.runtimes,
                });
                let projection = storage_details::CopyProjection::new(&entries[0]);
                assert!(projection.get(228980).is_none(), "runtime never enters CopyProjection");
                assert!(projection.get(1628350).is_none(), "runtime never enters CopyProjection");
                assert!(projection.get(7001).is_some(), "normal game stays in CopyProjection");
                valid = storage_details::append_observed_rows_phase(
                    &mut rows,
                    ui_ctx,
                    &sel_a,
                    snapshot,
                    |copy| Act::InspectStorageCopy(copy.clone()),
                    Default::default(),
                    false,
                    &[],
                    &Default::default(),
                    Some(&projection),
                    |_| unreachable!("no media rows in this test"),
                );
                let cards = project_storage_copy_cards(
                    &projection, &sel_a, &rows, Default::default(), &Default::default(),
                );
                cards_len = cards.len();
                card_has_game = cards.values().any(|c| c.copy.app_id == 7001);
                // Trying to inspect a runtime as an actionable copy in details must fail closed.
                let runtime_copy = StorageCopyRow {
                    volume: sel_a.clone(),
                    app_id: 228980,
                    install_dir: runtimes_a[0].install_dir.clone(),
                };
                let mut focus = Focus::default();
                let body = storage_details::draw_observed(
                    ui,
                    &mut focus,
                    Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(640.0, 480.0)),
                    0.0,
                    1.0,
                    1.0,
                    true,
                    &sel_a,
                    snapshot,
                    Some(&runtime_copy),
                    true,
                    &[],
                    |_| String::new(),
                    None,
                    storage_details::DetailPresentation::default(),
                );
                runtime_detail_blocked = !body.manage;
            });
            textures.finish(&mut out);
            (valid, rows, cards_len, card_has_game, runtime_detail_blocked)
        };

        // Largest: 560 MiB (runtime, Info) -> 500 MiB (game, Button) -> 445 MiB (runtime, Info).
        let (ok, rows_desc, cards_len, card_has_game, runtime_blocked) = render(RootOrder::Largest, receipt, true);
        assert!(ok && runtime_blocked);
        assert_eq!(cards_len, 1);
        assert!(card_has_game);
        assert!(rows_desc.iter().any(|r| matches!(r, Row::Choice { note, .. } if note == &format!("{} 3", t!("Items")))));
        let ordered_desc: Vec<(&str, bool)> = rows_desc.iter().filter_map(|row| match row {
            Row::Info { label, .. } if label.contains("Steamworks") || label.contains("Steam Linux Runtime") => {
                Some((label.as_str(), false))
            }
            Row::Button { label, act: Act::InspectStorageCopy(copy), .. } if copy.app_id == 7001 => {
                Some((label.as_str(), true))
            }
            _ => None,
        }).collect();
        assert_eq!(ordered_desc.len(), 3);
        assert!(ordered_desc[0].0.contains("Steamworks") && !ordered_desc[0].1);
        assert!(ordered_desc[1].0.contains("Ordinary Game") && ordered_desc[1].1);
        assert!(ordered_desc[2].0.contains("Steam Linux Runtime 3.0") && !ordered_desc[2].1);
        // No 999 MiB sibling runtime leaked into root_a.
        assert!(!rows_desc.iter().any(|r| matches!(r, Row::Info { value, .. } if value.contains("999"))));

        // Smallest reverses cleanly: 445 MiB -> 500 MiB -> 560 MiB.
        let (ok_asc, rows_asc, _, _, _) = render(RootOrder::Smallest, receipt, true);
        assert!(ok_asc);
        let ordered_asc: Vec<(&str, bool)> = rows_asc.iter().filter_map(|row| match row {
            Row::Info { label, .. } if label.contains("Steamworks") || label.contains("Steam Linux Runtime") => {
                Some((label.as_str(), false))
            }
            Row::Button { label, act: Act::InspectStorageCopy(copy), .. } if copy.app_id == 7001 => {
                Some((label.as_str(), true))
            }
            _ => None,
        }).collect();
        assert_eq!(ordered_asc.len(), 3);
        assert!(ordered_asc[0].0.contains("Steam Linux Runtime 3.0") && !ordered_asc[0].1);
        assert!(ordered_asc[1].0.contains("Ordinary Game") && ordered_asc[1].1);
        assert!(ordered_asc[2].0.contains("Steamworks") && !ordered_asc[2].1);

        // Stale receipt and incomplete scan must not surface runtimes.
        let (ok_stale, rows_stale, _, _, _) = render(RootOrder::Largest, receipt + Duration::from_nanos(1), true);
        assert!(!ok_stale);
        assert!(!rows_stale.iter().any(|r| matches!(r, Row::Info { label, .. } if label.contains("Steamworks"))));
        let (ok_inc, rows_inc, _, _, _) = render(RootOrder::Largest, receipt, false);
        assert!(ok_inc);
        assert!(!rows_inc.iter().any(|r| matches!(r, Row::Info { label, .. } if label.contains("Steamworks"))));
        assert!(rows_inc.iter().any(|r| matches!(r, Row::Info { label, value } if label == t!("Installed games") && value == t!("Unknown"))));
    }

    #[test]
    fn w12_root_details_expose_only_its_received_slice_and_never_retarget() {
        let mut bp = BigPicture::default();
        let now = Instant::now();
        let roots = [PathBuf::from("/fixture/internal"), PathBuf::from("/fixture/removable")];
        let selected = storage_details::ReadOnlyLibrarySelection::from_visible_row(now, &roots[1]);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Unavailable));
        bp.settings.storage_cache = Some((now, roots.iter().map(|r| entry(r)).collect(), 0));
        let VolumeSnapshot::Ready { receipt, entries } = storage_volume_snapshot(&bp.settings, &roots, now, &selected)
        else { panic!("current same-root receipt"); };
        assert_eq!(receipt, now);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, roots[1]);

        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots[..1], now, &selected), VolumeSnapshot::RootMissing));
        let duplicate = [roots[1].clone(), roots[1].clone()];
        assert!(matches!(storage_volume_snapshot(&bp.settings, &duplicate, now, &selected), VolumeSnapshot::Duplicate));
        bp.settings.storage_cache.as_mut().unwrap().1.push(entry(&roots[1]));
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Duplicate));
        bp.settings.storage_cache.as_mut().unwrap().1.pop();

        let (_tx, rx) = std::sync::mpsc::channel();
        bp.settings.storage_rx = Some(rx);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Scanning));
        bp.settings.storage_rx = None;
        bp.settings.cache_clearing = true;
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Unavailable));
        bp.settings.cache_clearing = false;
        let expired = now + STORAGE_DETAILS_MAX_AGE + Duration::from_millis(1);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, expired, &selected), VolumeSnapshot::Expired));

        let replacement = now + Duration::from_secs(1);
        bp.settings.storage_cache.as_mut().unwrap().0 = replacement;
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, now, &selected), VolumeSnapshot::Expired));
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, replacement, &selected), VolumeSnapshot::Expired));
        let new_selection = storage_details::ReadOnlyLibrarySelection::from_visible_row(replacement, &roots[1]);
        assert!(matches!(storage_volume_snapshot(&bp.settings, &roots, replacement, &new_selection), VolumeSnapshot::Ready { .. }));
    }
}

// Retain the inert fixture entry point; only the Frame-backed host can
// offer a Manage handoff, and a readout cannot authorize an operation.
pub(super) fn draw_cached_storage_details(
    bp: &mut BigPicture, ui: &Ui, view: Rect, pad: f32, scale: f32,
    current_roots: &[PathBuf], now: Instant,
) {
    draw_storage_details_body(bp, ui, view, pad, scale, current_roots, now, false, true, None, None, &[], 0.0,
        storage_details::DetailPresentation::default());
}

pub(super) fn draw_live_storage_details(bp: &mut BigPicture, ui: &Ui, f: &mut Frame) {
    stamp_storage_detail_session(bp, f);
    let text_pct = bp.settings.ensure_accessibility_loaded().ui_text_scale_pct;
    super::super::steam_ui::settings_paint::publish_native_text_scale(ui.ctx(), text_pct);
    let now = Instant::now();
    let requested = bp.settings.storage_detail_parent.as_ref().and_then(|parent| parent.copy.clone());
    // Non-Steam compat layout stays strictly read-only and never enables Manage.
    let can_manage = bp.is_steam_skin()
        && requested.as_ref().is_some_and(|copy| storage_manage_copy_is_current(bp, f, copy));
    let valid_scope = storage_probe_state(ui.ctx()).is_some_and(|scan| {
        let scan = scan.lock().unwrap_or_else(|e| e.into_inner());
        scan.scope.owner == f.app.state.steam_id && scan.scope.login == f.app.state.launch_epoch
            && scan.scope.inventory_rev == f.app.local_rev
    });
    let selected = bp.settings.storage_detail_parent.as_ref().map(|parent| parent.selected.clone());
    let (media, row_content) = selected.as_ref().filter(|_| bp.is_steam_skin() && requested.is_none() && valid_scope)
        .map(|selection| storage_media_rows_with_content(bp, f, ui.ctx(), selection)).unwrap_or_default();
    let media_owner = storage_media_owner(f);
    // Do not call storage_media_rows or start any probe for a selected copy.
    // Only this exact scope's already valid read-only evidence may preserve an
    // accounting classification. The body still checks receipt/mount/scope.
    let live_content = if requested.is_some() {
        selected.as_ref().filter(|_| bp.is_steam_skin() && valid_scope)
            .and_then(|selection| passive_storage_media_content(f, ui.ctx(), selection, now))
    } else { row_content };
    let copy_media_verified = requested.is_some() && live_content.is_some();
    let presentation = storage_details::DetailPresentation::current(
        &f.app.state, f.app.apps_rev, bp.is_steam_skin() && !f.app.demo, copy_media_verified,
    );
    let (manage, media_action) = draw_storage_details_body(bp, ui, f.view, f.pad, f.s,
        &f.app.local.libraries, now, can_manage, valid_scope, media_owner, live_content.as_ref(), &media, f.stick_scroll, presentation);
    if bp.is_steam_skin() && let Some(action) = media_action && let Some(selected) = selected {
        activate_storage_media(bp, f, ui.ctx(), &selected, action, true);
        return;
    }
    if bp.is_steam_skin() && manage && let Some(copy) = requested
        && storage_selection_is_live(bp, f, ui.ctx(), &copy.volume)
        && usable_storage_cache(&bp.settings, &f.app.local.libraries, Instant::now())
            .is_some_and(|(at, entries)| observed_storage_copy(&copy, at, entries))
        && storage_manage_copy_is_current(bp, f, &copy)
        && (!cfg!(target_os = "linux") || storage_exact_mount_current(ui.ctx(), &copy))
    {
        let owner = f.app.state.steam_id;
        let login = f.app.state.launch_epoch;
        let id = copy.app_id;
        let anchor = bp.settings.storage_detail_parent.as_ref().map(|parent| StorageCopyReturn::manage_copy(
            owner, login, copy, parent.copy_rank, parent.pos, parent.target,
        ));
        if close_storage_details(bp) && open_storage_top_app(bp, id, f.now) {
            bp.settings.storage_copy_return = anchor;
            ui.ctx().request_repaint();
        }
    }
}

fn storage_detail_drag_delta(ui: &Ui, body: Rect, id: Id) -> f32 {
    if !ui.is_enabled() {
        return 0.0;
    }
    // Register before the click-only detail rows, as with an egui ScrollArea.
    // A tap still belongs to its row; a drag belongs to this viewport.
    let response = ui.interact(body, id, egui::Sense::drag());
    if !response.dragged_by(egui::PointerButton::Primary) {
        return 0.0;
    }
    let delta = response.drag_delta().y;
    if !delta.is_finite() || delta == 0.0 {
        return 0.0;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|data| {
        if data.get_temp::<u64>(id) == Some(frame) {
            0.0
        } else {
            data.insert_temp(id, frame);
            delta
        }
    })
}

#[test]
fn w52_storage_detail_touch_drag_does_not_activate_a_row() {
    use egui::{Event, Modifiers, PointerButton, pos2};

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));
    let body = Rect::from_min_max(pos2(80.0, 100.0), pos2(710.0, 550.0));
    let row = Rect::from_min_max(pos2(80.0, 200.0), pos2(710.0, 340.0));
    let id = Id::unique("storage-detail-touch-fixture");
    let start = pos2(200.0, 300.0);
    let end = pos2(200.0, 250.0);
    let edge = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    // This headless gesture fixture still owns a renderer's texture lifetime
    // across frames (including the warm-up that uploads the font atlas).
    let mut draw = |events| {
        let mut motion = 0.0;
        let mut clicked = false;
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
            |ui| {
                motion += storage_detail_drag_delta(ui, body, id);
                clicked |= ui.interact(row, id.with("row"), egui::Sense::click()).clicked();
            },
        );
        let retiring = textures.with_frame(&mut output, |frame, output| {
            for primitive in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                if let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive {
                    assert!(frame.image(mesh.texture_id).is_some(), "mesh used an unbound texture");
                }
            }
            let mut retiring = std::collections::HashSet::new();
            for &id in &output.textures_delta.free {
                assert!(retiring.insert(id) && frame.image(id).is_some(), "free before upload");
            }
            retiring
        });
        for id in retiring { assert!(textures.image(id).is_none(), "retired texture still resident"); }
        (motion, clicked)
    };

    draw(vec![]);
    assert_eq!(draw(vec![Event::PointerMoved(start), edge(start, true)]), (0.0, false));
    let (motion, clicked) = draw(vec![Event::PointerMoved(end)]);
    assert!(motion < 0.0, "a swipe moves the read-only viewport toward lower rows");
    assert!(!clicked);
    assert!(!draw(vec![edge(end, false)]).1, "a swipe release is not a row tap");
    assert_eq!(draw(vec![edge(end, true)]), (0.0, false));
    assert_eq!(draw(vec![edge(end, false)]), (0.0, true));

    // Reversing a swipe over the same row must not turn its release into a tap.
    assert_eq!(draw(vec![edge(end, true)]), (0.0, false));
    let (motion, clicked) = draw(vec![Event::PointerMoved(start)]);
    assert!(motion > 0.0, "a reverse swipe moves toward higher rows");
    assert!(!clicked);
    assert!(!draw(vec![edge(start, false)]).1, "reverse swipe is not a row tap");
    assert_eq!(draw(vec![edge(start, true)]), (0.0, false));
    assert_eq!(draw(vec![edge(start, false)]), (0.0, true));
}

#[allow(clippy::too_many_arguments)]
fn draw_storage_details_body(
    bp: &mut BigPicture, ui: &Ui, view: Rect, pad: f32, scale: f32,
    current_roots: &[PathBuf], now: Instant, can_manage: bool, valid_scope: bool,
    media_owner: Option<(u64, u64)>, live_content: Option<&Arc<StorageMediaContent>>, media: &[StorageMediaRow],
    stick_scroll: f32, mut presentation: storage_details::DetailPresentation<'_>,
) -> (bool, Option<StorageMediaAction>) {
    let Some(parent) = bp.settings.storage_detail_parent.as_ref() else { return (false, None) };
    let selection = parent.selected.clone();
    let copy = parent.copy.clone();

    use super::super::steam_ui::settings_paint;
    let s = primitives::sanitize_scale(scale);
    let text = settings_paint::text_scale_factor(settings_paint::native_text_scale_pct(ui.ctx()));
    let clip = view.intersect(ui.clip_rect());
    if !clip.is_positive() { return (false, None); }
    let pad = pad.max(0.0).min(clip.width() * 0.2);
    let left = clip.left() + pad;
    let right = clip.right() - pad;
    let top = clip.top() + 8.0 * s;
    let painter = ui.painter().with_clip_rect(clip);
    let title = storage_details::storage_text_galley(&painter, t!("Library details"),
        settings_paint::with_text_scale(w::font_bold(38.0 * s), text), right - left);
    let body_top = (top + (68.0 * s).max(title.size().y.ceil() + 16.0 * s)).min(clip.bottom());
    painter.galley(pos2(left, top), title, steam_skin_settings::COLOR_TEXT_PRIMARY);
    let body = Rect::from_min_max(
        pos2(left, body_top), pos2(right, (clip.bottom() - 6.0 * s).max(body_top)),
    ).intersect(clip);
    if !body.is_positive() { return (false, None); }
    bp.preferred = Some(storage_details::back_id());
    let drag_id = selection.row_id().with((
        "storage-detail-scroll",
        parent.opened_at,
        selection.receipt(),
        copy.as_ref().map(storage_details::StorageCopyRow::row_id),
        bp.page_focus_epoch,
    ));
    let drag = storage_detail_drag_delta(ui, body, drag_id);
    let pos = bp.scroller("storage-details").pos;
    let origin = body.top() - pos;
    let mut accounted_runtimes: Arc<[local::StorageRuntimeEntry]> = Arc::from([]);
    let mut snapshot = storage_volume_snapshot(&bp.settings, current_roots, now, &selection);
    if let Some(state) = storage_probe_state(ui.ctx()) {
        let scan = state.lock().unwrap_or_else(|e| e.into_inner());
        if let storage_details::VolumeSnapshot::Ready { receipt, entries } = snapshot {
            if scan.scope.visit != bp.page_since.to_bits()
                || scan.scope.mounts != storage_mounts(ui.ctx(), now, false)
                || !matches!(&scan.phase, ProbePhase::Ready { .. })
            {
                snapshot = storage_details::VolumeSnapshot::Expired;
            } else {
                let sample = match (&scan.phase, selection.volume()) {
                    (ProbePhase::Ready { readouts, .. }, Some(key)) if valid_scope && scan.ticket == receipt =>
                        sampled_volume_readout(readouts, receipt, key),
                    _ => None,
                };
                snapshot = if let Some(sample) = sample {
                    accounted_runtimes = Arc::clone(&sample.runtimes);
                    presentation = presentation.with_media_agreement(
                        sample.media_agreement.as_ref().is_some_and(|evidence| evidence.agrees(live_content)));
                    storage_details::VolumeSnapshot::Accounted {
                        receipt,
                        entries,
                        usage: sampled_volume_owner_baseline(sample, media_owner),
                        app_usage_complete: sample.app_usage_complete,
                        runtimes: &accounted_runtimes,
                    }
                } else {
                    storage_details::VolumeSnapshot::Unavailable
                };
            }
        }
        ui.ctx().request_repaint_after(MOUNT_CHECK_INTERVAL);
    } else if matches!(snapshot, storage_details::VolumeSnapshot::Ready { .. }) {
        snapshot = storage_details::VolumeSnapshot::Unavailable;
    }
    if let storage_details::VolumeSnapshot::Accounted { receipt, .. } = &snapshot {
        let next = STORAGE_DETAILS_MAX_AGE.saturating_sub(now.saturating_duration_since(*receipt));
        ui.ctx().request_repaint_after(next.max(Duration::from_millis(5)));
    }
    if !valid_scope { snapshot = storage_details::VolumeSnapshot::Expired; }
    let result = storage_details::draw_observed(
        ui, &mut bp.focus, body, origin, s, text, ui.is_enabled(), &selection, snapshot, copy.as_ref(), can_manage, media,
        observed_storage_summary, Some(drag_id), presentation,
    );
    if result.back {
        if close_storage_details(bp) {
            ui.ctx().request_repaint();
        }
        return (false, None);
    }
    if !ui.is_enabled() {
        return (false, None);
    }
    let reveal = bp.focus.moved.then(|| bp.focus.focused()).flatten()
        .map(|(rect, _)| (rect.top() - origin, rect.bottom() - origin));
    let scroll = bp.scroller("storage-details");
    if drag != 0.0 {
        // Direct manipulation starts from the painted position, not a
        // wheel/focus target still waiting to animate.
        scroll.pos -= drag;
        scroll.target = scroll.pos;
        ui.ctx().request_repaint();
    } else {
        let wheel = if ui.rect_contains_pointer(body) {
            ui.input(|input| input.smooth_scroll_delta.y)
        } else {
            0.0
        };
        let manual = stick_scroll - wheel;
        if manual.is_finite() {
            scroll.target += manual;
        }
        if let Some((start, end)) = reveal {
            scroll.reveal(start, end, body.height(), 16.0 * s);
        }
    }
    scroll.clamp(result.next_y - origin, body.height());
    scroll.step(ui);
    (result.manage, result.media)
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct StorageEntry {
    pub(super) path: PathBuf,
    pub(super) free_bytes: Option<u64>,
    pub(super) summary: local::ContentSummary,
    pub(super) breakdown: local::storage_breakdown::LibraryStorageBreakdown,
    pub(super) per_game: std::collections::BTreeMap<model::AppId, local::storage_breakdown::PerGameStorageBreakdown>,
    pub(super) cached_copies: Vec<storage_details::CachedCopy>,
    pub(super) orphaned: local::storage_breakdown::OrphanedStorageSummary,
    pub(super) mount_summary: hardware_info::StorageMountSummary,
    pub(super) verified_removable_mount: Option<PathBuf>,
}

/// Aurora-local preferred default install drive (never mutates Steam VDFs).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct StorageUiPrefs {
    pub(super) default_library_path: Option<String>,
}

pub(super) const STORAGE_PREFS_FILENAME: &str = "storage_prefs.json";

const SPEEDS_KBPS: [u32; 7] = [1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000];
const CONNECTIONS: [u32; 6] = [4, 8, 16, 24, 32, 48];

#[derive(Clone)]
pub(super) struct StorageDetailParent {
    opened_at: Instant,
    pub(super) selected: storage_details::ReadOnlyLibrarySelection,
    pub(super) copy: Option<storage_details::StorageCopyRow>,
    copy_rank: Option<usize>,
    pub(super) row_index: Option<usize>,
    pub(super) pos: f32,
    pub(super) target: f32,
    steam_skin: bool,
    owner: Option<model::SteamId>,
    login: Option<u64>,
}

pub(super) const STORAGE_DETAILS_MAX_AGE: Duration = Duration::from_secs(15);

pub(super) fn gap8_download_key(row: &Row) -> &str {
    match row {
        Row::Choice { key, .. } | Row::Button { key, .. } | Row::Toggle { key, .. } => key,
        _ => "",
    }
}

#[cfg(test)]
#[test]
fn m52t_storage_warm_and_updated_cancel_are_new_input_boundaries() {
    use egui::{Event, Modifiers, PointerButton, pos2};
    let now=Instant::now();
    let old_a=test_volume_key("/fixture/A/Same",10,now);
    let old_b=test_volume_key("/fixture/B/Same",20,now);
    let selected=storage_details::ReadOnlyLibrarySelection::from_volume(&old_b);
    let screen=Rect::from_min_max(pos2(0.,0.),pos2(800.,600.));
    let body=Rect::from_min_max(pos2(80.,100.),pos2(710.,550.));
    let start=pos2(200.,300.);
    let end=pos2(200.,250.);
    let edge=|pos,pressed| Event::PointerButton {pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
    let make_entry=|key:&storage_details::VolumeKey| StorageEntry {
        path:key.root.clone(), free_bytes:Some(1), summary:Default::default(),
        breakdown:Default::default(), per_game:Default::default(), cached_copies:vec![],
        orphaned:Default::default(), mount_summary:Default::default(), verified_removable_mount:None,
    };
    let usage=|total,free| VolumeStorageUsage {
        capacity:local::storage_breakdown::VolumeCapacity::measured(total,free), categories:None,
    };
    let account=|key:&storage_details::VolumeKey,total,free| AccountedVolume {
        mount:key.mount.clone(),usage:usage(total,free),app_usage_complete:false,
        media_owner:None,media_agreement:None,runtimes:Arc::from([]),
    };
    for case in 0..4 {
        let receipt=if case==0 {now} else {now+Duration::from_millis(10)};
        let a=storage_details::VolumeKey{receipt,..old_a.clone()};
        let mut b=storage_details::VolumeKey{receipt,..old_b.clone()};
        if case==2 {b.mount.inode+=1;}
        let ea=make_entry(&a);
        let eb=make_entry(&b);
        // Same caption, reversed inventory order, distinct byte readouts.
        let entries=if case==3 {vec![ea.clone()]} else {vec![eb.clone(),ea.clone()]};
        let identities=VolumeIdentities::from([(a.root.clone(),a.mount.clone()),(b.root.clone(),b.mount.clone())]);
        let readouts:VolumeReadouts=Arc::new(std::collections::BTreeMap::from([
            (a.root.clone(),account(&a,1000,100)),
            (b.root.clone(),account(&b,2000,if case==0 {800}else{600})),
        ]));
        let keys=paint_volume_keys(receipt,&entries,&identities,Some(&readouts));
        assert_eq!(keys.len(),if case==3 {1}else{2});
        assert_eq!(keys[0].1.root,a.root);
        if case!=3 {assert_eq!(keys[1].1.root,b.root);}
        for (index,key) in &keys {
            assert_eq!(key.root,entries[*index].path);
            assert_eq!(indexed_usage(&keys,&readouts,receipt,*index),Some(
                if key.root==b.root {usage(2000,if case==0 {800}else{600})}else{usage(1000,100)}));
        }
        if case!=0 {assert!(sampled_volume(&readouts,receipt,&old_b).is_none());}
        if case==2 {let wrong=storage_details::VolumeKey{receipt,..old_b.clone()};
            assert!(sampled_volume(&readouts,receipt,&wrong).is_none());}
        let rows=keys.iter().map(|(index,key)|
            storage_details_entry_row_for(storage_details::ReadOnlyLibrarySelection::from_volume(key),&entries[*index],"Same")
        ).collect::<Vec<_>>();
        let ctx=egui::Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut tx=crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        bp.open_settings_at(STORAGE,1.);
        bp.settings.last_row_index=Some(1);
        bp.settings.storage_cache=Some((now,vec![make_entry(&old_a),make_entry(&old_b)],0));
        bp.scroller("rows").pos=83.;
        bp.scroller("rows").target=91.;
        let roots=[old_a.root.clone(),old_b.root.clone()];
        assert!(enter_storage_details(&mut bp,&roots,now,selected.clone()));
        apply_storage_transition_focus(&mut bp);
        let drag_id=selected.row_id().with("m52t storage drag");
        for (events,dragging) in [
            (vec![],false),(vec![Event::PointerMoved(start),edge(start,true)],false),
            (vec![Event::PointerMoved(end)],true),
        ] {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,focused:true,..Default::default()},|ui|{
                bp.focus.begin(ui,None,false);
                let delta=storage_detail_drag_delta(ui,body,drag_id);
                assert_eq!(delta<0.,dragging);
            });
            tx.finish(&mut out);
        }
        // Physical cancel while detail scrolling is active. Original row
        // may already be focused after apply_transition, even for a warm receipt.
        assert!(close_storage_details(&mut bp));
        apply_storage_transition_focus(&mut bp);
        assert_eq!(bp.focus.current,Some(selected.row_id()));
        let scope=storage_details::StorageRootFocusScope{visit:bp.page_focus_epoch,opened:bp.page_since.to_bits(),
            owner:None,login:0,connection:None,viewport:ctx.viewport_id()};
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,
            events:vec![edge(end,false)],..Default::default()},|ui|{
            // Long-hold companion A lands during the same returned frame.
            bp.focus.begin(ui,None,true);
            assert!(settle_storage_detail_return(&mut bp,&ctx,scope,true,None,&rows),
                "a one-shot Back must fence input even when the warm row ID is unchanged");
            assert!(!bp.focus.take_press(),"stale confirmation reached returned root");
            let expected=if case>=2 {nav_id(STORAGE)}
                else {storage_details::ReadOnlyLibrarySelection::from_volume(&b).row_id()};
            assert_eq!(bp.focus.current,Some(expected));
            assert_eq!((bp.scroller("rows").pos,bp.scroller("rows").target),
                if case>=2 {(0.,0.)} else {(83.,91.)});
            assert!(bp.settings.storage_copy_return.is_none());
            assert!(!storage_details_open(&bp));
            assert!(!settle_storage_detail_return(&mut bp,&ctx,scope,true,None,&rows),"return is one-shot");
        });
        tx.finish(&mut out);
    }
}
