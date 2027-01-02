//! Independent account-email settings. Only an explicit, actually painted
//! native row opens the watch; an explicit, separately painted review submits.
use super::super::super::*;
use client::{
    EmailOption, EmailOptionsAvailability as Availability, EmailOptionsError as Error,
    EmailOptionsResult, EmailOptionsSnapshot as Snapshot, EmailOptionsState as State, EmailOptionsWatch,
};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::oneshot;

const PREFIX: &str = "notif-account-email-";
const OPEN: &str = "notif-account-email-open";
const RETRY: &str = "notif-account-email-retry";
const CANCEL: &str = "notif-account-email-cancel";
const CONFIRM: &str = "notif-account-email-confirm";

#[derive(Clone, Copy)]
struct OptionRow {
    option: EmailOption,
    key: &'static str,
    label: fn() -> &'static str,
}
macro_rules! row {
    ($option:ident, $key:literal, $label:literal) => {
        OptionRow { option: EmailOption::$option, key: concat!("notif-account-email-", $key), label: || t!($label) }
    };
}
const OPTIONS: [OptionRow; 14] = [
    row!(AllMarketing, "marketing", "Marketing emails"),
    row!(WishlistSales, "wishlist-sales", "Wishlist sales"),
    row!(SeasonalPromo, "seasonal", "Seasonal promotions"),
    row!(WishlistReleases, "wishlist-releases", "Wishlist releases"),
    row!(CuratorConnect, "curator", "Steam Curator invitations"),
    row!(CreatorHomeReleases, "creator-releases", "New releases from followed creators"),
    row!(InLibraryEvents, "library-events", "Events for games in your library"),
    row!(LoyaltyAwardsReceived, "awards", "Steam Points awards received"),
    row!(PartnerMessages, "partner-messages", "Messages from Steam partners"),
    row!(YearInReview, "year-review", "Steam Year in Review"),
    row!(WishlistDemoReleases, "wishlist-demos", "Wishlist demo releases"),
    row!(CreatorHomeDemoReleases, "creator-demos", "Demos from followed creators"),
    row!(SeasonPassShip, "season-pass", "Season pass content releases"),
    row!(RoadmapShip, "roadmap", "Game roadmap content releases"),
];

pub(in crate::bigpicture::settings) fn owns(key: &str) -> bool { key.starts_with(PREFIX) }

pub(in crate::bigpicture::settings) fn option_key(option: EmailOption) -> Option<&'static str> {
    OPTIONS.iter().find(|row| row.option == option).map(|row| row.key)
}
pub(in crate::bigpicture::settings) fn option_label(option: EmailOption) -> Option<&'static str> {
    OPTIONS.iter().find(|row| row.option == option).map(|row| (row.label)())
}
pub(in crate::bigpicture::settings) fn matrix_option(key: &str) -> Option<EmailOption> {
    OPTIONS.iter().find(|row| row.key == key && !matches!(row.option,
        EmailOption::AllMarketing | EmailOption::PartnerMessages)).map(|row| row.option)
}
pub(in crate::bigpicture::settings) fn known_option(key: &str) -> bool {
    OPTIONS.iter().any(|row| row.key == key)
}

pub(in crate::bigpicture::settings) fn matrix_anchor(key: &str) -> bool { key == OPEN }
pub(in crate::bigpicture::settings) fn matrix_review_button(key: &str) -> bool { key == CANCEL || key == CONFIRM }


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    owner: u64,
    login: u64,
    connection: u64,
    visit: u64,
    viewport: egui::ViewportId,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp { scope: Scope, frame: u64, pass: u64 }
impl Stamp {
    fn continues(self, next: Self) -> bool {
        self.scope == next.scope &&
            (self.frame == next.frame || self.frame.checked_add(1) == Some(next.frame))
    }
}
fn scope_for(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Stamp> {
    let s = &f.app.state;
    (bp.active && bp.page() == Page::Settings && bp.settings.section == NOTIFICATIONS
        && bp.is_steam_skin() && !bp.in_game() && !f.app.demo && !f.app.exiting
        && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
        && !settings_dropdown_closed_this_frame(bp, ctx) && !bp.settings.steam_theme_nav.is_open()
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        && !bp.reader_private_owner(ctx, f.app) && !f.app.overlay.is_visible()
        && bp.focus_arbitrator.active_layer() == crate::bigpicture::focus_arbitrator::ForegroundLayer::LauncherBase
        && crate::bigpicture::handoff::focused(ctx)
        && s.phase == client::state::Phase::LoggedIn && s.online()
        && f.app.notification_app_owner() == Some(s.steam_id)
        && s.connection_attempt.is_none() && s.steam_id != 0 && s.launch_epoch != 0
        && s.catalog_license_epoch == s.launch_epoch && !s.account.is_empty() && s.account != "demo"
        && !client::offline::is_ephemeral(s.steam_id))
        .then_some(Stamp { scope: Scope { owner: s.steam_id, login: s.launch_epoch,
            connection: s.connection_attempt_floor, visit: bp.page_focus_epoch,
            viewport: ctx.viewport_id() }, frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr() })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Face {
    Open, Close, Retry,
    Toggle { value: Option<bool>, enabled: bool },
    Cancel { option: EmailOption, target: bool, opened: u64 },
    Confirm { option: EmailOption, target: bool, opened: u64 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadFace { Waiting, Ready, Unavailable }

impl From<&State> for ReadFace {
    fn from(state: &State) -> Self {
        match state {
            State::Loading | State::Applying => Self::Waiting,
            State::Ready(_) => Self::Ready,
            State::Unavailable(_) => Self::Unavailable,
        }
    }
}

#[derive(Clone)]
struct Plan {
    stamp: Stamp,
    rows: Vec<(&'static str, Face)>,
    read: Option<ReadFace>,
    passive_failure: Option<Error>,
}
#[derive(Clone, Copy, PartialEq)]
struct HitProof { key: &'static str, face: Face, rect: egui::Rect }
#[derive(Clone)]
struct Painted { stamp: Stamp, visible: bool, visible_keys: Vec<&'static str>, hits: Vec<HitProof> }
#[derive(Clone, Default)]
struct PaintBook { prior: Option<Painted>, current: Option<Painted> }

fn plan_key(ctx: &egui::Context) -> egui::Id { egui::Id::new(("w52-email-plan", ctx.viewport_id())) }
fn book_key(ctx: &egui::Context) -> egui::Id { egui::Id::new(("w52-email-painted", ctx.viewport_id())) }
fn handle_key(ctx: &egui::Context) -> egui::Id { egui::Id::new(("w52-email-watch", ctx.viewport_id())) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReturnAfter { Write, Reload, Reopen }
#[derive(Clone, Copy)]
struct FocusReturn { scope: Scope, row: OptionRow, after: ReturnAfter }
fn return_key(ctx:&egui::Context)->Id {Id::new(("w52-email-return-focus",ctx.viewport_id()))}
fn return_owned(intent:FocusReturn, stamp:Stamp, current:Option<Id>)->bool {
    intent.scope==stamp.scope && current==Some(Id::unique(("bp-set-row",NOTIFICATIONS,OPEN)))
}

#[derive(Clone, Copy)]
struct ReentryBookmark { scope: Scope, row: OptionRow, departed: bool }
#[derive(Clone, Copy)]
struct ReentryArm { scope: Scope, row: OptionRow }
#[derive(Clone, Copy)]
struct ReentryLanding { arm: ReentryArm, waiting_at: Option<Id> }

#[derive(Clone, Copy)]
pub(in crate::bigpicture::settings) enum ReentryAnchor {
    Focus(Id),
    Reveal(Id),
}

fn bookmark_key(ctx: &egui::Context) -> Id { Id::new(("w53-email-reentry-bookmark", ctx.viewport_id())) }
fn arm_key(ctx: &egui::Context) -> Id { Id::new(("w53-email-reentry-arm", ctx.viewport_id())) }
fn landing_key(ctx: &egui::Context) -> Id { Id::new(("w53-email-reentry-landing", ctx.viewport_id())) }
fn row_id(key: &str) -> Id { Id::unique(("bp-set-row", NOTIFICATIONS, key)) }

/// A passive failure can reveal the existing read-only Retry control, not
/// create another command or grant. It is anchored to the old fully painted,
/// enabled row and the same uninterrupted account visit.
#[derive(Clone, Copy)]
struct PassiveRetry {
    scope: Scope,
    row: OptionRow,
    frame: u64,
    origin_verified: bool,
}

fn passive_retry_key(ctx: &egui::Context) -> Id {
    Id::new(("w53-email-passive-retry", ctx.viewport_id()))
}

fn passive_failure_plan(ctx: &egui::Context, stamp: Stamp) -> Option<Plan> {
    let id = plan_key(ctx);
    ctx.data(|d| d.get_temp::<Plan>(id)).filter(|p|
        p.stamp == stamp && p.read == Some(ReadFace::Unavailable)
            && p.passive_failure.is_some() && p.rows.contains(&(RETRY, Face::Retry)))
}

fn passive_row_failed(plan: &Plan, row: OptionRow) -> bool {
    plan.rows.contains(&(row.key, Face::Toggle { value: None, enabled: false }))
}

/// Exact passive failure display, never includes the prior confirmed value.
pub(in crate::bigpicture::settings) fn passive_matrix_reason(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, key: &str,
) -> Option<&'static str> {
    let stamp = scope_for(bp, f, ctx)?;
    let plan = passive_failure_plan(ctx, stamp)?;
    passive_reason_for_plan(&plan, key)
}

fn passive_reason_for_plan(plan: &Plan, key: &str) -> Option<&'static str> {
    let row = OPTIONS.into_iter().find(|row| row.key == key)?;
    if plan.read != Some(ReadFace::Unavailable) || !passive_row_failed(plan, row) { return None; }
    plan.passive_failure.map(error_text)
}

fn prepare_passive_retry(ctx: &egui::Context, stamp: Stamp, current: Option<Id>, deliberate: bool, allow_new: bool) {
    let key = passive_retry_key(ctx);
    let row = passive_failure_plan(ctx, stamp).filter(|_| !deliberate).and_then(|plan|
        OPTIONS.into_iter().find(|row| current == Some(row_id(row.key)) && passive_row_failed(&plan, *row)));
    let book = book_key(ctx);
    ctx.data_mut(|d| {
        let prior = d.get_temp::<PassiveRetry>(key);
        d.remove::<PassiveRetry>(key);
        let Some(row) = row else { return; };
        if let Some(attempt) = prior.filter(|p| p.scope == stamp.scope && p.row.key == row.key
            && (p.frame == stamp.frame || p.frame.checked_add(1) == Some(stamp.frame))) {
            d.insert_temp(key, PassiveRetry { frame: stamp.frame, ..attempt });
            return;
        }
        // Only the previous complete physical row gives an origin. Do not
        // infer an origin from a bookmark, planned label or partial cell.
        // Automatic reveal may continue its already admitted witness, but
        // cannot start a new one while body geometry is moving.
        if !allow_new { return; }
        let valid = d.get_temp::<PaintBook>(book).and_then(|b| b.prior).is_some_and(|p|
            p.stamp.scope == stamp.scope && p.stamp.frame.checked_add(1) == Some(stamp.frame)
            && p.hits.iter().any(|hit| hit.key == row.key && row_is_enabled(Some(*hit))));
        if valid {
            d.insert_temp(key, PassiveRetry { scope: stamp.scope, row, frame: stamp.frame, origin_verified: false });
        }
    });
}

fn passive_retry_landing(
    ctx: &egui::Context, stamp: Stamp, current: Option<Id>, deliberate: bool,
) -> Option<ReentryAnchor> {
    let key = passive_retry_key(ctx);
    let pending = ctx.data_mut(|d| {
        let pending = d.get_temp::<PassiveRetry>(key);
        d.remove::<PassiveRetry>(key);
        pending
    })?;
    let plan = passive_failure_plan(ctx, stamp)?;
    if deliberate || pending.scope != stamp.scope || pending.frame != stamp.frame
        || current != Some(row_id(pending.row.key)) || !passive_row_failed(&plan, pending.row)
    { return None; }
    // On the transition frame also require a complete actual disabled row.
    if !pending.origin_verified && !current_hit(ctx, stamp, pending.row.key).is_some_and(|hit|
        hit.face == (Face::Toggle { value: None, enabled: false }))
    { return None; }
    if current_hit(ctx, stamp, RETRY).is_some_and(|hit| hit.face == Face::Retry) {
        Some(ReentryAnchor::Focus(row_id(RETRY)))
    } else {
        ctx.data_mut(|d| d.insert_temp(key, PassiveRetry { origin_verified: true, ..pending }));
        Some(ReentryAnchor::Reveal(row_id(RETRY)))
    }
}

/// Finish only after the real body paint. Reveal can scroll to the real
/// Retry bounds, but cannot activate; the eventual focus still needs the
/// exact fully painted button and fresh deliberate A/touch under W21.
pub(in crate::bigpicture::settings) fn finish_passive_retry(
    bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, deliberate: bool,
) -> Option<ReentryAnchor> {
    let key = passive_retry_key(ctx);
    if ctx.will_discard() {
        ctx.data_mut(|d| d.remove::<PassiveRetry>(key));
        return None;
    }
    if ctx.current_pass_index() != 0 { return None; }
    let Some(stamp) = scope_for(bp, f, ctx) else {
        ctx.data_mut(|d| d.remove::<PassiveRetry>(key));
        return None;
    };
    let anchor = passive_retry_landing(ctx, stamp, bp.focus.current, deliberate)?;
    if matches!(anchor, ReentryAnchor::Focus(_)) { focus_row(bp, RETRY); }
    Some(anchor)
}

impl ReentryBookmark {
    fn returns_to(self, scope: Scope) -> bool {
        (self.departed || self.scope.visit != scope.visit)
            && (self.scope.owner, self.scope.login, self.scope.connection, self.scope.viewport)
                == (scope.owner, scope.login, scope.connection, scope.viewport)
    }
}

fn current_hit(ctx: &egui::Context, stamp: Stamp, key: &str) -> Option<HitProof> {
    let book = book_key(ctx);
    ctx.data(|data| {
        let current = data.get_temp::<PaintBook>(book)?.current?;
        (current.stamp == stamp).then(|| current.hits.into_iter().find(|hit| hit.key == key)).flatten()
    })
}

fn row_is_enabled(hit: Option<HitProof>) -> bool {
    matches!(hit.map(|hit| hit.face), Some(Face::Toggle { value: Some(_), enabled: true }))
}

pub(in crate::bigpicture::settings) fn is_email_bookmark(id: Id) -> bool {
    OPTIONS.iter().any(|row| row_id(row.key) == id)
}

pub(in crate::bigpicture::settings) fn record_reentry_cell(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, key: &str,
) {
    let Some(stamp) = scope_for(bp, f, ctx) else { return; };
    let Some(row) = OPTIONS.into_iter().find(|row| row.key == key) else { return; };
    if ctx.will_discard() || ctx.current_pass_index() != 0 || !row_is_enabled(current_hit(ctx, stamp, key)) {
        return;
    }
    let id = bookmark_key(ctx);
    ctx.data_mut(|data| data.insert_temp(id, ReentryBookmark { scope: stamp.scope, row, departed: false }));
}

pub(in crate::bigpicture::settings) fn clear_reentry_bookmark(ctx: &egui::Context) {
    let id = bookmark_key(ctx);
    let arm = arm_key(ctx);
    let landing = landing_key(ctx);
    ctx.data_mut(|data| {
        data.remove::<ReentryBookmark>(id);
        data.remove::<ReentryArm>(arm);
        data.remove::<ReentryLanding>(landing);
    });
}

// Rail entry may only select the current pass's painted Open. It never opens
// anything, and the bookmark is consumed before a later explicit activation.
pub(in crate::bigpicture::settings) fn email_reentry_anchor(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, entering: bool, deliberate: bool,
) -> Option<ReentryAnchor> {
    if ctx.will_discard() || ctx.current_pass_index() != 0 { return None; }
    let key = landing_key(ctx);
    let Some(stamp) = scope_for(bp, f, ctx) else {
        ctx.data_mut(|data| data.remove::<ReentryLanding>(key));
        return None;
    };
    arm_reentry_bookmark(ctx, stamp, bp.focus.current, entering, deliberate)
}

fn arm_reentry_bookmark(
    ctx: &egui::Context, stamp: Stamp, current: Option<Id>, entering: bool, deliberate: bool,
) -> Option<ReentryAnchor> {
    let open = current_hit(ctx, stamp, OPEN).is_some_and(|hit| hit.face == Face::Open);
    let planned = face(ctx, OPEN) == Some(Face::Open);
    let (bookmark, arm, landing) = (bookmark_key(ctx), arm_key(ctx), landing_key(ctx));
    ctx.data_mut(|data| {
        let attempt = if entering {
            let saved = data.get_temp::<ReentryBookmark>(bookmark);
            data.remove::<ReentryBookmark>(bookmark);
            saved.filter(|bookmark| bookmark.returns_to(stamp.scope)).map(|bookmark|
                ReentryLanding { arm: ReentryArm { scope: stamp.scope, row: bookmark.row }, waiting_at: current })
        } else if deliberate {
            None
        } else {
            data.get_temp::<ReentryLanding>(landing).filter(|attempt|
                attempt.arm.scope == stamp.scope && attempt.waiting_at == current)
        };
        data.remove::<ReentryLanding>(landing);
        let attempt = attempt?;
        if open {
            data.insert_temp(arm, attempt.arm);
            Some(ReentryAnchor::Focus(row_id(OPEN)))
        } else if planned {
            // Keep the rail selected while revealing the measured real button.
            // Never assign focus or create a watch from unpainted geometry.
            data.insert_temp(landing, attempt);
            Some(ReentryAnchor::Reveal(row_id(OPEN)))
        } else { None }
    })
}

fn take_reentry_arm(ctx: &egui::Context, stamp: Stamp, current: Option<Id>) -> Option<ReentryArm> {
    let id = arm_key(ctx);
    ctx.data_mut(|data| {
        let arm = data.get_temp::<ReentryArm>(id);
        data.remove::<ReentryArm>(id);
        arm.filter(|arm| arm.scope == stamp.scope && current == Some(row_id(OPEN)))
    })
}

pub(in crate::bigpicture::settings) fn retire_moved_reentry_anchor(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, navigation: bool,
) {
    let id = arm_key(ctx);
    let Some(arm) = ctx.data(|data| data.get_temp::<ReentryArm>(id)) else { return; };
    if ctx.will_discard() || ctx.current_pass_index() != 0 { return; }
    let open = scope_for(bp, f, ctx).filter(|stamp| stamp.scope == arm.scope)
        .and_then(|stamp| current_hit(ctx, stamp, OPEN)).filter(|hit| hit.face == Face::Open);
    let other_pointer = ctx.input(|input| {
        let pointer = &input.pointer;
        (pointer.primary_pressed() || pointer.primary_down() || pointer.primary_released())
            && !open.is_some_and(|hit| pointer.interact_pos().is_some_and(|pos| hit.rect.contains(pos)))
    });
    if navigation || other_pointer || bp.focus.current != Some(row_id(OPEN)) || open.is_none() {
        ctx.data_mut(|data| data.remove::<ReentryArm>(id));
    }
}

// Reentry uses a different authorization from same-visit confirmation/Retry.
// Resolve after the actual body paint; a disabled or clipped target ends it.
pub(in crate::bigpicture::settings) fn finish_reentry_focus(
    bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, deliberate: bool,
) -> Option<Id> {
    let id = return_key(ctx);
    let intent = ctx.data(|data| data.get_temp::<FocusReturn>(id))?;
    if intent.after != ReturnAfter::Reopen || ctx.will_discard() || ctx.current_pass_index() != 0 {
        return None;
    }
    let destination = scope_for(bp, f, ctx).filter(|stamp| return_owned(intent, *stamp, bp.focus.current))
        .map_or(ReturnDestination::Stay, |stamp| {
            let key = plan_key(ctx);
            let read = ctx.data(|data| data.get_temp::<Plan>(key))
                .filter(|plan| plan.stamp == stamp).and_then(|plan| plan.read);
            reentry_destination(intent, read, current_hit(ctx, stamp, intent.row.key), deliberate)
        });
    if destination == ReturnDestination::Wait { return None; }
    ctx.data_mut(|data| data.remove::<FocusReturn>(id));
    if let ReturnDestination::Focus(key) = destination {
        focus_row(bp, key);
        Some(row_id(key))
    } else { None }
}

fn reentry_destination(intent: FocusReturn, read: Option<ReadFace>, hit: Option<HitProof>, deliberate: bool)
    -> ReturnDestination
{
    if deliberate || intent.after != ReturnAfter::Reopen { return ReturnDestination::Stay; }
    match read {
        Some(ReadFace::Waiting) => ReturnDestination::Wait,
        Some(ReadFace::Ready) if hit.is_some_and(|hit| hit.key == intent.row.key)
            && row_is_enabled(hit) => ReturnDestination::Focus(intent.row.key),
        _ => ReturnDestination::Stay,
    }
}

fn current_handle(ctx: &egui::Context) -> Option<Handle> {
    let key = handle_key(ctx);
    ctx.data(|d| d.get_temp::<Handle>(key))
}
fn retire(ctx: &egui::Context) {
    let (key,return_id,passive) = (handle_key(ctx),return_key(ctx),passive_retry_key(ctx));
    let handle = current_handle(ctx);
    ctx.data_mut(|d| {d.remove::<Handle>(key);d.remove::<FocusReturn>(return_id);d.remove::<PassiveRetry>(passive);});
    // Explicitly drop the unique watch even if Back still has a weak handle.
    if let Some(handle) = handle { if let Ok(mut slot) = handle.try_lock() { drop(slot.take()); } }
}
fn clear_proof(ctx: &egui::Context) {
    let (plan, book) = (plan_key(ctx), book_key(ctx));
    ctx.data_mut(|d| { d.remove::<Plan>(plan); d.remove::<PaintBook>(book); });
}

fn stable_hit(prior: Option<&Painted>, stamp: Stamp, proof: HitProof) -> bool {
    prior.is_some_and(|p| p.stamp.scope == stamp.scope
        && p.stamp.frame.checked_add(1) == Some(stamp.frame) && p.hits.contains(&proof))
}
fn geometry(rect: egui::Rect, clip: egui::Rect) -> (bool, bool) {
    let visible = [rect.min.x,rect.min.y,rect.max.x,rect.max.y,clip.min.x,clip.min.y,clip.max.x,clip.max.y]
        .into_iter().all(f32::is_finite) && rect.is_positive() && clip.is_positive() && rect.intersect(clip).is_positive();
    (visible, visible && clip.contains_rect(rect))
}
fn face(ctx: &egui::Context, key: &str) -> Option<Face> {
    let id = plan_key(ctx);
    let (frame, pass) = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
    ctx.data(|d| d.get_temp::<Plan>(id)).filter(|p| p.stamp.frame == frame && p.stamp.pass == pass)
        .and_then(|p| p.rows.iter().find(|(k, _)| *k == key).map(|(_, f)| *f))
}
pub(in crate::bigpicture::settings) fn matrix_value(ctx: &egui::Context, key: &str) -> Option<bool> {
    // Global opt-out masks optional cells only; it does not change their
    // retained underlying options or the original explicit write contract.
    if OPTIONS.iter().any(|row| row.key == key && row.option != EmailOption::AllMarketing) && !matches!(
        face(ctx, option_key(EmailOption::AllMarketing)?),
        Some(Face::Toggle { value: Some(true), .. }))
    { return None; }
    match face(ctx, key) {
        Some(Face::Toggle { value, .. }) => value,
        _ => None,
    }
}
pub(in crate::bigpicture::settings) fn unknown(ctx: &egui::Context, key: &str) -> bool {
    matrix_value(ctx, key).is_none()
}

// Pointer-down authority, separate from the two-frame paint and provider
// checks. Releasing against a newer review or readback cannot adopt its Act.
fn pointer_face(stamp: Stamp, key: &str, face: Face) -> Option<Id> {
    let body = stamp.scope;
    let identity = (body.owner, body.login, body.connection, body.visit, body.viewport);
    let payload = match face {
        Face::Open => (0, None, None, 0),
        Face::Close => (1, None, None, 0),
        Face::Retry => (6, None, None, 0),
        Face::Toggle { value, enabled } => (2 + u8::from(enabled), None, value, 0),
        Face::Cancel { option, target, opened } => (4, option_key(option), Some(target), opened),
        Face::Confirm { option, target, opened } => (5, option_key(option), Some(target), opened),
    };
    Some(Id::unique(("w52-notif-email-contact", identity, key, payload)))
}

pub(in crate::bigpicture::settings) fn pointer_scope(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, key: &str,
) -> Option<Id> {
    pointer_face(scope_for(bp, f, ctx)?, key, face(ctx, key)?)
}

/// Only called after this email row was actually drawn in the real settings body.
/// Partial rows keep a visible visit, but a write/open cannot use a clipped row.
/// A separate identical fully painted prior frame is required for each action.
pub(in crate::bigpicture::settings) fn painted(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, key: &str,
    rect: egui::Rect, clip: egui::Rect, visible_body: bool, gesture_body: bool,
) -> bool {
    let Some(stamp) = scope_for(bp, f, ctx).filter(|_| visible_body && !ctx.will_discard()) else { return false };
    let plan_id = plan_key(ctx);
    let Some(plan) = ctx.data(|d| d.get_temp::<Plan>(plan_id)).filter(|p| p.stamp == stamp) else { return false };
    let Some((key, face)) = plan.rows.into_iter().find(|(k, _)| *k == key) else { return false };
    record_painted(stamp, ctx, HitProof { key, face, rect }, clip, gesture_body)
}

fn record_painted(stamp: Stamp, ctx: &egui::Context, proof: HitProof, clip: egui::Rect, gesture_body: bool) -> bool {
    let key = proof.key;
    let (visible, full) = geometry(proof.rect, clip);
    if !visible { return false; }
    let id = book_key(ctx);
    let first_pass = ctx.current_pass_index() == 0;
    let stable = ctx.data_mut(|d| {
        let book = d.get_temp_mut_or_default::<PaintBook>(id);
        let stable = stable_hit(book.prior.as_ref(), stamp, proof);
        if book.current.as_ref().is_none_or(|current| current.stamp != stamp) {
            book.current = Some(Painted { stamp, visible: false, visible_keys:Vec::new(), hits: Vec::new() });
        }
        let current = book.current.as_mut().unwrap();
        current.visible = true;
        if !current.visible_keys.contains(&key) {current.visible_keys.push(key);}
        if full && !current.hits.contains(&proof) { current.hits.push(proof); }
        full && stable
    });
    if let Some(handle) = current_handle(ctx) {
        if let Ok(mut slot) = handle.try_lock() {
            if let Some(view) = slot.as_mut().filter(|v| v.seen.continues(stamp)) { view.seen = stamp; }
        }
    }
    stable && first_pass && gesture_body
}

fn action_current(bp: &BigPicture, f: &Frame, ctx: &egui::Context,
    stamp: Stamp, key: &str, expected: Face) -> bool {
    if ctx.will_discard() || ctx.current_pass_index() != 0 || scope_for(bp,f,ctx) != Some(stamp) { return false; }
    let id = book_key(ctx);
    ctx.data(|d| d.get_temp::<PaintBook>(id)).is_some_and(|book| {
        book.current.as_ref().filter(|p| p.stamp == stamp).is_some_and(|current|
            current.hits.iter().any(|proof| proof.key == key && proof.face == expected
                && stable_hit(book.prior.as_ref(), stamp, *proof)))
    })
}
fn register_retirement(ctx: &egui::Context) {
    let id = egui::Id::new("w52-email-end-pass-hook");
    let was = ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(id), true));
    if was { return; }
    ctx.on_end_pass("w52-email-end-pass", Arc::new(|ui| {
        let ctx = ui.ctx();
        if ctx.will_discard() { return; }
        let (frame, pass) = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
        let key = book_key(ctx);
        let presented = ctx.data_mut(|d| {
            let book = d.get_temp_mut_or_default::<PaintBook>(key);
            let current = book.current.take().filter(|p| p.stamp.frame == frame && p.stamp.pass == pass && p.visible);
            book.prior = current;
            book.prior.clone()
        });
        let live = current_handle(ctx).and_then(|handle| {
            let mut guard = handle.try_lock().ok()?;
            let view = guard.as_mut()?;
            let p = presented.as_ref().filter(|p| p.stamp == view.seen)?;
            // A confirmation scrolled out of view or replaced by unrelated
            // controls cannot carry its ticket into a later visible visit.
            if view.review.as_ref().is_some_and(|review| review.opened != frame &&
                !p.visible_keys.iter().any(|key| *key==review.row.key || *key==CANCEL || *key==CONFIRM)) {
                view.review = None;
            }
            Some(())
        }).is_some();
        if !live { retire(ctx); }
        if presented.is_none() {
            let bookmark = bookmark_key(ctx);
            let arm = arm_key(ctx);
            let landing = landing_key(ctx);
            let still_planned = face(ctx, OPEN) == Some(Face::Open);
            ctx.data_mut(|data| {
                if let Some(mut saved) = data.get_temp::<ReentryBookmark>(bookmark) {
                    saved.departed = true;
                    data.insert_temp(bookmark, saved);
                }
                data.remove::<ReentryArm>(arm);
                if !still_planned { data.remove::<ReentryLanding>(landing); }
            });
        }
    }));
}

#[derive(Clone)]
struct Review { row: OptionRow, target: bool, before: Snapshot, opened: u64 }
#[derive(Clone, Copy)]
struct ReviewDiscard { stamp: Stamp, row: OptionRow, focus: Option<Id> }

fn review_owns_focus(row: OptionRow, focus: Option<Id>) -> bool {
    [row.key, CANCEL, CONFIRM].into_iter().any(|key| focus == Some(row_id(key)))
}

impl ReviewDiscard {
    fn destination(self, stamp: Stamp, focus: Option<Id>, row_enabled: bool, retry: bool)
        -> Option<&'static str>
    {
        // A discarded review is neither a write nor a reusable bookmark.
        if !self.stamp.continues(stamp) || self.focus != focus || !review_owns_focus(self.row, focus) {
            return None;
        }
        Some(if retry { RETRY } else if row_enabled { self.row.key } else { OPEN })
    }
}

struct Pending { row: OptionRow, target: bool, receiver: oneshot::Receiver<EmailOptionsResult> }
/// Cooked display history only: it contains neither a snapshot nor an Act,
/// and expiry remains anchored to the original actor observation.
struct LastConfirmed {
    scope: Scope,
    until: std::time::Instant,
    values: [Option<bool>; OPTIONS.len()],
}
impl LastConfirmed {
    fn value(&self, stamp: Stamp, now: std::time::Instant, index: usize) -> Option<bool> {
        if self.scope != stamp.scope || now >= self.until { return None; }
        self.values.get(index).copied().flatten()
    }
}
/// Keep the receipt semantic so every repaint uses the current locale.
#[derive(Clone, Copy)]
enum Notice { Verified, Failed(Error) }
impl Notice {
    fn text(self) -> &'static str {
        match self {
            Self::Verified => t!("Email preference saved and verified."),
            Self::Failed(error) => error_text(error),
        }
    }
}
struct View {
    seen: Stamp,
    watch: Option<EmailOptionsWatch>,
    review: Option<Review>,
    discard: Option<ReviewDiscard>,
    pending: Option<Pending>,
    notice: Option<(EmailOption, Notice)>,
    recovery_row: Option<OptionRow>,
    failed: Option<Error>,
    confirmed: Option<Snapshot>,
    last_confirmed: Option<LastConfirmed>,
}
type Handle = Arc<Mutex<Option<View>>>;

/// A context-free B can only cancel a real, locally armed review, never issue
/// a change. The weak handle cannot extend the watch lifetime.
pub(in crate::bigpicture::settings) struct Back { scope: Scope, handle: Weak<Mutex<Option<View>>> }
fn focus_row(bp: &mut BigPicture, key: &str) {
    let id = Id::unique(("bp-set-row", NOTIFICATIONS, key));
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.redirect_direction(id);
    bp.preferred = Some(id);
    bp.settings.last_focus = Some(id);
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
}
/// Pending cells are not focus targets. Return to the original enabled
/// cell or to the explicit read-only retry, but never steal a later focus.
pub(in crate::bigpicture::settings) fn restore_matrix_focus(bp:&mut BigPicture,f:&Frame,ctx:&egui::Context, scrolling:bool) {
    let id=return_key(ctx);
    let intent=ctx.data(|d|d.get_temp::<FocusReturn>(id));
    if intent.is_none() && !ctx.will_discard() && ctx.current_pass_index()==0 {
        let current = bp.focus.current;
        let deliberate = bp.focus.last_dir.is_some() || bp.focus.moved
            || current.is_some_and(|id| bp.focus.controller_press_on(id))
            || f.stick_scroll != 0.0 || f.lt || f.rt || f.lb || f.rb || f.start || f.x || f.y
            || ctx.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down()
                || i.pointer.primary_released() || i.smooth_scroll_delta != egui::Vec2::ZERO);
        if let Some(stamp) = scope_for(bp, f, ctx) {
            prepare_passive_retry(ctx, stamp, current, deliberate, !scrolling);
        }
    }
    let Some(intent)=intent else{return;};
    if intent.after == ReturnAfter::Reopen { return; }
    let Some(stamp)=scope_for(bp,f,ctx).filter(|stamp|return_owned(intent,*stamp,bp.focus.current)) else{
        ctx.data_mut(|d|d.remove::<FocusReturn>(id));return;
    };
    if ctx.will_discard() || ctx.current_pass_index()!=0 {return;}
    let deliberate = bp.focus.last_dir.is_some()
        || bp.focus.controller_press_on(Id::unique(("bp-set-row",NOTIFICATIONS,OPEN)))
        || f.stick_scroll != 0.0 || f.lt || f.rt
        || ctx.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down()
            || i.pointer.primary_released() || i.smooth_scroll_delta != egui::Vec2::ZERO);
    if deliberate {
        ctx.data_mut(|d|d.remove::<FocusReturn>(id));
        return;
    }
    let Some(handle)=current_handle(ctx) else{ctx.data_mut(|d|d.remove::<FocusReturn>(id));return;};
    let Ok(slot)=handle.try_lock() else{return;};
    let Some(view)=slot.as_ref().filter(|view|view.seen.continues(stamp)) else{
        drop(slot);ctx.data_mut(|d|d.remove::<FocusReturn>(id));return;
    };
    let state = &f.app.state;
    // Use the exact current projection to avoid a watch completing between
    // assembling the rows and painting/focusing them this pass.
    let plan_id = plan_key(ctx);
    let read = ctx.data(|d| d.get_temp::<Plan>(plan_id))
        .filter(|plan| plan.stamp == stamp).and_then(|plan| plan.read);
    let same_write = view.confirmed.as_ref().is_some_and(|snapshot|snapshot.is_current(state))
        && view.notice.is_some_and(|(option,_)|option==intent.row.option);
    let same_recovery = view.recovery_row.is_some_and(|row|row.option==intent.row.option);
    let destination = return_destination(intent, read, same_write, same_recovery,
        face(ctx, intent.row.key), face(ctx, RETRY));
    if destination == ReturnDestination::Wait { return; }
    drop(slot);
    ctx.data_mut(|d|d.remove::<FocusReturn>(id));
    if let ReturnDestination::Focus(key) = destination { focus_row(bp, key); }
}

#[derive(Debug, PartialEq, Eq)]
enum ReturnDestination { Wait, Stay, Focus(&'static str) }

fn return_destination(
    intent: FocusReturn, read: Option<ReadFace>, same_write: bool, same_recovery: bool,
    row_face: Option<Face>, retry_face: Option<Face>,
) -> ReturnDestination {
    let same_ready = match intent.after {
        ReturnAfter::Write => same_write,
        ReturnAfter::Reload => same_recovery,
        ReturnAfter::Reopen => return ReturnDestination::Stay,
    };
    match read {
        Some(ReadFace::Waiting) => ReturnDestination::Wait,
        Some(ReadFace::Ready)
            if same_ready && matches!(row_face, Some(Face::Toggle { value: Some(_), enabled: true })) =>
                ReturnDestination::Focus(intent.row.key),
        Some(ReadFace::Unavailable) if same_recovery && retry_face == Some(Face::Retry) =>
            ReturnDestination::Focus(RETRY),
        _ => ReturnDestination::Stay,
    }
}
fn cancel_review<T>(scope: Scope, seen: Scope, slot:&mut Option<T>) -> Option<T> {
    if scope != seen {return None;} slot.take()
}
pub(in crate::bigpicture::settings) fn consume_back(bp: &mut BigPicture) -> bool {
    if bp.page() != Page::Settings || bp.settings.section != NOTIFICATIONS || !listed_dropdown_root(bp)
        || settings_dropdown_open(bp) || bp.settings.steam_theme_nav.is_open() { return false; }
    let Some(back) = bp.settings.email_review_back.take() else { return false };
    if back.scope.visit != bp.page_focus_epoch { return false; }
    let Some(handle) = back.handle.upgrade() else { return false };
    let cancelled = handle.try_lock().ok().and_then(|mut slot| {
        let view = slot.as_mut()?;
        let focus = bp.focus.current;
        let review = view.review.as_ref().filter(|review| review_owns_focus(review.row, focus))?;
        let discard = ReviewDiscard { stamp: view.seen, row: review.row, focus };
        cancel_review(back.scope, view.seen.scope, &mut view.review)?;
        view.discard = Some(discard);
        Some(())
    });
    // Back cannot certify this frame's read or scope. Quarantine the old
    // gesture immediately; the next projection alone resolves recovery.
    if cancelled.is_some() {
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        true
    } else { false }
}

fn shown_value(option: EmailOption, global: Option<bool>, row: Option<bool>, effective: Option<bool>) -> Option<bool> {
    if option == EmailOption::AllMarketing { return global.map(|opted_out| !opted_out); }
    // Even a globally muted account does not prove a missing row exists.
    global?; row?; effective
}
fn display_value(snapshot: &Snapshot, state: &client::State, option: EmailOption) -> Option<bool> {
    shown_value(option, snapshot.opted_out(state, EmailOption::AllMarketing),
        snapshot.opted_out(state, option), snapshot.effective_enabled(state, option))
}
fn same_snapshot(before: &Snapshot, now: &Snapshot, state: &client::State) -> bool {
    before.is_current(state) && now.is_current(state)
        && before.availability(state) == Availability::Writable && now.availability(state) == Availability::Writable
        && OPTIONS.iter().all(|r| before.opted_out(state,r.option) == now.opted_out(state,r.option))
}
fn reason(snapshot: &Snapshot, state: &client::State, option: EmailOption) -> &'static str {
    if display_value(snapshot,state,option).is_none() { return t!("Steam did not return this email preference."); }
    match snapshot.availability(state) {
        Availability::Incomplete => return t!("Steam returned incomplete email preferences."),
        Availability::AdditionalOptionsUnverified => return t!("Additional email preferences cannot safely be preserved."),
        Availability::NotCurrent => return t!("Email preferences are no longer current."),
        Availability::Writable => {}
    }
    if option != EmailOption::AllMarketing && snapshot.opted_out(state,EmailOption::AllMarketing) == Some(true) {
        return t!("Marketing emails are turned off.");
    }
    ""
}
fn error_text(error: Error) -> &'static str {
    match error {
        Error::WriteUnconfirmed => t!("Steam has not confirmed this email preference change."),
        Error::ReadbackMismatch => t!("Steam returned a different email preference."),
        Error::Busy => t!("Steam is busy. Reopen email preferences to try again."),
        Error::StaleSnapshot | Error::NotCurrent => t!("Email preferences are no longer current."),
        Error::ReadUnavailable => t!("Could not read email preferences from Steam."),
    }
}
impl View {
    fn read(&self, state: &client::State) -> State {
        if let Some(error) = self.failed { return State::Unavailable(error); }
        if self.pending.is_some() { return State::Applying; }
        let received = self.watch.as_ref().map(|watch| watch.state(state))
            .unwrap_or(State::Unavailable(Error::ReadUnavailable));
        if let Some(snapshot) = self.confirmed.as_ref().filter(|s| s.is_current(state)) {
            if matches!(&received, State::Applying | State::Loading) { return State::Ready(snapshot.clone()); }
        }
        received
    }
    fn poll(&mut self, state: &client::State) {
        let Some(pending) = self.pending.as_mut() else { return };
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return,
            Err(oneshot::error::TryRecvError::Closed) => Err(Error::WriteUnconfirmed),
        };
        let (row,target) = (pending.row,pending.target);
        self.pending = None;
        match result {
            Ok(actual) if actual.is_current(state) && actual.opted_out(state,row.option) == Some(target) => {
                self.confirmed = Some(actual);
                self.notice = Some((row.option, Notice::Verified));
            }
            Ok(_) => self.fail(row, Error::WriteUnconfirmed),
            Err(error) => self.fail(row, error),
        }
    }

    fn fail(&mut self, row: OptionRow, error: Error) {
        self.failed = Some(error);
        self.confirmed = None;
        self.notice = Some((row.option, Notice::Failed(error)));
        self.recovery_row = Some(row);
    }

    fn notice_text(&self, option: EmailOption, read: &State, state: &client::State) -> Option<&'static str> {
        let (_, notice) = self.notice.filter(|(owner, _)| *owner == option)?;
        match notice {
            Notice::Verified if matches!(read, State::Ready(now)
                if self.confirmed.as_ref().is_some_and(|confirmed| same_snapshot(confirmed, now, state))) =>
                Some(notice.text()),
            Notice::Failed(error) if matches!(read, State::Unavailable(current) if *current == error)
                && self.failed == Some(error) => Some(notice.text()),
            _ => None,
        }
    }

    fn failure_readout(&self, stamp: Stamp, now: std::time::Instant, error: Error) -> Row {
        let row = self.recovery_row;
        let last = row.and_then(|row| {
            let index = OPTIONS.iter().position(|item| item.option == row.option)?;
            self.last_confirmed.as_ref()?.value(stamp, now, index)
        });
        let reason = error_text(error);
        let value = last.map_or_else(|| reason.to_owned(), |on| {
            format!("{}\n{}: {}", reason, t!("Last confirmed"), if on { t!("On") } else { t!("Off") })
        });
        Row::Info { label: row.map_or_else(|| t!("Email"), |row| (row.label)()).into(), value }
    }

    fn retryable(&self, state: &client::State) -> bool {
        self.review.is_none() && self.pending.is_none() && matches!(self.read(state), State::Unavailable(_))
    }

    // Only the already-admitted explicit Retry Act calls this. The passive
    // focus/reveal path cannot open a watch and never creates a SET.
    fn restart_read(&mut self, open: impl FnOnce() -> Option<EmailOptionsWatch>) -> Option<OptionRow> {
        drop(self.watch.take());
        self.confirmed = None;
        self.failed = None;
        self.notice = None;
        self.watch = open();
        self.recovery_row
    }

    fn observe_display(&mut self, stamp: Stamp, read: &State, state: &client::State) {
        match read {
            State::Ready(snapshot) => {
                self.last_confirmed = snapshot.presentation_deadline(state).map(|until| LastConfirmed {
                    scope: stamp.scope, until,
                    values: OPTIONS.map(|row| display_value(snapshot, state, row.option)),
                });
            }
            State::Unavailable(Error::NotCurrent | Error::StaleSnapshot) => self.last_confirmed = None,
            _ => {}
        }
    }
}

pub(in crate::bigpicture::settings) fn button_layout(painter:&egui::Painter,label:&str,font:egui::FontId,ink:egui::Color32,
    width:f32,scale:f32) -> (f32,Arc<egui::Galley>) {
    let inset=steam_skin_settings::settings_field_inset(width,scale);
    (inset,layout_wrapped(painter,label,font,ink,(width-2.0*inset).max(1.0),usize::MAX))
}
fn push_button(rows: &mut Vec<Row>, plan: &mut Plan, key: &'static str, label: String, face: Face, action: Act) {
    plan.rows.push((key,face));
    rows.push(Row::Button { key:key.into(), icon:icons::BELL, label, danger:false, checked:false, act:action });
}
fn open_action(stamp: Stamp) -> Act {
    act(move |bp,f,ctx| {
        if !action_current(bp,f,ctx,stamp,OPEN,Face::Open) || current_handle(ctx).is_some() { return; }
        let reentry = take_reentry_arm(ctx, stamp, bp.focus.current);
        let watch = f.app.client.try_watch_account_email_options(&f.app.state);
        let handle = Arc::new(Mutex::new(Some(View { seen:stamp,watch,review:None, discard:None,pending:None,notice:None,recovery_row:None,failed:None,confirmed:None,last_confirmed:None })));
        let key = handle_key(ctx);
        let return_id = return_key(ctx);
        ctx.data_mut(|d| {
            d.insert_temp(key,handle);
            if let Some(arm) = reentry {
                d.insert_temp(return_id, FocusReturn { scope: arm.scope, row: arm.row, after: ReturnAfter::Reopen });
            }
        });
        focus_row(bp, OPEN);
        ctx.request_repaint();
    })
}
fn close_action(stamp: Stamp) -> Act {
    act(move |bp,f,ctx| {
        if !action_current(bp,f,ctx,stamp,OPEN,Face::Close) { return; }
        retire(ctx);
        bp.settings.email_review_back = None;
        focus_row(bp,OPEN);
        ctx.request_repaint();
    })
}
fn retry_action(stamp: Stamp) -> Act {
    act(move |bp, f, ctx| {
        if !action_current(bp, f, ctx, stamp, RETRY, Face::Retry) { return; }
        let Some(handle) = current_handle(ctx) else { return };
        let Ok(mut slot) = handle.try_lock() else { return };
        let state = &f.app.state;
        let Some(view) = slot.as_mut().filter(|v| v.seen == stamp && v.retryable(state)) else { return };
        // Retire before re-opening: this is a fresh explicit GET, never a
        // replay of the old one-use confirmation or its ambiguous SET.
        let recovery_row = view.restart_read(|| f.app.client.try_watch_account_email_options(state));
        drop(slot);
        if let Some(row) = recovery_row {
            let return_id = return_key(ctx);
            ctx.data_mut(|d| d.insert_temp(return_id, FocusReturn {
                scope: stamp.scope, row, after: ReturnAfter::Reload,
            }));
            focus_row(bp, OPEN);
        }
        ctx.request_repaint();
    })
}

fn review_action(stamp: Stamp, row: OptionRow, before: Snapshot, value: bool) -> Act {
    act(move |bp,f,ctx| {
        let expected=Face::Toggle { value:Some(value),enabled:true };
        if !action_current(bp,f,ctx,stamp,row.key,expected) { return; }
        let Some(handle)=current_handle(ctx) else { return };
        let Ok(mut slot)=handle.try_lock() else { return };
        let Some(view)=slot.as_mut().filter(|v| v.seen==stamp && v.review.is_none() && v.pending.is_none()) else { return };
        let State::Ready(now)=view.read(&f.app.state) else { return };
        let state=&f.app.state;
        if !same_snapshot(&before,&now,state) || display_value(&now,state,row.option)!=Some(value)
            || !reason(&now,state,row.option).is_empty() { return; }
        // Desired enabled is !value, hence desired opted_out is value.
        let target=value;
        view.review=Some(Review { row,target,before,opened:stamp.frame });
        view.notice=None;
        view.recovery_row=None;
        drop(slot);
        bp.settings.email_review_back=Some(Back{scope:stamp.scope,handle:Arc::downgrade(&handle)});
        focus_row(bp,CANCEL); // default cancel, never default write
        ctx.request_repaint();
    })
}
fn review_face(review: &Review, confirm: bool) -> Face {
    if confirm { Face::Confirm {option:review.row.option,target:review.target,opened:review.opened} }
    else { Face::Cancel {option:review.row.option,target:review.target,opened:review.opened} }
}
fn review_effect(stamp: Stamp, expected: Face, confirm: bool) -> Act {
    act(move |bp,f,ctx| {
        let key=if confirm{CONFIRM}else{CANCEL};
        if !action_current(bp,f,ctx,stamp,key,expected) { return; }
        let Some(handle)=current_handle(ctx) else{return};
        let Ok(mut slot)=handle.try_lock() else{return};
        let Some(view)=slot.as_mut().filter(|v|v.seen==stamp && v.pending.is_none())else{return};
        let Some(review)=view.review.as_ref().filter(|r|review_face(r,confirm)==expected && r.opened<stamp.frame).cloned()else{return};
        // Consume the review first. There is no resend path if admission
        // fails, the receipt closes or Steam cannot confirm the change.
        view.review=None;
        bp.settings.email_review_back=None;
        if confirm {
            let state=&f.app.state;
            let current=matches!(view.read(state),State::Ready(now) if same_snapshot(&review.before,&now,state));
            let reply=current.then(||review.before.confirm_change(state,review.row.option,review.target)).flatten()
                .and_then(|confirmed|f.app.client.try_set_account_email_option_confirmed(state,confirmed));
            if let Some(receiver)=reply {
                view.pending=Some(Pending{row:review.row,target:review.target,receiver});
                view.confirmed=None;
                view.notice=None;
            } else {
                view.fail(review.row, Error::NotCurrent);
            }
        }
        if !confirm {
            view.discard = Some(ReviewDiscard { stamp, row: review.row, focus: bp.focus.current });
        }
        drop(slot);
        let return_id=return_key(ctx);
        ctx.data_mut(|d| {
            if confirm {d.insert_temp(return_id,FocusReturn{scope:stamp.scope,row:review.row,after:ReturnAfter::Write});}
            else {d.remove::<FocusReturn>(return_id);}
        });
        if confirm { focus_row(bp, OPEN); }
        else {
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
        ctx.request_repaint();
    })
}

pub(super) fn append(rows:&mut Vec<Row>,bp:&mut BigPicture,f:&Frame,ctx:&egui::Context) {
    let Some(stamp)=scope_for(bp,f,ctx) else {
        retire(ctx); clear_proof(ctx);
        let reason=if f.app.state.phase!=client::state::Phase::LoggedIn || !f.app.state.online() {
            t!("Sign in online to view account email preferences.")
        } else {t!("Email preferences are currently unavailable.")};
        rows.push(Row::Info{label:t!("Email preferences").into(),value:reason.into()});
        return;
    };
    register_retirement(ctx);
    let starting_rows=rows.len();
    let mut plan=Plan{stamp,rows:Vec::new(),read:None,passive_failure:None};
    let mut handle=current_handle(ctx);
    if handle.as_ref().is_some_and(|h|h.try_lock().ok().and_then(|slot|slot.as_ref().map(|v|v.seen.continues(stamp)))!=Some(true)) {
        retire(ctx);clear_proof(ctx);handle=None;
    }
    if let Some(handle)=handle {
        if let Ok(mut slot)=handle.try_lock() {
            if let Some(view)=slot.as_mut() {
                push_button(rows,&mut plan,OPEN,t!("Close email preferences").into(),Face::Close,close_action(stamp));
                view.poll(&f.app.state);
                let state=&f.app.state;
                let read=view.read(state);
                plan.read=Some((&read).into());
                // Retire old review authority before computing Retry and
                // option faces, then focus from the same projection.
                if let Some(review) = view.review.as_ref() {
                    let owns_focus = review_owns_focus(review.row, bp.focus.current);
                    let still_current = matches!(&read, State::Ready(now) if same_snapshot(&review.before, now, state));
                    if !still_current || !owns_focus {
                        if owns_focus {
                            view.discard = Some(ReviewDiscard { stamp, row: review.row, focus: bp.focus.current });
                        }
                        view.review = None;
                        bp.settings.email_review_back = None;
                    }
                }
                let retry = view.review.is_none() && view.pending.is_none() && matches!(&read, State::Unavailable(_));
                if !ctx.will_discard() && ctx.current_pass_index() == 0
                    && let Some(discard) = view.discard.take()
                {
                    let row_enabled = matches!(&read, State::Ready(snapshot)
                        if view.review.is_none() && view.pending.is_none()
                            && display_value(snapshot, state, discard.row.option).is_some()
                            && reason(snapshot, state, discard.row.option).is_empty());
                    if let Some(key) = discard.destination(stamp, bp.focus.current, row_enabled, retry) {
                        if key == RETRY { view.recovery_row = Some(discard.row); }
                        focus_row(bp, key);
                    }
                }
                if let State::Unavailable(error) = &read
                    && view.failed.is_none() && view.pending.is_none() && view.review.is_none() {
                    plan.passive_failure = Some(*error);
                }
                view.observe_display(stamp, &read, state);
                if let State::Ready(snapshot) = &read
                    && let Some(row) = OPTIONS.into_iter().find(|row| {
                        bp.focus.current == Some(Id::unique(("bp-set-row", NOTIFICATIONS, row.key)))
                            && display_value(snapshot, state, row.option).is_some()
                    })
                {
                    // A later read failure can explain the last category
                    // this visitor actually reached, even without a write.
                    view.recovery_row = Some(row);
                }
                if let State::Unavailable(error) = &read {
                    // Matrix glyphs do not carry disabled toggle notes. A
                    // single passive status stays visible beside recovery.
                    rows.push(view.failure_readout(stamp, std::time::Instant::now(), *error));
                }
                if retry {
                    // Ensure the explicitly revealed Retry itself conveys why
                    // even when its neighbouring status card is still clipped.
                    let label = plan.passive_failure.map_or_else(|| t!("Try again").to_owned(),
                        |error| format!("{} · {}", t!("Try again"), error_text(error)));
                    push_button(rows, &mut plan, RETRY, label, Face::Retry, retry_action(stamp));
                } else if bp.focus.current == Some(Id::unique(("bp-set-row", NOTIFICATIONS, RETRY))) {
                    focus_row(bp, OPEN);
                }
                for (index, row) in OPTIONS.into_iter().enumerate() {
                    let (value, mut note, snapshot)=match &read {
                        State::Ready(snapshot) => (display_value(snapshot,state,row.option),
                            reason(snapshot,state,row.option),Some(snapshot)),
                        State::Loading => (None,t!("Loading email preferences from Steam."),None),
                        State::Applying => (None,t!("Waiting for Steam to confirm this change."),None),
                        State::Unavailable(error) => (None,error_text(*error),None),
                    };
                    let enabled=value.is_some() && note.is_empty() && view.review.is_none() && view.pending.is_none();
                    if note.is_empty() && view.review.is_some() { note=t!("Finish the email preference review first."); }
                    if let Some(message) = view.notice_text(row.option, &read, state) {
                        note = message;
                    }
                    let history = (!matches!(&read, State::Ready(_))).then(|| {
                        view.last_confirmed.as_ref()?.value(stamp, std::time::Instant::now(), index)
                    }).flatten();
                    // Historical values are only labelled context. Unknown
                    // still paints as unknown, with no enabled control.
                    let note_with_history = history.map(|last| format!("{} {}: {}", note, t!("Last confirmed"),
                        if last { t!("On") } else { t!("Off") }));
                    let note = note_with_history.as_deref().unwrap_or(note);
                    let action=match (enabled,value,snapshot) {
                        (true,Some(value),Some(snapshot))=>review_action(stamp,row,snapshot.clone(),value),
                        _=>act(|_,_,_|{})
                    };
                    plan.rows.push((row.key,Face::Toggle{value,enabled}));
                    rows.push(toggle_enabled(row.key,(row.label)(),note,value.unwrap_or(false),enabled,action));
                    if let Some(review)=view.review.as_ref().filter(|r|r.row.option==row.option) {
                        let cancel=review_face(review,false);
                        let confirm=review_face(review,true);
                        push_button(rows,&mut plan,CANCEL,t!("Cancel").into(),cancel,review_effect(stamp,cancel,false));
                        let label=format!("{}: {} — {}",t!("Confirm"),(row.label)(),if review.target{t!("Off")}else{t!("On")});
                        push_button(rows,&mut plan,CONFIRM,label,confirm,review_effect(stamp,confirm,true));
                    }
                }
                drop(slot);
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
    } else {
        push_button(rows,&mut plan,OPEN,t!("Email preferences").into(),Face::Open,open_action(stamp));
    }
    if rows.len()==starting_rows {
        rows.push(Row::Info{label:t!("Email preferences").into(),value:t!("Email preferences are currently unavailable.").into()});
    }
    let key=plan_key(ctx);
    ctx.data_mut(|d|d.insert_temp(key,plan));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    #[test]
    fn w52_email_ui_fourteen_unique_public_rows_and_inverted_effective_values() {
        let mut keys=std::collections::HashSet::new();
        assert_eq!(OPTIONS.len(),14);
        for row in OPTIONS {assert!(keys.insert(row.key));assert!(owns(row.key));}
        assert_eq!(shown_value(EmailOption::AllMarketing,Some(false),None,None),Some(true));
        assert_eq!(shown_value(EmailOption::AllMarketing,Some(true),None,None),Some(false));
        let row=EmailOption::WishlistSales;
        assert_eq!(shown_value(row,Some(false),Some(true),Some(false)),Some(false));
        assert_eq!(shown_value(row,Some(false),Some(false),Some(true)),Some(true));
        assert_eq!(shown_value(row,Some(true),Some(false),Some(false)),Some(false));
        assert_eq!(shown_value(row,Some(true),None,Some(false)),None);
        assert_eq!(shown_value(row,None,Some(false),None),None);
    }
    fn stamp() -> Stamp { Stamp{scope:Scope{owner:7,login:3,connection:9,visit:11,viewport:egui::ViewportId::ROOT},frame:20,pass:21} }
    #[test]
    fn w52_email_contact_cannot_move_to_new_readback_or_review() {
        let s = stamp();
        let input = |f| pointer_face(s, CONFIRM, f);
        let original = Face::Confirm { option: EmailOption::WishlistSales, target: true, opened: 9 };
        assert_eq!(input(original), input(original));
        assert_ne!(input(original), input(Face::Confirm { option: EmailOption::WishlistSales, target: false, opened: 9 }));
        assert_ne!(input(original), input(Face::Confirm { option: EmailOption::SeasonalPromo, target: true, opened: 10 }));
        assert_ne!(input(original), pointer_face(Stamp { scope: Scope { connection: s.scope.connection + 1,
            ..s.scope }, ..s }, CONFIRM, original));
        assert_ne!(input(Face::Toggle { value: Some(false), enabled: true }),
            input(Face::Toggle { value: Some(true), enabled: true }));
    }

    #[test]
    fn w52_email_matrix_focus_return_is_same_visit_and_waiting_target_only() {
        let s=stamp();
        let intent=FocusReturn{scope:s.scope,row:OPTIONS[2],after:ReturnAfter::Write};
        let waiting=Id::unique(("bp-set-row",NOTIFICATIONS,OPEN));
        assert!(return_owned(intent,s,Some(waiting)));
        assert!(!return_owned(intent,s,Some(Id::new("different-focus"))));
        assert!(!return_owned(intent,s,None));
        assert!(!return_owned(intent,Stamp{scope:Scope{visit:s.scope.visit+1,..s.scope},..s},Some(waiting)));
        assert!(!return_owned(intent,Stamp{scope:Scope{connection:s.scope.connection+1,..s.scope},..s},Some(waiting)));
    }

    #[test]
    fn w52_email_matrix_uses_current_plan_and_global_opt_out_without_changing_row_value() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let global=option_key(EmailOption::AllMarketing).unwrap();
        let optional=option_key(EmailOption::SeasonalPromo).unwrap();
        for global_on in [Some(true),Some(false),None] {
            let mut out=ctx.run_ui(Default::default(),|ui|{
                let ctx=ui.ctx();
                let mut s=stamp();
                s.scope.viewport=ctx.viewport_id();
                s.frame=ctx.cumulative_frame_nr();s.pass=ctx.cumulative_pass_nr();
                let key=plan_key(ctx);
                ctx.data_mut(|d|d.insert_temp(key,Plan{stamp:s,read:Some(ReadFace::Ready),passive_failure:None,rows:vec![
                    (global,Face::Toggle{value:global_on,enabled:global_on.is_some()}),
                    (optional,Face::Toggle{value:Some(true),enabled:global_on==Some(true)}),
                ]}));
                assert_eq!(matrix_value(ctx,optional),global_on.filter(|on|*on).map(|_|true));
                assert_eq!(matrix_value(ctx,global),global_on);
                assert!(matches!(face(ctx,optional),Some(Face::Toggle{value:Some(true),..})),
                    "masking does not rewrite retained provider value");
                assert!(matrix_value(ctx,option_key(EmailOption::WishlistSales).unwrap()).is_none());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_matrix_touch_at_150_requires_the_original_category_control_and_bounds() {
        let s=stamp();
        let slot=egui::vec2(60.0,44.0)*1.5;
        let rect=egui::Rect::from_min_size(egui::pos2(400.0,110.0),slot);
        let hit=HitProof{key:option_key(EmailOption::WishlistSales).unwrap(),
            face:Face::Toggle{value:Some(true),enabled:true},rect};
        let prior=Painted{stamp:s,visible:true,visible_keys:vec![hit.key],hits:vec![hit]};
        let next=Stamp{frame:s.frame+1,pass:s.pass+1,..s};
        assert!(stable_hit(Some(&prior),next,hit));
        // Same position but a new subsection's cell; same option but a
        // changed row/column; or a newly masked/disabled option.
        assert!(!stable_hit(Some(&prior),next,HitProof{key:option_key(EmailOption::SeasonalPromo).unwrap(),..hit}));
        for shift in [egui::vec2(slot.x,0.0),egui::vec2(0.0,slot.y)] {
            assert!(!stable_hit(Some(&prior),next,HitProof{rect:rect.translate(shift),..hit}));
        }
        assert!(!stable_hit(Some(&prior),next,HitProof{face:Face::Toggle{value:None,enabled:false},..hit}));
        assert_eq!(geometry(rect,rect.translate(egui::vec2(0.0,1.0))),(true,false));
    }

    #[test]
    fn m43c_email_discard_focus_follows_current_readback_and_never_another_visit() {
        let s = stamp();
        for (i, row) in OPTIONS.into_iter().enumerate() {
            let focus = Some(row_id(if i % 2 == 0 { CANCEL } else { CONFIRM }));
            let discard = ReviewDiscard { stamp: s, row, focus };
            let next = Stamp { frame: s.frame + 1, pass: s.pass + 1, ..s };
            assert_eq!(discard.destination(next, focus, true, false), Some(row.key),
                "cancel returns to the exact enabled option, including the last row");
            assert_eq!(discard.destination(next, focus, false, true), Some(RETRY),
                "readback failure selects read-only Retry, not the disabled option");
            assert_eq!(discard.destination(next, focus, false, false), Some(OPEN));
            assert_eq!(discard.destination(next, Some(row_id(OPEN)), true, false), None);
            assert_eq!(discard.destination(Stamp { frame: s.frame + 2, ..next }, focus, true, false), None);
            for scope in [Scope { owner: s.scope.owner + 1, ..s.scope },
                Scope { login: s.scope.login + 1, ..s.scope },
                Scope { connection: s.scope.connection + 1, ..s.scope },
                Scope { visit: s.scope.visit + 1, ..s.scope },
                Scope { viewport: egui::ViewportId::from_hash_of("other"), ..s.scope }]
            {
                assert_eq!(discard.destination(Stamp { scope, ..next }, focus, true, false), None);
            }
        }
    }

    #[test]
    fn w52_email_ui_painted_confirmation_requires_second_frame_same_scope_and_geometry() {
        let s=stamp();
        let rect=egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(300.0,50.0));
        let face=Face::Confirm{option:EmailOption::AllMarketing,target:true,opened:19};
        let hit=HitProof{key:CONFIRM,face,rect};
        let prior=Painted{stamp:s,visible:true,visible_keys:vec![CONFIRM],hits:vec![hit]};
        assert!(!stable_hit(Some(&prior),s,hit));
        let next=Stamp{frame:21,pass:22,..s};
        assert!(stable_hit(Some(&prior),next,hit));
        assert!(!stable_hit(Some(&prior),next,HitProof{rect:rect.translate(egui::vec2(0.0,1.0)),..hit}));
        assert!(!stable_hit(Some(&prior),next,HitProof{face:Face::Confirm{option:EmailOption::AllMarketing,target:false,opened:19},..hit}));
        for scope in [Scope{owner:8,..s.scope},Scope{connection:10,..s.scope},Scope{login:4,..s.scope},Scope{visit:12,..s.scope},
            Scope{viewport:egui::ViewportId::from_hash_of("other"),..s.scope}] {
            assert!(!stable_hit(Some(&prior),Stamp{scope,..next},hit));
            assert!(!s.continues(Stamp{scope,..next}));
        }
        assert!(!stable_hit(Some(&prior),Stamp{frame:22,..next},hit));
        assert_eq!(geometry(rect,rect),(true,true));
        assert_eq!(geometry(rect,rect.translate(egui::vec2(0.0,1.0))),(true,false));
        assert_eq!(geometry(rect,rect.translate(egui::vec2(0.0,60.0))),(false,false));
    }
    #[test]
    fn w52_email_ui_back_revokes_only_exact_review_and_late_receipt_has_no_new_owner() {
        let s=stamp();
        let mut review=Some("offline-review");
        assert_eq!(cancel_review(Scope{visit:12,..s.scope},s.scope,&mut review),None);
        assert_eq!(review,Some("offline-review"));
        assert_eq!(cancel_review(s.scope,s.scope,&mut review),Some("offline-review"));
        assert_eq!(cancel_review(s.scope,s.scope,&mut review),None);
        let (tx,rx)=oneshot::channel();
        let handle=Arc::new(Mutex::new(Some(View{seen:s,watch:None,review:None, discard:None,
            pending:Some(Pending{row:OPTIONS[0],target:true,receiver:rx}),notice:None,recovery_row:None,failed:None,confirmed:None,last_confirmed:None})));
        let ctx=egui::Context::default();
        let key=handle_key(&ctx);ctx.data_mut(|d|d.insert_temp(key,handle.clone()));
        retire(&ctx);
        assert!(handle.lock().unwrap().is_none());
        assert!(tx.send(Err(Error::WriteUnconfirmed)).is_err());
        assert!(current_handle(&ctx).is_none());
        let (tx,rx)=oneshot::channel();
        let mut new=View{seen:Stamp{scope:Scope{connection:10,..s.scope},..s},watch:None,review:None, discard:None,
            pending:Some(Pending{row:OPTIONS[0],target:true,receiver:rx}),notice:None,recovery_row:None,failed:None,confirmed:None,last_confirmed:None};
        drop(tx);
        new.poll(&client::State::default());
        assert!(new.pending.is_none()&&new.failed==Some(Error::WriteUnconfirmed)&&new.confirmed.is_none());
        assert_eq!(new.notice_text(EmailOption::AllMarketing, &new.read(&client::State::default()), &client::State::default()), Some(error_text(Error::WriteUnconfirmed)));
    }

    #[test]
    fn w52_m26l_email_history_is_readonly_and_retires_with_exact_scope_or_expiry() {
        let s = stamp();
        let now = std::time::Instant::now();
        let until = now + std::time::Duration::from_secs(1);
        let mut values = [None; OPTIONS.len()];
        values[0] = Some(true);
        values[2] = Some(false);
        let old = LastConfirmed { scope: s.scope, until, values };
        assert_eq!(old.value(s, now, 0), Some(true));
        assert_eq!(old.value(s, now, 2), Some(false));
        assert_eq!(old.value(s, now, 1), None);
        assert_eq!(old.value(s, until, 0), None);
        for scope in [Scope{owner:8,..s.scope},Scope{connection:10,..s.scope},Scope{login:4,..s.scope},
            Scope{visit:12,..s.scope},Scope{viewport:egui::ViewportId::from_hash_of("other"),..s.scope}] {
            assert_eq!(old.value(Stamp{scope,..s},now,0),None);
        }
        let mut view = View { seen:s, watch:None, review:None, discard:None, pending:None,
            notice:None, recovery_row:None, failed:None, confirmed:None, last_confirmed:Some(old) };
        let state = client::State::default();
        let (_tx,rx) = oneshot::channel();
        view.pending = Some(Pending{row:OPTIONS[0],target:false,receiver:rx});
        assert!(matches!(view.read(&state),State::Applying));
        assert!(!view.retryable(&state));
        view.pending = None;
        view.fail(OPTIONS[0], Error::WriteUnconfirmed);
        assert!(view.retryable(&state));
        assert!(matches!(view.read(&state),State::Unavailable(Error::WriteUnconfirmed)));
        view.observe_display(s,&State::Unavailable(Error::NotCurrent),&state);
        assert!(view.last_confirmed.is_none());
    }

    #[test]
    fn w53_email_failed_readback_reports_only_its_scoped_confirmed_value() {
        let s = stamp();
        let now = std::time::Instant::now();
        let until = now + std::time::Duration::from_secs(1);
        let (tx, rx) = oneshot::channel();
        let mut values = [None; OPTIONS.len()];
        values[2] = Some(false);
        let mut view = View {
            seen: s, watch: None, review:None, discard:None,
            pending: Some(Pending { row: OPTIONS[2], target: false, receiver: rx }),
            notice: None, recovery_row: None, failed: None, confirmed: None,
            last_confirmed: Some(LastConfirmed { scope: s.scope, until, values }),
        };
        let state = client::State::default();
        assert_eq!(ReadFace::from(&view.read(&state)), ReadFace::Waiting);
        assert!(tx.send(Err(Error::WriteUnconfirmed)).is_ok());
        view.poll(&state);
        assert!(view.retryable(&state));
        let value = |scope, time| match view.failure_readout(scope, time, Error::WriteUnconfirmed) {
            Row::Info { label, value } => {
                assert_eq!(label, (OPTIONS[2].label)());
                value
            }
            _ => panic!("failure is always read-only"),
        };
        let reason = error_text(Error::WriteUnconfirmed);
        assert_eq!(value(s, now), format!("{}\n{}: {}", reason, t!("Last confirmed"), t!("Off")));
        assert_eq!(value(s, until), reason);
        assert_eq!(value(Stamp { scope: Scope { visit: 12, ..s.scope }, ..s }, now), reason);
        assert_eq!(value(Stamp { scope: Scope { owner: 8, ..s.scope }, ..s }, now), reason);
    }

    #[test]
    fn m42h_email_receipt_retranslates_and_cannot_cross_retry_or_reopen() {
        let s = stamp();
        let state = client::State::default();
        let row = OPTIONS[2];
        let (tx, rx) = oneshot::channel();
        let mut view = View { seen: s, watch: None, review:None, discard:None,
            pending: Some(Pending { row, target: true, receiver: rx }), notice: None,
            recovery_row: None, failed: None, confirmed: None, last_confirmed: None };
        let error = Error::WriteUnconfirmed;
        crate::builtin::with_language(i18n::Lang::English, || {
            assert!(tx.send(Err(error)).is_ok());
            view.poll(&state);
            assert_eq!(view.notice_text(row.option, &view.read(&state), &state),
                Some("Steam has not confirmed this email preference change."));
        });
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(view.notice_text(row.option, &view.read(&state), &state),
                Some(error_text(error)));
            assert_ne!(error_text(error), "Steam has not confirmed this email preference change.");
            assert_eq!(view.notice_text(OPTIONS[1].option, &view.read(&state), &state), None);
            assert_eq!(view.notice_text(row.option, &State::Loading, &state), None);
            assert_eq!(view.notice_text(row.option, &State::Unavailable(Error::NotCurrent), &state), None);
        });

        let mut reads = 0;
        assert!(view.retryable(&state));
        assert_eq!(view.restart_read(|| { reads += 1; None }).map(|row| row.option), Some(row.option));
        assert_eq!(reads, 1);
        assert!(view.failed.is_none());
        assert_eq!(view.notice_text(row.option, &view.read(&state), &state), None);

        // Leaving drops the pending receiver, so a late old attempt cannot
        // update a reopened watch or attach to a newly painted confirmation.
        let (old_tx, old_rx) = oneshot::channel();
        view.pending = Some(Pending { row, target: true, receiver: old_rx });
        let ctx = egui::Context::default();
        let key = handle_key(&ctx);
        ctx.data_mut(|data| data.insert_temp(key, Arc::new(Mutex::new(Some(view)))));
        retire(&ctx);
        assert!(old_tx.send(Err(Error::ReadbackMismatch)).is_err());
        let fresh = Stamp { scope: Scope { visit: s.scope.visit + 1, ..s.scope }, ..s };
        let old_confirm = Face::Confirm { option: row.option, target: true, opened: s.frame };
        let next_confirm = Face::Confirm { option: row.option, target: true, opened: s.frame + 2 };
        assert_ne!(pointer_face(s, CONFIRM, old_confirm), pointer_face(fresh, CONFIRM, next_confirm));
        assert!(current_handle(&ctx).is_none());
    }

    #[test]
    fn w53_email_return_uses_only_same_attempt_and_current_pass_faces() {
        use ReturnDestination::{Focus, Stay, Wait};
        let s = stamp();
        let row = OPTIONS[2];
        let write = FocusReturn { scope: s.scope, row, after: ReturnAfter::Write };
        let retry = FocusReturn { after: ReturnAfter::Reload, ..write };
        let unavailable = Some(ReadFace::Unavailable);
        let ready = Some(ReadFace::Ready);
        let enabled = Some(Face::Toggle { value: Some(true), enabled: true });
        let unknown = Some(Face::Toggle { value: None, enabled: false });
        assert_eq!(return_destination(write, Some(ReadFace::Waiting), false, false, unknown, None), Wait);
        assert_eq!(return_destination(write, unavailable, false, true, unknown, Some(Face::Retry)), Focus(RETRY));
        assert_eq!(return_destination(write, unavailable, false, false, unknown, Some(Face::Retry)), Stay);
        assert_eq!(return_destination(retry, unavailable, false, true, unknown, None), Stay);
        assert_eq!(return_destination(write, ready, true, false, enabled, None), Focus(row.key));
        assert_eq!(return_destination(write, ready, false, true, enabled, None), Stay);
        assert_eq!(return_destination(retry, ready, false, true, enabled, None), Focus(row.key));
        assert_eq!(return_destination(retry, ready, false, true, unknown, None), Stay);
        assert_eq!(return_destination(retry, None, false, true, enabled, None), Stay);
        let reopen = FocusReturn { after: ReturnAfter::Reopen, ..write };
        let hit = HitProof { key: row.key, face: enabled.unwrap(), rect: egui::Rect::ZERO };
        assert_eq!(return_destination(reopen, ready, true, true, enabled, None), Stay);
        assert_eq!(reentry_destination(reopen, Some(ReadFace::Waiting), None, false), Wait);
        assert_eq!(reentry_destination(reopen, ready, Some(hit), false), Focus(row.key));
        assert_eq!(reentry_destination(reopen, ready, Some(hit), true), Stay);
        assert_eq!(reentry_destination(reopen, ready, None, false), Stay);
        assert_eq!(reentry_destination(reopen, unavailable, Some(hit), false), Stay);
        assert_eq!(reentry_destination(reopen, ready, Some(HitProof { face: unknown.unwrap(), ..hit }), false), Stay);
        assert_eq!(reentry_destination(retry, ready, Some(hit), false), Stay);
    }

    #[test]
    fn w53_email_passive_expiry_reveals_only_explicit_retry_on_current_painted_scope() {
        use crate::bigpicture::steam_ui::settings_paint;
        use egui::{Color32, FontId, Pos2, Rect, Vec2};
        let row = OPTIONS.into_iter().find(|r| r.option == EmailOption::WishlistSales).unwrap();
        let original = row_id(row.key);
        let retry = row_id(RETRY);
        let enabled = Face::Toggle { value: Some(true), enabled: true };
        let disabled = Face::Toggle { value: None, enabled: false };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.5] {
                    for wide in [true, false] {
                        for scenario in ["reveal", "partial", "other-account", "other-login", "other-visit",
                            "hidden", "loading", "deliberate", "moving", "late-move"] {
                            let ctx = egui::Context::default();
                            let mut textures = FrameTextures::default();
                            let root = Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 600.0));
                            let base = stamp().scope;
                            let mut run = |paint: &mut dyn FnMut(&mut egui::Ui)| {
                                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(root),
                                    ..egui::RawInput::default() }, |ui| paint(ui));
                                textures.finish(&mut out);
                            };
                            let stamp_at = |ui: &egui::Ui, scope| Stamp {
                                scope, frame: ui.ctx().cumulative_frame_nr(), pass: ui.ctx().cumulative_pass_nr(),
                            };
                            let card = Rect::from_min_size(Pos2::new(24.0, 290.0),
                                Vec2::new(if wide { 1080.0 } else { 169.0 }, 90.0 * scale));
                            let control = settings_paint::account_email_matrix_geometry(card, scale)
                                .map_or(card, |g| g.cells[0]);
                            let target = Rect::from_min_size(Pos2::new(24.0, 80.0), Vec2::new(card.width(), 90.0 * scale));
                            let mut first_receipt = false;
                            run(&mut |ui| {
                                register_retirement(ui.ctx());
                                let s = stamp_at(ui, base);
                                let id = handle_key(ui.ctx());
                                let handle = Arc::new(Mutex::new(Some(View { seen:s, watch:None, review:None, discard:None,
                                    pending:None, notice:None, recovery_row:Some(row), failed:None,
                                    confirmed:None,last_confirmed:None })));
                                ui.ctx().data_mut(|d|d.insert_temp(id,handle));
                                let plan = plan_key(ui.ctx());
                                ui.ctx().data_mut(|d| d.insert_temp(plan, Plan {
                                    stamp:s, rows:vec![(row.key, enabled)], read:Some(ReadFace::Ready), passive_failure:None,
                                }));
                                settings_paint::paint_account_notification_checkbox(ui.painter(), control, true,true,scale);
                                record_painted(s, ui.ctx(), HitProof {key:row.key,face:enabled,rect:control},root,true);
                                first_receipt = row_is_enabled(current_hit(ui.ctx(),s,row.key));
                            });
                            assert!(first_receipt);
                            let scope = Scope {
                                owner: if scenario=="other-account" {base.owner+1}else{base.owner},
                                login: if scenario=="other-login" {base.login+1}else{base.login},
                                visit: if scenario=="other-visit" {base.visit+1}else{base.visit}, ..base
                            };
                            let expired_plan = |s| Plan { stamp:s, rows:vec![(row.key,disabled),(RETRY,Face::Retry)],
                                read:if scenario=="loading"{Some(ReadFace::Waiting)}else{Some(ReadFace::Unavailable)},
                                passive_failure:if scenario=="loading"{None}else{Some(Error::StaleSnapshot)} };
                            let mut outcome = None;
                            let mut reason_seen = false;
                            run(&mut |ui| {
                                let s = stamp_at(ui,scope);
                                let plan = plan_key(ui.ctx());
                                let projected = expired_plan(s);
                                let reason = passive_reason_for_plan(&projected,row.key);
                                assert_eq!(passive_reason_for_plan(&projected,OPTIONS[0].key),None);
                                ui.ctx().data_mut(|d| d.insert_temp(plan,projected));
                                prepare_passive_retry(ui.ctx(),s,Some(original),scenario=="deliberate",scenario!="moving");
                                if let Some(reason) = reason.filter(|_|scenario!="hidden") {
                                    let (inset,g) = button_layout(ui.painter(),reason,FontId::proportional(16.0*scale),
                                        Color32::WHITE,card.width(),scale);
                                    ui.painter().galley(card.min+Vec2::new(inset,0.0),g.clone(),Color32::WHITE);
                                    reason_seen = g.job.text == error_text(Error::StaleSnapshot) && !g.elided;
                                }
                                if scenario!="hidden" {
                                    settings_paint::paint_account_notification_checkbox(ui.painter(),control,false,false,scale);
                                    let clip = if scenario=="partial" {
                                        root.intersect(Rect::from_min_max(Pos2::new(0.0,control.top()+1.0),root.max))
                                    } else {root};
                                    record_painted(s,ui.ctx(),HitProof{key:row.key,face:disabled,rect:control},clip,true);
                                }
                                outcome = passive_retry_landing(ui.ctx(),s,Some(original),false);
                            });
                            assert_eq!(reason_seen,scenario!="loading" && scenario!="hidden");
                            let revealed = matches!(scenario,"reveal"|"late-move");
                            assert_eq!(matches!(outcome,Some(ReentryAnchor::Reveal(id)) if id==retry),revealed);
                            let mut landed = None;
                            let mut stable = false;
                            run(&mut |ui| {
                                let s = stamp_at(ui,scope);
                                let plan=plan_key(ui.ctx());
                                ui.ctx().data_mut(|d|d.insert_temp(plan,expired_plan(s)));
                                prepare_passive_retry(ui.ctx(),s,Some(original),scenario=="late-move",false);
                                let label=format!("{} · {}",t!("Try again"),error_text(Error::StaleSnapshot));
                                let (inset,g)=button_layout(ui.painter(),&label,FontId::proportional(16.0*scale),
                                    Color32::WHITE,target.width(),scale);
                                ui.painter().galley(target.min+Vec2::new(inset,0.0),g,Color32::WHITE);
                                stable=record_painted(s,ui.ctx(),HitProof{key:RETRY,face:Face::Retry,rect:target},root,true);
                                landed=passive_retry_landing(ui.ctx(),s,Some(original),false);
                            });
                            assert!(!stable, "first full retry paint cannot activate");
                            assert_eq!(matches!(landed,Some(ReentryAnchor::Focus(id)) if id==retry),scenario=="reveal");
                            // Neither transition nor first paint issues a GET.
                            let mut reads = 0;
                            if scenario=="reveal" {
                                let mut eligible=false;
                                run(&mut |ui| {
                                    let s=stamp_at(ui,scope);
                                    let plan=plan_key(ui.ctx());
                                    ui.ctx().data_mut(|d|d.insert_temp(plan,expired_plan(s)));
                                    eligible=record_painted(s,ui.ctx(),HitProof{key:RETRY,face:Face::Retry,rect:target},root,true);
                                });
                                assert!(eligible);
                                // Explicit synthetic activation at the existing retry
                                // Act boundary; inject the read opener, no service.
                                let handle=current_handle(&ctx).unwrap();
                                let mut slot=handle.lock().unwrap();
                                let view=slot.as_mut().unwrap();
                                assert!(view.retryable(&client::State::default()));
                                let recovered=view.restart_read(||{reads+=1;None});
                                assert_eq!(recovered.map(|r|r.key),Some(row.key));
                                let s=stamp();
                                let pending=FocusReturn {scope:s.scope,row,after:ReturnAfter::Reload};
                                assert_eq!(return_destination(pending,Some(ReadFace::Ready),false,true,Some(enabled),None),
                                    ReturnDestination::Focus(row.key));
                                assert_eq!(return_destination(pending,Some(ReadFace::Ready),false,true,Some(disabled),None),
                                    ReturnDestination::Stay);
                            }
                            assert_eq!(reads,if scenario=="reveal"{1}else{0});
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w53_native_email_lane_reentry_requires_explicit_open_and_restores_same_cell() {
        use crate::bigpicture::steam_ui::settings_paint;
        use egui::{Color32, FontId, Pos2, Rect, Vec2};
        let row = OPTIONS.into_iter().find(|row| row.option == EmailOption::WishlistSales).unwrap();
        let enabled = Face::Toggle { value: Some(true), enabled: true };
        let label_pairs = [
            ("Préférences e-mail", "Réductions sur les articles de ma liste de souhaits"),
            ("电子邮件偏好", "愿望单中的游戏打折时"),
        ];
        for (open_label, label) in label_pairs {
            for scale in [1.0, 1.5] {
                for wide in [true, false] {
                    for scenario in ["restore", "clipped", "account-change", "moved"] {
                        let ctx = egui::Context::default();
                        let mut textures = FrameTextures::default();
                        let root = Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 600.0));
                        let start = stamp().scope;
                        let mut frame = |paint: &mut dyn FnMut(&mut egui::Ui)| {
                            let mut out = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(root), ..egui::RawInput::default()
                            }, |ui| paint(ui));
                            textures.finish(&mut out);
                        };
                        let make_stamp = |ui: &egui::Ui, scope: Scope| Stamp {
                            scope,
                            frame: ui.ctx().cumulative_frame_nr(),
                            pass: ui.ctx().cumulative_pass_nr(),
                        };
                        let r = Rect::from_min_size(Pos2::new(24.0, 92.0),
                            Vec2::new(if wide { 1080.0 } else { 169.0 }, 90.0 * scale));
                        let mut actual_matrix = None;
                        let mut original_visible = false;
                        frame(&mut |ui| {
                            register_retirement(ui.ctx());
                            let stamp = make_stamp(ui, start);
                            let matrix = settings_paint::account_email_matrix_geometry(r, scale);
                            actual_matrix = Some(matrix.is_some());
                            let control = matrix.map_or(r, |matrix| matrix.cells[0]);
                            let label_rect = matrix.map_or(r, |matrix| matrix.label);
                            let font = FontId::proportional(16.0 * scale);
                            let galley = ui.painter().layout(label.to_owned(), font, Color32::WHITE, label_rect.width());
                            ui.painter().galley(label_rect.min, galley, Color32::WHITE);
                            settings_paint::paint_account_notification_checkbox(ui.painter(), control, true, true, scale);
                            record_painted(stamp, ui.ctx(), HitProof { key: row.key, face: enabled, rect: control }, root, true);
                            original_visible = row_is_enabled(current_hit(ui.ctx(), stamp, row.key));
                            if original_visible {
                                let id = bookmark_key(ui.ctx());
                                ui.ctx().data_mut(|data| data.insert_temp(id, ReentryBookmark {
                                    scope: stamp.scope, row, departed: false,
                                }));
                            }
                        });
                        assert_eq!(actual_matrix, Some(wide));
                        assert!(original_visible);
                        // The intervening screen paints neither an Open action
                        // nor a cell; the real end-pass hook marks departure.
                        frame(&mut |ui| { ui.label("Settings"); });
                        let id = bookmark_key(&ctx);
                        assert!(ctx.data(|data| data.get_temp::<ReentryBookmark>(id)).is_some_and(|bookmark| bookmark.departed));

                        let next_scope = Scope {
                            owner: if scenario == "account-change" { start.owner + 1 } else { start.owner },
                            visit: start.visit + 1,
                            ..start
                        };
                        let mut anchor = None;
                        let mut ready_before_open = None;
                        frame(&mut |ui| {
                            let stamp = make_stamp(ui, next_scope);
                            let (inset, galley) = button_layout(ui.painter(), open_label,
                                FontId::proportional(16.0 * scale), Color32::WHITE, r.width(), scale);
                            ui.painter().galley(r.min + Vec2::new(inset, 0.0), galley, Color32::WHITE);
                            record_painted(stamp, ui.ctx(), HitProof { key: OPEN, face: Face::Open, rect: r }, root, true);
                            anchor = match arm_reentry_bookmark(ui.ctx(), stamp, None, true, false) {
                                Some(ReentryAnchor::Focus(id)) => Some(id),
                                _ => None,
                            };
                            ready_before_open = current_hit(ui.ctx(), stamp, row.key);
                        });
                        assert!(ready_before_open.is_none());
                        assert_eq!(anchor, (scenario != "account-change").then_some(row_id(OPEN)));
                        let hint = return_key(&ctx);
                        assert!(ctx.data(|data| data.get_temp::<FocusReturn>(hint)).is_none(),
                            "entry alone does not create a watch or return hint");

                        let mut opened = false;
                        let mut returned = ReturnDestination::Stay;
                        frame(&mut |ui| {
                            let stamp = make_stamp(ui, next_scope);
                            // Inject an explicit activation at the native Open
                            // boundary. The actor fixture verifies wire-call counts.
                            let current = if scenario == "moved" { Some(row_id("delivery")) } else { anchor };
                            let Some(arm) = take_reentry_arm(ui.ctx(), stamp, current) else { return; };
                            opened = true;
                            let pending = FocusReturn { scope: arm.scope, row: arm.row, after: ReturnAfter::Reopen };
                            let control = settings_paint::account_email_matrix_geometry(r, scale)
                                .map_or(r, |matrix| matrix.cells[0]);
                            let clip = if scenario == "clipped" { root.intersect(Rect::from_min_max(
                                Pos2::new(0.0, control.top() + 5.0), root.max)) } else { root };
                            let painter = ui.painter().with_clip_rect(clip);
                            settings_paint::paint_account_notification_checkbox(&painter, control, true, true, scale);
                            record_painted(stamp, ui.ctx(), HitProof { key: row.key, face: enabled, rect: control }, clip, true);
                            returned = reentry_destination(pending, Some(ReadFace::Ready),
                                current_hit(ui.ctx(), stamp, row.key), false);
                        });
                        assert_eq!(opened, matches!(scenario, "restore" | "clipped"));
                        assert_eq!(returned, if scenario == "restore" { ReturnDestination::Focus(row.key) }
                            else { ReturnDestination::Stay });
                    }
                }
            }
        }
    }

    #[test]
    fn w52_email_ui_full_confirm_label_wraps_within_narrow_scaled_native_button() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut output=ctx.run_ui(Default::default(),|ui|{
            let text="Confirmar: Mensajes y novedades de desarrolladores que sigues, contenido nuevo disponible — Desactivado";
            for width in [360.0,660.0] {for scale in [1.0,1.25,1.5] {
                let (inset,galley)=button_layout(ui.painter(),text,egui::FontId::proportional(16.0*scale),
                    egui::Color32::WHITE,width,scale);
                assert!(galley.rows.len()>1);
                assert!(galley.size().x+inset<width);
                assert_eq!(galley.job.text,text);
                assert!(!galley.elided);
            }}
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_email_ui_end_pass_retires_unpainted_unique_handle_even_if_retained() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut hold=None;
        let mut output=ctx.run_ui(Default::default(),|ui| {
            let ctx=ui.ctx();register_retirement(ctx);
            let mut s=stamp();s.scope.viewport=ctx.viewport_id();s.frame=ctx.cumulative_frame_nr();s.pass=ctx.cumulative_pass_nr();
            let handle=Arc::new(Mutex::new(Some(View{seen:s,watch:None,review:None, discard:None,pending:None,notice:None,recovery_row:None,failed:None,confirmed:None,last_confirmed:None})));
            let key=handle_key(ctx);let book=book_key(ctx);
            ctx.data_mut(|d|{d.insert_temp(key,handle.clone());d.insert_temp(book,PaintBook{prior:None,current:Some(Painted{stamp:s,visible:true,visible_keys:vec![OPEN],hits:vec![]})});});
            hold=Some(handle);
        });
        textures.finish(&mut output);
        assert!(current_handle(&ctx).is_some());
        let mut output=ctx.run_ui(Default::default(),|_|{});
        textures.finish(&mut output);
        assert!(current_handle(&ctx).is_none());assert!(hold.unwrap().lock().unwrap().is_none());
    }

    #[test]
    fn w53_m48p_bottom_matrix_scope_failure_and_partial_readback() {
        use crate::bigpicture::steam_ui::settings_paint;
        use egui::{Color32, FontId, Pos2, Rect, Vec2};
        let bottom = OPTIONS[OPTIONS.len()-1];
        let global = OPTIONS[0];
        let source = row_id(bottom.key);
        let was = Face::Toggle { value: Some(true), enabled: true };
        let missing = Face::Toggle { value: None, enabled: false };
        for dpr in [1.0, 1.42, 1.5] {
            for scenario in ["same-source", "new-connection", "new-login", "new-visit", "scrolled-off", "user-moved"] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let base = stamp().scope;
                let clip = Rect::from_min_max(Pos2::new(12.0,16.0),Pos2::new(438.0,348.0));
                let scale = dpr;
                let row = Rect::from_min_max(Pos2::new(clip.left()+4.0,clip.bottom()-50.0*scale),clip.max);
                let geom = settings_paint::account_email_matrix_geometry(row,scale).unwrap();
                let last = geom.cells[0];
                assert!(geom.cells[1..].iter().all(|cell| !cell.intersects(last)));
                let retry_rect = last.translate(Vec2::new(0.0,-52.0));
                let mut run = |paint: &mut dyn FnMut(&egui::Ui, Stamp)| {
                    let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO,Vec2::new(470.0,380.0))),
                        ..egui::RawInput::default() };
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(dpr);
                    let mut out = ctx.run_ui(input, |ui| {
                        let s=Stamp{scope:base,frame:ui.ctx().cumulative_frame_nr(),pass:ui.ctx().cumulative_pass_nr()};
                        paint(ui,s);
                    });
                    textures.finish(&mut out);
                };
                let draw = |ui: &egui::Ui,s:Stamp,key:&'static str,face:Face,rect:Rect,clip:Rect| {
                    let painter=ui.painter().with_clip_rect(clip);
                    if let Face::Toggle { value, enabled } = face {
                        let ink = settings_paint::paint_account_notification_checkbox(&painter,rect,value == Some(true),enabled,scale);
                        assert!(rect.contains_rect(ink));
                    } else {
                        painter.rect_filled(rect,2.0,Color32::DARK_GRAY);
                        painter.text(rect.center(),egui::Align2::CENTER_CENTER,"Retry",FontId::proportional(12.0),Color32::WHITE);
                    }
                    record_painted(s,ui.ctx(),HitProof{key,face,rect},clip,true)
                };
                for seen in [false,true] {
                    run(&mut |ui,s| {
                        let ctx=ui.ctx();
                        assert!((ctx.pixels_per_point()-dpr).abs()<0.001);
                        register_retirement(ctx);
                        if !seen {
                            let handle=Arc::new(Mutex::new(Some(View{seen:s,watch:None,review:None,
                                discard:None,pending:None,notice:None,recovery_row:None,
                                failed:None,confirmed:None,last_confirmed:None})));
                            let id=handle_key(ctx);
                            ctx.data_mut(|d|d.insert_temp(id,handle));
                        }
                        let plan=plan_key(ctx);
                        ctx.data_mut(|d|d.insert_temp(plan,Plan{stamp:s,rows:vec![(global.key,was),(bottom.key,was)],
                            read:Some(ReadFace::Ready),passive_failure:None}));
                        assert_eq!(matrix_value(ctx,bottom.key),Some(true));
                        assert_eq!(matrix_value(ctx,OPTIONS[OPTIONS.len()-2].key),None);
                        assert_eq!(draw(ui,s,bottom.key,was,last,clip),seen);
                    });
                }
                let new_scope=Scope{
                    connection:base.connection+(scenario=="new-connection") as u64,
                    login:base.login+(scenario=="new-login") as u64,
                    visit:base.visit+(scenario=="new-visit") as u64,..base
                };
                let unchanged=new_scope==base;
                let expected_retry=scenario=="same-source";
                let focus=Some(if scenario=="user-moved"{Id::unique("other-user-focus")}else{source});
                let failed=|s|Plan{stamp:s,rows:vec![(global.key,missing),(bottom.key,missing),(RETRY,Face::Retry)],
                    read:Some(ReadFace::Unavailable),passive_failure:Some(Error::ReadUnavailable)};
                run(&mut |ui,s| {
                    let ctx=ui.ctx();
                    let current=Stamp{scope:new_scope,..s};
                    let plan=plan_key(ctx);
                    ctx.data_mut(|d|d.insert_temp(plan,failed(current)));
                    assert_eq!(matrix_value(ctx,bottom.key),None);
                    assert_eq!(matrix_value(ctx,global.key),None);
                    prepare_passive_retry(ctx,current,focus,scenario=="user-moved",true);
                    let cut=if scenario=="scrolled-off"{last.translate(Vec2::new(0.0,12.0))}else{last};
                    assert!(!draw(ui,current,bottom.key,missing,cut,clip));
                    assert_eq!(current_hit(ctx,current,bottom.key).is_some(),scenario!="scrolled-off");
                    assert_ne!(pointer_face(current,bottom.key,missing),pointer_face(s,bottom.key,was));
                    if !unchanged {
                        let stale=FocusReturn{scope:base,row:bottom,after:ReturnAfter::Write};
                        assert!(!return_owned(stale,current,Some(row_id(OPEN))));
                        assert_ne!(pointer_face(current,bottom.key,was),pointer_face(s,bottom.key,was));
                    }
                    assert_eq!(matches!(passive_retry_landing(ctx,current,focus,false),
                        Some(ReentryAnchor::Reveal(id)) if id==row_id(RETRY)),expected_retry);
                });
                for second in [false,true] {
                    run(&mut |ui,s| {
                        let ctx=ui.ctx();
                        let current=Stamp{scope:new_scope,..s};
                        let plan=plan_key(ctx);
                        ctx.data_mut(|d|d.insert_temp(plan,failed(current)));
                        prepare_passive_retry(ctx,current,focus,false,false);
                        assert_eq!(draw(ui,current,RETRY,Face::Retry,retry_rect,clip),second);
                        assert_eq!(matches!(passive_retry_landing(ctx,current,focus,false),
                            Some(ReentryAnchor::Focus(id)) if id==row_id(RETRY)),expected_retry&&!second);
                    });
                }
                run(&mut |ui,s| {
                    let ctx=ui.ctx();
                    let current=Stamp{scope:new_scope,..s};
                    let plan=plan_key(ctx);
                    ctx.data_mut(|d|d.insert_temp(plan,Plan{stamp:current,rows:vec![(global.key,was),(bottom.key,missing)],
                        read:Some(ReadFace::Ready),passive_failure:None}));
                    assert_eq!(matrix_value(ctx,bottom.key),None);
                    assert_eq!(matrix_value(ctx,global.key),Some(true));
                    assert_eq!(shown_value(bottom.option,Some(false),None,Some(true)),None);
                    let intent=FocusReturn{scope:base,row:bottom,after:ReturnAfter::Reload};
                    assert_eq!(return_destination(intent,Some(ReadFace::Ready),false,unchanged,face(ctx,bottom.key),None),
                        ReturnDestination::Stay);
                });
                run(&mut |ui,s| {
                    let ctx=ui.ctx();
                    let current=Stamp{scope:new_scope,..s};
                    let plan=plan_key(ctx);
                    let resumed=Face::Toggle{value:Some(false),enabled:true};
                    ctx.data_mut(|d|d.insert_temp(plan,Plan{stamp:current,rows:vec![(global.key,was),(bottom.key,resumed)],
                        read:Some(ReadFace::Ready),passive_failure:None}));
                    assert!(!draw(ui,current,bottom.key,resumed,last,clip));
                    let waiting = Some(row_id(OPEN));
                    let intent=FocusReturn{scope:base,row:bottom,after:ReturnAfter::Reload};
                    let restored=return_owned(intent,current,waiting)
                        && return_destination(intent,Some(ReadFace::Ready),false,true,face(ctx,bottom.key),None)
                            == ReturnDestination::Focus(bottom.key);
                    assert_eq!(restored,unchanged);
                    assert_eq!(matrix_value(ctx,bottom.key),Some(false));
                    assert_eq!(matrix_value(ctx,OPTIONS[OPTIONS.len()-2].key),None);
                });
            }
        }
    }

    #[test]
    fn m53z_email_rapid_opposite_review_then_account_switch_retires_both_replies() {
        // The actor is not contacted. This exercises the actual watch-owner,
        // paint proof, pending read and failure/retirement paths with synthetic
        // oneshots. Success values below are freshly painted readback faces,
        // not fabricated server confirmation.
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let a = stamp().scope;
        let b = Scope { owner: a.owner + 1, login: a.login + 1, ..a };
        let row = OPTIONS[1];
        let global = OPTIONS[0];
        let rect = egui::Rect::from_min_size(egui::pos2(24.,24.), egui::vec2(160.,32.));
        let clip = rect.expand(4.);
        let state = client::State::default();
        let (first_tx, first_rx) = oneshot::channel();
        let mut first_tx = Some(first_tx);
        let (last_tx, last_rx) = oneshot::channel();
        let mut first_rx = Some(first_rx);
        let mut last_rx = Some(last_rx);
        let mut old_handle = None;
        let mut new_handle = None;
        let mut previous_confirm = None;
        let mut previous_scope = None;
        let mut original_confirm = None;
        for step in 0..11 {
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                register_retirement(ctx);
                let scope = if step < 8 { a } else { b };
                let s = Stamp { scope, frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr() };
                let make_view = |pending| Arc::new(Mutex::new(Some(View {
                    seen: s, watch: None, review: None, discard: None, pending,
                    notice: None, recovery_row: None, failed: None, confirmed: None, last_confirmed: None,
                })));
                if step == 0 {
                    let h = make_view(None);
                    let key = handle_key(ctx);
                    ctx.data_mut(|d| d.insert_temp(key, h.clone()));
                    old_handle = Some(h);
                }
                let original = old_handle.as_ref().unwrap();
                if step == 2 {
                    original.lock().unwrap().as_mut().unwrap().pending =
                        Some(Pending { row, target: true, receiver: first_rx.take().unwrap() });
                }
                if step == 3 {
                    let mut slot = original.lock().unwrap();
                    let v = slot.as_mut().unwrap();
                    v.poll(&state);
                    assert_eq!(ReadFace::from(&v.read(&state)), ReadFace::Unavailable);
                    assert_eq!(v.failed, Some(Error::WriteUnconfirmed));
                    assert!(v.confirmed.is_none());
                    assert!(v.retryable(&state));
                    assert_eq!(v.notice_text(row.option, &v.read(&state), &state),
                        Some(error_text(Error::WriteUnconfirmed)));
                }
                if step == 4 {
                    let mut slot = original.lock().unwrap();
                    let v = slot.as_mut().unwrap();
                    let mut reads = 0;
                    assert_eq!(v.restart_read(|| { reads += 1; None }).map(|r| r.option), Some(row.option));
                    assert_eq!(reads, 1);
                    assert!(v.notice.is_none() && v.failed.is_none() && v.pending.is_none());
                }
                if step == 7 {
                    original.lock().unwrap().as_mut().unwrap().pending =
                        Some(Pending { row, target: false, receiver: last_rx.take().unwrap() });
                }
                if step == 8 {
                    // Account replacement is handled by the actual retirement
                    // logic at end-pass; a new pending receipt must not remain.
                    assert!(current_handle(ctx).is_some());
                }
                if step == 9 {
                    assert!(original.lock().unwrap().is_none());
                    assert!(current_handle(ctx).is_none());
                    let h = make_view(None);
                    let key = handle_key(ctx);
                    ctx.data_mut(|d| d.insert_temp(key, h.clone()));
                    new_handle = Some(h);
                }
                let on = Face::Toggle { value: Some(true), enabled: true };
                let off = Face::Toggle { value: Some(false), enabled: true };
                let unknown = Face::Toggle { value: None, enabled: false };
                let (key, value, read) = match step {
                    0 | 1 => (CONFIRM, Face::Confirm { option: row.option, target: true, opened: 0 }, ReadFace::Ready),
                    2 | 7 => (row.key, unknown, ReadFace::Waiting),
                    3 => (row.key, unknown, ReadFace::Unavailable),
                    4 => (row.key, unknown, ReadFace::Waiting),
                    5 | 6 => (CONFIRM, Face::Confirm { option: row.option, target: false, opened: 4 }, ReadFace::Ready),
                    8 | 9 | 10 => (row.key, on, ReadFace::Ready),
                    _ => unreachable!(),
                };
                if step == 2 || step == 7 {
                    let slot = original.lock().unwrap();
                    let v = slot.as_ref().unwrap();
                    assert_eq!(ReadFace::from(&v.read(&state)), ReadFace::Waiting);
                    assert!(!v.retryable(&state));
                    assert_eq!(v.notice_text(row.option, &v.read(&state), &state), None);
                }
                // Paint the actual supplied frame geometry. All enabled,
                // disabled and review proofs are registered in production.
                ui.painter().rect_filled(rect, 1., egui::Color32::DARK_GRAY);
                let plan = Plan { stamp: s, rows: vec![(global.key, on),
                    (row.key, if key == CONFIRM { if step < 2 { on } else { off } } else { value }),
                    (key, value)], read: Some(read), passive_failure: None };
                let plan_id = plan_key(ctx);
                ctx.data_mut(|d| d.insert_temp(plan_id, plan));
                let proof = HitProof { key, face: value, rect };
                let stable = record_painted(s, ctx, proof, clip, true);
                assert_eq!(stable, matches!(step, 1 | 3 | 4 | 6 | 9 | 10));
                if step == 0 { original_confirm = pointer_face(s, key, value); }
                if step == 5 {
                    previous_confirm = pointer_face(s, key, value);
                    assert_ne!(previous_confirm, original_confirm);
                }
                if step == 6 { assert_eq!(pointer_face(s, key, value), previous_confirm); }
                if step == 7 { previous_scope = pointer_face(s, row.key, on); }
                if step == 8 {
                    assert_ne!(pointer_face(s, row.key, on), previous_scope);
                    assert!(!stable, "old account's same rectangle is not authority");
                }
                if matches!(step, 2 | 3 | 4 | 7) { assert_eq!(matrix_value(ctx, row.key), None); }
                if step == 10 {
                    let h = new_handle.as_ref().unwrap();
                    let slot = h.lock().unwrap();
                    let v = slot.as_ref().unwrap();
                    assert!(v.pending.is_none() && v.notice.is_none() && v.confirmed.is_none());
                    assert_eq!(matrix_value(ctx, row.key), Some(true));
                }
            });
            textures.finish(&mut output);
            if step == 2 {
                assert!(!first_tx.as_ref().unwrap().is_closed());
                drop(first_tx.take());
            }
        }
        // Receiver close before readback simulates the original write timeout.
        // The old actor can no longer deliver the separate later response.
        assert!(last_tx.send(Err(Error::ReadbackMismatch)).is_err());
    }

    #[test]
    fn w53_email_covered_pending_write_does_not_reenter_with_a_buffered_result() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let stale = stamp();
        let row = OPTIONS[OPTIONS.len() - 1];
        let (tx, rx) = oneshot::channel();
        let mut receiver = Some(rx);
        let mut previous = None;

        let mut output = ctx.run_ui(Default::default(), |ui| {
            let Some(receiver) = receiver.take() else { return; };
            let ctx = ui.ctx();
            register_retirement(ctx);
            let s = Stamp {
                scope: Scope { viewport: ctx.viewport_id(), ..stale.scope },
                frame: ctx.cumulative_frame_nr(),
                pass: ctx.cumulative_pass_nr(),
            };
            let handle = Arc::new(Mutex::new(Some(View {
                seen: s, watch: None, review: None, discard: None,
                pending: Some(Pending { row, target: true, receiver }),
                notice: None, recovery_row: None, failed: None,
                confirmed: None, last_confirmed: None,
            })));
            let plan = return_key(ctx);
            let book = book_key(ctx);
            let view = handle_key(ctx);
            ctx.data_mut(|d| {
                d.insert_temp(view, handle.clone());
                d.insert_temp(plan, FocusReturn { scope: s.scope, row, after: ReturnAfter::Write });
                d.insert_temp(book, PaintBook {
                    prior: None, current: Some(Painted {
                        stamp: s, visible: true, visible_keys: vec![OPEN], hits: vec![],
                    }),
                });
            });
            previous = Some(handle);
        });
        textures.finish(&mut output);
        assert!(!tx.is_closed(), "the pending write remains owned by a visible visit");
        assert!(tx.send(Err(Error::ReadbackMismatch)).is_ok());

        // The covered pass cannot poll either old rows or the buffered receipt.
        let mut output = ctx.run_ui(Default::default(), |ui| { ui.label("Other settings"); });
        textures.finish(&mut output);
        assert!(previous.unwrap().lock().unwrap().is_none());
        assert!(current_handle(&ctx).is_none());
        let hint = return_key(&ctx);
        assert!(ctx.data(|d| d.get_temp::<FocusReturn>(hint)).is_none());

        let mut open_on_reentry = false;
        let mut matrix_on_reentry = Some(false);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let s = Stamp {
                scope: Scope { connection: stale.scope.connection + 1, viewport: ctx.viewport_id(), ..stale.scope },
                frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr(),
            };
            let plan = plan_key(ctx);
            ctx.data_mut(|d| d.insert_temp(plan, Plan {
                stamp: s, rows: vec![(OPEN, Face::Open)], read: None, passive_failure: None,
            }));
            open_on_reentry = face(ctx, OPEN) == Some(Face::Open) && face(ctx, RETRY).is_none();
            matrix_on_reentry = matrix_value(ctx, row.key);
        });
        textures.finish(&mut output);
        assert!(open_on_reentry, "reentry offers a new explicit read, not an old Retry");
        assert_eq!(matrix_on_reentry, None);
    }

    #[test]
    fn m56k_email_distinct_rows_retry_after_read_failure_and_same_account_reentry() {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let state = client::State::default();
        let a = OPTIONS[1];
        let b = OPTIONS[2];
        let scope = stamp().scope;
        let rect = egui::Rect::from_min_size(egui::pos2(24.,24.), egui::vec2(180.,32.));
        let clip = rect.expand(4.);
        let now = std::time::Instant::now();
        let until = now + std::time::Duration::from_secs(1);
        let (first_tx, first_rx) = oneshot::channel();
        let (late_tx, late_rx) = oneshot::channel();
        let (next_tx, next_rx) = oneshot::channel();
        let mut first_tx = Some(first_tx);
        let mut late_tx = Some(late_tx);
        let mut next_tx = Some(next_tx);
        let mut first_rx = Some(first_rx);
        let mut late_rx = Some(late_rx);
        let mut next_rx = Some(next_rx);
        let mut old = None;
        let mut fresh = None;
        let make_view = |seen, pending, last_confirmed| Arc::new(Mutex::new(Some(View {
            seen, watch: None, review: None, discard: None, pending,
            notice: None, recovery_row: None, failed: None, confirmed: None, last_confirmed,
        })));
        for step in 0..9 {
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                register_retirement(ctx);
                let s = Stamp { scope: Scope { visit: scope.visit + u64::from(step >= 6), ..scope },
                    frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr() };
                if step == 5 {
                    // Covered page, no painted email rows. Retirement owns the receiver.
                    ui.label("Another settings page");
                    return;
                }
                if step == 0 {
                    let mut history = [None; OPTIONS.len()];
                    history[1] = Some(true);
                    history[2] = Some(false);
                    let h = make_view(s, None, Some(LastConfirmed { scope: s.scope, until, values: history }));
                    let key = handle_key(ctx);
                    ctx.data_mut(|d| d.insert_temp(key, h.clone()));
                    old = Some(h);
                }
                if step == 6 {
                    assert!(current_handle(ctx).is_none());
                    assert!(old.as_ref().unwrap().lock().unwrap().is_none());
                    let h = make_view(s, None, None);
                    let key = handle_key(ctx);
                    ctx.data_mut(|d| d.insert_temp(key, h.clone()));
                    fresh = Some(h);
                }
                let h = if step < 5 { old.as_ref().unwrap() } else { fresh.as_ref().unwrap() };
                let mut view_slot = h.lock().unwrap();
                let view = view_slot.as_mut().unwrap();
                let expected = match step {
                    0 => {
                        assert!(view.retryable(&state));
                        assert!(matches!(view.read(&state), State::Unavailable(Error::ReadUnavailable)));
                        assert!(view.notice_text(a.option, &view.read(&state), &state).is_none());
                        let mut reads = 0;
                        view.recovery_row = Some(a);
                        assert_eq!(view.restart_read(|| { reads += 1; None }).map(|x| x.option), Some(a.option));
                        assert_eq!(reads, 1);
                        ReadFace::Unavailable
                    }
                    1 => {
                        view.pending = Some(Pending { row: a, target: true, receiver: first_rx.take().unwrap() });
                        view.poll(&state);
                        assert!(!view.retryable(&state));
                        ReadFace::Waiting
                    }
                    2 => {
                        view.poll(&state);
                        assert_eq!(view.recovery_row.map(|r| r.option), Some(a.option));
                        assert_eq!(view.notice_text(a.option, &view.read(&state), &state),
                            Some(error_text(Error::WriteUnconfirmed)));
                        assert_eq!(view.notice_text(b.option, &view.read(&state), &state), None);
                        assert!(view.retryable(&state));
                        match view.failure_readout(s, now, Error::WriteUnconfirmed) {
                            Row::Info { label, value } => {
                                assert_eq!(label, (a.label)());
                                assert_eq!(value, format!("{}\n{}: {}", error_text(Error::WriteUnconfirmed),
                                    t!("Last confirmed"), t!("On")));
                            }
                            _ => panic!("failure remains informational"),
                        }
                        ReadFace::Unavailable
                    }
                    3 => {
                        assert_eq!(view.restart_read(|| None).map(|r| r.option), Some(a.option));
                        assert!(view.notice.is_none() && view.failed.is_none() && view.confirmed.is_none());
                        ReadFace::Unavailable
                    }
                    4 => {
                        // The fixture installs a distinct synthetic pending receipt, not a write.
                        view.pending = Some(Pending { row: b, target: false, receiver: late_rx.take().unwrap() });
                        assert!(!view.retryable(&state));
                        assert_eq!(view.notice_text(a.option, &view.read(&state), &state), None);
                        ReadFace::Waiting
                    }
                    6 => {
                        assert!(view.notice.is_none() && view.failed.is_none() && view.last_confirmed.is_none());
                        assert!(view.retryable(&state));
                        ReadFace::Unavailable
                    }
                    7 => {
                        view.pending = Some(Pending { row: b, target: true, receiver: next_rx.take().unwrap() });
                        view.poll(&state);
                        assert!(!view.retryable(&state));
                        ReadFace::Waiting
                    }
                    8 => {
                        view.poll(&state);
                        assert!(view.retryable(&state));
                        assert_eq!(view.notice_text(a.option, &view.read(&state), &state), None);
                        assert_eq!(view.notice_text(b.option, &view.read(&state), &state),
                            Some(error_text(Error::Busy)));
                        match view.failure_readout(s, now, Error::Busy) {
                            Row::Info { label, value } => {
                                assert_eq!(label, (b.label)());
                                assert_eq!(value, error_text(Error::Busy));
                            }
                            _ => panic!("fresh failure remains informational"),
                        }
                        ReadFace::Unavailable
                    }
                    _ => unreachable!(),
                };
                assert_eq!(ReadFace::from(&view.read(&state)), expected);
                drop(view_slot);
                let unknown = Face::Toggle { value: None, enabled: false };
                let mut rows = vec![(OPTIONS[0].key, unknown), (a.key, unknown), (b.key, unknown)];
                if expected == ReadFace::Unavailable { rows.push((RETRY, Face::Retry)); }
                let key = plan_key(ctx);
                ctx.data_mut(|d| d.insert_temp(key, Plan { stamp: s, rows,
                    read: Some(expected), passive_failure: None }));
                assert_eq!(matrix_value(ctx, a.key), None);
                assert_eq!(matrix_value(ctx, b.key), None);
                assert_eq!(face(ctx, RETRY), (expected == ReadFace::Unavailable).then_some(Face::Retry));
                ui.painter().rect_filled(rect, 1., egui::Color32::DARK_GRAY);
                assert!(current_handle(ctx).is_some());
                record_painted(s, ctx, HitProof { key: b.key, face: unknown, rect }, clip, true);
            });
            textures.finish(&mut output);
            if step == 1 { assert!(first_tx.take().unwrap().send(Err(Error::WriteUnconfirmed)).is_ok()); }
            if step == 4 { assert!(!late_tx.as_ref().unwrap().is_closed()); }
            // Use real synthetic oneshot outcomes outside the UI pass.
            if step == 5 {
                assert!(old.as_ref().unwrap().lock().unwrap().is_none());
                assert!(late_tx.take().unwrap().send(Err(Error::ReadbackMismatch)).is_err());
            }
            if step == 7 { assert!(next_tx.take().unwrap().send(Err(Error::Busy)).is_ok()); }
        }
    }
}
