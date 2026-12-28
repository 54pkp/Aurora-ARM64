//! Account delivery settings: project only rows returned by the current CM
//! session, with the target and type semantics verified against Steam Settings.

use super::*;
use client::{
    NotificationDelivery as Delivery, NotificationPreference, NotificationPreferenceResult,
    NotificationPreferencesError as PrefError, NotificationPreferencesSnapshot as Snapshot,
    NotificationPreferencesState as PrefState,
};
use model::{FamilyRole, SteamId};
use std::sync::{Arc, Mutex};
use tokio::sync::{oneshot, watch};

const CHANNELS: [Delivery; 3] = [Delivery::Popup, Delivery::Mobile, Delivery::Feed];

fn channel_name(channel: Delivery) -> &'static str {
    match channel {
        Delivery::Popup => t!("Pop-ups"),
        Delivery::Mobile => t!("Mobile app"),
        Delivery::Feed => t!("Steam notification feed"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group { Store, Personal, Wishlist, Family }

impl Group {
    fn label(self) -> &'static str {
        match self {
            Self::Store => t!("Store news"),
            Self::Personal => t!("Personal activity"),
            Self::Wishlist => t!("Wishlist activity"),
            Self::Family => t!("Steam Family activity"),
        }
    }
}

#[derive(Clone, Copy)]
struct Category {
    kind: i32,
    group: Group,
    role: Option<FamilyRole>,
    label: fn() -> &'static str,
}

impl Category {
    fn applies(self, role: FamilyRole) -> bool {
        self.role.is_none_or(|required| required == role)
    }
}

macro_rules! category {
    ($kind:literal, $group:ident, $label:literal) => {
        Category { kind: $kind, group: Group::$group, role: None, label: || t!($label) }
    };
    ($kind:literal, $group:ident, $label:literal, $role:ident) => {
        Category { kind: $kind, group: Group::$group, role: Some(FamilyRole::$role), label: || t!($label) }
    };
}

// Ordered roles and types from the account settings matrix, not generic
// notification enum membership. The GET rows additionally decide availability.
static CATEGORIES: [Category; 18] = [
    category!(6, Store, "Major sales"),
    category!(5, Personal, "Friend invitations"),
    category!(3, Personal, "Replies to followed discussions"),
    category!(4, Personal, "New inventory items"),
    category!(2, Personal, "Gifts received"),
    category!(9, Personal, "Trade offers received"),
    category!(11, Personal, "Steam Support replies"),
    category!(12, Personal, "Steam Turn notifications"),
    category!(28, Personal, "Playtest and Limited Launch invitations"),
    category!(8, Wishlist, "Wishlist sales"),
    category!(16, Family, "Steam Family invitations", Adult),
    category!(17, Family, "Child purchase requests", Adult),
    category!(15, Family, "Child requests for Steam features", Adult),
    category!(18, Family, "Child requests for more playtime", Adult),
    category!(19, Family, "Responses to my purchase requests", Child),
    category!(20, Family, "Responses to my Steam feature requests", Child),
    category!(21, Family, "Responses to my playtime requests", Child),
    category!(22, Family, "Requested games received", Child),
];

// The UI grid projects only these exact provider-owned keys. Its three
// columns are delivery targets, never aliases of local Sound or email.
pub(in crate::bigpicture::settings) fn matrix_columns() -> [&'static str; 3] {
    CHANNELS.map(channel_name)
}

pub(in crate::bigpicture::settings) fn matrix_key(row: usize, column: usize) -> Option<String> {
    Some(format!("notif-account-{}-{}", CATEGORIES.get(row)?.kind, *CHANNELS.get(column)? as u32))
}

pub(in crate::bigpicture::settings) fn matrix_position(key: &str) -> Option<(usize, usize)> {
    let (kind, bit) = key.strip_prefix("notif-account-")?.split_once('-')?;
    let kind: i32 = kind.parse().ok()?;
    let bit: u32 = bit.parse().ok()?;
    let row = CATEGORIES.iter().position(|c| c.kind == kind)?;
    let col = CHANNELS.iter().position(|c| *c as u32 == bit)?;
    (matrix_key(row, col).as_deref() == Some(key)).then_some((row, col))
}

pub(super) fn matrix_labels(row: usize) -> Option<(&'static str, &'static str)> {
    let c = CATEGORIES.get(row)?;
    Some(((c.label)(), c.group.label()))
}

pub(in crate::bigpicture::settings) fn matrix_scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context)
    -> Option<(SteamId, u64, u64, egui::ViewportId)>
{
    let scope = current_lease(bp, f, ctx)?.scope;
    Some((scope.owner, scope.epoch, scope.visit, scope.viewport))
}

fn supported<'a>(
    rows: &'a [NotificationPreference],
    role: FamilyRole,
) -> impl Iterator<Item = (Category, u32)> + 'a {
    CATEGORIES.iter().copied().filter_map(move |category| {
        let row = rows.iter().find(|row| row.notification_type == category.kind)?;
        category.applies(role).then_some((category, row.notification_targets))
    })
}

fn verified_family_role(state: &client::State) -> FamilyRole {
    let Some(status) = state.family.as_ref().and_then(|value| value.as_ref().ok()) else {
        return FamilyRole::Unknown;
    };
    let Some(family) = status.family.as_ref().filter(|family| family.id != 0) else {
        return FamilyRole::Unknown;
    };
    let mut members = family.members.iter().filter(|member| member.steam_id == state.steam_id);
    if members.next().is_some_and(|member| member.role == status.role) && members.next().is_none() {
        status.role
    } else {
        FamilyRole::Unknown
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    owner: SteamId,
    epoch: u64,
    visit: u64,
    viewport: egui::ViewportId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lease {
    scope: Scope,
    frame: u64,
    pass: u64,
}

impl Lease {
    fn continues(self, next: Self) -> bool {
        self.scope == next.scope
            && (self.frame == next.frame || self.frame.checked_add(1) == Some(next.frame))
    }
}

fn current_lease(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Lease> {
    let s = &f.app.state;
    (bp.active && bp.is_steam_skin() && bp.page() == Page::Settings
        && bp.settings.section == NOTIFICATIONS && !f.app.demo && !f.app.exiting
        && s.phase == client::state::Phase::LoggedIn && s.online() && s.account != "demo"
        && s.steam_id != 0 && s.launch_epoch != 0)
        .then_some(Lease {
            scope: Scope {
                owner: s.steam_id,
                epoch: s.launch_epoch,
                visit: bp.page_focus_epoch,
                viewport: ctx.viewport_id(),
            },
            frame: ctx.cumulative_frame_nr(),
            pass: ctx.cumulative_pass_nr(),
        })
}

fn current_snapshot(snapshot: &Snapshot, lease: Lease) -> bool {
    snapshot.is_current(lease.scope.owner, lease.scope.epoch)
}

struct Pending {
    result: oneshot::Receiver<NotificationPreferenceResult>,
    before: Snapshot,
}

struct View {
    lease: Lease,
    receiver: Option<watch::Receiver<PrefState>>,
    pending: Option<Pending>,
    notice: Option<&'static str>,
}

impl View {
    fn new(lease: Lease, client: &client::Client) -> Self {
        Self {
            lease,
            receiver: client.try_watch_notification_preferences(lease.scope.owner, lease.scope.epoch),
            pending: None,
            notice: None,
        }
    }

    fn read(&self) -> PrefState {
        self.receiver.as_ref().filter(|rx| rx.has_changed().is_ok())
            .map(|rx| rx.borrow().clone()).unwrap_or(PrefState::Unavailable(PrefError::ReadUnavailable))
    }

    fn take_receipt(&mut self) -> Option<&'static str> {
        let outcome = match self.pending.as_mut()?.result.try_recv() {
            Ok(outcome) => outcome,
            Err(oneshot::error::TryRecvError::Empty) => return None,
            Err(oneshot::error::TryRecvError::Closed) => Err(PrefError::WriteUnconfirmed),
        };
        self.pending = None;
        let notice = match outcome {
            Ok(snapshot) if current_snapshot(&snapshot, self.lease) => {
                t!("Account notification preference saved and verified.")
            }
            Ok(_) | Err(PrefError::WriteUnconfirmed | PrefError::ReadUnavailable) => {
                t!("Steam has not confirmed this notification change.")
            }
            Err(PrefError::ReadbackMismatch) => {
                t!("Steam returned a different notification preference.")
            }
            Err(PrefError::StaleSnapshot | PrefError::Busy | PrefError::NotCurrent) => {
                t!("The notification preference changed or is no longer available. Try again.")
            }
        };
        self.notice = Some(notice);
        Some(notice)
    }
}

type Handle = Arc<Mutex<Option<View>>>;

fn id(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("w47-account-notification-view", ctx.viewport_id()))
}

fn retire(ctx: &egui::Context) {
    let key = id(ctx);
    ctx.data_mut(|data| data.remove::<Handle>(key));
}

fn current_handle(ctx: &egui::Context) -> Option<Handle> {
    let key = id(ctx);
    ctx.data(|data| data.get_temp::<Handle>(key))
}

// id() reads the current viewport under Context's lock. Resolve it before
// borrowing data so the read, creation and retirement use one pure data lock.
fn ensure_handle(ctx: &egui::Context) -> Handle {
    let key = id(ctx);
    ctx.data_mut(|data| data.get_temp_mut_or_default::<Handle>(key).clone())
}

fn register_retirement(ctx: &egui::Context) {
    let hook_id = egui::Id::new("w47-account-notification-retirement-hook");
    let registered = ctx.data_mut(|data| {
        let registered = data.get_temp_mut_or_default::<bool>(hook_id);
        std::mem::replace(registered, true)
    });
    if !registered {
        ctx.on_end_pass("w47-account-notification-retirement", Arc::new(|ui| {
            let ctx = ui.ctx();
            if ctx.will_discard() { return; }
            let Some(handle) = current_handle(ctx) else { return; };
            let frame = ctx.cumulative_frame_nr();
            let pass = ctx.cumulative_pass_nr();
            let drawn = handle.lock().ok().and_then(|guard| guard.as_ref().map(|view| {
                view.lease.frame == frame && view.lease.pass == pass
            })).unwrap_or(false);
            if !drawn { retire(ctx); }
        }));
    }
}

fn info(label: &'static str, value: &'static str) -> Row {
    Row::Info { label: label.into(), value: value.into() }
}

fn activation_is_current(expected: Lease, bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    !ctx.will_discard() && !settings_dropdown_open(bp) && !bp.settings.steam_theme_nav.is_open()
        && current_lease(bp, f, ctx) == Some(expected)
}

fn retry_row(lease: Lease) -> Row {
    action_row("notif-account-retry", icons::BELL, t!("Try again"), act(move |bp, f, ctx| {
        if !activation_is_current(lease, bp, f, ctx) { return; }
        let Some(handle) = current_handle(ctx) else { return; };
        let Ok(mut guard) = handle.lock() else { return; };
        let Some(view) = guard.as_ref() else { return; };
        if view.lease == lease && view.pending.is_none() && matches!(view.read(), PrefState::Unavailable(_)) {
            *guard = Some(View::new(lease, &f.app.client));
            drop(guard);
            ctx.request_repaint();
        }
    }))
}

fn mask_row(
    rows: &mut Vec<Row>,
    lease: Lease,
    category: Category,
    channel: Delivery,
    mask: u32,
    snapshot: Option<&Snapshot>,
) {
    let on = channel.enabled(mask);
    let linked = channel.linked_feed(mask);
    let note = match (snapshot.is_some(), linked) {
        (false, _) => t!("Waiting for Steam to confirm this change."),
        (_, true) => t!("The Steam feed is required while pop-ups or mobile app notifications are on."),
        _ => "",
    };
    let action = match snapshot.filter(|_| !linked).cloned() {
        Some(snapshot) => act(move |bp, f, ctx| {
            if !activation_is_current(lease, bp, f, ctx) || !current_snapshot(&snapshot, lease)
                || !category.applies(verified_family_role(&f.app.state)) {
                return;
            }
            let Some(handle) = current_handle(ctx) else { return; };
            let Ok(mut guard) = handle.lock() else { return; };
            let Some(view) = guard.as_mut().filter(|view| view.lease == lease && view.pending.is_none()) else { return; };
            // Check the visible readback again before handing the exact one-shot
            // snapshot to the actor. It independently verifies the witness, full
            // preflight GET, login and transport before transmitting any SET.
            if !matches!(view.read(), PrefState::Ready(ref now)
                if current_snapshot(now, lease) && now.preferences().iter().any(|row|
                    row.notification_type == category.kind && row.notification_targets == mask)) {
                return;
            }
            view.notice = None;
            match f.app.client.try_set_notification_preference(&snapshot, category.kind, channel as u32, !on) {
                Some(result) => view.pending = Some(Pending { result, before: snapshot }),
                None => {
                    let message = t!("The notification preference changed or is no longer available. Try again.");
                    view.notice = Some(message);
                    f.actions.push(Action::Toast(message.into()));
                }
            }
            drop(guard);
            ctx.request_repaint();
        }),
        None => act(|_, _, _| {}),
    };
    // The same focus IDs, visible hit regions and Act dispatch as the C37
    // list fallback. Its Popup/Sound pair renderer is not a 3-channel grid.
    let key = format!("notif-account-{}-{}", category.kind, channel as u32);
    let label = format!("{} · {}", (category.label)(), channel_name(channel));
    rows.push(toggle_enabled(key, &label, note, on, snapshot.is_some() && !linked, action));
}

pub(super) fn append(rows: &mut Vec<Row>, bp: &BigPicture, f: &mut Frame, ctx: &egui::Context) {
    let title = t!("Account notification preferences");
    if !bp.is_steam_skin() {
        retire(ctx);
        rows.push(info(title, t!("Email, mobile and push notification preferences cannot be edited here.")));
        return;
    }
    let Some(lease) = current_lease(bp, f, ctx) else {
        retire(ctx);
        rows.push(info(title, t!("Sign in online to view account notification preferences.")));
        return;
    };
    register_retirement(ctx);
    let handle = ensure_handle(ctx);
    let Ok(mut guard) = handle.lock() else {
        rows.push(info(title, t!("Notifications unavailable")));
        return;
    };
    let view = guard.get_or_insert_with(|| View::new(lease, &f.app.client));
    if !view.lease.continues(lease) {
        *view = View::new(lease, &f.app.client);
    }
    view.lease = lease;
    if let Some(receipt) = view.take_receipt() {
        f.actions.push(Action::Toast(receipt.into()));
    }
    // A watch receiver requires no blocking work from the paint thread.
    // Request the existing repaint after releasing the view's mutex.
    let state = view.read();
    let pending = view.pending.as_ref();
    let (current, snapshot) = match (&state, pending) {
        (PrefState::Ready(snap), None) if current_snapshot(snap, lease) => {
            rows.push(info(title, view.notice.unwrap_or(t!("Email preferences are not edited here."))));
            (snap.preferences(), Some(snap))
        }
        (_, Some(pending)) => {
            rows.push(info(title, t!("Waiting for Steam to confirm this change.")));
            (pending.before.preferences(), None)
        }
        (PrefState::Unavailable(_), None) => {
            rows.push(info(title, view.notice.unwrap_or(t!("Could not read account notification preferences from Steam."))));
            rows.push(retry_row(lease));
            drop(guard);
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        (_, None) => {
            rows.push(info(title, t!("Loading account notification preferences from Steam.")));
            drop(guard);
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
    };
    let mut group = None;
    for (category, mask) in supported(current, verified_family_role(&f.app.state)) {
        if group != Some(category.group) {
            rows.push(info(category.group.label(), ""));
            group = Some(category.group);
        }
        for channel in CHANNELS {
            mask_row(rows, lease, category, channel, mask, snapshot);
        }
    }
    if group.is_none() {
        rows.push(info(t!("Steam notifications"), t!("Steam did not return editable preferences for this account.")));
    }
    drop(guard);
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w47_account_preferences_project_only_verified_types_and_current_family_role() {
        let row = |notification_type, notification_targets| NotificationPreference {
            notification_type, notification_targets,
        };
        let rows = [row(2, 0), row(6, 0x8000_0004), row(8, 9), row(16, 1), row(20, 3), row(28, 2), row(29, 15), row(777, 7)];
        let collect = |role| supported(&rows, role).map(|(cat, mask)| (cat.kind, mask)).collect::<Vec<_>>();
        assert_eq!(collect(FamilyRole::Unknown), [(6, 0x8000_0004), (2, 0), (28, 2), (8, 9)]);
        assert_eq!(collect(FamilyRole::Adult).last(), Some(&(16, 1)));
        assert_eq!(collect(FamilyRole::Child).last(), Some(&(20, 3)));
        assert!(supported(&[], FamilyRole::Adult).next().is_none());
    }

    #[test]
    fn w47_account_preferences_leaving_the_page_drops_the_watch() {
        let ctx = egui::Context::default();
        let (sender, receiver) = watch::channel(PrefState::Loading);
        let mut receiver = Some(receiver);
        let mut frame_output = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let Some(receiver) = receiver.take() else { return; };
            let lease = Lease {
                scope: Scope { owner: 7, epoch: 4, visit: 19, viewport: ctx.viewport_id() },
                frame: ctx.cumulative_frame_nr(),
                pass: ctx.cumulative_pass_nr(),
            };
            register_retirement(ctx);
            // Use production creation/read helpers, then seed only the
            // isolated in-memory watch. End-pass retirement is the real hook.
            let view = ensure_handle(ctx);
            *view.lock().unwrap() = Some(View {
                lease, receiver: Some(receiver), pending: None, notice: None,
            });
            assert!(Arc::ptr_eq(&view, &current_handle(ctx).unwrap()));
        });
        frame_output.textures_delta.clear();
        assert!(!sender.is_closed());
        let mut frame_output = ctx.run_ui(Default::default(), |_| {});
        frame_output.textures_delta.clear();
        assert!(sender.is_closed());
        assert!(current_handle(&ctx).is_none());
    }

    #[test]
    fn w50_notification_context_handle_create_read_retire_in_real_egui_pass() {
        let ctx = egui::Context::default();
        let mut frame_output = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            assert!(current_handle(ctx).is_none());
            let first = ensure_handle(ctx);
            assert!(Arc::ptr_eq(&first, &current_handle(ctx).unwrap()));
            assert!(Arc::ptr_eq(&first, &ensure_handle(ctx)));
            retire(ctx);
            assert!(current_handle(ctx).is_none());
            let next = ensure_handle(ctx);
            assert!(!Arc::ptr_eq(&first, &next));
            assert!(Arc::ptr_eq(&next, &current_handle(ctx).unwrap()));
            retire(ctx);
            assert!(current_handle(ctx).is_none());
        });
        frame_output.textures_delta.clear();
    }

    #[test]
    fn w47_account_preferences_lease_rejects_other_frame_owner_login_view_and_viewport() {
        let scope = Scope { owner: 7, epoch: 4, visit: 19, viewport: egui::ViewportId::ROOT };
        let seen = Lease { scope, frame: 30, pass: 41 };
        assert!(seen.continues(seen));
        assert!(seen.continues(Lease { frame: 31, ..seen }));
        let later_pass = Lease { pass: 42, ..seen };
        assert!(seen.continues(later_pass));
        assert_ne!(seen, later_pass);
        assert!(!seen.continues(Lease { frame: 32, ..seen }));
        assert!(!seen.continues(Lease { frame: 29, ..seen }));
        for changed in [
            Scope { owner: 8, ..scope },
            Scope { epoch: 5, ..scope },
            Scope { visit: 20, ..scope },
            Scope { viewport: egui::ViewportId::from_hash_of("other"), ..scope },
        ] {
            assert!(!seen.continues(Lease { scope: changed, ..seen }));
        }
    }
}
