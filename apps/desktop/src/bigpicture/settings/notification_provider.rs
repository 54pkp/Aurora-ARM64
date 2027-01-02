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

#[path = "notification_email.rs"]
pub(in crate::bigpicture::settings) mod notification_email;

const CHANNELS: [Delivery; 3] = [Delivery::Popup, Delivery::Mobile, Delivery::Feed];

fn channel_name(channel: Delivery) -> &'static str {
    match channel {
        Delivery::Popup => t!("Pop-ups"),
        Delivery::Mobile => t!("Mobile app"),
        Delivery::Feed => t!("Steam notification feed"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Group { Store, Personal, Wishlist, Family, Creator }

impl Group {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Store => t!("Store news"),
            Self::Personal => t!("Personal activity"),
            Self::Wishlist => t!("Wishlist activity"),
            Self::Family => t!("Steam Family activity"),
            Self::Creator => t!("Publisher and game news"),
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
pub(in crate::bigpicture::settings) fn matrix_columns() -> [&'static str; 4] {
    [t!("Email"), channel_name(Delivery::Popup), channel_name(Delivery::Mobile), channel_name(Delivery::Feed)]
}

// Email is a separate typed preference, never a new delivery bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MatrixEmail { Blank, Fixed, Optional(client::EmailOption) }

pub(super) fn matrix_email(row: usize) -> MatrixEmail {
    use client::EmailOption::*;
    match CATEGORIES.get(row).map(|c| c.kind) {
        Some(6) => MatrixEmail::Optional(SeasonalPromo),
        Some(8) => MatrixEmail::Optional(WishlistSales),
        Some(2 | 11 | 16 | 17) => MatrixEmail::Fixed,
        _ => MatrixEmail::Blank,
    }
}

pub(super) const MATRIX_GROUPS: [Group; 5] =
    [Group::Store, Group::Personal, Group::Wishlist, Group::Family, Group::Creator];

pub(super) fn group_email(group: Group) -> &'static [client::EmailOption] {
    use client::EmailOption::*;
    match group {
        Group::Store => &[SeasonalPromo],
        Group::Personal => &[CuratorConnect, LoyaltyAwardsReceived, YearInReview],
        Group::Wishlist => &[WishlistSales, WishlistReleases, WishlistDemoReleases],
        Group::Family => &[],
        Group::Creator => &[CreatorHomeReleases, CreatorHomeDemoReleases, InLibraryEvents, SeasonPassShip, RoadmapShip],
    }
}

#[derive(Clone, Copy)]
enum NavigationRow { Delivery(usize), Email(client::EmailOption) }

// Physical navigation order, separate from the three delivery-bit APIs.
// A missing delivery row's optional email keeps its logical position.
const NAV_ROWS: [NavigationRow; 28] = {
    use client::EmailOption::*;
    use NavigationRow::*;
    [Delivery(0), Delivery(1), Delivery(2), Delivery(3), Delivery(4), Delivery(5),
     Delivery(6), Delivery(7), Delivery(8), Email(CuratorConnect), Email(LoyaltyAwardsReceived),
     Email(YearInReview), Delivery(9), Email(WishlistReleases), Email(WishlistDemoReleases),
     Delivery(10), Delivery(11), Delivery(12), Delivery(13), Delivery(14), Delivery(15),
     Delivery(16), Delivery(17), Email(CreatorHomeReleases), Email(CreatorHomeDemoReleases),
     Email(InLibraryEvents), Email(SeasonPassShip), Email(RoadmapShip)]
};

pub(in crate::bigpicture::settings) fn matrix_navigation_len() -> usize { NAV_ROWS.len() }
pub(in crate::bigpicture::settings) fn matrix_navigation_key(row: usize, col: usize) -> Option<String> {
    match (*NAV_ROWS.get(row)?, col) {
        (NavigationRow::Delivery(row), 0) => match matrix_email(row) {
            MatrixEmail::Optional(option) => Some(notification_email::option_key(option)?.to_owned()),
            _ => None,
        },
        (NavigationRow::Delivery(row), 1..=3) => matrix_key(row, col-1),
        (NavigationRow::Email(option), 0) => Some(notification_email::option_key(option)?.to_owned()),
        _ => None,
    }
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

pub(super) fn matrix_group(row: usize) -> Option<Group> { Some(CATEGORIES.get(row)?.group) }

// Narrow fallback still displays the fixed email checks as read-only
// observations, never a fourth NotificationDelivery mask.
pub(super) fn fixed_email_fallback_key(row: usize) -> Option<String> {
    (matrix_email(row)==MatrixEmail::Fixed)
        .then(||format!("notif-account-fixed-email-{}",CATEGORIES[row].kind))
}
pub(in crate::bigpicture::settings) fn fixed_email_fallback(key: &str) -> bool {
    (0..CATEGORIES.len()).any(|row|fixed_email_fallback_key(row).as_deref()==Some(key))
}

pub(in crate::bigpicture::settings) fn matrix_labels(row: usize) -> Option<(&'static str, &'static str)> {
    let c = CATEGORIES.get(row)?;
    Some(((c.label)(), c.group.label()))
}

pub(in crate::bigpicture::settings) fn matrix_scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context)
    -> Option<(SteamId, u64, u64, egui::ViewportId)>
{
    let Some(lease) = current_lease(bp, f, ctx) else {
        // Being offline/unready while this page is still showing is not a
        // regular B/revisit. Even a retained clone of its old matrix receipt
        // must become invalid if the same login/visit comes back.
        if showing_notification_page(bp) { suspend_matrix_authority(ctx); }
        return None;
    };
    let scope = lease.scope;
    // Called before the parent consumes the previous matrix receipt for
    // navigation, not only at paint. Family/owner changes must revoke that
    // receipt before it can route an old key into a newly laid out row.
    let generation = sync_matrix_authority(ctx, scope)?;
    // A caller may already hold a clone of the old receipt before this
    // function runs. Merely erasing it from ctx is insufficient: the
    // public tuple must also have a new non-reused presentation generation.
    Some((scope.owner, scope.epoch, generation, scope.viewport))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FamilyBinding {
    id: u64,
    role: FamilyRole,
    joined: u64,
}

fn family_binding(owner: SteamId, status: Option<&model::FamilyStatus>) -> Option<FamilyBinding> {
    let status = status?;
    if owner == 0 || !matches!(status.role, FamilyRole::Adult | FamilyRole::Child) { return None; }
    let family = status.family.as_ref().filter(|family| family.id != 0)?;
    let mut members = family.members.iter().filter(|member| member.steam_id == owner);
    let member = members.next()?;
    (member.role == status.role && members.next().is_none()).then_some(FamilyBinding {
        id: family.id,
        role: status.role,
        joined: member.joined,
    })
}

fn verified_family_binding(state: &client::State) -> Option<FamilyBinding> {
    family_binding(state.steam_id, state.family.as_ref().and_then(|value| value.as_ref().ok()))
}

fn role_for(binding: Option<FamilyBinding>) -> FamilyRole {
    binding.map_or(FamilyRole::Unknown, |binding| binding.role)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    owner: SteamId,
    epoch: u64,
    visit: u64,
    viewport: egui::ViewportId,
    family: Option<FamilyBinding>,
}

impl Scope {
    // A regular settings revisit may keep the legitimate account bookmark.
    // An account/login/family authority transition cannot keep it.
    fn same_authority(self, next: Self) -> bool {
        self.owner == next.owner && self.epoch == next.epoch
            && self.viewport == next.viewport && self.family == next.family
    }
}

#[derive(Clone, Copy)]
struct MatrixAuthority { scope: Option<Scope>, generation: u64 }

/// Invalidate presentation authority without reusing its generation. Leaving
/// the page is different: a same-authority bookmark may restore after B.
/// A disconnected page must not retain its previous row witness when the
/// same login and viewport return.
fn suspend_matrix_authority(ctx: &egui::Context) {
    let viewport = ctx.viewport_id();
    let key = egui::Id::new(("w50-account-notification-authority", viewport));
    let receipt = account_matrix_receipt_key(viewport);
    let bookmark = account_matrix_bookmark_key(viewport);
    let restore = account_matrix_restore_key(viewport);
    ctx.data_mut(|d| {
        if let Some(prior) = d.get_temp::<MatrixAuthority>(key) {
            d.insert_temp(key, MatrixAuthority { scope: None, ..prior });
        }
        d.remove::<AccountMatrixReceipt>(receipt);
        d.remove::<AccountNoticeBookmark>(bookmark);
        d.remove::<AccountNoticeRestore>(restore);
    });
    retire(ctx);
}

fn sync_matrix_authority(ctx: &egui::Context, scope: Scope) -> Option<u64> {
    let viewport = ctx.viewport_id();
    let key = egui::Id::new(("w50-account-notification-authority", viewport));
    let receipt = account_matrix_receipt_key(viewport);
    let bookmark = account_matrix_bookmark_key(viewport);
    let restore = account_matrix_restore_key(viewport);
    let (generation, changed) = ctx.data_mut(|d| {
        let prior = d.get_temp::<MatrixAuthority>(key);
        if let Some(old) = prior.filter(|old| old.scope == Some(scope)) {
            return ((old.generation != 0).then_some(old.generation), old.generation == 0);
        }
        let changed = prior.and_then(|old| old.scope).is_none_or(|old| !old.same_authority(scope));
        let generation = match prior {
            None => Some(1),
            Some(old) if old.generation != 0 => old.generation.checked_add(1),
            Some(_) => None,
        };
        d.remove::<AccountMatrixReceipt>(receipt);
        d.remove::<AccountNoticeRestore>(restore);
        if changed || generation.is_none() {
            d.remove::<AccountNoticeBookmark>(bookmark);
        }
        // Zero is a permanent exhausted sentinel, not a presentation
        // generation. Even returning to the previous authority cannot revive it.
        d.insert_temp(key, MatrixAuthority { scope: Some(scope), generation: generation.unwrap_or(0) });
        (generation, changed || generation.is_none())
    });
    // Dropping the old watch and the old pending receiver prevents an
    // unsent actor preflight from using the retired view. A write that has
    // already reached Steam cannot be claimed revoked; do not replay it or
    // attach its late receipt to the replacement view.
    if changed { retire(ctx); }
    generation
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

fn showing_notification_page(bp: &BigPicture) -> bool {
    bp.active && bp.page() == Page::Settings && bp.settings.section == NOTIFICATIONS
}

fn current_lease(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Lease> {
    let s = &f.app.state;
    // Match the existing live notification owner gate. State alone can
    // still describe the old logged-in account while a switch/cancel is
    // pending. Retire the watch and its receipt before consuming either.
    if !showing_notification_page(bp) || !bp.is_steam_skin() || bp.in_game()
        || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        || !s.online() || s.account == "demo"
    {
        return None;
    }
    let owner = f.app.notification_app_owner()?;
    Some(Lease {
        scope: Scope {
            owner,
            epoch: s.launch_epoch,
            visit: bp.page_focus_epoch,
            viewport: ctx.viewport_id(),
            family: verified_family_binding(s),
        },
        frame: ctx.cumulative_frame_nr(),
        pass: ctx.cumulative_pass_nr(),
    })
}

fn current_snapshot(snapshot: &Snapshot, lease: Lease) -> bool {
    snapshot.is_current(lease.scope.owner, lease.scope.epoch)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeliveryEdit {
    kind: i32,
    channel: Delivery,
    enabled: bool,
}

impl DeliveryEdit {
    fn applies_to(self, mask: u32) -> bool {
        self.channel.enabled(mask) != self.enabled && !self.channel.linked_feed(mask)
    }

    fn retry_mask(self, rows: &[NotificationPreference], role: FamilyRole) -> Option<u32> {
        let (_, mask) = supported(rows, role).find(|(category, _)| category.kind == self.kind)?;
        self.applies_to(mask).then_some(mask)
    }

    fn retry_key(self) -> String {
        // Changing notification type, target or intent exchanges the ordinary
        // action row's identity. Do not lend its predecessor's focus/contact.
        format!("notif-account-write-retry-{}-{}-{}", self.kind, self.channel as u32, self.enabled)
    }

    fn pending_value(self, kind: i32, channel: Delivery) -> Option<bool> {
        (self.kind == kind && self.channel == channel).then_some(self.enabled)
    }
}

struct Pending {
    result: oneshot::Receiver<NotificationPreferenceResult>,
    before: Snapshot,
    edit: DeliveryEdit,
}

enum ViewNotice {
    #[cfg(test)]
    Feedback(&'static str),
    WriteFailed(&'static str, DeliveryEdit),
    Verified(Snapshot),
}

// A coherent later observation can retire an old retry intent, not confirm
// its SET. Once the target was satisfied, removed or made non-editable,
// a subsequent update must not resurrect that historical Retry.
fn retire_superseded_failure(notice: &mut Option<ViewNotice>,
    current: Option<&[NotificationPreference]>, role: FamilyRole)
{
    if let Some(ViewNotice::WriteFailed(_, edit)) = notice.as_ref()
        && let Some(rows) = current
        && edit.retry_mask(rows, role).is_none()
    {
        *notice = None;
    }
}

fn same_delivery_readback(
    receipt: Option<&[NotificationPreference]>,
    visible: Option<&[NotificationPreference]>,
) -> bool {
    // A successful SET readback can be superseded before paint. A stale,
    // missing or different projection is not this visible confirmation.
    receipt.is_some_and(|rows| visible == Some(rows))
}

fn confirms_visible_delivery(
    receipt: &Snapshot, visible: &PrefState, lease: Lease,
) -> bool {
    let rows = match visible {
        PrefState::Ready(now) if current_snapshot(now, lease) => Some(now.preferences()),
        _ => None,
    };
    same_delivery_readback(
        current_snapshot(receipt, lease).then(|| receipt.preferences()), rows,
    )
}

impl ViewNotice {
    fn text(&self, state: &PrefState, lease: Lease) -> Option<&'static str> {
        match self {
            #[cfg(test)]
            Self::Feedback(text) => Some(*text),
            Self::WriteFailed(text, _) => Some(*text),
            Self::Verified(receipt) => confirms_visible_delivery(receipt, state, lease)
                .then(|| t!("Account notification preference saved and verified.")),
        }
    }
}

struct View {
    lease: Lease,
    mount: Arc<()>,
    receiver: Option<watch::Receiver<PrefState>>,
    pending: Option<Pending>,
    notice: Option<ViewNotice>,
}

impl View {
    fn for_lease(slot: &mut Option<Self>, lease: Lease,
        open: impl FnOnce() -> Option<watch::Receiver<PrefState>>) -> &mut Self
    {
        if slot.as_ref().is_some_and(|view| !view.lease.continues(lease)) {
            // Close the old watch and discard its receipt before opening a
            // replacement. A queued actor read is for this new visit alone.
            drop(slot.take());
        }
        let view = slot.get_or_insert_with(|| Self {
            lease, mount: Arc::new(()), receiver: open(), pending: None, notice: None,
        });
        view.lease = lease;
        view
    }

    fn matches_rendered(&self, lease: Lease, mount: &Arc<()>) -> bool {
        self.lease == lease && Arc::ptr_eq(&self.mount, mount)
    }

    // Explicit retry of this exact presented, unavailable view. Like a new
    // visit, retire its old watch and notice before opening the actor watch.
    fn retry_unavailable(slot: &mut Option<Self>, lease: Lease, mount: &Arc<()>,
        open: impl FnOnce() -> Option<watch::Receiver<PrefState>>) -> bool
    {
        if !slot.as_ref().is_some_and(|view| view.matches_rendered(lease, mount)
            && view.pending.is_none() && matches!(view.read(), PrefState::Unavailable(_)))
        {
            return false;
        }
        drop(slot.take());
        Self::for_lease(slot, lease, open);
        true
    }

    fn read(&self) -> PrefState {
        self.receiver.as_ref().filter(|rx| rx.has_changed().is_ok())
            .map(|rx| rx.borrow().clone()).unwrap_or(PrefState::Unavailable(PrefError::ReadUnavailable))
    }

    fn snapshot_for_activation(
        &self, lease: Lease, mount: &Arc<()>, painted: &Snapshot, kind: i32, mask: u32,
    ) -> Option<Snapshot> {
        if !self.matches_rendered(lease, mount) || self.pending.is_some()
            || painted.owner() != lease.scope.owner || painted.login_epoch() != lease.scope.epoch
        {
            return None;
        }
        let PrefState::Ready(now) = self.read() else { return None; };
        // A push refresh can replace the actor witness without changing a
        // single visible bit. Admit the explicit gesture only in the same
        // mounted watch against the unchanged complete table, using the NEW
        // witness. The actor still checks that witness and preflights the SET.
        (current_snapshot(&now, lease)
            && now.preferences() == painted.preferences()
            && now.preferences().iter().any(|row|
                row.notification_type == kind && row.notification_targets == mask))
            .then_some(now)
    }

    fn retryable_write(&self, snapshot: &Snapshot, lease: Lease) -> Option<(DeliveryEdit, u32)> {
        let Some(ViewNotice::WriteFailed(_, edit)) = self.notice.as_ref() else { return None; };
        let edit = *edit;
        if self.pending.is_some() || !current_snapshot(snapshot, lease) { return None; }
        edit.retry_mask(snapshot.preferences(), role_for(lease.scope.family))
            .map(|mask| (edit, mask))
    }

    fn begin_write(
        &mut self, snapshot: Snapshot, edit: DeliveryEdit,
        send: impl FnOnce(&Snapshot, DeliveryEdit) -> Option<oneshot::Receiver<NotificationPreferenceResult>>,
    ) -> Option<&'static str> {
        self.notice = None;
        match send(&snapshot, edit) {
            Some(result) => {
                self.pending = Some(Pending { result, before: snapshot, edit });
                None
            }
            None => {
                let message = t!("The notification preference changed or is no longer available. Try again.");
                self.notice = Some(ViewNotice::WriteFailed(message, edit));
                Some(message)
            }
        }
    }

    fn record_receipt(&mut self) -> bool {
        let Some(pending) = self.pending.as_mut() else { return false; };
        let outcome = match pending.result.try_recv() {
            Ok(outcome) => outcome,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => Err(PrefError::WriteUnconfirmed),
        };
        let edit = pending.edit;
        self.pending = None;
        let notice = match outcome {
            // The actor did verify this write. If newer watch data has
            // superseded it, neither announce success nor invent a failure.
            Ok(snapshot) => ViewNotice::Verified(snapshot),
            Err(PrefError::WriteUnconfirmed | PrefError::ReadUnavailable) => {
                ViewNotice::WriteFailed(t!("Steam has not confirmed this notification change."), edit)
            }
            Err(PrefError::ReadbackMismatch) => {
                ViewNotice::WriteFailed(t!("Steam returned a different notification preference."), edit)
            }
            Err(PrefError::StaleSnapshot | PrefError::Busy | PrefError::NotCurrent) => {
                ViewNotice::WriteFailed(t!("The notification preference changed or is no longer available. Try again."), edit)
            }
        };
        self.notice = Some(notice);
        true
    }
}

type Handle = Arc<Mutex<Option<View>>>;

fn id(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("w47-account-notification-view", ctx.viewport_id()))
}

fn retire(ctx: &egui::Context) {
    let handle = current_handle(ctx);
    let key = id(ctx);
    ctx.data_mut(|data| data.remove::<Handle>(key));
    // Explicitly close the old receivers even when a caller still holds an
    // Arc clone. Never hold an egui data lock while dropping a view.
    if let Some(handle) = handle {
        if let Ok(mut guard) = handle.lock() { drop(guard.take()); }
    }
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
    !ctx.will_discard() && ctx.current_pass_index() == 0
        && crate::bigpicture::handoff::focused(ctx)
        && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
        && !settings_dropdown_closed_this_frame(bp, ctx) && !bp.settings.steam_theme_nav.is_open()
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        && current_lease(bp, f, ctx) == Some(expected)
}

fn retry_row(lease: Lease, mount: Arc<()>) -> Row {
    action_row("notif-account-retry", icons::BELL, t!("Try again"), act(move |bp, f, ctx| {
        if !activation_is_current(lease, bp, f, ctx) { return; }
        let Some(handle) = current_handle(ctx) else { return; };
        let Ok(mut guard) = handle.lock() else { return; };
        if View::retry_unavailable(&mut guard, lease, &mount, ||
            f.app.client.try_watch_notification_preferences(lease.scope.owner, lease.scope.epoch))
        {
            drop(guard);
            ctx.request_repaint();
        }
    }))
}

fn delivery_write(
    view: &mut View, snapshot: Snapshot, edit: DeliveryEdit, f: &mut Frame,
) {
    if let Some(message) = view.begin_write(snapshot, edit, |snapshot, edit|
        f.app.client.try_set_notification_preference(
            snapshot, edit.kind, edit.channel as u32, edit.enabled,
        ))
    {
        f.actions.push(Action::Toast(message.into()));
    }
}

fn retry_write_row(
    lease: Lease, mount: Arc<()>, painted: Snapshot, edit: DeliveryEdit, mask: u32,
) -> Row {
    let Some(category) = CATEGORIES.iter().find(|category| category.kind == edit.kind) else {
        return info(t!("Account notification preferences"), "");
    };
    let label = format!("{}: {} · {}", t!("Try again"), (category.label)(), channel_name(edit.channel));
    action_row(&edit.retry_key(), icons::BELL, &label, act(move |bp, f, ctx| {
        if !activation_is_current(lease, bp, f, ctx) { return; }
        let Some(handle) = current_handle(ctx) else { return; };
        let Ok(mut guard) = handle.lock() else { return; };
        let Some(view) = guard.as_mut() else { return; };
        let Some(snapshot) = view.snapshot_for_activation(lease, &mount, &painted, edit.kind, mask)
        else { return; };
        // Require the same failed target and fresh readback. An unconfirmed
        // write may already have worked; do not retry or reverse it blindly.
        if view.retryable_write(&snapshot, lease) != Some((edit, mask)) { return; }
        delivery_write(view, snapshot, edit, f);
        drop(guard);
        ctx.request_repaint();
    }))
}

fn mask_row(
    rows: &mut Vec<Row>,
    lease: Lease,
    category: Category,
    channel: Delivery,
    mask: u32,
    snapshot: Option<(&Snapshot, &Arc<()>)>,
    pending_edit: Option<DeliveryEdit>,
) {
    let confirmed = channel.enabled(mask);
    // A disabled pending face represents the explicit intent, never a SET
    // receipt or a replacement watch snapshot. Other bits stay observed.
    let on = pending_edit.and_then(|edit| edit.pending_value(category.kind, channel))
        .unwrap_or(confirmed);
    let linked = channel.linked_feed(mask);
    let note = match (snapshot.is_some(), linked) {
        (false, _) => t!("Waiting for Steam to confirm this change."),
        (_, true) => t!("The Steam feed is required while pop-ups or mobile app notifications are on."),
        _ => "",
    };
    let action = match snapshot.filter(|_| !linked).map(|(snapshot, mount)|
        (snapshot.clone(), mount.clone()))
    {
        Some((painted, mount)) => act(move |bp, f, ctx| {
            if !activation_is_current(lease, bp, f, ctx)
                || !category.applies(role_for(lease.scope.family)) {
                return;
            }
            let Some(handle) = current_handle(ctx) else { return; };
            let Ok(mut guard) = handle.lock() else { return; };
            let Some(view) = guard.as_mut() else { return; };
            let Some(snapshot) = view.snapshot_for_activation(lease, &mount, &painted, category.kind, mask)
            else { return; };
            let edit = DeliveryEdit { kind: category.kind, channel, enabled: !confirmed };
            delivery_write(view, snapshot, edit, f);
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

pub(super) fn append(rows: &mut Vec<Row>, bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) {
    let title = t!("Account notification preferences");
    // The account email visit owns its own watch and rows. Ordinary delivery
    // loading, errors, family membership and its pending write cannot hide it.
    if bp.is_steam_skin() { notification_email::append(rows,bp,f,ctx); }
    if !bp.is_steam_skin() {
        suspend_matrix_authority(ctx);
        rows.push(info(title, t!("Email, mobile and push notification preferences cannot be edited here.")));
        return;
    }
    let Some(lease) = current_lease(bp, f, ctx) else {
        if showing_notification_page(bp) { suspend_matrix_authority(ctx); } else { retire(ctx); }
        rows.push(info(title, t!("Sign in online to view account notification preferences.")));
        return;
    };
    if sync_matrix_authority(ctx, lease.scope).is_none() {
        retire(ctx);
        rows.push(info(title, t!("Notifications unavailable")));
        return;
    }
    register_retirement(ctx);
    let handle = ensure_handle(ctx);
    let Ok(mut guard) = handle.lock() else {
        rows.push(info(title, t!("Notifications unavailable")));
        return;
    };
    let view = View::for_lease(&mut guard, lease, ||
        f.app.client.try_watch_notification_preferences(lease.scope.owner, lease.scope.epoch));
    let received = view.record_receipt();
    // Sample the watch once after polling the result. Both the toast and
    // rows must use this projection, not two revisions straddling a push.
    let state = view.read();
    if received && let Some(receipt) = view.notice.as_ref().and_then(|notice| notice.text(&state, lease)) {
        // Report the actual terminal outcome once. A later observation of
        // the desired value is not proof that this failed write succeeded.
        f.actions.push(Action::Toast(receipt.into()));
    }
    let current_rows = match &state {
        PrefState::Ready(snap) if current_snapshot(snap, lease) => Some(snap.preferences()),
        _ => None,
    };
    retire_superseded_failure(&mut view.notice, current_rows, role_for(lease.scope.family));
    let notice = view.notice.as_ref().and_then(|notice| notice.text(&state, lease));
    let pending = view.pending.as_ref();
    let (current, snapshot) = match (&state, pending) {
        (PrefState::Ready(snap), None) if current_snapshot(snap, lease) => {
            rows.push(info(title, notice.unwrap_or("")));
            if let Some((edit, mask)) = view.retryable_write(snap, lease) {
                rows.push(retry_write_row(lease, view.mount.clone(), snap.clone(), edit, mask));
            }
            (snap.preferences(), Some(snap))
        }
        (_, Some(pending)) => {
            rows.push(info(title, t!("Waiting for Steam to confirm this change.")));
            let current = match &state {
                PrefState::Ready(snap) if current_snapshot(snap, lease) => snap,
                _ => &pending.before,
            };
            (current.preferences(), None)
        }
        (PrefState::Unavailable(_), None) => {
            rows.push(info(title, t!("Could not read account notification preferences from Steam.")));
            rows.push(retry_row(lease, view.mount.clone()));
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
    for (category, mask) in supported(current, role_for(lease.scope.family)) {
        if group != Some(category.group) {
            rows.push(info(category.group.label(), ""));
            group = Some(category.group);
        }
        for channel in CHANNELS {
            mask_row(rows, lease, category, channel, mask,
                snapshot.map(|snap| (snap, &view.mount)),
                pending.map(|pending| pending.edit));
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
    use crate::test_textures::FrameTextures;

    #[test]
    fn m48b_delivery_pending_is_one_face_not_a_full_mask_write() {
        let edit = DeliveryEdit { kind: 6, channel: Delivery::Mobile, enabled: true };
        assert!(edit.applies_to(0x8000_0008));
        assert!(!edit.applies_to(0x8000_000a), "already effective is not a retry");
        assert_eq!(edit.pending_value(6, Delivery::Mobile), Some(true));
        assert_eq!(edit.pending_value(6, Delivery::Feed), None);
        assert_eq!(edit.pending_value(6, Delivery::Popup), None);
        assert_eq!(edit.pending_value(5, Delivery::Mobile), None);
        let linked_feed = DeliveryEdit { kind: 6, channel: Delivery::Feed, enabled: false };
        assert!(!linked_feed.applies_to(0x8000_0009));
        assert!(linked_feed.applies_to(0x8000_0001));
    }

    #[test]
    fn w52_m25n_delivery_confirmation_requires_matching_current_readback() {
        let row = |notification_type, notification_targets| NotificationPreference {
            notification_type, notification_targets,
        };
        let before = [row(2, 4), row(6, 1)];
        let confirmed = [row(2, 5), row(6, 1)];
        let replaced = [row(2, 5), row(6, 8)];

        // Same account but a different watch revision must not present the
        // old acknowledgement beside newly projected values.
        assert!(same_delivery_readback(Some(&confirmed), Some(&confirmed)));
        assert!(!same_delivery_readback(Some(&confirmed), Some(&before)));
        assert!(!same_delivery_readback(Some(&confirmed), Some(&replaced)));
        // Login/visit retired receipt, or no coherent current projection.
        assert!(!same_delivery_readback(None, Some(&confirmed)));
        assert!(!same_delivery_readback(Some(&confirmed), None));
        assert!(!same_delivery_readback(None, None));
    }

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
    fn w50_family_binding_requires_exact_current_member_role_and_membership() {
        let owner = 7;
        let mut status = model::FamilyStatus {
            role: FamilyRole::Adult,
            family: Some(model::Family { id: 71, members: vec![model::FamilyMember {
                steam_id: owner, role: FamilyRole::Adult, joined: 17, ..Default::default()
            }], ..Default::default() }),
            ..Default::default()
        };
        let adult = family_binding(owner, Some(&status)).unwrap();
        assert_eq!(adult, FamilyBinding { id: 71, role: FamilyRole::Adult, joined: 17 });
        assert_eq!(family_binding(8, Some(&status)), None);
        status.role = FamilyRole::Child;
        assert_eq!(family_binding(owner, Some(&status)), None);
        status.family.as_mut().unwrap().members[0].role = FamilyRole::Child;
        let child = family_binding(owner, Some(&status)).unwrap();
        assert_ne!(adult, child);
        status.family.as_mut().unwrap().members[0].joined += 1;
        assert_ne!(family_binding(owner, Some(&status)), Some(child));
        status.family.as_mut().unwrap().id += 1;
        assert_ne!(family_binding(owner, Some(&status)).unwrap().id, child.id);
        let duplicate = status.family.as_ref().unwrap().members[0].clone();
        status.family.as_mut().unwrap().members.push(duplicate);
        assert_eq!(family_binding(owner, Some(&status)), None);
        assert_eq!(family_binding(owner, None), None);
    }

    #[test]
    fn w50_family_transition_retires_cloned_matrix_receipt_bookmark_and_watch() {
        let ctx = egui::Context::default();
        let viewport = ctx.viewport_id();
        let family = FamilyBinding { id: 71, role: FamilyRole::Adult, joined: 17 };
        let scope = Scope { owner: 7, epoch: 4, visit: 19, viewport, family: Some(family) };
        let generation = sync_matrix_authority(&ctx, scope).unwrap();
        assert_eq!(sync_matrix_authority(&ctx, scope), Some(generation));
        let tuple = (scope.owner, scope.epoch, generation, viewport);
        let cell = account_matrix_cell(10, 0).unwrap(); // real family-popup cell
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(44.0, 55.0));
        let witness = (cell, rect, true, true);
        let prior = AccountMatrixReceipt { scope: tuple, frame: 8, rows: vec![cell], visible: vec![witness] };
        assert!(prior.presented(tuple, 9, witness));
        let (tx, rx) = watch::channel(PrefState::Loading);
        let old_handle = Arc::new(Mutex::new(Some(View {
            lease: Lease { scope, frame: 8, pass: 8 }, mount: Arc::new(()), receiver: Some(rx), pending: None, notice: None,
        })));
        let watch_key = id(&ctx);
        let receipt_key = account_matrix_receipt_key(viewport);
        let bookmark_key = account_matrix_bookmark_key(viewport);
        let restore_key = account_matrix_restore_key(viewport);
        ctx.data_mut(|d| {
            d.insert_temp(watch_key, old_handle.clone());
            d.insert_temp(receipt_key, prior.clone());
            d.insert_temp(bookmark_key, AccountNoticeBookmark { owner: scope.owner, login: scope.epoch, viewport, cell });
            d.insert_temp(restore_key, AccountNoticeRestore { scope: tuple, cell, waiting_at: cell });
        });
        let child = Scope { family: Some(FamilyBinding { role: FamilyRole::Child, ..family }), ..scope };
        let child_generation = sync_matrix_authority(&ctx, child).unwrap();
        let child_tuple = (child.owner, child.epoch, child_generation, viewport);
        assert_ne!(generation, child_generation);
        // The parent page may already have cloned this geometry before
        // matrix_scope sees the new role. The old witness must still fail.
        assert!(!prior.presented(child_tuple, 9, witness));
        assert!(!prior.precedes(child_tuple, 9));
        assert!(ctx.data(|d| d.get_temp::<AccountMatrixReceipt>(receipt_key)).is_none());
        assert!(ctx.data(|d| d.get_temp::<AccountNoticeBookmark>(bookmark_key)).is_none());
        assert!(ctx.data(|d| d.get_temp::<AccountNoticeRestore>(restore_key)).is_none());
        assert!(tx.is_closed());
        assert!(old_handle.lock().unwrap().is_none(), "even a retained handle cannot keep the old watch");
        let back = sync_matrix_authority(&ctx, scope).unwrap();
        assert_ne!(back, generation, "adult → child → adult must never reuse the old receipt");
        ctx.data_mut(|d| d.insert_temp(bookmark_key, AccountNoticeBookmark {
            owner: scope.owner, login: scope.epoch, viewport, cell,
        }));
        let revisit = sync_matrix_authority(&ctx, Scope { visit: 20, ..scope }).unwrap();
        assert_ne!(revisit, back);
        assert!(ctx.data(|d| d.get_temp::<AccountNoticeBookmark>(bookmark_key)).is_some(),
            "ordinary same-authority revisit preserves the legitimate cell bookmark");
        let key = egui::Id::new(("w50-account-notification-authority", viewport));
        ctx.data_mut(|d| d.insert_temp(key, MatrixAuthority { scope: Some(scope), generation: u64::MAX }));
        assert_eq!(sync_matrix_authority(&ctx, child), None);
        assert_eq!(sync_matrix_authority(&ctx, scope), None);
    }

    #[test]
    fn w51_disconnect_revokes_matrix_receipt_even_if_the_same_login_returns() {
        let ctx = egui::Context::default();
        let viewport = ctx.viewport_id();
        let scope = Scope { owner: 7, epoch: 4, visit: 19, viewport, family: None };
        let generation = sync_matrix_authority(&ctx, scope).unwrap();
        let tuple = (scope.owner, scope.epoch, generation, viewport);
        let cell = account_matrix_cell(0, 0).unwrap();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(44.0, 55.0));
        let witness = (cell, rect, true, true);
        let prior = AccountMatrixReceipt { scope: tuple, frame: 8, rows: vec![cell], visible: vec![witness] };
        assert!(prior.presented(tuple, 9, witness));
        let (tx, rx) = watch::channel(PrefState::Loading);
        let handle = Arc::new(Mutex::new(Some(View {
            lease: Lease { scope, frame: 8, pass: 8 }, mount: Arc::new(()), receiver: Some(rx), pending: None, notice: None,
        })));
        let handle_key = id(&ctx);
        let receipt_key = account_matrix_receipt_key(viewport);
        let bookmark_key = account_matrix_bookmark_key(viewport);
        let restore_key = account_matrix_restore_key(viewport);
        ctx.data_mut(|d| {
            d.insert_temp(handle_key, handle.clone());
            d.insert_temp(receipt_key, prior.clone());
            d.insert_temp(bookmark_key, AccountNoticeBookmark { owner: scope.owner, login: scope.epoch, viewport, cell });
            d.insert_temp(restore_key, AccountNoticeRestore { scope: tuple, cell, waiting_at: cell });
        });
        suspend_matrix_authority(&ctx);
        suspend_matrix_authority(&ctx);
        assert!(tx.is_closed());
        assert!(handle.lock().unwrap().is_none());
        assert!(ctx.data(|d| d.get_temp::<AccountMatrixReceipt>(receipt_key)).is_none());
        assert!(ctx.data(|d| d.get_temp::<AccountNoticeBookmark>(bookmark_key)).is_none());
        assert!(ctx.data(|d| d.get_temp::<AccountNoticeRestore>(restore_key)).is_none());
        let resumed = sync_matrix_authority(&ctx, scope).unwrap();
        let resumed_tuple = (scope.owner, scope.epoch, resumed, viewport);
        assert_ne!(generation, resumed);
        assert!(!prior.presented(resumed_tuple, 9, witness));
        assert!(!prior.precedes(resumed_tuple, 9));
        assert_eq!(sync_matrix_authority(&ctx, scope), Some(resumed));

        // Exhausted authority must stay closed on disconnect/reconnect.
        let key = egui::Id::new(("w50-account-notification-authority", viewport));
        ctx.data_mut(|d| d.insert_temp(key, MatrixAuthority { scope: Some(scope), generation: u64::MAX }));
        suspend_matrix_authority(&ctx);
        assert_eq!(sync_matrix_authority(&ctx, scope), None);
        suspend_matrix_authority(&ctx);
        assert_eq!(sync_matrix_authority(&ctx, scope), None);
    }

    #[test]
    fn w50_delivery_matrix_roundtrips_only_verified_type_and_target_bits() {
        let bits = [0x08_u32, 0x02, 0x01];
        for (row, category) in CATEGORIES.iter().enumerate() {
            for (col, bit) in bits.into_iter().enumerate() {
                let key = matrix_key(row, col).unwrap();
                assert_eq!(key, format!("notif-account-{}-{bit}", category.kind));
                assert_eq!(matrix_position(&key), Some((row, col)));
                assert_eq!(CHANNELS[col] as u32, bit);
                for (other, channel) in CHANNELS.into_iter().enumerate() {
                    assert_eq!(channel.enabled(0x8000_0000 | bit), col == other);
                }
            }
        }
        assert!(matrix_position("notif-account-6-4").is_none()); // no invented email bit
        assert!(matrix_position("notif-account-29-1").is_none()); // unverified category
        assert!(matrix_position("notif-account-06-8").is_none()); // noncanonical key
        assert!(matrix_key(CATEGORIES.len(), 0).is_none());
        assert!(matrix_key(0, 3).is_none());
        assert!(Delivery::Feed.linked_feed(0x08));
        assert!(!Delivery::Feed.linked_feed(0x01));
    }

    #[test]
    fn w53_delivery_new_visit_closes_old_watch_before_open_and_never_replays_notice() {
        // The same mount/read/receipt path used by append(), with isolated
        // channels rather than a real account. The actor tests own GET/SET.
        let mut slot = None;
        let scope = Scope { owner: 7, epoch: 4, visit: 19, viewport: egui::ViewportId::ROOT, family: None };
        let first = Lease { scope, frame: 8, pass: 8 };
        let (old, rx) = watch::channel(PrefState::Loading);
        let previous = View::for_lease(&mut slot, first, || Some(rx));
        previous.notice = Some(ViewNotice::Feedback("previous visit"));
        let prior_stamp = previous.mount.clone();
        let still_here = View::for_lease(&mut slot, first, || panic!("same visit reopened"));
        assert!(still_here.notice.is_some());
        assert!(still_here.matches_rendered(first, &prior_stamp));
        let next = Lease { scope: Scope { visit: 20, ..scope }, frame: 9, pass: 9 };
        let (fresh, rx) = watch::channel(PrefState::Loading);
        let mounted = View::for_lease(&mut slot, next, || {
            assert!(old.is_closed());
            Some(rx)
        });
        assert!(!mounted.matches_rendered(next, &prior_stamp));
        old.send_replace(PrefState::Unavailable(PrefError::WriteUnconfirmed));
        assert!(mounted.notice.is_none() && mounted.pending.is_none() && !mounted.record_receipt());
        assert!(matches!(mounted.read(), PrefState::Loading) && !fresh.is_closed());
    }

    #[test]
    fn m34l_delivery_retry_uses_real_view_mount_and_rejects_old_leases() {
        let mut slot = None;
        let scope = Scope { owner: 7, epoch: 4, visit: 19, viewport: egui::ViewportId::ROOT, family: None };
        let lease = Lease { scope, frame: 8, pass: 8 };
        assert!(!View::retry_unavailable(&mut slot, lease, &Arc::new(()), || panic!("missing view reopened")));
        let (old, rx) = watch::channel(PrefState::Loading);
        let view = View::for_lease(&mut slot, lease, || Some(rx));
        view.notice = Some(ViewNotice::Feedback("previous failure"));
        let mount = view.mount.clone();
        assert!(!View::retry_unavailable(&mut slot, lease, &mount, || panic!("loading view reopened")));
        assert!(!old.is_closed());
        old.send_replace(PrefState::Unavailable(PrefError::ReadUnavailable));
        for stale in [Lease { frame: 7, ..lease }, Lease { pass: 7, ..lease },
            Lease { scope: Scope { owner: 8, ..scope }, ..lease },
            Lease { scope: Scope { epoch: 5, ..scope }, ..lease },
            Lease { scope: Scope { visit: 20, ..scope }, ..lease }] {
            assert!(!View::retry_unavailable(&mut slot, stale, &mount, || panic!("stale lease reopened")));
            assert!(!old.is_closed());
            assert!(slot.as_ref().unwrap().notice.is_some());
        }
        let (fresh, rx) = watch::channel(PrefState::Loading);
        assert!(View::retry_unavailable(&mut slot, lease, &mount, || {
            assert!(old.is_closed(), "retire before requesting the new watch");
            Some(rx)
        }));
        old.send_replace(PrefState::Unavailable(PrefError::WriteUnconfirmed));
        let mounted = View::for_lease(&mut slot, lease, || panic!("same visit opened twice"));
        assert_eq!(mounted.lease, lease);
        assert!(matches!(mounted.read(), PrefState::Loading));
        assert!(mounted.notice.is_none() && mounted.pending.is_none() && !mounted.record_receipt());
        assert!(!fresh.is_closed());
        let mounted_stamp = mounted.mount.clone();
        assert!(!View::retry_unavailable(&mut slot, lease, &mounted_stamp, || panic!("duplicate retry during loading")));
        // A closed receiver is an actual read failure, not a cached Loading.
        drop(fresh);
        assert!(!View::retry_unavailable(&mut slot, lease, &mount, || panic!("retired Retry reactivated")));
        assert!(View::retry_unavailable(&mut slot, lease, &mounted_stamp, || None));
        let mounted = slot.as_ref().unwrap();
        assert!(matches!(mounted.read(), PrefState::Unavailable(PrefError::ReadUnavailable)));
        assert!(mounted.notice.is_none() && mounted.pending.is_none());
    }

    #[test]
    fn w47_account_preferences_leaving_the_page_drops_the_watch() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let (sender, receiver) = watch::channel(PrefState::Loading);
        let mut receiver = Some(receiver);
        let mut frame_output = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let Some(receiver) = receiver.take() else { return; };
            let lease = Lease {
                scope: Scope { owner: 7, epoch: 4, visit: 19, viewport: ctx.viewport_id(), family: None },
                frame: ctx.cumulative_frame_nr(),
                pass: ctx.cumulative_pass_nr(),
            };
            register_retirement(ctx);
            // Use production creation/read helpers, then seed only the
            // isolated in-memory watch. End-pass retirement is the real hook.
            let view = ensure_handle(ctx);
            *view.lock().unwrap() = Some(View {
                lease, mount: Arc::new(()), receiver: Some(receiver), pending: None, notice: None,
            });
            assert!(Arc::ptr_eq(&view, &current_handle(ctx).unwrap()));
        });
        textures.finish(&mut frame_output);
        assert!(!sender.is_closed());
        let mut frame_output = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut frame_output);
        assert!(sender.is_closed());
        assert!(current_handle(&ctx).is_none());
    }

    #[test]
    fn w50_notification_context_handle_create_read_retire_in_real_egui_pass() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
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
        textures.finish(&mut frame_output);
    }

    #[test]
    fn w47_account_preferences_lease_rejects_other_frame_owner_login_view_and_viewport() {
        let scope = Scope { owner: 7, epoch: 4, visit: 19, viewport: egui::ViewportId::ROOT, family: None };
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
            Scope { family: Some(FamilyBinding { id: 5, role: FamilyRole::Adult, joined: 9 }), ..scope },
        ] {
            assert!(!seen.continues(Lease { scope: changed, ..seen }));
        }
    }
}

#[cfg(test)]
mod m55z_delivery_ack_tests {
    use super::*;

    fn row(notification_type: i32, notification_targets: u32) -> NotificationPreference {
        NotificationPreference { notification_type, notification_targets }
    }

    #[test]
    fn satisfied_removed_or_linked_failure_cannot_reappear_after_later_type_changes() {
        let first = DeliveryEdit { kind: 6, channel: Delivery::Mobile, enabled: true };
        let second = DeliveryEdit { kind: 5, channel: Delivery::Popup, enabled: false };
        let before = [row(6, 1), row(5, 9)];
        let other_changed = [row(6, 1), row(5, 1)];
        let fulfilled = [row(6, 3), row(5, 1)];
        let unknown = FamilyRole::Unknown;
        let mut notice = Some(ViewNotice::WriteFailed("not confirmed", first));
        assert_eq!(first.retry_mask(&before, unknown), Some(1));
        // No coherent readback, or changing a different type, is not consent
        // to retry the old write automatically and does not fabricate success.
        retire_superseded_failure(&mut notice, None, unknown);
        retire_superseded_failure(&mut notice, Some(&other_changed), unknown);
        assert!(matches!(notice, Some(ViewNotice::WriteFailed(_, edit)) if edit == first));
        retire_superseded_failure(&mut notice, Some(&fulfilled), unknown);
        assert!(notice.is_none(), "observed fulfilled intent retires historical Retry, never saved");
        retire_superseded_failure(&mut notice, Some(&before), unknown);
        assert!(notice.is_none(), "new external change cannot revive old failure intent");
        // A second explicit request owns its own failed type.
        notice = Some(ViewNotice::WriteFailed("second failure", second));
        retire_superseded_failure(&mut notice, Some(&before), unknown);
        assert!(matches!(notice, Some(ViewNotice::WriteFailed(_, edit)) if edit == second));
        retire_superseded_failure(&mut notice, Some(&[row(6, 1)]), unknown);
        assert!(notice.is_none(), "removed type retires the retry even if it returns");
        retire_superseded_failure(&mut notice, Some(&before), unknown);
        assert!(notice.is_none());

        let feed = DeliveryEdit { kind: 6, channel: Delivery::Feed, enabled: false };
        notice = Some(ViewNotice::WriteFailed("feed failure", feed));
        retire_superseded_failure(&mut notice, Some(&before), unknown);
        assert!(notice.is_some());
        retire_superseded_failure(&mut notice, Some(&[row(6, 9)]), unknown);
        assert!(notice.is_none(), "new prerequisite cannot keep obsolete retry");
        retire_superseded_failure(&mut notice, Some(&before), unknown);
        assert!(notice.is_none());
        let family = DeliveryEdit { kind: 16, channel: Delivery::Mobile, enabled: true };
        notice = Some(ViewNotice::WriteFailed("family failure", family));
        retire_superseded_failure(&mut notice, Some(&[row(16, 1)]), FamilyRole::Child);
        assert!(notice.is_none());
    }

    #[test]
    fn retry_row_identity_is_exact_type_target_and_direction() {
        let first = DeliveryEdit { kind: 6, channel: Delivery::Mobile, enabled: true };
        let key = first.retry_key();
        assert_eq!(key, first.retry_key());
        for other in [
            DeliveryEdit { kind: 5, ..first },
            DeliveryEdit { channel: Delivery::Popup, ..first },
            DeliveryEdit { enabled: false, ..first },
        ] {
            assert_ne!(key, other.retry_key());
            assert_ne!(egui::Id::unique(&key), egui::Id::unique(other.retry_key()));
        }
    }
}
