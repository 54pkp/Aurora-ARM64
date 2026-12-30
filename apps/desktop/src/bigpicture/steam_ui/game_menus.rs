//! 1:1 SteamOS Game Mode `⚙` Gear Context Menu (`BasicContextMenuModal`) and
//! 2-Column Game Properties Multi-Tab Modal (`PagedSettingsDialog`).
//!
//! Empirical Odin 3 SteamUI specifications (`sp.js` `mod 6276` / `mod 78023` / `mod 91371` / `mod 2053`):
//! - **`⚙` Gear Context Menu**: centered `BasicContextMenuModal` (`D01` `rgba(0,0,0,0.85)` +
//!   `blur(3px)` backdrop, `280px` straight-edge `#23262e` stack, `48px` row height `r=0px`,
//!   `2px #000000` group separators) with `Root -> AddToCollection / Manage / Developer` submenu
//!   stack (`B` pops submenu back to `Root` before closing), zero Steam VDF mutations (local
//!   Aurora shelves and account-scoped cloud static membership), and strict Soundtrack safety (Soundtracks NEVER emit `Play`,
//!   `Uninstall`, `Move`, `Compatibility`, `Controller`, or `Properties…`).
//! - **2-Column Game Properties Multi-Tab Modal**: a `20vw` (`270.5 CSS px` at 1080p @ 1.42×,
//!   min `240px`) `#2b2d33` left rail flush to `y=0` abuts the `#1a1c21` right content pane
//!   (`#23262e` `r=2px` field cards). Route identities do not imply permanent tabs:
//!   language and local profile diagnostics require applicable data, and an official
//!   Deck feedback or non-Steam shortcut route must not be inferred from an AppID.
//!   Soundtracks continue through a separate, strictly read-only renderer.

use client::Command;
use egui::{Align2, Color32, CornerRadius, Id, Pos2, Rect, Stroke, Ui, Vec2, pos2, vec2};
use i18n::t;
use model::AppId;
use ui::{icons, widgets as w};

use super::super::focus::{self, Dir, Focus, Place, Scroller};
use super::super::input::Press;
use super::super::screens::with_library;
use super::super::system::display_ergonomics::ViewScalePreference;
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::{BigPicture, Frame, Page, game_language, identity, manage, menu, osk, paint, remote_play};
pub(crate) use super::super::paint::GlyphFamily as SteamGlyphFamily;

pub(crate) fn active_pad_swap_face_ink(pad_mode: bool) -> bool {
    pad_mode
        && super::super::input::active_pad_glyph_family().is_some()
        && super::super::input::swapped_ab()
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[path = "qa_tool_properties.rs"]
mod qa_tool_properties;
#[path = "gear_detail_profile.rs"]
mod gear_detail_profile;
#[path = "gear_manage_paint.rs"]
mod gear_manage_paint;
#[path = "properties_rail_profile.rs"]
mod properties_rail_profile;
use properties_rail_profile::{RailProfile, WideBody};

use super::chrome;
use super::primitives::{self, SpButtonKind, SpDropdownOutcome};

#[path = "game_menu_row_paint.rs"]
mod game_menu_row_paint;
#[cfg(test)]
mod row_integration_tests;
use game_menu_row_paint::{GearRowTone, paint_gear_context_chevron, paint_gear_row_face};

#[path = "general_fold.rs"]
mod general_fold;
#[path = "properties_customization.rs"]
mod properties_customization;

/// Opt-in for this app/frame only: a calibrated General fold or a focused installed action.
pub(crate) fn general_reveal_margin(ctx: &egui::Context, page: &Page) -> Option<f32> {
    let Page::GameManage(id) = page else { return None };
    let key = Id::unique(("general-fold-reveal", id));
    let frame = ctx.cumulative_frame_nr();
    let action = Id::unique(("installed-action-margin", id));
    ctx.data(|d| [action, key].into_iter().find_map(|k|
        d.get_temp::<(u64, f32)>(k).filter(|(painted, _)| *painted == frame).map(|(_, m)| m)))
}

/// App Properties route family. Left-rail membership is a separate capability decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum GamePropertiesTab {
    #[default]
    General,
    Compatibility,
    Updates,
    InstalledFiles,
    Betas,
    Controller,
    Dlc,
    Workshop,
    GameRecording,
    Privacy,
    Customization,
    Shortcut,
    Feedback,
}

// AppProperties_PrivacyPage has its own context, separate from account/profile
// Privacy. This static caption does not depend on installed Steam UI assets.
fn properties_privacy_label(lang: i18n::Lang) -> &'static str {
    use i18n::Lang;
    match lang {
        Lang::English => "Privacy",
        Lang::Russian => "Конфиденциальность",
        Lang::French => "Confidentialité",
        Lang::Spanish => "Privacidad",
        Lang::SimplifiedChinese => "私密管理",
    }
}

#[test]
fn w52_properties_privacy_label_is_not_the_account_label() {
    use i18n::Lang;
    assert_eq!(
        Lang::ALL.map(properties_privacy_label),
        ["Privacy", "Confidentialité", "Privacidad", "Конфиденциальность", "私密管理"],
    );
    assert_eq!(t!("Privacy", @lang Lang::SimplifiedChinese), "隐私");
}

impl GamePropertiesTab {
    // Baseline regular-game rail, independently covered by existing geometry tests.
    #[cfg(test)]
    pub(crate) const ALL: [Self; 11] = [
        Self::General,
        Self::Compatibility,
        Self::Updates,
        Self::InstalledFiles,
        Self::Betas,
        Self::Controller,
        Self::Dlc,
        Self::Workshop,
        Self::GameRecording,
        Self::Privacy,
        Self::Customization,
    ];

    const ROUTES: [Self; 13] = [
        Self::General, Self::Compatibility, Self::Updates, Self::InstalledFiles,
        Self::Betas, Self::Controller, Self::Shortcut, Self::Dlc,
        Self::Workshop, Self::GameRecording, Self::Privacy, Self::Customization,
        Self::Feedback,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::General => t!("General"),
            Self::Compatibility => t!("Compatibility"),
            Self::Updates => t!("Updates"),
            Self::InstalledFiles => t!("Installed Files"),
            Self::Betas => t!("Game Versions & Betas"),
            Self::Controller => t!("Controller"),
            Self::Dlc => t!("DLC"),
            Self::Workshop => t!("Workshop"),
            Self::GameRecording => t!("Game Recording"),
            Self::Privacy => properties_privacy_label(i18n::language()),
            Self::Customization => t!("Customization"),
            Self::Shortcut => t!("Shortcut"),
            Self::Feedback => t!("Feedback"),
        }
    }

    pub(crate) fn id(self) -> Id {
        Id::unique(("sp-game-prop-tab", self))
    }

    fn step(self, tabs: &[Self], delta: isize) -> Self {
        let Some(index) = tabs.iter().position(|&tab| tab == self) else { return Self::General };
        let next = (index as isize + delta).rem_euclid(tabs.len() as isize) as usize;
        tabs[next]
    }
}

/// The regular-game rail does not change with language choices or local performance profiles.
#[cfg(test)]
fn visible_property_tabs(has_dlc: bool, has_workshop: bool) -> &'static [GamePropertiesTab] {
    visible_property_tabs_for_capabilities(has_dlc, has_workshop, false)
}
fn visible_property_tabs_for_capabilities(has_dlc: bool, has_workshop: bool, feedback: bool) -> &'static [GamePropertiesTab] {
    static TABS: std::sync::OnceLock<[Vec<GamePropertiesTab>; 8]> = std::sync::OnceLock::new();
    &TABS.get_or_init(|| std::array::from_fn(|mask| {
        GamePropertiesTab::ROUTES.into_iter().filter(|tab| match tab {
            GamePropertiesTab::Dlc => mask & 1 != 0,
            GamePropertiesTab::Workshop => mask & 2 != 0,
            GamePropertiesTab::Shortcut => false, // the native shortcut route is separate
            GamePropertiesTab::Feedback => mask & 4 != 0,
            _ => true,
        }).collect()
    }))[has_dlc as usize | ((has_workshop as usize) << 1) | ((feedback as usize) << 2)]
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FamilyPanelScope {
    owner: model::SteamId,
    family: Option<client::family::ScopedValue<()>>,
    app: AppId,
    visit: u64,
}

fn family_panel_scope(bp: &BigPicture, state: &client::State, app: AppId) -> Option<FamilyPanelScope> {
    (bp.page() == Page::GameManage(app) && app != 0).then_some(())?;
    Some(FamilyPanelScope {
        owner: identity::viewer(state)?,
        family: client::family::ScopedValue::new(state, ()),
        app,
        visit: bp.page_since.to_bits(),
    })
}

#[derive(Clone)]
struct FamilyReviewIntent {
    scope: FamilyPanelScope,
    frame: u64,
}

fn family_review_key() -> Id { Id::unique("detail-view-copies-intent") }
fn family_panel_key() -> Id { Id::unique("properties-family-panel-visit") }

/// The focused Detail remedy is the only caller that can auto-open the
/// read-only Family panel. Plain Properties takes its normal General route.
pub(super) fn open_family_copy_review(
    bp: &mut BigPicture, ui: &Ui, state: &client::State, app: AppId, now: f64,
) {
    if bp.page() != Page::Game(app) || !ui.is_enabled()
        || !super::super::handoff::focused(ui.ctx())
        || client::family::AccountScope::current(state).and_then(|s| s.family_id).is_none()
    {
        return;
    }
    bp.open(Page::GameManage(app), now);
    let Some(scope) = family_panel_scope(bp, state, app) else { return };
    let intent = FamilyReviewIntent { scope, frame: ui.ctx().cumulative_frame_nr() };
    ui.ctx().data_mut(|d| d.insert_temp(family_review_key(), intent));
    ui.ctx().request_repaint();
}

fn take_family_review(
    ctx: &egui::Context, bp: &BigPicture, scope: Option<&FamilyPanelScope>,
) -> bool {
    let intent = ctx.data_mut(|d| {
        let intent = d.get_temp::<FamilyReviewIntent>(family_review_key());
        d.remove::<FamilyReviewIntent>(family_review_key());
        intent
    });
    let accepted = intent.is_some_and(|intent| {
        scope.is_some_and(|now| *now == intent.scope
            && now.family.as_ref().and_then(|bound| bound.scope().family_id).is_some()
            && bp.stack.iter().rev().nth(1) == Some(&Page::Game(now.app)))
            && ctx.cumulative_frame_nr().checked_sub(intent.frame).is_some_and(|age| age <= 2)
    });
    ctx.data_mut(|d| {
        if let Some(scope) = scope.filter(|_| accepted) {
            d.insert_temp(family_panel_key(), scope.clone());
        } else if d.get_temp::<FamilyPanelScope>(family_panel_key()).as_ref() != scope {
            d.remove::<FamilyPanelScope>(family_panel_key());
        }
    });
    accepted
}

/// Native picker targets forwarded from the Controller Overview. These are
/// local preferences, never a Steam Play tool selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeviceTarget { Face, Preset }

#[derive(Clone, Copy)]
enum DeviceOrigin {
    Gear(GearReturn),
    Controller(Id),
    Properties(Id),
}

impl DeviceOrigin {
    fn row(self) -> Id {
        match self {
            Self::Gear(gear) => gear.row,
            Self::Controller(row) | Self::Properties(row) => row,
        }
    }
}

#[derive(Clone, Copy)]
struct DeviceOpen {
    owner: model::SteamId,
    app: AppId,
    target: DeviceTarget,
    frame: u64,
    // Gear enters through the existing, typed OpenProperties dispatch. It
    // cannot supply the page token until that exact action is consumed.
    visit: Option<(u64, u64)>,
    // For pre-paint Esc. Gear's typed dispatch opens General at queued_at.
    tab: GamePropertiesTab,
    queued_at: u64,
    origin: DeviceOrigin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct DeviceScope {
    owner: model::SteamId,
    login: u64,
    app: AppId,
    visit: (u64, u64),
    tab: GamePropertiesTab,
    viewport: egui::ViewportId,
}

#[derive(Clone)]
struct DeviceSheet {
    scope: DeviceScope,
    opened: u64,
    painted: u64,
    origin: DeviceOrigin,
    parent: Option<Page>,
    target: DeviceTarget,
    saved: client::device_emulation::DeviceEmulationPolicy,
}

fn device_open_key(ctx: &egui::Context) -> Id {
    Id::unique(("w19-device-preferences-open", ctx.viewport_id()))
}

fn device_sheet_key(ctx: &egui::Context) -> Id {
    Id::unique(("w19-device-preferences-sheet", ctx.viewport_id()))
}

fn take_device_preferences(ctx: &egui::Context) -> (Option<DeviceOpen>, Option<DeviceSheet>) {
    let open_key = device_open_key(ctx);
    let sheet_key = device_sheet_key(ctx);
    // Read and retire both real tickets in one data lock. Missing tickets must
    // remain absent, so never add Default just to call IdTypeMap::remove_temp.
    ctx.data_mut(|d| {
        let opening = d.get_temp::<DeviceOpen>(open_key);
        let sheet = d.get_temp::<DeviceSheet>(sheet_key);
        d.remove::<DeviceOpen>(open_key);
        d.remove::<DeviceSheet>(sheet_key);
        (opening, sheet)
    })
}

fn device_visit(bp: &BigPicture) -> (u64, u64) {
    (bp.page_focus_epoch, bp.page_since.to_bits())
}

fn queue_device_preferences(ctx: &egui::Context, request: DeviceOpen) {
    let open_key = device_open_key(ctx);
    let sheet_key = device_sheet_key(ctx);
    ctx.data_mut(|d| {
        d.remove::<DeviceSheet>(sheet_key);
        d.insert_temp(open_key, request);
    });
    ctx.request_repaint();
}

pub(crate) fn open_device_preferences(
    bp: &mut BigPicture, ui: &mut Ui, owner: model::SteamId, id: AppId,
    target: DeviceTarget, now: f64,
) {
    open_device_preferences_with_opener(bp,ui,owner,id,target,now,None);
}

/// A native Controller Overview context menu keeps its real opener instead
/// of restoring a different quick row. The ordinary callers are unchanged.
pub(crate) fn open_device_preferences_from_controller(
    bp:&mut BigPicture,ui:&mut Ui,owner:model::SteamId,id:AppId,target:DeviceTarget,now:f64,opener:Id,
){
    if bp.page()!=Page::Controller(id) || opener!=super::controller::settings_id(id) {return;}
    open_device_preferences_with_opener(bp,ui,owner,id,target,now,Some(opener));
}

fn open_device_preferences_with_opener(
    bp:&mut BigPicture,ui:&mut Ui,owner:model::SteamId,id:AppId,target:DeviceTarget,now:f64,opener:Option<Id>,
){
    if !cfg!(any(test, all(target_os = "linux", target_arch = "aarch64")))
        || owner == 0 || id == 0 || !ui.is_enabled() || !bp.is_steam_skin()
        || bp.in_game() || !super::super::handoff::focused(ui.ctx())
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.launch_dialog
    {
        return;
    }
    let origin = match bp.page() {
        Page::Controller(app) if app == id => {
            let key = match target { DeviceTarget::Face => "face-layout", DeviceTarget::Preset => "device-preset" };
            let row = opener.unwrap_or_else(||Id::unique(("bp-controller-quick", id, key)));
            // Remember the native opener even on an exact pointer activation.
            bp.focus.current = Some(row);
            bp.open(Page::GameManage(id), now);
            DeviceOrigin::Controller(row)
        }
        Page::GameManage(app) if app == id && target == DeviceTarget::Face
            && bp.manage.property_tab == GamePropertiesTab::Controller =>
        {
            DeviceOrigin::Properties(Id::unique(("properties-controller-face", id)))
        }
        _ => return,
    };
    bp.focus.take_press();
    let ctx = ui.ctx();
    queue_device_preferences(ctx, DeviceOpen {
        owner, app: id, target, frame: ctx.cumulative_frame_nr(),
        visit: Some(device_visit(bp)), tab: bp.manage.property_tab,
        queued_at: now.to_bits(), origin,
    });
}

fn device_scope_matches(scope: DeviceScope, live: Option<DeviceScope>, painted: u64, frame: u64) -> bool {
    scope.login != 0 && Some(scope) == live && performance_contiguous(painted, frame)
}

fn restore_device_opener(
    bp: &mut BigPicture, ctx: &egui::Context, origin: DeviceOrigin, parent: Option<&Page>,
    owner: model::SteamId, app: AppId, now: f64,
) {
    bp.focus.pause_frame();
    bp.focus.set_first_page_entry(false);
    if let Some(parent) = parent {
        let actual_parent = bp.stack.iter().rev().nth(1).cloned().unwrap_or(Page::Tab(bp.tab));
        if bp.page() != Page::GameManage(app) || &actual_parent != parent {
            return;
        }
        bp.back(now);
        if &bp.page() != parent { return; }
    }
    match origin {
        DeviceOrigin::Gear(gear) if gear.owner == owner && gear.app == app => {
            bp.open_game_gear_menu(app, now);
            if let Some(state) = bp.game_gear_menu.as_mut() {
                state.view = GearMenuView::Manage;
                state.focus.current = Some(gear.row);
                state.scroll = gear.scroll;
                state.root_return_focus = gear.root_row;
                state.root_return_scroll = gear.root_scroll;
            }
        }
        DeviceOrigin::Controller(row) | DeviceOrigin::Properties(row) => {
            bp.focus.current = Some(row);
            bp.focus.by_pointer = false;
            bp.preferred = Some(row);
        }
        _ => {}
    }
    ctx.request_repaint();
}

fn dismiss_device_preferences_on_back(
    bp: &mut BigPicture, ctx: &egui::Context, owner: model::SteamId, app: AppId,
) -> bool {
    let frame = ctx.cumulative_frame_nr();
    // Back can also arrive during the one frame before the first paint.
    let (opening, sheet) = take_device_preferences(ctx);
    let intended = sheet.as_ref().filter(|s| {
        s.scope.owner == owner && s.scope.app == app && s.scope.visit == device_visit(bp)
            && s.scope.tab == bp.manage.property_tab && s.scope.viewport == ctx.viewport_id()
            && performance_contiguous(s.painted, frame)
    });
    let now = ctx.input(|i| i.time);
    if let Some(sheet) = intended {
        restore_device_opener(bp, ctx, sheet.origin, sheet.parent.as_ref(), owner, app, now);
        return true;
    }
    if let Some(request) = opening.filter(|r| device_open_current(*r, bp, owner, app, frame)) {
        let parent = device_origin_parent(bp, request.origin, app);
        if matches!(request.origin, DeviceOrigin::Properties(_)) || parent.is_some() {
            restore_device_opener(bp, ctx, request.origin, parent.as_ref(), owner, app, now);
            return true;
        }
    }
    false
}

fn device_open_current(request: DeviceOpen, bp: &BigPicture, owner: model::SteamId, id: AppId, frame: u64) -> bool {
    owner != 0 && request.owner == owner && request.app == id && bp.page() == Page::GameManage(id)
        && request.visit.is_none_or(|visit| visit == device_visit(bp))
        && frame.checked_sub(request.frame).is_some_and(|elapsed| elapsed <= 2)
}

fn device_origin_parent(bp: &BigPicture, origin: DeviceOrigin, id: AppId) -> Option<Page> {
    let previous = bp.stack.iter().rev().nth(1).cloned().unwrap_or(Page::Tab(bp.tab));
    match origin {
        DeviceOrigin::Controller(_) if previous == Page::Controller(id) => Some(previous),
        DeviceOrigin::Gear(_) if matches!(previous, Page::Game(app) if app == id)
            || matches!(previous, Page::Tab(super::super::Tab::Home | super::super::Tab::Library)) => Some(previous),
        _ => None,
    }
}

#[derive(Clone, PartialEq)]
struct DeviceEscapeReceipt {
    frame: u64,
    viewer: Option<model::SteamId>,
    page: Page,
    visit: (u64, u64),
    tab: GamePropertiesTab,
}

impl DeviceEscapeReceipt {
    fn current(bp: &BigPicture, ctx: &egui::Context, viewer: Option<model::SteamId>) -> Self {
        Self {
            frame: ctx.cumulative_frame_nr(), viewer, page: bp.page(),
            visit: device_visit(bp), tab: bp.manage.property_tab,
        }
    }
}

/// Keyboard Back bypasses the physical controller arbitration. Give the
/// independent device picker its own escape before the ordinary dropdown.
fn dismiss_device_preferences_escape(
    bp: &mut BigPicture, ctx: &egui::Context, viewer: Option<model::SteamId>,
) -> bool {
    let current = DeviceEscapeReceipt::current(bp, ctx, viewer);
    let receipt_key = Id::unique(("w20-device-preferences-escape", ctx.viewport_id()));
    if ctx.data(|d| d.get_temp::<DeviceEscapeReceipt>(receipt_key)).as_ref() == Some(&current) {
        // A repeated render pass must not replay Esc or an old activation on
        // the returned parent (which may no longer be GameManage).
        bp.focus.take_press();
        return true;
    }
    let Page::GameManage(app) = current.page else { return false; };
    // Resolve viewport-dependent IDs before acquiring egui's data lock.
    let open_key = device_open_key(ctx);
    let sheet_key = device_sheet_key(ctx);
    let gear_key = gear_destination_key(app);
    let (opening, sheet, gear_destination) = ctx.data(|d| (
        d.get_temp::<DeviceOpen>(open_key), d.get_temp::<DeviceSheet>(sheet_key),
        d.get_temp::<GearPropertyDestination>(gear_key),
    ));

    let gear_ticket = opening.filter(|request| {
        request.app == app && matches!(request.origin, DeviceOrigin::Gear(_))
            && gear_destination == Some((request.owner, request.tab, request.frame))
    });
    // The exact host still owns this escape when auth or its tab is lost; in
    // that case only retire the device state. A different visit/viewport/app
    // must never borrow the old token or be sent to its old opener.
    let (owner, tab, restorable) = if let Some(sheet) = sheet.as_ref().filter(|sheet| {
        sheet.scope.app == app && sheet.scope.visit == current.visit
            && sheet.scope.viewport == ctx.viewport_id()
            && performance_contiguous(sheet.painted, current.frame)
    }) {
        let parent = device_origin_parent(bp, sheet.origin, app);
        (sheet.scope.owner, sheet.scope.tab,
            sheet.scope.login != 0 && parent == sheet.parent
                && (matches!(sheet.origin, DeviceOrigin::Properties(_)) || parent.is_some()))
    } else if sheet.is_none() && let Some(request) = opening.filter(|request| {
        request.app == app
            && current.frame.checked_sub(request.frame).is_some_and(|age| age <= 2)
            && match request.visit {
                Some(visit) => visit == current.visit,
                // The Gear action is queued before OpenProperties executes in
                // the same frame. Require that typed dispatch and arrival,
                // not merely the same AppID during a later visit.
                None => gear_ticket.is_some() && request.queued_at == current.visit.1,
            }
    }) {
        (request.owner, request.tab, true)
    } else {
        return false;
    };
    let can_restore = restorable && owner != 0 && viewer == Some(owner)
        && tab == current.tab && super::super::handoff::focused(ctx)
        && !bp.in_game() && bp.menu.is_none() && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none() && !bp.launch_dialog && !bp.osk_open()
        && !bp.manage.confirm_uninstall && bp.manage.cleanup_plan.is_none()
        && bp.manage.beta_preview.is_none() && bp.manage.dlc_plan.is_none()
        && bp.manage.launch.is_none();
    if !can_restore || !dismiss_device_preferences_on_back(bp, ctx, owner, app) {
        ctx.data_mut(|d| {
            d.remove::<DeviceOpen>(open_key);
            d.remove::<DeviceSheet>(sheet_key);
        });
        bp.focus.pause_frame();
        ctx.request_repaint();
    }
    let receipt = DeviceEscapeReceipt::current(bp, ctx, viewer);
    ctx.data_mut(|d| {
        if gear_ticket.is_some() {
            d.remove::<GearPropertyDestination>(gear_key);
        }
        d.insert_temp(receipt_key, receipt);
    });
    bp.focus.take_press();
    true
}

const DEVICE_PRESETS: [client::device_emulation::DeviceEmulationPreset; 4] = {
    use client::device_emulation::DeviceEmulationPreset::*;
    [NativeOdin3, SteamDeckOled, SteamDeckLcd, GenericLinuxHandheld]
};

fn device_choice(target: DeviceTarget, index: usize) -> Option<client::device_emulation::DevicePreferenceChange> {
    use client::device_emulation::{DevicePreferenceChange, FaceButtonLayout};
    match target {
        DeviceTarget::Preset => DEVICE_PRESETS.get(index).copied().map(DevicePreferenceChange::Preset),
        DeviceTarget::Face => [None, Some(FaceButtonLayout::Xbox), Some(FaceButtonLayout::Nintendo)]
            .get(index).copied().map(DevicePreferenceChange::Face),
    }
}

/// Return true when this picker exclusively owns the Properties frame. No
/// editor is authorized by a cached app alone, or by eligibility from an old
/// visit. The path read and write are deliberately separate from live launch.
fn draw_device_preferences(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame<'_>, id: AppId,
    owner: Option<model::SteamId>, busy: bool, blocked: bool, scale: f32,
) -> bool {
    use client::device_emulation::{self, DeviceEmulationPreset, FaceButtonLayout};
    let ctx = ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let key = device_sheet_key(&ctx);
    let (request, prior) = take_device_preferences(&ctx);
    if request.is_none() && prior.is_none() { return false; }
    let current_owner = identity::viewer(&f.app.state);
    let source_owner = current_owner.unwrap_or_default();
    let login = f.app.state.launch_epoch;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let blocked = blocked || bp.manage.move_review_open();
    let live = owner.filter(|o| Some(*o) == current_owner && *o != 0 && login != 0
        && !blocked && !busy && property_view_clear(bp, ui, id, false))
        .map(|owner| DeviceScope { owner, login, app: id, visit: device_visit(bp),
            tab: bp.manage.property_tab, viewport: ctx.viewport_id() });
    let mut sheet = if let Some(previous) = prior {
        if !device_scope_matches(previous.scope, live, previous.painted, frame) {
            // Never return a stale native token after a switch/relogin. Drop
            // residual activation without borrowing a newly visible row.
            bp.focus.pause_frame();
            if previous.scope.owner == source_owner && previous.scope.login == login
                && previous.scope.app == id && previous.scope.visit == device_visit(bp)
                && previous.scope.tab == bp.manage.property_tab
                && previous.scope.viewport == ctx.viewport_id()
                && !blocked && property_view_clear(bp, ui, id, false)
            {
                restore_device_opener(bp, &ctx, previous.origin, previous.parent.as_ref(), source_owner, id, f.now);
            }
            ctx.request_repaint();
            return !blocked;
        }
        previous
    } else {
        let Some(request) = request.filter(|r| device_open_current(*r, bp, source_owner, id, frame))
            else { return false; };
        let parent = device_origin_parent(bp, request.origin, id);
        if !matches!(request.origin, DeviceOrigin::Properties(_)) && parent.is_none() { return false; }
        let Some(scope) = live else {
            if !blocked && property_view_clear(bp, ui, id, false) {
                let hint = if busy { t!("Game is busy") } else { t!("Unavailable") };
                f.actions.push(extensions::Action::Toast(hint.into()));
                restore_device_opener(bp, &ctx, request.origin, parent.as_ref(), source_owner, id, f.now);
                return true;
            }
            return false;
        };
        let saved = match device_emulation::read_device_preference_at(&device_emulation::store_path(), id) {
            Ok(policy) => policy,
            Err(_) => {
                f.actions.push(extensions::Action::Toast(t!("Could not save device emulation settings").into()));
                restore_device_opener(bp, &ctx, request.origin, parent.as_ref(), source_owner, id, f.now);
                return true;
            }
        };
        bp.focus.pause_frame();
        DeviceSheet { scope, opened: frame, painted: frame, origin: request.origin,
            parent, target: request.target, saved }
    };
    sheet.painted = frame;
    let mut title = match sheet.target {
        DeviceTarget::Preset => t!("Device emulation preset").to_owned(),
        DeviceTarget::Face => t!("Button label override").to_owned(),
    };
    let selected = match sheet.target {
        DeviceTarget::Preset => DEVICE_PRESETS.iter().position(|&value| value == sheet.saved.preset),
        DeviceTarget::Face => Some(match sheet.saved.face_layout {
            None => 0, Some(FaceButtonLayout::Xbox) => 1, Some(FaceButtonLayout::Nintendo) => 2,
        }),
    };
    if sheet.target == DeviceTarget::Preset && sheet.saved.preset == DeviceEmulationPreset::Custom {
        title = format!("{title} · {}", t!("Custom"));
    }
    let labels: &[&str] = match sheet.target {
        DeviceTarget::Preset => &[
            t!("Native Odin 3"), t!("Steam Deck OLED"), t!("Steam Deck LCD"),
            t!("Generic Linux Handheld"), t!("Cancel"),
        ],
        DeviceTarget::Face => &[
            t!("Use controller settings"), "Xbox (ABXY)", "Nintendo (BAYX)", t!("Cancel"),
        ],
    };
    let owner_id = Id::new(("w19-device-picker", sheet.scope, sheet.opened, sheet.origin.row()));
    let outcome = primitives::sp_dropdown_overlay_owned(
        ui, &mut bp.focus, ctx.content_rect(), &title, labels, selected.unwrap_or(labels.len()),
        scale, owner_id, sheet.origin.row(), false,
    );
    match outcome {
        SpDropdownOutcome::Selected(index) if frame > sheet.opened => {
            if let Some(change) = device_choice(sheet.target, index) {
                match device_emulation::save_device_preference(id, &sheet.saved, change) {
                    Ok(true) => {
                        f.actions.push(extensions::Action::Toast(t!("Saved for the next launch").into()));
                    }
                    Ok(false) => {}
                    Err(err) => {
                        let hint = if err.kind() == std::io::ErrorKind::WouldBlock {
                            t!("Settings changed. Open the picker again.")
                        } else {
                            t!("Could not save device emulation settings")
                        };
                        f.actions.push(extensions::Action::Toast(hint.into()));
                    }
                }
            }
            restore_device_opener(bp, &ctx, sheet.origin, sheet.parent.as_ref(), source_owner, id, f.now);
        }
        SpDropdownOutcome::Cancelled => {
            restore_device_opener(bp, &ctx, sheet.origin, sheet.parent.as_ref(), source_owner, id, f.now);
        }
        _ => {
            // Opening click/press, including multiple passes of its frame,
            // cannot commit. Keep the modal until a fresh, scoped action.
            ctx.data_mut(|d| d.insert_temp(key, sheet));
        }
    }
    true
}

#[cfg(test)]
mod w19_device_picker_tests {
    use super::*;

    #[test]
    fn w19_device_picker_never_accepts_stale_owner_login_page_frame_or_busy() {
        let scope = DeviceScope { owner: 701, login: 8, app: 83, visit: (12, 34),
            tab: GamePropertiesTab::Controller, viewport: egui::ViewportId::ROOT };
        assert!(device_scope_matches(scope, Some(scope), 44, 45));
        for other in [
            DeviceScope { owner: 702, ..scope },
            DeviceScope { login: 9, ..scope },
            DeviceScope { app: 84, ..scope },
            DeviceScope { visit: (13, 34), ..scope },
            DeviceScope { tab: GamePropertiesTab::Compatibility, ..scope },
        ] {
            assert!(!device_scope_matches(scope, Some(other), 44, 45));
        }
        assert!(!device_scope_matches(scope, None, 44, 45)); // busy, lost focus, ineligible, or overlay
        assert!(!device_scope_matches(scope, Some(scope), 44, 46));
        assert!(!device_scope_matches(scope, Some(scope), 44, 43));
    }

    #[test]
    fn w33_m511_device_tickets_are_taken_once_without_fabrication() {
        let ctx = egui::Context::default();
        let tab = GamePropertiesTab::Controller;
        let origin = DeviceOrigin::Properties(Id::unique("w33-m511-device"));
        let target = DeviceTarget::Face;
        let scope = DeviceScope {
            owner: 701,
            login: 8,
            app: 83,
            visit: (3, 9),
            tab,
            viewport: ctx.viewport_id(),
        };
        let request = DeviceOpen {
            owner: scope.owner,
            app: scope.app,
            target,
            frame: 41,
            visit: Some(scope.visit),
            tab,
            queued_at: 9,
            origin,
        };
        let sheet = DeviceSheet {
            scope,
            opened: 41,
            painted: 42,
            origin,
            parent: None,
            target,
            saved: client::device_emulation::DeviceEmulationPolicy::default(),
        };
        let open_key = device_open_key(&ctx);
        let sheet_key = device_sheet_key(&ctx);
        for (queued, painted) in [(false, false), (true, false), (false, true), (true, true)] {
            ctx.data_mut(|d| {
                if queued {
                    d.insert_temp(open_key, request);
                }
                if painted {
                    d.insert_temp(sheet_key, sheet.clone());
                }
            });
            let (opening, prior) = take_device_preferences(&ctx);
            assert_eq!(
                opening.map(|r| (r.owner, r.app, r.frame, r.visit)),
                queued.then_some((scope.owner, scope.app, 41, Some(scope.visit)))
            );
            assert_eq!(prior.map(|p| (p.scope, p.painted)), painted.then_some((scope, 42)));
            let (opening, prior) = take_device_preferences(&ctx);
            assert!(opening.is_none() && prior.is_none(), "a repeated pass never gets either ticket");
        }
    }

    #[test]
    fn w19_device_picker_cancel_returns_exact_native_four_openers() {
        let ctx = egui::Context::default();
        let app = 83;
        let owner = 701;
        let gear_row = Id::new("device-test-gear");
        let mut bp = BigPicture::default();
        bp.open(Page::Game(app), 1.0);
        bp.open(Page::GameManage(app), 2.0);
        let gear = GearReturn { frame: 1, owner, app, row: gear_row, scroll: Scroller::default(),
            root_row: Some(Id::new("device-test-root")), root_scroll: Scroller::default() };
        restore_device_opener(&mut bp, &ctx, DeviceOrigin::Gear(gear), Some(&Page::Game(app)), owner, app, 3.0);
        assert_eq!(bp.page(), Page::Game(app));
        let state = bp.game_gear_menu.as_ref().unwrap();
        assert!(state.view == GearMenuView::Manage);
        assert_eq!(state.focus.current, Some(gear_row));
        assert_eq!(state.root_return_focus, gear.root_row);

        for (i, target) in [DeviceTarget::Face, DeviceTarget::Preset].into_iter().enumerate() {
            let mut bp = BigPicture::default();
            bp.open(Page::Controller(app), 1.0);
            bp.open(Page::GameManage(app), 2.0);
            let row = Id::new((i, target == DeviceTarget::Face));
            restore_device_opener(&mut bp, &ctx, DeviceOrigin::Controller(row),
                Some(&Page::Controller(app)), owner, app, 3.0);
            assert_eq!(bp.page(), Page::Controller(app));
            assert_eq!(bp.focus.current, Some(row));
        }

        let mut bp = BigPicture::default();
        bp.open(Page::GameManage(app), 1.0);
        bp.manage.property_tab = GamePropertiesTab::Controller;
        let row = Id::unique(("properties-controller-face", app));
        restore_device_opener(&mut bp, &ctx, DeviceOrigin::Properties(row), None, owner, app, 3.0);
        assert_eq!(bp.page(), Page::GameManage(app));
        assert_eq!(bp.manage.property_tab, GamePropertiesTab::Controller);
        assert_eq!(bp.focus.current, Some(row));
    }

    #[test]
    fn w20_device_escape_before_and_after_paint_restores_each_exact_opener() {
        let owner = 701;
        let app = 83;
        for painted in [false, true] {
            for kind in 0..4 {
                let ctx = egui::Context::default();
                let row = Id::new(("synthetic-device-escape", kind));
                let mut bp = BigPicture::default();
                let gear = GearReturn { frame: 0, owner, app, row, scroll: Scroller::default(),
                    root_row: None, root_scroll: Scroller::default() };
                let origin = match kind {
                    0 => DeviceOrigin::Gear(gear),
                    1 | 2 => DeviceOrigin::Controller(row),
                    _ => DeviceOrigin::Properties(row),
                };
                let parent = match kind {
                    0 => Some(Page::Game(app)),
                    1 | 2 => Some(Page::Controller(app)),
                    _ => None,
                };
                if let Some(parent) = parent.clone() { bp.open(parent, 1.0); }
                bp.open(Page::GameManage(app), 2.0);
                let tab = if kind == 3 { GamePropertiesTab::Controller } else { GamePropertiesTab::General };
                bp.manage.property_tab = tab;
                let target = if kind == 1 || kind == 3 { DeviceTarget::Face } else { DeviceTarget::Preset };
                ctx.run_ui(egui::RawInput { focused: true, time: Some(2.1), ..Default::default() }, |ui| {
                    let frame = ctx.cumulative_frame_nr();
                    let open_key = device_open_key(&ctx);
                    let sheet_key = device_sheet_key(&ctx);
                    let scope = DeviceScope {
                        owner, login: 8, app, visit: device_visit(&bp), tab, viewport: ctx.viewport_id(),
                    };
                    if painted {
                        ctx.data_mut(|d| d.insert_temp(sheet_key, DeviceSheet {
                            scope, opened: frame, painted: frame, origin, parent: parent.clone(), target,
                            saved: client::device_emulation::DeviceEmulationPolicy::default(),
                        }));
                    } else {
                        if kind == 0 {
                            ctx.data_mut(|d| d.insert_temp(gear_destination_key(app), (owner, tab, frame)));
                        }
                        queue_device_preferences(&ctx, DeviceOpen { owner, app, target, frame,
                            visit: (kind != 0).then_some(scope.visit), tab, queued_at: 2.0_f64.to_bits(), origin });
                    }
                    bp.focus.begin(ui, None, true); // old A alongside Escape
                    assert!(dismiss_properties_dropdown_on_back(&mut bp, &ctx, Some(owner)));
                    assert_eq!(bp.page(), parent.clone().unwrap_or(Page::GameManage(app)));
                    if kind == 0 {
                        let menu = bp.game_gear_menu.as_ref().unwrap();
                        assert!(menu.view == GearMenuView::Manage);
                        assert_eq!(menu.focus.current, Some(row));
                        assert!(ctx.data(|d| d.get_temp::<GearPropertyDestination>(gear_destination_key(app))).is_none());
                    } else {
                        assert_eq!(bp.focus.current, Some(row));
                    }
                    assert!(!bp.focus.take_press());
                    let returned = device_visit(&bp);
                    assert!(dismiss_properties_dropdown_on_back(&mut bp, &ctx, Some(owner)));
                    assert_eq!(device_visit(&bp), returned, "duplicate pass cannot pop a second page");
                    assert!(ctx.data(|d| d.get_temp::<DeviceOpen>(open_key)).is_none());
                    assert!(ctx.data(|d| d.get_temp::<DeviceSheet>(sheet_key)).is_none());
                }).textures_delta.clear();
                ctx.run_ui(egui::RawInput::default(), |_| {
                    assert!(!dismiss_properties_dropdown_on_back(&mut bp, &ctx, Some(owner)),
                        "a fresh frame does not reuse the consumed Escape");
                }).textures_delta.clear();
            }
        }
    }

    #[test]
    fn w20_device_escape_retires_lost_authority_but_never_borrows_other_scope() {
        let owner = 701;
        let app = 83;
        for mismatch in 0..7 {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.open(Page::GameManage(app), 2.0);
            bp.manage.property_tab = GamePropertiesTab::Controller;
            ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let frame = ctx.cumulative_frame_nr();
                let sheet_key = device_sheet_key(&ctx);
                let visit = device_visit(&bp);
                let visible = Id::new("current-row");
                let opener = Id::new("stale-opener");
                let base = DeviceScope {
                    owner, login: 8, app, visit, tab: GamePropertiesTab::Controller, viewport: ctx.viewport_id(),
                };
                let (scope, painted, viewer) = match mismatch {
                    0 => (base, frame, None),
                    1 => (base, frame, Some(owner + 1)),
                    2 => (DeviceScope { tab: GamePropertiesTab::General, ..base }, frame, Some(owner)),
                    3 => (DeviceScope { app: app + 1, ..base }, frame, Some(owner)),
                    4 => (DeviceScope { visit: (visit.0 + 1, visit.1), ..base }, frame, Some(owner)),
                    5 => (DeviceScope { viewport: egui::ViewportId::from_hash_of("other"), ..base }, frame, Some(owner)),
                    _ => (base, frame + 1, Some(owner)),
                };
                ctx.data_mut(|d| d.insert_temp(sheet_key, DeviceSheet {
                    scope, opened: frame, painted, origin: DeviceOrigin::Properties(opener), parent: None,
                    target: DeviceTarget::Face, saved: client::device_emulation::DeviceEmulationPolicy::default(),
                }));
                bp.focus.current = Some(visible);
                bp.focus.begin(ui, None, true);
                assert_eq!(dismiss_properties_dropdown_on_back(&mut bp, &ctx, viewer), mismatch <= 2);
                assert_eq!(device_visit(&bp), visit);
                assert_eq!(bp.focus.current, Some(visible), "never restore any stale focus");
                if mismatch <= 2 {
                    assert!(!bp.focus.take_press());
                    assert!(ctx.data(|d| d.get_temp::<DeviceSheet>(sheet_key)).is_none());
                }
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w20_device_escape_prepaint_gear_requires_actual_typed_arrival() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let app = 83;
        let owner = 701;
        bp.open(Page::Game(app), 1.0);
        bp.open(Page::GameManage(app), 3.0); // not the dispatch at 2.0
        bp.manage.property_tab = GamePropertiesTab::General;
        ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |_| {
            let frame = ctx.cumulative_frame_nr();
            let origin = DeviceOrigin::Gear(GearReturn { frame, owner, app, row: Id::new("old-gear"),
                scroll: Scroller::default(), root_row: None, root_scroll: Scroller::default() });
            let tab = GamePropertiesTab::General;
            ctx.data_mut(|d| d.insert_temp(gear_destination_key(app), (owner, tab, frame)));
            queue_device_preferences(&ctx, DeviceOpen { owner, app, origin, frame, tab, visit: None,
                queued_at: 2.0_f64.to_bits(), target: DeviceTarget::Preset });
            assert!(!dismiss_properties_dropdown_on_back(&mut bp, &ctx, Some(owner)));
            assert_eq!(bp.page(), Page::GameManage(app));
            assert!(bp.game_gear_menu.is_none());
        }).textures_delta.clear();
    }

    #[test]
    fn w19_device_picker_only_four_presets_three_face_values_and_cancel() {
        use client::device_emulation::{DevicePreferenceChange, FaceButtonLayout};
        for (i, preset) in DEVICE_PRESETS.into_iter().enumerate() {
            assert_eq!(device_choice(DeviceTarget::Preset, i), Some(DevicePreferenceChange::Preset(preset)));
        }
        assert_eq!(device_choice(DeviceTarget::Preset, 4), None);
        assert_eq!(device_choice(DeviceTarget::Face, 0), Some(DevicePreferenceChange::Face(None)));
        assert_eq!(device_choice(DeviceTarget::Face, 1), Some(DevicePreferenceChange::Face(Some(FaceButtonLayout::Xbox))));
        assert_eq!(device_choice(DeviceTarget::Face, 2), Some(DevicePreferenceChange::Face(Some(FaceButtonLayout::Nintendo))));
        assert_eq!(device_choice(DeviceTarget::Face, 3), None);
    }
}

type GearPropertyDestination = (model::SteamId, GamePropertiesTab, u64);

fn gear_destination_key(id: AppId) -> Id {
    Id::unique(("gear-property-destination", id))
}

fn take_gear_destination(ctx: &egui::Context, owner: model::SteamId, id: AppId) -> Option<GamePropertiesTab> {
    let key = gear_destination_key(id);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        let destination = d.get_temp::<GearPropertyDestination>(key);
        d.remove::<GearPropertyDestination>(key);
        destination.and_then(|(captured_owner, tab, opened)| {
            (owner == captured_owner && frame.checked_sub(opened).is_some_and(|elapsed| elapsed <= 2))
                .then_some(tab)
        })
    })
}

// The controller page opens a fresh Properties visit, which resets the tab to
// General. Pass the destination across that refresh instead of setting the old tab.
#[derive(Clone, Copy)]
struct ControllerPropertyDestination {
    owner: model::SteamId,
    app: AppId,
    tab: GamePropertiesTab,
    frame: u64,
    visit: u64,
}

fn controller_destination_key() -> Id {
    Id::unique("controller-properties-destination")
}

pub(crate) fn open_controller_properties(
    bp: &mut BigPicture, ui: &Ui, owner: model::SteamId, app: AppId,
    tab: GamePropertiesTab, now: f64,
) {
    if owner == 0 || app == 0 || bp.page() != Page::Controller(app)
        || !matches!(tab, GamePropertiesTab::Controller | GamePropertiesTab::Compatibility)
        || !ui.is_enabled() || !super::super::handoff::focused(ui.ctx())
    {
        return;
    }
    bp.open(Page::GameManage(app), now);
    let ctx = ui.ctx();
    let request = ControllerPropertyDestination {
        owner, app, tab, frame: ctx.cumulative_frame_nr(), visit: bp.page_since.to_bits(),
    };
    ctx.data_mut(|d| d.insert_temp(controller_destination_key(), request));
    ctx.request_repaint();
}

fn restore_properties_destination(
    ctx: &egui::Context, bp: &mut BigPicture, owner: model::SteamId, app: AppId, fresh: bool,
) -> bool {
    let request = ctx.data_mut(|d| {
        let key = controller_destination_key();
        let request = d.get_temp::<ControllerPropertyDestination>(key);
        d.remove::<ControllerPropertyDestination>(key);
        request
    });
    if !fresh {
        return false;
    }
    let gear = take_gear_destination(ctx, owner, app);
    let controller = request.filter(|r| {
        owner != 0 && r.owner == owner && r.app == app
            && bp.page() == Page::GameManage(app)
            && bp.stack.iter().rev().nth(1) == Some(&Page::Controller(app))
            && bp.page_since.to_bits() == r.visit
            && ctx.cumulative_frame_nr().checked_sub(r.frame).is_some_and(|frames| frames <= 2)
    });
    if let Some(r) = controller {
        // The normal visit-scoped picker cleanup below also sees this handoff.
        // Never pass the opener's A/Enter through to the new tab body.
        bp.focus.take_press();
        bp.manage.property_tab = r.tab;
        bp.focus.redirect_direction(r.tab.id());
        return true;
    }
    if let Some(tab) = gear {
        bp.manage.property_tab = tab;
        bp.focus.current = Some(tab.id());
    }
    false
}

// A detail row opens a new Properties visit. This token carries just that
// destination, never the navigation input or permission to make DLC changes.
#[derive(Clone, Copy)]
struct DetailDlcDestination {
    owner: model::SteamId,
    epoch: u64,
    app: AppId,
    source_visit: u64,
    destination_visit: u64,
    arrived: u64,
    depth: usize,
    frame: u64,
    viewport: egui::ViewportId,
}

fn detail_dlc_destination_key() -> Id {
    Id::unique("detail-dlc-property-destination")
}

fn detail_dlc_fence_key(ctx: &egui::Context) -> Id {
    Id::unique(("detail-dlc-arrival-fence", ctx.viewport_id()))
}

pub(super) fn open_detail_dlc_properties(
    bp: &mut BigPicture, ui: &Ui, owner: model::SteamId, epoch: u64, app: AppId,
    source_visit: u64, source_arrived: u64, now: f64,
) {
    let ctx = ui.ctx();
    ctx.data_mut(|d| d.remove::<DetailDlcDestination>(detail_dlc_destination_key()));
    if owner == 0 || epoch == 0 || app == 0 || bp.page() != Page::Game(app)
        || bp.page_focus_epoch != source_visit || bp.page_since.to_bits() != source_arrived
        || bp.steam_detail_tab != super::detail::DetailTab::YourStuff
        || !ui.is_enabled() || !ui.is_visible() || ui.opacity() < 0.99
        || !super::super::handoff::focused(ctx) || ctx.will_discard()
    {
        return;
    }
    let depth = bp.stack.len();
    bp.open(Page::GameManage(app), now);
    if bp.stack.len() != depth + 1 || bp.page() != Page::GameManage(app)
        || bp.page_focus_epoch != source_visit.wrapping_add(1)
    {
        return;
    }
    let request = DetailDlcDestination {
        owner, epoch, app, source_visit, destination_visit: bp.page_focus_epoch,
        arrived: bp.page_since.to_bits(), depth: bp.stack.len(),
        frame: ctx.cumulative_frame_nr(), viewport: ctx.viewport_id(),
    };
    ctx.data_mut(|d| d.insert_temp(detail_dlc_destination_key(), request));
    ctx.request_repaint();
}

fn take_detail_dlc_destination(ctx: &egui::Context) -> Option<DetailDlcDestination> {
    ctx.data_mut(|d| {
        let key = detail_dlc_destination_key();
        let request = d.get_temp::<DetailDlcDestination>(key);
        d.remove::<DetailDlcDestination>(key);
        request
    })
}

fn detail_dlc_destination_current(
    request: DetailDlcDestination, ctx: &egui::Context, bp: &BigPicture,
    owner: model::SteamId, epoch: u64, app: AppId, fresh: bool, visible: bool,
) -> bool {
    fresh && visible && owner != 0 && epoch != 0 && app != 0
        && (request.owner, request.epoch, request.app) == (owner, epoch, app)
        && bp.page() == Page::GameManage(app) && bp.stack.len() == request.depth
        && bp.stack.iter().rev().nth(1) == Some(&Page::Game(app))
        && bp.page_focus_epoch == request.destination_visit
        && request.destination_visit == request.source_visit.wrapping_add(1)
        && bp.page_since.to_bits() == request.arrived && ctx.viewport_id() == request.viewport
        && ctx.cumulative_frame_nr().checked_sub(request.frame).is_some_and(|n| n <= 2)
}

type DetailDlcFence = (model::SteamId, u64, AppId, u64, u64, u64);

fn restore_detail_dlc_destination(
    ctx: &egui::Context, bp: &mut BigPicture, request: Option<DetailDlcDestination>,
    owner: model::SteamId, epoch: u64, app: AppId, fresh: bool, visible: bool,
) -> bool {
    let fence: DetailDlcFence = (owner, epoch, app, bp.page_focus_epoch,
        bp.page_since.to_bits(), ctx.cumulative_frame_nr());
    let key = detail_dlc_fence_key(ctx);
    if request.is_some_and(|r| detail_dlc_destination_current(r, ctx, bp, owner, epoch, app, fresh, visible)) {
        ctx.data_mut(|d| d.insert_temp(key, fence));
    }
    // Discarded/repeated layout passes in this same arrival frame must not
    // transfer the detail opener's confirm, shoulder or touch edge.
    let arrived = visible && ctx.data(|d| d.get_temp::<DetailDlcFence>(key) == Some(fence));
    if arrived {
        bp.manage.property_tab = GamePropertiesTab::Dlc;
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
        bp.focus.redirect_direction(GamePropertiesTab::Dlc.id());
    }
    arrived
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PropertyLanguageAccess {
    Hidden,
    ReadOnly,
    Deferred(game_language::LanguageHold),
    Select,
}

fn property_language_access(
    app: Option<&model::OwnedApp>, has_snapshot: bool, saved: &str, has_installed_language: bool,
) -> PropertyLanguageAccess {
    let Some(app) = app else { return PropertyLanguageAccess::Hidden };
    // The native selector can clear an existing preference even after the
    // catalog removes its option. An installed language alone is only a readout.
    if has_snapshot && (!saved.is_empty() || !client::game_language::choices(app).is_empty()) {
        PropertyLanguageAccess::Select
    } else if has_installed_language {
        PropertyLanguageAccess::ReadOnly
    } else {
        PropertyLanguageAccess::Hidden
    }
}

fn live_property_language_access(
    base: PropertyLanguageAccess, scoped: bool, input_ready: bool, hold: Option<game_language::LanguageHold>,
) -> PropertyLanguageAccess {
    use PropertyLanguageAccess::{Deferred, ReadOnly, Select};
    if base != Select {
        base
    } else if !scoped {
        ReadOnly
    } else if let Some(hold) = hold {
        Deferred(hold)
    } else if input_ready {
        Select
    } else {
        ReadOnly
    }
}

/// Prefer native depot choices, never infer a writable game language from UI locale.
fn property_language_tokens(app: &model::OwnedApp, saved: &str) -> (Vec<String>, usize) {
    let mut codes = vec![String::new()]; // clear the per-game override
    codes.extend(client::game_language::choices(app));
    let current = client::game_language::canonical_token(saved).unwrap_or_else(|| saved.to_owned());
    let selected = codes.iter().position(|code| code.eq_ignore_ascii_case(&current)).unwrap_or(usize::MAX);
    (codes, selected)
}

fn property_language_label(saved: &str) -> String {
    if saved.is_empty() {
        return t!("Keep game language").into();
    }
    let canonical = client::game_language::canonical_token(saved);
    game_language::label(canonical.as_deref().unwrap_or(saved)).to_owned()
}

/// A preference alone never witnesses the language installed in the selected copy.
fn property_language_readout(access: PropertyLanguageAccess, saved: &str, installed: Option<&str>, available: Option<bool>) -> String {
    let installed = installed.and_then(client::game_language::canonical_token);
    if matches!(access, PropertyLanguageAccess::Hidden | PropertyLanguageAccess::ReadOnly) {
        return installed.as_deref().map(game_language::label)
            .unwrap_or_else(|| t!("Unavailable")).to_owned();
    }
    if saved.trim().is_empty() {
        return match installed.as_deref() {
            Some(code) => format!("{} / {}", t!("Keep game language"), game_language::label(code)),
            None => t!("Keep game language").to_owned(),
        };
    }
    let selected = client::game_language::canonical_token(saved);
    let state = if selected.is_some() && installed == selected { t!("Installed") } else if available == Some(false) { t!("Unavailable") } else { t!("Pending") };
    format!("{} / {state}", property_language_label(saved))
}

fn property_language_compact_caption(
    access: PropertyLanguageAccess, saved: &str, installed: Option<&str>, available: Option<bool>,
) -> String {
    if matches!(access, PropertyLanguageAccess::Select | PropertyLanguageAccess::Deferred(_))
        && saved.trim().is_empty() && let Some(code) = installed.and_then(client::game_language::canonical_token)
    {
        return game_language::label(&code).to_owned();
    }
    property_language_readout(access, saved, installed, available)
}

#[test]
fn w50_property_language_compact_caption_does_not_invent_a_policy_or_effective_language() {
    let select = PropertyLanguageAccess::Select;
    let installed = Some("schinese");
    assert_eq!(property_language_compact_caption(select, "", installed, None), game_language::label("schinese"));
    let detailed = property_language_readout(select, "", installed, None);
    assert!(detailed.contains(t!("Keep game language")) && detailed.contains(game_language::label("schinese")));
    assert_eq!(property_language_compact_caption(select, "", None, None), t!("Keep game language"));
    assert!(property_language_compact_caption(select, "english", installed, Some(true)).contains(t!("Pending")));
    assert!(property_language_compact_caption(select, "french", installed, Some(false)).contains(t!("Unavailable")));
    assert_eq!(property_language_compact_caption(PropertyLanguageAccess::ReadOnly, "", installed, None),
        game_language::label("schinese"));
}

#[cfg(test)]
#[test]
fn w11_property_language_separates_follow_pending_and_install_receipt() {
    let access = PropertyLanguageAccess::Select;
    let pending = property_language_readout(access, "schinese", Some("english"), Some(true));
    assert!(pending.contains(t!("Pending")));
    assert!(!pending.contains(t!("Installed")));
    assert!(property_language_readout(access, "zh-CN", Some("schinese"), Some(true)).contains(t!("Installed")));
    assert!(property_language_readout(access, "english", None, None).contains(t!("Pending")));
    assert!(property_language_readout(access, "french", Some("english"), Some(false)).contains(t!("Unavailable")));
    assert!(!property_language_readout(access, "french", Some("english"), Some(false)).contains(t!("Installed")));
    let follow = property_language_readout(access, "", Some("english"), None);
    assert!(follow.contains(t!("Keep game language")) && follow.contains(game_language::label("english")));
    assert_eq!(property_language_readout(PropertyLanguageAccess::ReadOnly, "schinese", Some("english"), None),
        game_language::label("english"));
}

#[test]
fn w52_property_language_busy_readout_keeps_only_the_current_saved_choice() {
    use game_language::LanguageHold::{Downloading, Playing};
    use PropertyLanguageAccess::{Deferred, ReadOnly, Select};
    let saved = "french";
    let mounted = Some("english");

    for hold in [Playing, Downloading] {
        let scoped = property_preference_epoch(Some(11), 11, 21).is_some();
        let access = live_property_language_access(Select, scoped, false, Some(hold));
        assert_eq!(access, Deferred(hold));
        let pending = property_language_readout(access, saved, mounted, Some(true));
        assert!(pending.contains(game_language::label(saved)) && pending.contains(t!("Pending")));
        assert!(!pending.contains(t!("Installed")));
    }
    for (owner, live, epoch) in [(None, 11, 21), (Some(11), 12, 21), (Some(11), 11, 0)] {
        let scoped = property_preference_epoch(owner, live, epoch).is_some();
        let access = live_property_language_access(Select, scoped, false, Some(Playing));
        assert_eq!(access, ReadOnly);
        assert_eq!(property_language_readout(access, saved, mounted, Some(true)), game_language::label("english"));
    }

    let resumed = live_property_language_access(Select, true, true, None);
    assert_eq!(resumed, Select);
    assert!(property_language_readout(resumed, saved, mounted, Some(true)).contains(t!("Pending")));
    assert!(property_language_readout(resumed, saved, Some(saved), Some(true)).contains(t!("Installed")));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PropertyPerformance {
    Loading,
    NotSaved,
    Unavailable,
    Resolved(client::perf_profile::ProfileScope, client::perf_profile::PerformanceProfile),
}

impl PropertyPerformance {
    fn resolve(store: &client::perf_profile::ProfileStore, status: client::perf_profile::LoadStatus, id: AppId) -> Self {
        use client::perf_profile::LoadStatus;
        match status {
            LoadStatus::Loaded if id != 0 => {
                Self::Resolved(store.active_scope(Some(id)), store.active_profile(Some(id)))
            }
            // The passive reader returns synthetic defaults when no file exists;
            // those are not proof that a global profile has been saved.
            LoadStatus::Missing if id != 0 => Self::NotSaved,
            _ => Self::Unavailable,
        }
    }
}

/// Read-only rows: a painter is sufficient; there is no focus item or action.
fn paint_property_performance(
    painter: &egui::Painter, first: Rect, readout: PropertyPerformance, s: f32,
) -> f32 {
    paint_property_performance_inner(painter, first, readout, s, false)
}

fn paint_property_performance_inner(
    painter: &egui::Painter, first: Rect, readout: PropertyPerformance, s: f32, card_style: bool,
) -> f32 {
    let total_rows = if matches!(readout, PropertyPerformance::Resolved(..)) { 10 } else { 2 };
    let mut rect = first;
    let mut row_idx = 0usize;
    let mut row = |label: &str, value: &str| {
        if card_style {
            let visible = rect.intersect(painter.clip_rect());
            if visible.is_positive() {
                let row_p = painter.with_clip_rect(visible);
                let pad = (12.0 * s).min(rect.width() * 0.08);
                let inner_w = (rect.width() - 2.0 * pad).max(1.0);
                let val_font = w::font(SpTypography::ACTIVITY_META * s);
                let val_w = paint::text_width(&row_p, value, val_font.clone()).min(inner_w * 0.55);
                let lbl_w = (inner_w - val_w - 12.0 * s).max(1.0);
                paint::line(
                    &row_p, pos2(rect.left() + pad, rect.center().y), Align2::LEFT_CENTER,
                    label, w::font(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL, lbl_w,
                );
                paint::line(
                    &row_p, pos2(rect.right() - pad, rect.center().y), Align2::RIGHT_CENTER,
                    value, val_font, SpPalette::HIGH_EMPHASIS, val_w.max(1.0),
                );
                if row_idx + 1 < total_rows {
                    row_p.line_segment(
                        [pos2(rect.left() + pad, rect.bottom() - 0.5), pos2(rect.right() - pad, rect.bottom() - 0.5)],
                        Stroke::new(1.0, SpPalette::FIELD_SEPARATOR),
                    );
                }
            }
        } else {
            primitives::sp_row_info(painter, rect, label, value, s);
        }
        row_idx += 1;
        rect = rect.translate(vec2(0.0, first.height()));
    };
    match readout {
        PropertyPerformance::Resolved(scope, profile) => {
            use client::perf_profile::{ProfileScope, ScalingFilter, ScalingMode};
            let scope = match scope {
                ProfileScope::Global => t!("Global profile").to_owned(),
                ProfileScope::PerGame(app) => t!("Per-game · App {id}", id = app).to_owned(),
            };
            // Keep the saved-only status separate from the potentially long
            // scope caption, so a clipped narrow row does not imply live telemetry.
            row(t!("Performance profile"), &scope);
            row(t!("Status"), &format!("{} · {}", t!("Saved"), t!("Read-only")));
            let fps = profile.fps_limit.as_u32().map_or_else(|| t!("Off").to_owned(), |value| format!("{value} FPS"));
            let refresh = profile.refresh_target.as_hz().map_or_else(|| t!("Auto").to_owned(), |value| format!("{value} Hz"));
            row(t!("FPS limit"), &fps);
            row(t!("Refresh rate"), &refresh);
            row(t!("Allow tearing"), if profile.allow_tearing { t!("On") } else { t!("Off") });
            // These are persisted preferences resolved by the same provider,
            // not a claim that Gamescope, a GPU or live telemetry applied them.
            row(t!("Performance overlay level"), &profile.overlay_level.as_u8().to_string());
            row(t!("Scaling mode"), match profile.scaling_mode {
                ScalingMode::Auto => t!("Auto"),
                ScalingMode::Integer => t!("Integer"),
                ScalingMode::Fit => t!("Fit"),
                ScalingMode::Fill => t!("Fill"),
                ScalingMode::Stretch => t!("Stretch"),
            });
            row(t!("Scaling filter"), match profile.scaling_filter {
                ScalingFilter::Linear => t!("Linear"),
                ScalingFilter::Nearest => t!("Nearest"),
                ScalingFilter::Integer => t!("Integer"),
                ScalingFilter::Fsr => "FSR",
            });
            row(t!("Sharpness"), &profile.sharpness.to_string());
            row(t!("Half-rate shading"), if profile.half_rate_shading { t!("On") } else { t!("Off") });
        }
        PropertyPerformance::Loading => row(t!("Performance profile"), t!("Loading…")),
        PropertyPerformance::NotSaved => row(t!("Performance profile"), t!("Not set")),
        PropertyPerformance::Unavailable => row(t!("Performance profile"), t!("Unavailable")),
    }
    if !matches!(readout, PropertyPerformance::Resolved(..)) {
        // A missing or unavailable store still has a passive status surface;
        // never invent the resolved fields or imply that this is an editor.
        row(t!("Status"), t!("Read-only"));
    }
    rect.top()
}

type PerformanceReadScope = (model::SteamId, AppId, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScopedPerformance {
    scope: PerformanceReadScope,
    token: u64,
    last_painted_frame: u64,
    value: PropertyPerformance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PerformanceRead {
    Display(PropertyPerformance),
    Request(u64),
}

fn property_performance_key() -> Id {
    Id::unique("properties-performance-readonly")
}

fn performance_contiguous(last: u64, frame: u64) -> bool {
    frame.checked_sub(last).is_some_and(|gap| gap <= 1)
}

/// One passive request per continuously visible account/AppID/visit. A new
/// token is needed even when a view closes and reopens in the same frame.
fn begin_property_performance_read(ctx: &egui::Context, scope: PerformanceReadScope) -> PerformanceRead {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
    let key = property_performance_key();
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        if let Some(mut active) = d.get_temp::<ScopedPerformance>(key)
            && active.scope == scope && performance_contiguous(active.last_painted_frame, frame)
        {
            active.last_painted_frame = frame;
            d.insert_temp(key, active);
            return PerformanceRead::Display(active.value);
        }
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        d.insert_temp(key, ScopedPerformance {
            scope, token, last_painted_frame: frame, value: PropertyPerformance::Loading,
        });
        PerformanceRead::Request(token)
    })
}

fn finish_property_performance_read(
    ctx: &egui::Context, scope: PerformanceReadScope, token: u64, value: PropertyPerformance,
) -> bool {
    let key = property_performance_key();
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        let Some(mut active) = d.get_temp::<ScopedPerformance>(key).filter(|active| {
            active.scope == scope && active.token == token && active.value == PropertyPerformance::Loading
        }) else { return false };
        if !performance_contiguous(active.last_painted_frame, frame) {
            // The page stopped painting without reaching its own cleanup.
            // Never delete a newer request while retiring this expired token.
            d.remove::<ScopedPerformance>(key);
            return false;
        }
        if value == PropertyPerformance::Loading { return false; }
        active.value = value;
        d.insert_temp(key, active);
        true
    })
}

fn retire_property_performance(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<ScopedPerformance>(property_performance_key()));
}

fn property_performance(f: &Frame<'_>, ctx: &egui::Context, scope: PerformanceReadScope) -> PropertyPerformance {
    let token = match begin_property_performance_read(ctx, scope) {
        PerformanceRead::Display(value) => return value,
        PerformanceRead::Request(token) => token,
    };
    let ctx = ctx.clone();
    f.app._rt.spawn_blocking(move || {
        let (store, status) = client::perf_profile::read_local_profiles();
        let value = PropertyPerformance::resolve(&store, status, scope.1);
        if finish_property_performance_read(&ctx, scope, token, value) {
            ctx.request_repaint();
        }
    });
    PropertyPerformance::Loading
}

/// Active submenu level inside the `⚙` Gear Context Menu (`BasicContextMenuModal`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GearMenuView {
    #[default]
    Root,
    AddToCollection,
    Manage,
    Developer,
    RemoveFromCollection,
}

// Continuous, complete geometry and exact row meaning, tied to the real
// login and overlay visit. No cached visual receipt grants an action.
#[derive(Clone, Debug, PartialEq)]
struct GearRowWitness {
    owner: model::SteamId,
    epoch: u64,
    app: AppId,
    view: GearMenuView,
    visit: u64,
    id: Id,
    row: GearMenuRowSpec,
    rect: Rect,
    clip: Rect,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GearContact { Mouse, Touch(egui::TouchDeviceId, egui::TouchId) }
#[derive(Clone)]
struct GearTap {
    witness: GearRowWitness,
    contact: GearContact,
    origin: Pos2,
}
#[derive(Default)]
struct GearInputGuard {
    frame: Option<u64>,
    previous: Vec<GearRowWitness>,
    observed: Vec<GearRowWitness>,
    tap: Option<GearTap>,
    consumed: bool,
    drag_blocked: bool,
}
impl GearInputGuard {
    fn begin(&mut self, frame: u64) -> bool {
        if self.frame == Some(frame) {
            self.observed.clear();
            return false;
        }
        if self.frame.and_then(|f| f.checked_add(1)) == Some(frame) {
            self.previous = std::mem::take(&mut self.observed);
        } else {
            self.previous.clear();
            self.observed.clear();
            self.tap = None;
        }
        self.frame = Some(frame);
        self.consumed = false;
        self.drag_blocked = false;
        true
    }
    fn continuous(&self, witness: &GearRowWitness) -> bool {
        self.previous.iter().any(|old| old == witness)
    }
}
fn gear_full_rect(rect: Rect, clip: Rect) -> bool {
    primitives::rect_is_finite(rect) && primitives::rect_is_finite(clip)
        && rect.is_positive() && clip.is_positive() && clip.contains_rect(rect)
}
fn gear_guarded_row(view: GearMenuView, row: &GearMenuRowSpec) -> bool {
    row.host_intent.is_some() || view == GearMenuView::Manage
        || (view == GearMenuView::Root && matches!(row.key, "favorite" | "manage" | "play_ready"))
}

// Raw touch plus Wayland's projected primary mouse event are one tap.
fn gear_contact_edges(events: &[egui::Event], witness: &GearRowWitness, prior: Option<GearTap>)
    -> (Option<GearTap>, bool)
{
    use egui::{Event, PointerButton, TouchPhase};
    let rect = witness.rect;
    let has_touch = events.iter().any(|e| matches!(e, Event::Touch { .. }))
        || prior.as_ref().is_some_and(|p| matches!(p.contact, GearContact::Touch(..)));
    let mut down = prior;
    let mut released = false;
    let mut bad = false;
    let valid = |p: &GearTap, contact: GearContact, pos: Pos2| {
        p.contact == contact && rect.contains(pos) && p.origin.distance(pos) < 8.0
    };
    let begin = |contact, origin| GearTap { witness: witness.clone(), contact, origin };
    for e in events {
        match *e {
            Event::WindowFocused(false) => bad = true,
            Event::Touch { device_id, id, phase, pos, .. } => {
                let contact = GearContact::Touch(device_id, id);
                match phase {
                    TouchPhase::Start if down.is_none() && rect.contains(pos) && !released => down = Some(begin(contact, pos)),
                    TouchPhase::Move if down.as_ref().is_some_and(|p| valid(p, contact, pos)) => (),
                    TouchPhase::End if down.as_ref().is_some_and(|p| valid(p, contact, pos)) && !released => {
                        released = true; down = None;
                    }
                    _ => bad = true,
                }
            }
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } if !has_touch => {
                if pressed && down.is_none() && rect.contains(pos) && !released {
                    down = Some(begin(GearContact::Mouse, pos));
                } else if !pressed && down.as_ref().is_some_and(|p| valid(p, GearContact::Mouse, pos)) && !released {
                    released = true; down = None;
                } else { bad = true; }
            }
            Event::PointerMoved(pos) if !has_touch && down.as_ref().is_some_and(|p| !valid(p, GearContact::Mouse, pos)) => bad = true,
            Event::PointerGone if !has_touch && down.is_some() => bad = true,
            _ => (),
        }
    }
    if bad { (None, false) } else { (down, released) }
}

/// Overlay state for the `⚙` Game Gear Context Menu
/// (owned by `BigPicture::game_gear_menu`, synced with `FocusArbitratorState`).
pub(crate) struct GameGearMenuState {
    pub app_id: AppId,
    // A retained Gear stack belongs to its original account and app, not the next model.
    bound_owner: Option<model::SteamId>,
    login: Option<(model::SteamId, u64)>,
    login_retired: bool,
    visit: u64,
    input_guard: GearInputGuard,
    accepted_confirm: bool,
    pub view: GearMenuView,
    pub focus: Focus,
    pub scroll: Scroller,
    pub opened_at: f64,
    pending_dir: Option<Dir>,
    pending_press: bool,
    submenu_back_pending: bool,
    submenu_back_frame: Option<u64>,
    root_return_focus: Option<Id>,
    root_return_scroll: Scroller,
    pub(super) gap6_legend: bool,
    detail_legend: bool,
    account_privacy: super::super::screens::account_privacy::Panel,
    account_privacy_scope: Option<AccountPrivacyScope>,
    account_privacy_projection: Option<(AccountPrivacyStatus, u64, bool)>,
    account_privacy_read: Option<(AccountPrivacyScope, u64)>,
    account_privacy_origin: Option<(u64, u64)>,
}

impl GameGearMenuState {
    pub(crate) fn retire_account_privacy(&mut self) {
        self.account_privacy.retire();
        self.account_privacy_scope = None;
        self.account_privacy_projection = None;
        self.account_privacy_read = None;
        self.account_privacy_origin = None;
        self.input_guard.previous.retain(|w| w.row.key != "account_privacy");
        self.input_guard.observed.retain(|w| w.row.key != "account_privacy");
        if self.input_guard.tap.as_ref().is_some_and(|t| t.witness.row.key == "account_privacy") {
            self.input_guard.tap = None;
        }
    }

    /// Called only by the actual Gear overlay owner before painting.
    /// No automatic Get on entering Manage; the guarded Privacy row sets
    /// one request which this same still-visible visit may consume next.
    pub(crate) fn sync_account_privacy(&mut self, bp: &BigPicture, ui: &Ui, f: &Frame,
        model: &GameGearMenuModel) {
        if self.view != GearMenuView::Manage || model.host.is_none() || model.is_soundtrack
            || model.app_id != self.app_id || self.login_retired || !bp.is_steam_skin()
            || bp.in_game() || !bp.active || f.app.demo || f.app.exiting
            || bp.pin_modal_open() || bp.is_lock_screen_active() || bp.launch_dialog
            || bp.menu.is_some() || bp.quick_access.is_some() || bp.osk_open()
            || !ui.is_enabled() || !ui.is_visible() || ui.opacity() < 0.99
            || !super::super::handoff::focused(ui.ctx()) || ui.ctx().will_discard() {
            self.retire_account_privacy();
            return;
        }
        let state = &f.app.state;
        // An unavailable receipt is not a public game; it only projects a
        // read-only reason. Actual actions require the live personal scope.
        let origin = (bp.page_focus_epoch, bp.page_since.to_bits());
        let scope = self.login.filter(|(owner, epoch)| *owner == state.steam_id
            && *epoch == state.launch_epoch).map(|(owner, epoch)| AccountPrivacyScope {
                owner, epoch, app: self.app_id,
                visit: Id::new(("gear-account-privacy", self.visit, self.opened_at.to_bits(),
                    origin, ui.ctx().viewport_id())),
            }).filter(|scope| scope.current(state));
        let frame = ui.ctx().cumulative_frame_nr();
        self.account_privacy.enter(scope, frame);
        self.account_privacy_scope = scope;
        self.account_privacy_origin = scope.map(|_| origin);
        if let Some((requested, revision)) = self.account_privacy_read.take()
            && scope == Some(requested) && self.account_privacy.revision() == revision {
            self.account_privacy.read(requested, &f.app.client, state);
        }
        let status = self.account_privacy.status(state);
        self.account_privacy_projection = Some((status, self.account_privacy.revision(), scope.is_some()));
        if self.account_privacy.waiting() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    pub(super) fn footer_back_label(&self, language: i18n::Lang) -> &'static str {
        let fallback = if self.view == GearMenuView::Root {
            t!("Close", @lang language)
        } else {
            t!("Back", @lang language)
        };
        gear_detail_profile::caption(self.detail_legend && language == i18n::Lang::SimplifiedChinese,
            "back", fallback)
    }

    pub(crate) fn new(app_id: AppId, now: f64) -> Self {
        Self {
            app_id,
            bound_owner: None,
            login: None,
            login_retired: false,
            visit: 1,
            input_guard: GearInputGuard::default(),
            accepted_confirm: false,
            view: GearMenuView::Root,
            focus: Focus::default(),
            scroll: Scroller::default(),
            opened_at: if now.is_finite() { now } else { 0.0 },
            pending_dir: None,
            pending_press: false,
            submenu_back_pending: false,
            submenu_back_frame: None,
            root_return_focus: None,
            root_return_scroll: Scroller::default(),
            gap6_legend: false,
            detail_legend: false,
            account_privacy: Default::default(),
            account_privacy_scope: None,
            account_privacy_projection: None,
            account_privacy_read: None,
            account_privacy_origin: None,
        }
    }

    /// The actual overlay owner supplies the session epoch; even a
    /// same-account re-login retires this old visit.
    pub(crate) fn observe_login(&mut self, owner: model::SteamId, epoch: u64) {
        if self.login.is_some_and(|bound| bound != (owner, epoch)) {
            self.login_retired = true;
            self.retire_input();
        } else if owner != 0 && epoch != 0 {
            self.login = Some((owner, epoch));
        } else {
            self.retire_input(); // no authenticated proof for a guarded row
        }
    }

    /// Consumed by the overlay owner immediately after the actual draw.
    /// A pointer click has its own confirmed sound and cannot set this.
    pub(crate) fn take_accepted_confirm(&mut self) -> bool {
        std::mem::take(&mut self.accepted_confirm)
    }

    fn retire_input(&mut self) {
        self.retire_account_privacy();
        self.visit = self.visit.wrapping_add(1);
        self.input_guard = GearInputGuard::default();
        self.accepted_confirm = false;
        self.scroll.cancel_drawer_gesture();
        self.pending_press = false;
        self.pending_dir = None;
        self.focus.take_press();
    }

    /// Handle overlay-exclusive presses: `B` pops submenu (`AddToCollection`/`Manage`) back to `Root`,
    /// and returns `true` to close the modal only when already on `Root`.
    pub(crate) fn handle_press(&mut self, press: Press, _now: f64) -> bool {
        match press {
            Press::B => {
                if self.view != GearMenuView::Root {
                    self.pop_submenu();
                    false
                } else {
                    true
                }
            }
            Press::Start => true,
            Press::Move(dir) => {
                self.pending_dir = Some(dir);
                false
            }
            Press::A => {
                if !self.submenu_back_pending {
                    self.pending_press = true;
                }
                false
            }
            Press::Scroll(delta) => {
                self.scroll.target += f32::from(delta) * 48.0;
                false
            }
            _ => false,
        }
    }

    fn push_submenu(&mut self, next: GearMenuView, return_id: Id) {
        self.retire_input();
        self.pending_dir = None;
        self.pending_press = false;
        self.root_return_focus = Some(return_id);
        self.root_return_scroll = self.scroll;
        self.view = next;
        // The child must not navigate, activate or draw the previous list's focus.
        self.focus = Focus::default();
        self.scroll = Scroller::default();
    }

    fn pop_submenu(&mut self) {
        self.retire_input();
        self.submenu_back_pending = true;
        self.view = GearMenuView::Root;
        self.focus = Focus::default();
        self.focus.current = self.root_return_focus.take();
        self.scroll = std::mem::take(&mut self.root_return_scroll);
        self.pending_dir = None;
        self.pending_press = false;
    }
}

/// One-shot return from an actual Gear activation. Never replay a chosen action.
#[derive(Clone, Copy)]
pub(crate) struct GearReturn {
    frame: u64,
    owner: model::SteamId,
    app: AppId,
    row: Id,
    scroll: Scroller,
    root_row: Option<Id>,
    root_scroll: Scroller,
}

impl GearReturn {
    fn key(app: AppId) -> Id { Id::unique(("uninstall-origin-gear", app)) }

    pub(crate) fn take(ctx: &egui::Context, owner: model::SteamId, app: AppId) -> Option<Self> {
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| {
            let key = Self::key(app);
            let entry = d.get_temp::<Self>(key);
            d.remove::<Self>(key);
            entry.filter(|e| e.owner == owner && e.app == app
                && frame.saturating_sub(e.frame) <= 2)
        })
    }

    pub(crate) fn restore(self, bp: &mut BigPicture, owner: model::SteamId, app: AppId, now: f64) -> bool {
        if self.owner != owner || self.app != app || bp.page() != Page::GameManage(app)
            || bp.stack.iter().rev().nth(1) != Some(&Page::Game(app)) { return false; }
        bp.back(now);
        if bp.page() != Page::Game(app) { return false; }
        bp.open_game_gear_menu(app, now);
        let Some(state) = bp.game_gear_menu.as_mut() else { return false };
        state.view = GearMenuView::Manage;
        state.focus.current = Some(self.row);
        state.scroll = self.scroll;
        state.root_return_focus = self.root_row;
        state.root_return_scroll = self.root_scroll;
        true
    }
}

/// One toggleable local collection row inside `GearMenuView::AddToCollection` (ARM64 Shelf JSON only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GearLocalCollectionRow {
    pub group_key: u64,
    pub name: String,
    pub count: usize,
    pub is_member: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GearHostState {
    Absent, Installed, Downloading, Launching, Running, Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GearHostAction {
    Play, Install, Update, Downloads, Resume, RunningDetails, CancelLaunch, Uninstall,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GearHostReceipt {
    pub key: Id,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub volume: Option<local::odin_storage::LibraryId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GearHostModel {
    pub state: GearHostState,
    pub primary: Option<GearHostAction>,
    pub show_primary: bool,
    pub can_uninstall: bool,
    pub receipt: GearHostReceipt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GearStorageAction { Browse, Move, Choose }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GearStorageHold { Running, Downloading, Busy }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GearStorageCopy {
    pub(crate) app: AppId,
    pub(crate) root: std::path::PathBuf,
    pub(crate) dir: std::path::PathBuf,
    state: model::InstallState,
    updated: Option<u64>,
    size: u64,
}

impl From<&model::InstalledGame> for GearStorageCopy {
    fn from(game: &model::InstalledGame) -> Self {
        Self { app: game.app_id, root: game.library.clone(), dir: game.install_dir.clone(),
            state: game.state, updated: game.last_updated, size: game.size_on_disk }
    }
}

/// Visible and live storage views must agree exactly, not just by label,
/// rectangle, path or an AppID. The same proof also travels with the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GearStorageView<V> {
    pub(crate) account: (model::SteamId, u64, u64),
    pub(crate) app: AppId,
    pub(crate) visit: (u64, u64),
    pub(crate) access: (u8, bool),
    pub(crate) revision: (u64, u64, u64),
    pub(crate) selected: Option<GearStorageCopy>,
    pub(crate) candidates: Vec<GearStorageCopy>,
    pub(crate) volumes: Vec<(std::path::PathBuf, V)>,
    pub(crate) browse: bool,
    pub(crate) move_install: bool,
    pub(crate) choose: bool,
    pub(crate) move_hold: Option<GearStorageHold>,
}

impl<V: Eq> GearStorageView<V> {
    fn permits(&self, action: GearStorageAction) -> bool {
        match action {
            GearStorageAction::Browse => self.browse,
            GearStorageAction::Move => self.move_install && self.move_hold.is_none(),
            GearStorageAction::Choose => self.choose,
        }
    }

    pub(crate) fn accepts(&self, action: GearStorageAction, live: &Self) -> bool {
        self.permits(action) && self == live
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) type GearStorageVolume = local::odin_storage::LibraryId;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) type GearStorageVolume = ();
pub(crate) type GearStorageTicket = std::sync::Arc<GearStorageView<GearStorageVolume>>;

/// Read-only context model for the `⚙` Gear Context Menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GameGearMenuModel {
    /// Verified detail-page gear, not the Home/Library keyboard F9 surface.
    pub detail_gear: bool,
    /// Verified gap6 keyboard root only. Some(true) is a live, playable local copy.
    pub gap6_keyboard_play: Option<bool>,
    /// Steam host projection only; native shortcuts keep their own menu and owner.
    pub host: Option<GearHostModel>,
    pub storage: Option<GearStorageTicket>,
    pub app_id: AppId,
    pub title: String,
    pub is_soundtrack: bool,
    pub installed: bool,
    pub favorite: bool,
    pub hidden: bool,
    /// None if the local privacy backend cannot accept this action.
    pub private: Option<bool>,
    pub can_open_controller: bool,
    pub can_manage_controller_defaults: bool,
    pub can_reset_controller_defaults: bool,
    pub can_move_install: bool,
    pub has_multiple_copies: bool,
    pub can_manage_local_collections: bool,
    pub local_collections: Vec<GearLocalCollectionRow>,
    pub steam_account: model::SteamId,
    pub steam_static_rows: Vec<(String, String, bool)>,
    pub steam_read_only_collections: Vec<String>,
}

/// Pure user intent emitted by [`draw_gear_menu`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GameGearAction {
    PlayReadyCopy(AppId),
    Host(AppId, GearHostAction, GearHostReceipt),
    ToggleFavorite(AppId),
    ToggleLocalCollection { app_id: AppId, group_key: u64, member: bool },
    OpenLocalCollectionsManager(AppId),
    BrowseLocalFiles(AppId),
    OpenMoveInstall(AppId),
    OpenChooseInstalledCopy(AppId),
    NativeStorage(GearStorageAction, GearStorageTicket),
    ToggleHidden(AppId),
    TogglePrivate(AppId),
    OpenAccountPrivacy(AccountPrivacyScope, (u64, u64)),
    OpenControllerLayout(AppId),
    OpenUninstallConfirm(AppId),
    OpenProperties(AppId, GamePropertiesTab),
    OpenStorePage(AppId),
    OpenSupport(AppId),
}

/// Pure descriptor for a single row inside `GameGearMenu` (headlessly unit-testable, including
/// Soundtrack safety invariant verification).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GearMenuRowSpec {
    pub key: &'static str,
    pub label: String,
    pub has_submenu: bool,
    pub danger: bool,
    pub checked: Option<bool>,
    /// Stable focus identity only; no Steam mutation intent is representable.
    steam_key: Option<String>,
    local_collection_intent: Option<(u64, bool)>,
    host_intent: Option<(GearHostAction, GearHostReceipt)>,
    storage_intent: Option<(GearStorageAction, GearStorageTicket)>,
    privacy_revision: Option<u64>,
    unavailable: bool,
}

/// Build the exact Gear Menu rows for `(model, view)`, enforcing strict Soundtrack safety
/// (Soundtracks NEVER emit `Play`, `Uninstall`, `Move`, `Compatibility`, `Controller`, or `Properties…`).
#[cfg(test)]
pub(crate) fn build_gear_menu_rows(
    model: &GameGearMenuModel,
    view: GearMenuView,
) -> Vec<GearMenuRowSpec> {
    gear_rows_for_language(model, view, i18n::language())
}

fn gear_rows_for_language(
    model: &GameGearMenuModel, view: GearMenuView, language: i18n::Lang,
) -> Vec<GearMenuRowSpec> {
    let native_zh = model.detail_gear && language == i18n::Lang::SimplifiedChinese;
    let caption = |key, fallback| gear_detail_profile::caption(native_zh, key, fallback);
    let mut favorite = gear_row("favorite", if model.favorite {
        caption("remove_favorite", t!("Remove from Favorites", @lang language))
    } else {
        caption("favorite", t!("Add to Favorites", @lang language))
    });
    favorite.checked = Some(model.favorite);
    let back = || gear_row("back", caption("back", t!("Back", @lang language)));

    if model.is_soundtrack {
        // Never expose app-management intents on a Soundtrack.
        let mut rows = vec![favorite];
        if model.installed {
            rows.push(gear_row("browse", t!("Browse files", @lang language)));
        }
        rows.push(gear_row("store", t!("Store Page", @lang language)));
        rows.push(gear_row("support", t!("Support", @lang language)));
        return rows;
    }

    match view {
        GearMenuView::Root => {
            let mut rows = Vec::new();
            if let Some(host) = &model.host {
                use GearHostAction as A;
                let displayed = host.primary.filter(|a| host.show_primary
                    || (*a == A::Play && model.gap6_keyboard_play == Some(true)))
                    .and_then(|action| Some((action, match action {
                        A::Play => ("play_ready", t!("Play", @lang language)),
                        A::Install => ("host_install", t!("Install", @lang language)),
                        A::Update => ("host_update", t!("Update", @lang language)),
                        A::Downloads => ("host_downloads", t!("View Downloads", @lang language)),
                        A::Resume => ("host_resume", t!("Resume", @lang language)),
                        A::RunningDetails => ("host_running", t!("Game details", @lang language)),
                        A::CancelLaunch => ("host_cancel_launch", t!("Cancel launch", @lang language)),
                        A::Uninstall => return None,
                    })));
                if let Some((action, (key, label))) = displayed {
                    let mut row = gear_row(key, label);
                    row.host_intent = Some((action, host.receipt.clone()));
                    rows.push(row);
                } else if host.show_primary && host.state == GearHostState::Launching {
                    // Unticketed Steam/local prep may be observed but never activated.
                    rows.push(gear_row("host_launch_status", t!("Preparing to launch…", @lang language)));
                }
            } else if model.gap6_keyboard_play == Some(true) && model.installed {
                rows.push(gear_row("play_ready", t!("Play", @lang language)));
            }
            rows.push(favorite);
            // Steam rows have a read-only overview. Local shelves remain editable.
            let can_edit_collections = model.can_manage_local_collections;
            if can_edit_collections || !model.steam_static_rows.is_empty() || !model.steam_read_only_collections.is_empty() {
                let label = if can_edit_collections { caption("collections", t!("Add to collection", @lang language)) } else { t!("Collections", @lang language) };
                rows.push(gear_submenu("collections", label));
            }
            if can_open_remove_collections(model) {
                rows.push(gear_submenu("remove_collections", caption("remove_collections", t!("Remove from collection", @lang language))));
            }
            rows.push(gear_submenu("manage", t!("Manage", @lang language)));
            if model.can_manage_controller_defaults {
                rows.push(gear_submenu("developer", caption("developer", t!("Developer", @lang language))));
            }
            rows.push(gear_row("properties", t!("Properties…", @lang language)));
            rows.push(gear_row("cancel", t!("Cancel", @lang language)));
            rows
        }
        GearMenuView::AddToCollection => {
            let mut rows = vec![back()];
            if model.can_manage_local_collections {
                for col in &model.local_collections {
                    rows.push(local_collection_row("local_collection", col, !col.is_member));
                }
                rows.push(gear_submenu("manage_local_collections", t!("Local collections", @lang language)));
            }
            append_read_only_collection_rows(&mut rows, model, false, language);
            rows
        }
        GearMenuView::RemoveFromCollection => {
            let mut rows = Vec::new();
            if model.can_manage_local_collections {
                for col in model.local_collections.iter().filter(|col| col.is_member) {
                    rows.push(local_collection_row("remove_local_collection", col, false));
                }
            }
            if model.detail_gear {
                append_read_only_collection_rows(&mut rows, model, true, language);
            }
            rows.push(back());
            rows
        }
        GearMenuView::Manage => {
            let mut hide = gear_row("hide", if model.hidden {
                caption("unhide", t!("Unhide this game", @lang language))
            } else {
                t!("Hide this game", @lang language)
            });
            hide.checked = Some(model.hidden);
            let mut rows = vec![hide];
            if let Some(private) = model.private {
                let mut row = gear_row("private", if private {
                    caption("unprivate", t!("Unmark as private", @lang language))
                } else {
                    t!("Mark as private", @lang language)
                });
                row.checked = Some(private);
                rows.push(row);
            }
            if model.installed {
                if model.host.as_ref().is_none_or(|host| host.can_uninstall) {
                    let mut uninstall = gear_row("uninstall", t!("Uninstall", @lang language));
                    uninstall.danger = true;
                    uninstall.host_intent = model.host.as_ref().map(|host|
                        (GearHostAction::Uninstall, host.receipt.clone()));
                    rows.push(uninstall);
                }
                rows.push(gear_storage_row(model, GearStorageAction::Browse, "browse",
                    t!("Browse local files", @lang language), language));
            }
            if model.can_open_controller {
                rows.push(gear_row("controller", t!("Controller layout", @lang language)));
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                rows.push(gear_row("device_preferences", t!("Device emulation preset", @lang language)));
            }
            // Keep functional Aurora-specific operations after the core Steam actions.
            if model.installed && model.can_move_install {
                rows.push(gear_storage_row(model, GearStorageAction::Move, "move",
                    t!("Move install folder", @lang language), language));
            }
            if model.has_multiple_copies {
                rows.push(gear_storage_row(model, GearStorageAction::Choose, "choose_copy",
                    t!("Choose an installed copy", @lang language), language));
            }
            rows.push(back());
            rows
        }
        GearMenuView::Developer => {
            let mut rows = Vec::new();
            if model.can_manage_controller_defaults {
                // Existing app-specific path only; never invent a Steam-only destructive action.
                let label = if model.can_reset_controller_defaults { t!("Preview or reset controller layout", @lang language) } else { t!("Controller layout", @lang language) };
                rows.push(gear_row("controller", label));
            }
            rows.push(back());
            rows
        }
    }
}

fn append_read_only_collection_rows(rows: &mut Vec<GearMenuRowSpec>, model: &GameGearMenuModel, members_only: bool, language: i18n::Lang) {
    for (id, name, member) in &model.steam_static_rows {
        if members_only && !*member { continue; }
        rows.push(GearMenuRowSpec {
            checked: Some(*member), steam_key: Some(id.clone()),
            ..gear_row("steam_collection_readonly", &format!("{name} - {}", t!("Read only", @lang language)))
        });
    }
    // Offline/device/filter-backed rows never mutate Steam VDFs or cloud rules.
    for name in &model.steam_read_only_collections {
        let mut row = gear_row("steam_collection_readonly", &format!("{name} · {}", t!("Read only", @lang language)));
        row.checked = Some(true);
        rows.push(row);
    }
}

fn can_open_remove_collections(model: &GameGearMenuModel) -> bool {
    gear_detail_profile::show_remove(
        model.detail_gear, can_remove_local_collection(model), model.can_manage_local_collections,
        model.steam_static_rows.iter().any(|(_, _, member)| *member)
            || !model.steam_read_only_collections.is_empty(),
    )
}

fn can_remove_local_collection(model: &GameGearMenuModel) -> bool {
    model.can_manage_local_collections && model.local_collections.iter().any(|col| col.is_member)
}

fn gear_row(key: &'static str, label: &str) -> GearMenuRowSpec {
    GearMenuRowSpec {
        key, label: label.to_owned(), has_submenu: false, danger: false, checked: None,
        steam_key: None, local_collection_intent: None, host_intent: None,
        storage_intent: None, privacy_revision: None, unavailable: false,
    }
}

fn gear_storage_row(
    model: &GameGearMenuModel, action: GearStorageAction, key: &'static str, label: &str,
    language: i18n::Lang,
) -> GearMenuRowSpec {
    let mut row = gear_row(key, label);
    if let Some(ticket) = &model.storage {
        if ticket.permits(action) {
            row.storage_intent = Some((action, ticket.clone()));
        } else {
            row.unavailable = true;
            let reason = match (action, ticket.move_hold) {
                (GearStorageAction::Move, Some(GearStorageHold::Running)) =>
                    t!("Available when no game is running", @lang language),
                (GearStorageAction::Move, Some(GearStorageHold::Downloading)) => t!("Downloading", @lang language),
                (GearStorageAction::Move, Some(GearStorageHold::Busy)) => t!("Busy", @lang language),
                _ => t!("Unavailable", @lang language),
            };
            row.label = format!("{label} · {reason}");
        }
    }
    row
}

fn gear_submenu(key: &'static str, label: &str) -> GearMenuRowSpec {
    GearMenuRowSpec { has_submenu: true, ..gear_row(key, label) }
}

fn local_collection_row(key: &'static str, col: &GearLocalCollectionRow, member: bool) -> GearMenuRowSpec {
    GearMenuRowSpec {
        checked: Some(col.is_member), local_collection_intent: Some((col.group_key, member)),
        ..gear_row(key, &format!("{} ({})", col.name, col.count))
    }
}

fn gear_row_id(app_id: AppId, view: GearMenuView, key: &'static str, ordinal: usize) -> Id {
    // Capability-gated rows may appear or disappear before a submenu closes.
    // The surviving singleton's focus ID must not change with its old ordinal.
    let ordinal = if key == "steam_collection_readonly" { ordinal } else { 0 };
    Id::unique(("sp-gear-row", app_id, view as u8, key, ordinal))
}

fn gear_rendered_row_id(
    model: &GameGearMenuModel, view: GearMenuView, row: &GearMenuRowSpec, ordinal: usize,
) -> Id {
    if let Some((group_key, _)) = row.local_collection_intent {
        // A refresh may reorder or remove shelves between the last paint and A.
        // The prior row must never become a different writable shelf.
        Id::unique(("sp-gear-local", model.steam_account, model.app_id, view as u8, group_key))
    } else if let Some(key) = &row.steam_key {
        Id::unique(("sp-gear-static", model.steam_account, model.app_id, view as u8, key))
    } else {
        gear_row_id(model.app_id, view, row.key, ordinal)
    }
}

fn gear_storage_selection_retired(
    app: AppId, view: GearMenuView, current: Option<Id>, rows: &[GearMenuRowSpec],
) -> bool {
    view == GearMenuView::Manage && ["browse", "move", "choose_copy"].into_iter().any(|key|
        current == Some(gear_row_id(app, view, key, 0))
            && !rows.iter().any(|row| row.key == key && !row.unavailable))
}

fn gear_collection_selection_retired(
    model: &GameGearMenuModel, view: GearMenuView, current: Option<Id>, rows: &[GearMenuRowSpec],
) -> bool {
    // The outer menu owns no cached authority to redirect an A after retirement.
    matches!(view, GearMenuView::AddToCollection | GearMenuView::RemoveFromCollection)
        && current.is_some_and(|id| !rows.iter().enumerate().any(|(i, row)| {
            gear_rendered_row_id(model, view, row, i) == id
        }))
}

fn gear_row_icon(key: &'static str, checked: Option<bool>) -> Option<&'static str> {
    match key {
        "play_ready" => Some(icons::PLAY),
        "back" => Some(icons::CARET_LEFT),
        "favorite" => Some(icons::STAR),
        "collections" | "remove_collections" | "manage_local_collections" => Some(icons::TAG),
        "local_collection" | "remove_local_collection" => Some(if checked == Some(true) { icons::CHECK } else { icons::TAG }),
        "steam_static" => Some(if checked == Some(true) { icons::CHECK } else { icons::TAG }),
        "steam_collection_readonly" => Some(icons::LOCK),
        "manage" | "device_preferences" => Some(icons::SLIDERS),
        "browse" => Some(icons::FOLDER),
        "move" => Some(icons::DRIVES),
        "choose_copy" => Some(icons::COPY),
        "hide" => Some(if checked == Some(true) { icons::EYE } else { icons::EYE_SLASH }),
        "private" | "account_privacy" => Some(icons::EYE_SLASH),
        "controller" => Some(icons::CONTROLLER),
        "developer" | "properties" => Some(icons::GEAR),
        "uninstall" => Some(icons::TRASH),
        "store" => Some(icons::STORE),
        "support" => Some(icons::QUESTION),
        "cancel" => Some(icons::BACK),
        _ => None,
    }
}

// Official `tb1d1.detail.gear-menu.layout.json` / RE-3: `2px #000000` group
// separators before `Properties…` / `Cancel` in Root, before/after the core
// Manage trio, and separating `Back` in Gear submenus.
fn gear_gap_after(rows: &[GearMenuRowSpec], index: usize, view: GearMenuView) -> bool {
    let Some(next) = rows.get(index + 1) else { return false };
    match view {
        GearMenuView::Root => matches!(next.key, "properties" | "cancel"),
        GearMenuView::Manage => matches!(next.key, "uninstall")
            || (matches!(rows[index].key, "hide" | "account_privacy" | "private" | "uninstall")
                && !matches!(next.key, "account_privacy" | "private" | "uninstall")),
        GearMenuView::AddToCollection => rows[index].key == "back" || next.key == "manage_local_collections",
        GearMenuView::RemoveFromCollection | GearMenuView::Developer => next.key == "back",
    }
}

fn gear_group_count(rows: &[GearMenuRowSpec], view: GearMenuView) -> usize {
    (0..rows.len()).filter(|&i| gear_gap_after(rows, i, view)).count()
}

/// Overflowing Aurora-only actions scroll in place instead of displacing the
/// child panel away from its parent. Only child items are interactive.
fn gear_manage_side_layout(
    bounds: Rect, list: super::modals::FlatContextList,
    root: &[GearMenuRowSpec], anchor: usize, children: &[GearMenuRowSpec],
) -> Option<(Rect, Rect)> {
    let parent_h = list.body_height(root.len(), gear_group_count(root, GearMenuView::Root));
    if bounds.width() < 2.5 * list.width
        || list.width < paint::MIN_HIT_TARGET_PX
        || bounds.height() < parent_h + list.caption + 2.0 * list.margin
        || anchor >= root.len() || children.is_empty()
    {
        return None;
    }
    let gaps_before = (0..anchor).filter(|&i| gear_gap_after(root, i, GearMenuView::Root)).count();
    // Do not promote an unrelated local action into the native aperture
    // when this game lacks private/install capability. Its row remains in
    // the same content and is reachable by scrolling or D-pad.
    let core = children.iter().take_while(|row| matches!(row.key, "hide" | "account_privacy" | "private" | "uninstall")).count();
    if core == 0 { return None; }
    let core_gaps = (0..core.saturating_sub(1)).filter(|&i| gear_gap_after(children, i, GearMenuView::Manage)).count();
    let min_child_h = list.body_height(core, core_gaps);
    gear_manage_paint::side_panels(
        bounds,
        list.centered(bounds, parent_h),
        gear_manage_paint::SideMetrics {
            width: list.width, row_h: list.row_h, margin: list.margin, center_bias: list.center_bias,
        },
        list.body_height(anchor, gaps_before),
        min_child_h,
    )
}

/// Authoritative SteamOS `⚙` Gear Context Menu renderer (drawn inside `drawer_screen`).
/// Returns `(Option<GameGearAction>, close_menu)`.

/// Shared by the modal body and its paint-only header strip. Keep the body's
/// layout and outside-click rectangles below the same header boundary.
fn gear_menu_bounds(screen: Rect, s: f32) -> Rect {
    let header_h = chrome::header_height(screen, s);
    Rect::from_min_max(
        pos2(screen.left(), (screen.top() + header_h).min(screen.bottom())),
        screen.max,
    )
}

fn gear_open_extent(now: f64, opened_at: f64, reduced_motion: bool) -> (f32, bool) {
    if reduced_motion || !now.is_finite() || !opened_at.is_finite() {
        (1.0, false)
    } else {
        let raw = ((now - opened_at).max(0.0) as f32 / 0.22).clamp(0.0, 1.0);
        (focus::ease(raw), raw < 1.0)
    }
}

/// Official SteamOS `D01` `BasicContextMenuModal` scrim alpha (`rgba(0, 0, 0, 0.85)`,
/// `0.85 * 255 = 216.75 -> 217`), matching `tb1d1.detail.gear-menu.layout.json` Node 1
/// and `tb1d2.properties.*.dropdown-*.layout.json` Node 1.
const GEAR_D01_SCRIM_ALPHA: f32 = 217.0;

fn paint_gear_header_scrim(p: &egui::Painter, screen: Rect, body: Rect, extent: f32) {
    if !primitives::rect_is_finite(screen) || !primitives::rect_is_finite(body) || !extent.is_finite() {
        return;
    }
    let band = Rect::from_min_max(screen.min, pos2(screen.right(), body.top()))
        .intersect(screen)
        .intersect(p.clip_rect());
    let alpha = (GEAR_D01_SCRIM_ALPHA * extent.clamp(0.0, 1.0)).round() as u8;
    if band.is_positive() && alpha > 0 {
        // The blocked header uses the same D01 0.85 scrim as the modal backdrop.
        // This layer contains no hit target and cannot overlap a menu row.
        p.with_clip_rect(band).rect_filled(band, CornerRadius::ZERO, Color32::from_black_alpha(alpha));
    }
}

pub(crate) fn paint_launcher_detail_gear_header(
    bp: &mut super::super::BigPicture, ui: &Ui, screen: Rect, scale: f32, now: f64,
    state: &GameGearMenuState, mode: Option<ViewScalePreference>,
) {
    let launcher = bp.is_steam_skin() && !bp.in_game();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if launcher { qa_tool_properties::gear_visit(bp, ui, state.app_id, state.opened_at); }
    paint_launcher_detail_gear_header_if_eligible(
        bp, ui, screen, scale, now, state, launcher, mode,
    );
}

fn qa84_gear_backdrop_key() -> Id {
    Id::unique("launcher-detail-gear-d01-veil")
}

#[cfg(test)]
fn paint_qa84_detail_gear_backdrop(
    ui: &Ui, drawer: Rect, scale: f32, extent: f32, app: AppId,
) -> bool {
    paint_qa84_detail_gear_backdrop_scoped(ui, drawer, scale, extent, app, false)
}

fn paint_qa84_detail_gear_backdrop_scoped(
    ui: &Ui, drawer: Rect, scale: f32, extent: f32, app: AppId, standard_text_scale: bool,
) -> bool {
    let viewport = ui.max_rect();
    let p = ui.painter();
    if ui.ctx().viewport_id() != egui::ViewportId::ROOT
        || p.opacity() < 0.999
        || !viewport.is_finite()
        || !viewport.is_positive()
        || viewport.min != drawer.min
        || viewport.right() != drawer.right()
        || viewport.bottom() < drawer.bottom()
        || p.clip_rect().intersect(viewport) != viewport
    {
        return false;
    }
    // Official SteamOS tb1d1.detail.gear-menu.layout.json Node 1: one D01
    // (.85 / 3 CSS px blur) ModalOverlayBackground over the full viewport for
    // both Gear Root and its Manage side-submenu.
    super::modal_backdrop_gl::paint_dialog_backdrop(p, viewport, scale, extent);
    // The backdrop and actual rows consume this exact same-pass scale;
    // never infer Auto from the incoming (possibly capped) page scale.
    let stamp = (ui.ctx().cumulative_pass_nr(), app, drawer, standard_text_scale, scale);
    ui.ctx().data_mut(|d| d.insert_temp(qa84_gear_backdrop_key(), Some(stamp)));
    true
}

#[cfg(test)]
fn take_qa84_detail_gear_backdrop(ui: &Ui, drawer: Rect, app: AppId) -> bool {
    take_qa84_detail_gear_backdrop_scoped(ui, drawer, app).is_some()
}

fn take_qa84_detail_gear_backdrop_scoped(ui: &Ui, drawer: Rect, app: AppId) -> Option<(bool, f32)> {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.ctx()
        .data_mut(|d| d.remove_temp::<Option<(u64, AppId, Rect, bool, f32)>>(qa84_gear_backdrop_key()).flatten())
        .and_then(|(stamped_pass, stamped_app, stamped_drawer, standard_text, scale)| {
            (stamped_pass == pass && stamped_app == app && stamped_drawer == drawer)
                .then_some((standard_text, scale))
        })
}

fn paint_launcher_detail_gear_header_if_eligible(
    bp: &mut super::super::BigPicture, ui: &Ui, screen: Rect, scale: f32, now: f64,
    state: &GameGearMenuState, steam_launcher: bool, mode: Option<ViewScalePreference>,
) {
    let s = primitives::sanitize_scale(scale);
    let acc = bp.settings.ensure_accessibility_loaded();
    let high_contrast = acc.high_contrast;
    let standard_text_scale = acc.ui_text_scale_pct == 100;
    let standard = steam_launcher && standard_text_scale && !high_contrast;
    let auto = mode.is_some_and(ViewScalePreference::is_auto);
    let root = super::detail_body_paint::standard_auto_root_scale(
        ui.ctx().content_rect(), screen, ui.ctx().pixels_per_point(),
        standard, auto,
        super::chrome::root_launcher_geometry_scale(ui.ctx()),
    );
    // Decide whether this is a wide launcher surface independently of manual
    // magnification: crossing 480 CSS px must not drop the full-screen scrim.
    let room_scale = root.unwrap_or_else(|| properties_reference_scale(
        ui.max_rect(), screen, s, ui.ctx().pixels_per_point(), standard,
    ));
    let backdrop_scale = if use_panel_css_reference(standard, mode) { room_scale } else { s };
    if !steam_launcher
        || !primitives::rect_is_finite(screen)
        || screen.width() < 760.0 * room_scale
        || screen.height() < 480.0 * room_scale
        || bp.menu.is_some()
        || bp.quick_access.is_some()
        || bp.library_filter_drawer.is_some()
        || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.osk_open()
        || bp.shortcut_picker.is_some()
        || high_contrast
    {
        return;
    }
    let extent = gear_open_extent(now, state.opened_at, paint::is_reduced_motion_ctx(ui.ctx())).0;
    let body = gear_menu_bounds(screen, backdrop_scale);
    if body.height() >= 152.0 * backdrop_scale
        && paint_qa84_detail_gear_backdrop_scoped(
            ui, screen, backdrop_scale, extent, state.app_id, standard_text_scale,
        )
    {
        return;
    }
    paint_gear_header_scrim(ui.painter(), screen, body, extent);
}

// Cache display rows, never interaction or a destructive decision. Compare the complete
// read-only model (not a lossy projection), including owner, capabilities and collections.
struct GearRowCache {
    model: GameGearMenuModel,
    language: i18n::Lang,
    account_privacy: Option<(AccountPrivacyStatus, u64, bool)>,
    rows: Vec<GearMenuRowSpec>,
    gaps: Vec<bool>,
    groups: usize,
}

fn gear_header_title(
    model: &GameGearMenuModel, view: GearMenuView, row_count: usize, language: i18n::Lang,
) -> &str {
    let native_zh = model.detail_gear && language == i18n::Lang::SimplifiedChinese;
    let caption = |key, fallback| gear_detail_profile::caption(native_zh, key, fallback);
    match view {
        GearMenuView::Root if !model.title.trim().is_empty() => &model.title,
        GearMenuView::Root | GearMenuView::Manage => t!("Manage", @lang language),
        GearMenuView::AddToCollection if native_zh && !model.can_manage_local_collections =>
            t!("Collections", @lang language),
        GearMenuView::AddToCollection => caption("collections", t!("Add to collection", @lang language)),
        GearMenuView::RemoveFromCollection if model.detail_gear && row_count == 1 =>
            t!("Nothing here yet", @lang language),
        GearMenuView::RemoveFromCollection => caption("remove_collections", t!("Remove from collection", @lang language)),
        GearMenuView::Developer => caption("developer", t!("Developer", @lang language)),
    }
}

fn cached_gear_rows(ui: &Ui, model: &GameGearMenuModel, view: GearMenuView) -> std::sync::Arc<GearRowCache> {
    cached_gear_rows_with_privacy(ui, model, view, None)
}

fn cached_gear_rows_with_privacy(ui: &Ui, model: &GameGearMenuModel, view: GearMenuView,
    account_privacy: Option<(AccountPrivacyStatus, u64, bool)>) -> std::sync::Arc<GearRowCache> {
    let id = Id::unique(("sp-gear-row-model-v1", view as u8));
    let language = i18n::language();
    // Real account readback is intentionally not stored in the generic
    // egui row cache. Only the live Gear owner may retain that readback.
    if account_privacy.is_none()
        && let Some(hit) = ui.ctx().data(|d| d.get_temp::<std::sync::Arc<GearRowCache>>(id))
        .filter(|item| item.language == language && &item.model == model && item.account_privacy.is_none()) {
        return hit;
    }
    let mut rows = gear_rows_for_language(model, view, language);
    if let Some((status, revision, allowed)) = account_privacy.filter(|_| view == GearMenuView::Manage
        && model.host.is_some() && !model.is_soundtrack) {
        // Keep the existing Local-only private row and its identity. The new
        // account row is a separate read/inspect route, never local mutation.
        let mut row = gear_row("account_privacy", &format!("{}: {}",
            t!("Steam game privacy", @lang language), status.label_for_lang(language)));
        row.privacy_revision = Some(revision);
        row.unavailable = !allowed || matches!(status, AccountPrivacyStatus::Loading | AccountPrivacyStatus::Applying);
        row.has_submenu = allowed && matches!(status, AccountPrivacyStatus::Ready { .. });
        let index = rows.iter().position(|r|r.key=="hide").map_or(0, |i| i + 1);
        rows.insert(index, row);
    }
    let gaps: Vec<_> = (0..rows.len()).map(|i| gear_gap_after(&rows, i, view)).collect();
    let groups = gaps.iter().filter(|g| **g).count();
    let entry = std::sync::Arc::new(GearRowCache { model: model.clone(), language, account_privacy, rows, gaps, groups });
    if account_privacy.is_none() { ui.ctx().data_mut(|d| d.insert_temp(id, entry.clone())); }
    entry
}

#[inline]
fn record_qa_focus_label(id: Id, rect: Rect, clip: Rect, focused: bool, label: &str) {
    let qa_rect = if clip.is_positive() {
        rect.intersect(clip)
    } else {
        rect
    };
    if qa_rect.is_positive() {
        super::super::qa_state::record_focus_label(id, qa_rect, label);
    } else if focused && rect.is_positive() {
        super::super::qa_state::record_focus_label(id, rect, label);
    }
}

pub(crate) fn draw_gear_menu(
    state: &mut GameGearMenuState,
    ui: &mut Ui,
    screen: Rect,
    scale: f32,
    now: f64,
    stick_delta: f32,
    model: &GameGearMenuModel,
) -> (Option<GameGearAction>, bool) {
    state.accepted_confirm = false; // expires at the next draw/pass
    let frame_s = primitives::sanitize_scale(scale);
    if !primitives::rect_is_finite(screen) {
        return (None, false);
    }
    if state.login_retired || state.app_id != model.app_id
        || state.login.is_some_and(|(owner, _)| owner != model.steam_account)
        || state.bound_owner.is_some_and(|owner| owner != model.steam_account) {
        state.retire_input();
        return (None, true);
    }
    state.bound_owner = Some(model.steam_account);

    let backdrop_stamp = take_qa84_detail_gear_backdrop_scoped(ui, screen, state.app_id);
    // Draw and interact at the exact scale of this pass's Detail scrim. Reapplying
    // the Auto calibration here silently shrinks a committed Manual menu.
    let detail_eligible = model.detail_gear && !model.is_soundtrack;
    let s = backdrop_stamp.filter(|(standard, _)| detail_eligible && *standard)
        .map_or(frame_s, |(_, painted_scale)| painted_scale);

    if (model.is_soundtrack && state.view != GearMenuView::Root)
        || (state.view == GearMenuView::RemoveFromCollection && !can_open_remove_collections(model))
        || (state.view == GearMenuView::Developer && !model.can_manage_controller_defaults)
    {
        state.pop_submenu();
    }

    let bounds = gear_menu_bounds(screen, s);
    if !primitives::rect_is_finite(bounds) {
        return (None, false);
    }

    // B owns the return edge. Keep it through every egui pass of this frame
    // so a batched A or pointer event cannot reopen the child from its parent.
    let frame = ui.ctx().cumulative_frame_nr();
    if std::mem::take(&mut state.submenu_back_pending) {
        state.submenu_back_frame = Some(frame);
    }
    let input_retired = state.submenu_back_frame == Some(frame);
    let view = state.view;
    let current = cached_gear_rows_with_privacy(ui, model, view, state.account_privacy_projection);
    let rows = current.rows.as_slice();
    use super::modals::{FlatContextList, paint_flat_context_caption, paint_flat_context_gap};
    let mut list = FlatContextList::new(bounds, s);
    let gap6_root = model.gap6_keyboard_play.is_some() && !model.is_soundtrack && view == GearMenuView::Root;
    state.gap6_legend = gap6_root;
    state.detail_legend = model.detail_gear && !model.is_soundtrack;
    if gap6_root {
        // Fit the menu to both the UI density and the actual available width.
        let unit = (s * 0.55).min(bounds.width() / 560.0);
        list.width = (532.0 * unit).min(bounds.width() - 2.0 * list.margin);
        list.row_h = (91.5 * unit).max(paint::MIN_HIT_TARGET_PX);
        list.gap = 4.0 * unit;
        list.center_bias = 8.0 * unit;
    }
    let header_title = gear_header_title(model, view, rows.len(), current.language);

    let parent_rows = (view == GearMenuView::Manage && !model.is_soundtrack)
        .then(|| cached_gear_rows(ui, model, GearMenuView::Root));
    let side = parent_rows.as_ref().and_then(|root| {
        let active = root.rows.iter().position(|row| row.key == "manage")?;
        gear_manage_side_layout(bounds, list, &root.rows, active, rows)
    });
    let external_title = !model.is_soundtrack && side.is_none() && bounds.height() >= 152.0 * s;
    let flat = external_title || side.is_some();
    let row_h = if flat { list.row_h } else { paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s) };
    let pad_y = if flat { 0.0 } else { 8.0 * s };
    let content_h = if flat {
        list.body_height(rows.len(), current.groups)
    } else {
        pad_y * 2.0 + rows.len() as f32 * row_h
    };
    let card_rect = if let Some((_, child)) = side {
        child
    } else if external_title {
        list.centered(bounds, content_h)
    } else {
        let min_w = SpMetrics::CONTEXT_MENU_MIN_WIDTH * s;
        let max_w = (420.0 * s).min((bounds.width() - 32.0 * s).max(min_w));
        let card_w = (360.0 * s).clamp(min_w.min(bounds.width()), max_w.min(bounds.width()));
        let title_bar_h = 52.0 * s;
        let max_card_h = (bounds.height() - 32.0 * s).max(title_bar_h + row_h).min(bounds.height());
        Rect::from_center_size(bounds.center(), vec2(card_w, (title_bar_h + content_h).min(max_card_h)))
    };

    let (extent, animating) = gear_open_extent(now, state.opened_at, paint::is_reduced_motion_ctx(ui.ctx()));
    if animating {
        ui.ctx().request_repaint();
    }

    let qa84_backdrop = backdrop_stamp.is_some()
        && model.detail_gear
        && flat;
    let paint_flat_shadow = |painter: &egui::Painter, rect: Rect| {
        let shadow = egui::epaint::Shadow {
            offset: [0, (10.0 * s).clamp(0.0, 127.0) as i8],
            blur: (32.0 * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: Color32::from_black_alpha((171.0 * extent.clamp(0.0, 1.0)).round() as u8),
        };
        painter.with_clip_rect(bounds).add(shadow.as_shape(rect, CornerRadius::ZERO));
    };
    if qa84_backdrop {
        paint_flat_shadow(ui.painter(), card_rect);
    }
    let modal_chrome = if qa84_backdrop {
        super::modals::flat_context_shell_with_scrim(ui, bounds, bounds, card_rect, extent, 0.0)
    } else if flat {
        super::modals::flat_context_shell_with_scrim(
            ui, bounds, bounds, card_rect, extent, GEAR_D01_SCRIM_ALPHA,
        )
    } else {
        primitives::sp_modal_shell(ui, bounds, card_rect, extent, Some(header_title), s)
    };
    let p = ui.painter().with_clip_rect(bounds);
    if let (Some((parent, _)), Some(root)) = (side, parent_rows.as_ref()) {
        if qa84_backdrop {
            paint_flat_shadow(ui.painter(), parent);
        }
        gear_manage_paint::paint_parent(
            ui.painter(), bounds, parent, list.row_h, list.gap, s,
            root.rows.iter().enumerate().map(|(i, row)| gear_manage_paint::ParentRow {
                label: &row.label,
                manage: row.key == "manage",
                submenu: row.has_submenu,
                gap_after: gear_gap_after(&root.rows, i, GearMenuView::Root),
            }),
        );
        paint_flat_context_caption(&p, parent, parent.right(), header_title, s);
    } else if external_title {
        paint_flat_context_caption(&p, card_rect, card_rect.center().x, header_title, s);
    }

    let exact_core_aperture = side.is_some();
    let row_id = |row: &GearMenuRowSpec, idx| gear_rendered_row_id(model, view, row, idx);
    let viewport = modal_chrome.content_rect;
    let body_clip = viewport.intersect(bounds).intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    if gear_storage_selection_retired(model.app_id, view, state.focus.current, rows) {
        state.retire_input();
        state.focus.clear_page_geometry();
        state.focus.current = Some(gear_row_id(model.app_id, view, "back", 0));
        state.focus.by_pointer = false;
    }
    // A preselected row on first layout (e.g. restoring Manage) may be past
    // the native three-row aperture. Set its initial scroll before hit-testing
    // and painting. On subsequent frames a clipped A still only reveals the row.
    if exact_core_aperture && body_clip.height() >= row_h && state.pending_dir.is_none()
        && let Some(focused) = state.focus.current.filter(|id| !state.focus.exists(*id))
        && let Some(idx) = rows.iter().enumerate().position(|(i, row)| row_id(row, i) == focused)
    {
        let top = current.gaps[..idx].iter().fold(0.0, |y, &gap| {
            y + row_h + if gap { list.gap } else { 0.0 }
        });
        let min_scroll = (top + row_h - body_clip.height()).max(0.0).min(top);
        let old_scroll = if state.scroll.pos.is_finite() { state.scroll.pos } else { 0.0 };
        let scroll = old_scroll.clamp(min_scroll, top);
        if scroll != state.scroll.pos {
            state.scroll.pos = scroll;
            state.scroll.target = scroll;
        }
    }


    // Discard this frame's pad edge if the displayed selection has gone away,
    // before begin_drawer can step from its old geometry to another live row.
    let collection_selection_retired = gear_collection_selection_retired(model, view, state.focus.current, rows);
    let dir = state.pending_dir.take().filter(|_| !input_retired && !collection_selection_retired);
    let press = std::mem::take(&mut state.pending_press) && !input_retired && !collection_selection_retired;
    let fresh_frame = state.input_guard.begin(frame);
    let local_pointer = matches!(view, GearMenuView::Root | GearMenuView::Manage);
    let pointer_eligible = ui.is_enabled() && super::super::handoff::focused(ui.ctx()) && !input_retired;
    let (events, pointer_busy, pointer_moved, repeat, wheel) = ui.input(|i| (
        i.events.clone(),
        i.pointer.primary_down() || i.pointer.primary_released() || i.pointer.primary_pressed()
            || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. })),
        i.pointer.delta() != Vec2::ZERO,
        i.events.iter().any(|e| matches!(e, egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, .. })),
        i.smooth_scroll_delta.y,
    ));
    if local_pointer && fresh_frame {
        state.input_guard.drag_blocked = state.scroll.drawer_gesture(ui, &mut state.focus, body_clip, pointer_eligible);
    }
    let drag_blocked = state.input_guard.drag_blocked;
    if !input_retired && !drag_blocked && modal_chrome.dismissed_outside {
        if side.is_some_and(|(parent, _)| ui.input(|input| {
            input.pointer.interact_pos().is_some_and(|pos| parent.contains(pos))
        })) {
            // The parent is not a second action list. A click in it acts as Back.
            state.pop_submenu();
            ui.ctx().request_repaint();
            return (None, false);
        }
        state.retire_input();
        return (None, true);
    }
    state.focus.begin_drawer(ui, dir, press, |_| false, true);
    if local_pointer {
        // Register geometry and controller edges with shared Focus, but
        // do not let its generic clicked() emit a premature confirm.
        state.focus.suppress_drawer_pointer();
    }
    let positioned = state.scroll.pos.is_finite() && state.scroll.target.is_finite()
        && (state.scroll.pos - state.scroll.target).abs() < 0.01
        && wheel == 0.0 && stick_delta == 0.0 && !animating && !drag_blocked;
    let observed_login = state.login.filter(|(owner, epoch)| *owner == model.steam_account && *epoch != 0);
    let prior_tap = state.input_guard.tap.take();
    let mut next_tap = None;
    let focusable = |row: &GearMenuRowSpec| row.key != "host_launch_status" && !row.unavailable;
    if !rows.iter().enumerate().any(|(i, row)| focusable(row)
        && Some(row_id(row, i)) == state.focus.current)
    {
        state.focus.take_press();
        state.focus.current = rows.iter().enumerate().find(|(_, row)| focusable(row))
            .map(|(i, row)| row_id(row, i));
    }
    let body_ui = menu::clipped_child(ui, viewport, body_clip);
    let scroll_pos = if state.scroll.pos.is_finite() {
        state.scroll.pos
    } else {
        0.0
    };

    let mut y = viewport.top() - scroll_pos + pad_y;
    let mut first_id: Option<Id> = None;
    let mut emitted_action: Option<GameGearAction> = None;
    let mut close_menu = false;
    let mut submenu_push: Option<(GearMenuView, Id)> = None;
    let mut pop_submenu = false;
    let mut accepted_pad = false;

    let pad_x = 14.0 * s;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut tool_nav = qa_tool_properties::Nav::start(&body_ui, model.app_id, qa_tool_properties::Phase::Gear,
        view == GearMenuView::Root && !animating && model.steam_account != 0
        && !model.hidden && !model.is_soundtrack && model.can_manage_controller_defaults);

    for (idx, row) in rows.iter().enumerate() {
        let id = row_id(row, idx);
        let enabled = focusable(row);
        if enabled && first_id.is_none() {
            first_id = Some(id);
        }
        let rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
        let guarded = gear_guarded_row(view, row);
        let visible = rect.intersect(body_clip);
        let local_response = (enabled && local_pointer && visible.is_positive())
            .then(|| body_ui.interact(visible, id, egui::Sense::click()));
        let clicked = local_response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let witness = observed_login.filter(|_| pointer_eligible && positioned && !ui.ctx().will_discard()
            && gear_full_rect(rect, body_clip)).map(|(owner, epoch)| GearRowWitness {
                owner, epoch, app: model.app_id, view, visit: state.visit, id, row: row.clone(),
                rect, clip: body_clip,
            });
        let continuous = witness.as_ref().is_some_and(|w| state.input_guard.continuous(w));
        let mut released = false;
        if guarded && let Some(w) = &witness && continuous {
            let existing = prior_tap.as_ref().filter(|tap| &tap.witness == w).cloned();
            if fresh_frame {
                let (down, release) = gear_contact_edges(&events, w, existing);
                if down.is_some() { next_tap = down; }
                released = release;
            } else if existing.is_some() {
                next_tap = existing;
            }
        }
        if guarded && let Some(w) = witness {
            state.input_guard.observed.push(w);
        }
        let local_click = clicked && pointer_eligible && !drag_blocked;
        let row_ready = fresh_frame && !state.input_guard.consumed && continuous;
        let confirmed_click = local_click && (!guarded
            || (row_ready && released && !press && dir.is_none()));
        if let Some(resp) = &local_response {
            // A projected or retired release cannot move the focus before
            // the same row/contact check that gates the action. Plain hover
            // still follows the mouse when no contact is in progress.
            if pointer_eligible && !drag_blocked && resp.hovered() && pointer_moved
                && (!guarded || !pointer_busy)
                && !press && dir.is_none() && state.focus.current != Some(id)
            {
                state.focus.current = Some(id);
                state.focus.by_pointer = true;
            }
            if confirmed_click {
                state.focus.current = Some(id);
                state.focus.by_pointer = false;
            }
            resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let hit = if enabled { state.focus.item(&body_ui, id, rect, body_clip, Place::Page) }
            else { focus::Hit { focused: false, activated: false, glow: 0.0, response: None } };
        let pad_edge = hit.activated && press && !pointer_busy && !repeat && dir.is_none() && !state.focus.moved;
        let activated = if guarded {
            let valid = row_ready && (pad_edge || confirmed_click);
            if !valid && (hit.activated || local_click) && hit.focused {
                state.focus.by_pointer = false;
                state.focus.moved = true;
            }
            if valid { state.input_guard.consumed = true; next_tap = None; }
            valid
        } else {
            hit.activated || local_click
        };
        if local_click && activated && (!guarded || released)
            && let Some(policy) = ui.ctx().data(|d| d.get_temp::<super::super::nav_sound::PlaybackPolicy>(
                Id::unique("aurora_nav_sound_policy"))) {
            super::super::nav_sound::play_with_policy(super::super::nav_sound::Cue::Confirm, policy);
        }
        // Do not export current account privacy values in focus diagnostics.
        record_qa_focus_label(id, rect, body_clip, hit.focused,
            if row.key == "account_privacy" { t!("Steam game privacy") } else { &row.label });
        if hit.focused {
            state.focus.hide_ring();
        }
        if let Some(resp) = hit.response {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }

        let p = body_ui.painter();
        let tone = if gap6_root && row.key == "play_ready" {
            GearRowTone::Primary
        } else if row.danger && !flat {
            GearRowTone::Destructive
        } else if !enabled || row.key == "steam_collection_readonly" {
            GearRowTone::ReadOnly
        } else {
            GearRowTone::Normal
        };
        let ink = paint_gear_row_face(p, rect, tone, hit.focused, hit.glow);

        let cy = rect.center().y;
        let mut text_x = rect.left() + pad_x;
        if let Some(icon) = (!flat && (model.is_soundtrack || view != GearMenuView::Root)).then(|| gear_row_icon(row.key, row.checked)).flatten() {
            p.text(
                pos2(text_x + 8.0 * s, cy),
                Align2::CENTER_CENTER,
                icon,
                w::font(16.0 * s),
                ink,
            );
            text_x += 26.0 * s;
        }

        let mut trailing_w = 0.0;
        if row.has_submenu {
            if flat {
                if hit.focused {
                    // Maintain high contrast on the focused white row face.
                    let at = pos2(rect.right() - 13.0 * s, cy);
                    p.line(
                        vec![
                            at + vec2(-2.0 * s, -4.0 * s),
                            at + vec2(2.0 * s, 0.0),
                            at + vec2(-2.0 * s, 4.0 * s),
                        ],
                        Stroke::new((1.4 * s).max(1.0), SpPalette::FOCUS_INK),
                    );
                } else {
                    paint_gear_context_chevron(p, rect, s);
                }
            } else {
                p.text(pos2(rect.right() - pad_x, cy), Align2::RIGHT_CENTER,
                    icons::CARET_RIGHT, w::font(14.0 * s), ink);
            }
            trailing_w = 22.0 * s;
        } else if let Some(checked) = row.checked
            && row.key == "local_collection"
        {
            let badge = if checked { icons::CHECK } else { icons::SQUARE };
            let badge_ink = if hit.focused {
                SpPalette::FOCUS_INK
            } else if checked {
                SpPalette::BLUE_8
            } else {
                SpPalette::GREYNEUTRAL_10
            };
            p.text(
                pos2(rect.right() - pad_x, cy),
                Align2::RIGHT_CENTER,
                badge,
                w::font(15.0 * s),
                badge_ink,
            );
            trailing_w = 22.0 * s;
        }

        let local_scope = row.key == "private";
        let inline_scope = local_scope && flat && rect.width() >= 240.0 * s;
        let scope_font = w::font(12.0 * s);
        if inline_scope {
            trailing_w += gear_manage_paint::paint_private_scope(
                p, rect, s, t!("Local only"), scope_font.clone(), hit.focused, ink,
            );
        }
        let max_w = (rect.right() - pad_x - trailing_w - text_x).max(1.0);
        if local_scope && !inline_scope {
            paint::line(p, pos2(text_x, cy + 10.0 * s), Align2::LEFT_CENTER,
                t!("Local only"), scope_font, ink, max_w);
        }
        let font = if !flat && hit.focused { w::font_semibold(SpTypography::FIELD_LABEL * s) }
            else { w::font(SpTypography::FIELD_LABEL * s) };
        let bottom = if local_scope && !inline_scope { cy + 1.0 * s } else { rect.bottom() };
        let cell = Rect::from_min_max(pos2(text_x, rect.top()), pos2(text_x + max_w, bottom));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let tool_ink = qa_tool_properties::Cursor::start(&body_ui, model.app_id, tool_nav.is_some() && !activated);
        super::chrome::paint_cell_label(p, cell, &row.label, font, ink);

        let next = rows.get(idx + 1);
        if flat && current.gaps[idx] {
            paint_flat_context_gap(p, Rect::from_min_size(
                pos2(rect.left(), rect.bottom()), vec2(rect.width(), list.gap),
            ));
        } else if !flat && next.is_some() {
            p.line_segment(
                [
                    pos2(rect.left() + pad_x, rect.bottom() - 0.5),
                    pos2(rect.right() - pad_x, rect.bottom() - 0.5),
                ],
                Stroke::new(1.0, SpPalette::FIELD_SEPARATOR),
            );
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(nav) = &mut tool_nav {
            let action = if row.key == "properties" { qa_tool_properties::Action::GearProperties } else { qa_tool_properties::Action::GearOther };
            nav.row(tool_ink, &body_ui, id, rect, body_clip, action, hit.focused && !activated);
        }

        // Focus consumes A and requests reveal even for a fully clipped row.
        // Keep the row registered for scrolling, but do not dispatch an unseen action.
        if !input_retired && activated && rect.intersect(body_clip).is_positive()
            && emitted_action.is_none() && !close_menu && submenu_push.is_none() && !pop_submenu {
            match row.key {
                _ if row.storage_intent.is_some() => {
                    if let Some((action, ticket)) = &row.storage_intent {
                        emitted_action = Some(GameGearAction::NativeStorage(*action, ticket.clone()));
                        close_menu = true;
                    }
                }
                _ if row.host_intent.is_some() => {
                    if let Some((action, receipt)) = &row.host_intent {
                        if *action == GearHostAction::Uninstall {
                            let origin = GearReturn { frame: ui.ctx().cumulative_frame_nr(), owner: model.steam_account,
                                app: model.app_id, row: id, scroll: state.scroll,
                                root_row: state.root_return_focus, root_scroll: state.root_return_scroll };
                            ui.ctx().data_mut(|d| d.insert_temp(GearReturn::key(model.app_id), origin));
                        }
                        emitted_action = Some(GameGearAction::Host(model.app_id, *action, receipt.clone()));
                        close_menu = true;
                    }
                }
                "play_ready" if model.gap6_keyboard_play == Some(true) && model.installed && !model.is_soundtrack => {
                    emitted_action = Some(GameGearAction::PlayReadyCopy(model.app_id));
                    close_menu = true;
                }
                "back" => {
                    pop_submenu = true;
                }
                "collections" => {
                    submenu_push = Some((GearMenuView::AddToCollection, id));
                }
                "remove_collections" if can_open_remove_collections(model) => {
                    submenu_push = Some((GearMenuView::RemoveFromCollection, id));
                }
                "cancel" => {
                    close_menu = true;
                }
                "manage" => {
                    submenu_push = Some((GearMenuView::Manage, id));
                }
                "favorite" => {
                    emitted_action = Some(GameGearAction::ToggleFavorite(model.app_id));
                    close_menu = true;
                }
                "local_collection" | "remove_local_collection" => {
                    if let Some((group_key, member)) = row.local_collection_intent {
                        emitted_action = Some(GameGearAction::ToggleLocalCollection {
                            app_id: model.app_id, group_key, member,
                        });
                        // The last removable entry may disappear as soon as this succeeds.
                        close_menu = row.key == "remove_local_collection";
                    }
                }
                "manage_local_collections" => {
                    emitted_action = Some(GameGearAction::OpenLocalCollectionsManager(model.app_id));
                    close_menu = true;
                }
                "steam_collection_readonly" => {
                    // Read-only Steam collection: zero VDF mutations.
                }
                "browse" => {
                    emitted_action = Some(GameGearAction::BrowseLocalFiles(model.app_id));
                    close_menu = true;
                }
                "move" => {
                    emitted_action = Some(GameGearAction::OpenMoveInstall(model.app_id));
                    close_menu = true;
                }
                "choose_copy" => {
                    emitted_action = Some(GameGearAction::OpenChooseInstalledCopy(model.app_id));
                    close_menu = true;
                }
                "hide" => {
                    emitted_action = Some(GameGearAction::ToggleHidden(model.app_id));
                    close_menu = true;
                }
                "private" => {
                    emitted_action = Some(GameGearAction::TogglePrivate(model.app_id));
                    close_menu = true;
                }
                "account_privacy" => {
                    if let Some(scope) = state.account_privacy_scope
                        && let Some((status, revision, true)) = state.account_privacy_projection
                        && row.privacy_revision == Some(revision)
                    {
                        if matches!(status, AccountPrivacyStatus::Ready { .. }) {
                            if let Some(origin) = state.account_privacy_origin {
                                emitted_action = Some(GameGearAction::OpenAccountPrivacy(scope, origin));
                                close_menu = true;
                            }
                        } else if !matches!(status, AccountPrivacyStatus::Loading | AccountPrivacyStatus::Applying) {
                            // Only the same guarded row's accepted input can
                            // start a fresh Get on the next actual owner frame.
                            state.account_privacy_read = Some((scope, revision));
                            ui.ctx().request_repaint();
                        }
                    }
                }
                "device_preferences" if !model.is_soundtrack && model.can_open_controller => {
                    let ctx = ui.ctx();
                    let frame = ctx.cumulative_frame_nr();
                    let origin = GearReturn { frame, owner: model.steam_account, app: model.app_id,
                        row: id, scroll: state.scroll, root_row: state.root_return_focus,
                        root_scroll: state.root_return_scroll };
                    queue_device_preferences(ctx, DeviceOpen {
                        owner: model.steam_account, app: model.app_id, target: DeviceTarget::Preset,
                        frame, visit: None, tab: GamePropertiesTab::General,
                        queued_at: now.to_bits(), origin: DeviceOrigin::Gear(origin),
                    });
                    // The existing typed dispatcher enters a new Properties
                    // visit; the independent picker owns its first paint.
                    emitted_action = Some(GameGearAction::OpenProperties(model.app_id, GamePropertiesTab::General));
                    close_menu = true;
                }
                "controller" => {
                    emitted_action = Some(GameGearAction::OpenControllerLayout(model.app_id));
                    close_menu = true;
                }
                "developer" if model.can_manage_controller_defaults => {
                    submenu_push = Some((GearMenuView::Developer, id));
                }
                "uninstall" => {
                    let origin = GearReturn { frame: ui.ctx().cumulative_frame_nr(), owner: model.steam_account,
                        app: model.app_id, row: id, scroll: state.scroll,
                        root_row: state.root_return_focus, root_scroll: state.root_return_scroll };
                    ui.ctx().data_mut(|d| d.insert_temp(GearReturn::key(model.app_id), origin));
                    emitted_action = Some(GameGearAction::OpenUninstallConfirm(model.app_id));
                    close_menu = true;
                }
                "properties" => {
                    emitted_action = Some(GameGearAction::OpenProperties(
                        model.app_id,
                        GamePropertiesTab::General,
                    ));
                    close_menu = true;
                }
                "store" => {
                    emitted_action = Some(GameGearAction::OpenStorePage(model.app_id));
                    close_menu = true;
                }
                "support" => {
                    emitted_action = Some(GameGearAction::OpenSupport(model.app_id));
                    close_menu = true;
                }
                _ => {}
            }
            accepted_pad = pad_edge && !local_click && observed_login.is_some()
                && fresh_frame && pointer_eligible && !ui.ctx().will_discard()
                && (emitted_action.is_some() || close_menu || submenu_push.is_some() || pop_submenu);
        }

        y += row_h + if flat && current.gaps[idx] { list.gap } else { 0.0 };
    }

    // The unscrolled native Manage aperture shows whole core rows.
    // Do not darken the lower part of the focused Uninstall row merely
    // because other Aurora actions are reachable below. The shared scroll
    // indicator, navigation and fades during real scrolling remain intact.
    if !exact_core_aperture || scroll_pos > 0.5 {
        primitives::sp_scroll_fades(
            body_ui.painter(),
            viewport,
            scroll_pos,
            content_h,
            SpPalette::GREYNEUTRAL_6,
            s,
        );
    }

    if let Some(first) = first_id {
        state.focus.end(&[first], first);
    }
    let safe_stick = if stick_delta.is_finite() { stick_delta } else { 0.0 };
    menu::scroll_body(
        &body_ui,
        &state.focus,
        &mut state.scroll,
        body_clip,
        content_h,
        safe_stick,
        true,
    );

    state.input_guard.tap = if input_retired || close_menu || !pointer_eligible || drag_blocked
        || dir.is_some() || press || wheel != 0.0 || stick_delta != 0.0 {
        None
    } else { next_tap };
    if let Some((next_view, ret_id)) = submenu_push {
        state.push_submenu(next_view, ret_id);
        ui.ctx().request_repaint();
    } else if pop_submenu {
        state.pop_submenu();
        ui.ctx().request_repaint();
    }

    state.accepted_confirm = accepted_pad;
    if let Some(GameGearAction::OpenProperties(app, tab)) = &emitted_action {
        let source = (model.steam_account, *tab, ui.ctx().cumulative_frame_nr());
        ui.ctx().data_mut(|d| d.insert_temp(gear_destination_key(*app), source));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if qa_tool_properties::enabled(model.app_id) && emitted_action.is_none() && !close_menu
        && state.view == GearMenuView::Root && !state.focus.moved && !animating
        && let Some(visit) = qa_tool_properties::gear_scope(ui.ctx(), state.opened_at) {
        if let Some(nav) = tool_nav { nav.finish(&body_ui, &state.focus); }
        // A native storage ticket is not an Installed Files verification; emit no install claims here.
        qa_tool_properties::stage(ui, &state.focus, visit, qa_tool_properties::Phase::Gear, None, None);
    }
    (emitted_action, close_menu)
}

/// Single logical CSS scale (`1.42×` at 1920×1080, `ppp = 1.0`) for verified
/// launcher detail/properties panels. Replaces the legacy `1 + 1/18`
/// (`1.8 -> 1.9×`) double-inflation so AppProperties and Gear stay locked to
/// the `1353.5×761.5 @ DPR 1.42` official goldens. Extreme magnification and
/// non-launcher / compact surfaces retain their incoming UI scale.
fn detail_panel_reference_scale(view: Rect, scale: f32, ppp: f32, on_verified_launcher: bool) -> f32 {
    let s = primitives::sanitize_scale(scale);
    if !on_verified_launcher
        || !primitives::rect_is_finite(view)
        || !ppp.is_finite()
        || ppp <= 0.0
        || view.height() < 330.0 * s
    {
        return s;
    }
    let w = view.width();
    let h = view.height();
    if w <= 0.0 || h <= 0.0 {
        return s;
    }
    // `view` may be full-screen (`1920×1080`), a body viewport (`top > 0`),
    // or a drawer viewport (`top == 0`, bottom footer trimmed). Reconstruct
    // full viewport height so 1080p panels resolve to `unit = 1.0` (`1.42×`).
    let full_h = if view.top() > 0.0 {
        (h + (view.top() * 2.0).max(82.0 * s)).max(view.bottom() + view.top())
    } else {
        let footer_est = 42.0 * s;
        if h < w * (9.0 / 16.0) && h + footer_est >= w * (9.0 / 16.0) - 8.0 / ppp {
            h + footer_est
        } else {
            h
        }
    };
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, full_h));
    let ref_s = super::detail_body_paint::detail_reference_scale(screen, view, s, ppp, true);
    // Preserve explicit accessibility magnification (>=125% over 1.3x user_scale)
    // when callers without accessibility state query the panel reference scale.
    if s > ref_s * 1.35 {
        return s;
    }
    ref_s
}

/// Exact single-`1.42×` Properties reference scale using the full screen rect
/// (`ui.ctx().content_rect()`) so standard 1080p / HiDPI launchers align to
/// `1353.5×761.5 @ DPR 1.42` while accessibility text scaling (`!= 100%`),
/// high-contrast, in-game, and `AuroraDefault` preserve their incoming scale.
fn properties_reference_scale(
    screen: Rect,
    view: Rect,
    scale: f32,
    ppp: f32,
    standard_launcher: bool,
) -> f32 {
    super::detail_body_paint::detail_reference_scale(
        screen, view, scale, ppp, standard_launcher,
    )
}

/// Manual is already represented in the incoming frame. An unknown mode retains
/// the legacy reference fallback; only a positive Auto match can claim a ROOT stamp.
fn use_panel_css_reference(standard: bool, mode: Option<ViewScalePreference>) -> bool {
    standard && !matches!(mode, Some(ViewScalePreference::Manual(_)))
}

pub(crate) fn launcher_detail_panel_scale(
    view: Rect, scale: f32, ppp: f32, on_launcher: bool, mode: Option<ViewScalePreference>,
) -> f32 {
    detail_panel_reference_scale(view, scale, ppp, use_panel_css_reference(on_launcher, mode))
}

fn properties_auto_root_scale(ui: &Ui, view: Rect, standard: bool, auto: bool) -> Option<f32> {
    let screen = ui.ctx().content_rect();
    let root = super::detail_body_paint::standard_auto_root_scale(
        screen, view, ui.ctx().pixels_per_point(), standard, auto,
        super::chrome::root_launcher_geometry_scale(ui.ctx()),
    );
    // This body has already lost the real ROOT top band. If it did not
    // reserve that band, keep the old layout rather than compensating twice.
    root.filter(|_| super::detail_body_paint::reserved_root_top(screen, view, root)
        .is_some_and(|reserved| reserved > 0.0))
}

fn properties_frame_scale(
    ui: &Ui, view: Rect, frame: f32, standard: bool, root_eligible: bool,
    mode: Option<ViewScalePreference>,
) -> (f32, Option<f32>) {
    // A soundtrack or an unrelated cover keeps the pre-existing scale fallback.
    let page_mode = mode.filter(|_| root_eligible);
    let root = properties_auto_root_scale(ui, view, root_eligible, page_mode.is_some_and(ViewScalePreference::is_auto));
    let scale = root.unwrap_or_else(|| properties_reference_scale(
        ui.ctx().content_rect(), view, frame, ui.ctx().pixels_per_point(), use_panel_css_reference(standard, page_mode),
    ));
    (scale, root)
}

fn properties_header_allows_substrate(steam_launcher: bool, inherited: bool, interface: Option<bool>) -> bool {
    if steam_launcher { interface == Some(false) } else { !inherited }
}

/// In the Odin launcher, use exactly the ordinary/uncovered/true-interface
/// predicate used by top chrome. A covered route cannot expose the rail
/// through a safety modal, and the FPS palette is not an interface preference.
pub(crate) fn properties_header_panel_scale(
    bp: &mut BigPicture, ui: &Ui, view: Rect, s: f32, legacy_view: f32,
) -> Option<f32> {
    let steam_launcher = bp.is_steam_skin() && !bp.in_game();
    let inherited = if steam_launcher { false } else {
        ui.ctx().data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false))
    };
    let interface = chrome::launcher_detail_high_contrast(bp, ui, steam_launcher);
    let acc = bp.settings.ensure_accessibility_loaded();
    let standard_props = steam_launcher && acc.ui_text_scale_pct == 100 && !acc.high_contrast;
    let mode = super::super::system::display_ergonomics::view_scale_preference(acc, legacy_view);
    properties_header_allows_substrate(steam_launcher, inherited, interface)
        .then(|| properties_frame_scale(ui, view, s, standard_props, standard_props, mode).0)
}

/// Pure 2-column geometry for the Game Properties Multi-Tab Modal (`PagedSettingsDialog`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PropertiesModalLayout {
    pub nav_rect: Rect,
    pub content_rect: Rect,
}

/// Compute the SteamOS `PagedSettingsDialog` left-rail (`width: 20vw; min-width: 240px`)
/// and adjacent right-pane geometry. At 1920×1080 @ single `1.42×` scale this yields a
/// `384.0 px` left rail (`270.4 CSS px` vs `tb1d2.properties.*` golden `270.5 CSS px = 384.1 px`).
pub(crate) fn compute_properties_layout(viewport: Rect, scale: f32) -> PropertiesModalLayout {
    if !primitives::rect_is_finite(viewport) {
        let zero = Rect::from_min_size(Pos2::ZERO, Vec2::ZERO);
        return PropertiesModalLayout {
            nav_rect: zero,
            content_rect: zero,
        };
    }
    let s = primitives::sanitize_scale(scale);
    let preferred_nav = (viewport.width() * 0.20).max(SpMetrics::PROPERTIES_NAV_WIDTH * s);
    // Match CSS `width: 20vw; min-width: 240px`. For truly compact viewports
    // reserve at least 58% of the width (and `320 * s` form goal) for the right pane.
    let compact_limit = viewport.width() * 0.42;
    // When two preferred columns cannot fit, compact the rail first.
    // Preserve the same tab IDs, selection and scroll state across resizing.
    let form_goal = 320.0 * s;
    let rail_floor = (56.0 * s).min(compact_limit);
    let form_limit = (viewport.width() - form_goal).max(rail_floor);
    let nav_w = preferred_nav.min(compact_limit).min(form_limit)
        .min((viewport.width() - 1.0).max(0.0));
    // Direct #2b2d33 -> #1a1c21 seam in both header and body (384.0 px at 1080p @ 1.42×). No stroked divider.
    let seam = viewport.left() + nav_w;
    let nav_rect = Rect::from_min_max(viewport.min, pos2(seam, viewport.bottom()));
    let content_rect = Rect::from_min_max(pos2(seam, viewport.top()), viewport.max);
    PropertiesModalLayout { nav_rect, content_rect }
}

/// Extend the two solid panes under the Properties top bar, without adding
/// pointer targets or changing the common chrome painter.
pub(crate) fn paint_properties_header_backdrop(p: &egui::Painter, band: Rect, s: f32) {
    if !primitives::rect_is_finite(band) { return; }
    let layout = compute_properties_layout(band, s);
    let p = p.with_clip_rect(band);
    p.rect_filled(band, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);
    p.rect_filled(layout.nav_rect, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
}

/// Account profile privacy is online; opening a game's local gallery is not.
mod property_link_policy {
    pub(super) fn available(demo: bool, owner: u64, app: u32, online: bool) -> (bool, bool) {
        let clip_gallery = !demo && owner as u32 != 0 && app != 0;
        (clip_gallery, clip_gallery && online)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn w183_recording_gallery_works_offline_but_account_privacy_needs_online() {
            assert_eq!(available(false, 7, 20, true), (true, true));
            assert_eq!(available(false, 7, 20, false), (true, false));
            for (demo, owner, id) in [(true, 7, 20), (false, 0, 20), (false, 1 << 32, 20), (false, 7, 0)] {
                assert_eq!(available(demo, owner, id, true), (false, false));
            }
        }
    }
}

/// Only report positive per-game capture for an exact, identified app.
fn recording_status_for_app(state: &super::super::system::recording::RecordingState, id: AppId) -> Option<&'static str> {
    use super::super::system::recording::RecordingState;
    match state {
        RecordingState::Unavailable { reason } => Some(*reason),
        RecordingState::Recording { app_id: Some(app), .. } if *app == id && id != 0 => Some(t!("Recording")),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PropertiesDropdownKind {
    Language,
    Resolution,
    AutoUpdate,
    BackgroundDownloads,
    SteamInput,
}

impl PropertiesDropdownKind {
    fn tab(self) -> GamePropertiesTab {
        match self {
            Self::Language | Self::Resolution => GamePropertiesTab::General,
            Self::AutoUpdate | Self::BackgroundDownloads => GamePropertiesTab::Updates,
            Self::SteamInput => GamePropertiesTab::Controller,
        }
    }

    fn requires_idle(self) -> bool {
        !matches!(self, Self::Language)
    }

    fn requires_preference_key(self) -> bool {
        matches!(self, Self::Language | Self::Resolution | Self::SteamInput | Self::AutoUpdate)
    }

    fn origin(self, app: AppId) -> Id {
        match self {
            Self::Language => Id::unique(("bp-manage-language", app)),
            Self::Resolution => Id::unique(("bp-manage-resolution", app)),
            Self::AutoUpdate => Id::unique(("bp-manage-auto-upd", app)),
            Self::BackgroundDownloads => Id::unique(("bp-manage-bg-dl", app)),
            Self::SteamInput => Id::unique(("bp-props-steam-input", app)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PropertiesDropdownScope {
    owner: model::SteamId,
    app: AppId,
    visit: u64,
    tab: GamePropertiesTab,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PropertiesDropdownSession {
    scope: PropertiesDropdownScope,
    kind: PropertiesDropdownKind,
    last_frame: u64,
    opened_frame: u64,
    input: PropertiesDropdownInput,
    preference_key: Option<Id>,
    back: Option<PropertiesPickerReturn>,
    steam_input_review: Option<SteamInputReview>,
    auto_update_expected: Option<u8>,
    // Resolution's real extra supported modes share the same owner/visit
    // ticket. Entering/leaving the sub-list never performs a save.
    resolution_more: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PropertiesDropdownInput {
    shown: Option<PropertiesInputShown>,
    primary_press_armed: bool,
    primary_release_frame: Option<u64>,
    blocked_activation_frame: Option<u64>,
}

impl PropertiesDropdownSession {
    fn new(scope: PropertiesDropdownScope, kind: PropertiesDropdownKind, frame: u64) -> Option<Self> {
        (scope.owner != 0 && scope.app != 0 && scope.tab == kind.tab()
            && (kind != PropertiesDropdownKind::Resolution || cfg!(target_os = "linux")))
            .then_some(Self {
                scope, kind, last_frame: frame, opened_frame: frame,
                input: PropertiesDropdownInput::default(), preference_key: None, back: None,
                steam_input_review: None, auto_update_expected: None, resolution_more: false,
            })
    }

    fn preference_current(&self, live_key: Option<Id>) -> bool {
        !self.kind.requires_preference_key()
            || self.preference_key.is_some() && self.preference_key == live_key
    }

    fn auto_review_current(&self, live: Option<u8>) -> bool {
        self.kind != PropertiesDropdownKind::AutoUpdate
            || self.auto_update_expected.is_some() && self.auto_update_expected == live
    }

    fn current(&self, live: Option<PropertiesDropdownScope>, frame: u64) -> bool {
        live == Some(self.scope) && self.scope.tab == self.kind.tab()
            && performance_contiguous(self.last_frame, frame)
    }

    fn observe(
        &mut self, signature: Id, frame: u64, pointer_active: bool, pointer_pressed: bool,
    ) -> (bool, bool) {
        self.last_frame = frame;
        self.input.observe(signature, frame, pointer_active, pointer_pressed)
    }
}

impl PropertiesDropdownInput {
    fn observe(
        &mut self, signature: Id, frame: u64, pointer_active: bool, pointer_pressed: bool,
    ) -> (bool, bool) {
        let reset_focus = !self.shown.is_some_and(|old| {
            old.scope == signature && performance_contiguous(old.frame, frame)
        });
        let same_frame = self.shown.is_some_and(|old| old.scope == signature && old.frame == frame);
        let shown = PropertiesInputShown::observe(self.shown, signature, frame, pointer_active);
        let ready = shown.ready && !shown.wait_pointer_up;
        if reset_focus || !ready || self.blocked_activation_frame == Some(frame)
            || self.primary_release_frame == Some(frame)
        {
            self.primary_press_armed = false;
        } else if pointer_pressed && pointer_active {
            // Only a primary press observed inside this ready option scope
            // can authorize a later actual click. The shared painter still
            // owns all hit-testing; this flag grants no pointer action itself.
            self.primary_press_armed = true;
        } else if !pointer_active && !same_frame {
            self.primary_press_armed = false;
        }
        self.shown = Some(shown);
        (ready && self.blocked_activation_frame != Some(frame), reset_focus)
    }

    fn block_activation(&mut self, frame: u64) {
        // Rejecting an old option or invalid focus cannot be undone by a
        // second layout pass of the same input frame.
        self.blocked_activation_frame = Some(frame);
        self.primary_press_armed = false;
    }

    fn consume_primary_release(&mut self, frame: u64) {
        self.primary_release_frame = Some(frame);
        self.primary_press_armed = false;
    }
}

/// Match the existing shared painter's title/index ID, without creating any
/// extra focus target. Never treat that reused ID as proof of an old press.
fn properties_dropdown_option_id(title: &str, idx: usize) -> Id {
    Id::unique(("sp-dropdown-opt", title, idx))
}

fn properties_dropdown_cancel_id(title: &str) -> Id {
    Id::unique(("sp-dropdown-cancel", title))
}

/// SteamOS `tb1d2.properties.*.dropdown-*` `D01` `BasicContextMenuModal` overlay:
/// full-viewport `rgba(0,0,0,0.85)` + `blur(3px)` backdrop, centered straight-edge
/// `>= 280px` menu stack (`r=0px`), `48px` rows (`pad=14px`), `#23262e` idle /
/// `#ffffff`+`#0e141b` focused, and `2px #000000` separator before `Cancel`.
#[allow(clippy::too_many_arguments)]
fn paint_properties_d01_dropdown(
    ui: &Ui,
    focus: &mut Focus,
    viewport: Rect,
    bounds: Rect,
    title: &str,
    options: &[&str],
    selected: usize,
    append_cancel: bool,
    last_is_cancel: bool,
    s: f32,
) -> SpDropdownOutcome {
    if !primitives::rect_is_finite(bounds) || options.is_empty() {
        return SpDropdownOutcome::Cancelled;
    }
    let s = primitives::sanitize_scale(s);
    let ppp = ui.ctx().pixels_per_point();
    let hit_floor = if ppp.is_finite() && ppp > 0.0 {
        paint::MIN_HIT_TARGET_PX / ppp
    } else {
        paint::MIN_HIT_TARGET_PX
    };
    let row_h = (SpMetrics::FIELD_ROW_HEIGHT * s).max(hit_floor);
    let gap_h = (2.0 * s).max(1.0);
    let pad_x = 14.0 * s;
    let label_font = w::font(SpTypography::FIELD_LABEL * s);

    let max_card_w = (420.0 * s).min((bounds.width() - 32.0 * s).max(1.0));
    let min_card_w = (SpMetrics::CONTEXT_MENU_MIN_WIDTH * s).min(max_card_w);
    let mut measured_w = min_card_w;
    for opt in options {
        let w_px = paint::text_width(ui.painter(), opt, label_font.clone()) + pad_x * 2.0 + 26.0 * s;
        if w_px > measured_w {
            measured_w = w_px;
        }
    }
    if append_cancel {
        let w_px = paint::text_width(ui.painter(), t!("Cancel"), label_font.clone()) + pad_x * 2.0;
        if w_px > measured_w {
            measured_w = w_px;
        }
    }
    let card_w = measured_w.clamp(min_card_w, max_card_w.max(min_card_w));
    let total_rows = options.len() + usize::from(append_cancel);
    let has_cancel_sep = (append_cancel && !options.is_empty()) || (last_is_cancel && options.len() > 1);
    let total_h = total_rows as f32 * row_h + if has_cancel_sep { gap_h } else { 0.0 };
    let max_card_h = (bounds.height() - 30.0 * s).max(row_h).min(bounds.height());
    let card_h = total_h.min(max_card_h).max(row_h);
    let card_rect = Rect::from_center_size(bounds.center(), vec2(card_w, card_h));

    let full_backdrop = primitives::rect_is_finite(viewport)
        && viewport.is_positive()
        && ui.ctx().viewport_id() == egui::ViewportId::ROOT
        && ui.painter().opacity() >= 0.999
        && ui.painter().clip_rect().intersect(viewport) == viewport;
    let chrome = if full_backdrop {
        super::modal_backdrop_gl::paint_dialog_backdrop(ui.painter(), viewport, s, 1.0);
        super::modals::flat_context_shell_with_scrim(ui, bounds, bounds, card_rect, 1.0, 0.0)
    } else {
        super::modals::flat_context_shell_with_scrim(
            ui, bounds, bounds, card_rect, 1.0, GEAR_D01_SCRIM_ALPHA,
        )
    };
    if chrome.dismissed_outside {
        return SpDropdownOutcome::Cancelled;
    }

    let cancel_id = properties_dropdown_cancel_id(title);
    let clamped_sel = selected.min(options.len().saturating_sub(1));
    let valid_current = focus.current.is_some_and(|cur| {
        (append_cancel && cur == cancel_id)
            || (0..options.len()).any(|i| properties_dropdown_option_id(title, i) == cur)
    });
    if !valid_current {
        focus.current = Some(properties_dropdown_option_id(title, clamped_sel));
    }

    let list_rect = chrome.content_rect;
    let list_clip = list_rect.intersect(bounds);
    let focused_slot = if append_cancel && focus.current == Some(cancel_id) {
        options.len()
    } else {
        focus
            .current
            .and_then(|cur| (0..options.len()).find(|&i| properties_dropdown_option_id(title, i) == cur))
            .unwrap_or(clamped_sel)
    };
    let max_scroll = (total_h - list_rect.height()).max(0.0);
    let scroll_y = if max_scroll > 0.0 {
        let focus_center = (focused_slot as f32 + 0.5) * row_h
            + if has_cancel_sep && focused_slot >= total_rows.saturating_sub(1) { gap_h } else { 0.0 };
        (focus_center - list_rect.height() * 0.5).clamp(0.0, max_scroll)
    } else {
        0.0
    };

    let high_contrast = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    let mut picked: Option<usize> = None;
    let mut cancelled = false;
    let mut y = list_rect.top() - scroll_y;

    for (idx, opt) in options.iter().enumerate() {
        let is_trailing_cancel = last_is_cancel && idx + 1 == options.len();
        if is_trailing_cancel && idx > 0 {
            let gap_rect = Rect::from_min_size(pos2(list_rect.left(), y), vec2(list_rect.width(), gap_h));
            if gap_rect.intersects(list_clip) {
                super::modals::paint_flat_context_gap(
                    &ui.painter().with_clip_rect(list_clip.intersect(ui.painter().clip_rect())),
                    gap_rect,
                );
            }
            y += gap_h;
        }
        let row_rect = Rect::from_min_size(pos2(list_rect.left(), y), vec2(list_rect.width(), row_h));
        let opt_id = properties_dropdown_option_id(title, idx);
        let hit = focus.item(ui, opt_id, row_rect, list_clip, Place::Page);
        record_qa_focus_label(opt_id, row_rect, list_clip, hit.focused, opt);
        if hit.focused {
            focus.hide_ring();
        }
        if let Some(resp) = hit.response {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if hit.activated {
            picked = Some(idx);
        }
        if row_rect.intersects(list_clip) {
            let row_p = ui.painter().with_clip_rect(list_clip.intersect(ui.painter().clip_rect()));
            let ink = paint_gear_row_face(&row_p, row_rect, GearRowTone::Normal, hit.focused, hit.glow);
            if hit.focused && high_contrast {
                row_p.rect_stroke(
                    row_rect,
                    CornerRadius::ZERO,
                    Stroke::new((2.0 * s).max(1.5), SpPalette::BLUE_8),
                    egui::StrokeKind::Inside,
                );
            }
            let is_selected = idx == selected && !is_trailing_cancel;
            let mut trailing_w = 0.0;
            if is_selected {
                let check_ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::BLUE_8 };
                row_p.text(
                    pos2(row_rect.right() - pad_x, row_rect.center().y),
                    Align2::RIGHT_CENTER,
                    icons::CHECK,
                    w::font(15.0 * s),
                    check_ink,
                );
                trailing_w = 22.0 * s;
            }
            let text_x = row_rect.left() + pad_x;
            let max_w = (row_rect.right() - pad_x - trailing_w - text_x).max(1.0);
            let cell = Rect::from_min_max(pos2(text_x, row_rect.top()), pos2(text_x + max_w, row_rect.bottom()));
            chrome::paint_cell_label(&row_p, cell, opt, label_font.clone(), ink);
        }
        y += row_h;
    }

    if append_cancel {
        let gap_rect = Rect::from_min_size(pos2(list_rect.left(), y), vec2(list_rect.width(), gap_h));
        if gap_rect.intersects(list_clip) {
            super::modals::paint_flat_context_gap(
                &ui.painter().with_clip_rect(list_clip.intersect(ui.painter().clip_rect())),
                gap_rect,
            );
        }
        y += gap_h;
        let row_rect = Rect::from_min_size(pos2(list_rect.left(), y), vec2(list_rect.width(), row_h));
        let hit = focus.item(ui, cancel_id, row_rect, list_clip, Place::Page);
        record_qa_focus_label(cancel_id, row_rect, list_clip, hit.focused, t!("Cancel"));
        if hit.focused {
            focus.hide_ring();
        }
        if let Some(resp) = hit.response {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if hit.activated {
            cancelled = true;
        }
        if row_rect.intersects(list_clip) {
            let row_p = ui.painter().with_clip_rect(list_clip.intersect(ui.painter().clip_rect()));
            let ink = paint_gear_row_face(&row_p, row_rect, GearRowTone::Normal, hit.focused, hit.glow);
            if hit.focused && high_contrast {
                row_p.rect_stroke(
                    row_rect,
                    CornerRadius::ZERO,
                    Stroke::new((2.0 * s).max(1.5), SpPalette::BLUE_8),
                    egui::StrokeKind::Inside,
                );
            }
            let text_x = row_rect.left() + pad_x;
            let max_w = (row_rect.right() - pad_x - text_x).max(1.0);
            let cell = Rect::from_min_max(pos2(text_x, row_rect.top()), pos2(text_x + max_w, row_rect.bottom()));
            chrome::paint_cell_label(&row_p, cell, t!("Cancel"), label_font, ink);
        }
    }

    if cancelled {
        SpDropdownOutcome::Cancelled
    } else if let Some(idx) = picked {
        SpDropdownOutcome::Selected(idx)
    } else {
        SpDropdownOutcome::Open
    }
}

fn restore_properties_dropdown_selection(
    focus: &mut Focus, title: &str, count: usize, selected: usize,
) -> bool {
    let target = (count != 0).then(|| properties_dropdown_option_id(title, selected.min(count.saturating_sub(1))));
    let changed = focus.current != target;
    focus.current = target;
    focus.by_pointer = false;
    focus.take_press();
    changed
}

fn properties_dropdown_focused_index(focus: &Focus, title: &str, count: usize) -> Option<usize> {
    (0..count).find(|&idx| focus.current == Some(properties_dropdown_option_id(title, idx)))
}

fn prepare_properties_dropdown_input(
    focus: &mut Focus, title: &str, count: usize, selected: usize, ready: bool, reset: bool,
) -> Option<usize> {
    let prior = properties_dropdown_focused_index(focus, title, count);
    if reset || !ready || prior.is_none() {
        // The shared painter falls back to the selected option. Consume
        // inherited A before that fallback can turn it into a new choice.
        restore_properties_dropdown_selection(focus, title, count, selected);
        return None;
    }
    let controller = prior.filter(|&idx| {
        focus.last_dir.is_none() && !focus.moved && focus.controller_press_on(properties_dropdown_option_id(title, idx))
    });
    if controller.is_none() { focus.take_press(); }
    controller
}

fn properties_dropdown_pointer_choice(
    ctx: &egui::Context, input: &PropertiesDropdownInput, option_id: impl Fn(usize) -> Id,
    outcome: &SpDropdownOutcome, count: usize, pointer_released: bool,
) -> Option<usize> {
    match outcome {
        SpDropdownOutcome::Selected(idx) if input.primary_press_armed && pointer_released
            && *idx < count
            && ctx.read_response(option_id(*idx))
                .is_some_and(|r| r.clicked_by(egui::PointerButton::Primary)) => Some(*idx),
        _ => None,
    }
}

/// The shared animated dropdown owns its pointer stream at the modal level:
/// on a pointer frame the row's egui Response is intentionally non-interactive.
/// Its Selected outcome already requires the same visible option at press and
/// release, with no drag, wheel, navigation, mixed contacts or stale pass.
/// Keep the Properties scope/press edge gate, not a second, obsolete row click.
fn properties_shared_dropdown_pointer_choice(
    input: &PropertiesDropdownInput, outcome: &SpDropdownOutcome, count: usize,
    pointer_released: bool,
) -> Option<usize> {
    match outcome {
        SpDropdownOutcome::Selected(idx) if input.primary_press_armed && pointer_released
            && *idx < count => Some(*idx),
        _ => None,
    }
}

fn properties_dropdown_choice_deliberate(
    ready: bool, moved: bool, idx: usize, controller: Option<usize>, pointer: Option<usize>,
) -> bool {
    ready && !moved && (controller == Some(idx) || pointer == Some(idx))
}

fn properties_dropdown_pointer(ui: &Ui) -> (bool, bool, bool) {
    ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_pressed(), i.pointer.primary_released()))
}

// The existing scrollable renderer remains the only hit-test owner. This
// gate owns just the confirmation edge, including the trailing Cancel row.
#[allow(clippy::too_many_arguments)]
fn show_properties_adaptive_picker(
    ui: &Ui, focus: &mut Focus, view: Rect, id: Id, menu: super::gap5_geometry::Menu,
    options: &[&str], selected: Option<usize>, scale: f32, title: &str,
    input: &mut PropertiesDropdownInput,
) -> SpDropdownOutcome {
    let frame = ui.ctx().cumulative_frame_nr();
    let (down, pressed, released) = properties_dropdown_pointer(ui);
    let (ready, reset) = input.observe(id, frame, down || released, pressed);
    let row_id = |i: usize| id.with(i);
    let cancel = options.len();
    let fallback = row_id(selected.filter(|&i| i < cancel).unwrap_or(0));
    // A vertical option stack has no horizontal neighbor. Generic focus
    // geometry may fall back to another row; keep the real source at the
    // boundary rather than allowing a lateral move or A to select it.
    if matches!(focus.last_dir, Some(Dir::Left | Dir::Right))
        && let Some(source) = focus.direction_source_id()
        && (0..=cancel).any(|i| row_id(i) == source)
    {
        focus.current = Some(source);
        focus.by_pointer = false;
    }
    let prior = (0..=cancel).find(|&i| focus.current == Some(row_id(i)));
    let ready = ready && !reset && prior.is_some();
    if !ready {
        input.block_activation(frame);
        focus.current = Some(fallback);
        focus.by_pointer = false;
    }
    let before_paint = focus.current;
    // Focus::begin has already moved; preserve that focus, but don't also
    // feed its A/Enter to Focus::item, even at a directional boundary.
    let navigating = focus.last_dir.is_some() || focus.moved;
    let controller = prior.filter(|&i| {
        ready && !navigating && !down && !released && focus.controller_press_on(row_id(i))
    });
    if controller.is_none() {
        focus.take_press();
    }
    if !ready && !down {
        ui.ctx().request_repaint();
    }

    let mut rows = options.to_vec();
    rows.push(t!("Cancel"));
    let outcome = super::gap5_picker::show_with_title(
        ui, focus, view, id, menu, &rows, selected,
        super::gap5_picker::adaptive_unit(view, scale), scale, title,
    );
    let pointer = properties_dropdown_pointer_choice(
        ui.ctx(), input, row_id, &outcome, rows.len(), released,
    );
    if released {
        input.consume_primary_release(frame);
    }
    match outcome {
        SpDropdownOutcome::Selected(i)
            if properties_dropdown_choice_deliberate(ready, navigating, i, controller, pointer) =>
        {
            if i == cancel { SpDropdownOutcome::Cancelled }
            else { SpDropdownOutcome::Selected(i) }
        }
        SpDropdownOutcome::Selected(_) | SpDropdownOutcome::Open if !ready || matches!(outcome, SpDropdownOutcome::Selected(_)) => {
            // Rejected clicks (including egui keyboard/widget activation
            // without a matching confirm) must not retarget a later A/Enter.
            input.block_activation(frame);
            let target = if navigating && ready { before_paint } else { Some(fallback) };
            if focus.current != target {
                focus.current = target;
                focus.by_pointer = false;
                ui.ctx().request_repaint();
            }
            SpDropdownOutcome::Open
        }
        other => other,
    }
}

// Own exactly the parent paint range, never its widgets, input handlers or live callbacks.
// Only an actual opener records a scene; a scope/viewport break retires it.
#[derive(Clone)]
struct PropertiesParentInk {
    scope: PropertiesDropdownScope,
    frame: u64,
    view: Rect,
    clip: Rect,
    scale: f32,
    ppp: f32,
    layer: egui::LayerId,
    viewport: egui::ViewportId,
    screen: Rect,
    extent: f32,
    scroll: f32,
    ink: std::sync::Arc<[egui::epaint::ClippedShape]>,
}

fn parent_ink_key() -> Id { Id::unique("properties-sheet-passive-parent") }

fn capture_parent_ink(
    ui: &Ui, scope: Option<PropertiesDropdownScope>, first: usize, view: Rect, scale: f32,
    extent: f32, scroll: f32,
) {
    let ctx = ui.ctx();
    if scope.is_none() {
        ctx.data_mut(|d| d.remove::<PropertiesParentInk>(parent_ink_key()));
        return;
    }
    let (frame, clip, ppp, layer, viewport, screen) =
        (ctx.cumulative_frame_nr(), ui.clip_rect(), ctx.pixels_per_point(), ui.layer_id(), ctx.viewport_id(), ctx.content_rect());
    let ink = scope.and_then(|scope| ctx.graphics(|graphics| {
        let list = graphics.get(layer)?;
        let count = list.next_idx().0.checked_sub(first)?;
        if count == 0 || count > 4096 { return None; }
        Some(PropertiesParentInk {
            scope, frame, view, clip, scale, ppp, layer, viewport, screen,
            extent, scroll: scroll.clamp(0.0, (extent - view.height()).max(0.0)),
            ink: list.all_entries().skip(first).take(count).cloned().collect::<Vec<_>>().into(),
        })
    }));
    ctx.data_mut(|d| {
        if let Some(ink) = ink { d.insert_temp(parent_ink_key(), ink); }
        else { d.remove::<PropertiesParentInk>(parent_ink_key()); }
    });
}

fn replay_parent_ink(ui: &Ui, live: Option<PropertiesDropdownScope>, view: Rect, scale: f32) -> bool {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let Some(mut ink) = ctx.data(|d| d.get_temp::<PropertiesParentInk>(parent_ink_key())) else { return false };
    if Some(ink.scope) != live || !performance_contiguous(ink.frame, frame)
        || ink.view != view || ink.clip != ui.clip_rect() || ink.scale != scale
        || ink.ppp != ctx.pixels_per_point() || ink.layer != ui.layer_id() || ink.viewport != ctx.viewport_id()
        || ink.screen != ctx.content_rect()
    { return false; }
    fn safe(shape: &egui::Shape, live: &impl Fn(egui::TextureId) -> bool) -> bool {
        match shape {
            egui::Shape::Callback(_) => false,
            egui::Shape::Vec(v) => v.iter().all(|s| safe(s, live)),
            egui::Shape::Mesh(m) => live(m.texture_id),
            egui::Shape::Rect(r) if r.brush.is_some() => false,
            _ => true,
        }
    }
    let manager = ctx.tex_manager();
    let textures = manager.read();
    let live_texture = |id| matches!(id, egui::TextureId::Managed(_)) && textures.meta(id).is_some();
    let visible: Vec<_> = ink.ink.iter().filter(|e| safe(&e.shape, &live_texture)).collect();
    drop(textures);
    for entry in visible {
        let clip = entry.clip_rect.intersect(view).intersect(ui.clip_rect());
        if clip.is_positive() { ui.painter().with_clip_rect(clip).add(entry.shape.clone()); }
    }
    ink.frame = frame;
    ctx.data_mut(|d| d.insert_temp(parent_ink_key(), ink));
    true
}

fn property_parent_scroll(
    ctx: &egui::Context, scope: PropertiesDropdownScope,
) -> Option<(f32, f32)> {
    let ink = ctx.data(|d| d.get_temp::<PropertiesParentInk>(parent_ink_key()))?;
    (ink.scope == scope && performance_contiguous(ink.frame, ctx.cumulative_frame_nr())
        && ink.screen == ctx.content_rect() && ink.ppp == ctx.pixels_per_point()
        && ink.viewport == ctx.viewport_id()).then_some((ink.extent, ink.scroll))
}

fn restore_properties_scroll(bp: &mut BigPicture, offset: f32) {
    let scroller = bp.scroller("page");
    scroller.pos = offset;
    scroller.target = offset;
}

// The overlay paints only its own options. The host calls Focus::end before the
// actual parent rows return, so assigning the opener on that pass is not enough.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PropertiesPickerReturn {
    scope: PropertiesDropdownScope,
    login: u64,
    focus_epoch: u64,
    viewport: egui::ViewportId,
    closed_frame: u64,
    opener: Id,
}

impl PropertiesPickerReturn {
    fn capture(
        bp: &BigPicture, ctx: &egui::Context, scope: PropertiesDropdownScope, login: u64, opener: Id,
    ) -> Self {
        Self {
            scope, login, focus_epoch: bp.page_focus_epoch, viewport: ctx.viewport_id(),
            closed_frame: ctx.cumulative_frame_nr(), opener,
        }
    }

    fn current_parent(
        self, scope: Option<PropertiesDropdownScope>, focus_epoch: u64,
        viewport: egui::ViewportId, frame: u64,
    ) -> bool {
        Some(self.scope) == scope && self.focus_epoch == focus_epoch && self.viewport == viewport
            && performance_contiguous(self.closed_frame, frame)
    }

    fn current(
        self, scope: Option<PropertiesDropdownScope>, login: u64, focus_epoch: u64,
        viewport: egui::ViewportId, frame: u64,
    ) -> bool {
        self.login == login && self.current_parent(scope, focus_epoch, viewport, frame)
    }
}

fn properties_picker_return_key(ctx: &egui::Context) -> Id {
    Id::unique(("properties-picker-return", ctx.viewport_id()))
}

fn queue_properties_picker_return(
    bp: &mut BigPicture, ctx: &egui::Context, scope: PropertiesDropdownScope,
    login: u64, opener: Id,
) {
    let key = properties_picker_return_key(ctx);
    let pending = PropertiesPickerReturn::capture(bp, ctx, scope, login, opener);
    ctx.data_mut(|d| d.insert_temp(key, pending));
    // Do not let the old option rectangles become the parent scroll/focus
    // geometry. No surrogate row is registered on this closing frame.
    bp.focus.clear_page_geometry();
    bp.focus.current = Some(opener);
    bp.focus.moved = false;
    bp.focus.hide_ring();
    ctx.request_repaint();
}

fn properties_picker_return_opener(
    bp: &BigPicture, ctx: &egui::Context, scope: Option<PropertiesDropdownScope>, login: u64,
) -> Option<Id> {
    let key = properties_picker_return_key(ctx);
    let viewport = ctx.viewport_id();
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        let pending = d.get_temp::<PropertiesPickerReturn>(key)?;
        // Egui may run more than one pass of the returning frame. Reapply
        // only the same focus intent, never the old confirm or pointer edge.
        if pending.current(scope, login, bp.page_focus_epoch, viewport, frame) {
            Some(pending.opener)
        } else {
            d.remove::<PropertiesPickerReturn>(key);
            None
        }
    })
}

fn restore_properties_picker_opener(focus: &mut Focus, opener: Id) {
    focus.redirect_direction(opener);
    focus.take_press();
    focus.last_dir = None;
    focus.set_first_page_entry(false);
    focus.suppress_drawer_pointer();
}

fn properties_dropdown_key() -> Id {
    Id::unique("properties-dropdown-current-visit")
}

fn retire_properties_dropdown(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<PropertiesDropdownSession>(properties_dropdown_key()));
}

/// Navigation only: the originating Gear row may be focused again, but its
/// storage ticket and inputs are not transferred to the reopened menu.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
struct GearMoveBack {
    source: Page,
    app: AppId,
    account: (model::SteamId, u64, u64),
    visit: (u64, u64),
    viewport: egui::ViewportId,
    seen: Option<u64>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl GearMoveBack {
    fn key(ctx: &egui::Context) -> Id { Id::unique(("gear-move-back", ctx.viewport_id())) }

    fn parent(bp: &BigPicture) -> Page {
        bp.stack.iter().rev().nth(1).cloned().unwrap_or(Page::Tab(bp.tab))
    }

    fn current_page(&self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        bp.page() == Page::GameManage(self.app) && Self::parent(bp) == self.source
            && (bp.page_focus_epoch, bp.page_since.to_bits()) == self.visit
            && ctx.viewport_id() == self.viewport
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn remember_gear_move_back(
    bp: &BigPicture, ctx: &egui::Context, source: Page, ticket: &GearStorageTicket,
) {
    if bp.page() == Page::GameManage(ticket.app) && GearMoveBack::parent(bp) == source
        && source != bp.page()
    {
        let return_to = GearMoveBack { source, app: ticket.app, account: ticket.account,
            visit: (bp.page_focus_epoch, bp.page_since.to_bits()), viewport: ctx.viewport_id(), seen: None };
        let key = GearMoveBack::key(ctx);
        ctx.data_mut(|data| data.insert_temp(key, return_to));
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn observe_gear_move_back(bp: &BigPicture, ui: &Ui, f: &Frame) {
    let ctx = ui.ctx();
    let key = GearMoveBack::key(ctx);
    let account = crate::offline_ui::session_owner(&f.app.state).map(|owner|
        (owner, f.app.qam_identity_epochs().0, f.app.state.launch_epoch));
    let Some(mut destination) = ctx.data(|data| data.get_temp::<GearMoveBack>(key)) else { return };
    if !destination.current_page(bp, ctx) || Some(destination.account) != account
        || f.app.demo || f.app.exiting
    {
        ctx.data_mut(|data| data.remove::<GearMoveBack>(key));
    } else {
        destination.seen = (ui.is_enabled() && !ctx.will_discard() && !gear_move_back_covered(bp)
            && properties_back_scope(bp, account.map(|a| a.0)).is_some()).then(|| ctx.cumulative_frame_nr());
        ctx.data_mut(|data| data.insert_temp(key, destination));
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn gear_move_back_covered(bp: &BigPicture) -> bool {
    bp.pin_modal_open() || bp.is_lock_screen_active() || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open() || bp.shortcut_picker.is_some() || bp.guide_chord_sheet
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn restore_gear_move_back(
    bp: &mut BigPicture, ctx: &egui::Context, viewer: Option<model::SteamId>,
) -> bool {
    if gear_move_back_covered(bp) { return false; }
    let Some(scope) = properties_back_scope(bp, viewer) else { return false };
    // Let the most recently painted Installed Files inner picker handle its
    // own B before optionally returning to the original Gear action row.
    let frame = ctx.cumulative_frame_nr();
    let visit = (bp.page_focus_epoch, bp.page_since.to_bits());
    let inner_key = installed_back_key(ctx);
    let key = GearMoveBack::key(ctx);
    let Some(destination) = ctx.data_mut(|data| {
        if data.get_temp::<InstalledBackReceipt>(inner_key).is_some_and(|receipt|
            installed_back_current(receipt, scope.owner, scope.app, visit, frame))
        {
            return None;
        }
        // Take only the stored destination; no default can represent a real visit.
        let destination = data.get_temp::<GearMoveBack>(key);
        data.remove::<GearMoveBack>(key);
        destination
    }) else {
        return false;
    };
    if destination.account.0 != scope.owner || !destination.current_page(bp, ctx)
        || !destination.seen.is_some_and(|seen| performance_contiguous(seen, frame))
    {
        return false;
    }
    let now = ctx.input(|input| input.time);
    bp.back(now);
    if bp.page() != destination.source { return true; }
    bp.open_game_gear_menu(destination.app, now);
    let Some(menu) = bp.game_gear_menu.as_mut() else { return true };
    menu.push_submenu(GearMenuView::Manage,
        gear_row_id(destination.app, GearMenuView::Root, "manage", 0));
    menu.focus.current = Some(gear_row_id(destination.app, GearMenuView::Manage, "move", 0));
    bp.focus.take_press();
    ctx.request_repaint();
    true
}

/// ROOT's keyboard Back before the Properties page is popped. The physical
/// controller path still handles its own modal priorities before the dropdown.
pub(crate) fn dismiss_properties_dropdown_on_back(
    bp: &mut BigPicture, ctx: &egui::Context, viewer: Option<model::SteamId>,
) -> bool {
    if dismiss_device_preferences_escape(bp, ctx, viewer)
        || dismiss_ordinary_properties_dropdown_on_back(bp, ctx, viewer)
        || dismiss_compat_picker_on_back(bp, ctx, viewer)
    { return true; }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if restore_gear_move_back(bp, ctx, viewer) {
        return true;
    }
    false
}

fn properties_back_scope(bp: &BigPicture, viewer: Option<model::SteamId>) -> Option<PropertiesDropdownScope> {
    let (Page::GameManage(app), Some(owner)) = (bp.page(), viewer) else { return None };
    (app != 0 && owner != 0 && !bp.in_game() && bp.menu.is_none() && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none() && !bp.launch_dialog && !bp.osk_open()
        && bp.manage.launch.is_none() && !bp.manage.confirm_uninstall
        && bp.manage.cleanup_plan.is_none() && bp.manage.beta_preview.is_none() && bp.manage.dlc_plan.is_none())
        .then_some(PropertiesDropdownScope {
            owner, app, visit: bp.page_since.to_bits(), tab: bp.manage.property_tab,
        })
}

fn return_properties_picker_on_back(
    bp: &mut BigPicture, ctx: &egui::Context, back: PropertiesPickerReturn,
) {
    // The live parent will recheck this original login and viewport before it
    // restores the actual opener. Until then, neither the old opener nor its
    // overlay geometry may feed focus into a new visit.
    queue_properties_picker_return(bp, ctx, back.scope, back.login, back.opener);
    bp.focus.current = Some(back.scope.tab.id());
}

fn dismiss_ordinary_properties_dropdown_on_back(
    bp: &mut BigPicture, ctx: &egui::Context, viewer: Option<model::SteamId>,
) -> bool {
    let scope = properties_back_scope(bp, viewer);
    let frame = ctx.cumulative_frame_nr();
    let sheet = ctx.data(|d| d.get_temp::<PropertiesDropdownSession>(properties_dropdown_key()));
    let Some(sheet) = sheet.filter(|sheet| sheet.current(scope, frame)) else { return false };
    let Some(back) = sheet.back.map(|old| PropertiesPickerReturn {
        closed_frame: sheet.last_frame, ..old
    }).filter(|old| old.current_parent(scope, bp.page_focus_epoch, ctx.viewport_id(), frame))
        else { return false };
    retire_properties_dropdown(ctx);
    return_properties_picker_on_back(bp, ctx, back);
    true
}

#[derive(Clone, Copy)]
struct GeneralFoldBack {
    origin: PropertiesPickerReturn,
    expansion: Id,
    file_controls: Id,
}

fn general_fold_back_key(viewport: egui::ViewportId) -> Id {
    Id::unique(("general-fold-back", viewport))
}

fn general_fold_expansion_key(ctx: &egui::Context, row: Id, login: u64, visit: (u64, u64)) -> Id {
    row.with(("expanded", ctx.viewport_id(), login, visit))
}

fn dismiss_general_fold_on_back(
    bp: &mut BigPicture, ctx: &egui::Context, viewer: Option<model::SteamId>,
) -> bool {
    let Some(scope) = properties_back_scope(bp, viewer).filter(|scope| {
        scope.tab == GamePropertiesTab::General && bp.is_steam_skin()
            && super::super::handoff::focused(ctx)
    }) else { return false; };
    // Snapshot the Context values before data_mut takes its non-reentrant write lock.
    let viewport = ctx.viewport_id();
    let key = general_fold_back_key(viewport);
    let frame = ctx.cumulative_frame_nr();
    let focus_epoch = bp.page_focus_epoch;
    let back = ctx.data_mut(|d| {
        let back = d.get_temp::<GeneralFoldBack>(key)?;
        d.remove::<GeneralFoldBack>(key);
        if !back.origin.current_parent(Some(scope), focus_epoch, viewport, frame)
            || d.get_temp::<bool>(back.expansion) != Some(true)
        {
            return None;
        }
        d.remove::<bool>(back.expansion);
        d.remove::<bool>(back.file_controls);
        d.remove::<u64>(back.file_controls.with("focus-refresh"));
        Some(back.origin)
    });
    if let Some(origin) = back {
        // The compact parent revalidates login/visit and restores the opener
        // with no stale A, direction or pointer edge, then the host reveals it.
        return_properties_picker_on_back(bp, ctx, origin);
        true
    } else {
        false
    }
}

#[test]
fn w52_general_disclosure_back_is_one_shot_and_visit_bound() {
    for wrong_visit in [false, true] {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.open(Page::GameManage(42), 1.0);
        let scope = properties_back_scope(&bp, Some(7)).unwrap();
        let row = Id::unique(("general-fold-advanced", 7, 42));
        let visit = (bp.page_focus_epoch, bp.page_since.to_bits());
        let expansion = general_fold_expansion_key(&ctx, row, 3, visit);
        let file_controls = Id::new("w52-fixture-file-controls");
        let file_refresh = file_controls.with("focus-refresh");
        let key = general_fold_back_key(ctx.viewport_id());
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            let origin = PropertiesPickerReturn::capture(&bp, &ctx, scope, 3, row);
            ctx.data_mut(|d| {
                d.insert_temp(expansion, true);
                d.insert_temp(file_controls, true);
                d.insert_temp(file_refresh, 1_u64);
                d.insert_temp(key, GeneralFoldBack { origin, expansion, file_controls });
            });
            if wrong_visit { bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1); }
            assert_eq!(consume_properties_physical_back(&mut bp, &ctx, Some(7)), !wrong_visit);
            assert!(ctx.data(|d| d.get_temp::<GeneralFoldBack>(key)).is_none());
            let returning = properties_picker_return_opener(&bp, &ctx, Some(scope), 3);
            if wrong_visit {
                assert!(returning.is_none());
                assert_eq!(ctx.data(|d| d.get_temp::<bool>(expansion)), Some(true));
                assert_eq!(ctx.data(|d| d.get_temp::<bool>(file_controls)), Some(true));
                assert_eq!(ctx.data(|d| d.get_temp::<u64>(file_refresh)), Some(1));
                return;
            }
            assert_eq!(returning, Some(row));
            assert_eq!(ctx.data(|d| d.get_temp::<bool>(expansion)), None);
            assert_eq!(ctx.data(|d| d.get_temp::<bool>(file_controls)), None);
            assert_eq!(ctx.data(|d| d.get_temp::<u64>(file_refresh)), None);
            assert!(!consume_properties_physical_back(&mut bp, &ctx, Some(7)));
            bp.focus.begin(ui, None, true);
            restore_properties_picker_opener(&mut bp.focus, row);
            assert_eq!(bp.focus.current, Some(row));
            assert!(bp.focus.moved && !bp.focus.take_press());
        });
        out.textures_delta.clear();
    }
}

#[cfg(target_os = "linux")]
fn compat_picker_back_key(ctx: &egui::Context) -> Id {
    Id::unique(("properties-compat-picker-back", ctx.viewport_id()))
}

#[cfg(target_os = "linux")]
fn compat_picker_input_key(ctx: &egui::Context) -> Id {
    Id::unique(("properties-compat-picker-input", ctx.viewport_id()))
}

#[cfg(target_os = "linux")]
fn dismiss_compat_picker_on_back(
    bp: &mut BigPicture, ctx: &egui::Context, viewer: Option<model::SteamId>,
) -> bool {
    if !matches!(bp.page(), Page::GameManage(_)) { return false; }
    let Some(sheet) = bp.manage.gap5_tools.take() else { return false };
    let scope = properties_back_scope(bp, viewer).filter(|s| {
        s.tab == GamePropertiesTab::Compatibility && s.owner == sheet.owner && s.app == sheet.id
    });
    let back_key = compat_picker_back_key(ctx);
    let input_key = compat_picker_input_key(ctx);
    let back = ctx.data_mut(|d| {
        d.remove::<(u64, PropertiesDropdownInput)>(input_key);
        let pending = d.get_temp::<PropertiesPickerReturn>(back_key);
        d.remove::<PropertiesPickerReturn>(back_key);
        pending
    });
    let Some(back) = back.filter(|old| old.opener == Id::unique(("bp-manage-compat-tool", sheet.id))
        && old.current_parent(scope, bp.page_focus_epoch, ctx.viewport_id(), ctx.cumulative_frame_nr()))
        else { return false };
    return_properties_picker_on_back(bp, ctx, back);
    true
}

#[cfg(not(target_os = "linux"))]
fn dismiss_compat_picker_on_back(_: &mut BigPicture, _: &egui::Context, _: Option<model::SteamId>) -> bool {
    false
}

// This receipt holds only current editor identity and a weak close callback,
// never the draft, a verified branch name or a Steam credential.
#[derive(Clone)]
struct PrivateBetaBackReceipt {
    scope: (model::SteamId, u64, AppId, u64, u64),
    frame: u64,
    opener: Id,
    viewport: egui::ViewportId,
    is_live: std::sync::Arc<dyn Fn(u64) -> bool + Send + Sync>,
    close: std::sync::Arc<dyn Fn(u64) -> bool + Send + Sync>,
}

impl PrivateBetaBackReceipt {
    fn current(&self, scope: (model::SteamId, u64, AppId, u64, u64), frame: u64) -> bool {
        self.scope == scope && (self.frame..=self.frame.saturating_add(1)).contains(&frame)
    }
}

#[test]
fn w16_private_beta_back_receipt_never_crosses_account_app_or_visit() {
    let scope = (1, 2, 3, 4, 5);
    let receipt = PrivateBetaBackReceipt {
        scope, frame: 6, opener: Id::new("fixture-field"),
        viewport: egui::ViewportId::ROOT, is_live: std::sync::Arc::new(|_| true),
        close: std::sync::Arc::new(|_| panic!("pure validation must not run the callback")),
    };
    assert!(receipt.current(scope, 6));
    assert!(receipt.current(scope, 7));
    assert!(!receipt.current(scope, 5));
    assert!(!receipt.current(scope, 8));
    for mismatch in [(9, 2, 3, 4, 5), (1, 9, 3, 4, 5), (1, 2, 9, 4, 5),
        (1, 2, 3, 9, 5), (1, 2, 3, 4, 9)]
    {
        assert!(!receipt.current(mismatch, 7));
    }
}

#[test]
fn w17_private_beta_read_does_not_close_and_relogin_scrubs_buffer() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let ctx = egui::Context::default();
    let mut bp = BigPicture::default();
    bp.open(Page::GameManage(42), 1.0);
    bp.manage.property_tab = GamePropertiesTab::Betas;
    let closed = Arc::new(AtomicUsize::new(0));
    let mut raw = egui::RawInput { focused: true, events: vec![
        egui::Event::Text("synthetic".into()), egui::Event::Paste("fixture".into()),
    ], ..Default::default() };
    raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
    ctx.run_ui(raw, |ui| {
        let ctx = ui.ctx();
        let stop = closed.clone();
        publish_private_beta_back(ctx, PrivateBetaBackReceipt {
            scope: private_beta_binding(&bp, Some(1), 2).unwrap(),
            frame: ctx.cumulative_frame_nr(), opener: Id::new("private-fixture"),
            viewport: ctx.viewport_id(), is_live: Arc::new(|_| true),
            close: Arc::new(move |_| { stop.fetch_add(1, Ordering::Relaxed); true }),
        });
        assert!(private_beta_editor_active(&bp, ctx, Some(1), 2));
        assert!(!private_beta_editor_active(&bp, ctx, Some(1), 3));
        assert_eq!(closed.load(Ordering::Relaxed), 0);
        assert!(!prepare_private_beta_input(&bp, ctx, Some(1), 3, true));
        assert_eq!(closed.load(Ordering::Relaxed), 1);
        let key = private_beta_back_key(ctx);
        assert!(ctx.data(|d| d.get_temp::<PrivateBetaBackReceipt>(key)).is_none());
        assert!(!prepare_private_beta_input(&bp, ctx, Some(1), 3, true));
        assert_eq!(closed.load(Ordering::Relaxed), 1);
        assert!(private_beta_input_fenced(ctx));
        assert!(!ctx.input(|i| i.events.iter().any(|e|
            matches!(e, egui::Event::Text(_) | egui::Event::Paste(_)))));
    }).textures_delta.clear();
}

#[test]
fn w50_property_private_editor_receipt_never_crosses_beta_sort_and_hidden_tabs() {
    let mut bp=BigPicture::default();
    bp.open(Page::GameManage(42),1.0);
    bp.manage.property_tab=GamePropertiesTab::Customization;
    let scope=properties_customization::binding(&bp,Some(7),3).unwrap();
    let receipt=PrivateBetaBackReceipt {
        scope, frame:0, opener:properties_customization::field_id(scope),
        viewport:egui::ViewportId::ROOT,
        is_live:std::sync::Arc::new(|_|true),close:std::sync::Arc::new(|_|true),
    };
    assert_eq!(private_editor_binding(&bp,Some(7),3,&receipt),Some(scope));
    let beta=PrivateBetaBackReceipt {opener:Id::new("fixture-beta"),..receipt.clone()};
    assert!(private_editor_binding(&bp,Some(7),3,&beta).is_none());
    bp.manage.property_tab=GamePropertiesTab::Betas;
    assert!(private_editor_binding(&bp,Some(7),3,&receipt).is_none());
    assert_eq!(private_editor_binding(&bp,Some(7),3,&beta),Some(scope));
    for tab in [GamePropertiesTab::Shortcut,GamePropertiesTab::Feedback] {
        bp.manage.property_tab=tab;
        assert!(private_editor_binding(&bp,Some(7),3,&receipt).is_none());
        assert!(private_editor_binding(&bp,Some(7),3,&beta).is_none());
    }
}

fn private_beta_back_key(ctx: &egui::Context) -> Id {
    Id::unique(("w16-private-beta-back", ctx.viewport_id()))
}

fn publish_private_beta_back(ctx: &egui::Context, receipt: PrivateBetaBackReceipt) {
    let key = private_beta_back_key(ctx);
    ctx.data_mut(|data| data.insert_temp(key, receipt));
}

fn retire_private_beta_back(ctx: &egui::Context) {
    let key = private_beta_back_key(ctx);
    ctx.data_mut(|data| data.remove::<PrivateBetaBackReceipt>(key));
}

fn private_beta_binding(bp: &BigPicture, owner: Option<model::SteamId>, epoch: u64)
    -> Option<(model::SteamId, u64, AppId, u64, u64)>
{
    let (Page::GameManage(app), Some(owner)) = (bp.page(), owner) else { return None; };
    (bp.manage.property_tab == GamePropertiesTab::Betas && owner != 0 && epoch != 0)
        .then_some((owner, epoch, app, bp.page_since.to_bits(), bp.page_focus_epoch))
}

/// The existing private editor input bridge can own either native text field,
/// but a receipt for one tab cannot be mistaken for the other. Its distinct
/// opener is part of the binding; beta's original tuple remains unchanged.
fn private_editor_binding(bp: &BigPicture, owner: Option<model::SteamId>, epoch: u64,
    receipt: &PrivateBetaBackReceipt) -> Option<(model::SteamId, u64, AppId, u64, u64)> {
    if let Some(scope) = properties_customization::binding(bp,owner,epoch) {
        return (receipt.opener == properties_customization::field_id(scope)).then_some(scope);
    }
    let scope=private_beta_binding(bp,owner,epoch)?;
    (receipt.opener != properties_customization::field_id(scope)).then_some(scope)
}

pub(crate) fn private_beta_editor_active(
    bp: &BigPicture, ctx: &egui::Context, owner: Option<model::SteamId>, epoch: u64,
) -> bool {
    let frame = ctx.cumulative_frame_nr();
    let key = private_beta_back_key(ctx);
    super::super::handoff::focused(ctx)
        && ctx.data(|d| d.get_temp::<PrivateBetaBackReceipt>(key))
            .is_some_and(|r| private_editor_binding(bp,owner,epoch,&r)
                .is_some_and(|binding| r.viewport==ctx.viewport_id() && r.current(binding,frame)
                    && (r.is_live)(frame)))
}

fn private_input_fence_key(ctx: &egui::Context) -> Id {
    Id::new(("w17-private-beta-fence", ctx.viewport_id()))
}

pub(crate) fn private_beta_input_fenced(ctx: &egui::Context) -> bool {
    let key = private_input_fence_key(ctx);
    ctx.data(|d| d.get_temp::<u64>(key)) == Some(ctx.cumulative_frame_nr())
}

fn fence_private_beta_input(ctx: &egui::Context) {
    let key = private_input_fence_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(key, frame));
}

fn discard_private_beta_events(ctx: &egui::Context) {
    ctx.input_mut(|input| {
        input.events.retain_mut(|event| match event {
            egui::Event::Text(value) | egui::Event::Paste(value) => {
                std::mem::take(value).into_bytes().fill(0);
                false
            }
            egui::Event::Ime(_) | egui::Event::Cut | egui::Event::Copy => false,
            _ => true,
        });
    });
}

pub(crate) fn prepare_private_beta_input(
    bp: &BigPicture, ctx: &egui::Context, owner: Option<model::SteamId>, epoch: u64,
    uncovered: bool,
) -> bool {
    let key = private_beta_back_key(ctx);
    if uncovered && private_beta_editor_active(bp, ctx, owner, epoch) {
        if bp.manage.property_tab == GamePropertiesTab::Customization {
            properties_customization::reserve_enter(ctx);
        }
        fence_private_beta_input(ctx);
        return true;
    }
    // Revoke a stale editor even when its old owner/page is no longer current.
    // The opaque callback closes only the original instance, never a successor.
    let receipt = ctx.data_mut(|d| {
        let receipt = d.get_temp::<PrivateBetaBackReceipt>(key)?;
        d.remove::<PrivateBetaBackReceipt>(key);
        Some(receipt)
    });
    if let Some(r) = receipt {
        let _ = (r.close)(ctx.cumulative_frame_nr());
        fence_private_beta_input(ctx);
        discard_private_beta_events(ctx);
    }
    false
}

type PrivateBetaEdges = (u64, (model::SteamId, u64, AppId, u64, u64), Option<Dir>, bool);

fn private_beta_edges_key(ctx: &egui::Context) -> Id {
    Id::new(("w17-private-beta-edges", ctx.viewport_id()))
}

pub(crate) fn route_private_beta_edges(ctx: &egui::Context, dir: Option<Dir>, confirm: bool) {
    let receipt_key = private_beta_back_key(ctx);
    let receipt = ctx.data(|d| d.get_temp::<PrivateBetaBackReceipt>(receipt_key));
    if let Some(r) = receipt {
        let event = (ctx.cumulative_pass_nr(), r.scope, dir, confirm && dir.is_none());
        let key = private_beta_edges_key(ctx);
        ctx.data_mut(|d| d.insert_temp(key, event));
    }
}

fn take_private_beta_edges(
    ctx: &egui::Context, scope: Option<(model::SteamId, u64, AppId, u64, u64)>,
) -> (Option<Dir>, bool) {
    let key = private_beta_edges_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.remove_temp::<PrivateBetaEdges>(key))
        .filter(|(p, binding, _, _)| *p == pass && Some(*binding) == scope)
        .map_or((None, false), |(_, _, dir, confirm)| (dir, confirm))
}

fn finish_private_beta_editor_back(bp: &mut BigPicture, ctx: &egui::Context, opener: Id) {
    retire_private_beta_back(ctx);
    fence_private_beta_input(ctx);
    discard_private_beta_events(ctx);
    bp.focus.take_press();
    bp.focus.set_first_page_entry(false);
    bp.focus.current = Some(opener);
    bp.preferred = Some(opener);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    ctx.request_repaint();
}

/// Consume B/Esc/Hide before the Properties host can leave Betas. True means
/// the local code editor was closed, its draft cleared and its opener refocused.
pub(crate) fn consume_private_beta_editor_back(
    bp: &mut BigPicture, ctx: &egui::Context, owner: Option<model::SteamId>, epoch: u64,
) -> bool {
    let frame = ctx.cumulative_frame_nr();
    let key = private_beta_back_key(ctx);
    let receipt = ctx.data(|data| data.get_temp::<PrivateBetaBackReceipt>(key));
    let Some(receipt) = receipt.filter(|r| private_editor_binding(bp,owner,epoch,r)
        .is_some_and(|scope| r.viewport == ctx.viewport_id() && r.current(scope, frame)))
        else { return false; };
    if !(receipt.close)(frame) {
        return false;
    }
    finish_private_beta_editor_back(bp, ctx, receipt.opener);
    true
}

#[derive(Clone, Copy)]
struct InstalledBackReceipt {
    owner: model::SteamId,
    app: AppId,
    visit: (u64, u64),
    frame: u64,
    opener: Id,
}

fn installed_back_key(ctx: &egui::Context) -> Id {
    Id::unique(("w15-installed-back-receipt", ctx.viewport_id()))
}

/// Take an actually stored receipt within one egui data transaction. The
/// receipt has no default authority; a missing key must remain None.
fn take_installed_back_receipt(ctx: &egui::Context, key: Id) -> Option<InstalledBackReceipt> {
    ctx.data_mut(|d| {
        let receipt = d.get_temp::<InstalledBackReceipt>(key);
        d.remove::<InstalledBackReceipt>(key);
        receipt
    })
}

fn installed_back_current(
    receipt: InstalledBackReceipt, owner: model::SteamId, app: AppId, visit: (u64, u64), frame: u64,
) -> bool {
    owner != 0 && receipt.owner == owner && receipt.app == app && receipt.visit == visit
        && (receipt.frame..=receipt.frame.saturating_add(1)).contains(&frame)
}

// Ordinary installed games retain the official two large action cards.
// The existing Manage child is still one distinct native button, now a
// secondary option beside the size readout. Tools and exceptional states
// retain their original root actions, including their disabled reasons.
fn installed_compact_manage(steam: bool, primary: bool, kind: Option<&str>,
    normal: bool, tool_fixture: bool) -> bool {
    steam && primary && normal && !tool_fixture
        && kind.is_some_and(|kind| kind.eq_ignore_ascii_case("game"))
}

fn installed_manage_option_width(width: f32, text_width: f32, s: f32, hit_floor: f32) -> (f32, bool) {
    let desired = (text_width + 24.0 * s).max(88.0 * s).max(hit_floor);
    let option = desired.min(width);
    let alongside = desired <= width * 0.44 && width - option - 12.0 * s >= 120.0 * s;
    (option, alongside)
}

fn paint_installed_manage_option(ui: &Ui, focus: &mut Focus, row: Id, rect: Rect, clip: Rect,
    galley: std::sync::Arc<egui::Galley>, scope: Option<Id>, s: f32) -> bool {
    let scope = scope.filter(|_| ui.is_visible() && !ui.ctx().will_discard()
        && ui.ctx().current_pass_index() == 0).map(|key| key.with("installed-secondary-manage"));
    if scope.is_some() && focus.controller_press_on(row)
        && (!complete_row_clip(rect, clip) || !complete_row_clip(rect, ui.clip_rect())) {
        // The secondary option is above the primary cards; a clipped A
        // may reveal it but never open the management child.
        focus.take_press();
        focus.moved = true;
        ui.ctx().request_repaint();
    }
    let gesture = begin_complete_property_row(ui, focus, row, rect, clip, scope);
    let hit = focus.item(ui, row, rect, clip, Place::Page);
    let label = t!("Manage installed files");
    record_qa_focus_label(row, rect, clip, hit.focused, label);
    if let Some(response) = hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, scope.is_some(), label));
        response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(label);
    }
    if hit.focused { focus.hide_ring(); }
    let shown = rect.intersect(clip);
    if shown.is_positive() {
        let p = ui.painter().with_clip_rect(shown);
        let (fill, ink) = if hit.focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
        } else {
            (Color32::from_rgb(0x44, 0x46, 0x4d), SpPalette::FIELD_LABEL)
        };
        p.rect_filled(rect, primitives::corner_radius(2.0 * s), fill);
        paint::line_galley(&p, rect.center(), Align2::CENTER_CENTER, t!("Manage"), galley, ink);
        paint::qa_record_control(&p, shown, label);
    }
    gesture.accept(ui, row, hit.activated)
        && complete_row_clip(rect, clip) && complete_row_clip(rect, ui.clip_rect())
}

#[test]
fn w52_installed_secondary_manage_preserves_real_option_and_same_visit_back() {
    assert!(installed_compact_manage(true, true, Some("Game"), true, false));
    for rejected in [
        installed_compact_manage(false, true, Some("Game"), true, false),
        installed_compact_manage(true, false, Some("Game"), true, false),
        installed_compact_manage(true, true, Some("Tool"), true, false),
        installed_compact_manage(true, true, None, true, false),
        installed_compact_manage(true, true, Some("Game"), false, false),
        installed_compact_manage(true, true, Some("Game"), true, true),
    ] { assert!(!rejected); }
    for scale in [1.0, 1.42, 1.5] {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0) * scale);
        let row = Id::unique(("bp-installed-manage-picker", 42_u32));
        let copy = Id::new((7_u64, 3_u64, 42_u32, "fixture-copy"));
        let replacement = copy.with("new-login");
        let mut focus = Focus::default();
        focus.current = Some(row);
        let mut ix = 0;
        let (button_w, inline) = installed_manage_option_width(600.0 * scale,
            70.0 * scale, scale, 44.0);
        assert!(inline && button_w >= 44.0 && 600.0 * scale - button_w - 12.0 * scale >= 120.0 * scale);
        let (narrow, inline) = installed_manage_option_width(180.0 * scale,
            250.0 * scale, scale, 44.0);
        assert!(!inline && narrow <= 180.0 * scale);
        let rect = Rect::from_min_size(pos2(680.0, 80.0) * scale, vec2(button_w, 44.0 * scale));
        let clipped = Rect::from_min_max(screen.min, pos2(screen.right(), rect.center().y));
        let mut tick = |scope: Option<Id>, press: bool, events: Vec<egui::Event>, clip: Rect| {
            let mut activated = false;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                time: Some(ix as f64 * 0.1), events, ..Default::default() }, |ui| {
                // A/Enter share the existing root focus press. Use the actual
                // secondary painter and geometry for both that and pointer/touch.
                if press { focus.by_pointer = false; }
                focus.begin(ui, None, press);
                let g = ui.painter().layout_no_wrap(t!("Manage").to_owned(),
                    w::font(SpTypography::FIELD_LABEL * scale), Color32::WHITE);
                activated = paint_installed_manage_option(ui, &mut focus, row, rect, clip, g, scope, scale);
                focus.end(&[row], row);
                assert!(focus.exists(row));
            }).textures_delta.clear();
            ix += 1;
            activated
        };
        assert!(!tick(Some(copy), true, vec![], screen), "first paint is not authority");
        assert!(!tick(Some(copy), false, vec![], screen));
        assert!(tick(Some(copy), true, vec![], screen));
        assert!(!tick(Some(copy), true, vec![], clipped), "clipped A only reveals");
        assert!(!tick(Some(copy), false, vec![], screen));
        assert!(tick(Some(copy), true, vec![], screen));
        assert!(!tick(None, true, vec![], screen), "retired authority is not a click");
        assert!(!tick(Some(copy), false, vec![], screen));
        assert!(!tick(Some(copy), false, vec![], screen));

        let at = rect.center();
        let primary = |pressed| egui::Event::PointerButton {
            pos: at, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let touch = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
            phase, pos: at, force: None };
        assert!(!tick(Some(copy), false, vec![egui::Event::PointerMoved(at), primary(true)], screen));
        assert!(!tick(Some(replacement), false, vec![primary(false)], screen), "different login cannot inherit a tap");
        assert!(!tick(Some(replacement), false, vec![], screen));
        assert!(!tick(Some(replacement), false, vec![egui::Event::PointerMoved(at), primary(true)], screen));
        assert!(tick(Some(replacement), false, vec![primary(false)], screen));
        assert!(!tick(Some(replacement), false, vec![], screen));
        assert!(!tick(Some(replacement), false, vec![touch(egui::TouchPhase::Start), primary(true)], screen));
        assert!(tick(Some(replacement), false, vec![touch(egui::TouchPhase::End), primary(false)], screen));
        assert!(!tick(Some(replacement), false, vec![], screen), "one action per release");

        // Existing real B route restores the same semantic opener (not a
        // removed third card, offset index, or cleanup action).
        let mut bp = BigPicture::default();
        bp.open(Page::GameManage(42), 1.0);
        bp.manage.property_tab = GamePropertiesTab::InstalledFiles;
        let key = installed_back_key(&ctx);
        let receipt = InstalledBackReceipt { owner: 7, app: 42,
            visit: (bp.page_focus_epoch, bp.page_since.to_bits()), frame: ctx.cumulative_frame_nr(),
            opener: row };
        ctx.data_mut(|d| d.insert_temp(key, receipt));
        assert!(consume_properties_physical_back(&mut bp, &ctx, Some(7)));
        assert_eq!(bp.page(), Page::GameManage(42));
        assert_eq!(bp.focus.current, Some(row));
        assert!(!bp.focus.take_press());
        assert!(take_installed_back_receipt(&ctx, key).is_none());
        assert_eq!(take_installed_back_receipt(&ctx, key.with("retired")).unwrap().opener, row);
        ctx.data_mut(|d| d.insert_temp(key, receipt));
        assert!(!consume_properties_physical_back(&mut bp, &ctx, Some(8)));
        assert!(take_installed_back_receipt(&ctx, key).is_none());
    }
}

#[test]
fn w15_installed_back_receipt_cannot_pop_an_other_visit() {
    let receipt = InstalledBackReceipt {
        owner: 7, app: 41, visit: (3, 12), frame: 18, opener: Id::unique("installed-open"),
    };
    assert!(installed_back_current(receipt, 7, 41, (3, 12), 18));
    assert!(installed_back_current(receipt, 7, 41, (3, 12), 19));
    assert!(!installed_back_current(receipt, 7, 41, (3, 12), 20));
    assert!(!installed_back_current(receipt, 8, 41, (3, 12), 19));
    assert!(!installed_back_current(receipt, 7, 42, (3, 12), 19));
    assert!(!installed_back_current(receipt, 7, 41, (4, 12), 19));
}

#[test]
fn w15_installed_back_receipt_take_is_exact_once_and_missing_is_not_authority() {
    let ctx = egui::Context::default();
    let key = installed_back_key(&ctx);
    let retired = key.with("retired");
    let receipt = InstalledBackReceipt {
        owner: 7, app: 41, visit: (3, 12), frame: 18, opener: Id::unique("installed-open"),
    };
    assert!(take_installed_back_receipt(&ctx, key).is_none());
    ctx.data_mut(|d| {
        d.insert_temp(key, receipt);
        d.insert_temp(retired, InstalledBackReceipt { frame: 16, ..receipt });
    });
    let drawn = take_installed_back_receipt(&ctx, key).expect("stored receipt");
    assert_eq!(drawn.opener, receipt.opener);
    assert!(installed_back_current(drawn, 7, 41, (3, 12), 19));
    assert!(take_installed_back_receipt(&ctx, key).is_none());
    let retired_receipt = take_installed_back_receipt(&ctx, retired).expect("independent key");
    assert!(!installed_back_current(retired_receipt, 7, 41, (3, 12), 19));
    assert!(take_installed_back_receipt(&ctx, retired).is_none());
}

/// Native B arbitration before page pop. Danger first, then the current text
/// draft, then the strictly same-visit installed files child, then a choice,
/// then the current General disclosure.
pub(crate) fn consume_properties_physical_back(
    bp: &mut BigPicture, ctx: &egui::Context, owner: Option<model::SteamId>,
) -> bool {
    let Page::GameManage(app) = bp.page() else { return false };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.cancel_move_review() {
        bp.focus.take_press();
        ctx.request_repaint();
        return true;
    }
    if dismiss_compat_picker_on_back(bp, ctx, owner) || bp.manage.cancel_inline_confirm(&mut bp.focus) {
        bp.focus.take_press();
        ctx.request_repaint();
        return true;
    }
    if bp.osk_open() && bp.close_osk() {
        bp.focus.take_press();
        ctx.request_repaint();
        return true;
    }
    let key = installed_back_key(ctx);
    let receipt = take_installed_back_receipt(ctx, key);
    if bp.manage.property_tab == GamePropertiesTab::InstalledFiles
        && let (Some(owner), Some(receipt)) = (owner, receipt)
        && installed_back_current(
            receipt, owner, app, (bp.page_focus_epoch, bp.page_since.to_bits()), ctx.cumulative_frame_nr(),
        )
    {
        ctx.data_mut(|d| d.insert_temp(key.with("retired"), receipt));
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
        bp.focus.current = Some(receipt.opener);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        ctx.request_repaint();
        return true;
    }
    if owner.is_some_and(|owner| dismiss_device_preferences_on_back(bp, ctx, owner, app)) {
        return true;
    }
    dismiss_ordinary_properties_dropdown_on_back(bp, ctx, owner)
        || dismiss_general_fold_on_back(bp, ctx, owner)
}

fn live_properties_dropdown_scope(
    bp: &BigPicture, ui: &Ui, id: AppId, owner: Option<model::SteamId>, inline_confirm: bool,
) -> Option<PropertiesDropdownScope> {
    let owner = owner?;
    (owner != 0 && id != 0 && property_view_clear(bp, ui, id, inline_confirm))
        .then_some(PropertiesDropdownScope { owner, app: id, visit: bp.page_since.to_bits(),
            tab: bp.manage.property_tab })
}

// Bind preference inputs to the exact account, login, page visit, tab and
// viewport. A reopened UI cannot inherit a previous scope's press or picker.
fn property_preference_epoch(owner: Option<model::SteamId>, live_owner: model::SteamId, epoch: u64)
    -> Option<u64>
{
    (live_owner != 0 && owner == Some(live_owner) && epoch != 0).then_some(epoch)
}

fn property_preference_key(
    bp: &BigPicture, ui: &Ui, app: AppId, owner: Option<model::SteamId>,
    state: &client::State, inline_confirm: bool,
) -> Option<Id> {
    let epoch = property_preference_epoch(owner, state.steam_id, state.launch_epoch)?;
    let scope = live_properties_dropdown_scope(bp, ui, app, owner, inline_confirm)?;
    Some(Id::new((scope, epoch, bp.page_focus_epoch, ui.ctx().viewport_id())))
}

fn verified_steam_input_mode(configured: u8, observed: u8) -> Option<u8> {
    (configured == observed && steam_input_choice_index(observed).is_some()).then_some(observed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SteamInputReview {
    mode: u8,
    family_mask: u32,
    revision: u64,
}

impl SteamInputReview {
    fn current(self, observed: Option<Self>) -> bool {
        observed == Some(self)
    }
}

fn verified_steam_input_review(
    id: AppId, config: &client::ControllerSettings, revision: u64,
) -> Option<SteamInputReview> {
    let configured = config.app_overrides.get(&id).copied().unwrap_or(0);
    let mode = verified_steam_input_mode(configured, client::app_controller(id))?;
    (revision == client::preferences_revision()).then_some(SteamInputReview {
        mode, family_mask: config.families.bitmask(), revision,
    })
}

fn current_steam_input_review(id: AppId) -> Option<SteamInputReview> {
    let revision = client::preferences_revision();
    verified_steam_input_review(id, &client::controller_settings(), revision)
}

fn commit_steam_input_review(
    opening: Option<SteamInputReview>, current: Option<SteamInputReview>, choice: u8,
    apply: impl FnMut(u8) -> Option<(u8, u8)>,
) -> bool {
    opening.is_some_and(|review| review.current(current)
        && super::super::settings::property_input::commit_property_steam_input(
            review.mode, review.mode, choice, apply,
        ))
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct SteamCompatScope {
    owner: model::SteamId,
    epoch: u64,
    app: AppId,
    visit: (u64, u64),
    // None denotes a metadata-only app, never an unverified installed copy.
    copy: Option<(std::path::PathBuf, client::CloudReportSource)>,
    global_proton: Option<String>,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Default)]
struct SteamCompatVisit {
    scope: Option<SteamCompatScope>,
    generation: u64,
    last_frame: Option<u64>,
    quarantined_frame: Option<u64>,
    writable: bool,
    held_pointer: bool,
}

#[cfg(any(target_os = "linux", test))]
impl SteamCompatVisit {
    fn update(
        &mut self, scope: Option<SteamCompatScope>, frame: u64, writable: bool,
        pointer_down: bool, pointer_released: bool,
    ) -> (bool, bool) {
        let changed = self.scope != scope || (scope.is_some()
            && self.last_frame.is_some_and(|last| !performance_contiguous(last, frame)));
        self.last_frame = scope.as_ref().map(|_| frame);
        if changed {
            self.scope = scope;
            self.generation = self.generation.wrapping_add(1);
        }
        let writable = writable && self.scope.is_some();
        if changed || self.writable != writable {
            self.held_pointer |= pointer_down || pointer_released;
        }
        self.writable = writable;
        // Egui may repaint the same frame. A second pass must not restore an
        // old controller edge or grant a still-present release to the new row.
        if changed || self.held_pointer {
            self.quarantined_frame = Some(frame);
        }
        let input_ready = writable && self.quarantined_frame != Some(frame);
        if !pointer_down {
            self.held_pointer = false; // consume the stale release, not the next touch
        }
        (changed, input_ready)
    }
}

fn compat_picker_block(eligible: bool, busy: bool) -> Option<&'static str> {
    if !eligible { Some(t!("Unavailable")) }
    else if busy { Some(t!("Busy")) } else { None }
}

// The Steam-shaped sheet ends in the shared Cancel action, with three
// policy entries ordered independently of the backend's persisted byte.
const STEAM_INPUT_CHOICE_ORDER: [u8; 3] = [2, 0, 1];

fn steam_input_choice_index(value: u8) -> Option<usize> {
    STEAM_INPUT_CHOICE_ORDER.iter().position(|&choice| choice == value)
}

fn steam_input_choice_value(index: usize) -> Option<u8> {
    STEAM_INPUT_CHOICE_ORDER.get(index).copied()
}

#[test]
fn w13_properties_steam_input_sheet_has_real_policy_indices_and_cancel_never_writes() {
    assert_eq!((0..3).map(steam_input_choice_value).collect::<Vec<_>>(), [Some(2), Some(0), Some(1)]);
    for value in [0, 1, 2] {
        assert_eq!(steam_input_choice_index(value).and_then(steam_input_choice_value), Some(value));
    }
    assert_eq!(steam_input_choice_value(3), None);
    assert_eq!(steam_input_choice_index(255), None);
}

fn resolution_choices(current: Option<&str>) -> Vec<&str> {
    let mut choices = vec!["Default", "Native", "640x360", "800x450", "800x600", "960x540", "1024x576", "1280x720", "1280x800", "1600x900", "1920x1080", "2560x1440", "3840x2160"];
    if let Some(mode) = current && !choices.contains(&mode) { choices.push(mode); }
    choices
}

// Group only the already admitted runtime modes. The native public menu
// presents matching, fitting ratios in descending size with other modes in
// More options. An unknown output has no basis for that classification.
fn resolution_picker_groups(current: Option<&str>, output: Option<(u32, u32)>, inherited: Option<(u32, u32)>)
    -> (Vec<&str>, Vec<&str>)
{
    let all = resolution_choices(current);
    let dimensions = |mode: &str| {
        let (w,h)=mode.split_once('x')?;
        let (w,h)=(w.parse::<u32>().ok()?,h.parse::<u32>().ok()?);
        (w>0 && h>0 && w<=16384 && h<=16384).then_some((w,h))
    };
    let mut main = vec!["Native","Default"];
    let mut sizes = Vec::new();
    let mut extra = Vec::new();
    let verified = output.filter(|&(w,h)| w>0 && h>0);
    for choice in all.into_iter().filter(|&m| !matches!(m,"Native"|"Default")) {
        let common = match (verified, dimensions(choice)) {
            (None, _) => true, // do not label unseen geometry as a recommendation
            (Some((ow,oh)), Some((w,h))) =>
                Some((w,h)) == inherited || (w,h)==(ow,oh)
                    || (choice != "960x540" && w<=ow && h<=oh
                        && ((f64::from(w)/f64::from(h))/(f64::from(ow)/f64::from(oh))-1.0).abs()<=0.025),
            _ => false,
        };
        if common { sizes.push(choice); } else { extra.push(choice); }
    }
    sizes.sort_by_key(|m| std::cmp::Reverse(dimensions(m).unwrap_or((0,0))));
    main.extend(sizes);
    extra.sort_by_key(|m| std::cmp::Reverse(dimensions(m).unwrap_or((0,0))));
    (main,extra)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolutionPickerChoice<'a> { Value(&'a str), Navigate(bool) }

fn resolution_picker_choice<'a>(modes: &[&'a str], idx: usize, more: Option<bool>) -> Option<ResolutionPickerChoice<'a>> {
    if idx == modes.len() {
        return more.map(ResolutionPickerChoice::Navigate);
    }
    modes.get(idx).map(|mode| ResolutionPickerChoice::Value(*mode))
}

#[test]
fn w50_resolution_picker_navigation_is_not_a_preference_even_at_cancel_boundary() {
    let (main, more) = resolution_picker_groups(None, Some((1920,1080)), None);
    assert_eq!(resolution_picker_choice(&main, 0, Some(true)), Some(ResolutionPickerChoice::Value("Native")));
    assert_eq!(resolution_picker_choice(&main, 1, Some(true)), Some(ResolutionPickerChoice::Value("Default")));
    assert_eq!(resolution_picker_choice(&main, main.len(), Some(true)), Some(ResolutionPickerChoice::Navigate(true)));
    assert_eq!(resolution_picker_choice(&more, more.len(), Some(false)), Some(ResolutionPickerChoice::Navigate(false)));
    assert_eq!(resolution_picker_choice(&main, main.len()+1, Some(true)), None);
    assert_eq!(resolution_picker_choice(&more, more.len()+1, Some(false)), None);
}

#[test]
fn w50_resolution_picker_groups_only_actual_supported_modes_and_retains_legacy_choice() {
    let (main, more) = resolution_picker_groups(Some("1680x1050"), Some((1920,1080)), None);
    assert_eq!(main, ["Native","Default","1920x1080","1600x900","1280x720","1024x576","800x450","640x360"]);
    assert!(more.contains(&"1280x800") && more.contains(&"960x540") && more.contains(&"1680x1050"));
    let mut all = main.into_iter().chain(more).collect::<Vec<_>>();
    let mut expected = resolution_choices(Some("1680x1050"));
    all.sort_unstable(); expected.sort_unstable();
    assert_eq!(all,expected);
    let (unknown, other) = resolution_picker_groups(None, None, None);
    assert_eq!(unknown.len(), resolution_choices(None).len());
    assert!(other.is_empty());
    let (main, _) = resolution_picker_groups(None, Some((1280,800)), Some((1600,900)));
    assert!(main.contains(&"1280x800") && main.contains(&"1600x900"));
    assert!(!main.contains(&"1920x1080"));
}

fn property_global_background_downloads(f: &mut Frame<'_>) -> Option<bool> {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state,
        local: &app.local,
        theme: &app.prefs.theme,
        zoom: app.prefs.zoom,
        client: &app.client,
        actions: &mut *f.actions,
    };
    app.registry.with_ext::<crate::builtin::downloads::Downloads, _>("downloads", env, |d, _| {
        d.tv_settings().while_playing
    })
}

/// A single registered, visible property row, bound to its exact page visit,
/// account/login, load revision and displayed boolean. The row's existing
/// focus activation is necessary but not sufficient for a side effect.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PropertyHiddenLease {
    key: Id,
    review: crate::builtin::library::PropertyHiddenReview,
    rect: Rect,
    first_frame: u64,
    last_frame: u64,
    pointer_armed: bool,
    consumed: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
struct PropertyHiddenInput {
    down: bool,
    pointer_activity: bool,
    press: Option<Pos2>,
    release: Option<Pos2>,
    pos: Option<Pos2>,
    cancel: bool,
}

fn property_hidden_lease(previous: Option<PropertyHiddenLease>,
    witness: Option<(Id, crate::builtin::library::PropertyHiddenReview, Rect)>,
    frame: u64, input: PropertyHiddenInput, activated: bool,
) -> (Option<PropertyHiddenLease>, bool) {
    let Some((key, review, rect)) = witness.filter(|(_,r,rect)|
        r.writable && rect.is_positive() && primitives::rect_is_finite(*rect))
        .filter(|_| !input.cancel) else { return (None,false); };
    let prior = previous.filter(|p| p.key == key && p.review == review && p.rect == rect
        && frame >= p.last_frame && frame.saturating_sub(p.last_frame) <= 1);
    let mut next = prior.unwrap_or(PropertyHiddenLease { key, review, rect, first_frame: frame,
        last_frame: frame, pointer_armed:false, consumed:None });
    next.last_frame=frame;
    let ready=next.first_frame<frame && next.consumed!=Some(frame)
        && previous.is_none_or(|p|p.consumed!=Some(frame));
    if let Some(pos)=input.press {
        next.pointer_armed=ready && rect.contains(pos);
    }
    if input.down && input.pos.is_none_or(|pos|!rect.contains(pos)) {
        next.pointer_armed=false;
    }
    let pointer_event = input.pointer_activity || input.down || input.press.is_some() || input.release.is_some();
    let pointer_ok = input.release.is_some_and(|pos| rect.contains(pos) && next.pointer_armed);
    let accept=ready && activated && (!pointer_event || pointer_ok);
    if input.release.is_some() || !input.down || accept { next.pointer_armed=false; }
    if accept { next.consumed=Some(frame); }
    (Some(next),accept)
}

#[test]
fn w52_hidden_property_lease_requires_live_visible_same_row_and_fresh_release() {
    use crate::builtin::library::PropertyHiddenReview;
    let key=Id::new((7_u64,42_u32,1_u64));
    let review=PropertyHiddenReview{owner:7,login:10,app:42,revision:8,hidden:false,writable:true};
    let rect=Rect::from_min_size(pos2(20.0,20.0),vec2(240.0,55.0));
    let inside=rect.center();
    let outside=pos2(5.0,5.0);
    let witness=Some((key,review,rect));
    let neutral=PropertyHiddenInput::default();
    let (first,accepted)=property_hidden_lease(None,witness,1,neutral,true);
    assert!(!accepted,"first paint cannot activate");
    let (armed,accepted)=property_hidden_lease(first,witness,2,PropertyHiddenInput{
        down:true,press:Some(inside),pos:Some(inside),..neutral},false);
    assert!(!accepted);
    let release=PropertyHiddenInput{release:Some(inside),pos:Some(inside),..neutral};
    let (used,accepted)=property_hidden_lease(armed,witness,3,release,true);
    assert!(accepted);
    assert!(!property_hidden_lease(used,witness,3,release,true).1,"same frame duplicate");
    for invalid in [
        Some((Id::new((8_u64,42_u32,1_u64)),review,rect)),
        Some((key,PropertyHiddenReview{login:11,..review},rect)),
        Some((key,PropertyHiddenReview{revision:9,..review},rect)),
        Some((key,PropertyHiddenReview{hidden:true,..review},rect)),
        Some((key,PropertyHiddenReview{writable:false,..review},rect)),
        Some((key,review,rect.translate(vec2(0.0,7.0)))),
        None,
    ] {
        assert!(!property_hidden_lease(armed,invalid,3,release,true).1);
    }
    assert!(!property_hidden_lease(armed,witness,4,release,true).1,"missing paint");
    assert!(!property_hidden_lease(armed,witness,3,
        PropertyHiddenInput{release:Some(outside),..neutral},true).1);
    assert!(!property_hidden_lease(armed,witness,3,
        PropertyHiddenInput{cancel:true,..release},true).1);
    let (restored,_)=property_hidden_lease(None,witness,5,neutral,false);
    assert!(property_hidden_lease(restored,witness,6,neutral,true).1,"fresh controller A");
}

fn property_update_policy_label(
    mode: u8, global: Option<bool>, enabled: &'static str, disabled: &'static str,
    explicit: impl FnOnce(u8) -> &'static str,
) -> (&'static str, Option<&'static str>) {
    if mode != 0 {
        return (explicit(mode), None);
    }
    let source = Some(t!("From the global Downloads settings"));
    match global {
        Some(true) => (enabled, source),
        Some(false) => (disabled, source),
        None => (t!("Use the global setting"), Some(t!("Global setting unavailable"))),
    }
}

fn property_auto_update_label(mode: u8, inherited: Option<bool>, hard_gate: Option<bool>)
    -> (&'static str, Option<&'static str>) {
    let (label, source) = property_update_policy_label(
        mode, inherited, t!("Automatic updates"), t!("Only update when I launch it"), manage::auto_update_label,
    );
    let intends_auto = matches!(mode, 2 | 3) || (mode == 0 && inherited == Some(true));
    let source = if intends_auto && hard_gate == Some(false) {
        Some(if mode == 0 { t!("From the global Downloads settings (paused)") } else { t!("Paused") })
    } else if intends_auto && hard_gate.is_none() {
        Some(t!("Global setting unavailable"))
    } else {
        source
    };
    (label, source)
}

#[test]
fn w52_properties_show_independent_default_and_hard_gate() {
    for inherited in [false, true] {
        for gate in [false, true] {
            let (label, source) = property_auto_update_label(0, Some(inherited), Some(gate));
            assert_eq!(label, if inherited { t!("Automatic updates") } else { t!("Only update when I launch it") });
            assert_eq!(source, Some(if inherited && !gate {
                t!("From the global Downloads settings (paused)")
            } else { t!("From the global Downloads settings") }));
            for mode in [1, 2, 3] {
                let (label, source) = property_auto_update_label(mode, Some(inherited), Some(gate));
                assert_eq!(label, manage::auto_update_label(mode));
                assert_eq!(source, (matches!(mode, 2 | 3) && !gate).then_some(t!("Paused")));
            }
        }
    }
    assert_eq!(property_auto_update_label(0, None, Some(true)).0, t!("Use the global setting"));
    assert_eq!(property_auto_update_label(2, Some(false), None).1, Some(t!("Global setting unavailable")));
}

#[test]
fn w13_properties_inherited_update_policy_reports_real_global_or_unknown() {
    for (global, expected) in [(Some(true), "allow"), (Some(false), "pause")] {
        assert_eq!(property_update_policy_label(0, global, "allow", "pause", |_| "override").0, expected);
    }
    assert_eq!(property_update_policy_label(0, None, "allow", "pause", |_| "override").0,
        t!("Use the global setting"));
    assert_eq!(property_update_policy_label(2, Some(true), "allow", "pause", |_| "override"), ("override", None));
}

// UI order follows the actual four choices, not legacy persisted indices.
const AUTO_UPDATE_MODES: [u8; 4] = [0, 1, 3, 2];

fn auto_update_choice(mode: u8) -> usize {
    AUTO_UPDATE_MODES.iter().position(|&v| v == mode).unwrap_or(usize::MAX)
}

#[test]
fn w52_auto_update_choices_distinguish_inheritance_and_explicit_normal() {
    for (index, mode) in AUTO_UPDATE_MODES.into_iter().enumerate() {
        assert_eq!(auto_update_choice(mode), index);
        assert_eq!(AUTO_UPDATE_MODES.get(index),Some(&mode));
        assert_eq!(property_update_policy_label(mode,Some(false),"allow","pause",
            manage::auto_update_label).0, if mode==0 {"pause"} else {manage::auto_update_label(mode)});
    }
    assert_eq!(auto_update_choice(255),usize::MAX);
    assert_eq!(manage::auto_update_label(255),t!("Unavailable"));
    assert_ne!(manage::auto_update_label(0),manage::auto_update_label(3));
    assert!(AUTO_UPDATE_MODES.get(4).is_none());
}

#[test]
fn w52_auto_update_picker_retires_on_changed_or_unavailable_old_value() {
    let scope=PropertiesDropdownScope{owner:7,app:42,visit:1,tab:GamePropertiesTab::Updates};
    let mut sheet=PropertiesDropdownSession::new(scope,PropertiesDropdownKind::AutoUpdate,1).unwrap();
    assert!(!sheet.auto_review_current(Some(0)));
    sheet.auto_update_expected=Some(3);
    assert!(sheet.auto_review_current(Some(3)));
    assert!(!sheet.auto_review_current(Some(2)));
    assert!(!sheet.auto_review_current(None));
}

/// Keep the independent three-state background policy consistent.
fn normalize_update_policy(mode: u8) -> u8 {
    match mode { 0..=2 => mode, _ => 0 }
}

#[cfg(test)]
#[test]
fn update_policy_readout_uses_the_same_index_as_its_picker() {
    for (mode, index) in [(0,0),(1,1),(2,2),(u8::MAX,0)] {
        assert_eq!(normalize_update_policy(mode),index);
        assert_eq!(manage::auto_update_label(normalize_update_policy(mode)),manage::auto_update_label(index));
    }
}

fn sort_public_versions(rows: &mut [&model::Branch]) {
    rows.sort_by(|a,b| (a.name != "public").cmp(&(b.name != "public"))
        .then_with(|| model::cmp_ignore_case(&a.name,&b.name))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.build_id.cmp(&b.build_id)));
}

#[cfg(test)]
#[test]
fn public_version_order_is_stable_across_input_orders() {
    let branch = |name: &str| model::Branch { name: name.to_owned(), ..Default::default() };
    let rows = [branch("beta"),branch("Alpha"),branch("public"),branch("alpha")];
    for mut refs in [rows.iter().collect::<Vec<_>>(), rows.iter().rev().collect::<Vec<_>>()] {
        sort_public_versions(&mut refs);
        assert_eq!(refs.iter().map(|b|b.name.as_str()).collect::<Vec<_>>(),["public","Alpha","alpha","beta"]);
    }
}

#[cfg(any(test, target_os = "linux"))]
type PropertyResolutionLimit = (u32, u32, bool);

fn display_preference_value(cfg: &client::runtime_config::AppRuntimeConfig) -> (Option<String>, bool) {
    (cfg.resolution_override.clone(), cfg.apply_resolution_to_internal)
}

enum DisplayPreferenceEdit<'a> {
    Resolution(&'a str),
    Internal(bool),
}

fn commit_display_preference(
    ui: &Ui,
    f: &mut Frame<'_>,
    id: AppId,
    displayed: &client::runtime_config::AppRuntimeConfig,
    edit: DisplayPreferenceEdit<'_>,
) {
    use super::super::settings::property_input::{PropertyCommit, commit_property_value};
    let rendered = display_preference_value(displayed);
    let mut wanted = rendered.clone();
    match &edit {
        DisplayPreferenceEdit::Resolution(mode) => wanted.0 = (*mode != "Default").then(|| (*mode).to_owned()),
        DisplayPreferenceEdit::Internal(value) => wanted.1 = *value,
    }
    let current = display_preference_value(&client::runtime_config::get(id));
    let result = commit_property_value(&rendered, Some(current), wanted, |wanted| {
        // Both setters return the committed snapshot after the existing atomic
        // store or private QA transport succeeds. Do not publish a draft here.
        let receipt = match &edit {
            DisplayPreferenceEdit::Resolution(_) => client::runtime_config::set_resolution_override(id, wanted.0.clone()),
            DisplayPreferenceEdit::Internal(_) => client::runtime_config::set_apply_resolution_to_internal(id, wanted.1),
        }?;
        Ok::<_, std::io::Error>((display_preference_value(&receipt) == *wanted)
            .then(|| display_preference_value(&client::runtime_config::get(id))))
    });
    match result {
        PropertyCommit::Unchanged => {}
        PropertyCommit::Verified => {
            if matches!(edit, DisplayPreferenceEdit::Internal(_))
                && matches!(rendered.0.as_deref(), None | Some("Default"))
            {
                f.actions.push(extensions::Action::Toast(
                    t!("Internal display permission saved for this game. The global cap is unchanged.").to_owned()));
            }
        }
        PropertyCommit::Failed(_) => f.actions.push(extensions::Action::Toast(
            t!("Could not save the display preference for this game. Try again.").to_owned())),
        PropertyCommit::Unverified | PropertyCommit::Stale => f.actions.push(extensions::Action::Toast(
            t!("Could not confirm the display preference.").to_owned())),
    }
    ui.ctx().request_repaint();
}


// The managed launch freezes the same per-title cap and internal-output
// authorization. Global Default means no cap, and Native explicitly bypasses
// any inherited cap. Keep this value separate from the physical mode label.
#[cfg(any(test, target_os = "linux"))]
fn property_resolution_saved_limit(mode: &str, global: crate::app::ResolutionPreset, internal: bool)
    -> Result<Option<PropertyResolutionLimit>, ()> {
    let size = match mode {
        "Native" => None,
        "Default" => global.dimensions(),
        explicit => {
            let (w, h) = explicit.split_once('x').ok_or(())?;
            let dim = |s: &str| s.parse::<u32>().ok().filter(|n| (1..=16384).contains(n)
                && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()));
            Some((dim(w).ok_or(())?, dim(h).ok_or(())?))
        }
    };
    Ok(size.map(|(width, height)| (width, height, internal)))
}

#[cfg(any(test, target_os = "linux"))]
fn property_resolution_scope(owner: u64, login: u64, selected: u32, playing: Option<u32>, revision: u64)
    -> Option<(u64, u64, u32, u64)> {
    (owner != 0 && login != 0 && selected != 0 && playing == Some(selected) && revision != 0)
        .then_some((owner, login, selected, revision))
}

#[cfg(any(test, target_os = "linux"))]
fn property_managed_resolution_hint(saved: Result<Option<PropertyResolutionLimit>, ()>, running: bool,
    frozen: Option<PropertyResolutionLimit>, status: Option<client::ManagedResolutionStatus>) -> String {
    use client::ManagedResolutionStatus::*;
    let Ok(expected) = saved else { return t!("Saved resolution is invalid.").to_owned(); };
    let Some(expected) = expected else {
        return if running && frozen.is_some() {
            t!("No cap saved. Restart the game to apply.").to_owned()
        } else { t!("No game resolution cap saved.").to_owned() };
    };
    if !running { return t!("Saved for next launch.").to_owned(); }
    if frozen != Some(expected) {
        return if frozen.is_some() { t!("Saved. Restart the game to apply.").to_owned() }
        else { t!("Saved. No current game request.").to_owned() };
    }
    match status {
        Some(Pending) => t!("Requesting game resolution...").to_owned(),
        Some(Applied { width, height }) if width > 0 && height > 0 =>
            t!("Game buffer: {width}x{height} (applied)", width = width, height = height),
        Some(Rejected) => t!("Game resolution request rejected.").to_owned(),
        _ => t!("Saved. No current game resolution receipt.").to_owned(),
    }
}

#[cfg(any(test, target_os = "linux"))]
fn property_resolution_caption_status(status: &str, help: bool, no_saved_cap: bool) -> Option<&str> {
    // Only the verified idle/no-cap status is redundant with compact help.
    (!help || !no_saved_cap || status != t!("No game resolution cap saved.")).then_some(status)
}

#[test]
fn w50_property_resolution_help_uses_only_current_input_hint_and_keeps_actual_failure() {
    let no_cap = t!("No game resolution cap saved.");
    let failed = t!("Game resolution request rejected.");
    assert_eq!(property_resolution_caption_status(no_cap, true, true), None);
    assert_eq!(property_resolution_caption_status(no_cap, true, false), Some(no_cap));
    assert_eq!(property_resolution_caption_status(no_cap, false, true), Some(no_cap));
    assert_eq!(property_resolution_caption_status(failed, true, true), Some(failed));
    assert_eq!(property_resolution_caption_status(failed, false, false), Some(failed));
}

#[cfg(any(test, target_os = "linux"))]
fn resolution_hint(mode: &str, direct: bool) -> Option<&'static str> {
    if !direct { return Some(t!("Requires Gamescope at launch")); }
    (!matches!(mode, "Default" | "Native")).then(|| t!("Saved, not applied. Adjust in-game."))
}

#[test]
fn w11_odin_resolution_never_uses_launcher_mode_as_game_readback() {
    use crate::app::ResolutionPreset::*;
    let saved = property_resolution_saved_limit("1920x1080", Default, false);
    assert_eq!(property_managed_resolution_hint(saved, false, Some((1920, 1080, false)),
        Some(client::ManagedResolutionStatus::Applied { width: 1920, height: 1080 })), t!("Saved for next launch."));
    assert_eq!(property_managed_resolution_hint(saved, true, None, None), t!("Saved. No current game request."));
    assert_eq!(resolution_hint("1280x720", false), Some(t!("Requires Gamescope at launch")));
}

#[test]
fn w23_resolution_current_scope_pending_applied_rejected_and_preferences() {
    use crate::app::ResolutionPreset::*;
    use client::ManagedResolutionStatus::*;
    assert_eq!(property_resolution_saved_limit("Default", Hd, true), Ok(Some((1280, 720, true))));
    assert_eq!(property_resolution_saved_limit("Default", Hd, false), Ok(Some((1280, 720, false))));
    assert_eq!(property_resolution_saved_limit("Native", FullHd, true), Ok(None));
    assert_eq!(property_resolution_saved_limit("Default", Default, true), Ok(None));
    assert_eq!(property_resolution_saved_limit("1280x800", FullHd, false), Ok(Some((1280, 800, false))));
    for invalid in ["01280x720", "0x720", "16385x1", "800x0", "bad", "1280x720x1"] {
        assert!(property_resolution_saved_limit(invalid, FullHd, true).is_err());
    }
    let saved = property_resolution_saved_limit("Default", Hd, true);
    let frozen = Some((1280, 720, true));
    assert_eq!(property_managed_resolution_hint(saved, true, frozen, Some(Pending)), t!("Requesting game resolution..."));
    assert_eq!(property_managed_resolution_hint(saved, true, frozen, Some(Applied{width: 960, height: 540})),
        t!("Game buffer: {width}x{height} (applied)", width = 960, height = 540));
    assert_eq!(property_managed_resolution_hint(saved, true, frozen, Some(Rejected)), t!("Game resolution request rejected."));
    for changed in [property_resolution_saved_limit("Default", Hd, false),
        property_resolution_saved_limit("Default", FullHd, true),
        property_resolution_saved_limit("1280x800", Hd, true)] {
        assert_eq!(property_managed_resolution_hint(changed, true, frozen, Some(Applied{width: 960, height: 540})),
            t!("Saved. Restart the game to apply."));
    }
    assert_eq!(property_managed_resolution_hint(Ok(None), true, frozen, Some(Applied{width: 960, height: 540})),
        t!("No cap saved. Restart the game to apply."));
    assert_eq!(property_managed_resolution_hint(saved, true, frozen, None), t!("Saved. No current game resolution receipt."));
    // Re-entry recomputes from saved policy/current generation, not a prior UI visit.
    assert_eq!(property_resolution_scope(7, 8, 42, Some(42), 9), Some((7, 8, 42, 9)));
    assert_eq!(property_resolution_scope(7, 8, 42, Some(43), 9), None);
    assert_eq!(property_resolution_scope(7, 8, 42, None, 9), None);
    assert_eq!(property_resolution_scope(7, 8, 42, Some(42), 10), Some((7, 8, 42, 10)));
    assert_eq!(property_resolution_scope(0, 8, 42, Some(42), 9), None);
    assert_eq!(property_resolution_scope(7, 0, 42, Some(42), 9), None);
    assert_eq!(property_resolution_scope(7, 8, 42, Some(42), 0), None);
}

fn property_resolution_readout(mode: &str, physical_mode: Option<(u32, u32)>) -> String {
    match (mode, physical_mode) {
        ("Default", Some((width, height))) if width > 0 && height > 0 => {
            t!("Use global display setting ({width}×{height})", width = width, height = height)
        }
        _ => resolution_label(mode).to_owned(),
    }
}

fn property_resolution_caption(mode: &str, inherited: Option<(u32,u32)>, physical: Option<(u32,u32)>) -> String {
    if mode == "Native" && let Some((w,h)) = physical.filter(|&(w,h)| w>0 && h>0) {
        return format!("{} ({w}×{h})", resolution_label(mode));
    }
    // An explicit global game cap takes precedence over the output mode.
    // Default with no cap may describe the verified output, never a buffer.
    property_resolution_readout(mode, inherited.or(physical))
}

#[test]
fn w50_property_resolution_caption_matches_actual_inherited_cap_and_native_output() {
    let capped=property_resolution_caption("Default", Some((1280,720)), Some((1920,1080)));
    assert!(capped.contains("1280×720") && !capped.contains("1920×1080"));
    let native=property_resolution_caption("Native", Some((1280,720)), Some((1920,1080)));
    assert!(native.contains("1920×1080") && !native.contains("1280×720"));
    assert_eq!(property_resolution_caption("Default",None,None),resolution_label("Default"));
    assert_eq!(property_resolution_caption("Native",None,None),resolution_label("Native"));
    assert_eq!(property_resolution_caption("800x450",Some((1280,720)),Some((1920,1080))),"800x450");
}

/// Probe only the verified live native output's post-transform physical axes.
/// A per-visit cache cannot claim this is a title render-buffer size, a saved
/// cap, or a prior visit's mode.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn property_current_output_mode(
    ctx: &egui::Context,
    f: &Frame<'_>,
    visit: Id,
) -> Option<(u32, u32)> {
    use std::time::{Duration, Instant};
    type Measured = (Instant, (u32, u32));
    type Sample = (Instant, Option<Measured>);
    const REFRESH: Duration = Duration::from_secs(3);
    const EXPIRES: Duration = Duration::from_secs(4);
    let request = crate::odin_sway::feedback::Request::detect(f.app.demo)?;
    let key = visit.with("current-output-mode");
    let now = Instant::now();
    let (start, value) = ctx.data_mut(|data| {
        let previous = data.get_temp::<Sample>(key);
        let visible = previous.and_then(|(_, sample)| sample)
            .filter(|(measured, _)| now.saturating_duration_since(*measured) < EXPIRES);
        if previous.is_some_and(|(requested, _)| now.saturating_duration_since(requested) < REFRESH) {
            return (false, visible.map(|(_, mode)| mode));
        }
        data.insert_temp::<Sample>(key, (now, visible));
        (true, visible.map(|(_, mode)| mode))
    });
    if start {
        let ctx = ctx.clone();
        let _ = f.app._rt.spawn(async move {
            let mode = request.read_property_display_size().await;
            ctx.data_mut(|data| {
                if data.get_temp::<Sample>(key).is_some_and(|(at, _)| at == now) {
                    data.insert_temp::<Sample>(key, (now, mode.map(|mode| (Instant::now(), mode))));
                }
            });
            ctx.request_repaint();
        });
    }
    ctx.request_repaint_after(REFRESH);
    value
}

#[test]
fn w13_properties_global_resolution_never_guesses_a_title_buffer_or_missing_output() {
    assert_eq!(property_resolution_readout("Default", None), resolution_label("Default"));
    assert_eq!(property_resolution_readout("Default", Some((0, 800))), resolution_label("Default"));
    assert!(property_resolution_readout("Default", Some((1280, 800))).contains("1280×800"));
    assert!(property_resolution_readout("Default", Some((1920, 1080))).contains("1920×1080"));
    assert_eq!(property_resolution_readout("Native", Some((1280, 800))), resolution_label("Native"));
    assert_eq!(property_resolution_readout("640x360", Some((1280, 800))), "640x360");
}

fn resolution_label(mode: &str) -> &str {
    match mode { "Default" => t!("Use global display setting"), "Native" => t!("Native display resolution"), other => other }
}

#[cfg(all(test,target_os = "linux"))]
#[test]
fn w194_compat_back_restores_the_real_opener_without_writing() {
    let mut state = manage::ManageState::default();
    state.gap5_tools = Some(manage::Gap5Tools { owner:7, id:42, path:None, current:None,
        properties_generation:1, initial_index:0,
        options:vec![(None,"Automatic".into()),(Some("stub".into()),"Stub tool".into())],
        registrations: Vec::new(), armed:false });
    let mut focus = crate::bigpicture::focus::Focus::default();
    assert!(state.cancel_inline_confirm(&mut focus));
    assert!(state.gap5_tools.is_none() && focus.current == Some(Id::unique(("bp-manage-compat-tool",42u32))));
    assert!(!state.cancel_inline_confirm(&mut focus));
}

#[test]
fn w40_property_resolution_new_inherited_and_explicit_choices_are_same_exact_cap() {
    use crate::app::ResolutionPreset::*;
    let choices=resolution_choices(None);
    for (preset,wire,w,h) in [(HdPlus,"1600x900",1600,900),(Sd576,"1024x576",1024,576),
        (Sd450,"800x450",800,450),(Sd360,"640x360",640,360)] {
        assert_eq!(choices.iter().filter(|s|**s==wire).count(),1);
        for internal in [false,true] {
            assert_eq!(property_resolution_saved_limit("Default",preset,internal),Ok(Some((w,h,internal))));
            assert_eq!(property_resolution_saved_limit(wire,FullHd,internal),Ok(Some((w,h,internal))));
            assert_eq!(property_resolution_saved_limit("Native",preset,internal),Ok(None));
        }
    }
    assert_eq!(property_resolution_saved_limit("Default",Default,false),Ok(None));
}

#[test]
fn w181_resolution_selection_preserves_custom_values_and_default() {
    let options = resolution_choices(Some("1680x1050"));
    assert_eq!(options.last(), Some(&"1680x1050"));
    assert_eq!(options[0], "Default");
    assert_eq!(resolution_choices(Some("1280x720")), resolution_choices(None));
}

/// Read-only visibility for shared chrome. Keep the chooser's interaction
/// state private; only the Properties renderer can open, close or apply it.
pub(super) fn properties_dropdown_is_open(ui: &Ui, app_id: AppId) -> bool {
    let frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data(|data| {
        data.get_temp::<PropertiesDropdownSession>(properties_dropdown_key())
            .is_some_and(|sheet| sheet.scope.app == app_id && performance_contiguous(sheet.last_frame, frame))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SoundtrackPropAction {
    None,
    BrowseFiles,
    OpenStorePage,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchPreviewAction {
    None,
    ResetCompat,
    RefreshPreview,
}

// The page scroller follows Place::Page only. Keep the pinned rail's own offset,
// otherwise its minimum-size targets cannot be reached on a short viewport.
#[derive(Clone, Copy, Default)]
struct PropertiesRailScroll {
    offset: f32,
    anchor: Option<usize>,
    height: f32,
    row_h: f32,
}

impl PropertiesRailScroll {
    fn update(&mut self, anchor: usize, rows: usize, row_h: f32, height: f32, wheel: f32) -> f32 {
        let limit = (rows as f32 * row_h - height).max(0.0);
        let anchor_changed = self.anchor != Some(anchor);
        // A new rail selection must become visible even if wheel inertia
        // arrives in the same frame. Wheel-only frames (including the first
        // one) still scroll without snapping back to the selected row.
        if wheel != 0.0 && wheel.is_finite() && (!anchor_changed || self.anchor.is_none()) {
            self.offset -= wheel;
        } else if anchor_changed || self.height != height || self.row_h != row_h {
            // Reveal just enough to show the selected tab. If even one row does
            // not fit, align its top; do not reduce its logical hit target.
            let top = anchor as f32 * row_h;
            self.offset = self.offset.clamp((top + row_h.min(height) - height).max(0.0), top);
        }
        self.anchor = Some(anchor);
        self.height = height;
        self.row_h = row_h;
        self.offset = self.offset.clamp(0.0, limit);
        self.offset
    }
}

/// Paint the left `240px` navigation rail (`#2b2d33`) of the 2-column Properties Modal.
/// Returns `Some(tab)` if the user selected a tab this frame.
fn paint_properties_left_rail(
    ui: &Ui,
    focus: &mut Focus,
    layout: PropertiesModalLayout,
    (app_id, game_title): (AppId, &str),
    active_tab: GamePropertiesTab,
    tabs: &[GamePropertiesTab],
    locked_tab: bool,
    (rail_scale, chrome_scale): (f32, f32),
    profile: RailProfile,
) -> Option<GamePropertiesTab> {
    let s = primitives::sanitize_scale(rail_scale);
    let chrome_scale = primitives::sanitize_scale(chrome_scale);
    // W26 calibrates the rail independently, but the live viewport starts
    // after the shorter, unscaled host chrome. Offset only this pinned rail.
    let native = s > chrome_scale;
    let chrome_delta = (chrome::header_height(layout.nav_rect, s)
        - chrome::header_height(layout.nav_rect, chrome_scale)).max(0.0);
    let p = ui.painter();
    p.rect_filled(layout.nav_rect, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);

    let nav_p = p.with_clip_rect(layout.nav_rect.intersect(p.clip_rect()));
    let odin_wide = profile == RailProfile::OdinWide;
    let pad_x = ((if odin_wide { 31.0 } else if native { 28.0 } else { 26.0 }) * s)
        .min(layout.nav_rect.width() * 0.25);
    let title_inset = if odin_wide {
        // tb1d2.properties.* Node 24: `padding: 48px 16px 0px 30.9493px`.
        (31.0 * s).min(layout.nav_rect.width() * 0.25)
    } else {
        profile.label(true, s, pad_x).0.min(layout.nav_rect.width() * 0.25)
    };
    let title_top = layout.nav_rect.top() + chrome_delta + (if odin_wide { 8.0 } else { 10.0 }) * s;
    let title_max_w = (layout.nav_rect.width()
        - title_inset
        - if odin_wide { 16.0 * s } else { title_inset })
        .max(1.0);
    let heading = if game_title.trim().is_empty() {
        t!("Properties")
    } else {
        game_title
    };
    paint::line(
        &nav_p,
        pos2(layout.nav_rect.left() + title_inset, title_top),
        Align2::LEFT_TOP,
        heading,
        w::font_bold(SpTypography::PAGE_TITLE * s),
        SpPalette::HIGH_EMPHASIS,
        title_max_w,
    );

    let rows_top = (layout.nav_rect.top() + chrome_delta + 52.0 * s).min(layout.nav_rect.bottom());
    let rows_bottom = (layout.nav_rect.bottom() - 8.0 * s).max(rows_top);
    let rows = Rect::from_min_max(pos2(layout.nav_rect.left(), rows_top), pos2(layout.nav_rect.right(), rows_bottom));
    let avail_h = rows.height();
    let ppp = ui.ctx().pixels_per_point();
    let floor = if odin_wide && ppp.is_finite() && ppp > 0.0 {
        paint::MIN_HIT_TARGET_PX / ppp
    } else {
        paint::MIN_HIT_TARGET_PX
    };
    // Preserve the established 44–48px targets up to 1x; on OdinWide lock
    // to the exact 42 CSS px pitch (59.64 px at 1.42×) across HiDPI densities.
    if tabs.is_empty() { return None; }
    // Offset/focus is dynamic; pitch and both label metrics only depend on these inputs.
    let key = (profile as u8, avail_h.to_bits(), tabs.len(), s.to_bits(), pad_x.to_bits(), floor.to_bits());
    type RailMetrics = ((u8, u32, usize, u32, u32, u32), (f32, [(f32, f32); 2]));
    let metrics_id = ui.make_persistent_id("sp-properties-pitch-labels-v1");
    let (row_h, labels) = ui.ctx().data_mut(|d| {
        if let Some((_, hit)) = d.get_temp::<RailMetrics>(metrics_id).filter(|(k, _)| *k == key) {
            return hit;
        }
        let value = (profile.row_height(avail_h, tabs.len(), s, floor),
            [profile.label(false, s, pad_x), profile.label(true, s, pad_x)]);
        d.insert_temp(metrics_id, (key, value));
        value
    });
    let focused = (!locked_tab && !focus.by_pointer)
        .then(|| tabs.iter().position(|tab| Some(tab.id()) == focus.current))
        .flatten();
    let anchor = focused.unwrap_or_else(|| tabs.iter().position(|tab| *tab == active_tab).unwrap_or(0));
    let clip = rows.intersect(nav_p.clip_rect());
    // The host page samples this same wheel delta after drawing. Consume only
    // vertical input over an overflowing rail, leaving right-pane scrolling alone.
    let overflow_height = if profile == RailProfile::OdinWide { row_h } else { floor };
    let wheel = if !locked_tab && overflow_height * tabs.len() as f32 > avail_h && ui.rect_contains_pointer(clip) {
        ui.ctx().input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta.y))
    } else {
        0.0
    };
    let scroll_id = ui.make_persistent_id(("sp-properties-rail-scroll", app_id));
    let offset = ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<PropertiesRailScroll>(scroll_id).update(anchor, tabs.len(), row_h, avail_h, wheel)
    });
    let mut y = rows_top - offset;
    // Neither the pointer nor a scrolling row may cover the fixed game title.
    let nav_p = nav_p.with_clip_rect(clip);
    let mut chosen: Option<GamePropertiesTab> = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut tool_nav = qa_tool_properties::Nav::start(ui, app_id, qa_tool_properties::Phase::Properties, !locked_tab);

    for &tab in tabs {
        let rect = Rect::from_min_size(
            pos2(layout.nav_rect.left(), y),
            vec2(layout.nav_rect.width(), row_h),
        );
        let tab_id = tab.id();
        let enter_on_a = !locked_tab && tab == active_tab && focus.controller_press_on(tab_id);
        let hit = if locked_tab {
            // Keep the category marker, not a second focusable target under a review.
            focus::Hit { focused: false, activated: false, glow: 0.0, response: None }
        } else {
            let hit = focus.item(ui, tab_id, rect, clip, Place::Bar);
            record_qa_focus_label(tab_id, rect, clip, hit.focused, tab.label());
            hit
        };
        // The rail has consumed A: entering the form must not submit its first row.
        if enter_on_a && hit.activated {
            focus.set_first_page_entry(true);
            ui.ctx().request_repaint();
        }
        if hit.focused {
            focus.hide_ring();
        }
        if let Some(resp) = hit.response {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }

        let active = tab == active_tab;
        let focused_here = hit.focused;
        let emphasized = focused_here || active;
        let border_w = if odin_wide { (1.41 * s).max(2.0) } else { (1.6 * s).max(2.0) };
        if emphasized {
            let grad_rect = if active && odin_wide {
                Rect::from_min_max(pos2((rect.left() + border_w).min(rect.right()), rect.top()), rect.max)
            } else {
                rect
            };
            let start_color = if active && (focused_here || !odin_wide) {
                SpPalette::ACTIVE_TAB_BLUE_40
            } else {
                SpPalette::ACTIVE_TAB_BLUE_22
            };
            primitives::sp_horizontal_gradient(
                &nav_p, grad_rect, CornerRadius::ZERO,
                start_color,
                Color32::TRANSPARENT,
            );
        }
        if active {
            let accent = Rect::from_min_size(rect.min, vec2(border_w, rect.height()));
            nav_p.rect_filled(accent, CornerRadius::ZERO, SpPalette::BLUE_8);
        }
        let ink = if emphasized { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_12 };
        let (leading, em) = labels[active as usize];
        let leading = leading.min(rect.width() * 0.25);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let tool_ink = qa_tool_properties::Cursor::start(ui, app_id, tool_nav.is_some() && !hit.activated);
        paint::line(
            &nav_p, pos2(rect.left() + leading, rect.center().y), Align2::LEFT_CENTER,
            tab.label(), w::font(SpTypography::FIELD_LABEL * s * em), ink,
            (rect.width() - leading - pad_x).max(1.0),
        );

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(nav) = &mut tool_nav {
            nav.row(tool_ink, ui, tab_id, rect, clip, qa_tool_properties::tab_action(tab), hit.focused && !hit.activated && active_tab == tab);
        }
        if !locked_tab && (hit.activated || (hit.focused && !focus.by_pointer && active_tab != tab)) {
            chosen = Some(tab);
        }
        y += row_h;
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(nav) = tool_nav { nav.finish(ui, focus); }
    chosen
}

fn wide_version_header(ui: &Ui, clip: Rect, x: f32, wdt: f32, form: WideBody) {
    let p = ui.painter().with_clip_rect(clip);
    let s = form.unit;
    let intro = Rect::from_min_size(pos2(x, form.first()), vec2(wdt, 40.0 * s));
    let inset = (12.0 * s).min(wdt * 0.08);
    p.rect_filled(intro, primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6);
    paint::line(&p, pos2(x + inset, intro.top() + 2.0 * s), Align2::LEFT_TOP, t!("Selected game version"),
        w::font(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL, (wdt - 2.0 * inset).max(1.0));
    paint::line(&p, pos2(x + inset, intro.bottom() - 2.0 * s), Align2::LEFT_BOTTOM,
        t!("These versions are provided by the developer and may be unstable."),
        w::font(SpTypography::FIELD_DESC * s), SpPalette::GREYNEUTRAL_12, (wdt - 2.0 * inset).max(1.0));
    let (top, height) = form.version_header();
    let header = Rect::from_min_size(pos2(x, top), vec2(wdt, height));
    p.rect_filled(header, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_8);
    let font = w::font_medium(13.0 * s);
    paint::line(&p, pos2(x + 40.0 * s, header.center().y), Align2::LEFT_CENTER,
        t!("Name and description"), font.clone(), SpPalette::FIELD_LABEL, wdt * 0.60);
    paint::line(&p, pos2(header.right() - 8.0 * s, header.center().y), Align2::RIGHT_CENTER,
        t!("Last updated"), font, SpPalette::GREYNEUTRAL_11, wdt * 0.27);
}

#[allow(clippy::too_many_arguments)]
fn wide_version_row(ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    branch: &model::Branch, status: Option<&str>, selected: bool, index: usize, s: f32) -> bool {
    let hit = focus.item(ui, id, rect, clip, Place::Page);
    let name = if branch.name == "public" { t!("Default public version") } else { &branch.name };
    record_qa_focus_label(id, rect, clip, hit.focused, name);
    if let Some(resp) = hit.response { resp.on_hover_cursor(egui::CursorIcon::PointingHand); }
    let p = ui.painter().with_clip_rect(clip.intersect(rect));
    let alt = Color32::from_rgb(44, 48, 58);
    let bg = if hit.focused {
        SpPalette::SETTINGS_FOCUS_END
    } else if index % 2 == 0 {
        alt
    } else {
        SpPalette::GREYNEUTRAL_6
    };
    p.rect_filled(rect, CornerRadius::ZERO, bg);
    let dot = pos2(rect.left() + 19.0 * s, rect.center().y);
    if selected {
        // Official tb1d2.properties.betas.png radio indicator: blue outer rim,
        // crisp white ring, and blue center core paired with 2px BLUE_8 left bar.
        p.rect_filled(Rect::from_min_size(rect.min, vec2(2.0 * s, rect.height())),
            CornerRadius::ZERO, SpPalette::BLUE_8);
        p.circle_filled(dot, 6.5 * s, SpPalette::BLUE_8);
        p.circle_filled(dot, 5.0 * s, SpPalette::HIGH_EMPHASIS);
        p.circle_filled(dot, 3.4 * s, SpPalette::BLUE_8);
    } else {
        p.circle_stroke(dot, 5.5 * s, Stroke::new((1.5 * s).max(1.0), SpPalette::FIELD_LABEL));
    }
    if hit.focused {
        focus.hide_ring();
        p.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.5 * s, SpPalette::FOCUS_BG), egui::StrokeKind::Inside);
    }
    let x = rect.left() + 40.0 * s;
    let max_text = (rect.width() * 0.71 - 40.0 * s).max(1.0);
    let sub = match (branch.description.is_empty(), status) {
        (true, label) => label.unwrap_or_default().to_owned(),
        (false, None) => branch.description.clone(),
        (false, Some(label)) => format!("{} · {}", branch.description, label),
    };
    let cy = rect.center().y;
    paint::line(&p, pos2(x, if sub.is_empty() { cy } else { cy - 9.0 * s }), Align2::LEFT_CENTER,
        name, w::font_semibold(SpTypography::ACTIVITY_META * s), SpPalette::HIGH_EMPHASIS, max_text);
    if !sub.is_empty() {
        paint::line(&p, pos2(x, cy + 9.0 * s), Align2::LEFT_CENTER, &sub,
            w::font(SpTypography::FIELD_DESC * s), SpPalette::FIELD_LABEL, max_text);
    }
    if branch.updated != 0 {
        paint::line(&p, pos2(rect.right() - 9.0 * s, cy), Align2::RIGHT_CENTER, &ui::date(branch.updated),
            w::font(SpTypography::FIELD_DESC * s), SpPalette::GREYNEUTRAL_12, rect.width() * 0.26);
    }
    hit.activated
}

#[allow(clippy::too_many_arguments)]
fn wide_update_selector(ui: &Ui, focus: &mut Focus, id: Id, clip: Rect, x: f32, y: f32, width: f32,
    label: &str, help: Option<&str>, value: &str, source: Option<&str>, form: WideBody) -> (bool, f32) {
    let s = form.unit;
    let (well_y, well_h, bottom) = form.selector(y, help.is_some());
    let card = Rect::from_min_max(pos2(x, y), pos2(x + width, bottom));
    let inset = 12.0 * s;
    let well = Rect::from_min_max(pos2(x + inset, well_y), pos2(card.right() - inset, well_y + well_h));
    let p = ui.painter().with_clip_rect(clip);
    let hit = focus.item(ui, id, well, clip, Place::Page);
    record_qa_focus_label(id, well, clip, hit.focused, label);
    if let Some(resp) = hit.response { resp.on_hover_cursor(egui::CursorIcon::PointingHand); }
    let card_fill = if hit.focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 };
    p.rect_filled(card, primitives::corner_radius(2.0 * s), card_fill);
    paint::line(&p, pos2(x + inset, y + 22.0 * s), Align2::LEFT_CENTER, label,
        w::font(SpTypography::FIELD_LABEL * s),
        if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL },
        width - 2.0 * inset);
    if let Some(help) = help {
        paint::line(&p, pos2(x + inset, y + 50.0 * s), Align2::LEFT_CENTER, help,
            w::font(SpTypography::FIELD_DESC * s),
            if hit.focused { SpPalette::FIELD_LABEL } else { SpPalette::GREYNEUTRAL_12 },
            width - 2.0 * inset);
    }
    let well_fill = if hit.focused { SpPalette::FOCUS_BG } else { Color32::from_rgb(68, 70, 77) };
    let well_ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL };
    p.rect_filled(well, primitives::corner_radius(2.0 * s), well_fill);
    if hit.focused {
        focus.hide_ring();
    }
    let (value_y, source_y) = form.selector_value_centers(well.center().y, source.is_some());
    paint::line(&p, pos2(well.left() + 16.0 * s, value_y), Align2::LEFT_CENTER,
        value, w::font(SpTypography::FIELD_LABEL * s), well_ink, well.width() - 52.0 * s);
    if let (Some(source), Some(source_y)) = (source, source_y) {
        paint::line(&p, pos2(well.left() + 16.0 * s, source_y), Align2::LEFT_CENTER,
            source, w::font(SpTypography::FIELD_DESC * s),
            if hit.focused { well_ink } else { SpPalette::GREYNEUTRAL_11 }, well.width() - 52.0 * s);
    }
    let tip = pos2(well.right() - 20.0 * s, well.center().y);
    p.add(egui::Shape::convex_polygon(vec![tip + vec2(-6.0*s,-3.0*s), tip + vec2(6.0*s,-3.0*s),
        tip + vec2(0.0,4.0*s)], well_ink, Stroke::NONE));
    (hit.activated, bottom)
}

fn property_field_background(ui: &Ui, rect: Rect, clip: Rect, s: f32, fill: Color32) {
    ui.painter().with_clip_rect(clip).rect_filled(
        rect, primitives::corner_radius(2.0 * s), fill,
    );
}

/// SteamOS `tb1d2.properties.*` right-pane subsection heading (`16px medium #dcdedf`, `36 CSS px`).
fn paint_properties_subheading(
    ui: &Ui, clip: Rect, left: f32, y: f32, width: f32, title: &str, h: f32, s: f32,
) -> f32 {
    let rect = Rect::from_min_size(pos2(left, y), vec2(width, h));
    let p = ui.painter().with_clip_rect(clip.intersect(rect));
    paint::line(
        &p, pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER,
        title, w::font_medium(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL, width,
    );
    y + h
}

// The shared primitive at 2da707d6 expects a raw OFF→ON coordinate and
// applies the direction-specific CSS easing itself. Do not feed it egui's
// already-eased animate_bool or the final thumb interpolation.
#[derive(Clone, Copy)]
struct DirectTogglePhase {
    on: bool,
    from: f32,
    started: f64,
    last_now: f64,
    last_frame: u64,
}

impl DirectTogglePhase {
    fn endpoint(on: bool) -> f32 {
        if on { 1.0 } else { 0.0 }
    }

    fn settled(on: bool, now: f64, frame: u64) -> Self {
        Self {
            on, from: Self::endpoint(on), started: now,
            last_now: now, last_frame: frame,
        }
    }

    fn sample(self, now: f64) -> (f32, Option<std::time::Duration>) {
        let target = Self::endpoint(self.on);
        let duration = f64::from(SpMotion::TOGGLE_SECS);
        let elapsed = now - self.started;
        if self.from == target || !elapsed.is_finite() || elapsed < 0.0 || elapsed >= duration {
            return (target, None);
        }
        let t = (elapsed / duration) as f32;
        let raw = self.from + (target - self.from) * t;
        let next = std::time::Duration::from_secs_f64((duration - elapsed).min(1.0 / 60.0));
        (raw, Some(next))
    }

    fn advance(&mut self, on: bool, now: f64, frame: u64, moving: bool)
        -> (f32, Option<std::time::Duration>)
    {
        // A row that wasn't drawn last frame must not replay its old value
        // when scrolling back, uncovering a dialog, or returning to a page.
        if !moving || !now.is_finite() || !self.last_now.is_finite() || now < self.last_now
            || frame < self.last_frame || frame.saturating_sub(self.last_frame) > 1
        {
            *self = Self::settled(on, now, frame);
        } else if self.on != on {
            let (from, _) = self.sample(now);
            *self = Self { on, from, started: now, last_now: now, last_frame: frame };
        }
        self.last_frame = frame;
        self.last_now = now;
        self.sample(now)
    }
}

/// Visual-only clock for the three calibrated direct sp_toggle call paths.
/// Keep each row's existing input ID, layout, and state/persistence handlers.
pub(crate) fn mt38_direct_toggle_phase(
    ui: &Ui, id: Id, track: Rect, clip: Rect, on: bool, force_instant: bool,
) -> f32 {
    let moving = !force_instant && !paint::is_reduced_motion_ctx(ui.ctx())
        && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && track.is_finite() && track.intersect(clip).intersect(ui.clip_rect()).is_positive()
        && super::super::handoff::focused(ui.ctx());
    let now = ui.input(|input| input.time);
    let frame = ui.ctx().cumulative_frame_nr();
    let (raw, delay) = ui.ctx().data_mut(|data| {
        let key = id.with("mt38-raw-phase");
        let mut motion = data.get_temp::<DirectTogglePhase>(key)
            .unwrap_or_else(|| DirectTogglePhase::settled(on, now, frame));
        let sample = motion.advance(on, now, frame, moving);
        data.insert_temp(key, motion);
        sample
    });
    if let Some(delay) = delay {
        ui.ctx().request_repaint_after(delay);
    }
    raw
}

#[cfg(test)]
#[test]
fn mt38_direct_phase_is_linear_in_both_directions_and_stops_at_endpoint() {
    let mut motion = DirectTogglePhase::settled(false, 10.0, 1);
    assert_eq!(motion.advance(true, 10.01, 2, true).0, 0.0);
    let (mid, delay) = motion.advance(true, 10.11, 3, true);
    assert!((mid - 0.5).abs() < 1e-5);
    assert!(delay.unwrap().as_secs_f64() <= 0.017);
    assert_eq!(motion.advance(true, 10.211, 4, true), (1.0, None));
    assert_eq!(motion.advance(false, 10.22, 5, true).0, 1.0);
    let (reverse, delay) = motion.advance(false, 10.27, 6, true);
    assert!((reverse - 0.75).abs() < 1e-5);
    assert!(delay.is_some());
    // A reversal keeps the raw phase; the primitive owns the elastic curve.
    assert!((motion.advance(true, 10.27, 6, true).0 - reverse).abs() < 1e-5);
    assert_eq!(motion.advance(true, 10.471, 7, true), (1.0, None));
    assert_eq!(motion.advance(false, 10.48, 8, true).0, 1.0);
    assert_eq!(motion.advance(false, 10.681, 9, true), (0.0, None));
}

#[cfg(test)]
#[test]
fn mt38_direct_phase_snaps_on_hidden_reduced_and_revisited_rows() {
    let mut motion = DirectTogglePhase::settled(false, 1.0, 1);
    assert!(motion.advance(true, 1.01, 2, true).1.is_some());
    assert_eq!(motion.advance(true, 1.04, 3, false), (1.0, None));
    assert_eq!(motion.advance(true, 1.05, 4, true), (1.0, None));
    assert_eq!(motion.advance(false, 1.06, 5, false), (0.0, None));
    assert!(motion.advance(true, 1.07, 6, true).1.is_some());
    assert_eq!(motion.advance(false, 1.08, 8, true), (0.0, None));
    assert_eq!(motion.advance(true, f64::NAN, 9, true), (1.0, None));
    assert_eq!(motion.advance(false, 1.09, 10, true), (0.0, None));
}

#[cfg(test)]
#[test]
fn mt38_direct_phase_real_ui_honors_clip_disabled_and_reduce_motion() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(500.0, 300.0));
    let track = Rect::from_min_size(pos2(20.0, 20.0), vec2(38.0, 22.0));
    let sample = |now, on, disabled, clipped, reduced| {
        paint::set_reduced_motion_ctx(&ctx, reduced);
        let mut phase = -1.0;
        let mut output = ctx.run_ui(egui::RawInput {
            time: Some(now), screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            if disabled { ui.disable(); }
            phase = mt38_direct_toggle_phase(
                ui, Id::unique("mt38-real-test"), track,
                if clipped { Rect::NOTHING } else { screen }, on, false,
            );
        });
        output.textures_delta.clear();
        phase
    };
    assert_eq!(sample(1.00, false, false, false, false), 0.0);
    assert_eq!(sample(1.01, true, false, false, false), 0.0);
    assert!((sample(1.11, true, false, false, false) - 0.5).abs() < 1e-5);
    assert_eq!(sample(1.12, true, true, false, false), 1.0);
    assert_eq!(sample(1.13, true, false, false, false), 1.0);
    assert_eq!(sample(1.14, false, false, true, false), 0.0);
    assert_eq!(sample(1.15, false, false, false, false), 0.0);
    assert_eq!(sample(1.16, true, false, false, true), 1.0);
}

/// SteamOS `tb1d2.properties.*` `#23262e` card toggle (`46px` single-line or `64px` with description,
/// `2px` radius, `#383a41` focus fill, `38×22` Valve pill switch with focus halo).
#[allow(clippy::too_many_arguments)]
fn paint_properties_card_toggle(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, sub: Option<&str>, on: bool, s: f32,
) -> bool {
    paint_properties_card_toggle_mode(ui, focus, id, rect, clip, label, sub, Some(on), true, s)
}

#[allow(clippy::too_many_arguments)]
fn paint_properties_card_toggle_mode(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, sub: Option<&str>, on: Option<bool>, active: bool, s: f32,
) -> bool {
    let hit = if active {
        focus.item(ui, id, rect, clip, Place::Page)
    } else {
        super::super::focus::Hit { focused: false, activated: false, glow: 0.0, response: None }
    };
    record_qa_focus_label(id, rect, clip, hit.focused, label);
    if hit.focused {
        focus.hide_ring();
    }
    if let Some(resp) = hit.response {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let visible = rect.intersect(clip);
    if visible.is_positive() {
        let p = ui.painter().with_clip_rect(visible);
        let fill = if hit.focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 };
        p.rect_filled(rect, primitives::corner_radius(2.0 * s), fill);
        let pad = (12.0 * s).min(rect.width() * 0.08);
        let track_w = (SpMetrics::TOGGLE_WIDTH * s).min(rect.width() * 0.25);
        let track_h = (SpMetrics::TOGGLE_HEIGHT * s).min(rect.height()).max(0.0);
        let lo_y = rect.top() + track_h * 0.5;
        let hi_y = (rect.bottom() - track_h * 0.5).max(lo_y);
        let track_cy = (if sub.is_some() { rect.top() + 23.0 * s } else { rect.center().y }).clamp(lo_y, hi_y);
        let track = Rect::from_center_size(
            pos2(rect.right() - pad - track_w * 0.5, track_cy),
            vec2(track_w, track_h),
        );
        if let Some(on) = on {
            let anim_t = mt38_direct_toggle_phase(
                ui, id.with("sp-props-card-toggle"), track, p.clip_rect(), on, false,
            );
            if hit.focused {
                let halo = track.expand(3.0 * s);
                p.rect_filled(halo, primitives::corner_radius(halo.height() * 0.5), SpPalette::GREYNEUTRAL_11);
            }
            primitives::sp_toggle(&p, track, on, hit.focused, anim_t, s);
        } else {
            // Keep the switch shape, but no off endpoint for an unknown value.
            p.rect_filled(track, primitives::corner_radius(track_h * 0.5), SpPalette::GREYNEUTRAL_8);
            paint::line(&p, track.center(), Align2::CENTER_CENTER, "?",
                w::font(13.0 * s), SpPalette::FIELD_LABEL, track_w);
        }
        let text_x = rect.left() + pad;
        let text_w = (track.left() - text_x - 12.0 * s).max(1.0);
        let ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
        let sub_ink = if hit.focused { SpPalette::FIELD_LABEL } else { SpPalette::GREYNEUTRAL_12 };
        if let Some(sub) = sub {
            paint::line(&p, pos2(text_x, rect.top() + 22.0 * s), Align2::LEFT_CENTER,
                label, w::font(SpTypography::FIELD_LABEL * s), ink, text_w);
            paint::line(&p, pos2(text_x, rect.top() + 44.0 * s), Align2::LEFT_CENTER,
                sub, w::font(SpTypography::FIELD_DESC * s), sub_ink, text_w);
        } else {
            paint::line(&p, pos2(text_x, rect.center().y), Align2::LEFT_CENTER,
                label, w::font(SpTypography::FIELD_LABEL * s), ink, text_w);
        }
        if ui.is_visible() {
            crate::shell::protect_visible_form_field(ui.ctx(),
                Some(visible.intersect(p.clip_rect())), Some(track.intersect(p.clip_rect())));
        }
    }
    hit.activated
}

// Keep a short note in the existing toggle. If it would ellipsize, put the full
// explanation below the original hit rect, in the same scrollable form.
fn properties_local_privacy_note(
    p: &egui::Painter,
    row: Rect,
    note: &str,
    s: f32,
    odin: bool,
) -> Option<(Rect, std::sync::Arc<egui::Galley>)> {
    let (pad, track, hit_outset) = if odin {
        ((12.0 * s).min(row.width() * 0.08),
            (SpMetrics::TOGGLE_WIDTH * s).min(row.width() * 0.25), 0.0)
    } else {
        let pad = 14.0 * s;
        (pad, (SpMetrics::TOGGLE_WIDTH * s).min((row.width() - 2.0 * pad).max(0.0)),
            ((paint::MIN_HIT_TARGET_PX - row.height()) * 0.5).max(0.0))
    };
    let inline_width = (row.width() - 2.0 * pad - track - 12.0 * s).max(1.0);
    let font = w::font(SpTypography::FIELD_DESC * s);
    if paint::text_width(p, note, font.clone()) <= inline_width {
        return None;
    }
    let note_pad = pad.min(row.width() * 0.25);
    let note_width = (row.width() - 2.0 * note_pad).max(1.0);
    let mut job = egui::text::LayoutJob::simple(
        note.to_owned(), font, SpPalette::GREYNEUTRAL_11, note_width,
    );
    job.wrap.break_anywhere = true;
    let galley = p.layout_job(job);
    let rect = Rect::from_min_size(
        pos2(row.left() + note_pad, row.bottom() + hit_outset + 4.0 * s),
        vec2(note_width, galley.size().y),
    );
    Some((rect, galley))
}

#[test]
fn w52_properties_local_privacy_wraps_without_extending_the_toggle_hit() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 720.0));
    let mut checked = 0;
    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
        |ui| {
            for lang in i18n::Lang::ALL {
                let note = t!("Aurora only. Steam account privacy is unchanged.", @lang lang);
                for s in [1.0, 1.42, 1.5] {
                    let natural = paint::text_width(ui.painter(), note, w::font(SpTypography::FIELD_DESC * s));
                    let narrow = Rect::from_min_size(pos2(20.0, 80.0), vec2(natural * 0.58, 34.0 * s));
                    let wide = Rect::from_min_size(narrow.min, vec2(natural + 120.0 * s, 64.0 * s));
                    for odin in [false, true] {
                        assert!(properties_local_privacy_note(ui.painter(), wide, note, s, odin).is_none());
                        let (bounds, galley) = properties_local_privacy_note(ui.painter(), narrow, note, s, odin)
                            .expect("a caption too long for the toggle stays readable");
                        let hit_bottom = if odin { narrow.bottom() } else {
                            narrow.center().y + narrow.height().max(paint::MIN_HIT_TARGET_PX) * 0.5
                        };
                        assert!(bounds.top() > hit_bottom);
                        assert!(bounds.left() >= narrow.left() && bounds.right() <= narrow.right() + 0.01);
                        assert!(galley.rows.len() > 1 && !galley.elided, "{lang:?} {s} {odin}");
                        assert!(galley.size().x <= bounds.width() + 1.0);
                        assert!((bounds.height() - galley.size().y).abs() < 0.01);
                        checked += 1;
                    }
                }
            }
        });
    output.textures_delta.clear();
    assert_eq!(checked, 30);
}

/// SteamOS `tb1d2.properties.{compatibility,controller}` `64px` `#23262e` card with
/// right-aligned `40px` `#44464d` dropdown well (inverting to `#ffffff`/`#0e141b` on focus).
#[allow(clippy::too_many_arguments)]
fn paint_properties_card_dropdown(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, sub: Option<&str>, value: &str, s: f32,
) -> bool {
    paint_properties_card_dropdown_mode(ui, focus, id, rect, clip, label, sub, value, true, s)
}

#[allow(clippy::too_many_arguments)]
fn paint_properties_card_dropdown_mode(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, sub: Option<&str>, value: &str, active: bool, s: f32,
) -> bool {
    let hit = if active {
        focus.item(ui, id, rect, clip, Place::Page)
    } else {
        super::super::focus::Hit { focused: false, activated: false, glow: 0.0, response: None }
    };
    record_qa_focus_label(id, rect, clip, hit.focused, label);
    if hit.focused {
        focus.hide_ring();
    }
    if let Some(resp) = hit.response {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let visible = rect.intersect(clip);
    if visible.is_positive() {
        let p = ui.painter().with_clip_rect(visible);
        let cr = primitives::corner_radius(2.0 * s);
        let card_fill = if hit.focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 };
        p.rect_filled(rect, cr, card_fill);
        let pad = (12.0 * s).min(rect.width() * 0.08);
        let inner_w = (rect.width() - 2.0 * pad).max(1.0);
        // Official tb1d2.properties.{general,controller,compatibility}.layout.json:
        // `--gamepad-field-control-min-width: 250px`, expanding up to 290px only when
        // the value text requires it (e.g. long Proton tool names), capped at 50% inner width.
        let value_need = paint::text_width(&p, value, w::font(SpTypography::FIELD_LABEL * s)) + 48.0 * s;
        let well_w = value_need.clamp(250.0 * s, 290.0 * s).min(inner_w * 0.5);
        let well_h = (40.0 * s).min((rect.height() - 6.0 * s).max(0.0)).min(rect.height());
        let well = Rect::from_center_size(
            pos2(rect.right() - pad - well_w * 0.5, rect.center().y),
            vec2(well_w, well_h),
        );
        let well_fill = if hit.focused { SpPalette::FOCUS_BG } else { Color32::from_rgb(0x44, 0x46, 0x4d) };
        let well_ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL };
        p.rect_filled(well, cr, well_fill);
        let text_x = rect.left() + pad;
        let text_w = (well.left() - text_x - 12.0 * s).max(1.0);
        let title_ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
        let sub_ink = if hit.focused { SpPalette::FIELD_LABEL } else { SpPalette::GREYNEUTRAL_12 };
        if let Some(sub) = sub {
            paint::line(&p, pos2(text_x, rect.center().y - 10.0 * s), Align2::LEFT_CENTER,
                label, w::font(SpTypography::FIELD_LABEL * s), title_ink, text_w);
            paint::line(&p, pos2(text_x, rect.center().y + 12.0 * s), Align2::LEFT_CENTER,
                sub, w::font(SpTypography::FIELD_DESC * s), sub_ink, text_w);
        } else {
            paint::line(&p, pos2(text_x, rect.center().y), Align2::LEFT_CENTER,
                label, w::font(SpTypography::FIELD_LABEL * s), title_ink, text_w);
        }
        let inner_pad = (14.0 * s).min(well_w * 0.12);
        let glyph = (5.5 * s).min(well_w * 0.08);
        let tip = pos2(well.right() - inner_pad - glyph, well.center().y);
        p.add(egui::Shape::convex_polygon(vec![
            tip + vec2(-glyph, -glyph * 0.45),
            tip + vec2(glyph, -glyph * 0.45),
            tip + vec2(0.0, glyph * 0.55),
        ], well_ink, Stroke::NONE));
        paint::line(&p, pos2(well.left() + inner_pad, well.center().y), Align2::LEFT_CENTER,
            value, w::font(SpTypography::FIELD_LABEL * s), well_ink,
            (well_w - 2.0 * inner_pad - 3.0 * glyph).max(1.0));
        if ui.is_visible() {
            crate::shell::protect_visible_form_field(ui.ctx(), Some(visible.intersect(p.clip_rect())), None);
        }
    }
    hit.activated
}

/// SteamOS `tb1d2.properties.{localfiles,gamerecording}` `64px` `#23262e` card with
/// right-aligned `40px` action button well (`rgba(255,255,255,0.15)` idle, `#ffffff` / red focused).
#[allow(clippy::too_many_arguments)]
fn paint_properties_card_action(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, sub: Option<&str>, btn_label: Option<&str>, danger: bool, s: f32,
) -> bool {
    let hit = focus.item(ui, id, rect, clip, Place::Page);
    record_qa_focus_label(id, rect, clip, hit.focused, label);
    if hit.focused {
        focus.hide_ring();
    }
    if let Some(resp) = hit.response {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    paint_properties_action_face(ui, rect, clip, label, sub, btn_label.unwrap_or(label),
        danger, hit.focused, true, true, s);
    if ui.is_visible() {
        crate::shell::protect_visible_form_field(ui.ctx(), Some(rect.intersect(clip).intersect(ui.clip_rect())), None);
    }
    hit.activated
}

#[allow(clippy::too_many_arguments)]
fn paint_properties_action_face(
    ui: &Ui, rect: Rect, clip: Rect, label: &str, sub: Option<&str>, button_text: &str,
    danger: bool, focused: bool, enabled: bool, card: bool, s: f32,
) {
    let visible = rect.intersect(clip);
    if visible.is_positive() {
        let p = ui.painter().with_clip_rect(visible);
        let cr = primitives::corner_radius(2.0 * s);
        if card {
            let card_fill = if focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 };
            p.rect_filled(rect, cr, card_fill);
        } else {
            p.line_segment(
                [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
                Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR),
            );
        }
        let pad = (12.0 * s).min(rect.width() * 0.08);
        let inner_w = (rect.width() - 2.0 * pad).max(1.0);
        let font = w::font(SpTypography::FIELD_LABEL * s);
        let measured = paint::text_width(&p, button_text, font.clone()) + 32.0 * s;
        let btn_w = measured.clamp(140.0 * s, 260.0 * s).min(inner_w * 0.48);
        let btn_h = (40.0 * s).min((rect.height() - 6.0 * s).max(0.0)).min(rect.height());
        let btn_rect = Rect::from_center_size(
            pos2(rect.right() - pad - btn_w * 0.5, rect.center().y),
            vec2(btn_w, btn_h),
        );
        let (btn_fill, btn_ink) = match (enabled, danger, focused) {
            (false, _, _) => (Color32::from_rgb(0x3b, 0x3e, 0x43), SpPalette::GREYNEUTRAL_12),
            (true, true, true) => (SpPalette::DESTRUCTIVE_RED, SpPalette::HIGH_EMPHASIS),
            (true, true, false) => (Color32::from_rgb(0x44, 0x46, 0x4d), SpPalette::DESTRUCTIVE_RED),
            (true, false, true) => (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK),
            (true, false, false) => (Color32::from_rgb(0x44, 0x46, 0x4d), SpPalette::FIELD_LABEL),
        };
        p.rect_filled(btn_rect, cr, btn_fill);
        paint::line(&p, btn_rect.center(), Align2::CENTER_CENTER,
            button_text, font.clone(), btn_ink, (btn_w - 16.0 * s).max(1.0));
        let text_x = rect.left() + pad;
        let text_w = (btn_rect.left() - text_x - 12.0 * s).max(1.0);
        let title_ink = if danger && !focused {
            SpPalette::DESTRUCTIVE_RED
        } else if focused {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::FIELD_LABEL
        };
        let sub_ink = if focused { SpPalette::FIELD_LABEL } else { SpPalette::GREYNEUTRAL_12 };
        if let Some(sub) = sub {
            paint::line(&p, pos2(text_x, rect.center().y - 10.0 * s), Align2::LEFT_CENTER,
                label, font, title_ink, text_w);
            paint::line(&p, pos2(text_x, rect.center().y + 12.0 * s), Align2::LEFT_CENTER,
                sub, w::font(SpTypography::FIELD_DESC * s), sub_ink, text_w);
        } else {
            paint::line(&p, pos2(text_x, rect.center().y), Align2::LEFT_CENTER,
                label, font, title_ink, text_w);
        }
    }
}

// A locked Move/Verify remains a Button with the same face and caption,
// but has no focus item, press path, or selectable menu action.
#[allow(clippy::too_many_arguments)]
// Render the real control on an egui-disabled surface. Only the cap's
// read-only Y/F4 explanation may retain navigation focus; its A edge is
// consumed and cannot operate the picker or transfer to another row.
fn paint_readonly_property_preference(
    ui: &mut Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, help_focus: bool,
    draw: impl FnOnce(&Ui, &mut Focus),
) {
    if focus.current == Some(id) {
        focus.take_press();
        if !help_focus {
            focus.current = None;
        }
    }
    let mut disabled = ui.new_child(egui::UiBuilder::new()
        .id_salt(("readonly-properties-preference", id)).max_rect(rect).disabled());
    disabled.set_clip_rect(clip.intersect(ui.clip_rect()));
    if help_focus {
        draw(&disabled, focus);
    } else {
        draw(&disabled, &mut Focus::default());
    }
}

#[cfg(any(test, target_os = "linux"))]
fn paint_unknown_internal_display(ui: &Ui, rect: Rect, clip: Rect, reason: &str, s: f32) {
    let visible = rect.intersect(clip);
    if !visible.is_positive() { return; }
    let p = ui.painter().with_clip_rect(visible);
    p.rect_filled(rect, primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6);
    let pad = (12.0 * s).min(rect.width() * 0.08);
    let track_w = (SpMetrics::TOGGLE_WIDTH * s).min(rect.width() * 0.25);
    let track_h = (SpMetrics::TOGGLE_HEIGHT * s).min(rect.height());
    let track = Rect::from_center_size(
        pos2(rect.right() - pad - track_w * 0.5, rect.center().y), vec2(track_w, track_h),
    );
    // Neither end of the switch is selected when no value is verified.
    p.rect_stroke(track, primitives::corner_radius(track_h * 0.5),
        Stroke::new(s, SpPalette::GREYNEUTRAL_11), egui::StrokeKind::Inside);
    p.line_segment([track.center() - vec2(4.0 * s, 0.0), track.center() + vec2(4.0 * s, 0.0)],
        Stroke::new(s, SpPalette::GREYNEUTRAL_12));
    let x = rect.left() + pad;
    let w = (track.left() - x - pad).max(1.0);
    paint::line(&p, pos2(x, rect.center().y - 8.0 * s), Align2::LEFT_CENTER,
        t!("Apply to internal display"), w::font(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL, w);
    paint::line(&p, pos2(x, rect.center().y + 9.0 * s), Align2::LEFT_CENTER,
        reason, w::font(SpTypography::FIELD_DESC * s), SpPalette::GREYNEUTRAL_12, w);
}

fn paint_locked_property_button(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    title: &str, caption: &str, reason: &str, card: bool, s: f32,
) {
    if focus.current == Some(id) {
        focus.take_press();
        focus.current = None;
    }
    let visible = rect.intersect(clip);
    if visible.is_positive() {
        let response = ui.interact(visible, id, egui::Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(
            egui::Role::Button, false, format!("{caption} · {reason}")));
        paint_properties_action_face(ui, rect, clip, title, Some(reason), caption,
            false, false, false, card, s);
    }
}

// Compare only the actual presentation and review inputs. In particular,
// last_frame changes on every paint and must never invalidate a stable press.
fn dlc_content_identity(
    state: &manage::ManageState, rows: &[(AppId, String)], app: Option<&model::OwnedApp>,
) -> Id {
    let draft = state.dlc_draft.as_ref().map(|d| (
        d.scope.owner, d.scope.epoch, d.scope.app, d.scope.visit, &d.scope.source,
        &d.branch, &d.language, &d.baseline_enabled, &d.baseline_disabled, &d.enabled, &d.disabled,
    ));
    let mut key = Id::new(("properties-dlc", draft, rows, &state.installed_build, app.map(|a| a.app_id)));
    for depot in &state.installed_depots {
        key = key.with((depot.depot, depot.manifest, depot.size, depot.dlc_app));
    }
    if let Some(app) = app {
        for depot in &app.depots {
            key = key.with((depot.id, depot.dlc_app, &depot.os, &depot.arch, &depot.language,
                &depot.realm, depot.low_violence, depot.shared_install, &depot.manifests));
        }
    }
    key
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DlcEditCopy {
    None,
    Unverified,
    Verified,
}

// The edit surface needs the same current selected installation and baseline
// that the actual freeze/submit path can later recheck. Merely being listed
// in a catalogue or showing a preferred value does not prove a usable copy.
fn dlc_edit_copy(
    app: AppId, selected: Option<&model::InstalledGame>, copies: &[model::InstalledGame],
    scan_complete: bool, build: u64, depots: &[local::manage::InstalledDepot],
) -> DlcEditCopy {
    let Some(game) = selected else {
        return if scan_complete && !copies.iter().any(|g| g.app_id == app) {
            DlcEditCopy::None
        } else {
            DlcEditCopy::Unverified
        };
    };
    let mut matching = copies.iter().filter(|g| g.app_id == app && g.library == game.library);
    let exact = matching.next().is_some_and(|g| g.install_dir == game.install_dir
        && g.last_updated == game.last_updated && g.size_on_disk == game.size_on_disk
        && g.state == game.state) && matching.next().is_none();
    let mut seen = std::collections::HashSet::with_capacity(depots.len());
    let valid_depots = !depots.is_empty() && depots.iter().all(|d|
        d.depot != 0 && d.manifest != 0 && seen.insert(d.depot));
    if app != 0 && game.app_id == app && scan_complete && exact && build != 0 && valid_depots
        && matches!(game.state, model::InstallState::Installed | model::InstallState::UpdateRequired) {
        DlcEditCopy::Verified
    } else {
        DlcEditCopy::Unverified
    }
}

#[derive(Debug, PartialEq, Eq)]
struct DlcPayloadReadout {
    installed: bool,
    disk_bytes: Option<u64>,
    saved_enabled: bool,
}

fn dlc_payload_readout(
    child: AppId,
    has_copy: bool,
    has_catalog_depot: bool,
    depots: &[local::manage::InstalledDepot],
    snap: &crate::builtin::library::GameManageSnapshot,
) -> DlcPayloadReadout {
    let mut installed = false;
    let mut total = Some(0u64);
    for depot in depots.iter().filter(|depot| has_copy && depot.dlc_app == Some(child)) {
        let proven = depot.depot != 0 && depot.manifest != 0
            && depots.iter().filter(|other| other.depot == depot.depot).count() == 1;
        installed |= proven;
        total = total.and_then(|sum| {
            (proven && depot.size > 0).then(|| sum.checked_add(depot.size)).flatten()
        });
    }
    let saved_enabled = !snap.disabled_dlc.contains(&child)
        && (!has_copy || !has_catalog_depot || installed || snap.enabled_dlc.contains(&child));
    // Steam's DLC row describes bytes on disk. Neither catalog estimates nor
    // queued, downloading or verifying bytes from the parent can support it.
    DlcPayloadReadout { installed, disk_bytes: total.filter(|&bytes| bytes > 0), saved_enabled }
}

fn dlc_payload_row_id(app: AppId, child: AppId) -> Id {
    Id::unique(("bp-manage-dlc", app, child))
}

fn retire_dlc_payload_input(ctx: &egui::Context, id: Id) {
    // A gesture first revealed on this row must not survive hiding/locking it,
    // even when both passes happen in the same frame.
    ctx.data_mut(|data| { data.remove::<CompleteRowInput>(id.with("complete-row-input")); });
}

fn dlc_review_text(p: &egui::Painter, detail: &str, width: f32, s: f32) -> (f32, std::sync::Arc<egui::Galley>) {
    let offset = 24.0 * s + paint::text_width(p, icons::WARNING, w::font(16.0 * s));
    let mut job = egui::text::LayoutJob::simple(detail.to_owned(),
        w::font(SpTypography::ACTIVITY_META * s), SpPalette::HIGH_EMPHASIS,
        (width - offset - 12.0 * s).max(1.0));
    job.wrap.break_anywhere = true;
    (offset, p.layout_job(job))
}

fn paint_locked_dlc_action(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, state: &str, s: f32,
) {
    if focus.current == Some(id) {
        focus.take_press();
        focus.current = None;
    }
    let visible = rect.intersect(clip);
    if visible.is_positive() {
        let response = ui.interact(visible, id, egui::Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, false, state));
        let p = ui.painter().with_clip_rect(visible);
        p.rect_filled(rect, primitives::corner_radius(2.0 * s), Color32::from_rgb(0x3b, 0x3e, 0x43));
        paint::line(&p, rect.center(), Align2::CENTER_CENTER, state,
            w::font(SpTypography::FIELD_LABEL * s), SpPalette::GREYNEUTRAL_12,
            (rect.width() - 16.0 * s).max(1.0));
    }
}

/// Passive Properties info rows never accept a pointer or controller action.
fn paint_locked_property(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, title: &str, reason: &str, card: bool, s: f32,
) {
    if focus.current == Some(id) {
        focus.take_press();
        focus.current = None;
    }
    if card {
        paint_properties_card_info(ui, rect, clip, title, reason, s);
    } else if rect.intersects(clip) {
        let p = ui.painter().with_clip_rect(clip.intersect(rect));
        primitives::sp_row_info(&p, rect, title, reason, s);
    }
}

/// Capacity is account/app metadata, not a verification of this installed
/// copy. Only a current paired quota RPC may label bytes as available; neither
/// PICS nor the legacy integer in a copy report can authorize that label.
#[cfg(test)] // Original W43 coverage of the independent copy-report compatibility API.
fn properties_cloud_quota(state: &client::State, app: AppId) -> Option<(u64, u64)> {
    if app == 0 || state.cloud_pending.contains(&app) {
        return None;
    }
    let owner = identity::viewer(state)?;
    let stamp = state.cloud_readout_stamp(app)?;
    if stamp.owner != owner
        || stamp.epoch == 0
        || stamp.app_id != app
        || !stamp.quota_finished
        || stamp.quota_read == 0
    {
        return None;
    }
    let limit = stamp.quota_limit?;
    let capacity = state.cloud_capacity(app);
    let used = capacity.used?;
    (capacity.limit_source == client::cloud::CloudCapacitySource::Measured
        && capacity.limit == Some(limit))
    .then_some((used, limit.saturating_sub(used)))
}

fn properties_quota_caption_job(status: client::cloud::PropertiesQuotaReadStatus, s: f32) -> egui::text::LayoutJob {
    use client::cloud::{PropertiesQuotaOutcome::*, PropertiesQuotaReadStatus::*};
    let mut job = egui::text::LayoutJob::default();
    let font = w::font(13.0 * s);
    let muted = SpPalette::GREYNEUTRAL_11;
    let (bytes, available, note) = match status {
        Pending => (None, None, Some(t!("Loading…"))),
        Finished(Complete(r)) => (Some(r.bytes), r.bytes.available(), None),
        Finished(Partial(r)) => (Some(r.bytes), r.bytes.available(), Some(t!("Not confirmed"))),
        // A quota disagreement is not a cloud save conflict. Do not advertise
        // available capacity even if the inconsistency is in its file counts.
        Finished(Conflict(r)) => (Some(r.bytes), None, Some(t!("Not verified"))),
        Finished(Empty) => (None, None, Some(t!("Unknown"))),
        Finished(TimedOut) => (None, None, Some(t!("request timed out"))),
        Finished(ServerUnavailable) => (None, None, Some(t!("Steam is temporarily unavailable"))),
        Finished(TransportUnavailable | ScopeUnavailable) => (None, None, Some(t!("Unavailable"))),
        Finished(PermissionDenied) => (None, None, Some(t!("Permission denied"))),
        Finished(IdentityLost) => (None, None, Some(t!("Steam could not confirm the selected account. Sign in again."))),
        Finished(InvalidReply) => (None, None, Some(t!("Readback unavailable"))),
        Finished(RequestFailed) => (None, None, Some(t!("Failed"))),
    };
    if let Some(quota) = bytes {
        let display = |v: Option<u64>| v.map(ui::bytes).unwrap_or_else(|| "—".to_owned());
        let used = t!("Used: {size}", size = display(quota.used));
        let free = t!("Available: {size}", size = display(available));
        job.append(&used, 0.0, egui::TextFormat::simple(font.clone(), muted));
        job.append(" / ", 0.0, egui::TextFormat::simple(font.clone(), muted));
        let ink = if available.is_some() { SpPalette::BLUE_8 } else { muted };
        job.append(&free, 0.0, egui::TextFormat::simple(font.clone(), ink));
        if note.is_some() {
            job.append(" · ", 0.0, egui::TextFormat::simple(font.clone(), muted));
        }
    }
    if let Some(note) = note {
        job.append(note, 0.0, egui::TextFormat::simple(font, muted));
    }
    job
}

fn properties_quota_caption_galley(p: &egui::Painter, mut job: egui::text::LayoutJob,
    width: f32, wrap: bool) -> std::sync::Arc<egui::Galley> {
    job.wrap.max_width = width.max(1.0);
    job.wrap.max_rows = if wrap { usize::MAX } else { 1 };
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

fn paint_properties_cloud_quota(ui: &Ui, rect: Rect, clip: Rect,
    job: egui::text::LayoutJob, wrap: bool) {
    let clip = clip.intersect(rect);
    if !clip.is_positive() { return; }
    let label = job.text.clone();
    let painter = ui.painter().with_clip_rect(clip);
    let galley = properties_quota_caption_galley(&painter, job, rect.width(), wrap);
    paint::line_galley(&painter, rect.right_center(), Align2::RIGHT_CENTER, &label, galley, SpPalette::GREYNEUTRAL_11);
}

fn properties_quota_layout_key(key: Id, status: Option<client::cloud::PropertiesQuotaReadStatus>) -> Id {
    // Confirmation, released touch and downstream reflow all track the exact
    // typed observation, even between different failures with the same shape.
    key.with(("quota-observation", status))
}

fn paint_properties_card_info(ui: &Ui, rect: Rect, clip: Rect, label: &str, value: &str, s: f32) {
    let visible = rect.intersect(clip);
    if !visible.is_positive() {
        return;
    }
    let p = ui.painter().with_clip_rect(visible);
    p.rect_filled(rect, primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6);
    let pad = (12.0 * s).min(rect.width() * 0.08);
    let inner_w = (rect.width() - 2.0 * pad).max(1.0);
    let val_font = w::font(SpTypography::ACTIVITY_META * s);
    let val_w = paint::text_width(&p, value, val_font.clone()).min(inner_w * 0.55);
    let lbl_w = (inner_w - val_w - 12.0 * s).max(1.0);
    paint::line(
        &p, pos2(rect.left() + pad, rect.center().y), Align2::LEFT_CENTER,
        label, w::font(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL, lbl_w,
    );
    paint::line(
        &p, pos2(rect.right() - pad, rect.center().y), Align2::RIGHT_CENTER,
        value, val_font, SpPalette::HIGH_EMPHASIS, val_w.max(1.0),
    );
}

/// Advance the lower fold as a unit; no invisible row is reserved for an unsupported title.
fn properties_language_band(form: general_fold::Fold, access: PropertyLanguageAccess)
    -> (Option<Rect>, general_fold::Fold)
{
    if access == PropertyLanguageAccess::Hidden { return (None, form); }
    let overlay = form.rect(general_fold::Band::Overlay);
    let gap = 6.0 * form.s;
    let rect = Rect::from_min_size(overlay.left_bottom() + vec2(0.0, gap),
        vec2(overlay.width(), 64.0 * form.s));
    (Some(rect), general_fold::Fold { top: form.top + rect.height() + gap, ..form })
}

#[cfg(any(test, target_os = "linux"))]
#[allow(clippy::too_many_arguments)]
fn paint_internal_display_toggle(ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    enabled: bool, s: f32, compact: bool, odin: bool) -> bool
{
    let label = t!("Apply to internal display");
    let activated = if compact {
        general_fold::toggle(ui, focus, id, rect, clip, label, enabled, s)
    } else if odin {
        paint_properties_card_toggle(ui, focus, id, rect, clip, label, None, enabled, s)
    } else {
        primitives::sp_row_toggle(ui, focus, id, rect, clip, label, None, enabled, s).activated
    };
    record_qa_focus_label(id, rect, clip, focus.current == Some(id), label);
    activated
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PropertyLanguageHit {
    activated: bool,
    primary_clicked: bool,
}

/// One real focus/click target for the existing Game Language selector.
/// The inner selection well is decorative; the caller alone owns opening and applying language.
fn paint_property_language(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, value: &str, detail: Option<&str>, s: f32,
) -> PropertyLanguageHit {
    let hit = focus.item(ui, id, rect, clip, Place::Page);
    record_qa_focus_label(id, rect, clip, hit.focused, t!("Language"));
    let primary_clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    if let Some(response) = hit.response {
        let description = detail.unwrap_or(value);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(),
            format!("{}: {description}", t!("Language"))));
        response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(description);
    }
    let clip = rect.intersect(clip);
    let p = ui.painter().with_clip_rect(clip);
    property_field_background(ui, rect, clip, s, if hit.focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 });
    let pad = (12.0 * s).min(rect.width() * 0.08);
    let value_max = (rect.width() - 2.0 * pad).max(1.0);
    // Prefer the calibrated 250 CSS-px well. A narrow form always keeps
    // at least half of the padded row available to the label.
    let value_w = (250.0 * s).min(value_max * 0.5);
    // In the narrow half-row case value_w is exactly half of the inner row:
    // the well meets the row centre. The two f32 subtractions below can round
    // a few ULPs left of centre, so clamp the centre to the right half.
    let center_x = (rect.right() - pad - value_w * 0.5).max(rect.center().x + value_w * 0.5);
    let center = pos2(center_x, rect.center().y);
    let well = Rect::from_center_size(center, vec2(value_w, (40.0 * s).min(rect.height() - 2.0 * s)));
    let well_fill = if hit.focused { SpPalette::FOCUS_BG } else { Color32::from_rgb(0x44, 0x46, 0x4d) };
    let well_ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL };
    p.rect_filled(well, primitives::corner_radius(2.0 * s), well_fill);
    if hit.focused {
        focus.hide_ring();
    }
    let font = w::font(SpTypography::FIELD_LABEL * s);
    paint::line(
        &p, pos2(rect.left() + pad, rect.center().y), Align2::LEFT_CENTER,
        t!("Language"), font.clone(),
        if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL },
        (well.left() - rect.left() - 2.0 * pad).max(1.0),
    );
    let inner = (16.0 * s).min(value_w * 0.13);
    let glyph = (6.0 * s).min(value_w * 0.08);
    let at = pos2(well.right() - inner - glyph, well.center().y);
    p.add(egui::Shape::convex_polygon(vec![
        at + vec2(-glyph, -glyph * 0.45), at + vec2(glyph, -glyph * 0.45),
        at + vec2(0.0, glyph * 0.55),
    ], well_ink, Stroke::NONE));
    paint::line(
        &p, pos2(well.left() + inner, well.center().y), Align2::LEFT_CENTER,
        value, font, well_ink, (value_w - 2.0 * inner - 3.0 * glyph).max(1.0),
    );
    PropertyLanguageHit { activated: hit.activated, primary_clicked }
}

#[allow(clippy::too_many_arguments)]
fn paint_property_language_entry(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, value: &str, detail: Option<&str>, s: f32,
    access: PropertyLanguageAccess,
    activation_ready: bool,
) -> bool {
    match access {
        PropertyLanguageAccess::Select => {
            let already_focused = focus.current == Some(id);
            let hit = paint_property_language(ui, focus, id, rect, clip, value, detail, s);
            // Focus.item can change focus during registration (entering the
            // body, pointer move, or revealing a scrolling row). Inspect the
            // actual post-registration movement, not just the old flag.
            activation_ready && !focus.moved && hit.activated && (already_focused || hit.primary_clicked)
        }
        PropertyLanguageAccess::ReadOnly => {
            paint_properties_card_info(ui, rect, clip, t!("Language"), value, s);
            false
        }
        PropertyLanguageAccess::Deferred(hold) => {
            // A busy language row has no hit or focus registration. Keep the
            // saved/read-back state separate from the reason editing must wait.
            let visible = rect.intersect(clip);
            if visible.is_positive() {
                let p = ui.painter().with_clip_rect(visible);
                p.rect_filled(rect, primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6);
                let pad = (12.0 * s).min(rect.width() * 0.08);
                let inner = (rect.width() - 2.0 * pad).max(1.0);
                let font = w::font(SpTypography::ACTIVITY_META * s);
                let value_w = paint::text_width(&p, value, font.clone()).min(inner * 0.68);
                let label_y = rect.top() + 0.32 * rect.height();
                paint::line(
                    &p, pos2(rect.left() + pad, label_y), Align2::LEFT_CENTER, t!("Language"),
                    w::font(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL,
                    (inner - value_w - pad).max(1.0),
                );
                paint::line(
                    &p, pos2(rect.right() - pad, label_y), Align2::RIGHT_CENTER, value,
                    font.clone(), SpPalette::HIGH_EMPHASIS, value_w.max(1.0),
                );
                paint::line(
                    &p, pos2(rect.left() + pad, rect.top() + 0.72 * rect.height()),
                    Align2::LEFT_CENTER, hold.notice(), font, SpPalette::FIELD_LABEL, inner,
                );
            }
            false
        }
        PropertyLanguageAccess::Hidden => false,
    }
}

// A stable visual interaction ID does not authorize carrying input across
// account, app or option changes. Stamp only a genuinely painted,
// selectable entrance. Repeated layout passes in its first frame cannot arm it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PropertiesInputShown {
    scope: Id,
    frame: u64,
    ready: bool,
    wait_pointer_up: bool,
}

impl PropertiesInputShown {
    fn observe(previous: Option<Self>, scope: Id, frame: u64, pointer_active: bool) -> Self {
        let old = previous.filter(|old| {
            old.scope == scope && frame.checked_sub(old.frame).is_some_and(|gap| gap <= 1)
        });
        let ready = old.is_some_and(|old| match frame.checked_sub(old.frame) {
            Some(0) => old.ready,
            Some(1) => true,
            _ => false,
        });
        // A reused visual widget ID does not carry a press to a new scope.
        // In repeated layout passes even a consumed release event cannot
        // clear the old latch; require a later neutral frame.
        let wait_pointer_up = match old {
            Some(old) if old.frame == frame => old.wait_pointer_up || (!old.ready && pointer_active),
            Some(old) => old.wait_pointer_up && pointer_active,
            None => pointer_active,
        };
        Self { scope, frame, ready, wait_pointer_up }
    }
}

/// A destructive/consent row is armed only by a prior complete paint of
/// the exact scope and geometry. Layout passes in the same frame cannot arm
/// it, a partially visible row may focus/reveal but never execute, and a
/// pointer press belongs to the row that received it (not a future row).
#[derive(Clone,Copy,Debug,Default)]
struct CompleteRowInput {
    shown:Option<PropertiesInputShown>,
    pointer_press:bool,
    consumed:Option<u64>,
}
fn complete_row_clip(rect:Rect,clip:Rect)->bool {
    primitives::rect_is_finite(rect)&&rect.is_positive()&&clip.contains_rect(rect)
}
impl CompleteRowInput {
    fn observe(&mut self,signature:Option<Id>,frame:u64,down:bool,pressed_inside:bool,released:bool,scrolling:bool)->bool {
        let Some(signature)=signature.filter(|_|!scrolling) else {
            self.shown=None;self.pointer_press=false;return false;
        };
        let continuity=self.shown.is_some_and(|v|v.scope==signature&&performance_contiguous(v.frame,frame));
        let next=PropertiesInputShown::observe(self.shown,signature,frame,down||released);
        let ready=continuity&&next.ready&&!next.wait_pointer_up&&self.consumed!=Some(frame);
        if !ready {self.pointer_press=false;}
        else if pressed_inside&&down {self.pointer_press=true;}
        else if !down&&!released {self.pointer_press=false;}
        self.shown=Some(next);
        ready
    }
    fn consume(&mut self,frame:u64){self.consumed=Some(frame);self.pointer_press=false;}
}
pub(in crate::bigpicture) struct CompletePropertyGesture {
    key: Id,
    frame: u64,
    gate: CompleteRowInput,
    controller: bool,
    pointer: bool,
    released: bool,
}

pub(in crate::bigpicture) fn begin_complete_property_row(
    ui: &Ui, focus: &mut Focus, row_id: Id, rect: Rect, clip: Rect, scope: Option<Id>,
) -> CompletePropertyGesture {
    let frame=ui.ctx().cumulative_frame_nr();
    let key=row_id.with("complete-row-input");
    let mut gate=ui.ctx().data(|d|d.get_temp::<CompleteRowInput>(key)).unwrap_or_default();
    let (down,pressed,released,inside,scrolling)=ui.input(|i|{
        (i.pointer.primary_down(),i.pointer.primary_pressed(),i.pointer.primary_released(),
            i.pointer.interact_pos().is_some_and(|p|rect.contains(p)),
            i.smooth_scroll_delta!=Vec2::ZERO || i.raw.events.iter().any(
                |event| matches!(event, egui::Event::MouseWheel { delta, .. } if *delta != Vec2::ZERO)))
    });
    let signature=scope.filter(|_|complete_row_clip(rect,clip)&&complete_row_clip(rect,ui.clip_rect())&&ui.is_enabled())
        .map(|scope|scope.with((rect.min.x.to_bits(),rect.min.y.to_bits(),rect.max.x.to_bits(),rect.max.y.to_bits())));
    let ready=gate.observe(signature,frame,down,pressed&&inside,released,scrolling);
    let controller=ready&&!down&&!released&&focus.last_dir.is_none()&&!focus.moved&&focus.controller_press_on(row_id);
    if !controller&&focus.controller_press_on(row_id){focus.take_press();}
    let pointer=ready&&released&&inside&&gate.pointer_press&&!scrolling;
    CompletePropertyGesture { key, frame, gate, controller, pointer, released }
}

impl CompletePropertyGesture {
    pub(in crate::bigpicture) fn accept(mut self, ui: &Ui, row_id: Id, activated: bool) -> bool {
        let pointer = self.pointer && ui.ctx().read_response(row_id)
            .is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let accepted = activated && (self.controller || pointer);
        if self.released || activated { self.gate.consume(self.frame); }
        ui.ctx().data_mut(|d| d.insert_temp(self.key, self.gate));
        if activated && !accepted { ui.ctx().request_repaint(); }
        accepted
    }
}

fn guarded_complete_property_row(ui:&mut Ui,focus:&mut Focus,row_id:Id,rect:Rect,clip:Rect,scope:Option<Id>,
    draw:impl FnOnce(&mut Ui,&mut Focus)->bool)->bool {
    let gesture = begin_complete_property_row(ui, focus, row_id, rect, clip, scope);
    let activated = draw(ui, focus);
    gesture.accept(ui, row_id, activated)
}
// Keep the actual retry rectangle for focus, drawing and both gesture edges.
// A clipped fragment may be revealed, but cannot paint a button or activate it.
fn paint_properties_quota_retry(ui: &mut Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    scope: Id, label: &str, s: f32) -> bool {
    guarded_complete_property_row(ui, focus, id, rect, clip, Some(scope), |ui, focus| {
        if !complete_row_clip(rect, clip.intersect(ui.clip_rect())) {
            let hit = focus.item(ui, id, rect, Rect::NOTHING, Place::Page);
            if hit.focused { focus.hide_ring(); }
            false
        } else {
            primitives::sp_button(ui, focus, id, rect, clip, None, label, SpButtonKind::Neutral, None, s).activated
        }
    })
}

#[derive(Clone, Copy)]
enum GeneralCloudSwitchLayout { Compact, Odin, Classic }

fn general_cloud_switch_lock(syncing: bool, activity: manage::PropertiesCloudActivity) -> Option<&'static str> {
    if syncing || activity == manage::PropertiesCloudActivity::AppSyncing {
        Some(t!("Syncing…"))
    } else if activity.locks_actions() {
        activity.message()
    } else {
        None
    }
}

fn general_cloud_switch_ready(ui: &Ui, id: Id, rect: Rect, clip: Rect, scope: Option<Id>) -> bool {
    let key = id.with("w41-cloud-toggle-painted");
    let Some(scope) = scope.filter(|_| ui.is_enabled() && rect.is_finite()
        && rect.intersect(clip).intersect(ui.clip_rect()).is_positive())
    else {
        ui.ctx().data_mut(|data| data.remove::<PropertiesInputShown>(key));
        return false; // do not call Focus::item or consume a confirm while locked
    };
    let scope = scope.with((rect.min.x.to_bits(), rect.min.y.to_bits(), rect.max.x.to_bits(), rect.max.y.to_bits()));
    let frame = ui.ctx().cumulative_frame_nr();
    let pointer_active = ui.input(|input| input.pointer.any_down() || input.pointer.any_released()
        || input.events.iter().any(|event| matches!(event, egui::Event::Touch { .. })));
    let shown = ui.ctx().data_mut(|data| {
        let shown = PropertiesInputShown::observe(data.get_temp(key), scope, frame, pointer_active);
        data.insert_temp(key, shown);
        shown
    });
    // A sync receipt can arrive during a hold. Only an idle follow-up paint
    // can re-enable the switch, never the release of that old gesture.
    if !shown.ready || (shown.wait_pointer_up && !pointer_active) { ui.ctx().request_repaint(); }
    shown.ready && !shown.wait_pointer_up
}

#[allow(clippy::too_many_arguments)]
fn paint_general_cloud_switch(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, note: Option<&str>, on: bool, layout: GeneralCloudSwitchLayout, s: f32,
    scope: Option<Id>,
) -> bool {
    let enabled = general_cloud_switch_ready(ui, id, rect, clip, scope);
    match layout {
        GeneralCloudSwitchLayout::Compact => {
            if enabled { general_fold::toggle(ui, focus, id, rect, clip, label, on, s) }
            else { general_fold::cloud_toggle_readonly(ui, rect, clip, label, note, on, s); false }
        }
        GeneralCloudSwitchLayout::Odin => paint_properties_card_toggle_mode(
            ui, focus, id, rect, clip, label, note, Some(on), enabled, s,
        ),
        GeneralCloudSwitchLayout::Classic => {
            property_field_background(ui, rect, clip, s, SpPalette::GREYNEUTRAL_6);
            if enabled {
                primitives::sp_row_toggle(ui, focus, id, rect, clip, label, note, on, s).activated
            } else {
                let p = ui.painter().with_clip_rect(rect.intersect(clip));
                let inner = rect.shrink2(vec2(14.0 * s, 0.0));
                let track = primitives::toggle_track_rect(inner, s);
                let width = (track.left() - inner.left() - 12.0 * s).max(1.0);
                let mut switch = p.clone();
                switch.multiply_opacity(0.52);
                primitives::sp_toggle(&switch, track, on, false, if on { 1.0 } else { 0.0 }, s);
                let label_y = rect.center().y - if note.is_some() { 8.0 * s } else { 0.0 };
                paint::line(&p, pos2(inner.left(), label_y), Align2::LEFT_CENTER, label,
                    w::font(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL, width);
                if let Some(note) = note {
                    paint::line(&p, pos2(inner.left(), rect.center().y + 9.0 * s), Align2::LEFT_CENTER,
                        note, w::font(SpTypography::FIELD_DESC * s), SpPalette::GREYNEUTRAL_11, width);
                }
                false
            }
        }
    }
}

fn property_language_shown_key() -> Id {
    Id::unique("properties-language-entrance-shown")
}

fn retire_property_language(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<PropertiesInputShown>(property_language_shown_key()));
}

fn property_language_ready(ctx: &egui::Context, scope: Option<Id>) -> bool {
    let Some(scope) = scope else {
        retire_property_language(ctx);
        return false;
    };
    let frame = ctx.cumulative_frame_nr();
    let key = property_language_shown_key();
    let (pointer_down, pointer_released) = ctx.input(|i| {
        (i.pointer.primary_down(), i.pointer.button_released(egui::PointerButton::Primary))
    });
    let pointer_active = pointer_down || pointer_released;
    let (ready, wait_pointer_up) = ctx.data_mut(|d| {
        let old = d.get_temp::<PropertiesInputShown>(key);
        let shown = PropertiesInputShown::observe(old, scope, frame, pointer_active);
        d.insert_temp(key, shown);
        (shown.ready, shown.wait_pointer_up)
    });
    // Give the quarantined release a neutral follow-up frame without polling
    // continuously while the pointer remains held.
    if !ready || (wait_pointer_up && !pointer_down) { ctx.request_repaint(); }
    ready && !wait_pointer_up
}

fn property_language_row_ready(
    ctx: &egui::Context, scope: Option<Id>, rect: Rect, clip: Rect, painted: &mut bool,
) -> bool {
    let scope = scope.filter(|_| rect.intersect(clip).is_positive());
    *painted = scope.is_some();
    property_language_ready(ctx, scope)
}

fn property_view_clear(bp: &BigPicture, ui: &Ui, id: AppId, inline_confirm: bool) -> bool {
    bp.page() == Page::GameManage(id)
        && ui.is_enabled() && super::super::handoff::focused(ui.ctx())
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && !bp.launch_dialog && !bp.osk_open() && !inline_confirm && bp.manage.launch.is_none()
}

// Account privacy is a separate user-authorized route, never a local library flag.
use super::super::screens::account_privacy::{Scope as AccountPrivacyScope, Status as AccountPrivacyStatus};

fn account_privacy_scope(bp: &BigPicture, ui: &Ui, f: &Frame, id: AppId) -> Option<AccountPrivacyScope> {
    let foreign_confirm = bp.manage.confirm_uninstall || bp.manage.cleanup_plan.is_some()
        || bp.manage.beta_preview.is_some() || bp.manage.dlc_plan.is_some();
    if !bp.active || !bp.is_steam_skin() || bp.in_game() || f.app.demo || f.app.exiting
        || bp.manage.property_tab != GamePropertiesTab::Privacy || bp.pin_modal_open()
        || bp.is_lock_screen_active() || bp.cloud_conflict.is_open() || bp.activate_product.is_open()
        || !ui.is_visible() || ui.opacity() < 0.99 || ui.ctx().will_discard()
        || !property_view_clear(bp, ui, id, foreign_confirm) {
        return None;
    }
    let state = &f.app.state;
    let owner = identity::viewer(state)?;
    let scope = AccountPrivacyScope { owner, epoch: state.launch_epoch, app: id,
        visit: property_preference_key(bp, ui, id, Some(owner), state, foreign_confirm)? };
    scope.current(state).then_some(scope)
}

fn account_privacy_text(ui: &Ui, area: Rect, clip: Rect, text: &str, s: f32) -> f32 {
    let pad = (12.0 * s).min(area.width() * 0.08);
    let p = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
    let galley = p.layout(text.to_owned(), w::font(16.0 * s), SpPalette::FIELD_LABEL,
        (area.width() - 2.0 * pad).max(1.0));
    let h = (galley.size().y + 2.0 * pad).max(44.0 * s);
    let rect = Rect::from_min_size(area.min, vec2(area.width(), h));
    p.rect_filled(rect, primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6);
    p.galley(rect.min + vec2(pad, pad), galley, SpPalette::FIELD_LABEL);
    h + 6.0 * s
}

fn account_privacy_action(ui: &mut Ui, focus: &mut Focus, row: Id, area: Rect, clip: Rect,
    key: Option<Id>, label: &str, card: bool, s: f32) -> bool {
    // Same complete visible-row gesture as other Properties actions. Paint
    // the actual localized action, but keep its account-state-dependent text
    // out of generic QA focus exports.
    guarded_complete_property_row(ui, focus, row, area, clip, key, |ui, focus| {
        let hit = focus.item(ui, row, area, clip, Place::Page);
        record_qa_focus_label(row, area, clip, hit.focused, t!("Steam game privacy"));
        if hit.focused { focus.hide_ring(); }
        if let Some(response) = hit.response { response.on_hover_cursor(egui::CursorIcon::PointingHand); }
        paint_properties_action_face(ui, area, clip, label, None, label, false, hit.focused, true, card, s);
        hit.activated
    })
}

fn paint_account_game_privacy(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId,
    area: Rect, clip: Rect, s: f32, card: bool, scope: Option<AccountPrivacyScope>) -> f32 {
    let frame = ui.ctx().cumulative_frame_nr();
    let status = bp.manage.account_privacy.status(&f.app.state);
    let revision = bp.manage.account_privacy.revision();
    let key = scope.map(|scope| Id::new((scope, revision, status)));
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s).max(56.0 * s);
    let gap = if card { 6.0 * s } else { 2.0 * s };
    let row_at = |y| Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), row_h));
    let text_at = |y| Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), 1.0));
    let mut y = area.top();
    let title = t!("Steam game privacy");
    let heading = format!("{title}: {}", if scope.is_none() && !f.app.state.online() {
        t!("Offline")
    } else { status.label() });
    y += account_privacy_text(ui, text_at(y), clip, &heading, s);
    let action_id = Id::unique(("bp-steam-game-privacy", id));
    let refresh_id = Id::unique(("bp-steam-game-privacy-refresh", id));
    if let Some((desired, dlc, opener)) = bp.manage.account_privacy.review_details() {
        let desired_label = if desired { t!("Mark as private") } else { t!("Unmark as private") };
        let details = format!("{desired_label}\n{}\n{}: {dlc}",
            t!("This changes the game and its owned DLC on your Steam account. Local Aurora privacy is unchanged."),
            t!("Owned DLC"));
        y += account_privacy_text(ui, text_at(y), clip, &details, s);
        let cancel_id = Id::unique(("bp-steam-game-privacy-cancel", id));
        let confirm_id = Id::unique(("bp-steam-game-privacy-confirm", id));
        let cancel = account_privacy_action(ui, &mut bp.focus, cancel_id, row_at(y), clip,
            key.map(|k| k.with("cancel")), t!("Cancel"), card, s);
        y += row_h + gap;
        let confirm = account_privacy_action(ui, &mut bp.focus, confirm_id, row_at(y), clip,
            key.map(|k| k.with("confirm")), t!("Confirm"), card, s);
        y += row_h + gap;
        if cancel {
            bp.manage.account_privacy.cancel_review();
            bp.focus.take_press(); bp.focus.pause_frame();
            bp.focus.current = Some(opener); bp.focus.by_pointer = false; bp.focus.moved = true;
            bp.preferred = Some(opener);
            ui.ctx().request_repaint();
        } else if confirm {
            let live = account_privacy_scope(bp, ui, f, id);
            bp.manage.account_privacy.confirm(live, &f.app.state, &f.app.client, frame, revision);
            bp.focus.take_press(); bp.focus.pause_frame();
            bp.focus.current = Some(refresh_id); bp.focus.by_pointer = false; bp.focus.moved = true;
            bp.preferred = Some(refresh_id);
            ui.ctx().request_repaint();
        }
    } else if let (Some(scope), AccountPrivacyStatus::Ready { private, dlc, mixed }) = (scope, status) {
        let count = format!("{}: {dlc}{}", t!("Owned DLC"),
            if mixed { format!("\n{}", t!("Owned DLC privacy differs from the game.")) } else { String::new() });
        y += account_privacy_text(ui, text_at(y), clip, &count, s);
        let label = if private { t!("Unmark as private") } else { t!("Mark as private") };
        let change = account_privacy_action(ui, &mut bp.focus, action_id, row_at(y), clip,
            key.map(|k| k.with("review")), label, card, s);
        y += row_h + gap;
        let refresh = account_privacy_action(ui, &mut bp.focus, refresh_id, row_at(y), clip,
            key.map(|k| k.with("refresh")), t!("Refresh"), card, s);
        y += row_h + gap;
        if change && account_privacy_scope(bp, ui, f, id) == Some(scope)
            && bp.manage.account_privacy.begin_review(scope, &f.app.state, frame, action_id, !private) {
            let cancel = Id::unique(("bp-steam-game-privacy-cancel", id));
            bp.focus.take_press(); bp.focus.pause_frame();
            bp.focus.current = Some(cancel); bp.focus.by_pointer = false; bp.focus.moved = true;
            bp.preferred = Some(cancel);
            ui.ctx().request_repaint();
        } else if refresh && account_privacy_scope(bp, ui, f, id) == Some(scope) {
            bp.manage.account_privacy.read(scope, &f.app.client, &f.app.state);
        }
    } else if let Some(scope) = scope.filter(|_| !bp.manage.account_privacy.waiting()) {
        let refresh = account_privacy_action(ui, &mut bp.focus, refresh_id, row_at(y), clip,
            key.map(|k| k.with("refresh")), t!("Refresh"), card, s);
        y += row_h + gap;
        if refresh && account_privacy_scope(bp, ui, f, id) == Some(scope) {
            bp.manage.account_privacy.read(scope, &f.app.client, &f.app.state);
        }
    } else if scope.is_none() {
        y += account_privacy_text(ui, text_at(y), clip,
            t!("Steam game privacy requires current personal ownership and an online authorized session."), s);
    }
    if bp.manage.account_privacy.waiting() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
    y - area.top()
}

/// Strictly read-only Soundtrack Properties surface (ZERO Play/Install/Verify/Move/Compat/Controller/Uninstall).
#[allow(clippy::too_many_arguments)]
fn paint_soundtrack_readonly_properties(
    ui: &Ui,
    focus: &mut Focus,
    preferred: &mut Option<Id>,
    view: Rect,
    top: f32,
    id: AppId,
    name: &str,
    copy_info: Option<(u64, String)>,
    s: f32,
) -> (f32, SoundtrackPropAction) {
    ui.painter()
        .rect_filled(view, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);

    let pad_x = (view.width() * SpMetrics::PAGE_GUTTER_VW).clamp(20.0 * s, 48.0 * s);
    let left = view.left() + pad_x;
    let width = (view.width() - 2.0 * pad_x)
        .min(SpMetrics::CONTENT_MAX_WIDTH * s)
        .max(160.0 * s);
    let clip = ui.clip_rect();
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let mut y = top + 20.0 * s;
    let mut action = SoundtrackPropAction::None;

    paint::line(
        ui.painter(),
        pos2(left, y),
        Align2::LEFT_TOP,
        name,
        w::font_bold(SpTypography::PAGE_TITLE * s),
        SpPalette::HIGH_EMPHASIS,
        width,
    );
    y += 34.0 * s;

    let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 28.0 * s));
    primitives::sp_section_header(ui.painter(), hdr, t!("Soundtracks"), s);
    y = hdr.bottom() + 4.0 * s;

    if let Some((size_bytes, path_text)) = &copy_info {
        let size_rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        primitives::sp_row_info(ui.painter(), size_rect, t!("Size on disk"), &ui::bytes(*size_bytes), s);
        y += row_h;

        let path_rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        primitives::sp_row_info(ui.painter(), path_rect, t!("Location"), path_text, s);
        y += row_h + 8.0 * s;

        let browse_id = Id::unique(("bp-manage-browse", id));
        *preferred = Some(browse_id);
        let browse_rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        if primitives::sp_row_action(
            ui,
            focus,
            browse_id,
            browse_rect,
            clip,
            t!("Browse files"),
            None,
            None,
            false,
            s,
        )
        .activated
        {
            action = SoundtrackPropAction::BrowseFiles;
        }
        y += row_h;
    }

    let store_id = Id::unique(("bp-manage-soundtrack-store", id));
    if copy_info.is_none() {
        *preferred = Some(store_id);
    }
    let store_rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
    if primitives::sp_row_action(
        ui,
        focus,
        store_id,
        store_rect,
        clip,
        t!("Store Page"),
        None,
        None,
        false,
        s,
    )
    .activated
    {
        action = SoundtrackPropAction::OpenStorePage;
    }
    y += row_h + 14.0 * s;

    y = paint::wrapped(
        ui.painter(),
        pos2(left, y),
        t!("Soundtracks are downloaded in Steam. Aurora only browses their files."),
        w::font(SpTypography::ACTIVITY_META * s),
        SpPalette::GREYNEUTRAL_12,
        width,
        usize::MAX,
    )
    .bottom()
        + 24.0 * s;

    (y - top, action)
}

/// Resolve a saved compatibility tool identifier (directory slug or sentinel) to its
/// human-readable display name. Missing or unusable metadata must never expose
/// the internal key; the saved preference is left untouched.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn steam_compat_tool_display_summary(
    saved: Option<&str>,
    default_tool_display: Option<&str>,
    tools: &[client::runtime_config::DiscoveredTool],
) -> String {
    match saved.map(str::trim).filter(|s| !s.is_empty()) {
        None => t!("Automatic").to_owned(),
        Some(raw) if raw.eq_ignore_ascii_case(client::NATIVE) => t!("Native (Linux)").to_owned(),
        Some(raw) if raw.eq_ignore_ascii_case(client::DEFAULT_PROTON) => {
            match default_tool_display.and_then(steam_compat_clean_label) {
                Some(tool) => i18n::steam_loc_args(
                    "#Settings_SteamPlay_DefaultToolEntry",
                    &t!("Default Proton ({tool})", tool = tool),
                    &[&tool],
                ),
                None => i18n::steam_loc_or(
                    "#Settings_SteamPlay_DefaultToolEntry_Fallback",
                    t!("Default Proton"),
                ),
            }
        }
        Some(raw) => {
            // Match the exact registration before a documented legacy alias.
            tools
                .iter()
                .find(|tool| raw.eq_ignore_ascii_case(tool.name.trim()))
                .or_else(|| tools.iter().find(|tool| {
                    client::runtime_config::tool_name_matches(raw, &tool.name)
                }))
                .map(|tool| steam_compat_discovered_label(&tool.display))
                .unwrap_or_else(|| t!("Unavailable").to_owned())
        }
    }
}

/// Used by the collapsed summary and the picker; a registered display name
/// may equal its key, but an empty label never falls back to it.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn steam_compat_discovered_label(display: &str) -> String {
    steam_compat_clean_label(display).unwrap_or_else(|| t!("Unavailable").to_owned())
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn steam_compat_clean_label(display: &str) -> Option<String> {
    let display: String = display.chars().filter(|c| !c.is_control() && !matches!(*c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(96).collect();
    (!display.trim().is_empty()).then_some(display)
}

#[cfg(any(target_os = "linux", test))]
fn steam_compat_metadata_summary(saved: Option<&str>, options: &[(Option<String>, String)]) -> String {
    let Some(saved) = saved else { return t!("Automatic").to_owned() };
    let found = options.iter().find(|(key, _)| {
        key.as_deref().is_some_and(|key| saved.trim().eq_ignore_ascii_case(key.trim()))
    }).or_else(|| options.iter().find(|(key, _)| {
        key.as_deref().is_some_and(|key| client::runtime_config::tool_name_matches(saved, key))
    }));
    found.map(|(_, label)| label.clone()).unwrap_or_else(|| t!("Unavailable").to_owned())
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct SteamCompatDisplayCache {
    probed_at: std::time::Instant,
    saved: Option<String>,
    language: i18n::Lang,
    summary: String,
}

#[cfg(target_os = "linux")]
fn steam_compat_display_key(owner: model::SteamId, id: AppId) -> Id {
    Id::unique(("sp-compat-tool-display-cache", owner, id))
}

#[cfg(target_os = "linux")]
fn refresh_steam_compat_display(ui: &Ui, bp: &mut BigPicture, owner: model::SteamId, id: AppId) {
    bp.manage.invalidate_steam_compat_snapshot();
    ui.ctx().data_mut(|d| d.remove::<SteamCompatDisplayCache>(steam_compat_display_key(owner, id)));
}

#[cfg(target_os = "linux")]
fn cached_steam_compat_selection(
    ui: &Ui, bp: &mut BigPicture, scope: &SteamCompatScope,
    installed: Option<&model::InstalledGame>, app: &model::OwnedApp,
) -> (String, Option<&'static str>) {
    let (owner, id) = (scope.owner, scope.app);
    // Invalidate the probe when returning to this tab, not on every frame.
    let visit = Id::unique(("sp-compat-tool-display-visit", owner, id));
    let frame = ui.ctx().cumulative_frame_nr();
    let new_visit = ui.ctx().data_mut(|d| {
        let previous = d.get_temp::<u64>(visit);
        d.insert_temp(visit, frame);
        previous.is_none_or(|last| frame.saturating_sub(last) > 1)
    });
    if new_visit {
        refresh_steam_compat_display(ui, bp, owner, id);
    }
    if let Some(game) = installed {
        // Share the exact cached inspection and validity used by the picker.
        return bp.manage.steam_compat_selection(id, game, app, scope.global_proton.as_deref());
    }

    // A metadata-only game uses the same choices as its picker, never a
    // fabricated installation path; cache only the localized presentation.
    let saved = client::runtime_config::get(id).compat_tool;
    let key = steam_compat_display_key(owner, id);
    let language = i18n::language();
    let cached = ui.ctx().data(|d| d.get_temp::<SteamCompatDisplayCache>(key));
    if let Some(entry) = cached.filter(|entry| {
        entry.probed_at.elapsed() < std::time::Duration::from_secs(10)
            && entry.saved == saved && entry.language == language
    }) {
        return (entry.summary, None);
    }
    let sheet = manage::gap5_tool_choices(bp, owner, id, None, app, true);
    let summary = steam_compat_metadata_summary(sheet.current.as_deref(), &sheet.options);
    ui.ctx().data_mut(|d| d.insert_temp(key, SteamCompatDisplayCache {
        probed_at: std::time::Instant::now(), saved: sheet.current, language, summary: summary.clone(),
    }));
    // Metadata alone cannot confirm a blocked Proton launch for an installed copy.
    (summary, None)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SteamPlayCompatOutcome {
    open_tool_picker: bool,
    toggled_show_all: bool,
}

/// Official `SteamGameMode` `GameManage -> Compatibility` (`tb1d2.properties.compatibility.png`):
/// renders strictly the 2 official `Steam Play` rows (`#AppProperties_Compat_SelectTool`
/// dropdown displaying human-readable `display_name` + `#Settings_SteamPlay_ShowAll` toggle),
/// with zero Aurora debug/preview/guest-layer cards.
#[allow(clippy::too_many_arguments)]
fn paint_steam_play_compatibility_rows(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    left: f32,
    mut y: f32,
    width: f32,
    opener: Id,
    all_key: Id,
    tool_summary: Option<&str>,
    tool_note: Option<&str>,
    blocked: Option<&str>,
    read_only_navigation: bool,
    show_all: Option<bool>,
    odin_body: bool,
    row_h: f32,
    card_metrics: (f32, f32, f32, f32),
    s: f32,
) -> (f32, SteamPlayCompatOutcome) {
    let (card_single_h, card_detail_h, card_sub_h, card_gap) = card_metrics;
    let heading_label = i18n::steam_loc_or("#Settings_SteamPlay_SteamPlay", "Steam Play");
    let select_label = i18n::steam_loc_or("#AppProperties_Compat_SelectTool", "Select compatibility tool");
    let show_all_label = i18n::steam_loc_or("#Settings_SteamPlay_ShowAll", t!("Show all compatibility tools"));
    let mut out = SteamPlayCompatOutcome::default();

    // Keep the dropdown well and switch in both layouts. Nothing in this
    // paint-only branch can open a sheet or toggle a setting.
    let tool_summary = tool_summary.unwrap_or(t!("Not confirmed"));
    if let Some(reason) = blocked {
        let (tool_h, toggle_h, gap, tail) = if odin_body {
            y = paint_properties_subheading(ui, clip, left, y, width, &heading_label, card_sub_h, s);
            (card_detail_h, card_single_h, card_gap, 14.0 * s)
        } else {
            let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
            primitives::sp_section_header(&ui.painter().with_clip_rect(clip), hdr, &heading_label, s);
            y = hdr.bottom() + 4.0 * s;
            (row_h, row_h, 0.0, 12.0 * s)
        };
        let tool_rect = Rect::from_min_size(pos2(left, y), vec2(width, tool_h));
        y += tool_h + gap;
        let all_rect = Rect::from_min_size(pos2(left, y), vec2(width, toggle_h));
        paint_properties_card_dropdown_mode(
            ui, focus, opener, tool_rect, clip, &select_label, Some(reason), tool_summary, false, s,
        );
        let toggle_label = if show_all.is_none() {
            format!("{} · {}", show_all_label, t!("Not confirmed"))
        } else {
            show_all_label.to_string()
        };
        paint_properties_card_toggle_mode(
            ui, focus, all_key, all_rect, clip, &toggle_label, None, show_all, false, s,
        );
        if read_only_navigation {
            for (id, rect, label) in [(opener, tool_rect, select_label.as_ref()), (all_key, all_rect, toggle_label.as_str())] {
                let hit = focus.item(ui, id, rect, Rect::NOTHING, Place::Page);
                record_qa_focus_label(id, rect, clip, hit.focused, label);
            }
        }
        return (y + toggle_h + tail, out);
    }
    let show_all_label = if show_all.is_none() {
        format!("{} · {}", show_all_label, t!("Not confirmed"))
    } else {
        show_all_label.to_string()
    };

    if odin_body {
        y = paint_properties_subheading(ui, clip, left, y, width, &heading_label, card_sub_h, s);
        let tool_rect = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
        if paint_properties_card_dropdown(
            ui, focus, opener, tool_rect, clip,
            &select_label, tool_note, tool_summary, s,
        ) {
            out.open_tool_picker = true;
        }
        y += card_detail_h + card_gap;
        let toggle_rect = Rect::from_min_size(pos2(left, y), vec2(width, card_single_h));
        if paint_properties_card_toggle_mode(
            ui, focus, all_key, toggle_rect, clip,
            &show_all_label, None, show_all, show_all.is_some(), s,
        ) {
            out.toggled_show_all = true;
        }
        y += card_single_h + 14.0 * s;
    } else {
        let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
        primitives::sp_section_header(ui.painter(), hdr, &heading_label, s);
        y = hdr.bottom() + 4.0 * s;
        let compat_rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        let compat_hit = primitives::sp_row_action(
            ui, focus, opener, compat_rect, clip,
            &select_label, tool_note, Some(tool_summary), false, s,
        );
        record_qa_focus_label(opener, compat_rect, clip, compat_hit.focused, &select_label);
        if compat_hit.activated {
            out.open_tool_picker = true;
        }
        y += row_h;
        let all_rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        if let Some(show_all) = show_all {
            let all_hit = primitives::sp_row_toggle(
                ui, focus, all_key, all_rect, clip,
                &show_all_label, None, show_all, s,
            );
            record_qa_focus_label(all_key, all_rect, clip, all_hit.focused, &show_all_label);
            if all_hit.activated {
                out.toggled_show_all = true;
            }
        } else {
            paint_properties_card_toggle_mode(ui, focus, all_key, all_rect, clip,
                &show_all_label, None, None, false, s);
        }
        y += row_h + 12.0 * s;
    }

    (y, out)
}

/// Render the Launch Preview, optional Reset Compatibility Preference callout, and
/// Refresh Launch Preview action inside `Properties -> Compatibility` (relocated off Game Detail).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_launch_preview_section(
    ui: &Ui,
    focus: &mut Focus,
    left: f32,
    width: f32,
    y: f32,
    id: AppId,
    preview_text: &str,
    missing_tool: Option<&str>,
    show_refresh: bool,
    s: f32,
) -> (f32, LaunchPreviewAction) {
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    paint_launch_preview_section_inner(
        ui, focus, left, width, y, id, preview_text, missing_tool, show_refresh,
        false, (row_h, row_h, 36.0 * s, 6.0 * s), s,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_launch_preview_section_inner(
    ui: &Ui,
    focus: &mut Focus,
    left: f32,
    width: f32,
    mut y: f32,
    id: AppId,
    preview_text: &str,
    missing_tool: Option<&str>,
    show_refresh: bool,
    odin_body: bool,
    card_metrics: (f32, f32, f32, f32),
    s: f32,
) -> (f32, LaunchPreviewAction) {
    let clip = ui.clip_rect();
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let (card_single_h, card_detail_h, card_sub_h, card_gap) = card_metrics;
    let mut action = LaunchPreviewAction::None;

    if odin_body {
        y = paint_properties_subheading(ui, clip, left, y, width, t!("Launch preview"), card_sub_h, s);
        let info_rect = Rect::from_min_size(pos2(left, y), vec2(width, card_single_h));
        paint_properties_card_info(ui, info_rect, clip, t!("Launch preview"), preview_text, s);
        y += card_single_h + card_gap;
    } else {
        let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 28.0 * s));
        primitives::sp_section_header(ui.painter(), hdr, t!("Launch preview"), s);
        y = hdr.bottom() + 4.0 * s;

        let info_rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        primitives::sp_row_info(ui.painter(), info_rect, t!("Launch preview"), preview_text, s);
        y += row_h + 6.0 * s;
    }

    if let Some(tool) = missing_tool {
        let warn_h = 56.0 * s;
        let warn_rect = Rect::from_min_size(pos2(left, y), vec2(width, warn_h));
        primitives::sp_warning_callout(
            ui.painter(),
            warn_rect,
            &format!("{} · {tool}", t!("Reset compatibility preference")),
            false,
            s,
        );
        y = warn_rect.bottom() + 8.0 * s;

        let reset_act = if odin_body {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
            y += card_detail_h + card_gap;
            paint_properties_card_action(
                ui, focus, Id::unique(("bp-manage-reset-compat", id)), r, clip,
                t!("Reset compatibility preference"), Some(tool), Some(t!("Reset")), false, s,
            )
        } else {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            y += row_h + 6.0 * s;
            let reset_id = Id::unique(("bp-manage-reset-compat", id));
            let hit = primitives::sp_row_action(
                ui, focus, reset_id, r, clip,
                t!("Reset compatibility preference"), None, Some(tool), false, s,
            );
            record_qa_focus_label(reset_id, r, clip, hit.focused, t!("Reset compatibility preference"));
            hit.activated
        };
        if reset_act {
            action = LaunchPreviewAction::ResetCompat;
        }
    }

    if show_refresh {
        let refresh_id = Id::unique(("bp-props-refresh-preview", id));
        let (activated, focused) = if odin_body {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
            y += card_detail_h + card_gap;
            let act = paint_properties_card_action(
                ui, focus, refresh_id, r, clip,
                t!("Refresh launch preview without starting"), None, Some(t!("Refresh")), false, s,
            );
            (act, focus.current == Some(refresh_id))
        } else {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            let hit = primitives::sp_row_action(
                ui, focus, refresh_id, r, clip,
                t!("Refresh launch preview without starting"), None, None, false, s,
            );
            record_qa_focus_label(refresh_id, r, clip, hit.focused, t!("Refresh launch preview without starting"));
            y += row_h + 6.0 * s;
            (hit.activated, hit.focused)
        };
        if activated {
            action = LaunchPreviewAction::RefreshPreview;
        }
        if focused {
            let advice = t!(
                "If the launcher closed early, check the library drive and Compatibility. For x86 Linux games, also check FEX and guest libraries. Press Play to retry."
            );
            y = paint::wrapped(
                ui.painter(),
                pos2(left, y),
                advice,
                w::font(SpTypography::FIELD_DESC * s),
                SpPalette::GREYNEUTRAL_11,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
        }
    }

    (y, action)
}

#[derive(Clone)]
struct UninstallReview {
    scope: Id,
    shown: u64,
}

fn uninstall_copy_scope(
    owner: model::SteamId, login_epoch: u64,
    visit: (u64, u64), game: &model::InstalledGame,
) -> Id {
    Id::new(("steam-uninstall-copy", owner, login_epoch, visit, game.app_id,
        &game.library, &game.install_dir))
}

fn uninstall_review_key(id: AppId) -> Id {
    Id::unique(("bp-steam-uninstall-review", id))
}

fn uninstall_scroll_key(id: AppId) -> Id {
    Id::unique(("bp-steam-uninstall-scroll", id))
}

fn uninstall_pending_focus_key(id: AppId) -> Id {
    Id::unique(("sp-props-pending-focus", id))
}

fn arm_gear_uninstall_for_properties(
    ctx: &egui::Context, state: &mut manage::ManageState, owner: model::SteamId,
    id: AppId, primary_copy: Option<&model::InstalledGame>,
) -> bool {
    if !state.arm_gear_uninstall_review(owner, id, primary_copy) {
        return false;
    }
    state.gear_origin = GearReturn::take(ctx, owner, id);
    // A previous visit may have left renderer memory for this AppID. Each
    // Gear request starts a new review, with Cancel and a fresh paint frame.
    ctx.data_mut(|data| {
        data.remove::<UninstallReview>(uninstall_review_key(id));
        data.remove::<Scroller>(uninstall_scroll_key(id));
        data.remove::<Id>(uninstall_pending_focus_key(id));
    });
    true
}

/// None means the active review's account or copy has changed.
/// A new review is painted inactive, even if Accept opened it.
fn prepare_uninstall_dialog(
    ctx: &egui::Context, focus: &mut Focus, game: &model::InstalledGame,
    scope: Id, cancel_id: Id,
) -> Option<(bool, Id)> {
    let id = game.app_id;
    let key = uninstall_review_key(id);
    let frame = ctx.cumulative_frame_nr();
    let (ready, shown) = match ctx.data(|data| data.get_temp::<UninstallReview>(key)) {
        Some(review) if review.scope == scope => (
            review.shown < frame && super::super::handoff::focused(ctx), review.shown,
        ),
        Some(_) => return None,
        None => {
            ctx.data_mut(|data| {
                data.insert_temp(key, UninstallReview { scope, shown: frame });
                data.remove::<Id>(uninstall_pending_focus_key(id));
            });
            focus.current = Some(cancel_id);
            ctx.request_repaint();
            (false, frame)
        }
    };
    // A reopened review of the same installed copy never reuses its old touch.
    Some((ready, scope.with(shown)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UninstallDialogIntent {
    Stay,
    Cancel,
    Locked,
    Submit,
}

fn uninstall_dialog_intent(
    outcome: super::modals::SpConfirmOutcome, ready: bool, last_dir: Option<Dir>, locked: bool,
) -> UninstallDialogIntent {
    if outcome.dismissed_outside || outcome.cancel_activated {
        UninstallDialogIntent::Cancel
    } else if !ready || !outcome.confirm_activated || last_dir.is_some() {
        UninstallDialogIntent::Stay
    } else if locked {
        UninstallDialogIntent::Locked
    } else {
        UninstallDialogIntent::Submit
    }
}

/// Invalidated routes may move focus, but cannot transfer their pending A to
/// the fallback tab or use an old directional origin to enter its body.
fn reconcile_property_focus(
    focus: &mut Focus,
    active: &mut GamePropertiesTab,
    tabs: &[GamePropertiesTab],
    language_row: Id,
    language_access: PropertyLanguageAccess,
) -> bool {
    let lost_tab = !tabs.contains(active);
    let language_page = *active == GamePropertiesTab::General;
    let stale_focus = |id| {
        (id == language_row && (!language_page || language_access != PropertyLanguageAccess::Select))
            || GamePropertiesTab::ROUTES.iter().any(|tab| tab.id() == id && !tabs.contains(tab))
    };
    if lost_tab {
        *active = GamePropertiesTab::General;
    }
    if lost_tab || focus.current.is_some_and(stale_focus)
        || focus.direction_source_id().is_some_and(stale_focus)
    {
        focus.current = Some(active.id());
        focus.take_press();
        return true;
    }
    false
}

/// Run after the global geometric step but before painting the rail. Body
/// controls, including the variable set for uninstalled titles, are chosen
/// from the live registration pass, not previous tab IDs or screen coordinates.
fn properties_column_move(
    focus: &mut Focus, active: GamePropertiesTab, tabs: &[GamePropertiesTab], blocked: bool,
) -> bool {
    if blocked { return false; }
    match (focus.last_dir, focus.direction_source_id()) {
        (Some(Dir::Right), Some(id)) if tabs.iter().any(|tab| tab.id() == id) => {
            focus.redirect_direction(id);
            focus.take_press();
            true
        }
        (Some(dir @ (Dir::Up | Dir::Down)), Some(id)) => {
            if active == GamePropertiesTab::General {
                if matches!(focus.direction_source(), Some((_, Place::Page))) {
                    focus.keep_general_page_vertical(id, dir);
                } else if let Some(index) = tabs.iter().position(|tab| tab.id() == id) {
                    // Vertical navigation in the rail never falls into header chrome.
                    let next = if dir == Dir::Down {
                        (index + 1).min(tabs.len() - 1)
                    } else { index.saturating_sub(1) };
                    focus.redirect_direction(tabs[next].id());
                } else if dir == Dir::Down && super::super::is_bar_id(id) {
                    // A retained global header focus re-enters the actual active rail.
                    focus.redirect_direction(active.id());
                }
            } else {
                focus.keep_page_vertical(id, dir);
            }
            false
        }
        (Some(Dir::Left), Some(id)) if matches!(focus.direction_source(), Some((_, Place::Page)))
            || (focus.direction_source().is_none() && !super::super::is_bar_id(id)
                && !GamePropertiesTab::ROUTES.iter().any(|tab| tab.id() == id)) => {
            // Keep a registered stepper on the same row to consume its local
            // key; do not let nearest() silently change the selected category.
            let target = if focus.direction_source_steppable(id) { id } else { active.id() };
            focus.redirect_direction(target);
            if target == active.id() {
                // Do not let a simultaneous A activate the returned rail or the
                // outgoing field. A local stepper keeps its own row semantics.
                focus.take_press();
            }
            false
        }
        _ => false,
    }
}

#[test]
fn w13_properties_seven_tabs_enter_and_return_without_replaying_a() {
    let tabs = visible_property_tabs(false, false);
    let required = [
        GamePropertiesTab::General, GamePropertiesTab::Compatibility, GamePropertiesTab::Updates,
        GamePropertiesTab::InstalledFiles, GamePropertiesTab::Betas, GamePropertiesTab::Controller,
        GamePropertiesTab::GameRecording,
    ];
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
    let rail = Rect::from_min_size(pos2(15.0, 160.0), vec2(250.0, 60.0));
    let body = Rect::from_min_size(pos2(350.0, 160.0), vec2(720.0, 60.0));
    for tab in required {
        assert!(tabs.contains(&tab));
        let field = Id::new(("w13-actual-first-field", tab.id()));
        let mut focus = Focus::default();
        let ctx = egui::Context::default();
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let register = |ui: &Ui, focus: &mut Focus| {
            let rail = focus.item(ui, tab.id(), rail, screen, Place::Bar);
            let body = focus.item(ui, field, body, screen, Place::Page);
            assert!(!rail.activated && !body.activated);
        };
        ctx.run_ui(input(), |ui| {
            focus.begin(ui, None, false);
            focus.current = Some(tab.id());
            register(ui, &mut focus);
        }).textures_delta.clear();
        ctx.run_ui(input(), |ui| {
            focus.begin(ui, Some(Dir::Right), true);
            let enter = properties_column_move(&mut focus, tab, tabs, false);
            assert!(enter);
            focus.set_first_page_entry(enter);
            register(ui, &mut focus);
            assert_eq!(focus.current, Some(field));
        }).textures_delta.clear();
        ctx.run_ui(input(), |ui| {
            focus.begin(ui, Some(Dir::Left), true);
            assert!(!properties_column_move(&mut focus, tab, tabs, false));
            register(ui, &mut focus);
            assert_eq!(focus.current, Some(tab.id()));
        }).textures_delta.clear();
    }
}

// Only the installed-files Verify row can produce this QA witness. No
// localized text, installation paths, user identifiers or key events.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VerifyFocus {
    app_id: AppId,
    enabled: bool,
    busy: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn visible_verify_focus(
    ui: &Ui, focus: &Focus, app_id: AppId, clip: Rect, busy: bool, activated: bool, authorized: bool,
) -> Option<VerifyFocus> {
    let ctx = ui.ctx();
    if !authorized || activated || app_id == 0 || !ui.is_visible() || ui.opacity() < 0.99
        || !super::super::handoff::focused(ctx)
    { return None; }
    let id = Id::unique(("bp-manage-verify", app_id));
    if focus.current != Some(id) { return None; }
    let (rect, Place::Page) = focus.focused()? else { return None };
    let visible = clip.intersect(ui.clip_rect()).intersect(ctx.content_rect());
    if !rect.is_finite() || !rect.is_positive() || !visible.contains(rect.center()) { return None; }
    let response = ctx.read_response(id)?;
    if response.layer_id != ui.layer_id() || !response.interact_rect.contains(rect.center()) {
        return None;
    }
    Some(VerifyFocus { app_id, busy, enabled: ui.is_enabled() && response.enabled() && !busy })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn new_verify_focus(last: &mut Option<(u64, AppId)>, frame: u64, now: Option<VerifyFocus>) -> Option<VerifyFocus> {
    let prior = last.take();
    let row = now?;
    *last = Some((frame, row.app_id));
    if prior.is_some_and(|(n, app)| app == row.app_id && (n == frame || n.checked_add(1) == Some(frame))) {
        return None;
    }
    Some(row)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn observe_verify_focus(ctx: &egui::Context, row: Option<VerifyFocus>) {
    let installed = Id::unique("qa-verify-observer");
    let key = Id::unique(("qa-verify-pending", ctx.viewport_id()));
    let pass = ctx.cumulative_pass_nr();
    let install = ctx.data_mut(|d| {
        d.insert_temp(key, (pass, row));
        if d.get_temp::<bool>(installed).unwrap_or(false) { return false; }
        d.insert_temp(installed, true);
        true
    });
    if !install { return; }
    // Discarded layout passes and a hidden/retired page cannot arm QA.
    ctx.on_end_pass("qa-verify-presented-focus", std::sync::Arc::new(|ui| {
        let ctx = ui.ctx();
        if ctx.will_discard() { return; }
        let key = Id::unique(("qa-verify-pending", ctx.viewport_id()));
        let prior = key.with("last");
        let pass = ctx.cumulative_pass_nr();
        let frame = ctx.cumulative_frame_nr();
        let edge = ctx.data_mut(|d| {
            let row = d.remove_temp::<(u64, Option<VerifyFocus>)>(key)
                .filter(|(n, _)| *n == pass).and_then(|(_, row)| row);
            let mut last = d.remove_temp::<(u64, AppId)>(prior);
            let edge = new_verify_focus(&mut last, frame, row);
            if let Some(last) = last { d.insert_temp(prior, last); }
            edge
        });
        if let Some(row) = edge && client::session::qa_verify::enabled() {
            tracing::info!(pid = std::process::id(), app_id = row.app_id, frame, target = "verify",
                enabled = row.enabled, busy = row.busy, "QA_VERIFY_FOCUS");
        }
    }));
}

/// Authoritative SteamOS 2-Column Game Properties Multi-Tab Modal invoked from `manage::page()`
/// when `bp.is_steam_skin()`. Reuses `manage` business/safety helpers (`manage/runtime_ui`,
/// `manage/move_ui`, `manage/family_copy`, `manage/install`, `manage/progress`, `manage/retry`,
/// `game_language`, ARM64 Launch Preview & Refresh Launch Preview in `Compatibility`,
/// and strict read-only Soundtrack guard).
/// Returns total scrollable right-pane content height.
pub(crate) fn draw_properties(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    top: f32,
    id: AppId,
) -> f32 {
    let mut drawn = PropertiesDrawn::default();
    let height = draw_properties_inner(bp, ui, f, top, id, &mut drawn);
    // Every return, including soundtrack and modal early exits, must retire
    // old readouts/entrances that this draw did not actually paint.
    let same_page = bp.page() == Page::GameManage(id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    observe_gear_move_back(bp, ui, f);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some((clip, busy, activated)) = drawn.verify && client::session::qa_verify::enabled() {
        let row = visible_verify_focus(ui, &bp.focus, id, clip, busy, activated, same_page && !bp.in_game());
        observe_verify_focus(ui.ctx(), row);
    }
    if !drawn.account_privacy || !same_page {
        bp.manage.account_privacy.enter(None, ui.ctx().cumulative_frame_nr());
    }
    if !drawn.performance || !same_page {
        retire_property_performance(ui.ctx());
    }
    if !drawn.language || !same_page {
        retire_property_language(ui.ctx());
    }
    if !drawn.dropdown || !same_page {
        retire_properties_dropdown(ui.ctx());
    }
    if drawn.feedback && same_page { super::compat_feedback::finish_properties(bp, ui, f); }
    else { super::compat_feedback::pause_properties(bp); }
    // Also disarm on early returns (empty, read-only or modal bodies): chrome
    // rendered later in the host must not consume this page's Right press.
    bp.focus.set_first_page_entry(false);
    height
}

#[derive(Default)]
struct PropertiesDrawn {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    verify: Option<(Rect, bool, bool)>,
    performance: bool,
    language: bool,
    dropdown: bool,
    feedback: bool,
    account_privacy: bool,
}

fn draw_properties_inner(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame<'_>, top: f32, id: AppId,
    drawn: &mut PropertiesDrawn,
) -> f32 {
    let frame_s = primitives::sanitize_scale(f.s);
    let screen = ui.ctx().content_rect();
    let ppp = ui.ctx().pixels_per_point();
    let steam_launcher = bp.is_steam_skin() && !bp.in_game();
    // Even a read-only/modal/early return retires the one-shot. A later
    // Properties visit must never inherit this source row's destination.
    let detail_dlc_request = take_detail_dlc_destination(ui.ctx());
    // Retire the previous game before soundtrack/install early returns too.
    let quota_visit = (bp.page_focus_epoch, bp.page_since.to_bits());
    if !steam_launcher || bp.manage.property_tab != GamePropertiesTab::General
        || bp.page() != Page::GameManage(id) || f.app.state.properties_quota_read_status(id, quota_visit).is_none() {
        f.app.state.retire_properties_quota();
    }
    let (standard_props, mode) = {
        let acc = bp.settings.ensure_accessibility_loaded();
        (steam_launcher && acc.ui_text_scale_pct == 100 && !acc.high_contrast,
            super::super::system::display_ergonomics::view_scale_preference(acc, f.app.prefs.bigpicture_scale))
    };
    let soundtrack = crate::builtin::is_soundtrack_app(&f.app.state, &f.app.local, id);
    // Local property sheets share their parent scale; independent covers
    // (especially OSK / game / PIN / QAM) keep their original fallback.
    let (s, root) = properties_frame_scale(ui, f.view, frame_s, standard_props,
        standard_props && !soundtrack && bp.menu.is_none() && bp.quick_access.is_none()
            && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.osk_open()
            && !bp.launch_dialog && !bp.guide_chord_sheet && bp.shortcut_picker.is_none(),
        mode);
    bp.bg_want = Some(id);
    let reveal_key = Id::unique(("general-fold-reveal", id));
    ui.ctx().data_mut(|d| d.remove::<(u64, f32)>(reveal_key));

    // 1. Strict read-only Soundtrack guard (ZERO Play/Uninstall/Compat/Controller controls).
    if soundtrack {
        bp.manage.clear_uninstall_review();
        let copy = crate::builtin::music_copy(&f.app.state, &f.app.local, id);
        let name = f
            .app
            .state
            .app_name(id)
            .map(String::from)
            .or_else(|| copy.as_ref().map(|g| g.name.clone()))
            .unwrap_or_else(|| format!("App {id}"));
        let copy_info = copy
            .as_ref()
            .map(|g| (g.size_on_disk, g.install_dir.display().to_string()));
        let (height, action) = paint_soundtrack_readonly_properties(
            ui,
            &mut bp.focus,
            &mut bp.preferred,
            f.view,
            top,
            id,
            &name,
            copy_info,
            s,
        );
        match action {
            SoundtrackPropAction::BrowseFiles => {
                if let Some(g) = &copy {
                    local::open_folder(&g.install_dir);
                }
            }
            SoundtrackPropAction::OpenStorePage => {
                bp.open(Page::StoreApp(id), f.now);
            }
            SoundtrackPropAction::None => {}
        }
        return height;
    }

    // 2. Gather authoritative library/install/busy snapshot identically to `manage::page()`.
    let installed = bp.installation(f.app, id).cloned();
    let secondary = installed.as_ref().is_some_and(|g| {
        !f.app
            .local
            .games
            .iter()
            .any(|row| row.app_id == id && row.library == g.library && row.install_dir == g.install_dir)
    });
    let owned = f.app.state.apps.as_ref().and_then(|a| a.get(&id)).cloned();
    let name = f
        .app
        .state
        .app_name(id)
        .map(String::from)
        .or_else(|| installed.as_ref().map(|g| g.name.clone()))
        .unwrap_or_else(|| format!("App {id}"));

    let (snap, op_busy, launch_pending, has_manage_snapshot) = with_library(f.app, f.actions, |lib, cx| {
        let snapshot = lib.game_manage_snapshot(id);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let snapshot = {
            let mut value = snapshot;
            let checked = installed.as_ref().filter(|g| lib.checked_copy(g));
            if checked.is_none() { value.verify_report = None; }
            value.qa_verify_seq = lib.qa_checked_seq(cx, id, installed.as_ref());
            value
        };
        (snapshot, lib.is_app_busy(cx, id), lib.launch_dialog_pending(), true)
    })
    .unwrap_or_default();

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let op_busy = op_busy
        || f.app.state.download_held(id)
        || f.app.state.restoring.as_ref().is_some_and(|job| job.app_id == id);
    let running = f.app.state.playing == Some(id);
    let language_write_ready = !op_busy && !running && !launch_pending && f.app.state.launching != Some(id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let defer_copy = bp.slot.active(id) && (op_busy || launch_pending || f.app.state.launching == Some(id));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let defer_copy = false;
    let offline_apply = client::STANDALONE_ARM && !f.app.state.online();
    let fresh_visit = bp.manage.app_id != Some(id);
    bp.manage
        .refresh_if_needed(id, installed.as_ref(), &f.app.local.libraries, op_busy);
    let language_owner = identity::viewer(&f.app.state).filter(|_| !f.app.demo);
    let installed_language = bp.manage.proven_language(owned.as_ref(),installed.as_ref(),language_owner);
    let language_available = bp.manage.language_available(owned.as_ref(),installed.as_ref(),language_owner,&snap.language);
    if bp.manage.dlc_draft.as_ref().is_some_and(|d|d.scope.owner!=f.app.state.steam_id
        ||d.scope.epoch!=f.app.state.launch_epoch||d.scope.app!=id||d.scope.visit!=bp.page_since.to_bits()) {
        bp.manage.clear_dlc_draft();
    }
    let controller_handoff =
        restore_properties_destination(ui.ctx(), bp, f.app.state.steam_id, id, fresh_visit);
    let privacy_handoff = bp.manage.account_privacy_destination.take().is_some_and(|destination| {
        destination == (f.app.state.steam_id, f.app.state.launch_epoch, id,
            bp.page_since.to_bits(), bp.page_focus_epoch) && bp.page() == Page::GameManage(id)
            && !f.app.demo && !f.app.exiting && bp.is_steam_skin() && !bp.in_game()
            && !bp.is_lock_screen_active() && f.app.state.has_current_catalog_license(id)
    });
    if privacy_handoff {
        bp.manage.property_tab = GamePropertiesTab::Privacy;
        bp.focus.take_press();
        bp.focus.pause_frame();
        bp.focus.current = Some(GamePropertiesTab::Privacy.id());
    }
    let family_scope = family_panel_scope(bp, &f.app.state, id);
    let family_handoff = take_family_review(ui.ctx(), bp, family_scope.as_ref());
    if family_handoff {
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
        bp.manage.property_tab = GamePropertiesTab::General;
        bp.focus.current = Some(GamePropertiesTab::General.id());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(scope) = &family_scope {
            bp.set_family_copy_panel(ui.ctx(), &f.app.state, (scope.owner, id), true);
        }
    }
    let scoped_family_panel_open = family_scope.as_ref().is_some_and(|scope| {
        ui.ctx().data(|d| d.get_temp::<FamilyPanelScope>(family_panel_key()).as_ref() == Some(scope))
    });
    // A scoped visit alone cannot reopen the family controls after controller
    // Back or an actor-side disconnect retired the active panel.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let scoped_family_panel_open = {
        if !scoped_family_panel_open && bp.family_copy_panel_key().is_some() {
            bp.manage.dismiss_family();
        }
        scoped_family_panel_open && family_scope.as_ref()
            .is_some_and(|s| bp.family_copy_panel_key() == Some((s.owner, id)))
    };

    // 3. Adjoining Properties panes with the pinned left rail.
    let orig_view = f.view;
    let orig_pad = f.pad;
    let orig_s = f.s;
    let props_rail_scale = s;
    let layout = compute_properties_layout(orig_view, props_rail_scale);
    let content_pad = (orig_view.width() * SpMetrics::PAGE_GUTTER_VW)
        .clamp(20.0 * s, 48.0 * s).min(layout.content_rect.width() * 0.15);
    let left = layout.content_rect.left() + content_pad;
    let width = (layout.content_rect.width() - 2.0 * content_pad)
        .min(SpMetrics::CONTENT_MAX_WIDTH * s).max(1.0);
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let clip = ui.clip_rect().intersect(layout.content_rect);

    let dropdown_key = properties_dropdown_key();
    let mut dropdown_session = ui.ctx().data(|d| d.get_temp::<PropertiesDropdownSession>(dropdown_key));
    let mut active_dropdown: Option<PropertiesDropdownKind> = None;
    let mut opening_steam_input = None;
    // No disconnected/default provider or a demo may authorize a native
    // preference write. This narrows the old app-only modal cache.
    let dropdown_owner = identity::viewer(&f.app.state).filter(|_| {
        bp.is_steam_skin() && !bp.in_game() && !f.app.demo && id != 0 && has_manage_snapshot
            && owned.as_ref().is_some_and(|app| app.app_id == id && !app.is_dlc())
    });

    let auto_update_review = if bp.manage.property_tab == GamePropertiesTab::Updates {
        dropdown_owner.and_then(|owner| with_library(f.app,f.actions,|lib,cx|
            lib.game_auto_update_review(cx.state,owner,id)).flatten())
    } else {None};
    let pending_focus_key = uninstall_pending_focus_key(id);
    let uninstall_review_key = uninstall_review_key(id);
    let uninstall_scroll_key = uninstall_scroll_key(id);
    let primary_copy = installed.as_ref().filter(|_| !secondary);
    // The normal page refresh above clears stale state. Only now may a
    // matching, one-shot request from Gear open the unchanged review shell.
    if arm_gear_uninstall_for_properties(ui.ctx(), &mut bp.manage, f.app.state.steam_id, id, primary_copy) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(game) = primary_copy { bp.manage.bind_disclosed_uninstall(f,game); }
    }
    let mut pending_focus = ui.ctx().data(|d| d.get_temp::<Id>(pending_focus_key));
    let earlier_inline_confirm = bp.manage.confirm_uninstall || bp.manage.cleanup_plan.is_some()
        || bp.manage.beta_preview.is_some() || bp.manage.dlc_plan.is_some();
    let frame = ui.ctx().cumulative_frame_nr();
    let mut retired_dropdown = false;
    let mut reflow_opener = None;
    let live_scope = live_properties_dropdown_scope(bp, ui, id, dropdown_owner, earlier_inline_confirm);
    if dropdown_session.is_some_and(|sheet| controller_handoff || !sheet.current(live_scope, frame)) {
        retire_properties_dropdown(ui.ctx());
        dropdown_session = None;
        retired_dropdown = true;
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
        if ui.is_enabled() && !earlier_inline_confirm {
            bp.focus.current = Some(bp.manage.property_tab.id());
        }
    }

    let device_busy = op_busy || running || launch_pending || f.app.state.launching == Some(id);
    if draw_device_preferences(
        bp, ui, f, id, dropdown_owner,
        device_busy,
        earlier_inline_confirm || dropdown_session.is_some() || scoped_family_panel_open, s,
    ) {
        return orig_view.height();
    }

    // Uninstall owns this frame before any Properties row can consume input.
    // Other inline confirmations and their focus paths are unchanged.
    if bp.manage.confirm_uninstall {
        if let Some(game) = primary_copy {
            let uninst_id = Id::unique(("bp-manage-uninst", id));
            let locked = op_busy || running || launch_pending || snap.uninstalling
                || f.app.state.launching == Some(id);
            let spec = super::modals::uninstall_confirm_spec(
                id, &name, &ui::bytes(game.size_on_disk), game.install_dir.display().to_string(), locked,
            );
            let ctx = ui.ctx().clone();
            let scope = uninstall_copy_scope(f.app.state.steam_id, f.app.state.launch_epoch,
                (bp.page_focus_epoch, bp.page_since.to_bits()), game);
            let Some((ready, touch_review)) = prepare_uninstall_dialog(
                &ctx, &mut bp.focus, game, scope, spec.cancel_id,
            ) else {
                bp.manage.cancel_inline_confirm(&mut bp.focus);
                bp.preferred = Some(uninst_id);
                ctx.data_mut(|d| {
                    d.remove::<UninstallReview>(uninstall_review_key);
                    d.remove::<Scroller>(uninstall_scroll_key);
                    d.insert_temp(pending_focus_key, uninst_id);
                });
                ctx.request_repaint();
                return orig_view.height();
            };
            bp.preferred = Some(spec.cancel_id);
            let screen = ctx.content_rect();
            let mut scroll = ctx.data(|d| d.get_temp::<Scroller>(uninstall_scroll_key)).unwrap_or_else(|| {
                let mut first = Scroller::default();
                // The actual renderer clamps to its measured text height. Land on
                // Cancel even for a long localized warning or multi-line install path.
                first.target = f32::MAX;
                first
            });
            let pair = [spec.cancel_id, spec.confirm_id];
            if !bp.focus.current.is_some_and(|id| pair.contains(&id)) {
                bp.focus.take_press();
                bp.focus.redirect_direction(spec.cancel_id);
                scroll.target = f32::MAX;
            }
            let mut modal_ui = menu::clipped_child(ui, screen, screen);
            if !ready { modal_ui.disable(); }
            let wheel = ui.ctx().input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y));
            let outcome = super::modals::draw_scoped_uninstall_confirm_modal(
                &mut modal_ui, &mut bp.focus, &mut scroll, screen, s, 1.0, f.stick_scroll - wheel,
                ready, &spec, touch_review,
            );
            // Focus.item can activate offscreen rows. Do not dispatch until the
            // actual focused confirmation is fully in the measured hit viewport.
            let visible = bp.focus.current.and_then(|row| ctx.read_response(row))
                .zip(bp.focus.focused()).is_some_and(|(response, (rect, _))| response.rect.contains_rect(rect));
            if !visible && (bp.focus.last_dir.is_some() || outcome.confirm_activated) {
                scroll.target = f32::MAX;
                ctx.request_repaint();
            }
            ctx.data_mut(|d| d.insert_temp(uninstall_scroll_key, scroll));
            match uninstall_dialog_intent(outcome, ready && visible, bp.focus.last_dir, locked) {
                UninstallDialogIntent::Cancel => {
                    bp.manage.cancel_inline_confirm(&mut bp.focus);
                    bp.preferred = Some(uninst_id);
                    ctx.data_mut(|d| {
                        d.remove::<UninstallReview>(uninstall_review_key);
                        d.remove::<Scroller>(uninstall_scroll_key);
                        d.insert_temp(pending_focus_key, uninst_id);
                    });
                    ctx.request_repaint();
                }
                UninstallDialogIntent::Locked => {
                    let message = if running || f.app.state.launching == Some(id) {
                        t!("Close the game first.")
                    } else if snap.uninstalling {
                        t!("Uninstalling…")
                    } else {
                        manage::busy_message()
                    };
                    manage::notify_locked(bp, f, message);
                }
                UninstallDialogIntent::Submit => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let started = bp.manage.take_disclosed_uninstall(f,game).is_some_and(|review|
                        with_library(f.app,f.actions,|lib,cx|
                            lib.start_uninstall_bg(cx,ctx.clone(),game.clone(),name.clone(),review)).unwrap_or(false));
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let started = with_library(f.app, f.actions, |lib, cx| {
                        lib.start_uninstall_bg(cx, ctx.clone(), game.clone(), name.clone())
                    }).unwrap_or(false);
                    bp.manage.confirm_uninstall = false;
                    ctx.data_mut(|d| {
                        d.remove::<UninstallReview>(uninstall_review_key);
                        d.remove::<Scroller>(uninstall_scroll_key);
                    });
                    if started {
                        bp.back(f.now);
                    } else {
                        bp.focus.current = Some(uninst_id);
                        bp.preferred = Some(uninst_id);
                    }
                    ctx.request_repaint();
                }
                UninstallDialogIntent::Stay => {}
            }
            return orig_view.height();
        }
        // No longer the original eligible installed copy. Never confirm it.
        bp.manage.cancel_inline_confirm(&mut bp.focus);
    }
    ui.ctx().data_mut(|d| {
        d.remove::<UninstallReview>(uninstall_review_key);
        d.remove::<Scroller>(uninstall_scroll_key);
    });

    // Paint right-pane backdrop.
    ui.painter()
        .rect_filled(layout.content_rect, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);

    // Retire even a same-app review if its visit, owner, modal or authority
    // is no longer the one actually painted. Its own confirmation is not a
    // foreign modal; all existing inline confirmations still take priority.
    let privacy_scope = account_privacy_scope(bp, ui, f, id);
    bp.manage.account_privacy.enter(privacy_scope, ui.ctx().cumulative_frame_nr());
    let _ = bp.manage.account_privacy.status(&f.app.state);
    // Keep the owning tab locked while a destructive inline confirmation is armed.
    let has_inline_confirm = bp.manage.account_privacy.reviewing() || bp.manage.confirm_uninstall
        || bp.manage.cleanup_plan.is_some()
        || bp.manage.beta_preview.is_some()
        || bp.manage.dlc_plan.is_some();
    if bp.manage.confirm_uninstall || bp.manage.cleanup_plan.is_some() {
        bp.manage.property_tab = GamePropertiesTab::InstalledFiles;
    } else if bp.manage.beta_preview.is_some() {
        bp.manage.property_tab = GamePropertiesTab::Betas;
    } else if bp.manage.dlc_plan.is_some() {
        bp.manage.property_tab = GamePropertiesTab::Dlc;
    }

    let compat_busy = op_busy || running || launch_pending || f.app.state.launching == Some(id);
    let compat_view_clear = primitives::rect_is_finite(orig_view)
        && property_view_clear(bp, ui, id, has_inline_confirm);
    #[cfg(target_os = "linux")]
    let compat_scope = dropdown_owner.filter(|_| bp.manage.property_tab == GamePropertiesTab::Compatibility)
        .and_then(|owner| {
            let epoch = property_preference_epoch(Some(owner), f.app.state.steam_id, f.app.state.launch_epoch)?;
            let copy = match installed.as_ref() {
                Some(g) if g.app_id == id => Some((g.library.clone(),
                    client::CloudReportSource::capture(owner, epoch, id, &g.install_dir)?)),
                Some(_) => return None,
                None => None,
            };
            Some(SteamCompatScope { owner, epoch, app: id,
                visit: (bp.page_focus_epoch, bp.page_since.to_bits()), copy,
                global_proton: client::proton_override(),
            })
        });
    #[cfg(target_os = "linux")]
    let compat_eligible = compat_scope.is_some();
    #[cfg(not(target_os = "linux"))]
    let compat_eligible = dropdown_owner.is_some_and(|owner| owner == f.app.state.steam_id);
    let compat_block = compat_picker_block(compat_eligible && compat_view_clear, compat_busy);
    #[cfg(target_os = "linux")]
    let compat_visit_key = Id::unique(("w27-steam-compat-visit", ui.ctx().viewport_id()));
    #[cfg(target_os = "linux")]
    let (compat_visit, compat_scope_changed, compat_input_ready) = {
        let mut visit = ui.ctx().data(|d| d.get_temp::<SteamCompatVisit>(compat_visit_key)).unwrap_or_default();
        let (down, released) = ui.ctx().input(|input| (input.pointer.any_down(), input.pointer.any_released()));
        let (changed, ready) = visit.update(compat_scope.clone(), frame, compat_block.is_none(), down, released);
        if changed && bp.manage.property_tab == GamePropertiesTab::Compatibility {
            refresh_steam_compat_display(ui, bp, f.app.state.steam_id, id);
        }
        ui.ctx().data_mut(|d| d.insert_temp(compat_visit_key, visit.clone()));
        (visit, changed, ready)
    };
    #[cfg(not(target_os = "linux"))]
    let compat_scope_changed = false;
    let all_key = Id::unique(("w194-compat-all", f.app.state.steam_id, id));
    let compat_opener = Id::unique(("bp-manage-compat-tool", id));
    // If eligibility changes while a body row was focused, quarantine its input
    // and return to the current rail before another row can consume the edge.
    let stale_compat_row = |key| key == compat_opener || key == all_key
        || (!super::super::is_bar_id(key)
            && !GamePropertiesTab::ROUTES.iter().any(|tab| tab.id() == key));
    let compat_focus_retired = (compat_block.is_some() || compat_scope_changed)
        && bp.manage.property_tab == GamePropertiesTab::Compatibility
        && (bp.focus.current.is_some_and(stale_compat_row)
            || bp.focus.direction_source_id().is_some_and(stale_compat_row));
    if compat_focus_retired {
        bp.focus.current = Some(GamePropertiesTab::Compatibility.id());
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
    }
    #[cfg(target_os = "linux")]
    let compat_input_key = compat_picker_input_key(ui.ctx());
    #[cfg(target_os = "linux")]
    let compat_back_key = compat_picker_back_key(ui.ctx());
    #[cfg(target_os = "linux")]
    if let Some(mut sheet) = bp.manage.gap5_tools.take() {
        let same_parent = compat_block.is_none() && compat_input_ready && sheet.id == id
            && sheet.owner == f.app.state.steam_id && sheet.properties_generation == compat_visit.generation
            && sheet.path.as_deref() == installed.as_ref().map(|g| g.install_dir.as_path())
            && bp.manage.property_tab == GamePropertiesTab::Compatibility && live_scope.is_some();
        let can_replay = same_parent && replay_parent_ink(ui, live_scope, orig_view, orig_s);
        if can_replay && let Some(app) = owned.as_ref()
            && let Some(scope) = live_scope
            && let Some((parent_extent, offset)) = property_parent_scroll(ui.ctx(), scope)
        {
            restore_properties_scroll(bp, offset);
            let mut labels: Vec<_> = sheet.options.iter().map(|(_,label)| label.as_str()).collect();
            let is_selected = |tool: &Option<String>| match (tool.as_deref(),sheet.current.as_deref()) {
                (None,None) => true, (Some(a),Some(b)) => client::runtime_config::tool_name_matches(a,b), _ => false,
            };
            let selected = sheet.options.iter().position(|(name,_)| is_selected(name));
            if !sheet.armed {
                bp.focus.current = None; // Do not borrow a stale option ID from another visit.
                bp.focus.take_press();
            }
            let select_tool_title =
                i18n::steam_loc_or("#AppProperties_Compat_SelectTool", "Select compatibility tool");
            let outcome = if steam_launcher {
                let (opened, mut input) = if sheet.armed {
                    ui.ctx().data(|d| d.get_temp::<(u64, PropertiesDropdownInput)>(compat_input_key))
                } else { None }.unwrap_or_default();
                let opened = if input.shown.is_none() { frame } else { opened };
                let owner = Id::new(("compat-picker", sheet.properties_generation, sheet.owner, sheet.id,
                    &sheet.path, &sheet.options, &sheet.current, bp.page_since.to_bits(), opened, &select_tool_title));
                let outcome = show_properties_adaptive_picker(
                    ui, &mut bp.focus, orig_view, owner, super::gap5_geometry::Menu::Proton,
                    &labels, selected, s, &select_tool_title, &mut input,
                );
                ui.ctx().data_mut(|d| {
                    if outcome == SpDropdownOutcome::Open {
                        d.insert_temp(compat_input_key, (opened, input));
                    } else {
                        d.remove::<(u64, PropertiesDropdownInput)>(compat_input_key);
                    }
                });
                outcome
            } else {
                labels.push(t!("Cancel"));
                if bp.focus.last_dir.is_some() || bp.focus.moved { bp.focus.take_press(); }
                primitives::sp_dropdown_overlay(
                    ui, &mut bp.focus, orig_view, &select_tool_title,
                    &labels, sheet.initial_index, s,
                )
            };
            if matches!(outcome, SpDropdownOutcome::Open)
                || (!sheet.armed && matches!(outcome, SpDropdownOutcome::Selected(_)))
            {
                let back = PropertiesPickerReturn::capture(bp, ui.ctx(), scope, f.app.state.launch_epoch, compat_opener);
                ui.ctx().data_mut(|d| d.insert_temp(compat_back_key, back));
                sheet.armed = true;
                bp.manage.gap5_tools = Some(sheet);
                return parent_extent;
            }
            ui.ctx().data_mut(|d| d.remove::<PropertiesPickerReturn>(compat_back_key));
            match outcome {
                SpDropdownOutcome::Selected(i) if i < sheet.options.len() && Some(i) != selected => {
                    // Both controller and pointer selection come through this
                    // one checked write with the registration shown at open.
                    let choice = sheet.options[i].0.as_deref();
                    refresh_steam_compat_display(ui, bp, sheet.owner, id);
                    let mut fresh = manage::gap5_tool_choices(bp,sheet.owner,id,installed.as_ref(),app,true);
                    fresh.properties_generation = compat_visit.generation;
                    if sheet.selection_still_eligible(&fresh, choice) {
                        let scope_is_current = || compat_scope.as_ref().is_some_and(|scope| {
                            scope.app == id && scope.owner == f.app.state.steam_id
                                && scope.epoch == f.app.state.launch_epoch
                                && scope.global_proton == client::proton_override()
                                && scope.copy.as_ref().is_none_or(|(_, copy)| copy.still_current())
                        });
                        match client::runtime_config::set_compat_tool_if_current_with_registration(
                            id, sheet.current.as_deref(), choice, sheet.registration(choice), scope_is_current,
                        ) {
                            Ok(saved) if saved.compat_tool.as_deref() == choice =>
                                manage::invalidate_gap5_choice(bp,id,installed.as_ref()),
                            Ok(_) => f.actions.push(extensions::Action::Toast(
                                t!("The saved compatibility selection could not be verified.").into(),
                            )),
                            Err(err) => f.actions.push(extensions::Action::Toast(t!("Compatibility tool could not be saved: {err}", err = err.to_string()))),
                        }
                    } else {
                        f.actions.push(extensions::Action::Toast(t!("The saved compatibility choice is unavailable for this installation.").into()));
                    }
                }
                _ => {}
            }
            refresh_steam_compat_display(ui, bp, f.app.state.steam_id, id);
            queue_properties_picker_return(bp, ui.ctx(), scope, f.app.state.launch_epoch, compat_opener);
            return parent_extent;
        }
        ui.ctx().data_mut(|d| {
            d.remove::<(u64, PropertiesDropdownInput)>(compat_input_key);
            d.remove::<PropertiesPickerReturn>(compat_back_key);
        });
        // A geometry change still retires the modal. Keep the initiating
        // field only if the native owner, visit and eligibility are intact.
        reflow_opener = same_parent.then_some(compat_opener);
        // The former sheet no longer belongs to this active route. Draw the
        // current parent, instead of targeting a blocked or foreign opener.
        bp.focus.current = Some(bp.manage.property_tab.id());
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
        retired_dropdown = true;
        ui.ctx().request_repaint();
    }

    #[cfg(target_os = "linux")]
    if ui.ctx().data_mut(|d| {
        let old = d.get_temp::<(u64, PropertiesDropdownInput)>(compat_input_key);
        d.remove::<(u64, PropertiesDropdownInput)>(compat_input_key);
        old.and_then(|(_, input)| input.shown)
            .is_some_and(|shown| performance_contiguous(shown.frame, frame))
    }) && bp.manage.property_tab == GamePropertiesTab::Compatibility && bp.focus.current == Some(compat_opener) {
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
        retired_dropdown = true;
    }

    // A Properties chooser survives only its exact visible owner/app/visit/tab.
    let live_scope = live_properties_dropdown_scope(bp, ui, id, dropdown_owner, has_inline_confirm);
    let preference_key = property_preference_key(
        bp, ui, id, dropdown_owner, &f.app.state, has_inline_confirm,
    );
    if dropdown_session.is_some_and(|sheet| !sheet.current(live_scope, frame)
        || !sheet.preference_current(preference_key)
        || !sheet.auto_review_current(auto_update_review)
        || (sheet.kind.requires_idle() && (!language_write_ready || !has_manage_snapshot)))
    {
        retire_properties_dropdown(ui.ctx());
        dropdown_session = None;
        retired_dropdown = true;
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
        if ui.is_enabled() && !has_inline_confirm {
            bp.focus.current = Some(bp.manage.property_tab.id());
        }
    }

    // Do not replay stale family status or let a held edge select from it.
    // The same eligible parent can restore its real selector on this paint.
    if let Some(sheet) = dropdown_session.filter(|sheet| sheet.kind == PropertiesDropdownKind::SteamInput) {
        let live = current_steam_input_review(id);
        if !sheet.steam_input_review.is_some_and(|review| review.current(live)) {
            reflow_opener = live.is_some().then_some(sheet.kind.origin(id));
            retire_properties_dropdown(ui.ctx());
            dropdown_session = None;
            retired_dropdown = true;
            bp.focus.take_press();
            bp.focus.set_first_page_entry(false);
            bp.focus.current = Some(bp.manage.property_tab.id());
            ui.ctx().request_repaint();
        }
    }

    // If a verified dropdown is open, paint passive background chrome and
    // route exclusive gamepad focus into the existing shared overlay renderer.
    if let Some(sheet) = dropdown_session && !replay_parent_ink(ui, live_scope, orig_view, orig_s) {
        // A resized parent can't authorize replay or selection. This session
        // already passed the live owner/visit/preference checks above.
        reflow_opener = Some(sheet.kind.origin(id));
        retire_properties_dropdown(ui.ctx());
        dropdown_session = None;
        retired_dropdown = true;
        bp.focus.take_press();
        bp.focus.current = Some(bp.manage.property_tab.id());
        ui.ctx().request_repaint();
    }
    if let Some(mut sheet) = dropdown_session
        && let Some((parent_extent, offset)) = property_parent_scroll(ui.ctx(), sheet.scope)
    {
        restore_properties_scroll(bp, offset);
        let dd_kind = sheet.kind;
        let resolution_cfg = (dd_kind == PropertiesDropdownKind::Resolution).then(|| client::runtime_config::get(id));
        let resolution_value = resolution_cfg.as_ref().and_then(|cfg| cfg.resolution_override.as_deref());
        let inherited_resolution = f.app.prefs.display_resolution.game_max.dimensions();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let resolution_output = (resolution_cfg.is_some() && client::odin_sway_direct_resolution())
            .then(|| property_preference_epoch(dropdown_owner, f.app.state.steam_id, f.app.state.launch_epoch))
            .flatten().and_then(|epoch| property_current_output_mode(ui.ctx(), f, Id::new((
                id, dropdown_owner, Some(epoch), bp.page_focus_epoch, bp.page_since.to_bits()))));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let resolution_output = None;
        let (choices, resolution_more_item) = if resolution_cfg.is_some() && steam_launcher {
            let (main, more) = resolution_picker_groups(resolution_value, resolution_output, inherited_resolution);
            if sheet.resolution_more && !more.is_empty() { (more, Some(false)) }
            else {
                if sheet.resolution_more {
                    sheet.resolution_more = false;
                    sheet.input = PropertiesDropdownInput::default();
                }
                (main, (!more.is_empty()).then_some(true))
            }
        } else if resolution_cfg.is_some() { (resolution_choices(resolution_value), None) }
        else { (Vec::new(), None) };
        let mut resolution_labels = choices.iter().map(|mode|
            property_resolution_caption(mode, inherited_resolution, resolution_output)).collect::<Vec<_>>();
        if let Some(enter) = resolution_more_item {
            resolution_labels.push(if enter { t!("More options") } else { t!("Back") }.into());
        }
        // A picker may lose its options, owner or installation between frames.
        // Fail closed rather than applying an index from the previous catalog.
        let (language_codes, language_selected) = if dd_kind == PropertiesDropdownKind::Language {
            if language_write_ready && let Some(app) = owned.as_ref().filter(|_| dropdown_owner.is_some())
                && property_language_access(Some(app), has_manage_snapshot, &snap.language,
                    installed_language.is_some()) == PropertyLanguageAccess::Select
            {
                property_language_tokens(app, &snap.language)
            } else {
                retire_properties_dropdown(ui.ctx());
                bp.focus.current = Some(GamePropertiesTab::General.id());
                bp.focus.take_press();
                ui.ctx().request_repaint();
                return parent_extent;
            }
        } else { (Vec::new(), usize::MAX) };
        let (dd_title, options, selected): (&str, Vec<&str>, usize) = match dd_kind {
            PropertiesDropdownKind::Language => {
                let mut labels: Vec<&str> = language_codes.iter().map(|code| {
                    if code.is_empty() { t!("Keep game language") } else { game_language::label(code) }
                }).collect();
                // Existing page supplies mounted-depot download review and in-game-only notes.
                labels.push(t!("Language options"));
                (t!("Language"), labels, language_selected)
            }
            PropertiesDropdownKind::Resolution => (
                t!("Maximum game resolution"), resolution_labels.iter().map(String::as_str).collect(),
                choices.iter().position(|&m| m == resolution_value.unwrap_or("Default")).unwrap_or(usize::MAX),
            ),
            PropertiesDropdownKind::AutoUpdate => (
                t!("Automatic updates"),
                AUTO_UPDATE_MODES.into_iter().map(manage::auto_update_label).collect(),
                auto_update_review.map_or(usize::MAX,auto_update_choice),
            ),
            PropertiesDropdownKind::BackgroundDownloads => (
                t!("Background downloads"),
                vec![
                    manage::background_dl_label(0),
                    manage::background_dl_label(1),
                    manage::background_dl_label(2),
                ],
                usize::from(normalize_update_policy(snap.background)),
            ),
            PropertiesDropdownKind::SteamInput => {
                let selected = sheet.steam_input_review
                    .and_then(|review| steam_input_choice_index(review.mode)).unwrap_or(usize::MAX);
                (t!("Steam Input"), vec![
                    t!("Disable Steam Input"),
                    t!("Use the default settings"),
                    t!("Enable Steam Input"),
                ], selected)
            }
        };
        // Option IDs in the shared painter derive from title/index; bind
        // activation to the exact live choices instead, including selection.
        let focused_selected = if dd_kind==PropertiesDropdownKind::AutoUpdate && selected==usize::MAX {0}else{selected};
        let signature = Id::new(("properties-dropdown-options", sheet.scope, dd_kind,
            dd_title, &options, selected, &choices, &language_codes,
            resolution_cfg.as_ref().map(display_preference_value),
            (sheet.resolution_more, resolution_more_item), sheet.steam_input_review,
            (dd_kind == PropertiesDropdownKind::Language).then(|| (
                snap.language.as_str(), installed_language.as_deref(),
                snap.branch.as_str(), &bp.manage.installed_build,
                installed.as_ref().map(|g| (&g.library, &g.install_dir))))));
        let adaptive_menu = if steam_launcher {
            match dd_kind {
                PropertiesDropdownKind::Language => Some(super::gap5_geometry::Menu::Language),
                PropertiesDropdownKind::Resolution => Some(super::gap5_geometry::Menu::Resolution),
                _ => None,
            }
        } else { None };
        let outcome = if let Some(menu) = adaptive_menu {
            sheet.last_frame = frame;
            show_properties_adaptive_picker(
                ui, &mut bp.focus, orig_view, signature.with(("properties-picker", sheet.opened_frame)),
                menu, &options, (selected < options.len()).then_some(selected), s, dd_title, &mut sheet.input,
            )
        } else {
            let (down, pressed, released) = properties_dropdown_pointer(ui);
            let (ready, reset) = sheet.observe(signature, frame, down || released, pressed);
            let on_cancel = steam_launcher && bp.focus.current == Some(properties_dropdown_cancel_id(dd_title));
            let has_valid_focus = on_cancel || properties_dropdown_focused_index(&bp.focus, dd_title, options.len()).is_some();
            let ready = ready && !reset && has_valid_focus;
            if !ready { sheet.input.block_activation(frame); }
            let navigating = bp.focus.last_dir.is_some() || bp.focus.moved;
            if navigating { bp.focus.take_press(); }
            let controller = if on_cancel && ready {
                None
            } else {
                prepare_properties_dropdown_input(&mut bp.focus, dd_title, options.len(), focused_selected, ready, reset)
            };
            if !ready && !down { ui.ctx().request_repaint(); }
            let outcome = if steam_launcher {
                paint_properties_d01_dropdown(
                    ui, &mut bp.focus, screen, orig_view, dd_title, &options, selected, true, false, s,
                )
            } else {
                primitives::sp_dropdown_overlay(ui, &mut bp.focus, orig_view, dd_title, &options, selected, s)
            };
            let pointer = if steam_launcher {
                properties_dropdown_pointer_choice(
                    ui.ctx(), &sheet.input, |i| properties_dropdown_option_id(dd_title, i), &outcome, options.len(), released,
                )
            } else {
                properties_shared_dropdown_pointer_choice(&sheet.input, &outcome, options.len(), released)
            };
            if released { sheet.input.consume_primary_release(frame); }
            match outcome {
                SpDropdownOutcome::Selected(i)
                    if properties_dropdown_choice_deliberate(ready, navigating, i, controller, pointer) => outcome,
                SpDropdownOutcome::Selected(_) | SpDropdownOutcome::Open
                    if !ready || matches!(outcome, SpDropdownOutcome::Selected(_)) =>
                {
                    sheet.input.block_activation(frame);
                    if restore_properties_dropdown_selection(&mut bp.focus, dd_title, options.len(), focused_selected) {
                        ui.ctx().request_repaint();
                    }
                    SpDropdownOutcome::Open
                }
                other => other,
            }
        };
        let mut dismiss = false;
        let mut open_language_review = false;
        match outcome {
            SpDropdownOutcome::Open => {}
            SpDropdownOutcome::Selected(idx) if idx < options.len()
                && sheet.current(live_properties_dropdown_scope(bp, ui, id,
                    identity::viewer(&f.app.state).filter(|owner| Some(*owner) == dropdown_owner),
                    has_inline_confirm), frame)
                && sheet.preference_current(property_preference_key(
                    bp, ui, id, identity::viewer(&f.app.state).filter(|owner| Some(*owner) == dropdown_owner),
                    &f.app.state, has_inline_confirm))
                && (!dd_kind.requires_preference_key() || language_write_ready) =>
            {
                let mode = idx as u8;
                let mut keep_open = false;
                match dd_kind {
                    PropertiesDropdownKind::Language => {
                        if idx == language_codes.len() {
                            open_language_review = true;
                        } else if let Some(code) = language_codes.get(idx)
                            && idx != language_selected
                            && let Some(scope) = game_language::preference_scope(f, id)
                            && game_language::save_preference(f, scope, &snap.language, code, installed.as_ref())
                        {
                            // Only the existing native reviewer may plan or confirm an actual
                            // download, and only after the preference has a real readback.
                            open_language_review = !code.is_empty() && installed.is_some()
                                && installed_language.as_ref() != Some(code)
                                && bp.manage.language_available(owned.as_ref(),installed.as_ref(),language_owner,code) == Some(true);
                        }
                    }
                    PropertiesDropdownKind::Resolution => {
                        match resolution_picker_choice(&choices, idx, resolution_more_item) {
                            Some(ResolutionPickerChoice::Navigate(enter)) => {
                                sheet.resolution_more = enter;
                                sheet.input = PropertiesDropdownInput::default();
                                bp.focus.take_press();
                                ui.ctx().request_repaint();
                                keep_open = true;
                            }
                            Some(ResolutionPickerChoice::Value(choice)) => {
                                if let Some(displayed) = resolution_cfg.as_ref() {
                                    commit_display_preference(ui, f, id, displayed, DisplayPreferenceEdit::Resolution(choice));
                                }
                            }
                            None => {}
                        }
                    }
                    PropertiesDropdownKind::AutoUpdate => {
                        if let (Some(&desired),Some(expected)) = (AUTO_UPDATE_MODES.get(idx),sheet.auto_update_expected)
                            && desired != expected && auto_update_review==Some(expected)
                            && !ui.ctx().will_discard()
                        {
                            with_library(f.app, f.actions, |lib, cx| {
                                lib.compare_game_auto_update(cx.state, sheet.scope.owner,
                                    id, expected, desired)
                            });
                        }
                    }
                    PropertiesDropdownKind::BackgroundDownloads => {
                        if mode != snap.background {
                            with_library(f.app, f.actions, |lib, _| {
                                lib.set_game_background_downloads(id, mode)
                            });
                        }
                    }
                    PropertiesDropdownKind::SteamInput => {
                        if let Some(choice) = steam_input_choice_value(idx)
                            && !commit_steam_input_review(
                                sheet.steam_input_review, current_steam_input_review(id), choice, |value| {
                                    with_library(f.app, f.actions, |lib, _| {
                                        lib.set_game_controller(id, value);
                                        (client::app_controller(id),
                                         client::controller_settings().app_overrides.get(&id).copied().unwrap_or(0))
                                    })
                                },
                            )
                        {
                            f.actions.push(extensions::Action::Toast(
                                t!("Could not save controller settings.").to_owned()));
                        }
                    }
                }
                dismiss = !keep_open;
            }
            // A stale first/changed-view A or pointer release is not a choice.
            SpDropdownOutcome::Selected(_) => {}
            SpDropdownOutcome::Cancelled => dismiss = true,
        }
        if dismiss {
            retire_properties_dropdown(ui.ctx());
            if open_language_review {
                bp.open(Page::GameLanguage(id), f.now);
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            } else {
                queue_properties_picker_return(
                    bp, ui.ctx(), sheet.scope, f.app.state.launch_epoch, dd_kind.origin(id),
                );
            }
        } else {
            ui.ctx().data_mut(|d| d.insert_temp(dropdown_key, sheet));
            drawn.dropdown = true;
        }
        return parent_extent;
    }

    // A DLC tab must lead to real owned content, stored per-game DLC choices,
    // or an already armed DLC confirmation. Workshop uses the same declared
    // capability / known local evidence as the app's existing Workshop link.
    let has_owned_dlc = f.app.state.apps.as_ref().is_some_and(|apps| {
        apps.values().any(|app| app.is_dlc() && app.parent == Some(id))
    });
    let show_dlc = has_owned_dlc || bp.manage.dlc_plan.is_some()
        || !snap.enabled_dlc.is_empty() || !snap.disabled_dlc.is_empty();
    let show_workshop = owned.as_ref().is_some_and(|app| app.categories.contains(&30));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let show_workshop = show_workshop || bp.workshop.has(id);
    let properties_owner = identity::viewer(&f.app.state).filter(|_| {
        steam_launcher && !f.app.demo && id != 0
            && owned.as_ref().is_some_and(|app| app.app_id == id && !app.is_dlc())
    });
    let language_app = owned.as_ref().filter(|_| properties_owner.is_some());
    let language_scope_current = property_preference_epoch(
        properties_owner, f.app.state.steam_id, f.app.state.launch_epoch,
    ).is_some();
    let language_access = live_property_language_access(
        property_language_access(language_app, has_manage_snapshot, &snap.language, installed_language.is_some()),
        language_scope_current,
        language_write_ready && property_preference_key(
            bp, ui, id, properties_owner, &f.app.state, has_inline_confirm,
        ).is_some(),
        game_language::language_hold(&f.app.state, id, op_busy, launch_pending),
    );
    let show_language = language_access != PropertyLanguageAccess::Hidden;
    let language_row = Id::unique(("bp-manage-language", id));
    let returned_opener = properties_picker_return_opener(bp, ui.ctx(), live_scope, f.app.state.launch_epoch);
    let returning_opener = reflow_opener.or(returned_opener).filter(|_| !controller_handoff)
        .map(|opener| {
            if (opener == language_row && language_access != PropertyLanguageAccess::Select)
                || (opener == compat_opener && compat_block.is_some())
            {
                bp.manage.property_tab.id()
            } else {
                opener
            }
        });
    if let Some(opener) = returning_opener {
        restore_properties_picker_opener(&mut bp.focus, opener);
    }
    let perf_scope = properties_owner.filter(|_| {
        // The old local-profile diagnostic is not part of native Odin
        // SteamGameMode Properties. Leave older session routes untouched.
        cfg!(target_os = "linux") && !client::odin_sway_direct_resolution()
            && std::env::var_os("AURORA_ISOLATED_PROBE").as_deref() != Some(std::ffi::OsStr::new("1"))
    }).map(|owner| (owner, id, bp.page_since.to_bits()));
    let feedback_clear = steam_launcher && property_view_clear(bp, ui, id, has_inline_confirm)
        && !private_beta_input_fenced(ui.ctx());
    let show_feedback = super::compat_feedback::prepare_properties(bp, ui, f, id, feedback_clear);
    drawn.feedback = feedback_clear;
    let tabs = visible_property_tabs_for_capabilities(show_dlc, show_workshop, show_feedback);
    // Recheck the real owned parent/child catalogue after normal refresh and
    // only at the visible capability-filtered rail, not on an early modal exit.
    let host_input_retired = bp.top_level_input.unsettled_frame == Some(frame)
        || bp.top_level_input.pointer_frame == Some(frame) || bp.top_level_input.key_frame == Some(frame);
    // A retired opener can disable only input while retaining full authored
    // paint. This is still the visible rail; an actual cover is not.
    let paint_only_arrival = !ui.is_enabled() && host_input_retired
        && bp.page() == Page::GameManage(id) && super::super::handoff::focused(ui.ctx())
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && !bp.launch_dialog && !bp.osk_open() && !has_inline_confirm && bp.manage.launch.is_none()
        && !bp.pin_modal_open() && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && bp.library_filter_drawer.is_none() && bp.shortcut_picker.is_none()
        && !chrome::footer_cover_owns_input(bp, ui.ctx());
    let detail_dlc_visible = steam_launcher && !f.app.demo && !f.app.exiting && f.app.state.online()
        && properties_owner == Some(f.app.state.steam_id)
        && (property_view_clear(bp, ui, id, has_inline_confirm) || paint_only_arrival)
        && ui.is_visible() && ui.opacity() >= 0.99
        && !controller_handoff && !family_handoff && !scoped_family_panel_open
        && !private_beta_input_fenced(ui.ctx()) && tabs.contains(&GamePropertiesTab::Dlc)
        && layout.nav_rect.intersect(ui.clip_rect()).is_positive()
        && f.app.state.apps.as_ref().is_some_and(|apps| {
            apps.get(&id).is_some_and(|parent| parent.app_id == id && !parent.is_dlc())
                && apps.iter().any(|(&child_id, child)| child_id != 0 && child.app_id == child_id
                    && child.is_dlc() && child.parent == Some(id))
        });
    let detail_dlc_handoff = restore_detail_dlc_destination(
        ui.ctx(), bp, detail_dlc_request, f.app.state.steam_id, f.app.state.launch_epoch,
        id, fresh_visit, detail_dlc_visible,
    );
    let focus_rebased = reconcile_property_focus(
        &mut bp.focus, &mut bp.manage.property_tab, tabs, language_row, language_access,
    );

    // Private local input is neither an ordinary global OSK nor a Properties rail action.
    let private_beta_blocks_rail = private_beta_input_fenced(ui.ctx())
        || private_beta_editor_active(bp, ui.ctx(), properties_owner, f.app.state.launch_epoch);
    // Shoulder / trigger tab stepping when no inline confirmation or OSK launch edit is open.
    if !private_beta_blocks_rail && !controller_handoff && !detail_dlc_handoff && !has_inline_confirm
        && returning_opener.is_none() && bp.manage.launch.is_none()
    {
        if f.lb || f.lt || f.rb || f.rt {
            bp.focus.take_press();
        }
        if f.lb || f.lt {
            bp.manage.property_tab = bp.manage.property_tab.step(&tabs, -1);
            bp.focus.current = Some(bp.manage.property_tab.id());
            ui.ctx().request_repaint();
        } else if f.rb || f.rt {
            bp.manage.property_tab = bp.manage.property_tab.step(&tabs, 1);
            bp.focus.current = Some(bp.manage.property_tab.id());
            ui.ctx().request_repaint();
        }
    }

    // Restrict the new presentation to the same real, unobscured interface
    // and accessibility state as the header. Full screen and usable body are
    // deliberately tested separately (the body has already lost both bars).
    let profile = RailProfile::for_view(
        screen.size().into(), orig_view.size().into(), s, ppp,
        chrome::launcher_detail_high_contrast(bp, ui, steam_launcher),
    );
    let enter_body = properties_column_move(&mut bp.focus, bp.manage.property_tab, tabs,
        private_beta_blocks_rail || controller_handoff || detail_dlc_handoff || focus_rebased || retired_dropdown
            || returning_opener.is_some() || compat_focus_retired || has_inline_confirm || bp.manage.launch.is_some()
            || f.lb || f.lt || f.rb || f.rt);
    bp.focus.set_first_page_entry(enter_body);
    let parent_first = ui.ctx().graphics(|g| g.get(ui.layer_id()).map_or(0, |l| l.next_idx().0));
    let mut feedback_reopen = false;
    // Paint the capability-filtered pinned left rail (`Place::Bar`).
    if let Some(selected_tab) = paint_properties_left_rail(
        ui,
        &mut bp.focus,
        layout,
        (id, &name),
        bp.manage.property_tab,
        &tabs,
        private_beta_blocks_rail || has_inline_confirm || bp.manage.launch.is_some(),
        // At verified Auto the header was reserved at ROOT scale already;
        // the legacy 40 * (rail-page) delta would add that height twice.
        (props_rail_scale, root.unwrap_or(frame_s)),
        profile,
    ) {
        // When the selected tab is unchanged, the rail reports only actual
        // activation, not a directional focus preview.
        if !detail_dlc_handoff {
            feedback_reopen = selected_tab == GamePropertiesTab::Feedback && selected_tab == bp.manage.property_tab;
            if selected_tab != bp.manage.property_tab || enter_body {
                bp.manage.property_tab = selected_tab;
                ui.ctx().request_repaint();
            }
        }
    }
    if detail_dlc_handoff {
        bp.focus.take_press();
        bp.focus.set_first_page_entry(false);
        bp.focus.redirect_direction(GamePropertiesTab::Dlc.id());
        ui.ctx().request_repaint();
    }

    if f.lb || f.lt || f.rb || f.rt {
        // A shoulder switch always lands on the new tab, even if A coincides.
        bp.focus.set_first_page_entry(false);
    }
    let active_tab = bp.manage.property_tab;
    super::compat_feedback::properties_tab(bp, ui, f, active_tab == GamePropertiesTab::Feedback, feedback_reopen);
    bp.preferred = Some(active_tab.id());
    let language_scope = if active_tab == GamePropertiesTab::General
        && language_access == PropertyLanguageAccess::Select
        && property_view_clear(bp, ui, id, has_inline_confirm)
        && let (Some(key), Some(app)) = (property_preference_key(
            bp, ui, id, properties_owner, &f.app.state, has_inline_confirm), language_app)
    {
        // Reauthentication, the shell view or changed choices require a
        // new presentation, even when their labels and AppID look identical.
        Some(key.with(("properties-language-entrance", snap.language.as_str(),
            installed_language.as_deref(), snap.branch.as_str(), &bp.manage.installed_build,
            client::game_language::choices(app))))
    } else {
        None
    };

    // Scope `f.view`, `f.pad` & `f.s` to the calibrated right content pane so nested
    // `manage::*` helpers align strictly inside `content_rect` at single `1.42×` scale.
    f.view = layout.content_rect;
    f.pad = content_pad;
    f.s = s;

    let general_page = active_tab == GamePropertiesTab::General;
    use general_fold::Band;
    let verified = general_page && steam_launcher;
    // This is the page/visit identity, not a save path or authority to sync.
    let quota_key = Id::unique(("game-properties-quota", f.app.state.steam_id,
        f.app.state.launch_epoch, id, quota_visit));
    let file_controls_key = quota_key.with("deliberately-opened-file-controls");
    if !verified || f.app.demo || bp.page() != Page::GameManage(id) || owned.as_ref().is_none_or(|a| a.cloud.is_none()) {
        f.app.state.retire_properties_quota();
    }
    let unit = s;
    // Keep offline, unsupported, secondary, conflicted, busy and accessibility views intact.
    let candidate = verified && !f.app.demo && id != 0 && !bp.in_game() && !secondary
        && installed.is_some() && !op_busy && !launch_pending && !running && !has_inline_confirm
        && general_fold::reference_room(screen.width(), screen.height(), ppp, unit)
        && owned.as_ref().is_some_and(|game| !game.is_dlc() && game.cloud.is_some())
        && f.app.prefs.cloud && crate::offline_ui::cloud_live(&f.app.state)
        && !f.app.state.cloud_pending.contains(&id)
        && !f.app.state.cloud.get(&id).is_some_and(|r| !r.conflicts.is_empty());
    let advanced_key = Id::unique(("general-fold-advanced", f.app.state.steam_id, id));
    let expansion_key = general_fold_expansion_key(ui.ctx(), advanced_key, f.app.state.launch_epoch, quota_visit);
    let edit_key = advanced_key.with("active-draft");
    if bp.manage.launch.is_none() { ui.ctx().data_mut(|d| d.remove::<bool>(edit_key)); }
    let own_draft = bp.manage.launch.is_some() && ui.ctx().data(|d| d.get_temp::<bool>(edit_key)).unwrap_or(false);
    let calibrated = candidate && (chrome::launcher_detail_high_contrast(bp, ui, verified) == Some(false)
        || (own_draft && !bp.settings.ensure_accessibility_loaded().high_contrast));
    let form = general_fold::Fold { left, top, width, s: unit };
    // The existing secondary action stays reachable after the official form.
    let enter_controls = bp.focus.take_first_page_entry();
    let mut expanded = ui.ctx().data(|d| d.get_temp::<bool>(expansion_key)).unwrap_or(false);
    let overlay_id = Id::unique(("bp-manage-overlay", id));
    let cloud_id = Id::unique(("bp-manage-cloud-toggle", id));
    // Keep the inline language and switches in the first fold. Down from its
    // Cloud row reveals the omitted cloud actions. Titles without a language
    // row keep their existing overlay-to-expanded-form shortcut.
    let unfold_from = if show_language { cloud_id } else { overlay_id };
    let unfold_on_down = calibrated && !expanded && bp.manage.launch.is_none()
        && bp.focus.last_dir == Some(Dir::Down)
        && bp.focus.direction_source() == Some((unfold_from, Place::Page));
    if unfold_on_down {
        expanded = true;
        bp.focus.redirect_direction(unfold_from);
        bp.focus.take_press();
        let unfolded_frame = ui.ctx().cumulative_frame_nr();
        ui.ctx().data_mut(|d| {
            d.insert_temp(expansion_key, true);
            d.insert_temp(file_controls_key, true);
            d.insert_temp(file_controls_key.with("focus-refresh"), unfolded_frame);
        });
        ui.ctx().request_repaint();
    }
    bp.focus.set_first_page_entry(enter_controls);
    let compact = calibrated && !expanded;
    let mut compact_extra_h = 0.0;
    #[allow(unused_mut)] // The managed resolution caption is Linux-only.
    let mut compact_resolution_h = 0.0;
    let (fold_language, form_below_language) = properties_language_band(form, language_access);
    let odin_body = profile == RailProfile::OdinWide;
    let hit_floor = if odin_body && ppp.is_finite() && ppp > 0.0 {
        paint::MIN_HIT_TARGET_PX / ppp
    } else {
        paint::MIN_HIT_TARGET_PX
    };
    let odin_metrics = WideBody { top, unit: s };
    let card_gap = odin_metrics.card_gap();
    let card_single_h = odin_metrics.single_card_height(hit_floor);
    let card_detail_h = odin_metrics.detail_card_height(hit_floor);
    let card_sub_h = odin_metrics.subheading_height();
    let wide_fields = (odin_body && !f.app.demo && !secondary && owned.is_some()
        && !op_busy && !launch_pending && !running && !has_inline_confirm
        && matches!(active_tab, GamePropertiesTab::Updates | GamePropertiesTab::Betas))
        .then_some(WideBody { top, unit: props_rail_scale });
    let title_y = if let Some(fields) = wide_fields {
        fields.title()
    } else if compact {
        form.rect(Band::Title).top()
    } else if odin_body {
        odin_metrics.title()
    } else {
        top + if general_page { 32.0 * s } else { 20.0 * s }
    };
    paint::line(
        ui.painter(),
        pos2(left, title_y),
        Align2::LEFT_TOP,
        active_tab.label(),
        w::font_bold(SpTypography::PAGE_TITLE * wide_fields.map_or(if compact { unit } else { s }, |b| b.unit)),
        SpPalette::HIGH_EMPHASIS,
        width,
    );
    let mut y = if let Some(fields) = wide_fields {
        fields.first()
    } else if odin_body {
        odin_metrics.first()
    } else {
        let line_y = title_y + 34.0 * s;
        if !general_page {
            ui.painter().line_segment(
                [pos2(left, line_y), pos2(left + width, line_y)],
                Stroke::new(1.0, SpPalette::FIELD_SEPARATOR),
            );
        }
        line_y + 14.0 * s
    };

    let transfer_top = y;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if active_tab == GamePropertiesTab::General && manage::progress_show(bp, ui, f, id, &mut y, width) {
        f.view = orig_view;
        f.pad = orig_pad;
        f.s = orig_s;
        return (y - top).max(orig_view.height());
    }
    let controls_form = if compact && active_tab == GamePropertiesTab::General {
        form.after_transfer_readout(transfer_top, y)
    } else {
        form
    };
    // Propagate the same translated fold to both the row layout and the
    // outer scroll extent. The original title and no-receipt layout stay put.
    let (fold_language, form_below_language) = if controls_form.top != form.top {
        properties_language_band(controls_form, language_access)
    } else {
        (fold_language, form_below_language)
    };

    match active_tab {
        GamePropertiesTab::General => {
            let form = controls_form;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if installed.is_none()
                && !op_busy
                && !launch_pending
                && !scoped_family_panel_open
                && manage::install_entry(bp, ui, f, id, &mut y, width)
            {
                f.view = orig_view;
                f.pad = orig_pad;
                f.s = orig_s;
                return (y - top).max(orig_view.height());
            }
            let tile_h = if odin_body { card_single_h } else { (46.0 * s).max(paint::MIN_HIT_TARGET_PX) };
            let overlay_tile = Rect::from_min_size(pos2(left, y), vec2(width, tile_h));
            let overlay_id = Id::unique(("bp-manage-overlay", id));
            let overlay_hit = if compact {
                general_fold::toggle(ui, &mut bp.focus, overlay_id, form.rect(Band::Overlay), clip,
                    t!("Enable the Steam Overlay while in-game"), snap.overlay_on, unit)
            } else if odin_body {
                paint_properties_card_toggle(
                    ui, &mut bp.focus, overlay_id, overlay_tile, clip,
                    t!("Enable the Steam Overlay while in-game"), None, snap.overlay_on, s,
                )
            } else {
                property_field_background(ui, overlay_tile, clip, s, SpPalette::GREYNEUTRAL_6);
                primitives::sp_row_toggle(
                    ui, &mut bp.focus, overlay_id, overlay_tile, clip,
                    t!("In-game overlay"), None, snap.overlay_on, s,
                ).activated
            };
            let overlay_rect = if compact { form.rect(Band::Overlay) } else { overlay_tile };
            record_qa_focus_label(overlay_id, overlay_rect, clip, bp.focus.current == Some(overlay_id),
                if compact || odin_body { t!("Enable the Steam Overlay while in-game") } else { t!("In-game overlay") });
            if overlay_hit {
                with_library(f.app, f.actions, |lib, _| {
                    lib.set_game_overlay(id, !snap.overlay_on)
                });
            }
            if unfold_on_down && unfold_from == overlay_id {
                // Next actual registered Page row; an absent/read-only
                // language row registers nothing. The hint is consumed once.
                bp.focus.set_first_page_entry(true);
            }
            y += tile_h + if odin_body { card_gap } else { 6.0 * s };

            let lang_h = if odin_body { card_detail_h } else { (64.0 * s).max(paint::MIN_HIT_TARGET_PX) };
            let lang_rect = if compact { fold_language } else {
                show_language.then(|| Rect::from_min_size(pos2(left, y), vec2(width, lang_h)))
            };
            if let Some(rect) = lang_rect {
                let status = property_language_readout(language_access, &snap.language, installed_language.as_deref(), language_available);
                let caption = if compact { property_language_compact_caption(language_access, &snap.language,
                    installed_language.as_deref(), language_available) } else { status.clone() };
                let ready = property_language_row_ready(ui.ctx(), language_scope, rect, clip, &mut drawn.language);
                let gesture = begin_complete_property_row(ui, &mut bp.focus, language_row, rect, clip, language_scope);
                let activated = paint_property_language_entry(
                    ui, &mut bp.focus, language_row, rect, clip, &caption, Some(&status), s, language_access, ready,
                );
                if gesture.accept(ui, language_row, activated) {
                    drawn.language = false;
                    active_dropdown = Some(PropertiesDropdownKind::Language);
                    ui.ctx().request_repaint();
                }
                y += rect.height() + if odin_body { card_gap } else { 0.0 };
            }
            // Below the optional row, keep every cloud/launch child, OSK target
            // and scroll extent in the same translated coordinate space.
            #[allow(unused_mut)] // Non-Linux hosts do not show the managed resolution row.
            let mut form = form_below_language;
            let mut launch_form = form;
            let mut quota_layout_key = properties_quota_layout_key(quota_key, None);

            #[cfg(target_os = "linux")]
            if !f.app.demo && id != 0 {
                let read_epoch = property_preference_epoch(
                    properties_owner, f.app.state.steam_id, f.app.state.launch_epoch,
                ).filter(|_| has_manage_snapshot);
                let cfg = read_epoch.map(|_| client::runtime_config::get(id));
                let mode = cfg.as_ref().and_then(|cfg| cfg.resolution_override.as_deref()).unwrap_or("Default");
                let direct = client::odin_sway_direct_resolution();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let physical_mode = (direct && read_epoch.is_some())
                    .then(|| property_current_output_mode(
                        ui.ctx(), f, Id::new((id, properties_owner, read_epoch,
                            bp.page_focus_epoch, bp.page_since.to_bits())),
                    ))
                    .flatten();
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let physical_mode = None;
                let value = cfg.as_ref().map_or_else(|| t!("Not verified").to_owned(),
                    |_| property_resolution_caption(mode, f.app.prefs.display_resolution.game_max.dimensions(), physical_mode));
                let saved = cfg.as_ref().map_or(Ok(None), |cfg|
                    property_resolution_saved_limit(mode, f.app.prefs.display_resolution.game_max,
                        cfg.apply_resolution_to_internal));
                let playing = f.app.state.playing;
                let scope = read_epoch.and_then(|epoch| property_resolution_scope(
                    f.app.state.steam_id, epoch, id, playing, f.app.state.playing_revision));
                // Both root getters query the currently identified foreground
                // publication. Compare current saved policy with the same launch's
                // frozen request before displaying any pending/terminal receipt.
                let frozen = if direct {
                    scope.and_then(|(owner, login, app, revision)|
                        client::managed_resolution_request(owner, login, app, revision))
                        .map(|cap| (cap.width, cap.height, cap.allow_internal))
                } else { None };
                let managed = if direct && frozen.is_some() && saved.ok().flatten() == frozen {
                    scope.and_then(|(owner, login, app, revision)|
                        client::managed_resolution_status(owner, login, app, revision))
                } else { None };
                let managed_hint = (direct && read_epoch.is_some())
                    .then(|| property_managed_resolution_hint(saved, playing == Some(id), frozen, managed));
                let read_help = managed_hint.is_some() && property_view_clear(bp, ui, id, has_inline_confirm);
                let keyboard_hint = bp.gap6_keyboard_hints(f.app.prefs.bigpicture_hints);
                let help_family = read_help.then(|| bp.active_glyph_family(!keyboard_hint));
                let hint = match managed_hint.as_deref() {
                    Some(status) => property_resolution_caption_status(status, read_help,
                        compact && saved == Ok(None) && playing != Some(id)),
                    None => read_epoch.and_then(|_| resolution_hint(mode, direct)),
                };
                let resolution_id = Id::unique(("bp-manage-resolution", id));
                if !compact && odin_body {
                    y += 14.0 * s;
                    y = paint_properties_subheading(ui, clip, left, y, width, t!("Maximum game resolution"), card_sub_h, s);
                }
                let res_h = if !compact && odin_body { card_detail_h } else { row_h };
                let resolution_rect = if compact { form.rect(Band::Resolution) } else {
                    Rect::from_min_size(pos2(left, y), vec2(width, res_h))
                };
                let resolution_block = if cfg.is_none() { Some(t!("Not verified")) }
                    else if !language_write_ready { Some(t!("Busy")) }
                    else if preference_key.is_none() { Some(t!("Unavailable")) } else { None };
                let clean_input = !focus_rebased && !retired_dropdown && !controller_handoff
                    && !f.lb && !f.lt && !f.rb && !f.rt && !f.x && !f.y;
                if compact {
                    form.text(ui, clip, Band::ResolutionTitle, t!("Maximum game resolution"), false, false);
                }
                let resolution_help = read_help && complete_row_clip(resolution_rect, clip)
                    && bp.focus.current == Some(resolution_id) && !bp.focus.moved
                    && bp.focus.last_dir.is_none() && !focus_rebased && !retired_dropdown && !controller_handoff
                    && !f.lb && !f.lt && !f.rb && !f.rt
                    && (f.y || ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F4)));
                if resolution_help {
                    bp.focus.take_press();
                    let explanation = t!("The display mode is the physical output resolution, not the game's buffer. The game uses its saved cap or the global cap at launch. Internal display permission is per game.");
                    let saved_description = match saved {
                        Ok(Some((width, height, _))) if mode == "Default" => t!("Inherited global cap: {width}x{height}.", width = width, height = height),
                        Ok(Some((width, height, _))) => t!("Saved game cap: {width}x{height}.", width = width, height = height),
                        Ok(None) => t!("No cap saved.").to_owned(),
                        Err(()) => t!("Saved resolution is invalid.").to_owned(),
                    };
                    let status = managed_hint.as_deref().unwrap_or("");
                    f.actions.push(extensions::Action::Toast(format!("{explanation} {saved_description} {status}")));
                }
                let resolution_input = preference_key.filter(|_| resolution_block.is_none() && clean_input && !resolution_help)
                    .map(|key| key.with((mode, cfg.as_ref().map(|value| value.apply_resolution_to_internal))));
                let read_only_hint = resolution_block.map(|reason|
                    hint.map_or_else(|| reason.to_owned(), |hint| format!("{hint} · {reason}")));
                let status = read_only_hint.as_deref().or(hint);
                let mut resolution_end = resolution_rect.bottom();
                let resolution_hit = guarded_complete_property_row(ui, &mut bp.focus, resolution_id,
                    resolution_rect, clip, resolution_input, |ui, focus| {
                    if resolution_block.is_some() {
                        paint_readonly_property_preference(ui, focus, resolution_id, resolution_rect, clip,
                            read_help, |ui, focus| {
                                if compact {
                                    let (_, end) = general_fold::resolution(ui, focus, resolution_id, resolution_rect,
                                        clip, (&value, status, help_family), unit);
                                    resolution_end = end;
                                } else {
                                    paint_properties_card_dropdown(ui, focus, resolution_id, resolution_rect, clip,
                                        t!("Maximum game resolution"), None, &value, s);
                                }
                            });
                        false
                    } else if compact {
                        let (activated, end) = general_fold::resolution(ui, focus, resolution_id, resolution_rect,
                            clip, (&value, status, help_family), unit);
                        resolution_end = end;
                        activated
                    } else if odin_body {
                        paint_properties_card_dropdown(ui, focus, resolution_id,
                            resolution_rect, clip, t!("Maximum game resolution"), None, &value, s)
                    } else { primitives::sp_row_action(ui, focus, resolution_id,
                        resolution_rect, clip, t!("Maximum game resolution"), None, Some(&value), false, s).activated }
                });
                if !compact {
                    resolution_end = general_fold::resolution_note(ui, clip, resolution_rect, status, help_family, s);
                }
                if resolution_block.is_none() || read_help {
                    record_qa_focus_label(resolution_id, resolution_rect, clip, bp.focus.current == Some(resolution_id),
                        t!("Maximum game resolution"));
                }
                if resolution_hit && !resolution_help {
                    active_dropdown = Some(PropertiesDropdownKind::Resolution);
                    ui.ctx().request_repaint();
                }
                let resolution_extra = (resolution_end - resolution_rect.bottom()).max(0.0);
                if compact {
                    // Visual reflow only: the existing cap choice still uses resolution_rect.
                    compact_resolution_h = resolution_extra;
                    form.top += resolution_extra;
                    launch_form = form;
                }
                y += res_h + resolution_extra + if !compact && odin_body { card_gap } else { 0.0 };
                let internal_id = Id::unique(("bp-manage-resolution-internal", id));
                let int_h = if !compact && resolution_block.is_some() {
                    // Room for the disabled pill AND its short reason.
                    card_detail_h
                } else if !compact && odin_body { card_single_h } else { row_h };
                let internal_rect = if compact { form.rect(Band::Internal) } else {
                    Rect::from_min_size(pos2(left, y), vec2(width, int_h))
                };
                let internal_value = cfg.as_ref().map(|cfg| cfg.apply_resolution_to_internal);
                let internal_input = preference_key.filter(|_| resolution_block.is_none() && clean_input)
                    .map(|key| key.with((mode, internal_value)));
                let internal_act = guarded_complete_property_row(ui, &mut bp.focus, internal_id,
                    internal_rect, clip, internal_input, |ui, focus| {
                    if let Some(reason) = resolution_block {
                        paint_readonly_property_preference(ui, focus, internal_id, internal_rect, clip,
                            false, |ui, focus| {
                                if let Some(value) = internal_value {
                                    if compact {
                                        // A compact layout can lose authority without expanding its bands.
                                        let label = format!("{} · {reason}", t!("Apply to internal display"));
                                        general_fold::toggle(ui, focus, internal_id, internal_rect, clip, &label, value, s);
                                    } else {
                                        paint_properties_card_toggle(ui, focus, internal_id, internal_rect, clip,
                                            t!("Apply to internal display"), Some(reason), value, s);
                                    }
                                } else {
                                    paint_unknown_internal_display(ui, internal_rect, clip, reason, s);
                                }
                            });
                        false
                    } else {
                        internal_value.is_some_and(|value| paint_internal_display_toggle(
                            ui, focus, internal_id, internal_rect, clip, value, s, compact, odin_body))
                    }
                });
                if internal_act && language_write_ready
                    && let (Some(key), Some(cfg)) = (preference_key, cfg.as_ref())
                    && property_preference_key(bp, ui, id,
                        identity::viewer(&f.app.state).filter(|owner| Some(*owner) == dropdown_owner),
                        &f.app.state, has_inline_confirm) == Some(key)
                {
                    // No optimistic state and no physical-output operation.
                    commit_display_preference(ui, f, id, cfg,
                        DisplayPreferenceEdit::Internal(!cfg.apply_resolution_to_internal));
                }
                y += int_h + if !compact && odin_body { card_gap } else { 0.0 };
            }

            // Steam Cloud section.
            if secondary {
                y += 10.0 * s;
                y = paint::wrapped(
                    ui.painter(),
                    pos2(left, y),
                    if client::STANDALONE_ARM && !f.app.demo { t!("Moving and uninstalling use the default copy.") }
                        else { t!("Cloud management, moving and uninstalling use the default copy.") },
                    w::font(SpTypography::ACTIVITY_META * s),
                    SpPalette::GREYNEUTRAL_12,
                    width,
                    usize::MAX,
                )
                .bottom()
                    + 12.0 * s;
            }
            if (!secondary || (client::STANDALONE_ARM && !f.app.demo))
                && owned.as_ref().is_some_and(|o| o.cloud.is_some()) {
                if !compact {
                    if odin_body {
                        y += 14.0 * s;
                        y = paint_properties_subheading(ui, clip, left, y, width, t!("Steam Cloud"), card_sub_h, s);
                        let copy_h = 19.0 * s;
                        paint::line(
                            &ui.painter().with_clip_rect(clip),
                            pos2(left, y + copy_h * 0.5),
                            Align2::LEFT_CENTER,
                            t!("Cloud saves keep your progress consistent across devices."),
                            w::font(13.0 * s),
                            SpPalette::GREYNEUTRAL_11,
                            width,
                        );
                        y += copy_h + 5.0 * s;
                    } else {
                        y += 28.0 * s;
                        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, t!("Steam Cloud"),
                            w::font_semibold(SpTypography::FIELD_LABEL * s), SpPalette::FIELD_LABEL, width);
                        y += 28.0 * s;
                    }
                }

                if compact {
                    form.text(ui, clip, Band::CloudTitle, t!("Steam Cloud"), false, false);
                    form.text(ui, clip, Band::CloudCopy, t!("Cloud saves keep your progress consistent across devices."), true, false);
                }
                let live = (!f.app.demo || crate::demo::mock_cloud_active())
                    && crate::offline_ui::cloud_live(&f.app.state);
                let pending = f.app.state.cloud_pending.contains(&id);
                let global_on = f.app.prefs.cloud;
                let cloud_on = !snap.cloud_off;
                let frame = ui.ctx().cumulative_frame_nr();
                let scoped_copy = client::STANDALONE_ARM && !f.app.demo;
                let syncing = f.app.state.cloud_syncing.contains(&id);
                // A Properties visit/metadata retry is never consent to enumerate
                // or verify saves. File actions remain an explicit, separate surface.
                let file_controls = !steam_launcher || f.app.demo
                    || ui.ctx().data(|d| d.get_temp::<bool>(file_controls_key)).unwrap_or(false);
                let can_auto_check = (!steam_launcher || f.app.demo)
                    && global_on && cloud_on && live && !launch_pending && !op_busy && !running
                    && f.app.state.launching != Some(id) && f.app.state.restoring.is_none()
                    && !bp.direct_home_manage(id) && !syncing;
                let selection = installed.as_ref().filter(|_| live && scoped_copy && file_controls).and_then(|g|
                    client::CloudReportSource::capture(f.app.state.steam_id, f.app.state.launch_epoch, id, &g.install_dir));
                bp.manage.cloud_selection.select(selection, bp.page_since.to_bits(), frame);
                let activity = bp.manage.cloud_selection.activity(
                    &f.app.state, id, live && scoped_copy,
                    launch_pending || running || f.app.state.launching == Some(id) || f.app.state.restoring.is_some(),
                );
                let mut checking = false;
                if can_auto_check {
                    if !scoped_copy {
                        if let Some(g) = &installed && !bp.manage.cloud_checked && !f.app.state.cloud.contains_key(&id) {
                            bp.manage.cloud_checked = true;
                            checking = true;
                            if let Some(cmd) = f.app.state.cloud_recheck_command(id, g.install_dir.clone()) { f.app.client.send(cmd); }
                        }
                    } else {
                        checking = bp.manage.cloud_selection.start(&f.app.client, &f.app.state, frame, true);
                    }
                }
                checking |= bp.manage.cloud_selection.waiting(&f.app.state);
                let scoped = bp.manage.cloud_selection.report(&f.app.state).map(|(read, r)| (read, r.clone()));
                let report = if !scoped_copy { f.app.state.cloud.get(&id).cloned() }
                    else { scoped.as_ref().map(|(_, r)| r.clone()) };
                let unchanged = !scoped_copy || bp.manage.cloud_selection.ready(frame);
                let touch_scope = bp.manage.cloud_selection.touch_scope(scoped_copy, scoped.as_ref().map(|(read, _)| *read));
                let cloud_row_id = |tag| manage::cloud_properties_row_id(tag, id, touch_scope);

                let retry_failed = bp.manage.cloud_selection.failed_request(&f.app.state);
                if live && scoped_copy && ((bp.manage.cloud_selection.source().is_some() && !unchanged) || checking || activity.locks_actions()
                    || (can_auto_check && bp.manage.cloud_selection.waiting_for_busy_retry(&f.app.state))) {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                }
                let cloud_toggle_locked = general_cloud_switch_lock(syncing, activity);
                let can_edit_cloud = !syncing && !activity.locks_actions();
                let note = cloud_toggle_locked.or_else(|| (!compact && cloud_on && !global_on)
                    .then(|| t!("On (global sync off)")));
                let cloud_h = if !compact && odin_body {
                    if note.is_some() { card_detail_h } else { card_single_h }
                } else {
                    row_h
                };
                let cloud_tile = Rect::from_min_size(pos2(left, y), vec2(width, cloud_h));
                let cloud_rect = if compact { form.rect(Band::Cloud) } else { cloud_tile };
                let cloud_label = if compact { t!("Keep {game} saves in Steam Cloud", game = name.clone()) }
                    else { t!("Keep saves in sync with Steam Cloud").to_owned() };
                let cloud_layout = if compact { GeneralCloudSwitchLayout::Compact }
                    else if odin_body { GeneralCloudSwitchLayout::Odin } else { GeneralCloudSwitchLayout::Classic };
                let cloud_scope = can_edit_cloud.then(|| cloud_row_id("w41-cloud-toggle-lease").with((
                    f.app.state.steam_id, f.app.state.launch_epoch, bp.page_focus_epoch,
                    bp.page_since.to_bits(), ui.ctx().viewport_id(), cloud_on,
                )));
                let cloud_hit = paint_general_cloud_switch(ui, &mut bp.focus, cloud_id, cloud_rect, clip,
                    &cloud_label, note, cloud_on, cloud_layout, if compact { unit } else { s }, cloud_scope);
                record_qa_focus_label(cloud_id, cloud_rect, clip,
                    can_edit_cloud && bp.focus.exists(cloud_id) && bp.focus.current == Some(cloud_id), &cloud_label);
                // Keep the existing write path and final activity guard.
                if cloud_hit && !activity.locks_actions() && !syncing {
                    with_library(f.app, f.actions, |lib, cx| {
                        lib.set_game_cloud(cx, id, !cloud_on)
                    });
                }
                y += cloud_h + if !compact && odin_body { card_gap } else { 0.0 };

                // The only cold metadata operation is one path-free quota RPC.
                // A later visit/switch/retry cannot consume an earlier completion.
                // Sync preferences gate file work, not this path-free
                // metadata read. The official disabled switch still has quota.
                let quota_allowed = verified && !f.app.demo && live
                    && !cloud_hit && !pending && !syncing && !launch_pending && !op_busy && !running
                    && !activity.locks_actions() && f.app.state.launching != Some(id)
                    && f.app.state.restoring.is_none() && property_view_clear(bp, ui, id, has_inline_confirm);
                if quota_allowed {
                    if let Some(ticket) = f.app.state.begin_properties_quota(id, quota_visit, false) {
                        ui.ctx().data_mut(|d| d.remove::<bool>(quota_key));
                        if !f.app.client.try_read_properties_quota(ticket.clone()) {
                            f.app.state.properties_quota_send_failed(&ticket);
                        }
                    }
                } else {
                    f.app.state.retire_properties_quota();
                    ui.ctx().data_mut(|d| d.remove::<bool>(quota_key));
                }
                let quota = f.app.state.properties_quota_read_status(id, quota_visit);
                quota_layout_key = properties_quota_layout_key(quota_key, quota);
                // A new displayed status cannot inherit a confirmation or an
                // old pointer release, even if both states have a Retry row.
                let shown_key = quota_key.with("quota-shown-status");
                ui.ctx().data_mut(|d| {
                    if d.get_temp::<Id>(shown_key) != Some(quota_layout_key) {
                        d.remove::<bool>(quota_key);
                        d.insert_temp(shown_key, quota_layout_key);
                    }
                });
                let cloud_locked = !unchanged || checking || activity.locks_actions()
                    || !live
                    || launch_pending
                    || syncing
                    || op_busy
                    || running
                    || f.app.state.launching == Some(id)
                    || f.app.state.restoring.is_some();
                let cloud_locked_msg = || {
                    if let Some(reason) = activity.message().filter(|_| activity.locks_actions()) {
                        reason
                    } else if running {
                        t!("Close the game first.")
                    } else if checking || syncing {
                        t!("Syncing…")
                    } else if !live {
                        t!("Go online to sync Steam Cloud saves.")
                    } else {
                        manage::busy_message()
                    }
                };
                let wall_now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let displayed=crate::builtin::library::Library::current_cloud_property_report(
                    &f.app.state,id,report.as_ref());
                let notice = crate::builtin::library::Library::cloud_property_notice(
                    live,checking || syncing,pending,displayed,wall_now)
                    .or_else(|| activity.message().map(str::to_owned));
                let summary = if let Some(reason) = activity.message().filter(|_| activity.locks_actions()) {
                    reason.to_owned()
                } else if live && file_controls && installed.is_some() && scoped_copy && bp.manage.cloud_selection.source().is_none() {
                    t!("The selected game installation is unavailable.").to_string()
                } else if retry_failed {
                    if cloud_locked {
                        cloud_locked_msg().to_string()
                    } else if compact {
                        t!("Cloud not verified. Retry in More options.").to_string()
                    } else {
                        t!("Not verified").to_string()
                    }
                } else if let Some(msg) = notice {
                    msg
                } else if !global_on {
                    t!("Automatic Steam Cloud sync is off in Settings.").to_string()
                } else if let Some(r) = displayed {
                    crate::builtin::library::Library::cloud_property_summary(r,wall_now)
                } else {
                    t!("Not verified").to_string()
                };
                // No selected installed game is not necessarily a known empty
                // disk: an incomplete scan or multiple copies stays unknown.
                let install_absent = installed.is_none();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let install_absent = install_absent && f.app.local.incomplete_scans.is_empty()
                    && !f.app.local.installations.iter().any(|g| g.app_id == id);
                let summary = if install_absent {
                    format!("{} · {summary}",t!("Not installed"))
                } else { summary };
                let quota_retry = quota_key.with("retry");
                let mut retry_present = false;
                if let Some(status) = quota {
                    let base = if compact { form.rect(Band::Quota) }
                        else { Rect::from_min_size(pos2(left, y), vec2(width, 22.0 * s)) };
                    let job = properties_quota_caption_job(status, s);
                    // Measure against the actual wrapped quota width, including
                    // the compact non-installed label. Long passive short reasons
                    // may reflow too, never clipping into Launch Options.
                    let label_w = if compact && install_absent { (base.width()*0.32).max(0.0) } else { 0.0 };
                    let inset = if label_w > 0.0 { label_w + 6.0*s } else { 0.0 };
                    let p = ui.painter();
                    let wrapped_h = properties_quota_caption_galley(p, job.clone(),
                        (base.width() - inset).max(1.0), true).size().y + 4.0*s;
                    let (rect, mut info, button) = if status.can_retry() {
                        let info_width = inset
                            + properties_quota_caption_galley(p, job.clone(), f32::INFINITY, false).size().x;
                        let button_width = [t!("Retry"), t!("Confirm")].into_iter().map(|label|
                            paint::text_width(p, label, w::font_bold(SpTypography::FIELD_LABEL * s)))
                            .fold(0.0_f32, f32::max);
                        let row = general_fold::quota_retry_row(base, row_h, info_width, wrapped_h, button_width, s);
                        (row.rect, row.info, row.button)
                    } else {
                        let rect = general_fold::quota_passive_row(base, wrapped_h);
                        (rect, rect, None)
                    };
                    if compact {
                        launch_form = form.after_quota(rect);
                        compact_extra_h = (launch_form.top - form.top).max(0.0);
                    } else {
                        y += rect.height();
                    }
                    if label_w > 0.0 {
                        // Account usage says nothing about local saved files.
                        let label = Rect::from_min_size(info.min,vec2(label_w.min(info.width()),info.height()));
                        let visible=label.intersect(clip);
                        if visible.is_positive() {
                            paint::line(&ui.painter().with_clip_rect(visible),label.left_center(),
                                Align2::LEFT_CENTER,t!("Not installed"),w::font(13.0*s),
                                SpPalette::GREYNEUTRAL_11,label.width());
                        }
                        info.min.x=(info.min.x+inset).min(info.max.x);
                    }
                    paint_properties_cloud_quota(ui, info, clip, job, true);
                    if status == client::cloud::PropertiesQuotaReadStatus::Pending {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
                    }
                    if quota_allowed && let Some(button) = button {
                        retry_present = true;
                        let confirm = ui.ctx().data(|d| d.get_temp::<bool>(quota_key)).unwrap_or(false);
                        let label = if confirm { t!("Confirm") } else { t!("Retry") };
                        if paint_properties_quota_retry(ui, &mut bp.focus, quota_retry, button, clip,
                            quota_layout_key.with(confirm), label, s) {
                            ui.ctx().data_mut(|d| d.insert_temp(quota_key, !confirm));
                            if confirm && let Some(ticket) = f.app.state.begin_properties_quota(id, quota_visit, true)
                                && !f.app.client.try_read_properties_quota(ticket.clone()) {
                                f.app.state.properties_quota_send_failed(&ticket);
                            }
                            ui.ctx().request_repaint();
                        }
                    }
                }
                if !retry_present && bp.focus.current == Some(quota_retry) {
                    // Do not deliver the press that outlived a lost Retry target
                    // to the reflowed launch or cloud file actions.
                    bp.focus.take_press();
                    bp.focus.current = Some(GamePropertiesTab::General.id());
                    ui.ctx().data_mut(|d| d.remove::<bool>(quota_key));
                    ui.ctx().request_repaint();
                }
                if !compact {
                    if odin_body {
                        paint_properties_card_info(
                            ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                            clip, t!("Steam Cloud"), &summary, s,
                        );
                        y += card_single_h + card_gap;
                    } else {
                        primitives::sp_row_info(
                            ui.painter(),
                            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                            t!("Steam Cloud"),
                            &summary,
                            s,
                        );
                        y += row_h;
                    }
                }

                if compact && quota.is_none() {
                    form.text(ui, clip, Band::Quota, &summary, true, true);
                }
                if !compact && installed.is_some() && !file_controls {
                    // Non-calibrated layouts have no fold disclosure. Deliberately
                    // opening file tools preserves manual Refresh/Sync and backup
                    // as before, but cold quota painting never scans an install.
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    y += row_h;
                    let action = file_controls_key.with("open");
                    let scope = property_view_clear(bp, ui, id, has_inline_confirm).then_some(action);
                    if guarded_complete_property_row(ui, &mut bp.focus, action, r, clip, scope, |ui,focus|
                        primitives::sp_row_action(ui, focus, action, r, clip, t!("More options"),
                            Some(t!("Refresh cloud files")), None, false, s).activated) {
                        ui.ctx().data_mut(|d| d.insert_temp(file_controls_key, true));
                        ui.ctx().request_repaint();
                    }
                }
                if !compact && file_controls && let Some(g) = &installed {
                    let refresh_id = cloud_row_id("bp-manage-cloud-check");
                    let refresh_label = if retry_failed { t!("Retry cloud verification") } else { t!("Refresh cloud files") };
                    let refresh_button = if retry_failed { t!("Retry") } else { t!("Refresh") };
                    let focus_key = file_controls_key.with("focus-refresh");
                    let opened = ui.ctx().data(|d| d.get_temp::<u64>(focus_key));
                    // A newly captured copy requires one stable frame. Restore
                    // navigation, not activation, when that exact target settles.
                    if !cloud_locked && unfold_from == cloud_id
                        && (unfold_on_down || opened.is_some_and(|n| n.checked_add(1) == Some(frame)))
                        && property_view_clear(bp, ui, id, has_inline_confirm) {
                        ui.ctx().data_mut(|d| d.remove::<u64>(focus_key));
                        bp.focus.redirect_direction(refresh_id);
                        bp.focus.take_press();
                    }
                    let refresh_act = if cloud_locked {
                        let h = if odin_body { card_detail_h } else { row_h };
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
                        y += h + if odin_body { card_gap } else { 0.0 };
                        paint_locked_property(ui, &mut bp.focus, refresh_id, r, clip,
                            refresh_label, cloud_locked_msg(), odin_body, s);
                        false
                    } else if odin_body {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                        y += card_detail_h + card_gap;
                        paint_properties_card_action(
                            ui, &mut bp.focus, refresh_id, r, clip,
                            refresh_label, None, Some(refresh_button), false, s,
                        )
                    } else {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                        y += row_h;
                        let hit = primitives::sp_row_action(
                            ui, &mut bp.focus, refresh_id, r, clip,
                            refresh_label, None,
                            if retry_failed { Some(refresh_button) } else { None }, false, s,
                        );
                        record_qa_focus_label(refresh_id, r, clip, hit.focused, refresh_label);
                        hit.activated
                    };
                    if refresh_act {
                        if cloud_locked {
                            manage::notify_locked(bp, f, cloud_locked_msg());
                        } else if !scoped_copy {
                            if let Some(cmd) = f.app.state.cloud_recheck_command(id, g.install_dir.clone()) { f.app.client.send(cmd); }
                        } else {
                            bp.manage.cloud_selection.start(&f.app.client, &f.app.state, frame, false);
                        }
                    }

                    let cloud_locked = cloud_locked || refresh_act;
                    let sync_label = if syncing {
                        t!("Syncing…")
                    } else if running {
                        t!("Close the game first.")
                    } else {
                        t!("Sync now")
                    };
                    let sync_act = if secondary {
                        false
                    } else if cloud_locked {
                        let h = if odin_body { card_detail_h } else { row_h };
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
                        y += h + if odin_body { card_gap } else { 0.0 };
                        paint_locked_property(ui, &mut bp.focus, cloud_row_id("bp-manage-cloud-sync"),
                            r, clip, t!("Sync now"), cloud_locked_msg(), odin_body, s);
                        false
                    } else if odin_body {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                        y += card_detail_h + card_gap;
                        paint_properties_card_action(
                            ui, &mut bp.focus, cloud_row_id("bp-manage-cloud-sync"), r, clip,
                            sync_label, None, Some(sync_label), false, s,
                        )
                    } else {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                        y += row_h;
                        let sync_id = cloud_row_id("bp-manage-cloud-sync");
                        let hit = primitives::sp_row_action(
                            ui, &mut bp.focus, sync_id, r, clip,
                            sync_label, None, None, false, s,
                        );
                        record_qa_focus_label(sync_id, r, clip, hit.focused, sync_label);
                        hit.activated
                    };
                    if sync_act {
                        if cloud_locked {
                            manage::notify_locked(bp, f, cloud_locked_msg());
                        } else {
                            if !scoped_copy {
                                f.app.client.send(Command::CloudSync {
                                    app_id: id,
                                    install_dir: g.install_dir.clone(),
                                    mode: client::cloud::Mode::Sync,
                                    keep_local: vec![],
                                    keep_cloud: vec![],
                                    then_launch: None,
                                });
                            } else if bp.manage.cloud_selection.request_manual_sync(&f.app.client, &f.app.state, frame) {
                                ui.ctx().request_repaint();
                            } else {
                                manage::notify_locked(bp, f, t!("The selected game installation is unavailable."));
                            }
                        }
                    }

                    // Retain the actual same-frame Review admission for the later rollback gate.
                    let conflict_act = if let Some(rep) = report
                        .as_ref()
                        .filter(|r| !r.conflicts.is_empty() && r.errors.is_empty() && r.review.is_some())
                    {
                        let drive = super::super::cloud_conflict::DriveLocation::for_install(
                            f.app,
                            &g.install_dir,
                        );
                        let conflict_sub = if rep.conflicts.len() == 1 {
                            format!(
                                "{} · {}",
                                t!("1 conflicting file · Review before syncing"),
                                drive.label()
                            )
                        } else {
                            format!(
                                "{} · {}",
                                t!(
                                    "{n} conflicting files · Review before syncing",
                                    n = rep.conflicts.len()
                                ),
                                drive.label()
                            )
                        };
                        let conflict_act = if cloud_locked || sync_act {
                            let h = if odin_body { card_detail_h } else { row_h + 12.0 * s };
                            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
                            y += h + if odin_body { card_gap } else { 0.0 };
                            paint_locked_property(ui, &mut bp.focus, cloud_row_id("bp-manage-cloud-review"),
                                r, clip, t!("Review conflict"), cloud_locked_msg(), odin_body, s);
                            false
                        } else if odin_body {
                            let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                            y += card_detail_h + card_gap;
                            paint_properties_card_action(
                                ui, &mut bp.focus, cloud_row_id("bp-manage-cloud-review"), r, clip,
                                t!("Review conflict"), Some(&conflict_sub), Some(t!("Review")), false, s,
                            )
                        } else {
                            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h + 12.0 * s));
                            y += row_h + 12.0 * s;
                            primitives::sp_row_action(
                                ui, &mut bp.focus, cloud_row_id("bp-manage-cloud-review"), r, clip,
                                t!("Review conflict"), Some(&conflict_sub), None, false, s,
                            ).activated
                        };
                        if conflict_act {
                            if cloud_locked {
                                manage::notify_locked(bp, f, cloud_locked_msg());
                            } else {
                                if !scoped_copy {
                                    bp.cloud_conflict.open_manual(f.app.state.steam_id, id, g.install_dir.clone(), rep.clone(), drive, frame);
                                } else if let Some((source, (read, _))) = bp.manage.cloud_selection.source().cloned().zip(scoped.as_ref()) {
                                    bp.cloud_conflict.open_manual_scoped(&f.app.state, source, *read, rep, drive, bp.page_since.to_bits(), frame);
                                }
                                ui.ctx().request_repaint();
                            }
                        }
                        conflict_act
                    } else { false };

                    if !secondary && let Some(receipt) =
                        client::cloud::latest_backup(id, f.app.state.steam_id)
                    {
                        let rollback_act = if cloud_locked || sync_act || conflict_act {
                            let h = if odin_body { card_detail_h } else { row_h };
                            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
                            y += h + if odin_body { card_gap } else { 0.0 };
                            paint_locked_property(ui, &mut bp.focus, cloud_row_id("bp-manage-cloud-rollback"),
                                r, clip, t!("Restore last rollback backup"), cloud_locked_msg(), odin_body, s);
                            false
                        } else if odin_body {
                            let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                            y += card_detail_h + card_gap;
                            paint_properties_card_action(
                                ui, &mut bp.focus, cloud_row_id("bp-manage-cloud-rollback"), r, clip,
                                t!("Restore last rollback backup"), None, Some(t!("Restore")), false, s,
                            )
                        } else {
                            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                            y += row_h;
                            primitives::sp_row_action(
                                ui, &mut bp.focus, cloud_row_id("bp-manage-cloud-rollback"), r, clip,
                                t!("Restore last rollback backup"), None, None, false, s,
                            ).activated
                        };
                        if rollback_act {
                            if cloud_locked {
                                manage::notify_locked(bp, f, cloud_locked_msg());
                            } else {
                                match client::cloud::restore_from_backup(&receipt) {
                                    Ok(outcome) => {
                                        f.actions.push(extensions::Action::Toast(
                                            t!(
                                                "Restored {n} local save files from rollback backup.",
                                                n = outcome.restored_files
                                            ),
                                        ));
                                        ui.ctx().request_repaint();
                                    }
                                    Err(err) => {
                                        f.actions.push(extensions::Action::Toast(t!(
                                            "Could not restore rollback backup: {err}",
                                            err = err
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !compact && let Some(inst_lang) = installed_language.as_deref() {
                if odin_body {
                    paint_properties_card_info(
                        ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                        clip, t!("Installed"), game_language::label(inst_lang), s,
                    );
                    y += card_single_h + card_gap;
                } else {
                    primitives::sp_row_info(
                        ui.painter(),
                        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                        t!("Installed"),
                        game_language::label(inst_lang),
                        s,
                    );
                    y += row_h;
                }
            }

            // Steam Family & ARM64 Local Collections.
            if (!compact || scoped_family_panel_open) && !f.app.demo
                && let Some(scope) = &family_scope
            {
                let family_deadline = identity::family_display_deadline(&f.app.state, id);
                let fam_key = (scope.owner, id);
                let fam_row = Id::unique(("family-source", fam_key));
                if family_handoff {
                    bp.focus.take_press();
                    bp.focus.redirect_direction(fam_row);
                }
                let mut fam_open = scoped_family_panel_open;
                let can_select = client::STANDALONE_ARM && f.app.state.online();
                let row_status = if fam_open {
                    t!("Close").to_string()
                } else if let Some(conflict) = identity::conflict_notice(&f.app.state, id) {
                    conflict.title
                } else if let Some(badge) = identity::borrowed_badge(&f.app.state, id) {
                    badge.pill
                } else if can_select {
                    t!("View copies").to_string()
                } else {
                    t!("Read only").to_string()
                };
                y += 10.0 * s;
                let fam_rect = Rect::from_min_size(pos2(left, y),
                    vec2(width, if odin_body { card_detail_h } else { row_h }));
                let fam_act = if odin_body {
                    let r = fam_rect;
                    y += card_detail_h + card_gap;
                    paint_properties_card_action(
                        ui, &mut bp.focus, fam_row, r, clip,
                        t!("Steam Family"), None, Some(&row_status), false, s,
                    )
                } else {
                    let r = fam_rect;
                    y += row_h;
                    primitives::sp_row_action(
                        ui, &mut bp.focus, fam_row, r, clip,
                        t!("Steam Family"), None, Some(&row_status), false, s,
                    ).activated
                };
                if fam_act {
                    fam_open = !fam_open;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    bp.set_family_copy_panel(ui.ctx(), &f.app.state, fam_key, fam_open);
                    ui.ctx().data_mut(|d| {
                        if fam_open { d.insert_temp(family_panel_key(), scope.clone()); }
                        else { d.remove::<FamilyPanelScope>(family_panel_key()); }
                    });
                }
                if fam_open {
                    let note = identity::family_note(&f.app.state, id);
                    let note_rect = paint::wrapped(
                        ui.painter(),
                        pos2(left, y + 6.0 * s),
                        &note,
                        w::font(SpTypography::ACTIVITY_META * s),
                        SpPalette::GREYNEUTRAL_12,
                        width,
                        usize::MAX,
                    );
                    y = note_rect.bottom() + 12.0 * s;
                    if note_rect.intersect(clip).is_positive() {
                        identity::request_family_display_at(ui.ctx(), family_deadline);
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    manage::family_copy_show(bp, ui, f, fam_key, &mut y, left, width);
                } else if fam_rect.intersect(clip).is_positive() {
                    identity::request_family_display_at(ui.ctx(), family_deadline);
                }
            }

            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !compact && !f.app.demo && f.app.state.steam_id != 0 {
                let owner = f.app.state.steam_id;
                let groups_act = if odin_body {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                    y += card_detail_h + card_gap;
                    paint_properties_card_action(
                        ui, &mut bp.focus, Id::unique(("local-groups", owner, id)), r, clip,
                        t!("Local collections"), None,
                        Some(if snap.hidden { t!("Hidden") } else { t!("Visible") }), false, s,
                    )
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    y += row_h;
                    primitives::sp_row_action(
                        ui, &mut bp.focus, Id::unique(("local-groups", owner, id)), r, clip,
                        t!("Local collections"), None,
                        Some(if snap.hidden { t!("Hidden") } else { t!("Visible") }), false, s,
                    ).activated
                };
                if groups_act {
                    bp.open(Page::LocalCollections(owner, id), f.now);
                }
            }


            if !compact {
                // Keep Aurora-specific options reachable without putting them ahead
                // of the official overlay / language / cloud controls.
                y += 14.0 * s;
                if odin_body {
                    y = paint_properties_subheading(ui, clip, left, y, width, t!("Options"), card_sub_h, s);
                } else {
                    let extra = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                    primitives::sp_section_header(ui.painter(), extra, t!("Options"), s);
                    y = extra.bottom() + 4.0 * s;
                }

                let fav_id = Id::unique(("bp-manage-fav", id));
                let fav_act = if odin_body {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, card_single_h));
                    y += card_single_h + card_gap;
                    paint_properties_card_toggle(ui, &mut bp.focus, fav_id, r, clip, t!("Favorite"), None, snap.favorite, s)
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    y += row_h;
                    primitives::sp_row_toggle(ui, &mut bp.focus, fav_id, r, clip, t!("Favorite"), None, snap.favorite, s).activated
                };
                if fav_act {
                    with_library(f.app, f.actions, |lib, cx| lib.toggle_favorite(cx, id));
                    bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
                }
            }

            // Launch options row (supports active OSK draft).
            let edit_id = Id::unique(("bp-launch-options", id));
            if !compact && odin_body {
                y += 14.0 * s;
                y = paint_properties_subheading(ui, clip, left, y, width, t!("Launch options"), card_sub_h, s);
                let copy_h = 19.0 * s;
                paint::line(
                    &ui.painter().with_clip_rect(clip),
                    pos2(left, y + copy_h * 0.5),
                    Align2::LEFT_CENTER,
                    t!("Advanced users may enter their launch options here."),
                    w::font(13.0 * s),
                    SpPalette::GREYNEUTRAL_11,
                    width,
                );
                y += copy_h + 6.0 * s;
            }
            let edit_h = if !compact && odin_body { (40.0 * s).max(hit_floor) } else { row_h };
            let edit_rect = if compact {
                launch_form.text(ui, clip, Band::LaunchTitle, t!("Launch options"), false, false);
                launch_form.text(ui, clip, Band::LaunchCopy, t!("Advanced users may enter their launch options here."), true, false);
                launch_form.rect(Band::Launch)
            } else { Rect::from_min_size(pos2(left, y), vec2(width, edit_h)) };
            let current_opts = with_library(f.app, f.actions, |lib, _| {
                lib.game_launch_options(id).to_owned()
            })
            .unwrap_or_default();
            let editing = bp.manage.launch.is_some();
            let val_preview = if editing {
                None
            } else if current_opts.is_empty() {
                Some(t!("Keyboard"))
            } else {
                Some(current_opts.as_str())
            };
            let draw_launch = |ui: &mut Ui, focus: &mut Focus| {
                if compact || odin_body {
                    general_fold::launch(ui, focus, edit_id, edit_rect, clip, &current_opts, editing,
                        if compact { unit } else { s })
                } else {
                    primitives::sp_row_action(ui, focus, edit_id, edit_rect, clip,
                        if editing { "" } else { t!("Launch options") },
                        None, val_preview, false, s).activated
                }
            };
            let edit_hit = if editing {
                draw_launch(ui, &mut bp.focus)
            } else {
                // Reflow can shift a stable Launch widget under a held finger
                // in either fold. A new press must belong to the current
                // complete geometry and quota state. The OSK draft is unchanged.
                let scope = Some(quota_layout_key.with(("launch", compact, odin_body)));
                guarded_complete_property_row(ui, &mut bp.focus, edit_id, edit_rect, clip, scope, draw_launch)
            };
            if let Some(draft) = &bp.manage.launch {
                bp.osk.field_rect = Some(edit_rect);
                let inner = Rect::from_min_max(
                    pos2(edit_rect.left() + 14.0 * s, edit_rect.top() + 6.0 * s),
                    pos2(edit_rect.right() - 14.0 * s, edit_rect.bottom() - 6.0 * s),
                );
                osk::paint_single_line_field(
                    ui.painter(),
                    inner,
                    &draft.text,
                    t!("Launch options"),
                    w::font_semibold(18.0 * s),
                    &f.t,
                    f.now,
                    true,
                    bp.osk.caret,
                    bp.osk.selected_all,
                );
            } else if edit_hit {
                if compact { ui.ctx().data_mut(|d| d.insert_temp(edit_key, true)); }
                bp.osk.reset_focus();
                bp.osk.sync_target(edit_id, &current_opts);
                bp.manage.launch = Some(manage::LaunchEdit::new(
                    id,
                    f.app.state.steam_id,
                    current_opts,
                ));
                ui.ctx().request_repaint();
            }
            y += edit_h;

            if !compact && let Some(scope) = perf_scope
                && property_view_clear(bp, ui, id, has_inline_confirm)
            {
                // The local saved profile is not an official game category or live telemetry.
                // Only read the store when the owner opens this diagnostic, never on entry.
                let key = Id::new(("properties-show-saved-profile", scope));
                let mut open = ui.ctx().data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
                let rect = Rect::from_min_size(pos2(left, y + 6.0 * s), vec2(width, row_h));
                if paint_properties_card_action(ui, &mut bp.focus, key, rect, clip,
                    t!("Performance profile"), Some(t!("Read-only")), None, false, s)
                {
                    open = !open;
                    ui.ctx().data_mut(|d| d.insert_temp(key, open));
                }
                y = rect.bottom();
                if open {
                    drawn.performance = true;
                    let readout = property_performance(f, ui.ctx(), scope);
                    y = paint_property_performance_inner(&ui.painter().with_clip_rect(clip),
                        Rect::from_min_size(pos2(left, y), vec2(width, row_h)), readout, s, odin_body);
                }
            }

            if !compact && let Some(notice) = remote_play::game_notice(
                owned.as_ref().map_or(&[], |a| a.categories.as_slice()),
            ) {
                y += 8.0 * s;
                y = paint::wrapped(
                    ui.painter(),
                    pos2(left, y),
                    notice,
                    w::font(SpTypography::ACTIVITY_META * s),
                    SpPalette::GREYNEUTRAL_12,
                    width,
                    usize::MAX,
                )
                .bottom()
                    + 12.0 * s;
            }

            // The native General heading is not a desktop-specific options
            // control. Keep the same real expansion/close action after the
            // actual body, including its scroll extent and focus identity.
            if calibrated && bp.manage.launch.is_none() {
                let bottom = if compact { launch_form.rect(Band::Launch).bottom() } else { y };
                let advanced_h = (32.0 * unit).max(paint::MIN_HIT_TARGET_PX);
                let heading = Rect::from_min_size(pos2(left, bottom + 10.0 * unit), vec2(width, advanced_h));
                let button = general_fold::advanced_rect(heading, unit);
                let scope = live_properties_dropdown_scope(bp, ui, id, properties_owner, has_inline_confirm);
                let activated = guarded_complete_property_row(
                    ui, &mut bp.focus, advanced_key, button, clip,
                    scope.map(|_| expansion_key.with((expanded, quota_layout_key))),
                    |ui, focus| general_fold::advanced(ui, focus, clip, button, advanced_key, expanded, unit),
                );
                let opened = if activated { !expanded } else { expanded };
                let back_key = general_fold_back_key(ui.ctx().viewport_id());
                let previous = ui.ctx().data(|d| d.get_temp::<GeneralFoldBack>(back_key));
                let opener = if activated && !expanded {
                    Some(advanced_key)
                } else if unfold_on_down {
                    Some(unfold_from)
                } else {
                    previous.filter(|back| back.expansion == expansion_key).map(|back| back.origin.opener)
                };
                let back = if opened && let (Some(scope), Some(opener)) = (scope, opener) {
                    let origin = PropertiesPickerReturn::capture(bp, ui.ctx(), scope, f.app.state.launch_epoch, opener);
                    Some(GeneralFoldBack { origin, expansion: expansion_key, file_controls: file_controls_key })
                } else { None };
                ui.ctx().data_mut(|d| {
                    if let Some(back) = back { d.insert_temp(back_key, back); }
                    else { d.remove::<GeneralFoldBack>(back_key); }
                    if activated {
                        d.insert_temp(expansion_key, opened);
                        d.insert_temp(file_controls_key, opened);
                        d.remove::<u64>(file_controls_key.with("focus-refresh"));
                    }
                });
                if activated {
                    bp.focus.take_press();
                    bp.focus.redirect_direction(overlay_id);
                    ui.ctx().request_repaint();
                }
                if complete_row_clip(button, clip) {
                    record_qa_focus_label(advanced_key, button, clip,
                        bp.focus.current == Some(advanced_key), if expanded { t!("General") } else { t!("More options") });
                }
                if compact {
                    compact_extra_h = (heading.bottom() + 12.0 * unit - (form.top + form.height())).max(0.0);
                } else { y = heading.bottom() + 12.0 * unit; }
            }
        }
        GamePropertiesTab::Compatibility => {
            // Official `SteamGameMode` Compatibility tab (`tb1d2.properties.compatibility.png`):
            // render ONLY the 2-row `Steam Play` section (`#AppProperties_Compat_SelectTool`
            // displaying human-readable `display_name` + `#Settings_SteamPlay_ShowAll` toggle).
            // Aurora-specific diagnostic/preview/guest-layer blocks live strictly under `AuroraDefault`.
            let opener = Id::unique(("bp-manage-compat-tool", id));
            #[cfg(target_os = "linux")]
            {
                // The filter belongs to the local preferences, not to this
                // game's visit/sheet. An unknown scope never borrows its value.
                let show_all = compat_scope.as_ref().and_then(|_| f.app.compatibility_show_all());
                #[cfg(test)]
                let show_all = show_all.or_else(|| compat_scope.as_ref().and_then(|_|
                    f.app.properties_compatibility_fixture_show_all()));
                let selection = owned.as_ref().zip(compat_scope.as_ref()).map(|(app, scope)| {
                    cached_steam_compat_selection(ui, bp, scope, installed.as_ref(), app)
                });
                let summary = selection.as_ref().map(|(saved, _)| saved.as_str()).filter(|s|
                    compat_block.is_none() || *s != t!("Unavailable"));
                let inherited_note = selection.as_ref().and_then(|(_, inherited)| *inherited);
                let unavailable = if inherited_note.is_none() && compat_block.is_none()
                    && (show_all == Some(true) || summary == Some(t!("Unavailable")))
                {
                    owned.as_ref().zip(compat_scope.as_ref()).and_then(|(app, scope)| {
                        // The incompatible/stale names are a reason on the
                        // real field, not picker rows that could activate.
                        manage::gap5_unavailable_tool_rows(bp, scope.owner, id, installed.as_ref(),
                            app, show_all.unwrap_or(false)).into_iter().next()
                    })
                } else { None };
                let blocked_note = inherited_note.zip(compat_block)
                    .map(|(inherited, block)| format!("{inherited} · {block}"));
                let (next_y, outcome) = paint_steam_play_compatibility_rows(
                    ui,
                    &mut bp.focus,
                    clip,
                    left,
                    y,
                    width,
                    opener,
                    all_key,
                    summary,
                    inherited_note.or(unavailable.as_deref()),
                    blocked_note.as_deref().or(compat_block),
                    false,
                    show_all,
                    odin_body,
                    row_h,
                    (card_single_h, card_detail_h, card_sub_h, card_gap),
                    s,
                );
                y = next_y;
                if outcome.open_tool_picker
                    && compat_input_ready
                    && let Some(scope) = live_properties_dropdown_scope(bp, ui, id, dropdown_owner, has_inline_confirm)
                    && let Some(app) = owned.as_ref()
                {
                    refresh_steam_compat_display(ui, bp, f.app.state.steam_id, id);
                    let mut sheet = manage::gap5_tool_choices(
                        bp, f.app.state.steam_id, id, installed.as_ref(), app, show_all.unwrap_or(false),
                    );
                    sheet.properties_generation = compat_visit.generation;
                    let back = PropertiesPickerReturn::capture(bp, ui.ctx(), scope, f.app.state.launch_epoch, opener);
                    ui.ctx().data_mut(|d| d.insert_temp(compat_back_key, back));
                    bp.manage.gap5_tools = Some(sheet);
                    ui.ctx().request_repaint();
                }
                if outcome.toggled_show_all && compat_input_ready && let Some(show_all) = show_all {
                    if f.app.commit_compatibility_show_all(show_all).is_err() {
                        f.actions.push(extensions::Action::Toast(
                            t!("Could not save settings.").into(),
                        ));
                    }
                    ui.ctx().request_repaint();
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                let (next_y, outcome) = paint_steam_play_compatibility_rows(
                    ui,
                    &mut bp.focus,
                    clip,
                    left,
                    y,
                    width,
                    opener,
                    all_key,
                    None,
                    None,
                    compat_block.or(Some(t!("Unavailable"))),
                    compat_block.is_none(),
                    None,
                    odin_body,
                    row_h,
                    (card_single_h, card_detail_h, card_sub_h, card_gap),
                    s,
                );
                y = next_y;
                // This platform provides read-only navigation; there is no tool
                // picker or preference writer behind either status row.
                debug_assert_eq!(outcome, SteamPlayCompatOutcome::default());
            }
        }
        GamePropertiesTab::Updates => {
            let auto_mode = auto_update_review.unwrap_or(u8::MAX);
            let background_mode = normalize_update_policy(snap.background);
            let (global_auto, hard_gate) = if auto_update_review.is_some() && has_manage_snapshot {
                let inherited = dropdown_owner.and_then(|owner| with_library(f.app, f.actions, |lib, cx|
                    (lib.game_auto_update_review(cx.state, owner, id) == auto_update_review)
                        .then(|| lib.global_update_default_review().automatic)).flatten());
                let flags = f.app.shared_flags();
                let gate = flags.lock().ok().map(|f| f.auto_updates);
                (inherited, gate)
            } else {
                (None, None)
            };
            let global_background = if background_mode == 0 && has_manage_snapshot {
                property_global_background_downloads(f)
            } else {
                None
            };
            // Inheritance displays the actual persisted global default. Only
            // the independent hard gate can describe an automatic policy as paused.
            let (auto_label, auto_source) = property_auto_update_label(auto_mode, global_auto, hard_gate);
            let (background_label, background_source) = property_update_policy_label(
                background_mode, global_background, t!("Allow downloads while playing"),
                t!("Pause background downloads while playing"), manage::background_dl_label,
            );
            let auto_id = Id::unique(("bp-manage-auto-upd", id));
            let background_id = Id::unique(("bp-manage-bg-dl", id));
            let policy_block = if !has_manage_snapshot || dropdown_owner.is_none() || auto_update_review.is_none() {
                Some(t!("Unavailable"))
            } else if !language_write_ready {
                Some(t!("Busy"))
            } else {
                None
            };
            bp.preferred = Some(auto_id);
            if let Some(reason) = policy_block {
                let height = if odin_body { card_detail_h } else { row_h };
                for (target, title, actual) in [
                    (auto_id, t!("Automatic updates"), auto_label),
                    (background_id, t!("Background downloads"), background_label),
                ] {
                    let value = if has_manage_snapshot { format!("{actual} · {reason}") } else { reason.to_owned() };
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, height));
                    paint_locked_property(ui, &mut bp.focus, target, r, clip, title, &value, odin_body, s);
                    y += height + if odin_body { card_gap } else { 0.0 };
                }
                y += 12.0 * s;
            } else if let Some(fields) = wide_fields {
                let (auto, bottom) = wide_update_selector(ui, &mut bp.focus, auto_id, clip, left,
                    fields.first(), width, t!("Automatic updates"), None, auto_label, auto_source, fields);
                let help = t!("Download other updates while {name} is running?", name = &name);
                let (bg, bottom) = wide_update_selector(ui, &mut bp.focus, background_id, clip, left,
                    bottom + 28.0 * fields.unit, width, t!("Background downloads"), Some(&help),
                    background_label, background_source, fields);
                if auto || bg {
                    active_dropdown = Some(if auto { PropertiesDropdownKind::AutoUpdate } else { PropertiesDropdownKind::BackgroundDownloads });
                    ui.ctx().request_repaint();
                }
                y = bottom + 16.0 * fields.unit;
            } else if odin_body {
                let auto_r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                if paint_properties_card_dropdown(
                    ui, &mut bp.focus, auto_id, auto_r, clip,
                    t!("Automatic updates"), auto_source, auto_label, s,
                ) {
                    active_dropdown = Some(PropertiesDropdownKind::AutoUpdate);
                    ui.ctx().request_repaint();
                }
                y += card_detail_h + card_gap;

                let bg_r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                if paint_properties_card_dropdown(
                    ui, &mut bp.focus, background_id, bg_r, clip,
                    t!("Background downloads"), background_source, background_label, s,
                ) {
                    active_dropdown = Some(PropertiesDropdownKind::BackgroundDownloads);
                    ui.ctx().request_repaint();
                }
                y += card_detail_h + 14.0 * s;
            } else {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, t!("Updates"), s);
                y = hdr.bottom() + 4.0 * s;

                if primitives::sp_row_action(
                    ui,
                    &mut bp.focus,
                    auto_id,
                    Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    clip,
                    t!("Automatic updates"),
                    auto_source,
                    Some(auto_label),
                    false,
                    s,
                )
                .activated
                {
                    active_dropdown = Some(PropertiesDropdownKind::AutoUpdate);
                    ui.ctx().request_repaint();
                }
                y += row_h;

                if primitives::sp_row_action(
                    ui,
                    &mut bp.focus,
                    background_id,
                    Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    clip,
                    t!("Background downloads"),
                    background_source,
                    Some(background_label),
                    false,
                    s,
                )
                .activated
                {
                    active_dropdown = Some(PropertiesDropdownKind::BackgroundDownloads);
                    ui.ctx().request_repaint();
                }
                y += row_h;
            }

            // Both fields correspond to the exact selected install, not the
            // public branch catalog, another copy or the wall-clock now.
            let build_id = installed.as_ref().and_then(|_| {
                (bp.manage.app_id == Some(id) && bp.manage.installed_build.0 > 0)
                    .then_some(bp.manage.installed_build.0)
            });
            let last_update = installed.as_ref().and_then(|g| g.last_updated).filter(|&time| time > 0);
            let install_missing = if installed.is_some() { t!("Unavailable") } else { t!("Not installed") };
            let app_id = id.to_string();
            let build = build_id.map(|build| build.to_string());
            let updated = last_update.map(|time| format!("{} UTC", ui::date_time(time)));
            let rows = [
                (t!("App ID"), app_id.as_str()),
                (t!("Build ID"), build.as_deref().unwrap_or(install_missing)),
                (t!("Installed content updated"), updated.as_deref().unwrap_or(install_missing)),
            ];
            for (label, value) in rows {
                if odin_body {
                    let meta_p = ui.painter().with_clip_rect(clip);
                    let form = wide_fields.unwrap_or(odin_metrics);
                    let line_h = form.update_metadata_pitch();
                    paint::line(
                        &meta_p, pos2(left, y + line_h * 0.5), Align2::LEFT_CENTER,
                        &format!("{label}: {value}"), w::font(SpTypography::ACTIVITY_META * form.unit),
                        SpPalette::GREYNEUTRAL_12, width,
                    );
                    y += line_h;
                } else {
                    primitives::sp_row_info(
                        ui.painter(), Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                        label, value, s,
                    );
                    y += row_h;
                }
            }
        }
        GamePropertiesTab::InstalledFiles => include!("properties_installed.rs"),
        GamePropertiesTab::Betas => include!("properties_betas.rs"),
        GamePropertiesTab::Controller => include!("properties_controller.rs"),
        GamePropertiesTab::Dlc => {
            let was_reviewing = bp.manage.dlc_plan.is_some();
            let previous_scope = bp.manage.dlc_draft.as_ref().map(|d| d.scope.clone());
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            let copies = if f.app.local.installations.iter().any(|g| g.app_id == id) {
                &f.app.local.installations
            } else { &f.app.local.games };
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            let copies = &f.app.local.games;
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            let scan_complete = installed.as_ref().map_or_else(
                || f.app.local.incomplete_scans.is_empty() && !bp.slot.active(id),
                |g| !f.app.local.incomplete_scans.contains(&g.library),
            );
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            let scan_complete = true;
            let edit_copy = dlc_edit_copy(id, installed.as_ref(), copies, scan_complete,
                bp.manage.installed_build.0, &bp.manage.installed_depots);
            if edit_copy == DlcEditCopy::Verified {
                manage::sync_dlc_draft(bp,f,id,installed.as_ref(),&snap,true,frame);
            } else {
                bp.manage.clear_dlc_draft();
            }
            let copy_reset = previous_scope.is_some()
                && bp.manage.dlc_draft.as_ref().map(|d| &d.scope) != previous_scope.as_ref();
            let dlcs = f
                .app
                .state
                .apps
                .as_ref()
                .map(|apps| manage::dlc_rows(apps.values(), id))
                .unwrap_or_default();
            // The visible rows can survive a draft reset, media change or a
            // refreshed catalog. Do not transfer an old press to the new copy.
            let content = dlc_content_identity(&bp.manage, &dlcs, owned.as_ref());
            let review_key = Id::new(("properties-dlc-reviewed", ui.ctx().viewport_id(), id));
            let review_retired = copy_reset || edit_copy != DlcEditCopy::Verified
                || (was_reviewing && (bp.manage.dlc_plan.is_none() || dlcs.is_empty()));
            let action_ids = ["bp-manage-dlc-apply", "bp-manage-dlc-confirm", "bp-manage-dlc-cancel"]
                .map(|tag| Id::unique((tag, id)));
            if review_retired {
                ui.ctx().data_mut(|d| d.remove::<Id>(review_key));
                for (child, _) in &dlcs {
                    retire_dlc_payload_input(ui.ctx(), dlc_payload_row_id(id, *child));
                }
                for action in action_ids {
                    retire_dlc_payload_input(ui.ctx(), action);
                }
            }
            if copy_reset || (was_reviewing && (bp.manage.dlc_plan.is_none() || dlcs.is_empty()))
                || (review_retired && bp.focus.current.is_some_and(|focus| action_ids.contains(&focus))) {
                // A copy reset drops the review, and an empty catalog leaves
                // no Cancel button. Neither may transfer A to a new row.
                if dlcs.is_empty() { bp.manage.clear_dlc_draft(); }
                bp.focus.take_press();
                bp.focus.current = Some(GamePropertiesTab::Dlc.id());
                bp.focus.moved = true;
                bp.focus.by_pointer = false;
                pending_focus = None;
                ui.ctx().request_repaint();
            } else if review_retired && pending_focus.is_some_and(|focus| action_ids.contains(&focus)) {
                pending_focus = None;
            } else if bp.manage.dlc_plan.is_some() && !snap.dlc_pending && bp.manage.frozen_dlc.is_some()
                && ui.ctx().data(|d| d.get_temp::<Id>(review_key)) != Some(content)
            {
                // Keep the draft available for a new review, with no
                // stale counts or confirmation after a manifest refresh.
                bp.manage.frozen_dlc = None;
                bp.focus.take_press();
                pending_focus = Some(Id::unique(("bp-manage-dlc-cancel", id)));
                ui.ctx().request_repaint();
            }
            // The short dispatch acknowledgement can clear before the parent
            // finishes queue, update or verify work. Keep the DLC edit controls
            // read-only until there is a new safe review opportunity.
            let dlc_busy = snap.dlc_pending || op_busy || defer_copy;
            let online = f.app.state.online();
            let owner = identity::viewer(&f.app.state).filter(|_| has_manage_snapshot && !f.app.demo);
            let rows_read_only = dlc_busy || owner.is_none() || edit_copy != DlcEditCopy::Verified;
            let apply_locked = rows_read_only || !online;
            let presentation = content.with((bp.page_focus_epoch, ui.ctx().viewport_id(),
                i18n::language().code(), online, dlc_busy, edit_copy as u8));
            if odin_body {
                y = paint_properties_subheading(ui, clip, left, y, width, &t!("DLC ({n})", n = dlcs.len()), card_sub_h, s);
            } else {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, &t!("DLC ({n})", n = dlcs.len()), s);
                y = hdr.bottom() + 4.0 * s;
            }

            if dlcs.is_empty() {
                if odin_body {
                    paint_properties_card_info(
                        ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                        clip, t!("DLC"), t!("None"), s,
                    );
                    y += card_single_h + card_gap;
                } else {
                    primitives::sp_row_info(
                        ui.painter(),
                        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                        t!("DLC"),
                        t!("None"),
                        s,
                    );
                    y += row_h;
                }
            } else {
                for (dlc_id, dlc_name) in &dlcs {
                    let dlc_id = *dlc_id;
                    let target = dlc_payload_row_id(id, dlc_id);
                    let item_h = if odin_body { card_detail_h } else { row_h };
                    let item_step = if odin_body { card_detail_h + card_gap } else { row_h };
                    let rect = Rect::from_min_size(pos2(left, y), vec2(width, item_h));
                    if !rows_read_only && !clip.intersects(rect) {
                        retire_dlc_payload_input(ui.ctx(), target);
                        bp.focus.item(ui, target, rect, clip, Place::Page);
                        y += item_step;
                        continue;
                    }
                    let has_content = owned
                        .as_ref()
                        .is_some_and(|o| o.depots.iter().any(|x| x.dlc_app == Some(dlc_id)));
                    let readout = dlc_payload_readout(dlc_id, edit_copy == DlcEditCopy::Verified, has_content,
                        &bp.manage.installed_depots, &snap);
                    let sub = readout.disk_bytes.map(|bytes| format!("{}: {}", t!("Size on disk"), ui::bytes(bytes)));
                    if rows_read_only {
                        retire_dlc_payload_input(ui.ctx(), target);
                        // A pending preference is neither saved nor installed. Keep
                        // the read-back for this child distinct from the parent task.
                        let known = if owner.is_none() { None }
                            else if edit_copy != DlcEditCopy::Verified {
                                match (snap.enabled_dlc.contains(&dlc_id), snap.disabled_dlc.contains(&dlc_id)) {
                                    (true, false) => Some(true),
                                    (false, true) => Some(false),
                                    _ => None,
                                }
                            } else { Some(readout.saved_enabled) };
                        let status = match known {
                            Some(true) => t!("Enabled"),
                            Some(false) => t!("Disabled"),
                            None => t!("Unknown"),
                        };
                        let reason = match edit_copy {
                            DlcEditCopy::None => t!("Game is not installed"),
                            DlcEditCopy::Unverified => t!("Not verified"),
                            DlcEditCopy::Verified if owner.is_none() => t!("Unavailable"),
                            DlcEditCopy::Verified => t!("Busy"),
                        };
                        let label = sub.as_deref().map_or_else(|| format!("{reason} · {status}"),
                            |size| format!("{reason} · {status} · {size}"));
                        if odin_body {
                            if bp.focus.current == Some(target) {
                                bp.focus.take_press();
                                bp.focus.current = None;
                            }
                            // Preserve the formal card/neutral unknown track without
                            // ever making it a focusable or effective toggle.
                            paint_properties_card_toggle_mode(ui, &mut bp.focus, target, rect, clip,
                                dlc_name, Some(&label), known, false, s);
                        } else {
                            paint_locked_property(ui, &mut bp.focus, target, rect, clip,
                                dlc_name, &label, false, s);
                        }
                        y += item_step;
                        continue;
                    }
                    let on = bp.manage.dlc_draft.as_ref().map_or(readout.saved_enabled,
                        |d| d.desired(dlc_id, readout.installed, has_content, installed.is_some()));
                    let row_scope = owner.filter(|_| !detail_dlc_handoff && !copy_reset
                        && property_view_clear(bp, ui, id, false))
                        .map(|owner| presentation.with((owner, f.app.state.launch_epoch, id,
                            bp.page_since.to_bits(), dlc_id, on)));
                    let toggled = guarded_complete_property_row(ui,&mut bp.focus,target,rect,clip,row_scope,|ui,focus| if odin_body {
                        paint_properties_card_toggle(
                            ui, focus, target, rect, clip,
                            dlc_name, sub.as_deref(), on, s,
                        )
                    } else {
                        primitives::sp_row_toggle(
                            ui, focus, target, rect, clip,
                            dlc_name, sub.as_deref(), on, s,
                        ).activated
                    });
                    if toggled {
                        manage::toggle_dlc_draft(bp,dlc_id,!on);
                    }
                    y += item_step;
                }

                if let Some(g) = installed.as_ref().filter(|_| edit_copy == DlcEditCopy::Verified) {
                    let dlc_apply_id = Id::unique(("bp-manage-dlc-apply", id));
                    let can_confirm=bp.manage.frozen_dlc.as_ref().is_some_and(|r|r.has_choices());
                    let local_only=can_confirm && bp.manage.frozen_dlc.as_ref().is_some_and(|r|!r.has_file_changes());
                    let dlc_label = if snap.dlc_pending {
                        t!("Download requested")
                    } else if dlc_busy {
                        t!("Busy")
                    } else if !online {
                        t!("Go online to apply changes")
                    } else if owner.is_none() || bp.manage.dlc_plan.is_some() && bp.manage.frozen_dlc.is_none() {
                        t!("Unavailable")
                    } else if local_only {
                        t!("Save")
                    } else {
                        t!("Apply DLC changes")
                    };
                    let dlc_plan_active = bp
                        .manage
                        .dlc_plan
                        .as_ref()
                        .is_some_and(|p| p.app_id == id && p.target_path == g.install_dir);

                    y += 10.0 * s;
                    if dlc_plan_active {
                        let plan = bp.manage.dlc_plan.clone().unwrap();
                        let freeze_failed = bp.manage.frozen_dlc.is_none();
                        let title = if snap.dlc_pending {
                            t!("Download requested")
                        } else if freeze_failed {
                            t!("Unavailable")
                        } else {
                            t!("Confirm DLC change plan")
                        };
                        let detail = if freeze_failed && !snap.dlc_pending {
                            // No subset of a rejected review can be confirmed.
                            format!("{title} · {}",manage::dlc_review_failed_note())
                        } else {
                            let mut detail=format!("{} · {} {} ({}) · {} {} ({})",
                                title, t!("Install"), plan.to_install.len(), ui::bytes(plan.add_bytes),
                                t!("Remove"), plan.to_remove.len(), ui::bytes(plan.remove_bytes));
                            if let Some(frozen)=bp.manage.frozen_dlc.as_ref() {
                                let count=frozen.preference_only_count();
                                if count!=0 { detail.push_str(&format!(" · {}",manage::dlc_preference_only_note(count))); }
                            }
                            detail.push_str(&format!(" · {}",t!("Cancel touches zero files. Only selected DLC changes; saves, shared runtimes, and other games are untouched.")));
                            detail
                        };
                        let p = ui.painter().with_clip_rect(clip);
                        let (offset, text) = dlc_review_text(&p, &detail, width, s);
                        let callout = Rect::from_min_size(pos2(left, y),
                            vec2(width, (76.0 * s).max(text.size().y + 20.0 * s)));
                        primitives::sp_warning_callout(&p, callout, "", false, s);
                        paint::line_galley(&p.with_clip_rect(callout.intersect(clip)),
                            pos2(left + offset, callout.center().y), Align2::LEFT_CENTER,
                            &detail, text, SpPalette::HIGH_EMPHASIS);
                        y = callout.bottom() + 10.0 * s;

                        let cancel_id = Id::unique(("bp-manage-dlc-cancel", id));
                        bp.preferred = Some(cancel_id);
                        manage::apply_uninstall_focus(
                            &mut pending_focus,
                            cancel_id,
                            &mut bp.preferred,
                            &mut bp.focus.current,
                        );
                        let btn_w = ((width - 12.0 * s) * 0.5).min(240.0 * s);
                        let btn_h = paint::row_height(48.0, s);
                        let cancel_rect = Rect::from_min_size(pos2(left, y), vec2(btn_w, btn_h));
                        let confirm_rect = Rect::from_min_size(
                            pos2(cancel_rect.right() + 12.0 * s, y),
                            vec2(btn_w, btn_h),
                        );
                        let cancel_hit = primitives::sp_button(
                            ui,
                            &mut bp.focus,
                            cancel_id,
                            cancel_rect,
                            clip,
                            Some(icons::X),
                            t!("Cancel"),
                            SpButtonKind::Neutral,
                            None,
                            s,
                        );
                        let confirm_id=Id::unique(("bp-manage-dlc-confirm",id));
                        let review_scope=bp.manage.frozen_dlc.as_ref().filter(|_|!apply_locked
                            && !detail_dlc_handoff && !copy_reset
                            &&property_view_clear(bp,ui,id,false)).map(|frozen|presentation.with((frozen.draft.scope.owner,frozen.draft.scope.epoch,
                            frozen.draft.scope.visit,id,&frozen.target_depots,&frozen.installed_depots,&frozen.choices,
                            &frozen.request.branch,&frozen.request.language,&frozen.request.platform,frozen.release)));
                        let confirm_active = if review_scope.is_some() && can_confirm {
                            guarded_complete_property_row(ui,&mut bp.focus,confirm_id,confirm_rect,clip,review_scope,|ui,focus|primitives::sp_button(
                                ui,focus,confirm_id,confirm_rect,clip,Some(icons::DOWNLOAD),dlc_label,
                                SpButtonKind::InstallBlue,None,s).activated)
                        } else {
                            retire_dlc_payload_input(ui.ctx(), confirm_id);
                            let reason = if !can_confirm && !freeze_failed && !apply_locked {
                                t!("No DLC changes to apply.")
                            } else {
                                dlc_label
                            };
                            paint_locked_dlc_action(ui, &mut bp.focus, confirm_id, confirm_rect, clip, reason, s);
                            false
                        };
                        if cancel_hit.activated {
                            bp.manage.cancel_inline_confirm(&mut bp.focus);
                            pending_focus = Some(dlc_apply_id);
                            ui.ctx().request_repaint();
                        } else if confirm_active {
                            if defer_copy||snap.dlc_pending {
                                manage::notify_locked(bp, f, manage::busy_message());
                            } else if offline_apply {
                                manage::notify_locked(bp, f, t!("Go online to apply changes"));
                            } else if !can_confirm {
                                manage::notify_locked(bp, f, t!("No DLC changes to apply."));
                            } else {
                                manage::confirm_frozen_dlc(bp,f,g);
                            }
                        }
                        y = confirm_rect.bottom() + 14.0 * s;
                    } else {
                        manage::apply_uninstall_focus(
                            &mut pending_focus,
                            dlc_apply_id,
                            &mut bp.preferred,
                            &mut bp.focus.current,
                        );
                        let btn_rect = Rect::from_min_size(
                            pos2(left, y),
                            vec2(width.min(280.0 * s), paint::row_height(48.0, s)),
                        );
                        let apply_scope = owner.filter(|_| !apply_locked && !detail_dlc_handoff
                            && !copy_reset && property_view_clear(bp, ui, id, false))
                            .map(|owner| presentation.with((owner, id, bp.page_since.to_bits(), f.app.state.launch_epoch)));
                        if apply_locked {
                            retire_dlc_payload_input(ui.ctx(), dlc_apply_id);
                            paint_locked_dlc_action(ui, &mut bp.focus, dlc_apply_id, btn_rect, clip, dlc_label, s);
                        } else if guarded_complete_property_row(ui,&mut bp.focus,dlc_apply_id,btn_rect,clip,apply_scope,|ui,focus|primitives::sp_button(
                            ui,focus,dlc_apply_id,btn_rect,clip,Some(icons::DOWNLOAD),dlc_label,
                            SpButtonKind::InstallBlue,None,s).activated)
                        {
                            let plan=manage::review_dlc(bp,f,id,g,owned.as_ref(),&dlcs,&snap);
                            ui.ctx().data_mut(|d| d.insert_temp(review_key, content));
                            manage::remember_review_row(bp, f.app.state.steam_id, id, dlc_apply_id);
                            bp.manage.dlc_plan = Some(plan);
                            pending_focus = Some(Id::unique(("bp-manage-dlc-cancel", id)));
                            ui.ctx().request_repaint();
                        }
                        y = btn_rect.bottom() + 14.0 * s;
                    }
                }
            }
        }
        GamePropertiesTab::Workshop => {
            if !odin_body {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, t!("Workshop"), s);
                y = hdr.bottom() + 4.0 * s;
            }

            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !f.app.demo
                && f.app.state.steam_id != 0
                && (bp.workshop.has(id)
                    || owned.as_ref().is_some_and(|a| a.categories.contains(&30)))
            {
                let owner = f.app.state.steam_id;
                let ws_act = if odin_body {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                    y += card_detail_h + card_gap;
                    paint_properties_card_action(
                        ui, &mut bp.focus, Id::unique(("ws-history", owner, id)), r, clip,
                        t!("Workshop activity"), None, Some(t!("Read only")), false, s,
                    )
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    y += row_h;
                    primitives::sp_row_action(
                        ui, &mut bp.focus, Id::unique(("ws-history", owner, id)), r, clip,
                        t!("Workshop activity"), None, Some(t!("Read only")), false, s,
                    ).activated
                };
                if ws_act {
                    bp.open(Page::Workshop(owner, id, None), f.now);
                }
            }

            let ws_web_act = if odin_body {
                let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                y += card_detail_h + card_gap;
                paint_properties_card_action(
                    ui, &mut bp.focus, Id::unique(("bp-props-workshop-web", id)), r, clip,
                    t!("Workshop page"), None, Some(t!("Open on Steam")), false, s,
                )
            } else {
                let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                y += row_h;
                primitives::sp_row_action(
                    ui, &mut bp.focus, Id::unique(("bp-props-workshop-web", id)), r, clip,
                    t!("Workshop page"), None, Some(t!("Open on Steam")), false, s,
                ).activated
            };
            if ws_web_act {
                bp.open(
                    Page::Embedded(
                        format!("https://steamcommunity.com/app/{id}/workshop/"),
                        Some(t!("Workshop").to_owned()),
                    ),
                    f.now,
                );
            }
        }
        GamePropertiesTab::GameRecording => include!("properties_recording.rs"),
        GamePropertiesTab::Customization => {
            use crate::builtin::library::{choose_custom_art, clear_custom_art, custom_art};
            let sort=properties_customization::draw(bp,ui,f,id,properties_owner,has_inline_confirm,
                left,y,width,clip,s,hit_floor,card_sub_h,card_gap,odin_body,row_h,card_detail_h);
            y=sort.y;
            if odin_body {
                y = paint_properties_subheading(ui, clip, left, y, width, t!("Customization"), card_sub_h, s);
            } else {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, t!("Customization"), s);
                y = hdr.bottom() + 4.0 * s;
            }

            use crate::local_art::{ChangeError, ChangeFeedback, ChangeOperation, ChangeStatus};
            let art_binding = properties_customization::binding(bp, properties_owner, f.app.state.launch_epoch)
                .filter(|scope| scope.2 == id && bp.active && bp.is_steam_skin()
                    && !bp.in_game() && !f.app.exiting && !f.app.demo);
            let mut feedback = ChangeFeedback::begin(ui.ctx(), art_binding);
            let art_available = art_binding.is_some() && !sort.blocks_art && !bp.pin_modal_open()
                && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
                && !bp.is_surface_pin_restricted(super::super::system::family_pin::RestrictedSurface::Settings)
                && !bp.launch_modal_owns_input() && ui.is_visible() && ui.opacity() >= 0.99 && !ui.ctx().will_discard()
                && property_view_clear(bp, ui, id, has_inline_confirm);
            let mut first = !sort.available && art_available;
            for (kind, label) in [
                ("capsule", t!("Custom cover")),
                ("hero", t!("Custom background")),
                ("logo", t!("Custom logo")),
            ] {
                // The worker publishes the verified source before setting the
                // receipt. Read the receipt before selecting this frame's art.
                let status = feedback.as_ref().and_then(|view| view.status(kind));
                let pending = status.is_some_and(|(_, status)| status == ChangeStatus::Pending);
                let custom = custom_art(id, kind);
                let is_custom = custom.is_some();
                let art = custom.unwrap_or_else(|| match kind {
                    "capsule" => model::art::capsule(id),
                    "hero" => model::art::hero(id),
                    _ => model::art::logo(id),
                });
                let preview = Rect::from_min_size(pos2(left, y), vec2((width * 0.34).min(214.0 * s), 58.0 * s));
                if preview.intersect(clip).is_positive() {
                    let cr = if odin_body { primitives::corner_radius(2.0 * s) } else { CornerRadius::ZERO };
                    let fill = if odin_body { SpPalette::GREYNEUTRAL_6 } else { SpPalette::GREYNEUTRAL_5 };
                    ui.painter().with_clip_rect(clip).rect_filled(preview, cr, fill);
                    w::paint_contain(ui, preview, &art, Align2::LEFT_CENTER);
                }
                y += if odin_body { 58.0 * s + card_gap } else { 62.0 * s };
                let change_id = Id::unique(("bp-game-change-art", id, kind));
                let reset_id = Id::unique(("bp-game-reset-art", id, kind));
                let scope = art_binding.filter(|_| art_available && !pending)
                    .map(|binding| Id::unique(("w52-properties-art-activation", binding, kind)));
                let row_height = if odin_body { card_detail_h } else { row_h };
                let row_step = row_height + if odin_body { card_gap } else { 0.0 };
                let reason = if sort.blocks_art {
                    None
                } else {
                    match status {
                        Some((_, ChangeStatus::Pending)) => Some(t!("Saving…")),
                        Some((ChangeOperation::Import, ChangeStatus::Applied)) => Some(t!("Artwork saved")),
                        Some((ChangeOperation::Reset, ChangeStatus::Applied)) => Some(t!("Default artwork restored")),
                        Some((_, ChangeStatus::Failed(error))) => Some(match error {
                            ChangeError::InvalidImage => t!("Invalid or unsupported image"),
                            ChangeError::Source => t!("Could not read the selected image"),
                            ChangeError::Storage => t!("Could not save artwork changes"),
                            ChangeError::Incomplete => t!("Artwork changed, but cleanup failed"),
                            ChangeError::Readback => t!("Could not verify the artwork change"),
                            ChangeError::Busy => t!("Busy, try again"),
                            ChangeError::Unavailable => t!("Unavailable"),
                            ChangeError::Superseded => t!("Replaced by a newer action"),
                        }),
                        None if !art_available => Some(t!("Unavailable")),
                        None => None,
                    }
                };
                let draw_row = |ui: &mut Ui, focus: &mut Focus, row_id: Id, r: Rect,
                    title: &str, subtitle: Option<&str>, button: &str, classic_icon: &str, classic_value: &str| {
                    guarded_complete_property_row(ui, focus, row_id, r, clip, scope, |ui, focus| {
                        if scope.is_none() {
                            // Preserve the focused row while this slot's own
                            // action runs; never act on its input while busy.
                            let focused = art_available && pending
                                && focus.item(ui, row_id, r, clip, Place::Page).focused;
                            if focused {
                                focus.hide_ring();
                            }
                            record_qa_focus_label(row_id, r, clip, focused, title);
                            paint_properties_action_face(
                                ui, r, clip, title, subtitle, button, false, focused, false, odin_body, s,
                            );
                            false
                        } else if odin_body {
                            paint_properties_card_action(
                                ui, focus, row_id, r, clip, title, subtitle, Some(button), false, s,
                            )
                        } else {
                            let sub = if row_id == change_id { subtitle.or(Some(classic_icon)) } else { Some(classic_icon) };
                            primitives::sp_row_action(
                                ui, focus, row_id, r, clip, title, sub, Some(classic_value), false, s,
                            ).activated
                        }
                    })
                };
                if first {
                    bp.preferred = Some(change_id);
                    first = false;
                }
                if art_available && !is_custom && status == Some((ChangeOperation::Reset, ChangeStatus::Applied))
                    && feedback.as_mut().is_some_and(|view| view.take_applied_reset(kind))
                    && bp.focus.current == Some(reset_id)
                {
                    bp.preferred = Some(change_id);
                }
                let r = Rect::from_min_size(pos2(left, y), vec2(width, row_height));
                y += row_step;
                if draw_row(ui, &mut bp.focus, change_id, r, label, reason,
                    t!("Change"), icons::IMAGE, t!("Change"))
                    && let Some(view) = feedback.as_mut()
                {
                    match choose_custom_art(ui.ctx(), id, kind) {
                        Ok(None) => {} // A cancelled picker never queues a write.
                        Ok(Some(receipt)) => view.record(kind, ChangeOperation::Import, Ok(receipt)),
                        Err(error) => view.record(kind, ChangeOperation::Import, Err(error)),
                    }
                }
                let reset_pending = status == Some((ChangeOperation::Reset, ChangeStatus::Pending));
                if is_custom || reset_pending {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_height));
                    y += row_step;
                    if draw_row(ui, &mut bp.focus, reset_id, r, t!("Reset to defaults"), Some(label),
                        t!("Reset"), icons::RESTORE, label)
                        && let Some(view) = feedback.as_mut()
                        && !view.status(kind).is_some_and(|(_, state)| state == ChangeStatus::Pending)
                    {
                        view.record(kind, ChangeOperation::Reset, clear_custom_art(ui.ctx(), id, kind));
                    }
                }
            }
            if let Some(feedback) = feedback {
                feedback.save(ui.ctx());
            }
        }
        GamePropertiesTab::Feedback => {
            let area = Rect::from_min_size(pos2(left, y), vec2(width, 1.0));
            y += super::compat_feedback::paint_properties(bp, ui, f, id, area, clip, s);
        }
        GamePropertiesTab::Shortcut => {
            // The separate native shortcut route is never synthesized here.
            if odin_body {
                paint_properties_card_info(
                    ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                    clip, active_tab.label(), t!("Unavailable"), s,
                );
                y += card_single_h + card_gap;
            } else {
                primitives::sp_row_info(&ui.painter().with_clip_rect(clip),
                    Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    active_tab.label(), t!("Unavailable"), s);
                y += row_h;
            }
        }
        GamePropertiesTab::Privacy => {
            // An explicit account review is the sole content of this visit
            // until Cancel or Confirm. It cannot fall through to local hide,
            // profile privacy, or any other action.
            let privacy_scope = account_privacy_scope(bp, ui, f, id);
            drawn.account_privacy = privacy_scope.is_some();
            bp.manage.account_privacy.enter(privacy_scope, frame);
            if privacy_handoff && let Some(scope) = privacy_scope {
                // The accepted Gear Privacy click explicitly asked to open
                // this exact new visit; obtain a new Get, never carry its old
                // readback/confirmation across closing the drawer.
                bp.manage.account_privacy.read(scope, &f.app.client, &f.app.state);
            }
            let reviewing = bp.manage.account_privacy.reviewing();
            if reviewing {
                y += paint_account_game_privacy(bp, ui, f, id,
                    Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), clip,
                    s, odin_body, privacy_scope);
            } else {
            if !odin_body {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, active_tab.label(), s);
                y = hdr.bottom() + 4.0 * s;
            }

            let hide_id = Id::unique(("bp-manage-hidden", id));
            let hide_h = if odin_body { card_detail_h } else { row_h };
            let r = Rect::from_min_size(pos2(left,y),vec2(width,hide_h));
            y += hide_h + if odin_body { card_gap } else { 0.0 };
            let hide_review = properties_owner.and_then(|owner|
                with_library(f.app, f.actions, |lib,cx|
                    lib.property_hidden_review(cx.state,owner,id)).flatten());
            let hide_scope = property_preference_key(bp,ui,id,properties_owner,
                &f.app.state,has_inline_confirm);
            let hide_active = hide_review.is_some_and(|review|review.writable)
                && hide_scope.is_some() && ui.is_visible() && ui.opacity()>=0.99
                && bp.active && !ui.ctx().will_discard();
            let lease_key = Id::unique("bp-property-hidden-current-lease");
            let previous = ui.ctx().data(|d|d.get_temp::<PropertyHiddenLease>(lease_key));
            let input = ui.input(|i| {
                let mut press=None;
                let mut release=None;
                for event in &i.events {
                    if let egui::Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed,..}=event {
                        if *pressed {press=Some(*pos);} else {release=Some(*pos);}
                    }
                }
                PropertyHiddenInput {down:i.pointer.primary_down(),press,release,
                    pointer_activity:i.pointer.primary_pressed() || i.pointer.primary_released(),
                    pos:i.pointer.interact_pos(),
                    cancel:i.key_pressed(egui::Key::Escape) || i.events.iter()
                        .any(|e|matches!(e,egui::Event::WindowFocused(false)))}
            });
            let visible = r.is_positive() && primitives::rect_is_finite(r)
                && clip.intersect(ui.clip_rect()).contains_rect(r);
            let hide_act = if hide_active {
                bp.preferred=Some(hide_id);
                let known=hide_review.unwrap().hidden;
                if odin_body {
                    paint_properties_card_toggle(ui,&mut bp.focus,hide_id,r,clip,
                        t!("Hide this game"),None,known,s)
                } else {
                    primitives::sp_row_toggle(ui,&mut bp.focus,hide_id,r,clip,
                        t!("Hide this game"),None,known,s).activated
                }
            } else {
                // A missing provider is an unknown switch, not a false
                // endpoint. A known busy readback stays visibly known.
                if property_view_clear(bp,ui,id,has_inline_confirm) && bp.focus.current==Some(hide_id) {
                    bp.focus.take_press();
                    bp.focus.current=Some(GamePropertiesTab::Privacy.id());
                    bp.focus.by_pointer=false;
                    bp.preferred=Some(GamePropertiesTab::Privacy.id());
                }
                paint_properties_card_toggle_mode(ui,&mut bp.focus,hide_id,r,clip,
                    t!("Hide this game"),Some(if hide_review.is_some() {t!("Busy")}else{t!("Unavailable")}),
                    hide_review.map(|review|review.hidden),false,s);
                false
            };
            let witness = if hide_active && visible && !ui.ctx().will_discard() {
                hide_scope.zip(hide_review).map(|(key,review)|(key,review,r))
            } else {None};
            let (next,accepted)=property_hidden_lease(previous,witness,frame,input,hide_act);
            ui.ctx().data_mut(|d| {
                if let Some(next)=next {d.insert_temp(lease_key,next);}
                else {d.remove::<PropertyHiddenLease>(lease_key);}
            });
            if accepted && !ui.ctx().will_discard()
                && let (Some(key),Some(review))=(hide_scope,hide_review)
                && property_preference_key(bp,ui,id,identity::viewer(&f.app.state),
                    &f.app.state,has_inline_confirm)==Some(key)
                && with_library(f.app,f.actions,|lib,cx|
                    lib.set_property_hidden(cx,review,!review.hidden)).unwrap_or(false)
            {
                // Only an observed successful local compare/set/readback
                // invalidates the library projection (not an attempted click).
                bp.library_cache_rev=bp.library_cache_rev.wrapping_add(1);
                ui.ctx().request_repaint();
            }

            if steam_launcher {
                y += paint_account_game_privacy(bp, ui, f, id,
                    Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), clip,
                    s, odin_body, privacy_scope);
            }
            let private = if f.app.demo || id == 0 { None } else {
                with_library(f.app, f.actions, |lib, _| lib.game_is_private(id))
            };
            let priv_h = if odin_body { card_detail_h } else { row_h };
            let privacy_rect = Rect::from_min_size(pos2(left, y), vec2(width, priv_h));
            let privacy_label = if steam_launcher { t!("Local privacy") } else { t!("Mark as private") };
            let mut privacy_bottom = privacy_rect.bottom();
            if let Some(private) = private {
                let note = t!("Aurora only. Steam account privacy is unchanged.");
                let continuation = properties_local_privacy_note(ui.painter(), privacy_rect, note, s, odin_body);
                let inline_note = continuation.is_none().then_some(note);
                let local_privacy_id = Id::unique(("bp-game-private", id));
                let priv_act = if odin_body {
                    paint_properties_card_toggle(
                        ui, &mut bp.focus, local_privacy_id, privacy_rect, clip,
                        privacy_label, inline_note, private, s,
                    )
                } else {
                    primitives::sp_row_toggle(
                        ui, &mut bp.focus, local_privacy_id, privacy_rect, clip,
                        privacy_label, inline_note, private, s,
                    ).activated
                };
                if let Some((bounds, galley)) = continuation {
                    let visible = bounds.intersect(clip).intersect(ui.clip_rect());
                    if visible.is_positive() {
                        let p = ui.painter().with_clip_rect(visible);
                        paint::line_galley(&p, bounds.left_top(), Align2::LEFT_TOP, note,
                            galley, SpPalette::GREYNEUTRAL_11);
                    }
                    privacy_bottom = bounds.bottom() + 4.0 * s;
                }
                if priv_act {
                    with_library(f.app, f.actions, |lib, _| lib.toggle_game_private(id));
                    bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
                }
            } else if odin_body {
                paint_properties_card_info(ui, privacy_rect, clip, privacy_label, t!("Unavailable"), s);
            } else {
                primitives::sp_row_info(ui.painter(), privacy_rect, privacy_label, t!("Unavailable"), s);
            }
            y = privacy_bottom + if odin_body { card_gap } else { 0.0 };

            if property_link_policy::available(f.app.demo, f.app.state.steam_id, id, f.app.state.online()).1 {
                let prof_act = if odin_body {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                    y += card_detail_h + card_gap;
                    paint_properties_card_action(
                        ui, &mut bp.focus, Id::unique(("bp-game-profile-privacy", id)), r, clip,
                        t!("Steam profile privacy"),
                        Some(t!("Account-wide; not a per-game privacy switch.")), Some(t!("Open")), false, s,
                    )
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    y += row_h;
                    primitives::sp_row_action(ui, &mut bp.focus, Id::unique(("bp-game-profile-privacy", id)),
                        r, clip, t!("Steam profile privacy"),
                        Some(t!("Account-wide; not a per-game privacy switch.")), None, false, s,
                    ).activated
                };
                if prof_act {
                    bp.profile.edit.section = super::super::profile::EditSection::Privacy;
                    bp.open(Page::ProfileEdit, f.now);
                }
            }
            let pin_configured = bp
                .pin_controller
                .as_ref()
                .is_some_and(|ctrl| ctrl.is_configured());
            if odin_body {
                paint_properties_card_info(
                    ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                    clip, t!("Family View PIN"), if pin_configured { t!("On") } else { t!("Off") }, s,
                );
                y += card_single_h + card_gap;
            } else {
                primitives::sp_row_info(
                    ui.painter(),
                    Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    t!("Family View PIN"),
                    if pin_configured { t!("On") } else { t!("Off") },
                    s,
                );
                y += row_h;
            }
            }
        }

    }

    // Restore original Frame viewport, padding & scale unconditionally.
    f.view = orig_view;
    f.pad = orig_pad;
    f.s = orig_s;

    let live_scope = live_properties_dropdown_scope(bp, ui, id, dropdown_owner, has_inline_confirm);
    let new_sheet = active_dropdown.and_then(|kind| {
        if kind.requires_idle() && (!language_write_ready || !has_manage_snapshot) {
            return None;
        }
        let scope = live_scope?;
        let mut sheet = PropertiesDropdownSession::new(scope, kind, frame)?;
        if kind == PropertiesDropdownKind::AutoUpdate {
            sheet.auto_update_expected=Some(auto_update_review?);
        }
        if kind == PropertiesDropdownKind::SteamInput {
            let review = opening_steam_input?;
            if !review.current(current_steam_input_review(id)) {
                ui.ctx().request_repaint();
                return None;
            }
            sheet.steam_input_review = Some(review);
        }
        sheet.back = Some(PropertiesPickerReturn::capture(
            bp, ui.ctx(), scope, f.app.state.launch_epoch, kind.origin(id),
        ));
        if kind.requires_preference_key() {
            sheet.preference_key = Some(property_preference_key(
                bp, ui, id, dropdown_owner, &f.app.state, has_inline_confirm,
            )?);
        }
        Some(sheet)
    });
    #[cfg(target_os = "linux")]
    let compat_open = bp.manage.gap5_tools.is_some();
    #[cfg(not(target_os = "linux"))]
    let compat_open = false;
    let retain_parent = new_sheet.is_some() || compat_open;
    drawn.dropdown = new_sheet.is_some();
    ui.ctx().data_mut(|d| {
        if let Some(sheet) = new_sheet {
            d.insert_temp(dropdown_key, sheet);
        } else {
            d.remove::<PropertiesDropdownSession>(dropdown_key);
        }
        if let Some(fid) = pending_focus {
            d.insert_temp(pending_focus_key, fid);
        } else {
            d.remove::<Id>(pending_focus_key);
        }
    });

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if qa_tool_properties::enabled(id) && properties_owner.is_some() && has_manage_snapshot
        && qa_tool_properties::clear(bp, ui) && property_view_clear(bp, ui, id, has_inline_confirm)
        && !drawn.dropdown && !retired_dropdown && !bp.focus.moved && !focus_rebased && !controller_handoff
        && !f.lb && !f.lt && !f.rb && !f.rt && !f.x && !f.y && !f.app.exiting && !f.app.demo
        && let Some(g) = installed.as_ref()
        && let Some(copy) = qa_tool_properties::selected(id, g, &f.app.local) {
        let phase = if active_tab == GamePropertiesTab::InstalledFiles { qa_tool_properties::Phase::Installed }
            else { qa_tool_properties::Phase::Properties };
        // A new Verify/replacement can retire the displayed snapshot later in this very draw.
        let live_seq = snap.qa_verify_seq.filter(|seq| phase == qa_tool_properties::Phase::Installed
            && !op_busy && !running && !launch_pending && f.app.state.launching != Some(id)
            && with_library(f.app, f.actions, |lib,cx| lib.qa_checked_seq(cx, id, Some(g))).flatten() == Some(*seq));
        qa_tool_properties::stage(ui, &bp.focus, (bp.page_focus_epoch, bp.page_since.to_bits()), phase, Some(copy), live_seq);
    }
    let content_height = if compact {
        let frame = ui.ctx().cumulative_frame_nr();
        ui.ctx().data_mut(|d| d.insert_temp(reveal_key, (frame, 62.0 * unit)));
        (form.height() + form_below_language.top - form.top + compact_resolution_h + compact_extra_h).max(orig_view.height())
    } else if active_tab == GamePropertiesTab::InstalledFiles {
        let tail = manage::action_tail(s);
        if let Some(focused) = bp.focus.current.or(bp.preferred)
            && ["bp-manage-uninst", "bp-manage-clean-cancel", "bp-manage-clean-confirm"]
                .iter().any(|tag| focused == Id::unique((*tag, id))) {
            manage::record_action_margin(ui.ctx(), id, tail);
        }
        (y - top + tail).max(orig_view.height())
    } else { (y - top + 36.0 * s).max(orig_view.height()) };
    let scroll = bp.scroller("page").pos;
    capture_parent_ink(ui, live_scope.filter(|_| retain_parent),
        parent_first, orig_view, orig_s, content_height, scroll);
    content_height
}

#[cfg(test)]
mod tests {
    #[test]
    fn w52_detail_dlc_destination_survives_refresh_once_without_replaying_input() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let (owner, epoch, app) = (8, 3, 42);
        let opener = Id::new("fixture-detail-dlc-row");
        bp.open(Page::Game(app), 1.0);
        bp.steam_detail_tab = super::super::detail::DetailTab::YourStuff;
        bp.focus.current = Some(opener);
        let source_visit = bp.page_focus_epoch;
        let source_arrived = bp.page_since.to_bits();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 640.0));
        ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() }, |ui| {
            open_detail_dlc_properties(&mut bp, ui, owner, epoch, app, source_visit, source_arrived, 2.0);
        }).textures_delta.clear();
        assert_eq!(bp.page(), Page::GameManage(app));
        assert_eq!(bp.page_focus_epoch, source_visit.wrapping_add(1));
        let mut witnessed = None;
        ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() }, |ui| {
            let request = take_detail_dlc_destination(&ctx).expect("real source opens a single destination");
            witnessed = Some(request);
            assert!(take_detail_dlc_destination(&ctx).is_none());
            assert!(!detail_dlc_destination_current(request, &ctx, &bp, owner+1, epoch, app, true, true));
            assert!(!detail_dlc_destination_current(request, &ctx, &bp, owner, epoch+1, app, true, true));
            assert!(!detail_dlc_destination_current(request, &ctx, &bp, owner, epoch, app+1, true, true));
            assert!(!detail_dlc_destination_current(request, &ctx, &bp, owner, epoch, app, true, false));
            assert!(!detail_dlc_destination_current(request, &ctx, &bp, owner, epoch, app, false, true));
            let future = DetailDlcDestination { frame: request.frame.saturating_add(100), ..request };
            assert!(!detail_dlc_destination_current(future, &ctx, &bp, owner, epoch, app, true, true));
            // No installed source: this is a synthetic, IO-free normal refresh.
            bp.manage.refresh_if_needed(app, None, &[], false);
            assert_eq!(bp.manage.property_tab, GamePropertiesTab::General);
            bp.focus.begin(ui, None, true);
            assert!(restore_detail_dlc_destination(&ctx, &mut bp, Some(request), owner, epoch, app, true, true));
            assert_eq!(bp.manage.property_tab, GamePropertiesTab::Dlc);
            assert_eq!(bp.focus.current, Some(GamePropertiesTab::Dlc.id()));
            assert!(!bp.focus.take_press());
            assert!(restore_detail_dlc_destination(&ctx, &mut bp, None, owner, epoch, app, false, true));
            assert!(bp.manage.dlc_draft.is_none() && bp.manage.dlc_plan.is_none());
            let tabs = visible_property_tabs(true, false);
            let layout = compute_properties_layout(screen, 1.0);
            let profile = RailProfile::for_view(screen.size().into(), screen.size().into(), 1.0,
                ctx.pixels_per_point(), Some(false));
            assert_eq!(profile, RailProfile::OdinWide);
            assert_eq!(RailProfile::for_view(screen.size().into(), screen.size().into(), 1.0,
                ctx.pixels_per_point(), None), RailProfile::Existing);
            assert!(paint_properties_left_rail(ui, &mut bp.focus, layout, (app, "Fixture"),
                bp.manage.property_tab, tabs, false, (1.0, 1.0), profile).is_none());
        }).textures_delta.clear();
        let request = witnessed.unwrap();
        for _ in 0..3 {
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        }
        ctx.run_ui(egui::RawInput::default(), |_| {
            assert!(!detail_dlc_destination_current(request, &ctx, &bp, owner, epoch, app, true, true));
            assert!(!restore_detail_dlc_destination(&ctx, &mut bp, None, owner, epoch, app, false, true));
        }).textures_delta.clear();
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Game(app));
        assert_eq!(bp.focus.current, Some(opener));
        bp.open(Page::GameManage(app), 4.0); // Ordinary Properties entry.
        bp.manage.refresh_if_needed(app, None, &[], false);
        ctx.run_ui(egui::RawInput::default(), |_| {
            assert!(!detail_dlc_destination_current(request, &ctx, &bp, owner, epoch, app, true, true));
            assert!(!restore_detail_dlc_destination(&ctx, &mut bp, None, owner, epoch, app, true, true));
        }).textures_delta.clear();
        assert_eq!(bp.manage.property_tab, GamePropertiesTab::General);
    }

    #[test]
    fn w52_dlc_edit_requires_current_copy_and_manifest_baseline() {
        use DlcEditCopy::{None as Missing, Unverified, Verified};
        let original = model::InstalledGame {
            app_id: 42, name: "fixture".into(), library: "fixture/A".into(),
            install_dir: "fixture/A/steamapps/common/game".into(), size_on_disk: 32,
            state: model::InstallState::Installed, last_updated: Some(1), last_update_bytes: None,
            last_played: None, playtime_minutes: None,
        };
        let depots = [local::manage::InstalledDepot { depot: 1, manifest: 2, size: 20, dlc_app: None }];
        let copies = [original.clone()];
        assert_eq!(dlc_edit_copy(42, None, &[], true, 0, &[]), Missing);
        assert_eq!(dlc_edit_copy(42, None, &[], false, 0, &[]), Unverified);
        assert_eq!(dlc_edit_copy(42, None, &copies, true, 0, &[]), Unverified);
        assert_eq!(dlc_edit_copy(42, Some(&original), &copies, true, 2, &depots), Verified);
        assert_eq!(dlc_edit_copy(42, Some(&original), &copies, false, 2, &depots), Unverified);
        assert_eq!(dlc_edit_copy(42, Some(&original), &copies, true, 0, &depots), Unverified);
        assert_eq!(dlc_edit_copy(42, Some(&original), &copies, true, 2, &[]), Unverified);
        assert_eq!(dlc_edit_copy(42, Some(&original), &[original.clone(), original.clone()], true, 2, &depots), Unverified);
        let mut changed = original.clone();
        changed.last_updated = Some(4);
        assert_eq!(dlc_edit_copy(42, Some(&original), &[changed], true, 2, &depots), Unverified);
        assert_eq!(dlc_edit_copy(43, Some(&original), &copies, true, 2, &depots), Unverified);
        let invalid = [local::manage::InstalledDepot { depot: 1, manifest: 0, size: 20, dlc_app: None }];
        assert_eq!(dlc_edit_copy(42, Some(&original), &copies, true, 2, &invalid), Unverified);
    }

    #[test]
    fn w52_dlc_revealed_input_requires_same_copy_choices_and_catalog() {
        use crate::builtin::library::{DlcDraft, DlcDraftScope};
        let mut state = manage::ManageState::default();
        state.dlc_draft = Some(DlcDraft {
            scope: DlcDraftScope { owner: 8, epoch: 3, app: 7, visit: 9, native: true,
                source: Some(("A".into(), "A/Game".into(), 10, Some(12))) },
            last_frame: 1, baseline_enabled: Default::default(), baseline_disabled: Default::default(),
            enabled: Default::default(), disabled: Default::default(),
            branch: "public".into(), language: "english".into(),
        });
        let mut app = model::OwnedApp { app_id: 7, depots: vec![model::DepotInfo {
            id: 12, dlc_app: Some(42), manifests: vec![("public".into(), 11, 80)], ..Default::default()
        }], ..Default::default() };
        let rows = [(42, "Fixture".to_owned())];
        let key = |state: &manage::ManageState, app: &model::OwnedApp| dlc_content_identity(state, &rows, Some(app));
        let first = key(&state, &app);
        state.dlc_draft.as_mut().unwrap().last_frame += 1;
        assert_eq!(first, key(&state, &app));
        assert_ne!(first, dlc_content_identity(&state, &[], Some(&app)));
        let mut gate = CompleteRowInput::default();
        assert!(!gate.observe(Some(first), 1, false, false, false, false));
        assert!(gate.observe(Some(first), 2, true, true, false, false));
        state.dlc_draft.as_mut().unwrap().scope.source.as_mut().unwrap().0 = "B".into();
        let moved = key(&state, &app);
        assert_ne!(first, moved);
        assert!(!gate.observe(Some(moved), 3, false, false, true, false));
        assert!(!gate.pointer_press);
        state.dlc_draft.as_mut().unwrap().set(42, true);
        let selected = key(&state, &app);
        assert_ne!(moved, selected);
        app.depots[0].manifests[0].1 += 1;
        assert_ne!(selected, key(&state, &app));
    }

    #[test]
    fn w52_dlc_payload_keeps_sibling_disk_bytes_and_saved_choices_separate() {
        use crate::builtin::library::GameManageSnapshot;
        let mut snap = GameManageSnapshot::default();
        snap.enabled_dlc.insert(7);
        snap.disabled_dlc.insert(8);
        let depot = |depot, manifest, size, dlc_app| local::manage::InstalledDepot {
            depot, manifest, size, dlc_app,
        };
        let rows = [
            depot(10, 1, 100_000, None), // parent files
            depot(11, 1, 1024, Some(7)),
            depot(12, 1, 512, Some(7)),
            depot(13, 1, 32, Some(8)),    // files present, preference disabled
            depot(14, 1, 0, Some(9)),    // zero also represents missing manifest size
            depot(15, 0, 4096, Some(10)), // no valid file receipt
        ];
        let read = |child, has_copy, declared| dlc_payload_readout(child, has_copy, declared, &rows, &snap);
        assert_eq!(read(7, true, true), DlcPayloadReadout { installed: true, disk_bytes: Some(1536), saved_enabled: true });
        assert_eq!(read(8, true, true), DlcPayloadReadout { installed: true, disk_bytes: Some(32), saved_enabled: false });
        assert_eq!(read(9, true, true), DlcPayloadReadout { installed: true, disk_bytes: None, saved_enabled: true });
        assert_eq!(read(10, true, true), DlcPayloadReadout { installed: false, disk_bytes: None, saved_enabled: false });
        assert_eq!(read(11, true, false), DlcPayloadReadout { installed: false, disk_bytes: None, saved_enabled: true });
        assert_eq!(read(7, false, true).disk_bytes, None, "no copy must not inherit old depot bytes");
        let ambiguous = [depot(42, 1, 10, Some(7)), depot(42, 1, 10, Some(8))];
        assert_eq!(dlc_payload_readout(7, true, true, &ambiguous, &snap).disk_bytes, None);
    }

    #[test]
    fn w52_dlc_payload_retired_gesture_cannot_move_to_a_sibling_or_other_parent() {
        let ctx = egui::Context::default();
        let row = dlc_payload_row_id(50, 51);
        let sibling = dlc_payload_row_id(50, 52);
        let other_parent = dlc_payload_row_id(60, 51);
        assert_ne!(row, sibling);
        assert_ne!(row, other_parent);
        let scope = Id::new(("synthetic-dlc", 50, 51));
        let mut input = CompleteRowInput::default();
        assert!(!input.observe(Some(scope), 1, false, false, false, false));
        assert!(input.observe(Some(scope), 2, true, true, false, false));
        assert!(input.pointer_press);
        ctx.data_mut(|data| data.insert_temp(row.with("complete-row-input"), input));
        retire_dlc_payload_input(&ctx, row);
        for id in [row, sibling, other_parent] {
            let mut gate = ctx.data(|data| data.get_temp::<CompleteRowInput>(id.with("complete-row-input")))
                .unwrap_or_default();
            assert!(!gate.observe(Some(scope.with(id)), 3, false, false, true, false));
            assert!(!gate.pointer_press, "a stale release cannot edit a DLC row");
        }
    }

    #[test]
    fn w52_dlc_review_keeps_the_full_warning_before_the_buttons() {
        let ctx = egui::Context::default();
        let detail = "A long review with installation and removal details. ".repeat(7);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.25, 1.5] {
                let (offset, text) = dlc_review_text(ui.painter(), &detail, 340.0, s);
                assert_eq!(text.job.text, detail);
                assert!(!text.elided && text.size().y > 76.0 * s);
                assert!(text.size().x + offset <= 340.0);
            }
        }).textures_delta.clear();
    }

    #[test]
    fn w33_unknown_internal_display_keeps_neutral_inside_outline() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 200.0));
        let row = Rect::from_min_size(pos2(24.0, 32.0), vec2(360.0, 56.0));
        let reason = "Fixture readback unavailable";
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_unknown_internal_display(ui, row, screen, reason, 1.0),
        );
        output.textures_delta.clear();
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape,
            egui::Shape::Rect(rect)
                if rect.stroke == Stroke::new(1.0, SpPalette::GREYNEUTRAL_11)
                    && rect.stroke_kind == egui::StrokeKind::Inside
                    && rect.fill == Color32::TRANSPARENT
        )));
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == reason
        )));
    }

    #[test]
    fn w14_complete_row_requires_previous_full_frame_and_same_pointer_press(){
        let a=Id::new("scope-a");let b=Id::new("scope-b");let mut gate=CompleteRowInput::default();
        assert!(!gate.observe(Some(a),1,false,false,false,false));
        assert!(!gate.observe(Some(a),1,false,false,false,false));
        assert!(gate.observe(Some(a),2,false,false,false,false));
        assert!(gate.observe(Some(a),3,true,true,false,false));assert!(gate.pointer_press);
        assert!(!gate.observe(Some(b),4,false,false,true,false));assert!(!gate.pointer_press);
        assert!(!gate.observe(None,5,false,false,false,false));
        assert!(!gate.observe(Some(a),6,false,false,false,false));
        assert!(gate.observe(Some(a),7,false,false,false,false));
        assert!(!gate.observe(Some(a),8,true,true,false,true));assert!(!gate.pointer_press);
        let full=Rect::from_min_max(pos2(0.,0.),pos2(100.,100.));
        let clipped=Rect::from_min_max(pos2(0.,0.),pos2(99.,100.));
        assert!(complete_row_clip(full,full));assert!(!complete_row_clip(full,clipped));
    }



    fn w43_quota_begin(state: &mut client::State, app_id: AppId, read: u64) {
        let (owner, epoch) = (state.steam_id, state.launch_epoch);
        state.apply(&client::Event::CloudSyncing { app_id });
        state.apply(&client::Event::CloudQuotaReadStarted { owner, epoch, app_id, read });
    }

    fn w43_quota_report(state: &mut client::State, app_id: AppId, used: u64) {
        state.apply(&client::Event::CloudReport {
            report: model::CloudReport {
                app_id, finished: 1, cloud_bytes: used, ..Default::default()
            },
            held_launch: None,
        });
    }

    fn w43_quota_finish(state: &mut client::State, app_id: AppId, read: u64, limit: Option<u64>) {
        let (owner, epoch) = (state.steam_id, state.launch_epoch);
        state.apply(&client::Event::CloudQuotaReadFinished { owner, epoch, app_id, read, limit });
    }

    #[test]
    fn w43_properties_quota_requires_current_paired_capacity() {
        const APP: AppId = 81;
        const OTHER: AppId = 82;
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "quota-fixture".into();
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.apps = Some([APP, OTHER].map(|app_id| (app_id, model::OwnedApp {
            app_id,
            cloud: Some(model::CloudConfig { quota: 900, ..Default::default() }),
            ..Default::default()
        })).into_iter().collect());
        assert_eq!(properties_cloud_quota(&state, APP), None, "PICS alone is not telemetry");
        w43_quota_begin(&mut state, APP, 1);
        w43_quota_report(&mut state, APP, 120);
        w43_quota_finish(&mut state, APP, 2, Some(500));
        state.apply(&client::Event::CloudQuotaReadFinished {
            owner: 8, epoch: 9, app_id: APP, read: 1, limit: Some(500),
        });
        assert_eq!(properties_cloud_quota(&state, APP), None, "wrong read or account");
        w43_quota_finish(&mut state, APP, 1, Some(500));
        assert_eq!(properties_cloud_quota(&state, APP), Some((120, 380)));
        assert_eq!(properties_cloud_quota(&state, OTHER), None, "cannot borrow the other game's sample");
        state.cloud_pending.insert(APP);
        assert_eq!(properties_cloud_quota(&state, APP), None, "do not mask pending saves");
        state.cloud_pending.remove(&APP);
        w43_quota_begin(&mut state, OTHER, 2);
        w43_quota_report(&mut state, OTHER, 0);
        w43_quota_finish(&mut state, OTHER, 2, Some(0));
        assert_eq!(properties_cloud_quota(&state, OTHER), Some((0, 0)), "real zeros are not missing");
        assert_eq!(properties_cloud_quota(&state, APP), Some((120, 380)));
        w43_quota_begin(&mut state, APP, 3);
        assert_eq!(properties_cloud_quota(&state, APP), None, "new read retires the previous pair");
        w43_quota_report(&mut state, APP, 120);
        w43_quota_finish(&mut state, APP, 3, None);
        assert_eq!(properties_cloud_quota(&state, APP), None, "missing limit cannot inherit PICS");
        w43_quota_begin(&mut state, APP, 4);
        w43_quota_report(&mut state, APP, 120);
        w43_quota_finish(&mut state, APP, 4, Some(90));
        assert_eq!(properties_cloud_quota(&state, APP), Some((120, 0)), "over-limit cannot underflow");
        state.apply(&client::Event::Link(client::Link::Offline));
        assert_eq!(properties_cloud_quota(&state, APP), None);
        assert_eq!(properties_cloud_quota(&state, OTHER), None);
        state.apply(&client::Event::Link(client::Link::Online));
        assert_eq!(properties_cloud_quota(&state, APP), None, "reconnect does not revive old metadata");
    }

    // Render the production page, not stand-in focus items. The application's
    // constructor chooses its transport from argv, so select its isolated demo
    // transport in a child instead of mutating process-wide config in other tests.
    #[test]
    fn wave7_draw_properties_multiframe() {
        run_properties_frames_fixture(false);
    }

    #[test]
    fn w105_general_cloud_real_multiframe() {
        run_properties_frames_fixture(true);
    }

    fn run_properties_frames_fixture(cloud_only: bool) {
        const CHILD: &str = "AURORA_WAVE7_PROPERTIES_TEST_CHILD";
        const DONE: &str = "WAVE7_REAL_PROPERTIES_FRAMES_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let fixture = if cloud_only { "w105_general_cloud_real_multiframe" } else { "wave7_draw_properties_multiframe" };
            let test = format!("{module}::{fixture}");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            // libtest accepts the preview flags as --skip operands. SteamApp
            // and begin_demo_preview still see each flag as a separate argv.
            command.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                command.env(key, home.path());
            }
            let out = command.output().expect("run isolated exact Properties test executable");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE)
                && (!cloud_only || stdout.contains("W105_REAL_GENERAL_CLOUD_TRAVERSAL_OK")),
                "isolated Properties fixture {test} exited {}: {stdout}\n{}",
                out.status, String::from_utf8_lossy(&out.stderr));
            return;
        }

        let profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("must never construct a live client");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        #[cfg(target_os = "linux")]
        if !cloud_only {
            app.seed_properties_compatibility_fixture(profile.path());
        }
        // Select the normal presentation using synthetic account/library data.
        // The constructed client remains the demo client; the store is disabled.
        app.demo = false;
        app.prefs.cloud = true;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.steam_id = 42;
        // All native Properties controls, including Compatibility, require
        // the fixture's current login generation, not just the Cloud-only run.
        app.state.launch_epoch = 1;
        app.state.account = "properties-fixture".into();
        app.state.link = client::Link::Online;
        app.local.steam_root = profile.path().to_owned();
        let move_dest = profile.path().join("fixture-move-library");
        // W20 native copy-bound cloud rows require a real current login
        // and selected installation. Keep the entire actor isolated: this
        // custom channel cannot send Engine-only automatic CheckCloudCopy.
        let mut cloud_rx = if cloud_only {
            let epoch = app.state.launch_epoch.checked_add(1).expect("fixture login generation");
            app.state.apply(&client::Event::LaunchEpoch { owner: 42, epoch });
            assert_eq!(app.state.launch_epoch, epoch);
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            app.client = client::Client::from_sender(tx);
            Some(rx)
        } else { None };

        for (id, name, installed) in [(70300, "VVVVVV", true), (29, "BC-29", false)] {
            if cloud_only && !installed { continue; }
            app.state.apps = Some([(id, model::OwnedApp {
                app_id: id, name: name.into(), kind: "game".into(),
                supported_languages: if cloud_only { vec!["english".into(), "schinese".into()] } else { vec![] },
                cloud: Some(Default::default()), ..Default::default()
            })].into_iter().collect());
            app.local.games.clear();
            app.local.libraries.clear();
            if installed {
                let library = profile.path().join("fixture-library");
                let install_dir = library.join("steamapps").join("common").join(name);
                std::fs::create_dir_all(&install_dir).unwrap();
                std::fs::create_dir_all(move_dest.join("steamapps/common")).unwrap();
                {
                    // The real Move picker uses actual discovery identities
                    // and scanned libraries, not the legacy cached targets.
                    // Both real directories belong to the isolated demo root.
                    let path = move_dest.to_str().expect("UTF-8 fixture path")
                        .replace('\\', "\\\\").replace('"', "\\\"");
                    std::fs::write(library.join("steamapps/libraryfolders.vdf"),
                        format!(r#""libraryfolders" {{ "1" {{ "path" "{path}" }} }}"#)).unwrap();
                    if !cloud_only {
                        // The DLC editor requires a real current installed build and unique
                        // nonzero installed depot/manifest. An empty directory (and the old
                        // Linux-only identity ACF) is intentionally read-only. Seed the same
                        // isolated synthetic ACF on both platforms; do not bypass that gate.
                        std::fs::write(library.join("steamapps").join(format!("appmanifest_{id}.acf")),
                            format!(r#""AppState" {{ "appid" "{id}" "name" "{name}" "installdir" "{name}" "StateFlags" "4" "SizeOnDisk" "64" "buildid" "17" "InstalledDepots" {{ "701" {{ "manifest" "803" "size" "64" }} }} }}"#)).unwrap();
                    } else if cfg!(target_os = "linux") {
                        // Compatibility and Cloud scope capture must identify
                        // the same synthetic AppID and folder via its pinned ACF,
                        // not merely an existing directory on the volume.
                        std::fs::write(library.join("steamapps").join(format!("appmanifest_{id}.acf")),
                            format!(r#""AppState" {{ "appid" "{id}" "name" "{name}" "installdir" "{name}" "StateFlags" "4" "SizeOnDisk" "64" }}"#)).unwrap();
                    }
                    let scanned = local::load(Some(library.clone())).expect("scan isolated source and destination");
                    assert!(scanned.libraries.contains(&library));
                    assert!(scanned.libraries.contains(&move_dest));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        assert!(local::odin_storage::scanned_library(&library).is_ok(),
                            "native source identity must be scanned");
                        assert!(local::odin_storage::scanned_library(&move_dest).is_ok(),
                            "native destination identity must be scanned");
                        app.local.incomplete_scans = scanned.incomplete_scans;
                    }
                    app.local.libraries = scanned.libraries;
                }
                app.local.games.push(model::InstalledGame {
                    app_id: id, name: name.into(), install_dir, library,
                    size_on_disk: 64, last_updated: None, last_update_bytes: None,
                    last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
                });
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { app.local.installations = app.local.games.clone(); }
            if installed && !cloud_only { wave21b_review_and_shortcut_cancel(&mut app, id, &move_dest); }
            let mut bp = BigPicture::default();
            let skin = crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode;
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
            bp.sync_skin_with_ctx(&ctx);
            assert!(bp.is_steam_skin());
            if cloud_only && client::STANDALONE_ARM {
                bp.switch_tab(crate::bigpicture::Tab::Home, 0.0, false);
            }
            bp.open(Page::GameManage(id), 0.0);
            let general = GamePropertiesTab::General;
            let compat = GamePropertiesTab::Compatibility;
            bp.focus.current = Some(general.id());
            let mut scene = PropertiesFrames { ctx: &ctx, app: &mut app, bp, id, scroll: Scroller::default(), last_labels: Vec::new() };

            if cloud_only && client::STANDALONE_ARM {
                // Home's direct Properties entry is deliberately passive.
                // Settle a real, valid copy before testing for no attempted check.
                assert!(scene.bp.direct_home_manage(id));
                scene.frame(None, false, 0);
                scene.frame(None, false, 0);
                let selection = &scene.bp.manage.cloud_selection;
                assert!(!selection.ready(ctx.cumulative_frame_nr()));
                assert!(selection.source().is_none(), "cold quota must not pin or scan a save directory");
                assert!(!selection.waiting(&scene.app.state));
                assert!(!selection.failed_request(&scene.app.state),
                    "direct Home must not attempt the automatic copy check");
                assert!(selection.report(&scene.app.state).is_none());
                let rx = cloud_rx.as_mut().expect("isolated native command channel");
                while let Ok(cmd) = rx.try_recv() {
                    assert!(!matches!(cmd, Command::CloudSync { .. } | Command::CheckCloudCopy { .. }),
                        "direct Home must not dispatch cloud I/O");
                }

                // A normal Library -> Game -> Properties visit also starts with
                // metadata only. Keep the same isolated client and installed copy.
                scene.bp.switch_tab(crate::bigpicture::Tab::Library, 0.25, false);
                scene.bp.open(Page::Game(id), 0.5);
                scene.bp.open(Page::GameManage(id), 0.75);
                assert!(!scene.bp.direct_home_manage(id));
                scene.bp.focus.current = Some(general.id());
                scene.scroll = Scroller::default();
            }

            // A new real page visit has deliberately retired the previous
            // geometry. The first simultaneous edge only restores the rail,
            // not an unseen body target. Then enter on a fresh direction.
            scene.frame(Some(Dir::Right), true, 0);
            scene.at(general, Place::Bar);
            assert!(scene.bp.focus.direction_source().is_none());
            assert!(!scene.bp.focus.take_press(), "no opener A replay");
            if cloud_only && client::STANDALONE_ARM {
                // The actual first Library frame is just as passive as Home:
                // a quota visit is not consent to capture or verify a copy.
                // Exercise capture and the real failed check only after
                // file disclosure and a fresh explicit Refresh below.
                let selection = &scene.bp.manage.cloud_selection;
                assert!(selection.source().is_none(), "cold library entry is file-free");
                assert!(!selection.ready(ctx.cumulative_frame_nr()));
                assert!(!selection.failed_request(&scene.app.state),
                    "the fresh library visit has not attempted a copy check in its entry frame");
                assert!(!selection.waiting(&scene.app.state));
                assert!(selection.report(&scene.app.state).is_none());
                let rx = cloud_rx.as_mut().expect("isolated native command channel");
                while let Ok(cmd) = rx.try_recv() {
                    assert!(!matches!(cmd, Command::CloudSync { .. } | Command::CheckCloudCopy { .. } | Command::CloudDelete { .. }),
                        "fresh library entry must not dispatch cloud I/O");
                }
            }
            scene.frame(None, false, 0);
            if cloud_only && client::STANDALONE_ARM {
                // Settling geometry must not silently grant file consent.
                let selection = &scene.bp.manage.cloud_selection;
                assert!(selection.source().is_none());
                assert!(!selection.ready(ctx.cumulative_frame_nr()));
                assert!(!selection.failed_request(&scene.app.state));
                assert!(!selection.waiting(&scene.app.state));
                assert!(selection.report(&scene.app.state).is_none());
                let rx = cloud_rx.as_mut().expect("isolated native command channel");
                while let Ok(cmd) = rx.try_recv() {
                    assert!(!matches!(cmd, Command::CloudSync { .. } | Command::CheckCloudCopy { .. } | Command::CloudDelete { .. }),
                        "settled cold library entry must not dispatch file work");
                }
            }
            let first = scene.enter(general, false, installed);
            assert_eq!(scene.bp.focus.direction_source(), Some((general.id(), Place::Bar)));
            if cloud_only {
                // Actual General page, initially compact, then down through
                // every available normal Properties row. No A, no sync, no
                // toggle. The isolated demo client never sends live cloud I/O.
                if client::STANDALONE_ARM {
                    assert!(scene.bp.manage.cloud_selection.source().is_none(),
                        "Library and Home entry use the same file-free cold path");
                    assert!(!scene.bp.manage.cloud_selection.failed_request(&scene.app.state),
                        "entering General is not explicit file verification");
                    scene.frame(None,false,0);
                    let selection = &scene.bp.manage.cloud_selection;
                    assert!(selection.source().is_none());
                    assert!(!selection.ready(ctx.cumulative_frame_nr()));
                    assert!(!selection.waiting(&scene.app.state));
                    assert!(!selection.failed_request(&scene.app.state));
                    assert!(selection.report(&scene.app.state).is_none());
                }
                scene.w105_general_cloud_traversal();
                if let Some(rx) = &mut cloud_rx && client::STANDALONE_ARM {
                    scene.w105_scoped_cloud_readback(rx);
                }
                scene.w44_quota_on_a_cold_properties_frame(cloud_rx.as_mut().expect("synthetic quota channel"));
                if let Some(rx) = &mut cloud_rx {
                    while let Ok(cmd) = rx.try_recv() {
                        assert!(!matches!(cmd, Command::CloudSync { .. } | Command::CheckCloudCopy { .. }),
                            "the passive quota readout never dispatches cloud work");
                    }
                }
                println!("{DONE}");
                return;
            }
            scene.down_and_back(general, first);
            // Normal registered frame, both Right and A.
            scene.frame(None, false, 0);
            scene.enter(general, false, installed);
            scene.back_to(general);
            scene.enter(general, true, installed);
            scene.back_to(general);

            // The real Steam Play page has exactly two focusable rows on
            // either platform, for installed and uninstalled games alike.
            #[cfg(target_os = "linux")]
            {
                assert!(!scene.app.compatibility_controls_writable(),
                    "the isolated preview never gets ordinary write permission");
                assert_eq!(scene.app.compatibility_show_all(), None);
                assert_eq!(scene.app.properties_compatibility_fixture_show_all(), Some(false),
                    "focus fixture uses a genuinely persisted, read-back synthetic receipt");
            }
            scene.shoulder(1, compat);
            let tool = scene.enter(compat, false, installed);
            let all = Id::unique(("w194-compat-all", scene.app.state.steam_id, id));
            assert!(scene.bp.focus.exists(tool) && scene.bp.focus.exists(all));
            assert!(!scene.bp.focus.exists(Id::unique(("bp-manage-device-emulation", id))));
            assert!(!scene.bp.focus.exists(Id::unique(("bp-manage-device-face", id))));
            scene.frame(Some(Dir::Down), false, 0);
            scene.at(compat, Place::Page);
            assert_eq!(scene.bp.focus.current, Some(all));
            scene.frame(Some(Dir::Up), false, 0);
            scene.at(compat, Place::Page);
            assert_eq!(scene.bp.focus.current, Some(tool));
            scene.back_to(compat);
            scene.frame(None, false, 0);
            scene.enter(compat, false, installed);
            scene.down_and_back(compat, tool);
            scene.enter(compat, true, installed);
            scene.back_to(compat);

            // A real title becoming busy removes both rows without replaying A.
            // Simulate the existing queue predicate in the isolated demo client;
            // no download is started. Clearing busy permits a fresh rail entry.
            scene.enter(compat, false, installed);
            scene.app.state.download_queue.push(id);
            scene.frame(None, true, 0);
            scene.at(compat, Place::Bar);
            assert!(!scene.bp.focus.exists(tool) && !scene.bp.focus.exists(all));
            #[cfg(target_os = "linux")]
            assert!(scene.bp.manage.gap5_tools.is_none());
            scene.app.state.download_queue.retain(|&queued| queued != id);
            scene.frame(None, false, 0);
            assert_eq!(scene.enter(compat, false, installed), tool);
            scene.back_to(compat);

            // First input after LB/RB: these are real tab switches, not direct assignments.
            scene.shoulder(-1, general);
            scene.enter(general, false, installed);
            scene.shoulder(1, compat);
            scene.enter(compat, true, installed);
            scene.back_to(compat);
            scene.shoulder(-1, general);
            scene.enter(general, true, installed);

            // Reopened body: preserve the raw source even if its registration has expired.
            let body = scene.bp.focus.current;
            scene.bp.focus = Focus::default();
            scene.bp.focus.current = body;
            scene.back_to(general);
            assert!(scene.bp.focus.direction_source().is_none());
            assert_eq!(scene.bp.focus.direction_source_id(), body);
        }
        println!("{DONE}");
    }

    // Exercise the same manage::page entry as the launcher in the existing isolated demo process.
    // Only Cancel / Back is ever sent to a review, never Accept on the destructive row.
    // Uses the existing isolated demo transport of wave7_draw_properties_multiframe.
    fn w52_dlc_payload_busy_fixture(app: &mut crate::app::SteamApp, id: AppId, first: AppId, second: AppId) {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use model::DownloadPhase;
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ctx.set_pixels_per_point(1.5);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = screen.shrink2(vec2(0.0, 48.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        bp.open(Page::GameManage(id), 0.0);
        let first_key = dlc_payload_row_id(id, first);
        let second_key = dlc_payload_row_id(id, second);
        let apply = Id::unique(("bp-manage-dlc-apply", id));
        let old_name = std::mem::replace(&mut app.state.apps.as_mut().unwrap().get_mut(&first).unwrap().name,
            format!("00 {}", "Synthetic DLC with a very long title ".repeat(6)));
        let old_link = std::mem::replace(&mut app.state.link, client::Link::Online);
        let old_queue = std::mem::take(&mut app.state.download_queue);
        let old_status = app.state.downloads.remove(&id);

        let tick = |app: &mut crate::app::SteamApp, bp: &mut BigPicture, accept: bool, events: Vec<egui::Event>| {
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                focused: true, events, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, accept);
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view, pad: 24.0, now, x: false, y: false, lb: false, rb: false,
                    lt: false, rt: false, start: false, stick_scroll: 0.0 };
                let top = view.top() - bp.scroller("page").pos;
                manage::page(bp, ui, &mut f, top, id);
                let pref = bp.preferred.unwrap_or(GamePropertiesTab::Dlc.id());
                bp.focus.end(&[pref], pref);
                assert!(actions.is_empty(), "the isolated DLC fixture never dispatches work");
            }).textures_delta.clear();
        };
        tick(app, &mut bp, false, vec![]);
        // Prove the real renderer loaded the fixture's actual installation
        // metadata, not an injected draft or an assumed writable catalog.
        assert_eq!(bp.manage.installed_build.0, 17);
        assert_eq!(bp.manage.installed_build.1, "public");
        assert_eq!(bp.manage.installed_depots.len(), 1);
        let installed = &bp.manage.installed_depots[0];
        assert_eq!((installed.depot, installed.manifest, installed.size, installed.dlc_app),
            (701, 803, 64, None));
        assert_eq!(identity::viewer(&app.state), Some(app.state.steam_id));
        bp.manage.property_tab = GamePropertiesTab::Dlc;
        bp.focus.current = Some(first_key);
        tick(app, &mut bp, false, vec![]);
        tick(app, &mut bp, false, vec![]);
        assert!(bp.focus.exists(first_key) && bp.focus.exists(second_key));
        assert_eq!(bp.focus.current, Some(first_key));
        let pos = bp.focus.focused().expect("long synthetic DLC card").0.center();
        assert!(view.contains(pos));
        let pointer = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let touch = |phase| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None,
        };
        tick(app, &mut bp, false, vec![touch(egui::TouchPhase::Start), pointer(true)]);
        let before = bp.manage.dlc_draft.as_ref().unwrap().clone();
        for phase in [None, Some(DownloadPhase::Downloading), Some(DownloadPhase::Verifying)] {
            if let Some(phase) = phase {
                app.state.download_queue.clear();
                app.state.downloads.insert(id, model::DownloadStatus {
                    app_id: id, phase, downloaded: 100, download_total: 200, disk_done: 300, disk_total: 400,
                    ..Default::default()
                });
            } else {
                app.state.download_queue.push(id);
            }
            tick(app, &mut bp, true, vec![]);
            assert!(!bp.focus.exists(first_key) && !bp.focus.exists(second_key) && !bp.focus.exists(apply));
        }
        app.state.downloads.get_mut(&id).unwrap().phase = DownloadPhase::Done;
        tick(app, &mut bp, false, vec![touch(egui::TouchPhase::End), pointer(false)]);
        let after = bp.manage.dlc_draft.as_ref().unwrap();
        assert_eq!((&after.enabled, &after.disabled), (&before.enabled, &before.disabled));
        assert!(bp.focus.exists(first_key) && bp.focus.exists(second_key) && bp.manage.dlc_plan.is_none());
        app.state.link = client::Link::Offline;
        tick(app, &mut bp, true, vec![]);
        assert!(!bp.focus.exists(apply) && bp.manage.dlc_plan.is_none());

        app.state.link = old_link;
        app.state.download_queue = old_queue;
        app.state.downloads.remove(&id);
        if let Some(old) = old_status { app.state.downloads.insert(id, old); }
        app.state.apps.as_mut().unwrap().get_mut(&first).unwrap().name = old_name;
    }

    fn wave21b_review_and_shortcut_cancel(app: &mut crate::app::SteamApp, id: AppId, move_dest: &std::path::Path) {
        use crate::bigpicture::{shortcuts, steam_skin_switch::ActiveSkin, Tab};
        // Exercise the InstalledFiles receipt row on the isolated demo client. ARM64
        // only accepts copy-bound receipts, so never synthesize one on that target.
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let mut report = local::manage::VerifyReport::default();
            report.files = 283;
            report.ok = 283;
            with_library(app, &mut Vec::new(), |lib, cx| {
                extensions::Extension::on_event(lib, &client::Event::VerifyFinished { app_id: id, result: Ok(report) }, cx);
                assert_eq!(lib.game_manage_snapshot(id).verify_report, Some((283, 283, true)));
            }).expect("demo library extension");
        }
        let owner = app.state.steam_id;
        // W28 cover selection requires an actual owned property draft.
        // Seed exactly one in-memory shortcut through the already isolated demo
        // Library, with its real login event; no Steam VDF or executable is used.
        let login = client::Event::LoggedIn { steam_id: owner, account: app.state.account.clone() };
        let (cover_row, cover_draft) = with_library(app, &mut Vec::new(), |lib, cx| {
            extensions::Extension::on_event(lib, &login, cx);
            assert!(lib.bp_shortcut_count_for(owner).is_some());
            assert_eq!(lib.import_shortcuts(vec![local::shortcuts::Shortcut {
                app_id: 0x8000_0042, name: "Synthetic shortcut".into(),
                exe: "fixture-not-executed".into(), start_dir: "fixture-directory".into(),
                ..Default::default()
            }]), 1);
            let row = lib.shortcut_rows(cx).into_iter().find(|row| row.name == "Synthetic shortcut")
                .expect("actual imported fixture row");
            assert!(!row.running && row.custom_cover.is_none());
            let draft = lib.shortcut_property_draft(owner, row.key).expect("current owned draft");
            (row, draft)
        }).expect("isolated Library extension");
        let fixture_dlc: Vec<_> = (1..=15).map(|n| id + n).collect();
        let apps = app.state.apps.as_mut().unwrap();
        for &child in &fixture_dlc {
            assert!(apps.insert(child, model::OwnedApp { app_id: child, parent: Some(id), kind: "dlc".into(),
                name: format!("fixture DLC {child}"), ..Default::default() }).is_none());
        }
        w52_dlc_payload_busy_fixture(app, id, fixture_dlc[0], fixture_dlc[1]);
        for skin in ActiveSkin::ALL {
            for ((w, h), dpi) in [((1280.0, 720.0), 1.0), ((1920.0, 1080.0), 1.0),
                ((1280.0, 720.0), 1.5), ((1920.0, 1080.0), 1.5)] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ctx.set_pixels_per_point(dpi);
                paint::set_reduced_motion_ctx(&ctx, true);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(w / dpi, h / dpi));
                let view = screen.shrink2(vec2(0.0, 48.0));
                let mut bp = BigPicture::default();
                bp.skin.set_skin(skin);
                bp.sync_skin_with_ctx(&ctx);
                bp.open(Page::GameManage(id), 0.0);
                // On ARM64 Linux (`STANDALONE_ARM`), DLC apply review is gated behind `online()`;
                // keep the synthetic session online while opening/cancelling inline reviews (zero I/O).
                let saved_link = app.state.link;
                app.state.link = client::Link::Online;
                let mut tick = |bp: &mut BigPicture, accept| {
                    let mut result = (0.0, None);
                    let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                    ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                        focused: true, ..Default::default() }, |ui| {
                        bp.focus.begin(ui, None, accept);
                        let mut actions = Vec::new();
                        let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                            s: 1.0, view, pad: 24.0, now, x: false, y: false, lb: false, rb: false,
                            lt: false, rt: false, start: false, stick_scroll: 0.0 };
                        let top = view.top() - bp.scroller("page").pos;
                        let height = manage::page(bp, ui, &mut f, top, id);
                        let preferred = bp.preferred.unwrap_or(GamePropertiesTab::General.id());
                        bp.focus.end(&[preferred], preferred);
                        result = (height, bp.focus.focused().map(|(rect, _)| rect));
                        assert!(actions.is_empty(), "cancellation must not enqueue a library action");
                    }).textures_delta.clear();
                    result
                };
                tick(&mut bp, false);
                let move_dest = move_dest.to_owned();
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                { bp.manage.move_targets = vec![(move_dest.clone(), Some(1 << 30))]; }
                bp.manage.property_tab = GamePropertiesTab::InstalledFiles;
                // The current Installed Files page has explicit, mutually-exclusive Move
                // and Manage panels. Traverse their real focus targets; do not fabricate a
                // flat destination or uninstall row before its parent is opened.
                macro_rules! reveal_fixture_row {
                    ($row:expr, $label:literal) => {{
                        let row = $row;
                        bp.focus.current = Some(row);
                        let actual_scroll = bp.scroller("page").pos;
                        let (height, rect) = tick(&mut bp, false);
                        let offset = (actual_scroll + rect.expect($label).center().y - view.center().y)
                            .clamp(0.0, (height - view.height()).max(0.0));
                        bp.scroller("page").pos = offset;
                        bp.scroller("page").target = offset;
                        let (_, revealed) = tick(&mut bp, false);
                        assert!(bp.focus.exists(row), "missing real {}", $label);
                        assert_eq!(bp.focus.current, Some(row));
                        assert!(view.contains_rect(revealed.expect($label)), "clipped {}", $label);
                        offset
                    }};
                }
                let move_id = Id::unique(("bp-manage-move", id, &move_dest));
                let opener = Id::unique(("bp-manage-uninst", id));
                let cancel = Id::unique(("bp-manage-uninst-cancel", id));
                // manage::page dispatches to two real renderers. Aurora retains
                // flat rows; SteamGameMode alone owns the new scoped subpanels.
                let steam = bp.is_steam_skin();
                assert_eq!(steam, skin == ActiveSkin::SteamGameMode);
                if steam {
                    let move_picker = Id::unique(("bp-installed-move-picker", id));
                    let move_back = move_picker.with("back");
                    reveal_fixture_row!(move_picker, "Steam Move picker entry");
                    assert!(!bp.focus.exists(move_id), "destination must not precede its owner");
                    tick(&mut bp, true);
                    tick(&mut bp, false);
                    assert!(bp.focus.exists(move_back), "real Move picker opened");
                    assert!(!bp.focus.exists(move_picker), "parent cannot be a second action owner");
                    reveal_fixture_row!(move_id, "entire real Steam Move row after reveal");
                    // Never confirm Move. Explicitly cancel the real picker and check its return.
                    reveal_fixture_row!(move_back, "Move picker cancel");
                    tick(&mut bp, true);
                    tick(&mut bp, false);
                    assert!(bp.focus.exists(move_picker));
                    assert_eq!(bp.focus.current, Some(move_picker));
                    assert!(!bp.focus.exists(move_id));
                } else {
                    // Original Aurora page regressions remain tested exactly.
                    reveal_fixture_row!(move_id, "entire real Aurora Move row after reveal");
                }
                bp.scroller("page").pos = 0.0;
                bp.scroller("page").target = 0.0;
                if steam {
                    let manage_picker = Id::unique(("bp-installed-manage-picker", id));
                    let manage_back = manage_picker.with("back");
                    reveal_fixture_row!(manage_picker, "Steam Manage picker entry");
                    assert!(!bp.focus.exists(opener), "uninstall must not precede its owner");
                    tick(&mut bp, true);
                    tick(&mut bp, false);
                    assert!(bp.focus.exists(manage_back), "real Manage picker opened");
                    assert!(!bp.focus.exists(move_id), "Move and Manage must not share an action owner");
                }
                let offset = reveal_fixture_row!(opener, "entire uninstall row after reveal");
                if !steam {
                    assert!(bp.focus.exists(move_id), "Aurora still exposes the original move row");
                }
                tick(&mut bp, true);
                assert!(bp.manage.confirm_uninstall);
                let mut active = tick(&mut bp, false).1;
                if active.is_none() && bp.is_steam_skin() {
                    // SteamGameMode's opening guard frame pauses live modal targets until the requested repaint.
                    assert!(!bp.focus.exists(opener), "background cannot be a second action owner");
                    active = tick(&mut bp, false).1;
                }
                assert_eq!(bp.focus.current, Some(cancel));
                assert!(screen.contains_rect(active.unwrap()));
                assert!(!bp.focus.exists(opener), "background cannot be a second action owner");
                bp.scroller("page").pos = 0.0; // Reproduce the host clamping its retired view.
                bp.scroller("page").target = 0.0;
                bp.back(2.0);
                tick(&mut bp, false);
                assert_eq!(bp.focus.current, Some(opener));
                assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (offset, offset));
                assert!(!bp.manage.confirm_uninstall);
                bp.manage.property_tab = GamePropertiesTab::Dlc;
                let apply = Id::unique(("bp-manage-dlc-apply", id));
                bp.focus.current = Some(apply);
                let (height, rect) = tick(&mut bp, false);
                let at = bp.scroller("page").pos;
                let offset = (at + rect.expect("real DLC Apply row").center().y - view.center().y)
                    .clamp(0.0, (height - view.height()).max(0.0));
                bp.scroller("page").pos = offset;
                bp.scroller("page").target = offset;
                // A moved/clipped DLC row cannot immediately execute. First register the
                // complete revealed row in neutral frames on the isolated synthetic client.
                let (_, revealed) = tick(&mut bp, false);
                assert_eq!(bp.focus.current, Some(apply));
                assert!(view.contains_rect(revealed.expect("entire DLC Apply row after reveal")));
                assert!(bp.manage.dlc_plan.is_none(), "revealing must not apply DLC");
                let (_, settled) = tick(&mut bp, false);
                assert_eq!(bp.focus.current, Some(apply));
                assert!(view.contains_rect(settled.expect("settled DLC Apply row")));
                tick(&mut bp, true);
                assert!(bp.manage.dlc_plan.is_some());
                tick(&mut bp, false);
                assert_eq!(bp.focus.current, Some(Id::unique(("bp-manage-dlc-cancel", id))));
                bp.scroller("page").pos = 0.0;
                bp.back(2.2);
                tick(&mut bp, false);
                assert!(bp.manage.dlc_plan.is_none());
                assert_eq!(bp.focus.current, Some(apply));
                assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (offset,offset));
                drop(tick);
                app.state.link = saved_link;

                // Actual shortcut cover picker: choose no file, cancel, and recover the
                // original search and owned row. No mutation after setup or system picker.
                bp.switch_tab(Tab::Library, 3.0, false);
                bp.library_query = "fixture query".into();
                let row = &cover_row;
                let unbound = crate::builtin::library::ShortcutRow { key: Id::unique("unbound synthetic shortcut"),
                    name: "Unbound fixture row".into(), running: false, custom_cover: None };
                ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let mut actions = Vec::new();
                    let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                        view, pad: 24.0, now: 3.1, x: false, y: false, lb: false, rb: false,
                        lt: false, rt: false, start: false, stick_scroll: 0.0 };
                    assert!(!shortcuts::open_cover_browser(&mut bp, ui, &mut f, &unbound));
                    assert!(bp.shortcut_picker.is_none());
                    assert_eq!(bp.library_query, "fixture query");
                    assert!(shortcuts::open_cover_browser(&mut bp, ui, &mut f, row));
                    bp.back(3.2);
                    assert!(bp.shortcut_picker.is_none() && f.actions.is_empty());
                    assert_eq!(bp.focus.current, Some(row.key));
                    assert_eq!(bp.library_query, "fixture query");
                    assert_eq!(with_library(f.app, f.actions, |lib, _|
                        lib.shortcut_property_draft(owner, row.key)).flatten().as_ref(), Some(&cover_draft));
                }).textures_delta.clear();
                bp.open(Page::GameManage(id), 4.0);
                let mut draft = manage::LaunchEdit::new(id, owner, "saved".into());
                draft.text = "unsaved provisional edit".into();
                bp.manage.launch = Some(draft);
                assert!(bp.close_osk());
                assert!(bp.manage.launch.is_none());
            }
        }
        for child in fixture_dlc { app.state.apps.as_mut().unwrap().remove(&child); }
    }

    struct PropertiesFrames<'a> {
        ctx: &'a egui::Context,
        app: &'a mut crate::app::SteamApp,
        bp: BigPicture,
        id: AppId,
        scroll: Scroller,
        last_labels: Vec<String>,
    }

    impl PropertiesFrames<'_> {
        // Each call supplies exactly one input to a fresh egui frame. Settle the
        // real Scroller at its reveal target rather than depending on wall time.
        fn frame(&mut self, dir: Option<Dir>, a: bool, shoulder: i8) -> bool {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let view = Rect::from_min_max(pos2(0.0,76.0), pos2(screen.right(),screen.bottom()-72.0));
            let now = 1.0 + self.ctx.cumulative_frame_nr() as f64 / 60.0;
            let mut compact = false;
            let mut out = self.ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                crate::bigpicture::qa_state::begin_explicit_labels(true);
                self.bp.focus.begin(ui, dir, a);
                let mut content = menu::clipped_child(ui, view, view);
                let mut actions = Vec::new();
                let mut f = Frame {
                    app: &mut *self.app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.8, view, pad: 32.0, now, x: false, y: false, lt: false, rt: false,
                    lb: shoulder < 0, rb: shoulder > 0, start: false, stick_scroll: 0.0,
                };
                let height = draw_properties(&mut self.bp, &mut content, &mut f,
                    view.top() - self.scroll.pos, self.id);
                let margin = general_reveal_margin(self.ctx, &Page::GameManage(self.id));
                compact = margin.is_some();
                // Real global header Search ID, registered after Properties
                // like chrome::draw_top_bar. QA064 shows this header focused.
                self.bp.focus.item(ui, chrome::top_search_id(),
                    Rect::from_min_size(pos2(screen.right() - 440.0, 0.0), vec2(57.0, 57.0)),
                    screen, Place::Bar);
                let tab = self.bp.manage.property_tab.id();
                self.bp.focus.end(&[self.bp.preferred.unwrap_or(tab)], tab);
                if self.bp.focus.moved && let Some((row, Place::Page)) = self.bp.focus.focused() {
                    let top = row.top() - view.top() + self.scroll.pos;
                    self.scroll.reveal(top, top + row.height(), view.height(), margin.unwrap_or(view.height()*0.2));
                }
                self.scroll.clamp(height, view.height());
                self.scroll.pos = self.scroll.target;
                assert!(actions.is_empty(), "navigation must not submit any action");
            });
            self.last_labels = collect_text_strings(&out.shapes);
            out.textures_delta.clear();
            compact
        }

        fn w105_assert_row(&self, expected: Id, label: &str) {
            self.at(GamePropertiesTab::General, Place::Page);
            assert_eq!(self.bp.focus.current, Some(expected), "wrong focus for {label}");
            let (r, _) = self.bp.focus.focused().expect("actual row");
            assert_eq!(crate::bigpicture::qa_state::lookup_explicit_label(Some(expected), r).as_deref(),
                Some(label), "missing/wrong real QA label for {label}");
        }

        fn w105_general_cloud_traversal(&mut self) {
            let id = self.id;
            let overlay = Id::unique(("bp-manage-overlay", id));
            let language = Id::unique(("bp-manage-language", id));
            let cloud = Id::unique(("bp-manage-cloud-toggle", id));
            let legacy_refresh = Id::unique(("bp-manage-cloud-check", id));
            let legacy_sync = Id::unique(("bp-manage-cloud-sync", id));
            let selection = &self.bp.manage.cloud_selection;
            if client::STANDALONE_ARM {
                assert!(selection.source().is_none(), "original file controls are explicitly disclosed later");
            }
            let scope = selection.touch_scope(client::STANDALONE_ARM, None);
            let refresh = manage::cloud_properties_row_id("bp-manage-cloud-check", id, scope);
            let sync = manage::cloud_properties_row_id("bp-manage-cloud-sync", id, scope);
            if client::STANDALONE_ARM {
                assert_ne!(refresh, legacy_refresh);
                assert_ne!(sync, legacy_sync);
            }
            self.w105_assert_row(overlay, t!("Enable the Steam Overlay while in-game"));
            // Real picker is available even before expanding; the native cloud actions are not.
            assert!(self.bp.focus.exists(language), "compact General must register its language selector");
            assert!(!self.bp.focus.exists(refresh) && !self.bp.focus.exists(sync));
            let mut rows = vec![(language, t!("Language"))];
            #[cfg(target_os = "linux")]
            rows.extend([
                (Id::unique(("bp-manage-resolution", id)), t!("Maximum game resolution")),
                (Id::unique(("bp-manage-resolution-internal", id)), t!("Apply to internal display")),
            ]);
            let game = &self.app.state.apps.as_ref().expect("fixture apps")[&id].name;
            let compact_cloud = t!("Keep {game} saves in Steam Cloud", game = game);
            let retry_failed = selection.failed_request(&self.app.state);
            assert!(!retry_failed, "entry is not a failed file verification");
            let (mut actual_refresh, mut actual_sync) = (refresh, sync);
            let retry_hint = t!("Cloud not verified. Retry in More options.");
            let refresh_label = if retry_failed { t!("Retry cloud verification") } else { t!("Refresh cloud files") };
            rows.extend([(cloud, t!("Keep saves in sync with Steam Cloud")),
                (refresh, refresh_label), (sync, t!("Sync now"))]);
            for &(row, label) in &rows {
                let compact = self.frame(Some(Dir::Down), false, 0);
                if row == refresh && client::STANDALONE_ARM {
                    self.frame(None, false, 0);
                    let file = &self.bp.manage.cloud_selection;
                    let source = file.source().expect("explicit disclosure binds the fixture");
                    assert_eq!(source.app_id(), id);
                    assert_eq!(source.install_dir(), self.app.local.games[0].install_dir.as_path());
                    actual_refresh = manage::cloud_properties_row_id("bp-manage-cloud-check", id, file.touch_scope(true, None));
                    actual_sync = manage::cloud_properties_row_id("bp-manage-cloud-sync", id, file.touch_scope(true, None));
                }
                let row = if row == refresh { actual_refresh } else if row == sync { actual_sync } else { row };
                let (refresh, sync) = (actual_refresh, actual_sync);
                if row == refresh || row == sync {
                    assert!(!compact, "Down from Cloud must reveal the real expanded form");
                    if client::STANDALONE_ARM {
                        assert!(!self.bp.focus.exists(legacy_refresh));
                        assert!(!self.bp.focus.exists(legacy_sync));
                    }
                    self.w105_assert_row(row, label);
                    if row == refresh {
                        assert!(!self.frame(None, false, 0));
                        self.w105_assert_row(row, label);
                        let (rect, _) = self.bp.focus.focused().expect("revealed Refresh row");
                        assert!(rect.top() >= 76.0 && rect.bottom() <= 1008.0,
                            "Down must expose the whole real Refresh control: {rect:?}");
                        assert!(!self.last_labels.iter().any(|text| text == retry_hint),
                            "expanded General must not point back to More options");
                        if client::STANDALONE_ARM {
                            // A real busy-state change retires the file row, rather
                            // than making the previous focused check actionable.
                            assert!(self.app.state.cloud_syncing.insert(id));
                            self.frame(None, false, 0);
                            assert!(!self.bp.focus.exists(refresh) && !self.bp.focus.exists(sync));
                            assert_ne!(self.bp.focus.current, Some(refresh));
                            assert!(!self.last_labels.iter().any(|text| text == retry_hint));
                            assert!(self.app.state.cloud_syncing.remove(&id));
                            self.bp.focus.current = Some(refresh);
                            self.frame(None, false, 0);
                            self.w105_assert_row(refresh, refresh_label);
                        }
                    }
                } else {
                    assert!(compact, "inline controls must remain in the compact form");
                    self.w105_assert_row(row, if row == cloud { &compact_cloud } else { label });
                    assert!(!self.bp.focus.exists(refresh) && !self.bp.focus.exists(sync));
                    if row == cloud {
                        assert!(self.frame(None, false, 0));
                        self.w105_assert_row(cloud, &compact_cloud);
                        assert_eq!(self.last_labels.iter().any(|text| text == retry_hint), retry_failed,
                            "only a real failed check paints the compact status/directions");
                        assert!(!self.last_labels.iter().any(|text| text == t!("Retry cloud verification")),
                            "compact quota is passive, not a painted retry action");
                        assert!(!self.bp.focus.exists(refresh) && !self.bp.focus.exists(sync));
                    }
                }
                assert!(self.ctx.data(|d| d.get_temp::<PropertiesDropdownSession>(properties_dropdown_key())).is_none(),
                    "navigation alone must not open a dropdown");
            }
            let count = rows.len();
            rows[count-2].0 = actual_refresh;
            rows[count-1].0 = actual_sync;
            self.frame(None, false, 0);
            self.w105_assert_row(actual_sync, t!("Sync now"));
            let (row, _) = self.bp.focus.focused().expect("visible Sync row");
            assert!(row.top() >= 76.0 && row.bottom() <= 1008.0,
                "cloud actions must be visible after the actual reveal: {row:?}");
            // Reverse without activating, then Left always returns to the rail.
            for &(row, label) in rows[..rows.len()-1].iter().rev() {
                self.frame(Some(Dir::Up), false, 0);
                self.w105_assert_row(row, label);
            }
            self.frame(Some(Dir::Up), false, 0);
            self.w105_assert_row(overlay, t!("Enable the Steam Overlay while in-game"));
            self.back_to(GamePropertiesTab::General);
            // Recover the observed global header focus; Right then returns to
            // the body first row, and repeated Down no longer stalls or escapes.
            self.bp.focus.current = Some(chrome::top_search_id());
            self.frame(Some(Dir::Down), false, 0);
            self.at(GamePropertiesTab::General, Place::Bar);
            self.frame(Some(Dir::Right), false, 0);
            self.w105_assert_row(overlay, t!("Enable the Steam Overlay while in-game"));
            self.frame(Some(Dir::Down), false, 0);
            self.w105_assert_row(language, t!("Language"));
            self.back_to(GamePropertiesTab::General);
            crate::bigpicture::qa_state::begin_explicit_labels(false);
            println!("W105_REAL_GENERAL_CLOUD_TRAVERSAL_OK");
        }

        // Additional native-only scope lifecycle inside the same isolated
        // W105 test. The original traversal above still never activates a row.
        fn w105_scoped_cloud_readback(&mut self, rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) {
            let id = self.id;
            let source = self.bp.manage.cloud_selection.source().expect("current copy").clone();
            assert!(source.still_current());
            let game = self.app.local.games.iter().find(|g| g.app_id == id).unwrap();
            let exact = client::CloudReportSource::capture(
                self.app.state.steam_id, self.app.state.launch_epoch, id, &game.install_dir)
                .expect("actual isolated native copy scope after disclosure");
            assert!(exact.still_current(), "fixture ACF and native library must match");
            assert_eq!(source, exact);
            let scope = self.bp.manage.cloud_selection.touch_scope(true,None);
            let refresh = manage::cloud_properties_row_id("bp-manage-cloud-check",id,scope);
            let sync = manage::cloud_properties_row_id("bp-manage-cloud-sync",id,scope);
            while let Ok(cmd) = rx.try_recv() {
                assert!(!matches!(cmd,Command::CloudSync { .. } | Command::CheckCloudCopy { .. }),
                    "navigation must not dispatch cloud I/O");
            }
            // The passive traversal above has disclosed file tools but never
            // authorized a check. Re-enter the actual General body and use a
            // new visible Refresh press. The custom channel cannot execute
            // the Engine-only CheckCloudCopy, so prove the actual rejection
            // rather than synthesizing a failure on cold Properties entry.
            self.frame(Some(Dir::Right),false,0);
            for _ in 0..12 {
                if self.bp.focus.current == Some(refresh) { break; }
                self.frame(Some(Dir::Down),false,0);
            }
            self.frame(None,false,0);
            self.w105_assert_row(refresh,t!("Refresh cloud files"));
            let selection = &self.bp.manage.cloud_selection;
            assert_eq!(selection.source(),Some(&source));
            assert!(selection.ready(self.ctx.cumulative_frame_nr()));
            assert!(!selection.failed_request(&self.app.state));
            assert!(!selection.waiting(&self.app.state));
            assert!(selection.report(&self.app.state).is_none());
            self.frame(None,true,0);
            let selection = &self.bp.manage.cloud_selection;
            assert_eq!(selection.source(),Some(&source));
            assert!(selection.failed_request(&self.app.state),
                "explicit native check must report the real isolated-channel rejection");
            assert!(!selection.waiting(&self.app.state));
            assert!(selection.report(&self.app.state).is_none());
            self.frame(None,false,0);
            self.w105_assert_row(refresh,t!("Retry cloud verification"));
            let selection = &self.bp.manage.cloud_selection;
            assert!(selection.ready(self.ctx.cumulative_frame_nr()));
            assert!(selection.failed_request(&self.app.state));
            assert!(!selection.waiting(&self.app.state));
            assert!(selection.report(&self.app.state).is_none(),
                "a failed explicit probe must not become a successful report on later paints");
            while let Ok(cmd) = rx.try_recv() {
                assert!(!matches!(cmd, Command::CloudSync { .. } | Command::CheckCloudCopy { .. } | Command::CloudDelete { .. }),
                    "isolated client rejected Refresh before file I/O; no automatic retry or sync");
            }
            // The independent original Sync lifecycle still starts with a
            // fresh press only after its actual visible focus was registered.
            for _ in 0..12 {
                if self.bp.focus.current == Some(sync) { break; }
                self.frame(Some(Dir::Down),false,0);
            }
            self.frame(None,false,0);
            self.w105_assert_row(sync,t!("Sync now"));
            self.frame(None,true,0);
            let mut admitted = 0;
            while let Ok(cmd) = rx.try_recv() {
                if let Command::CloudSync { app_id, install_dir, mode, keep_local, keep_cloud, then_launch } = cmd {
                    assert_eq!(app_id,id);
                    assert_eq!(install_dir.as_path(),source.install_dir());
                    assert!(matches!(mode,client::cloud::Mode::Sync));
                    assert!(keep_local.is_empty() && keep_cloud.is_empty() && then_launch.is_none());
                    admitted += 1;
                }
            }
            assert_eq!(admitted,1,"one explicit synthetic Sync on exact copy");
            let (owner,epoch,read)=(self.app.state.steam_id,self.app.state.launch_epoch,1);
            self.app.state.apply(&client::Event::CloudSyncing { app_id:id });
            self.app.state.apply(&client::Event::CloudQuotaReadStarted { owner,epoch,app_id:id,read });
            self.frame(None,false,0);
            assert!(!self.bp.focus.exists(refresh) && !self.bp.focus.exists(sync),"pending rows must not register");
            assert_ne!(self.bp.focus.current,Some(sync));
            assert!(self.bp.manage.cloud_selection.report(&self.app.state).is_none());
            // Simulate the actual actor's completed report and matching
            // unrequested (explicit Sync) read on the same scoped source.
            let report=model::CloudReport { app_id:id,finished:17,cloud_files:3,..Default::default() };
            self.app.state.apply(&client::Event::CloudReport { report:report.clone(),held_launch:None });
            self.app.state.apply(&client::Event::CloudQuotaReadFinished { owner,epoch,app_id:id,read,limit:None });
            self.app.state.apply(&client::Event::CloudSourceRead { source:source.clone(),read,request:None,report });
            // An actual Properties frame witnesses the matching terminal turn;
            // the reducer receipt alone does not mark this manual request as verified.
            assert!(self.bp.manage.cloud_selection.report(&self.app.state).is_none());
            self.frame(None,false,0);
            assert_eq!(self.bp.manage.cloud_selection.report(&self.app.state)
                .map(|(r,value)|(r,value.cloud_files)),Some((read,3)));
            let completed_scope=self.bp.manage.cloud_selection.touch_scope(true,Some(read));
            let completed_sync=manage::cloud_properties_row_id("bp-manage-cloud-sync",id,completed_scope);
            let completed_refresh=manage::cloud_properties_row_id("bp-manage-cloud-check",id,completed_scope);
            // Refresh/Sync are navigation targets for the same selected copy,
            // not the report-bound Review transaction. The busy frame above
            // retired their registration and consumed the old action; a
            // completed read permits a fresh frame, not a replay of that press.
            assert_eq!(sync,completed_sync,"same-copy Sync retains its navigation identity");
            assert_eq!(refresh,completed_refresh,"same-copy Refresh retains its navigation identity");
            let old_review=manage::cloud_properties_row_id("bp-manage-cloud-review",id,scope);
            let completed_review=manage::cloud_properties_row_id("bp-manage-cloud-review",id,completed_scope);
            assert_ne!(old_review,completed_review,"a new scoped report retires the old Review ticket");
            assert!(!self.bp.focus.exists(old_review) && !self.bp.focus.exists(completed_review),
                "a conflict-free report must not register a Review action");
            assert!(!self.bp.manage.cloud_selection.failed_request(&self.app.state));
            self.bp.focus.current=Some(completed_refresh);
            self.frame(None,false,0);
            self.w105_assert_row(completed_refresh,t!("Refresh cloud files"));
            self.bp.focus.current=Some(completed_sync);
            self.frame(None,false,0);
            self.w105_assert_row(completed_sync,t!("Sync now"));
            while let Ok(cmd)=rx.try_recv() {
                assert!(!matches!(cmd,Command::CloudSync { .. } | Command::CheckCloudCopy { .. }),
                    "a terminal receipt and restored navigation alone must not replay the previous command");
            }
            // A new login invalidates the same disk copy and old read/focus
            // ticket, even when the user account and app are unchanged.
            self.app.state.apply(&client::Event::LaunchEpoch { owner,epoch:epoch+1 });
            self.frame(None,true,0);
            let next_scope=self.bp.manage.cloud_selection.touch_scope(true,None);
            let next_sync=manage::cloud_properties_row_id("bp-manage-cloud-sync",id,next_scope);
            let next_refresh=manage::cloud_properties_row_id("bp-manage-cloud-check",id,next_scope);
            assert_ne!(sync,next_sync);
            assert_ne!(completed_sync,next_sync);
            assert_ne!(refresh,next_refresh);
            assert_ne!(completed_refresh,next_refresh);
            assert!(!self.bp.focus.exists(sync) && !self.bp.focus.exists(completed_sync)
                && !self.bp.focus.exists(next_sync)
                && !self.bp.focus.exists(refresh) && !self.bp.focus.exists(completed_refresh)
                && !self.bp.focus.exists(next_refresh),
                "revoked or not-yet-ready copy actions must not register under either identity");
            assert!(!self.bp.focus.exists(old_review) && !self.bp.focus.exists(completed_review));
            assert!(self.bp.manage.cloud_selection.report(&self.app.state).is_none());
            while let Ok(cmd)=rx.try_recv() {
                assert!(!matches!(cmd,Command::CloudSync { .. } | Command::CheckCloudCopy { .. }),
                    "revoked focus must not deliver a cloud action");
            }
        }

        fn w44_quota_on_a_cold_properties_frame(&mut self, rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) {
            fn request(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Option<client::cloud::PropertiesQuotaTicket> {
                let mut ticket = None;
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        Command::ReadPropertiesQuota(t) => assert!(ticket.replace(t).is_none(), "one metadata command per attempt"),
                        Command::CloudSync { .. } | Command::CheckCloudCopy { .. } | Command::CloudDelete { .. } =>
                            panic!("quota opened file tools"),
                        _ => {}
                    }
                }
                ticket
            }
            let _ = request(rx);
            let id = self.id;
            self.app.prefs.cloud = true;
            self.bp.switch_tab(crate::bigpicture::Tab::Home, 1.5, false);
            self.bp.open(Page::GameManage(id), 1.6);
            self.bp.manage.property_tab = GamePropertiesTab::General;
            self.bp.focus = Focus::default();
            self.bp.focus.current = Some(GamePropertiesTab::General.id());
            self.scroll = Scroller::default();
            let state = &mut self.app.state;
            let game = state.apps.as_mut().unwrap().get_mut(&id).unwrap();
            let long_title = "Very long localized game title · 像素与焦点 · ".repeat(5);
            let previous_title = std::mem::replace(&mut game.name, long_title);
            game.cloud.as_mut().unwrap().quota = 65_536;
            w43_quota_begin(state, id, 700);
            w43_quota_report(state, id, 32_768);
            w43_quota_finish(state, id, 700, Some(65_536));
            let used = t!("Used: {size}", size = ui::bytes(32_768));
            let available = t!("Available: {size}", size = ui::bytes(32_768));
            let old = format!("{used} / {available}");
            self.frame(None, false, 0);
            let first = request(rx).expect("initial path-free quota request");
            assert!(!self.last_labels.iter().any(|text| text == &old), "no old file/PICS values");
            self.frame(None, false, 0);
            assert!(request(rx).is_none());
            use client::cloud::{PropertiesQuotaOutcome as Quota, PropertiesQuotaReadout as Readout};
            self.app.state.apply(&client::Event::PropertiesQuotaTypedResult {
                ticket: first.clone(), outcome: Quota::TimedOut,
            });
            self.frame(None, false, 0);
            assert!(self.last_labels.iter().any(|text| text == t!("request timed out")));
            let visit = (self.bp.page_focus_epoch, self.bp.page_since.to_bits());
            let key = Id::unique(("game-properties-quota", self.app.state.steam_id, self.app.state.launch_epoch, id, visit));
            let retry = key.with("retry");
            self.bp.focus.current = Some(retry);
            self.frame(None, false, 0); self.frame(None, true, 0);
            assert!(request(rx).is_none(), "Retry alone only opens confirmation");
            self.frame(None, false, 0); self.frame(None, false, 0); self.frame(None, true, 0);
            let next = request(rx).expect("one explicitly confirmed retry");
            let zero = client::cloud::PropertiesQuota { used: Some(0), limit: Some(0) };
            let typed_zero = Quota::Complete(Readout { bytes: zero, existing_files: None, max_files: None });
            self.app.state.apply(&client::Event::PropertiesQuotaTypedResult { ticket: first, outcome: typed_zero });
            assert_eq!(self.app.state.properties_quota_status(id, visit), Some(client::cloud::PropertiesQuotaStatus::Pending));
            self.app.state.apply(&client::Event::PropertiesQuotaTypedResult { ticket: next, outcome: typed_zero });
            self.frame(None, false, 0);
            let used = t!("Used: {size}", size = ui::bytes(0));
            let available = t!("Available: {size}", size = ui::bytes(0));
            let label = format!("{used} / {available}");
            assert!(self.last_labels.iter().any(|text| text == &label));
            assert!(request(rx).is_none());
            self.app.state.apply(&client::Event::Link(client::Link::Offline));
            self.frame(None, false, 0);
            assert!(!self.last_labels.iter().any(|text| text == &label));

            // The same production page with both automatic-sync preferences
            // disabled still gets exactly one path-free observation. No
            // CloudSync, copy Check, file list or Delete may be emitted.
            self.app.state.apply(&client::Event::Link(client::Link::Online));
            let (owner,epoch)=(self.app.state.steam_id,self.app.state.launch_epoch+1);
            self.app.state.apply(&client::Event::LaunchEpoch { owner,epoch });
            self.app.prefs.cloud=false;
            with_library(self.app, &mut Vec::new(), |lib,cx| {
                lib.set_game_cloud(cx,id,false);
                assert!(lib.game_manage_snapshot(id).cloud_off);
            }).expect("isolated Library");
            self.bp.switch_tab(crate::bigpicture::Tab::Home, 2.0, false);
            self.bp.open(Page::GameManage(id), 2.1);
            self.bp.manage.property_tab=GamePropertiesTab::General;
            self.bp.focus=Focus::default();
            self.bp.focus.current=Some(GamePropertiesTab::General.id());
            self.scroll=Scroller::default();
            self.frame(None,false,0);
            let off=request(rx).expect("disabled preferences still admit path-free quota");
            self.frame(None,false,0);
            assert!(request(rx).is_none());
            let off_visit=(self.bp.page_focus_epoch,self.bp.page_since.to_bits());
            let value=client::cloud::PropertiesQuota {used:Some(17),limit:Some(95)};
            self.app.state.apply(&client::Event::PropertiesQuotaResult {ticket:off.clone(),result:Some(value)});
            self.frame(None,false,0);
            assert_eq!(self.app.state.properties_quota_status(id,off_visit),Some(client::cloud::PropertiesQuotaStatus::Ready(value)));
            let used=t!("Used: {size}",size=ui::bytes(17));
            let available=t!("Available: {size}",size=ui::bytes(78));
            let off_label=format!("{used} / {available}");
            assert!(self.last_labels.iter().any(|text| text==&off_label));
            self.app.state.apply(&client::Event::Link(client::Link::Offline));
            // A later old reply after revocation cannot restore those values.
            self.app.state.apply(&client::Event::PropertiesQuotaResult {ticket:off,result:Some(value)});
            self.frame(None,false,0);
            assert!(self.app.state.properties_quota_status(id,off_visit).is_none());
            assert!(!self.last_labels.iter().any(|text| text==&off_label));
            assert!(request(rx).is_none());
            self.app.state.apps.as_mut().unwrap().get_mut(&id).unwrap().name = previous_title;
        }

        fn at(&self, tab: GamePropertiesTab, place: Place) {
            assert_eq!(self.bp.manage.property_tab, tab);
            assert_eq!(self.bp.focus.current_place(), Some(place));
            assert_eq!(self.bp.page(), Page::GameManage(self.id));
            if place == Place::Bar { assert_eq!(self.bp.focus.current, Some(tab.id())); }
        }

        fn shoulder(&mut self, direction: i8, new_tab: GamePropertiesTab) {
            self.frame(None, false, direction);
            self.at(new_tab, Place::Bar);
        }

        fn back_to(&mut self, tab: GamePropertiesTab) {
            self.frame(Some(Dir::Left), false, 0);
            self.at(tab, Place::Bar);
        }

        fn down_and_back(&mut self, tab: GamePropertiesTab, first: Id) {
            self.frame(Some(Dir::Down), false, 0);
            self.at(tab, Place::Page);
            assert_ne!(self.bp.focus.current, Some(first));
            self.back_to(tab);
        }

        fn enter(&mut self, tab: GamePropertiesTab, a: bool, installed: bool) -> Id {
            assert_eq!(self.bp.focus.current, Some(tab.id()));
            let id = self.id;
            let overlay_on = |app: &mut crate::app::SteamApp| with_library(app, &mut Vec::new(),
                |lib, _| lib.game_manage_snapshot(id).overlay_on).unwrap();
            let before = overlay_on(self.app);
            let compact = self.frame((!a).then_some(Dir::Right), a, 0);
            self.at(tab, Place::Page);
            let focused = self.bp.focus.current.unwrap();
            assert!(self.bp.focus.moved);
            assert_eq!(overlay_on(self.app), before, "A on the rail must not toggle Overlay");
            if tab == GamePropertiesTab::General {
                let advanced_key = Id::unique(("general-fold-advanced", self.app.state.steam_id, id));
                let visit = (self.bp.page_focus_epoch, self.bp.page_since.to_bits());
                let expansion = general_fold_expansion_key(self.ctx, advanced_key, self.app.state.launch_epoch, visit);
                let expanded = self.ctx.data(|d| d.get_temp::<bool>(expansion)).unwrap_or(false);
                assert_eq!(compact, installed && !expanded, "compact remains the initial form; navigating can unfold it");
                let overlay = Id::unique(("bp-manage-overlay", id));
                let advanced = Id::unique(("general-fold-advanced", self.app.state.steam_id, id));
                if installed {
                    assert!(self.bp.focus.exists(advanced));
                    assert_ne!(focused, advanced);
                    assert_eq!(focused, overlay);
                } else {
                    let install = Id::unique(("bp-manage-install", self.app.state.steam_id, id));
                    assert!(focused == overlay || focused == install);
                }
            } else {
                assert_eq!(focused, Id::unique(("bp-manage-compat-tool", id)));
                #[cfg(target_os = "linux")]
                assert!(self.bp.manage.gap5_tools.is_none(), "rail A must not activate the picker");
            }
            focused
        }
    }

    #[test]
    fn w105_general_ordered_cloud_focus_ignores_chrome_and_offscreen_gaps() {
        let tab = GamePropertiesTab::General;
        let tabs = [tab, GamePropertiesTab::Compatibility, GamePropertiesTab::Updates];
        let id = 42_u32;
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
                let viewport = Rect::from_min_max(pos2(0.0, 40.0), pos2(screen.right(), 720.0));
                let layout = compute_properties_layout(viewport, 1.0);
                let mut focus = Focus::default();
                let overlay = Id::unique(("bp-manage-overlay", id));
                let language = Id::unique(("bp-manage-language", id));
                let resolution = Id::unique(("bp-manage-resolution", id));
                let cloud = Id::unique(("bp-manage-cloud-toggle", id));
                let refresh = Id::unique(("bp-manage-cloud-check", id));
                let sync = Id::unique(("bp-manage-cloud-sync", id));
                let rows = [(overlay,t!("Enable the Steam Overlay while in-game")), (language,t!("Language")),
                    (resolution,t!("Maximum game resolution")), (cloud,t!("Keep saves in sync with Steam Cloud")),
                    (refresh,t!("Refresh cloud files")), (sync,t!("Sync now"))];
                focus.current = Some(chrome::top_search_id());
                let mut sequence = vec![(None, chrome::top_search_id()), (Some(Dir::Down), tab.id()), (Some(Dir::Right), overlay)];
                sequence.extend(rows[1..].iter().map(|&(row,_)| (Some(Dir::Down),row)));
                sequence.extend(rows[..rows.len()-1].iter().rev().map(|&(row,_)| (Some(Dir::Up),row)));
                sequence.push((Some(Dir::Left),tab.id()));
                for (dir, expected) in sequence {
                    crate::bigpicture::qa_state::begin_explicit_labels(true);
                    ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        focus.begin(ui,dir,false);
                        let enter = properties_column_move(&mut focus,tab,&tabs,false);
                        paint_properties_left_rail(ui,&mut focus,layout,(id,"Fixture"),tab,&tabs,false,(1.0,1.0),RailProfile::OdinWide);
                        focus.set_first_page_entry(enter);
                        let left=layout.content_rect.left()+30.0;
                        let width=layout.content_rect.width()-60.0;
                        let row=|y| Rect::from_min_size(pos2(left,y),vec2(width,56.0));
                        let clip=layout.content_rect;
                        assert!(!paint_properties_card_toggle(ui,&mut focus,overlay,row(100.0),clip,rows[0].1,None,true,1.0));
                        assert!(!paint_property_language_entry(ui,&mut focus,language,row(170.0),clip,"English",None,1.0,PropertyLanguageAccess::Select,true));
                        assert!(!paint_properties_card_dropdown(ui,&mut focus,resolution,row(280.0),clip,rows[2].1,None,"Default",1.0));
                        assert!(!paint_properties_card_toggle(ui,&mut focus,cloud,row(540.0),clip,rows[3].1,None,true,1.0));
                        assert!(!paint_properties_card_action(ui,&mut focus,refresh,row(790.0),clip,rows[4].1,None,Some(t!("Refresh")),false,1.0));
                        assert!(!paint_properties_card_action(ui,&mut focus,sync,row(870.0),clip,rows[5].1,None,Some(rows[5].1),false,1.0));
                        focus.set_first_page_entry(false);
                        focus.item(ui,chrome::top_search_id(),Rect::from_min_size(pos2(screen.right()-300.0,0.0),vec2(40.0,40.0)),screen,Place::Bar);
                        focus.end(&[tab.id()],tab.id());
                        assert_eq!(focus.current,Some(expected),"{lang:?} {dir:?}");
                        if let Some((_,label)) = rows.iter().find(|(row,_)| *row==expected) {
                            let (r,place)=focus.focused().unwrap();
                            assert_eq!(place,Place::Page);
                            assert_eq!(crate::bigpicture::qa_state::lookup_explicit_label(Some(expected),r).as_deref(),Some(*label));
                        }
                    }).textures_delta.clear();
                }
                crate::bigpicture::qa_state::begin_explicit_labels(false);
            });
        }
    }

    #[test]
    fn wave6_every_properties_tab_bridges_actual_rows_and_preserves_vertical_navigation() {
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 620.0));
        for installed in [false, true] {
            // Installation never gates Compatibility. DLC/workshop availability
            // is capability-filtered independently of installation.
            for (dlc, workshop) in [(false,false),(true,true)] {
                let tabs = visible_property_tabs(dlc, workshop);
                assert!(tabs.contains(&GamePropertiesTab::Compatibility));
                for &active in tabs {
                    let ctx = egui::Context::default();
                    let mut focus = Focus::default();
                    focus.current = Some(active.id());
                    let app = if installed { 41u32 } else { 42u32 };
                    let a = Id::unique(("fixture-first", app, active));
                    let b = if active == GamePropertiesTab::Compatibility {
                        Id::unique(("bp-manage-device-emulation", app))
                    } else { Id::unique(("fixture-secondary", app, active)) };
                    for (direction, expected) in [
                        (None, active.id()), (Some(Dir::Right), a), (Some(Dir::Down), b),
                        (Some(Dir::Up), a), (Some(Dir::Left), active.id()),
                    ] {
                        ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                            focus.begin(ui, direction, false);
                            let enter = properties_column_move(&mut focus, active, &tabs, false);
                            let rail = Rect::from_min_size(pos2(10.0, 40.0), vec2(100.0, 44.0));
                            focus.item(ui, active.id(), rail, clip, Place::Bar);
                            // A nearer top-bar target must never win Right; both body
                            // controls are real hits but initially require scrolling.
                            focus.item(ui, Id::unique("fixture-top"), rail.translate(vec2(170.0,0.0)), clip, Place::Bar);
                            focus.set_first_page_entry(enter);
                            let row = Rect::from_min_size(pos2(240.0, 720.0), vec2(360.0, 44.0));
                            let first = focus.item(ui, a, row, clip, Place::Page);
                            let next = focus.item(ui, b, row.translate(vec2(0.0,60.0)), clip, Place::Page);
                            focus.set_first_page_entry(false);
                            focus.end(&[active.id()],active.id());
                            assert!(!first.activated && !next.activated);
                            assert_eq!(focus.current,Some(expected), "{active:?}: {direction:?}");
                            if direction == Some(Dir::Right) {
                                assert!(focus.moved);
                                assert_eq!(focus.focused(),Some((row, Place::Page)));
                                let mut scroll = Scroller::default();
                                scroll.reveal(row.top(), row.bottom(), clip.height(), 16.0);
                                assert!(scroll.target > 0.0);
                            }
                        }).textures_delta.clear();
                    }
                }
            }
        }
    }

    #[test]
    fn wave6_properties_empty_or_modal_body_does_not_create_a_target() {
        let active = GamePropertiesTab::Compatibility;
        let ctx = egui::Context::default();
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(640.0,360.0));
        let mut focus = Focus::default();
        focus.current = Some(active.id());
        for (dir, blocked) in [(None,false),(Some(Dir::Right),false),(Some(Dir::Right),true)] {
            ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                focus.begin(ui,dir,false);
                let enter = properties_column_move(&mut focus,active,&[active],blocked);
                assert_eq!(enter, dir == Some(Dir::Right) && !blocked);
                focus.item(ui,active.id(),clip,clip,Place::Bar);
                focus.set_first_page_entry(enter);
                // No registered content row: do not steal a later footer/overlay hit.
                focus.set_first_page_entry(false);
                focus.end(&[active.id()],active.id());
                assert_eq!(focus.current,Some(active.id()));
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w200_version_table_paints_real_metadata_and_retains_live_row_id() {
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0));
        let rect = Rect::from_min_size(pos2(30.0, 200.0), vec2(750.0, 60.0));
        let id = Id::unique(("bp-manage-beta", 17_u32, "stable-team"));
        let row = model::Branch { name: "stable-team".into(), description: "Release preview".into(),
            updated: 1_582_934_400, ..Default::default() };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            focus.current = Some(id);
            focus.begin(ui, None, false);
            assert!(!wide_version_row(ui, &mut focus, id, rect, clip, &row, None, true, 0, 1.0));
            assert_eq!(ui.ctx().read_response(id).unwrap().rect, rect);
        });
        out.textures_delta.clear();
        let labels: Vec<_> = out.shapes.iter().filter_map(|shape| {
            if let egui::Shape::Text(text) = &shape.shape { Some(text.galley.job.text.as_str()) } else { None }
        }).collect();
        assert!(labels.contains(&"stable-team") && labels.contains(&"Release preview"));
        assert!(labels.contains(&ui::date(row.updated).as_str()));
    }

    #[test]
    fn w194_gap13_seven_content_pages_keep_their_real_selected_rail() {
        use GamePropertiesTab::*;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = compute_properties_layout(view, 1.9);
        let tabs = visible_property_tabs(false, false);
        for tab in [Updates, InstalledFiles, Betas, Controller, GameRecording, Privacy, Customization] {
            let mut focus = Focus::default();
            let mut selected_bounds = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(Id::unique("w194-gap13-content-focus"));
                focus.begin(ui, None, false);
                assert_eq!(paint_properties_left_rail(ui, &mut focus, layout, (17, "Live game title"),
                    tab, &tabs, false, (1.9, 1.8), RailProfile::OdinWide), None);
                for &visible in tabs { assert!(focus.exists(visible.id())); }
                assert!(!focus.exists(Dlc.id()) && !focus.exists(Workshop.id()));
                selected_bounds = ui.ctx().read_response(tab.id()).unwrap().rect;
            });
            out.textures_delta.clear();
            let typography = |word: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == word => {
                    let section = &text.galley.job.sections[0].format;
                    Some((text.pos.x, section.font_id.size, section.color))
                }
                _ => None,
            }).unwrap();
            let (x, selected_size, ink) = typography(tab.label());
            let (other_x, base_size, other_ink) = typography(General.label());
            assert!(x < other_x && selected_size > base_size);
            assert_eq!((ink, other_ink), (SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_12));
            // The active rail row keeps its BLUE_8 accent bar (w200-gap13 did not remove it).
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                if r.fill == SpPalette::BLUE_8 && (r.rect.top() - selected_bounds.top()).abs() < 0.1)));
        }
    }

    #[test]
    fn w194_gap13_real_tail_tab_reveals_and_inline_lock_does_not_choose_it() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = compute_properties_layout(view, 1.9);
        let tail = GamePropertiesTab::Customization;
        let mut focus = Focus::default();
        for locked in [false, true] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                focus.current = Some(tail.id());
                focus.begin(ui, None, true);
                let choice = paint_properties_left_rail(ui, &mut focus, layout, (17, "Real title"),
                    GamePropertiesTab::General, &GamePropertiesTab::ALL, locked, (1.9, 1.8), RailProfile::OdinWide);
                assert_eq!(choice, (!locked).then_some(tail));
                if !locked {
                    let target = ui.ctx().read_response(tail.id()).unwrap().interact_rect;
                    assert!((target.height() - 42.0 * 1.9).abs() < 0.01);
                    assert!(target.bottom() <= layout.nav_rect.bottom());
                }
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn w28_odin_properties_rail_accounts_for_actual_chrome_height_without_smaller_targets() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        // The live detail chrome still reserves 72 physical pixels at 1.8;
        // W26 calibrates only the rail to 1.9. The reference starts at ~175.
        let viewport = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = compute_properties_layout(viewport, 1.9);
        let tabs = visible_property_tabs(false, false);
        let observe = |chrome_scale| {
            let mut focus = Focus::default();
            let mut bounds = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                focus.current = Some(Id::unique("w28-fixture-right-pane"));
                focus.begin(ui, None, false);
                assert_eq!(paint_properties_left_rail(
                    ui, &mut focus, layout, (42, "App title fixture"), GamePropertiesTab::General,
                    &tabs, false, (1.9, chrome_scale), RailProfile::Existing,
                ), None);
                bounds = ui.ctx().read_response(GamePropertiesTab::General.id())
                    .expect("the genuine General control is present").interact_rect;
                assert!(!focus.exists(GamePropertiesTab::Dlc.id()) && !focus.exists(GamePropertiesTab::Workshop.id()));
            });
            out.textures_delta.clear();
            let title = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "App title fixture" => Some(text.pos),
                _ => None,
            }).expect("title really painted");
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                if rect.fill == SpPalette::BLUE_8 && (rect.rect.top() - bounds.top()).abs() < 0.01)));
            (bounds, title)
        };
        let (legacy, plain_title) = observe(1.9);
        let (native, native_title) = observe(1.8);
        assert!((legacy.top() - 170.8).abs() < 0.01);
        assert!((native.top() - 174.8).abs() < 0.01);
        assert!((native.bottom() - 254.6).abs() < 0.01);
        assert!(native.height() >= paint::MIN_HIT_TARGET_PX);
        assert!((legacy.height() - native.height()).abs() < 0.01);
        assert!((native_title.x - plain_title.x - 3.8).abs() < 0.01);
        assert!((native_title.y - plain_title.y - 4.0).abs() < 0.01);
    }



    #[test]
    fn w52_manual_gear_painted_scrim_and_touch_target_restore_manage_on_back() {
        use crate::bigpicture::system::accessibility::AccessibilityConfig;
        for ppp in [1.0, 1.42, 2.0] {
            for factor in [1.0, 1.5] {
                let mode = Some(ViewScalePreference::Manual(factor));
                let frame = 1.38 * factor / ppp;
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0) / ppp);
                let drawer = Rect::from_min_max(screen.min, screen.max - vec2(0.0, 42.0 * frame));
                let mut bp = BigPicture::default();
                bp.settings.set_accessibility_for_test(AccessibilityConfig::default());
                let mut model = sample_game_gear_model(false, true);
                model.detail_gear = true;
                model.title = "Long localized game title ".repeat(12);
                let manage = gear_row_id(model.app_id, GearMenuView::Root, "manage", 0);
                let mut state = w29_gear_fixture(&model, GearMenuView::Root, "manage");
                let mut now = 1.0;
                let mut render = |state: &mut GameGearMenuState, events: Vec<egui::Event>| {
                    now += 0.1;
                    let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), events, ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    let mut manage_hit = None;
                    let mut out = ctx.run_ui(raw, |ui| {
                        let s = launcher_detail_panel_scale(drawer, frame, ppp, true, mode);
                        // A mixed/stale Auto stamp cannot reinterpret a committed Manual frame.
                        super::super::chrome::publish_root_launcher_geometry(ui.ctx(), screen,
                            Some(ViewScalePreference::Auto { restore: 1.3 }), frame);
                        paint_launcher_detail_gear_header_if_eligible(&mut bp, ui, drawer, s, now, state, true, mode);
                        assert_eq!(draw_gear_menu(state, ui, drawer, s, now, 0.0, &model), (None, false));
                        manage_hit = ui.ctx().read_response(manage).map(|r| r.interact_rect);
                        assert!(take_qa84_detail_gear_backdrop_scoped(ui, drawer, model.app_id).is_none());
                    });
                    out.textures_delta.clear();
                    assert_eq!(out.shapes.iter().filter(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
                        if r.rect == screen && r.fill == Color32::from_black_alpha(217))).count(), 1);
                    manage_hit
                };
                let _ = render(&mut state, vec![]);
                let row = render(&mut state, vec![]).expect("visible Manage hit target");
                assert_eq!(state.input_guard.observed.iter().find(|w| w.id == manage).map(|w| w.rect), Some(row));
                assert!((row.width() - 280.0 * frame).abs() < 0.5);
                assert!((row.height() - (48.0 * frame).max(paint::MIN_HIT_TARGET_PX)).abs() < 0.5);
                assert!(drawer.contains_rect(row));
                // Tap inside the painted trailing edge, beyond the old capped 150% face.
                let pos = row.right_center() - vec2(3.0, 0.0);
                let touch = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(1), phase, pos, force: None };
                let button = |pressed| egui::Event::PointerButton { pos, pressed,
                    button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
                let _ = render(&mut state, vec![egui::Event::PointerMoved(pos), touch(egui::TouchPhase::Start), button(true)]);
                let _ = render(&mut state, vec![touch(egui::TouchPhase::End), button(false)]);
                assert_eq!(state.view, GearMenuView::Manage);
                assert!(!state.take_accepted_confirm());
                assert!(!state.handle_press(Press::B, 2.0));
                assert_eq!(state.view, GearMenuView::Root);
                assert_eq!(state.focus.current, Some(manage));
            }
        }
    }

    #[test]
    fn w52_manual_properties_header_seam_and_scrolled_tail_match_painted_rail() {
        for ppp in [1.0, 1.42, 2.0] {
            for factor in [1.0, 1.5] {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0) / ppp);
                let frame = 1.38 * factor / ppp;
                let body = Rect::from_min_max(pos2(0.0, 40.0 * frame), screen.max - vec2(0.0, 41.5 * frame));
                let mode = Some(ViewScalePreference::Manual(factor));
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                let mut out = ctx.run_ui(raw, |ui| {
                    let (s, root) = properties_frame_scale(ui, body, frame, true, true, mode);
                    assert_eq!((s, root), (frame, None));
                    let unknown = properties_frame_scale(ui, body, frame, true, true, None);
                    assert!((unknown.0 - frame.min(1.42 / ppp)).abs() < 0.001 && unknown.1.is_none());
                    assert_eq!(properties_frame_scale(ui, body, frame, true, false, mode), unknown);
                    assert_eq!(properties_frame_scale(ui, body, frame, false, false, None), (frame, None));
                    let layout = compute_properties_layout(body, s);
                    let band = Rect::from_min_max(screen.min, pos2(screen.right(), body.top()));
                    paint_properties_header_backdrop(ui.painter(), band, s);
                    assert!(ui.ctx().graphics(|g| g.get(ui.layer_id()).unwrap().all_entries().any(|sh|
                        matches!(&sh.shape, egui::Shape::Rect(r) if r.fill == SpPalette::PROPERTIES_NAV_BG
                            && (r.rect.right() - layout.nav_rect.right()).abs() < 0.01
                            && r.rect.bottom() == body.top()))));
                    let profile = RailProfile::for_view(screen.size().into(), body.size().into(), s, ppp, Some(false));
                    assert_eq!(profile, RailProfile::OdinWide);
                    let tail = GamePropertiesTab::Customization;
                    let mut focus = Focus::default();
                    focus.current = Some(tail.id());
                    focus.begin(ui, None, true);
                    assert_eq!(paint_properties_left_rail(ui, &mut focus, layout, (17, &"Long game title ".repeat(18)),
                        GamePropertiesTab::General, &GamePropertiesTab::ALL, false, (s, frame), profile),
                        Some(tail));
                    let hit = ui.ctx().read_response(tail.id()).expect("revealed tail tab").interact_rect;
                    assert!(layout.nav_rect.contains_rect(hit));
                    assert!((hit.height() - (42.0 * frame).max(paint::MIN_HIT_TARGET_PX / ppp)).abs() < 0.01);
                    assert!(!hit.contains(hit.right_center() + vec2(1.0, 0.0)));
                });
                out.textures_delta.clear();
            }
        }
    }

    #[test]
    fn w52_detail_gear_auto_root_stamp_raises_actual_138_row_and_is_one_shot() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference;
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx,true);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let drawer=Rect::from_min_max(screen.min,pos2(screen.right(),1021.0));
        let mut model=sample_game_gear_model(false,true);
        model.detail_gear=true;
        let mut state=GameGearMenuState::new(model.app_id,0.0);
        let manage=gear_row_id(model.app_id,GearMenuView::Root,"manage",0);
        state.focus.current=Some(manage);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            super::super::chrome::publish_root_launcher_geometry(ui.ctx(),screen,
                Some(ViewScalePreference::Auto{restore:1.3}),1.38);
            let root=super::super::detail_body_paint::standard_auto_root_scale(
                screen,drawer,ui.ctx().pixels_per_point(),true,true,
                super::super::chrome::root_launcher_geometry_scale(ui.ctx())).unwrap();
            assert!(paint_qa84_detail_gear_backdrop_scoped(ui,drawer,root,1.0,model.app_id,true));
            assert_eq!(draw_gear_menu(&mut state,ui,drawer,1.38,1.0,0.0,&model),(None,false));
            let row=ui.ctx().read_response(manage).expect("native Manage row").interact_rect;
            assert!((row.width()-397.6).abs()<0.5 && (row.height()-68.16).abs()<0.5);
            assert!(!row.contains(row.right_center()+vec2(1.0,0.0)));
            assert!(take_qa84_detail_gear_backdrop_scoped(ui,drawer,model.app_id).is_none());
        });
        out.textures_delta.clear();
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,egui::Shape::Rect(r)
            if r.rect==screen && r.fill==Color32::from_black_alpha(217))).count(),1);
        ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            assert!(super::super::chrome::root_launcher_geometry_scale(ui.ctx()).is_none());
            assert!(take_qa84_detail_gear_backdrop_scoped(ui,drawer,model.app_id).is_none());
        }).textures_delta.clear();
    }

    #[test]
    fn w89_gear_manage_overlay_shares_d01_backdrop_142_geometry_and_focused_chevron() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let drawer = Rect::from_min_max(viewport.min, pos2(viewport.right(), 1021.0));
        let mut model = sample_game_gear_model(false, true);
        model.detail_gear = true;
        // 1. Root with standard 100% text scale: locks to 1.42x (280*1.42=397.6w, 48*1.42=68.16h)
        //    and draws high-contrast FOCUS_INK chevron when focused on a submenu row.
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        let manage_id = gear_row_id(model.app_id, GearMenuView::Root, "manage", 0);
        state.focus.current = Some(manage_id);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            assert!(paint_qa84_detail_gear_backdrop_scoped(ui, drawer, 1.42, 1.0, model.app_id, true));
            assert_eq!(draw_gear_menu(&mut state, ui, drawer, 1.8, 1.0, 0.0, &model), (None, false));
            let r = ui.ctx().read_response(manage_id).unwrap().interact_rect;
            assert!((r.width() - 280.0 * 1.42).abs() < 0.5, "got w={}", r.width());
            assert!((r.height() - 48.0 * 1.42).abs() < 0.5, "got h={}", r.height());
        });
        out.textures_delta.clear();
        let scrims = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == viewport && r.fill == Color32::from_black_alpha(217))).count();
        assert_eq!(scrims, 1, "one 0.85 full-viewport D01 veil");
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Path(path)
            if path.points.len() == 3
                && path.stroke.color == egui::epaint::ColorMode::Solid(SpPalette::FOCUS_INK))),
            "focused submenu row must paint FOCUS_INK chevron");

        // 2. Manage side-panel keeps the single 0.85 D01 veil (no double 188-alpha scrim)
        //    and locks both parent & child to 1.42x geometry.
        state.push_submenu(GearMenuView::Manage, manage_id);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            assert!(paint_qa84_detail_gear_backdrop_scoped(ui, drawer, 1.42, 1.0, model.app_id, true));
            assert_eq!(draw_gear_menu(&mut state, ui, drawer, 1.8, 1.0, 0.0, &model), (None, false));
            let hide = ui.ctx().read_response(gear_row_id(model.app_id, GearMenuView::Manage, "hide", 0)).unwrap().interact_rect;
            assert!((hide.width() - 280.0 * 1.42).abs() < 0.5);
            assert!((hide.height() - 48.0 * 1.42).abs() < 0.5);
        });
        out.textures_delta.clear();
        let d01_veils = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == viewport && r.fill == Color32::from_black_alpha(217))).count();
        let body_scrims = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.fill == Color32::from_black_alpha(188))).count();
        assert_eq!(d01_veils, 1);
        assert_eq!(body_scrims, 0, "Manage must not double-dim over the D01 veil");
        for key in ["play_ready", "private", "controller", "developer", "cancel"] {
            assert!(gear_row_icon(key, None).is_some(), "missing icon for {key}");
        }
    }

    #[test]
    fn qa84_detail_gear_root_uses_one_full_viewport_veil_before_card() {
        let ctx = egui::Context::default();
        let _backdrop = super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
        paint::set_reduced_motion_ctx(&ctx, true);
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let drawer = Rect::from_min_max(viewport.min, pos2(viewport.right(), 719.5));
        let mut model = sample_game_gear_model(false, true);
        model.detail_gear = true;
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        let mut focus_rects = Vec::new();
        for captured_gear in [false, true] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                if captured_gear {
                    assert_eq!(ui.max_rect(), viewport);
                    assert!(paint_qa84_detail_gear_backdrop(ui, drawer, 1.0, 1.0, model.app_id));
                }
                assert_eq!(draw_gear_menu(&mut state, ui, drawer, 1.0, 1.0, 0.0, &model), (None, false));
                assert!(!take_qa84_detail_gear_backdrop(ui, drawer, model.app_id));
                let first = gear_row_id(model.app_id, GearMenuView::Root, "favorite", 0);
                focus_rects.push(ui.ctx().read_response(first).unwrap().interact_rect);
            });
            out.textures_delta.clear();
            let bounds = gear_menu_bounds(drawer, 1.0);
            let target = if captured_gear { (viewport, 217) } else { (bounds, 217) };
            let scrims = out.shapes.iter().enumerate().filter_map(|(i, shape)| match &shape.shape {
                egui::Shape::Rect(r) if matches!(r.fill.a(), 188 | 212 | 217)
                    && r.fill.r() == 0 && r.fill.g() == 0 && r.fill.b() == 0 => Some((i, r.rect, r.fill.a())),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(scrims.len(), 1);
            assert_eq!((scrims[0].1, scrims[0].2), target);
            if captured_gear {
                assert_eq!(out.shapes[..scrims[0].0].iter().filter(|s| matches!(&s.shape,
                    egui::Shape::Callback(cb) if cb.rect == viewport
                        && cb.callback.is::<eframe::egui_glow::CallbackFn>())).count(), 1);
            }
            let card = out.shapes.iter().position(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6)).unwrap();
            assert!(scrims[0].0 < card, "veil must precede the card");
        }
        assert!(!focus_rects.is_empty() && focus_rects.iter().all(|r| *r == focus_rects[0]));
        assert!(state.handle_press(Press::B, 2.0));
    }

    #[test]
    fn qa84_gear_veil_stamp_is_consumed_only_in_its_own_pass() {
        let ctx = egui::Context::default();
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let drawer = Rect::from_min_max(viewport.min, pos2(viewport.right(), 719.5));
        let app = sample_game_gear_model(false, true).app_id;
        ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            assert!(paint_qa84_detail_gear_backdrop(ui, drawer, 1.0, 1.0, app));
        }).textures_delta.clear();
        ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            assert!(!take_qa84_detail_gear_backdrop(ui, drawer, app));
        }).textures_delta.clear();
    }

    #[test]
    fn w27_odin_gear_scrim_covers_reserved_header_without_overlap() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(pos2(20.0, 10.0), pos2(1940.0, 1014.0));
        let body = gear_menu_bounds(screen, 1.9);
        let band = Rect::from_min_max(screen.min, pos2(screen.right(), body.top()));
        assert!((band.height() - 76.0).abs() < 0.01);
        let render = |extent| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_gear_header_scrim(ui.painter(), screen, body, extent);
            });
            out.textures_delta.clear();
            out.shapes.into_iter().filter_map(|shape| match shape.shape {
                egui::Shape::Rect(rect) if rect.fill.r() == 0 && rect.fill.g() == 0 && rect.fill.b() == 0
                    && rect.fill.a() > 0 && rect.fill.a() < 255 =>
                    Some((rect.rect, shape.clip_rect, rect.fill.a())),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let (phase, animating) = gear_open_extent(1.11, 1.0, false);
        assert!(animating && phase > 0.0 && phase < 1.0);
        assert_eq!(render(phase), vec![(band, band, (217.0 * phase).round() as u8)]);
        assert_eq!(render(gear_open_extent(1.0, 1.0, false).0), vec![]);
        assert_eq!(render(gear_open_extent(1.0, 1.0, true).0), vec![(band, band, 217)]);
        assert_eq!(render(f32::NAN), vec![]);
        assert!(!band.intersect(body).is_positive());
    }

    #[test]
    fn w94_b2_re3_gear_all_views_and_properties_d01_dropdown_use_085_scrim_280px_and_2px_black_gaps() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let drawer = Rect::from_min_max(viewport.min, pos2(viewport.right(), 719.5));
        let mut model = sample_game_gear_model(false, true);
        model.detail_gear = true;

        // 1. All non-Soundtrack Gear submenus keep the D01 rgba(0,0,0,0.85) (alpha=217)
        //    backdrop, 280px straight-edge r=0px stack, 48px rows, and 2px #000000 gaps.
        for view in [
            GearMenuView::Root,
            GearMenuView::AddToCollection,
            GearMenuView::RemoveFromCollection,
            GearMenuView::Developer,
        ] {
            let mut state = GameGearMenuState::new(model.app_id, 0.0);
            state.view = view;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                assert_eq!(draw_gear_menu(&mut state, ui, drawer, 1.0, 1.0, 0.0, &model), (None, false));
            });
            out.textures_delta.clear();
            assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
                if r.fill == Color32::from_black_alpha(217))), "{view:?} must use rgba(0,0,0,0.85)");
            assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
                if r.fill == SpPalette::GREYNEUTRAL_6 && (r.rect.width() - 280.0).abs() < 0.1
                    && r.corner_radius == CornerRadius::ZERO)), "{view:?} must be 280px r=0px stack");
            assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
                if r.fill == Color32::BLACK && (r.rect.height() - 2.0).abs() < 0.1)),
                "{view:?} must paint 2px #000000 group separator");
        }

        // 2. Properties D01 dropdown renders full-viewport 0.85 veil, >=280px r=0px stack,
        //    48px rows, 2px #000000 separator before Cancel, and activates/cancels cleanly.
        let opts = ["Default", "1920x1080", "1280x720"];
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let outcome = paint_properties_d01_dropdown(
                ui, &mut focus, viewport, drawer, "Maximum game resolution", &opts, 1, true, false, 1.0,
            );
            assert!(matches!(outcome, SpDropdownOutcome::Open));
            let r0 = ui.ctx().read_response(properties_dropdown_option_id("Maximum game resolution", 0)).unwrap().rect;
            let rc = ui.ctx().read_response(properties_dropdown_cancel_id("Maximum game resolution")).unwrap().rect;
            assert!((r0.width() - 280.0).abs() < 0.1 && (r0.height() - 48.0).abs() < 0.1);
            assert!((rc.top() - (r0.top() + 3.0 * 48.0) - 2.0).abs() < 0.1);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
            if r.rect == viewport && r.fill == Color32::from_black_alpha(217))));
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
            if r.fill == Color32::BLACK && (r.rect.height() - 2.0).abs() < 0.1)));

        // Activating Cancel dismisses cleanly without mutating a setting.
        focus.current = Some(properties_dropdown_cancel_id("Maximum game resolution"));
        ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let outcome = paint_properties_d01_dropdown(
                ui, &mut focus, viewport, drawer, "Maximum game resolution", &opts, 1, true, false, 1.0,
            );
            assert!(matches!(outcome, SpDropdownOutcome::Cancelled));
        }).textures_delta.clear();

        // 3. Official 1353.5x761.5 CSS viewport gives 270.7 CSS px left rail (20% of 1353.5,
        //    vs tb1d2.properties.* golden 270.5 CSS px) and 384.0 physical px at 1920x1080 @ 1.42x.
        let css_layout = compute_properties_layout(viewport, 1.0);
        assert!((css_layout.nav_rect.width() - 270.7).abs() < 0.1);
    }


    use super::*;

    #[test]
    fn w18_manage_does_not_promote_local_rows_when_a_core_action_is_absent() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut model = sample_game_gear_model(false, true);
        model.private = None;
        let s = 1.8;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let bounds = Rect::from_min_max(pos2(0.0, 72.0), screen.max);
        let list = super::super::modals::FlatContextList::new(bounds, s);
        let root = build_gear_menu_rows(&model, GearMenuView::Root);
        let idx = root.iter().position(|r| r.key == "manage").unwrap();
        let rows = build_gear_menu_rows(&model, GearMenuView::Manage);
        assert_eq!(&rows[..3].iter().map(|r| r.key).collect::<Vec<_>>(), &["hide", "uninstall", "browse"]);
        let (_, child) = gear_manage_side_layout(bounds, list, &root, idx, &rows).unwrap();
        assert!((child.height() - list.body_height(2, 1)).abs() < 0.01);

        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        state.push_submenu(GearMenuView::Manage, gear_row_id(model.app_id, GearMenuView::Root, "manage", idx));
        state.observe_login(model.steam_account, 1);
        let mut action = (None, false);
        let mut browse_visible = false;
        let mut frame = |n, dir, accept| {
            state.pending_dir = dir;
            state.pending_press = accept;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(n),
                ..Default::default() }, |ui| {
                action = draw_gear_menu(&mut state, ui, screen, s, n, 0.0, &model);
                browse_visible = ui.ctx().read_response(gear_row_id(model.app_id, GearMenuView::Manage, "browse", 2))
                    .is_some_and(|r| r.interact_rect.height() >= list.row_h - 0.01);
            });
            out.textures_delta.clear();
            (action.clone(), browse_visible)
        };
        assert_eq!(frame(1.0, None, false), ((None, false), false));
        assert_eq!(frame(1.1, Some(Dir::Down), false).0, (None, false));
        assert_eq!(frame(1.2, Some(Dir::Down), false).0, (None, false));
        assert!(frame(1.3, None, false).1, "D-pad must reveal the unchanged local Browse row");
        assert_eq!(frame(1.4, None, true).0, (Some(GameGearAction::BrowseLocalFiles(model.app_id)), true));
    }

    #[test]
    fn w19_properties_body_and_header_meet_at_sampled_seam_without_a_stroked_divider() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let header = Rect::from_min_max(screen.min, pos2(screen.right(), 76.0));
        let body = Rect::from_min_max(pos2(screen.left(), header.bottom()), pos2(screen.right(), 1004.0));
        let layout = compute_properties_layout(body, 1.9);
        assert_eq!(layout.nav_rect.right(), 456.0);
        assert_eq!(layout.content_rect.left(), layout.nav_rect.right());
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            paint_properties_header_backdrop(ui.painter(), header, 1.9);
            paint_properties_left_rail(ui, &mut focus, layout, (42, "The Witness"), GamePropertiesTab::General,
                &visible_property_tabs(false, false), false, (1.9, 1.9), RailProfile::Existing);
            let rail = ui.ctx().read_response(GamePropertiesTab::General.id()).expect("true General control");
            assert!(rail.interact_rect.height() >= paint::MIN_HIT_TARGET_PX);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|c| matches!(&c.shape, egui::Shape::Rect(r)
            if r.fill == SpPalette::PROPERTIES_NAV_BG && r.rect.right() == 456.0 && r.rect.top() == 0.0)));
        assert!(out.shapes.iter().any(|c| matches!(&c.shape, egui::Shape::Rect(r)
            if r.fill == SpPalette::PROPERTIES_NAV_BG && r.rect == layout.nav_rect)));
        assert!(!out.shapes.iter().any(|c| matches!(&c.shape, egui::Shape::LineSegment { points, stroke }
            if stroke.color == SpPalette::GREYNEUTRAL_8
                && (points[0].x - 456.0).abs() <= 1.0 && points[0].x == points[1].x)));
    }

    fn w20_gear_uninstall_fixture(id: AppId) -> model::InstalledGame {
        model::InstalledGame {
            app_id: id,
            name: "Fake installed title".to_owned(),
            library: "w20-fixture-only-library".into(),
            install_dir: "w20-fixture-only-library/steamapps/common/fake".into(),
            size_on_disk: 512,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        }
    }

    // Native discovery is process-global, so the actual reviewed test copy
    // lives in an exact-test child with its own empty home/config roots. No
    // real uninstall, account, client or user library is accessed.
    fn w33_isolated_uninstall_fixture(test: &str) -> bool {
        if !client::STANDALONE_ARM { return true; }
        const CHILD: &str = "AURORA_W33_UNINSTALL_FIXTURE_CHILD";
        if std::env::var_os(CHILD).as_deref() == Some(std::ffi::OsStr::new(test)) {
            return true;
        }
        let home = tempfile::tempdir().unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let exact = format!("{module}::{test}");
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", &exact, "--nocapture"]).env(CHILD, test);
        for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
            "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
            command.env(key, home.path());
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("W33_ISOLATED_UNINSTALL_FIXTURE_OK"),
            "isolated review fixture did not finish: {stdout}\\n{}", String::from_utf8_lossy(&output.stderr));
        false
    }

    fn w33_discovered_uninstall_copy(id: AppId) -> (Option<tempfile::TempDir>, model::InstalledGame) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let root = tempfile::tempdir().unwrap();
            let mut game = w20_gear_uninstall_fixture(id);
            game.library = root.path().join("fixture-library");
            game.install_dir = game.library.join("steamapps/common/fake");
            std::fs::create_dir_all(&game.install_dir).unwrap();
            std::fs::write(game.library.join("steamapps").join(format!("appmanifest_{id}.acf")),
                format!(r#""AppState" {{ "appid" "{id}" "name" "Fake installed title" "installdir" "fake" "StateFlags" "4" "SizeOnDisk" "512" }}"#)).unwrap();
            let scan = local::load(Some(game.library.clone())).expect("scan only isolated synthetic library");
            assert_eq!(scan.libraries, vec![game.library.clone()]);
            assert!(scan.incomplete_scans.is_empty());
            let discovered = scan.installations.into_iter().find(|g|
                g.app_id == id && g.library == game.library && g.install_dir == game.install_dir)
                .expect("actual discovered installed copy");
            assert!(local::odin_storage::scanned_library(&discovered.library).is_ok(), "actual discovery receipt");
            (Some(root), discovered)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            (None, w20_gear_uninstall_fixture(id))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn w20_render_uninstall_review(
        bp: &mut BigPicture, ctx: &egui::Context, game: &model::InstalledGame, owner: model::SteamId,
        step: u32, dir: Option<Dir>, accepted: bool, focused: bool, locked: bool,
        fake_dispatch: &mut Vec<(model::SteamId, AppId, std::path::PathBuf)>,
    ) -> (bool, UninstallDialogIntent, Option<Id>) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let spec = super::super::modals::uninstall_confirm_spec(
            game.app_id, &game.name, "512 B", game.install_dir.display().to_string(), locked,
        );
        let mut scroll = Scroller::default();
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(f64::from(step) / 60.0), focused,
            ..Default::default()
        }, |ui| {
            bp.focus.begin(ui, dir, accepted);
            let scope = uninstall_copy_scope(owner, 0_u64, (bp.page_focus_epoch, bp.page_since.to_bits()), game);
            let (ready, review) = prepare_uninstall_dialog(ctx, &mut bp.focus, game, scope, spec.cancel_id)
                .expect("fixture still identifies the reviewed copy");
            let outcome = super::super::modals::draw_scoped_uninstall_confirm_modal(
                ui, &mut bp.focus, &mut scroll, screen, 1.0, 1.0, 0.0, ready, &spec, review,
            );
            let intent = uninstall_dialog_intent(outcome, ready, bp.focus.last_dir, locked);
            if intent == UninstallDialogIntent::Submit {
                fake_dispatch.push((owner, game.app_id, game.install_dir.clone()));
            }
            result = Some((ready, intent, bp.focus.current));
        });
        out.textures_delta.clear();
        // A genuine renderer title, not just a pending flag.
        assert!(collect_text_strings(&out.shapes).iter().any(|label|
            label == &spec.title.to_uppercase() || label == &spec.title));
        result.unwrap()
    }

    #[test]
    fn w20_gear_uninstall_reaches_cancel_first_dialog_after_open_and_initial_refresh() {
        if !w33_isolated_uninstall_fixture("w20_gear_uninstall_reaches_cancel_first_dialog_after_open_and_initial_refresh") { return; }
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let model = sample_game_gear_model(false, true);
        let (_isolated, game) = w33_discovered_uninstall_copy(model.app_id);
        let id = game.app_id;
        let owner = 71;
        let mut gear = GameGearMenuState::new(id, 0.0);
        let root = build_gear_menu_rows(&model, GearMenuView::Root);
        let manage = root.iter().position(|r| r.key == "manage").unwrap();
        gear.push_submenu(GearMenuView::Manage, gear_row_id(id, GearMenuView::Root, "manage", manage));
        gear.observe_login(model.steam_account, 1);
        let mut activated = (None, false);
        let mut seen = Vec::new();
        for (i, press) in [None, Some(Press::Move(Dir::Down)), Some(Press::Move(Dir::Down)), None, Some(Press::A)]
            .into_iter().enumerate()
        {
            let now = 1.0 + i as f64 / 60.0;
            if let Some(press) = press { assert!(!gear.handle_press(press, now)); }
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                ..Default::default() }, |ui| {
                activated = draw_gear_menu(&mut gear, ui, screen, 1.0, now, 0.0, &model);
                seen.push(gear.focus.current);
            });
            out.textures_delta.clear();
        }
        for (i, key) in ["hide", "private", "uninstall"].into_iter().enumerate() {
            assert_eq!(seen[i], Some(gear_row_id(id, GearMenuView::Manage, key, i)));
        }
        assert_eq!(activated, (Some(GameGearAction::OpenUninstallConfirm(id)), true));

        let mut bp = BigPicture::default();
        bp.bind_chat_account(owner);
        bp.open(Page::Game(id), 1.1);
        bp.open_gear_uninstall_review(manage::GearUninstallRequest::for_copy(owner, &game), 1.2);
        assert_eq!(bp.page(), Page::GameManage(id));
        assert!(!bp.manage.confirm_uninstall, "navigation cannot pre-arm destructive confirmation");
        // Don't probe actual installs; prime only the same app-changed reset.
        bp.manage.refresh_if_needed(id, None, &[], false);
        assert_eq!(bp.manage.property_tab, GamePropertiesTab::General);
        ctx.data_mut(|data| data.insert_temp(uninstall_review_key(id), UninstallReview {
            scope: uninstall_copy_scope(owner, 0_u64, (0, 0), &game), shown: 0,
        }));
        assert!(arm_gear_uninstall_for_properties(&ctx, &mut bp.manage, owner, id, Some(&game)));
        assert!(bp.manage.confirm_uninstall);
        assert_eq!(bp.manage.property_tab, GamePropertiesTab::InstalledFiles);
        assert!(ctx.data(|data| data.get_temp::<UninstallReview>(uninstall_review_key(id))).is_none());
        let mut dispatch = Vec::new();
        let (ready, intent, focus) = w20_render_uninstall_review(
            &mut bp, &ctx, &game, owner, 90, None, true, true, false, &mut dispatch,
        );
        assert!(!ready);
        assert_eq!(intent, UninstallDialogIntent::Stay);
        assert_eq!(focus, Some(Id::unique(("bp-manage-uninst-cancel", id))));
        assert!(dispatch.is_empty());
        bp.back(2.0);
        assert_eq!(bp.page(), Page::GameManage(id));
        assert!(!bp.manage.confirm_uninstall);
        assert_eq!(bp.focus.current, Some(Id::unique(("bp-manage-uninst", id))));
        assert!(!arm_gear_uninstall_for_properties(&ctx, &mut bp.manage, owner, id, Some(&game)));
        println!("W33_ISOLATED_UNINSTALL_FIXTURE_OK");
    }

    #[test]
    fn w20_gear_uninstall_one_shot_rejects_other_copies_accounts_apps_and_visits() {
        if !w33_isolated_uninstall_fixture("w20_gear_uninstall_one_shot_rejects_other_copies_accounts_apps_and_visits") { return; }
        let ctx = egui::Context::default();
        let (_isolated, original) = w33_discovered_uninstall_copy(440);
        let mut moved = original.clone();
        moved.install_dir = "w20-fixture-different-copy".into();
        let other = w20_gear_uninstall_fixture(441);
        for (owner, id, copy) in [
            (7, 440, Some(&moved)), // same app, changed install path
            (8, 440, Some(&original)),
            (7, 441, Some(&other)),
            (7, 440, None),        // missing or non-primary copy
        ] {
            let mut bp = BigPicture::default();
            bp.bind_chat_account(7);
            bp.open_gear_uninstall_review(manage::GearUninstallRequest::for_copy(7, &original), 1.0);
            bp.manage.refresh_if_needed(id, None, &[], false);
            assert!(!arm_gear_uninstall_for_properties(&ctx, &mut bp.manage, owner, id, copy));
            assert!(!bp.manage.confirm_uninstall);
            bp.manage.refresh_if_needed(original.app_id, None, &[], false);
            assert!(!arm_gear_uninstall_for_properties(
                &ctx, &mut bp.manage, 7, original.app_id, Some(&original),
            ), "a rejected request is consumed; a matching copy later cannot resurrect it");
        }

        let mut bp = BigPicture::default();
        bp.bind_chat_account(7);
        bp.open_gear_uninstall_review(manage::GearUninstallRequest::for_copy(7, &original), 1.0);
        bp.open(Page::GameLanguage(original.app_id), 1.1);
        bp.back(1.2);
        bp.manage.refresh_if_needed(original.app_id, None, &[], false);
        assert!(!arm_gear_uninstall_for_properties(&ctx, &mut bp.manage, 7, original.app_id, Some(&original)));
        bp.open_gear_uninstall_review(manage::GearUninstallRequest::for_copy(7, &original), 2.0);
        bp.bind_chat_account(8);
        bp.manage.refresh_if_needed(original.app_id, None, &[], false);
        assert!(!arm_gear_uninstall_for_properties(&ctx, &mut bp.manage, 7, original.app_id, Some(&original)));
        assert!(!bp.manage.confirm_uninstall);

        // A read-only soundtrack classification drops the request even if the
        // catalog later presents this AppID as a game again.
        bp.bind_chat_account(7);
        bp.open_gear_uninstall_review(manage::GearUninstallRequest::for_copy(7, &original), 3.0);
        bp.manage.clear_uninstall_review();
        bp.manage.refresh_if_needed(original.app_id, None, &[], false);
        assert!(!arm_gear_uninstall_for_properties(&ctx, &mut bp.manage, 7, original.app_id, Some(&original)));

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // No matching discovery must never compare equal as None == None.
            let unscanned = w20_gear_uninstall_fixture(original.app_id);
            assert!(local::odin_storage::scanned_library(&unscanned.library).is_err());
            let mut bp = BigPicture::default();
            bp.bind_chat_account(7);
            bp.open_gear_uninstall_review(manage::GearUninstallRequest::for_copy(7, &unscanned), 4.0);
            bp.manage.refresh_if_needed(unscanned.app_id, None, &[], false);
            assert!(!arm_gear_uninstall_for_properties(&ctx, &mut bp.manage, 7, unscanned.app_id, Some(&unscanned)));
            assert!(!bp.manage.confirm_uninstall);
        }
        println!("W33_ISOLATED_UNINSTALL_FIXTURE_OK");
    }

    #[test]
    fn w121_verify_focus_requires_authorized_visible_registered_verify_action() {
        // The regular test process has no admitted private transfer scope.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert!(!client::session::qa_verify::enabled());
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let rect = Rect::from_min_size(pos2(20.0, 40.0), vec2(650.0, 72.0));
        let app = 3029110u32;
        let id = Id::unique(("bp-manage-verify", app));
        let mut raw = egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
        ctx.run_ui(raw, |ui| {
            let mut focus = Focus::default();
            focus.current = Some(id);
            focus.begin(ui, None, false);
            assert!(visible_verify_focus(ui, &focus, app, screen, false, false, true).is_none());
            assert!(!paint_properties_card_action(ui, &mut focus, id, rect, screen,
                "Verify", None, Some("Verify"), false, 1.0));
            let sample = |app, clip, busy, activated, authorized|
                visible_verify_focus(ui, &focus, app, clip, busy, activated, authorized);
            assert_eq!(sample(app, screen, false, false, true),
                Some(VerifyFocus { app_id: app, enabled: true, busy: false }));
            assert_eq!(sample(app, screen, true, false, true),
                Some(VerifyFocus { app_id: app, enabled: false, busy: true }));
            assert!(sample(app, screen, false, false, false).is_none());
            assert!(sample(app, screen, false, true, true).is_none());
            assert!(sample(app, Rect::NOTHING, false, false, true).is_none());
            assert!(sample(app + 1, screen, false, false, true).is_none());
            focus.current = Some(Id::unique(("bp-manage-browse", app)));
            assert!(visible_verify_focus(ui, &focus, app, screen, false, false, true).is_none());
        }).textures_delta.clear();
    }

    #[test]
    fn w121_verify_focus_reports_once_per_visit_without_replaying_busy_changes() {
        let row = VerifyFocus { app_id: 3029110, enabled: true, busy: false };
        let mut last = None;
        assert_eq!(new_verify_focus(&mut last, 3, Some(row)), Some(row));
        assert_eq!(new_verify_focus(&mut last, 3, Some(row)), None);
        assert_eq!(new_verify_focus(&mut last, 4, Some(VerifyFocus { enabled: false, busy: true, ..row })), None);
        assert_eq!(new_verify_focus(&mut last, 5, Some(row)), None);
        assert_eq!(new_verify_focus(&mut last, 6, None), None);
        assert_eq!(new_verify_focus(&mut last, 7, Some(row)), Some(row));
        assert_eq!(new_verify_focus(&mut last, 10, Some(row)), Some(row));
        let other = VerifyFocus { app_id: 212680, ..row };
        assert_eq!(new_verify_focus(&mut last, 11, Some(other)), Some(other));
    }

    #[test]
    fn w120_uninstall_entrance_keeps_cancel_live_but_never_replays_early_submit() {
        let game = w20_gear_uninstall_fixture(440);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let animated = !super::super::modals::zoo::motion_low_power();
        for cancel in [true, false] {
            let ctx = egui::Context::default();
            paint::set_reduced_motion_ctx(&ctx, false);
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut sample = |now, accepted, locked| {
                let spec = super::super::modals::uninstall_confirm_spec(
                    game.app_id, &game.name, "512 B", game.install_dir.display().to_string(), locked);
                let mut intent = UninstallDialogIntent::Stay;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
                }, |ui| {
                    focus.current = Some(if cancel { spec.cancel_id } else { spec.confirm_id });
                    focus.begin(ui, None, accepted);
                    let outcome = super::super::modals::draw_uninstall_confirm_modal(
                        ui, &mut focus, &mut scroll, screen, 1.0, 1.0, 0.0, true, &spec);
                    intent = uninstall_dialog_intent(outcome, true, focus.last_dir, locked);
                    assert!(!focus.take_press(), "review cannot replay a consumed input");
                });
                out.textures_delta.clear();
                let visible = collect_text_strings(&out.shapes).iter().any(|label|
                    label == &spec.title.to_uppercase() || label == &spec.title);
                (intent, visible)
            };
            use UninstallDialogIntent::{Cancel, Locked, Stay, Submit};
            if cancel {
                assert_eq!(sample(1.0, true, false).0, Cancel);
                continue;
            }
            assert_eq!(sample(1.0, true, false), (Stay, !animated));
            assert_eq!(sample(1.125, animated, false), (Stay, true));
            assert_eq!(sample(1.5, animated, false), (Stay, true));
            assert_eq!(sample(1.516, false, false), (Stay, true));
            // The same install copy becomes locked, then unlocked. Both
            // changes replace the disclosure and require an independent review.
            assert_eq!(sample(1.6, true, true), (Stay, !animated));
            assert_eq!(sample(2.125, false, true), (Stay, true));
            assert_eq!(sample(2.15, true, true), (Locked, true));
            assert_eq!(sample(2.2, true, false), (Stay, !animated));
            assert_eq!(sample(2.75, false, false), (Stay, true));
            assert_eq!(sample(2.8, true, false), (Submit, true));
        }
    }

    #[test]
    fn w20_uninstall_review_records_only_explicit_focused_unlocked_confirm() {
        if !w33_isolated_uninstall_fixture("w20_uninstall_review_records_only_explicit_focused_unlocked_confirm") { return; }
        let ctx = egui::Context::default();
        // This sequence checks every disclosure and the actual neutral return
        // required after entry or window-focus loss. The moving 500 ms review,
        // including lock changes, is tested above.
        paint::set_reduced_motion_ctx(&ctx, true);
        let (_isolated, game) = w33_discovered_uninstall_copy(440);
        let mut bp = BigPicture::default();
        bp.bind_chat_account(7);
        bp.open_gear_uninstall_review(manage::GearUninstallRequest::for_copy(7, &game), 0.0);
        bp.manage.refresh_if_needed(game.app_id, None, &[], false);
        assert!(arm_gear_uninstall_for_properties(&ctx, &mut bp.manage, 7, game.app_id, Some(&game)));
        let mut dispatch = Vec::new();
        let cancel = Id::unique(("bp-manage-uninst-cancel", game.app_id));
        let go = Id::unique(("bp-manage-uninst-go", game.app_id));
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 1, None, true, true, false, &mut dispatch),
            (false, UninstallDialogIntent::Stay, Some(cancel)));
        // The inactive opening pass paused Focus. An edge on its first
        // uncovering is discarded; it must neither approve nor move.
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 2, Some(Dir::Right), true, true, false, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(cancel)));
        // Focus now fences the interrupted Right repeat until a real
        // neutral frame. A held/right repeat alone cannot move the opener;
        // an A here would target Cancel, never the destructive button.
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 3, Some(Dir::Right), false, true, false, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(cancel)));
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 4, None, false, true, false, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(cancel)));
        let outcome = w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 5, Some(Dir::Right), true, true, false, &mut dispatch);
        assert_eq!(outcome, (true, UninstallDialogIntent::Stay, Some(go)));
        assert!(dispatch.is_empty(), "direction + A is not explicit confirmation");
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 6, None, true, false, false, &mut dispatch),
            (false, UninstallDialogIntent::Stay, Some(cancel)));
        // Focus loss resets the modal to Cancel. Repaint and wait for
        // neutral before a genuinely new direction can select Confirm.
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 7, Some(Dir::Right), true, true, false, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(cancel)));
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 8, Some(Dir::Right), false, true, false, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(cancel)));
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 9, None, false, true, false, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(cancel)));
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 10, Some(Dir::Right), false, true, false, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(go)));
        // Changing locked changes the visible destructive style. Each change
        // invalidates the old review, even if Confirm still has focus.
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 11, None, true, true, true, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(go)));
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 12, None, false, true, true, &mut dispatch).1,
            UninstallDialogIntent::Stay);
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 13, None, true, true, true, &mut dispatch).1,
            UninstallDialogIntent::Locked);
        let mut swapped = game.clone();
        swapped.library = "w20-fixture-other-library".into();
        let visit = (bp.page_focus_epoch, bp.page_since.to_bits());
        for (copy, scope) in [
            (&swapped, uninstall_copy_scope(7, 0_u64, visit, &swapped)),
            (&game, uninstall_copy_scope(8, 0_u64, visit, &game)),
            (&game, uninstall_copy_scope(7, 1_u64, visit, &game)),
            (&game, uninstall_copy_scope(7, 0_u64, (visit.0 + 1, visit.1), &game)),
        ] {
            assert_eq!(prepare_uninstall_dialog(&ctx, &mut bp.focus, copy, scope, cancel), None);
        }
        assert!(dispatch.is_empty());
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 14, None, true, true, false, &mut dispatch),
            (true, UninstallDialogIntent::Stay, Some(go)));
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 15, None, false, true, false, &mut dispatch).1,
            UninstallDialogIntent::Stay);
        assert!(dispatch.is_empty(), "no delayed confirmation after unlocking");
        assert_eq!(w20_render_uninstall_review(&mut bp, &ctx, &game, 7, 16, None, true, true, false, &mut dispatch).1,
            UninstallDialogIntent::Submit);
        assert_eq!(dispatch, vec![(7, game.app_id, game.install_dir)]);
        println!("W33_ISOLATED_UNINSTALL_FIXTURE_OK");
    }

    #[test]
    fn w05_properties_resolution_supported_low_modes_roundtrip_without_fabricating_current() {
        let choices = resolution_choices(None);
        assert_eq!(&choices[..2], &["Default", "Native"]);
        for mode in ["640x360", "800x450", "1024x576"] {
            assert_eq!(resolution_choices(Some(mode)), choices);
            assert_eq!(choices.iter().filter(|&&v| v == mode).count(), 1);
        }
        assert_eq!(resolution_choices(Some("1680x1050")).last(), Some(&"1680x1050"));
    }

    #[test]
    fn w05_properties_compatibility_blocked_rows_have_no_input_target() {
        assert_eq!(compat_picker_block(true, false), None);
        for (eligible, busy, reason) in [(true, true, t!("Busy")),
            (false, true, t!("Unavailable")), (false, false, t!("Unavailable"))] {
            assert_eq!(compat_picker_block(eligible, busy), Some(reason));
            for wide in [false, true] {
                let ctx = egui::Context::default();
                let viewport = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 550.0));
                let a = Id::unique("w05-compat-select");
                let b = Id::unique("w05-compat-show-all");
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                    let mut f = Focus::default();
                    f.begin(ui, None, false);
                    let (_, action) = paint_steam_play_compatibility_rows(ui, &mut f, viewport,
                        10.0, 12.0, 700.0, a, b, None, None, Some(reason), false, None, wide,
                        48.0, (45.0, 62.0, 35.0, 5.0), 1.0);
                    assert!(!action.open_tool_picker && !action.toggled_show_all);
                    assert!(!f.exists(a) && !f.exists(b));
                });
                out.textures_delta.clear();
                let labels = collect_text_strings(&out.shapes);
                assert!(labels.iter().any(|label| label == reason));
                assert!(!labels.iter().any(|label| label == "NEVER-ACTIVE"));
            }
        }
    }

    #[test]
    fn w27_busy_compatibility_keeps_the_tool_and_both_toggle_states_in_each_layout() {
        for odin in [false, true] {
            for show_all in [Some(true), Some(false), None] {
                let ctx = egui::Context::default();
                let viewport = Rect::from_min_size(Pos2::ZERO, vec2(940.0, 560.0));
                let a = Id::unique("w27-compat-select");
                let b = Id::unique("w27-compat-all");
                let summary = show_all.map(|_| "Fixture Proton");
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                    let mut focus = Focus::default();
                    focus.current = Some(b);
                    focus.begin(ui, None, true);
                    let (_, action) = paint_steam_play_compatibility_rows(
                        ui, &mut focus, viewport, 30.0, 48.0, 810.0, a, b, summary, None,
                        Some(t!("Busy")), false, show_all, odin, 58.0, (46.0, 64.0, 36.0, 6.0), 1.0,
                    );
                    assert_eq!(action, SteamPlayCompatOutcome::default());
                    assert!(!focus.exists(a) && !focus.exists(b));
                    assert!(ctx.read_response(a).is_none() && ctx.read_response(b).is_none());
                });
                out.textures_delta.clear();
                let labels = collect_text_strings(&out.shapes);
                assert!(labels.iter().any(|label| label == t!("Busy")));
                assert!(labels.iter().any(|label| label == summary.unwrap_or(t!("Not confirmed"))));
                assert_eq!(labels.iter().any(|label| label == "?"), show_all.is_none());
            }
        }
    }

    #[test]
    fn w41_shared_compatibility_filter_does_not_let_a_new_visit_inherit_a_gesture() {
        let first = SteamCompatScope { owner: 7, epoch: 3, app: 42, visit: (1, 2), copy: None, global_proton: None };
        let mut view = SteamCompatVisit::default();
        assert_eq!(view.update(Some(first.clone()), 1, true, false, false), (true, false));
        let original = view.generation;
        assert_eq!(view.update(Some(first.clone()), 2, false, true, false), (false, false));
        assert_eq!(view.update(Some(first.clone()), 3, true, false, true), (false, false));
        assert_eq!(view.update(Some(first.clone()), 4, true, false, false), (false, true));
        assert_eq!(view.generation, original);
        let reload = SteamCompatScope { epoch: 4, ..first.clone() };
        assert_eq!(view.update(Some(reload.clone()), 5, false, false, false), (true, false));
        assert_ne!(view.generation, original, "a sheet from the old login is stale");
        assert_eq!(view.update(Some(reload), 6, true, false, false), (false, true));
        assert_eq!(view.update(None, 7, false, true, false), (true, false));
        assert_eq!(view.update(Some(first), 8, true, false, true), (true, false));
    }

    #[test]
    fn w52_game_compat_inherited_retires_old_scope_and_held_edges() {
        let first = SteamCompatScope {
            owner: 7, epoch: 3, app: 42, visit: (1, 2), copy: None,
            global_proton: Some("fixture-tool-a".into()),
        };
        for updated in [
            SteamCompatScope { owner: 9, ..first.clone() },
            SteamCompatScope { epoch: 4, ..first.clone() },
            SteamCompatScope { app: 43, ..first.clone() },
            SteamCompatScope { visit: (2, 3), ..first.clone() },
            SteamCompatScope { global_proton: Some("fixture-tool-b".into()), ..first.clone() },
            SteamCompatScope { global_proton: None, ..first.clone() },
        ] {
            let mut visit = SteamCompatVisit::default();
            assert_eq!(visit.update(Some(first.clone()), 1, true, false, false), (true, false));
            assert_eq!(visit.update(Some(first.clone()), 2, true, true, false), (false, true));
            let old = visit.generation;
            assert_eq!(visit.update(Some(updated.clone()), 3, true, true, false), (true, false));
            assert_ne!(visit.generation, old);
            assert_eq!(visit.update(Some(updated.clone()), 4, true, false, true), (false, false));
            assert_eq!(visit.update(Some(updated.clone()), 4, true, false, true), (false, false),
                "a second layout pass must not unquarantine the stale release");
            assert_eq!(visit.update(Some(updated), 5, true, false, false), (false, true));
        }

        let mut visit = SteamCompatVisit::default();
        visit.update(Some(first.clone()), 1, true, false, false);
        let old = visit.generation;
        assert_eq!(visit.update(Some(first.clone()), 5, true, false, true), (true, false));
        assert_ne!(visit.generation, old, "hidden frames end a visit even for the same AppID");
        assert_eq!(visit.update(Some(first.clone()), 5, true, false, false), (false, false),
            "same-frame replay must not restore a controller edge");
        assert_eq!(visit.update(Some(first.clone()), 6, true, false, false), (false, true));
        assert_eq!(visit.update(None, 7, false, false, false), (true, false));
        assert_eq!(visit.update(Some(first), 8, true, false, false), (true, false));
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w52_game_compat_inherited_retires_other_copies_of_the_same_app() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let fixture_copy = |dir: &std::path::Path| {
            Some((dir.to_path_buf(), client::CloudReportSource::capture(7, 3, 42, dir).unwrap()))
        };
        let first = SteamCompatScope {
            owner: 7, epoch: 3, app: 42, visit: (1, 2), copy: fixture_copy(a.path()),
            global_proton: Some("fixture-tool-a".into()),
        };
        let second = SteamCompatScope { copy: fixture_copy(b.path()), ..first.clone() };
        let mut view = SteamCompatVisit::default();
        assert_eq!(view.update(Some(first), 1, true, false, false), (true, false));
        let old = view.generation;
        assert_eq!(view.update(Some(second.clone()), 2, true, false, true), (true, false));
        assert_ne!(view.generation, old);
        assert_eq!(view.update(Some(second), 3, true, false, false), (false, true));
    }

    #[test]
    fn w52_game_compat_inherited_note_does_not_replace_the_saved_value_or_picker() {
        let shown = t!("Automatic");
        let note = "Settings tool unavailable";
        for odin in [false, true] {
            for s in [1.0, 1.25, 1.42, 1.5] {
                for allowed in [true, false] {
                    let ctx = egui::Context::default();
                    let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1320.0, 720.0));
                    let a = Id::unique("w52-inherited-selector");
                    let b = Id::unique("w52-inherited-show-all");
                    let unavailable = format!("{note} · {}", t!("Busy"));
                    let blocked = (!allowed).then_some(unavailable.as_str());
                    let mut focus = Focus::default();
                    for press in [false, true] {
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                            focus.current = Some(a);
                            focus.begin(ui, None, press);
                            let (_, action) = paint_steam_play_compatibility_rows(
                                ui, &mut focus, viewport, 10.0, 12.0, 1250.0, a, b, Some(shown),
                                Some(note), blocked, false, Some(false), odin,
                                52.0 * s, (45.0 * s, 64.0 * s, 35.0 * s, 5.0 * s), s,
                            );
                            assert_eq!(action.open_tool_picker, allowed && press);
                            assert!(!action.toggled_show_all);
                            assert_eq!(focus.exists(a), allowed);
                            assert_eq!(focus.exists(b), allowed);
                        });
                        out.textures_delta.clear();
                        let labels = collect_text_strings(&out.shapes);
                        assert!(labels.iter().any(|label| label == shown));
                        assert!(labels.iter().any(|label| label == blocked.unwrap_or(note)));
                    }
                }
            }
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    #[test]
    fn w52_compat_picker_back_owns_keyboard_and_pad_only_in_the_witnessed_visit() {
        for keyboard in [false, true] {
            for wrong_visit in [false, true] {
                let ctx = egui::Context::default();
                let mut bp = BigPicture::default();
                bp.open(Page::GameManage(42), 1.0);
                let tab = GamePropertiesTab::Compatibility;
                bp.manage.property_tab = tab;
                let scope = properties_back_scope(&bp, Some(7)).unwrap();
                let opener = Id::unique(("bp-manage-compat-tool", 42_u32));
                let row = Id::new("synthetic-old-compat-option");
                let back = PropertiesPickerReturn::capture(&bp, &ctx, scope, 3, opener);
                let key = compat_picker_back_key(&ctx);
                ctx.data_mut(|d| d.insert_temp(key, back));
                bp.manage.gap5_tools = Some(manage::Gap5Tools {
                    owner: 7, id: 42, path: None, current: None, properties_generation: 1,
                    initial_index: 0, options: vec![(None, "Automatic".into())],
                    registrations: Vec::new(), armed: true,
                });
                bp.focus.current = Some(row);
                if wrong_visit { bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1); }
                let consumed = if keyboard {
                    dismiss_properties_dropdown_on_back(&mut bp, &ctx, Some(7))
                } else {
                    consume_properties_physical_back(&mut bp, &ctx, Some(7))
                };
                assert_eq!(consumed, !wrong_visit);
                assert!(bp.manage.gap5_tools.is_none());
                assert!(ctx.data(|d| d.get_temp::<PropertiesPickerReturn>(key)).is_none());
                if wrong_visit {
                    assert_ne!(bp.focus.current, Some(opener));
                    assert_eq!(properties_picker_return_opener(&bp, &ctx, Some(scope), 3), None);
                } else {
                    assert_eq!(bp.page(), Page::GameManage(42));
                    assert_eq!(bp.focus.current, Some(tab.id()));
                    assert_eq!(properties_picker_return_opener(&bp, &ctx, Some(scope), 3), Some(opener));
                    assert_eq!(properties_picker_return_opener(&bp, &ctx, Some(scope), 4), None);
                }
            }
        }
    }

    #[test]
    fn w05_properties_compatibility_readonly_navigation_never_dispatches() {
        for wide in [false, true] {
            let ctx = egui::Context::default();
            let viewport = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 550.0));
            let a = Id::unique("w05-compat-readonly-select");
            let b = Id::unique("w05-compat-readonly-show-all");
            let mut focus = Focus::default();
            for (selected, press) in [(a, false), (a, true), (b, true)] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                    focus.current = Some(selected);
                    focus.begin(ui, None, press);
                    let (_, action) = paint_steam_play_compatibility_rows(ui, &mut focus, viewport,
                        10.0, 12.0, 700.0, a, b, None, None, Some(t!("Unavailable")),
                        true, None, wide, 48.0, (45.0, 62.0, 35.0, 5.0), 1.0);
                    assert_eq!(action, SteamPlayCompatOutcome::default());
                    assert!(focus.exists(a) && focus.exists(b));
                    assert_eq!(focus.current, Some(selected));
                    assert_eq!(focus.current_place(), Some(Place::Page));
                    assert!(ui.ctx().read_response(a).is_none() && ui.ctx().read_response(b).is_none());
                    assert!(!focus.take_press(), "read-only A must not reach another action");
                });
                out.textures_delta.clear();
                let labels = collect_text_strings(&out.shapes);
                assert!(labels.iter().any(|label| label == t!("Unavailable")));
                assert!(!labels.iter().any(|label| label == "NEVER-ACTIVE"));
            }
        }
    }

    #[test]
    fn w05_properties_parent_replay_matches_real_ink_and_refuses_stale_scope() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0));
        let raw = || egui::RawInput { screen_rect: Some(view), ..Default::default() };
        let scope = PropertiesDropdownScope { owner: 7, app: 42, visit: 9, tab: GamePropertiesTab::General };
        ctx.run_ui(raw(), |ui| {
            let layer = ui.layer_id();
            let first = ctx.graphics(|g| g.get(layer).map_or(0, |l| l.next_idx().0));
            for (y, label) in [(25.0, "rail-42"), (60.0, "body-42")] {
                ui.painter().text(pos2(40.0, y), Align2::LEFT_TOP, label, egui::FontId::proportional(16.0), egui::Color32::WHITE);
            }
            capture_parent_ink(ui, Some(scope), first, view, 1.0, 1120.0, 377.0);
        }).textures_delta.clear();
        let mut out = ctx.run_ui(raw(), |ui| {
            for stale in [PropertiesDropdownScope { app: 43, ..scope }, PropertiesDropdownScope { owner: 8, ..scope },
                PropertiesDropdownScope { visit: 10, ..scope }, PropertiesDropdownScope { tab: GamePropertiesTab::Compatibility, ..scope }] {
                assert!(!replay_parent_ink(ui, Some(stale), view, 1.0));
            }
            assert!(!replay_parent_ink(ui, Some(scope), view, 1.25));
            assert!(replay_parent_ink(ui, Some(scope), view, 1.0));
            assert_eq!(property_parent_scroll(&ctx, scope), Some((1120.0, 377.0)));
            assert_eq!(property_parent_scroll(&ctx, PropertiesDropdownScope { app: 43, ..scope }), None);
        });
        out.textures_delta.clear();
        let labels = collect_text_strings(&out.shapes);
        for label in ["rail-42", "body-42"] { assert_eq!(labels.iter().filter(|v| v.as_str()==label).count(), 1); }
        ctx.run_ui(raw(), |_| {}).textures_delta.clear();
        ctx.run_ui(raw(), |ui| assert!(!replay_parent_ink(ui, Some(scope), view, 1.0))).textures_delta.clear();
    }

    fn collect_text_strings(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn visit(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                egui::Shape::Vec(children) => {
                    for child in children {
                        visit(child, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            visit(&clipped.shape, &mut out);
        }
        out
    }

    #[test]
    fn w36a_review_still_starts_on_cancel_after_warming_gear_cache() {
        let ctx = egui::Context::default();
        let game = w20_gear_uninstall_fixture(42);
        let cancel = Id::unique(("w36a-uninstall-cancel", game.app_id));
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut model = sample_game_gear_model(false, true);
            model.app_id = game.app_id;
            let a = cached_gear_rows(ui, &model, GearMenuView::Manage);
            let b = cached_gear_rows(ui, &model, GearMenuView::Manage);
            assert!(std::sync::Arc::ptr_eq(&a, &b));
            let scope = uninstall_copy_scope(model.steam_account, 0_u64, (0, 0), &game);
            assert_eq!(prepare_uninstall_dialog(ui.ctx(), &mut focus, &game, scope, cancel).map(|(ready, _)| ready), Some(false));
            assert_eq!(focus.current, Some(cancel));
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w36a_cached_gear_rows_do_not_rearm_uninstall_or_rebuild_steady_frames() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut model = sample_game_gear_model(false, true);
            let before = cached_gear_rows(ui, &model, GearMenuView::Manage);
            let unchanged = cached_gear_rows(ui, &model, GearMenuView::Manage);
            assert!(std::sync::Arc::ptr_eq(&before, &unchanged));
            assert_eq!(before.rows, build_gear_menu_rows(&model, GearMenuView::Manage));
            assert!(before.rows.iter().any(|r| r.key == "uninstall" && r.danger));
            // A model hit is not confirmation. A changed capability must retire the row.
            model.installed = false;
            let after = cached_gear_rows(ui, &model, GearMenuView::Manage);
            assert!(!std::sync::Arc::ptr_eq(&before, &after));
            assert!(!after.rows.iter().any(|r| r.key == "uninstall"));
        });
        out.textures_delta.clear();
        assert!(!gear_open_extent(2.0, 0.0, false).1);
        assert!(std::ptr::eq(visible_property_tabs(false, true), visible_property_tabs(false, true)));
        assert!(!visible_property_tabs(false, false).contains(&GamePropertiesTab::Workshop));
    }

    fn sample_game_gear_model(is_soundtrack: bool, installed: bool) -> GameGearMenuModel {
        GameGearMenuModel {
            detail_gear: false,
            gap6_keyboard_play: None,
            host: None,
            storage: None,
            app_id: if is_soundtrack { 9900 } else { 440 },
            title: if is_soundtrack {
                "Portal 2 Soundtrack".to_owned()
            } else {
                "Team Fortress 2".to_owned()
            },
            is_soundtrack,
            installed,
            favorite: false,
            hidden: false,
            private: Some(false),
            can_open_controller: true,
            can_manage_controller_defaults: true,
            can_reset_controller_defaults: true,
            can_move_install: installed,
            has_multiple_copies: installed,
            can_manage_local_collections: true,
            local_collections: vec![GearLocalCollectionRow {
                group_key: 7,
                name: "Handheld Favorites".to_owned(),
                count: 5,
                is_member: true,
            }],
            steam_account: 42,
            steam_static_rows: vec![],
            steam_read_only_collections: vec!["Valve Classics".to_owned()],
        }
    }

    fn synthetic_gear_storage<V>(app: AppId) -> GearStorageView<V> {
        let copy = GearStorageCopy {
            app, root: "/fixture/Library".into(), dir: "/fixture/Library/steamapps/common/Title".into(),
            state: model::InstallState::Installed, updated: Some(3), size: 47,
        };
        GearStorageView { account: (42, 2, 1), app, visit: (17, 21), access: (0, false),
            revision: (14, 15, 16), selected: Some(copy.clone()), candidates: vec![copy], volumes: vec![],
            browse: true, move_install: true, choose: true, move_hold: None }
    }

    #[test]
    fn w52_gear_storage_ticket_rejects_same_path_remount_and_scope_changes() {
        use GearStorageAction as A;
        let mut original = synthetic_gear_storage::<u64>(440);
        let root = original.selected.as_ref().unwrap().root.clone();
        original.volumes = vec![(root, 23), ("/fixture/Other".into(), 29)];
        let mut remount = original.clone();
        remount.volumes[0].1 += 1; // exactly the same labels, paths and installation
        let mut destination = original.clone();
        destination.volumes[1].1 += 1;
        let mut owner = original.clone();
        owner.account.0 += 1;
        let mut login = original.clone();
        login.account.1 += 1;
        let mut launch_epoch = original.clone();
        launch_epoch.account.2 += 1;
        let mut revision = original.clone();
        revision.revision.0 += 1;
        let mut overlay = original.clone();
        overlay.access.1 = true;
        let mut visit = original.clone();
        visit.visit.0 += 1;
        let mut app = original.clone();
        app.app += 1;
        let mut roster = original.clone();
        roster.candidates.clear();
        let mut copy = original.clone();
        copy.selected.as_mut().unwrap().dir = "/fixture/Library/steamapps/common/Other".into();
        for action in [A::Browse, A::Move, A::Choose] {
            assert!(original.accepts(action, &original));
            for changed in [&remount, &destination, &owner, &login, &launch_epoch, &revision,
                            &overlay, &visit, &app, &roster, &copy]
            {
                assert!(!original.accepts(action, changed));
            }
        }
        let mut busy = original.clone();
        busy.move_hold = Some(GearStorageHold::Busy);
        assert!(!busy.accepts(A::Move, &busy));
        assert!(busy.accepts(A::Browse, &busy));
    }

    #[test]
    fn w52_gear_storage_row_retires_same_geometry_pad_and_touch() {
        let mut old = sample_game_gear_model(false, true);
        let proof = synthetic_gear_storage::<GearStorageVolume>(old.app_id);
        old.storage = Some(std::sync::Arc::new(proof.clone()));
        let mut updated = old.clone();
        updated.storage = Some(std::sync::Arc::new(GearStorageView {
            revision: (proof.revision.0 + 1, proof.revision.1, proof.revision.2), ..proof.clone()
        }));
        let view = GearMenuView::Manage;
        let browse = gear_row_id(old.app_id, view, "browse", 0);
        let old_row = build_gear_menu_rows(&old, view).into_iter().find(|row| row.key == "browse").unwrap();
        let new_row = build_gear_menu_rows(&updated, view).into_iter().find(|row| row.key == "browse").unwrap();
        assert_eq!(old_row.label, new_row.label);
        assert_ne!(old_row, new_row);
        let rect = Rect::from_min_size(pos2(40.0, 40.0), vec2(260.0, 55.0));
        let witness = GearRowWitness { owner: old.steam_account, epoch: 1, app: old.app_id,
            view, visit: 1, id: browse, row: old_row, rect, clip: rect.expand(1.0) };
        let mut guard = GearInputGuard::default();
        guard.begin(1);
        guard.observed.push(witness.clone());
        guard.begin(2);
        assert!(guard.continuous(&witness)); // eligibility shared by A and touch
        assert!(!guard.continuous(&GearRowWitness { row: new_row, ..witness }));

        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut state = w29_gear_fixture(&old, view, "browse");
        let mut now = 1.0;
        let mut frame = |state: &mut GameGearMenuState, model: &GameGearMenuModel, press: bool| {
            now += 0.1;
            if press { assert!(!state.handle_press(Press::A, now)); }
            let mut result = (None, false);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() },
                |ui| { result = draw_gear_menu(state, ui, screen, 1.5, now, 0.0, model); })
                .textures_delta.clear();
            result
        };
        assert_eq!(frame(&mut state, &old, false), (None, false));
        assert_eq!(frame(&mut state, &old, false), (None, false));
        assert_eq!(state.focus.current, Some(browse));
        assert_eq!(frame(&mut state, &updated, true), (None, false));
        assert!(!state.take_accepted_confirm());
        assert_eq!(frame(&mut state, &updated, false), (None, false));
        assert_eq!(frame(&mut state, &updated, true),
            (Some(GameGearAction::NativeStorage(GearStorageAction::Browse, updated.storage.clone().unwrap())), true));
        assert!(state.take_accepted_confirm());

        let mut blocked = old;
        blocked.storage = Some(std::sync::Arc::new(GearStorageView { move_hold: Some(GearStorageHold::Running), ..proof }));
        let rows = build_gear_menu_rows(&blocked, view);
        let row = rows.iter().find(|row| row.key == "move").unwrap();
        assert!(row.unavailable && row.storage_intent.is_none());
        let move_id = gear_row_id(blocked.app_id, view, "move", 0);
        assert!(gear_storage_selection_retired(blocked.app_id, view, Some(move_id), &rows));
    }

    #[test]
    fn w52_gear_storage_back_is_focus_only_after_dynamic_properties() {
        let ctx = egui::Context::default();
        let app = 440;
        let mut bp = BigPicture::new(&ctx);
        bp.stack = vec![Page::Game(app), Page::GameManage(app)];
        bp.manage.property_tab = GamePropertiesTab::Compatibility;
        let visit = (bp.page_focus_epoch, bp.page_since.to_bits());
        let frame = ctx.cumulative_frame_nr();
        let back = GearMoveBack { source: Page::Game(app), app, account: (42, 2, 1), visit,
            viewport: ctx.viewport_id(), seen: Some(frame) };
        let key = GearMoveBack::key(&ctx);
        let inner_key = installed_back_key(&ctx);
        assert!(!restore_gear_move_back(&mut bp, &ctx, Some(42)), "no ticket cannot restore");
        ctx.data_mut(|d| {
            d.insert_temp(key, GearMoveBack { visit: (visit.0.wrapping_add(1), visit.1), ..back.clone() });
        });
        assert!(!restore_gear_move_back(&mut bp, &ctx, Some(42)));
        assert_eq!(bp.page(), Page::GameManage(app));
        assert!(ctx.data(|d| d.get_temp::<GearMoveBack>(key)).is_none(), "stale ticket is retired");
        ctx.data_mut(|d| {
            d.insert_temp(key, back);
            d.insert_temp(inner_key, InstalledBackReceipt {
                app, owner: 42, visit, frame, opener: Id::unique("fixture-inner-picker"),
            });
        });
        assert!(!restore_gear_move_back(&mut bp, &ctx, Some(42)), "inner picker keeps priority");
        assert!(ctx.data(|d| d.get_temp::<GearMoveBack>(key)).is_some());
        assert!(take_installed_back_receipt(&ctx, inner_key).is_some());
        assert!(restore_gear_move_back(&mut bp, &ctx, Some(42)));
        assert!(ctx.data(|d| d.get_temp::<GearMoveBack>(key)).is_none(), "valid ticket is consumed once");
        assert_eq!(bp.page(), Page::Game(app));
        let menu = bp.game_gear_menu.as_mut().unwrap();
        assert_eq!(menu.view, GearMenuView::Manage);
        assert_eq!(menu.focus.current, Some(gear_row_id(app, GearMenuView::Manage, "move", 0)));
        assert!(!menu.pending_press);
        assert!(menu.input_guard.previous.is_empty());
        assert!(!menu.handle_press(Press::B, 3.0));
        assert_eq!(menu.focus.current, Some(gear_row_id(app, GearMenuView::Root, "manage", 0)));
    }

    #[test]
    fn w52_gear_host_menu_rows_follow_current_ticket_without_empty_actions() {
        use GearHostAction as A;
        use GearHostState as H;
        let mut model = sample_game_gear_model(false, true);
        let receipt = GearHostReceipt {
            key: Id::new(("w52-host", 1)),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            volume: None,
        };
        for (state, primary, installed, can_uninstall, key) in [
            (H::Installed, Some(A::Play), true, true, "play_ready"),
            (H::Installed, Some(A::Update), true, false, "host_update"),
            (H::Absent, Some(A::Install), false, false, "host_install"),
            (H::Downloading, Some(A::Downloads), false, false, "host_downloads"),
            (H::Downloading, Some(A::Downloads), true, false, "host_downloads"),
            (H::Running, Some(A::RunningDetails), true, false, "host_running"),
            (H::Launching, Some(A::CancelLaunch), true, false, "host_cancel_launch"),
            (H::Launching, None, true, false, "host_launch_status"),
            (H::Unavailable, None, false, false, "favorite"),
        ] {
            model.installed = installed;
            model.host = Some(GearHostModel { state, primary, show_primary: true, can_uninstall,
                receipt: receipt.clone() });
            let root = build_gear_menu_rows(&model, GearMenuView::Root);
            assert_eq!(root[0].key, key);
            assert_eq!(root[0].host_intent, primary.map(|action| (action, receipt.clone())));
            assert_eq!(root.last().map(|row| row.key), Some("cancel"));
            if primary.is_some() { assert!(gear_guarded_row(GearMenuView::Root, &root[0])); }
            let manage = build_gear_menu_rows(&model, GearMenuView::Manage);
            assert_eq!(manage.iter().find(|row| row.key == "uninstall").and_then(|row| row.host_intent.clone()),
                can_uninstall.then(|| (A::Uninstall, receipt.clone())));
            assert_eq!(manage.iter().any(|row| row.key == "browse"), installed);
        }
        model.installed = true;
        model.host = Some(GearHostModel { state: H::Installed, primary: Some(A::Play),
            show_primary: false, can_uninstall: true, receipt: receipt.clone() });
        assert_eq!(build_gear_menu_rows(&model, GearMenuView::Root)[0].key, "favorite");
        model.gap6_keyboard_play = Some(true);
        let old = build_gear_menu_rows(&model, GearMenuView::Root).remove(0);
        model.host.as_mut().unwrap().receipt.key = Id::new(("w52-host", 2));
        let new = build_gear_menu_rows(&model, GearMenuView::Root).remove(0);
        assert_eq!(old.key, new.key);
        assert_ne!(old, new, "even the same caption has a fresh input witness after a copy/login change");
        model.is_soundtrack = true;
        assert!(build_gear_menu_rows(&model, GearMenuView::Root).iter().all(|row| row.host_intent.is_none()));
    }

    #[test]
    fn w51_detail_gear_chinese_actions_match_their_headers_and_preserve_intents() {
        use GearMenuView::{AddToCollection, Developer, Manage, RemoveFromCollection, Root};
        use i18n::Lang::SimplifiedChinese as zh;
        let mut model = sample_game_gear_model(false, true);
        model.detail_gear = true;
        let add = gear_rows_for_language(&model, Root, zh);
        assert_eq!(add[0].label, "添加至收藏夹");
        assert_eq!(add[0].checked, Some(false));
        model.favorite = true;
        let root = gear_rows_for_language(&model, Root, zh);
        assert_eq!(root[0].checked, Some(true));
        assert_eq!(root[0].key, "favorite");
        assert_eq!(gear_rendered_row_id(&model, Root, &root[0], 0),
            gear_rendered_row_id(&model, Root, &add[0], 0));
        assert_eq!(root.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
            ["从收藏夹中移除", "添加至", "移除出", "管理", "开发者", "属性…", "取消"]);
        assert_eq!((0..root.len()).filter(|&i| gear_gap_after(&root, i, Root)).collect::<Vec<_>>(), [4, 5]);
        for (index, view) in [(1, AddToCollection), (2, RemoveFromCollection), (3, Manage), (4, Developer)] {
            let rows = gear_rows_for_language(&model, view, zh);
            assert!(root[index].has_submenu);
            assert_eq!(gear_header_title(&model, view, rows.len(), zh), root[index].label);
            assert_eq!(rows.iter().find(|r| r.key == "back").unwrap().label, "返回");
        }
        model.hidden = true;
        model.private = Some(true);
        let manage = gear_rows_for_language(&model, Manage, zh);
        assert_eq!(manage[0].label, "从隐藏中删除");
        assert_eq!(manage[1].label, "取消私密标记");
        assert!(manage.iter().find(|r| r.key == "uninstall").unwrap().danger);
        model.can_manage_local_collections = false;
        let readonly = gear_rows_for_language(&model, AddToCollection, zh);
        assert_eq!(gear_header_title(&model, AddToCollection, readonly.len(), zh), "合集");
        assert!(readonly.iter().all(|r| r.local_collection_intent.is_none()));
        assert_eq!(gear_header_title(&model, RemoveFromCollection, 1, zh), "这里暂时没有内容");
    }

    #[test]
    fn w51_detail_gear_captions_do_not_leak_to_other_languages_or_origins() {
        use i18n::Lang::*;
        let mut model = sample_game_gear_model(false, true);
        model.favorite = true;
        let mut gear = GameGearMenuState::new(model.app_id, 0.0);
        for detail in [false, true] {
            model.detail_gear = detail;
            gear.detail_legend = detail;
            for lang in [English, French, Spanish, Russian, SimplifiedChinese] {
                let root = gear_rows_for_language(&model, GearMenuView::Root, lang);
                gear.view = GearMenuView::Root;
                if detail && lang == SimplifiedChinese {
                    assert_eq!(gear.footer_back_label(lang), "返回");
                    continue;
                }
                assert_eq!(root[0].label, t!("Remove from Favorites", @lang lang));
                assert_eq!(gear.footer_back_label(lang), t!("Close", @lang lang));
                gear.view = GearMenuView::Manage;
                assert_eq!(gear.footer_back_label(lang), t!("Back", @lang lang));
            }
        }
    }

    #[test]
    fn tc7_gear_retires_on_app_or_account_change_before_a_reaches_new_model() {
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for change_account in [false, true] {
            let ctx = egui::Context::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut model = sample_game_gear_model(false, true);
            model.gap6_keyboard_play = Some(true);
            let mut gear = GameGearMenuState::new(model.app_id, 0.0);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                assert_eq!(draw_gear_menu(&mut gear, ui, viewport, 1.0, 1.0, 0.0, &model), (None, false));
            });
            out.textures_delta.clear();
            let old = gear.focus.current.expect("old model registered a real row");
            if change_account { model.steam_account += 1; } else { model.app_id += 1; }
            gear.handle_press(Press::A, 2.0);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                assert_eq!(draw_gear_menu(&mut gear, ui, viewport, 1.0, 2.0, 0.0, &model), (None, true));
                assert!(!gear.pending_press && !gear.focus.take_press());
                assert_eq!(gear.focus.current, Some(old));
                let mut fresh = GameGearMenuState::new(model.app_id, 2.0);
                assert_eq!(draw_gear_menu(&mut fresh, ui, viewport, 1.0, 2.0, 0.0, &model), (None, false));
                assert_eq!(fresh.bound_owner, Some(model.steam_account));
                assert!(fresh.focus.current.is_some());
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn w195_gap6_play_is_first_only_on_the_verified_playable_game() {
        for (soundtrack, installed, mode, expected) in [
            (false,true,Some(true),true), (false,true,None,false),
            (false,true,Some(false),false), (false,false,Some(true),false),
            (true,true,Some(true),false),
        ] {
            let mut model = sample_game_gear_model(soundtrack, installed);
            model.gap6_keyboard_play = mode;
            let rows = build_gear_menu_rows(&model, GearMenuView::Root);
            assert_eq!(rows[0].key == "play_ready", expected);
            assert_eq!(rows.iter().filter(|r| r.key == "play_ready").count(), usize::from(expected));
            if !soundtrack {
                assert_eq!(rows.last().unwrap().key, "cancel");
                assert_eq!(rows.iter().find(|r| r.key == "favorite").unwrap().checked, Some(false));
            }
            assert!(!build_gear_menu_rows(&model, GearMenuView::Manage).iter().any(|r| r.key == "play_ready"));
        }
    }

    #[test]
    fn wave21b_gear_review_returns_to_live_child_then_original_root_scroll() {
        let ctx = egui::Context::default();
        let model = sample_game_gear_model(false, true);
        let id = model.app_id;
        let root_row = gear_row_id(id, GearMenuView::Root, "manage", 0);
        let child_row = gear_row_id(id, GearMenuView::Manage, "uninstall", 0);
        let mut state = GameGearMenuState::new(id, 1.0);
        state.scroll.pos = 47.5;
        state.scroll.target = 61.0;
        state.push_submenu(GearMenuView::Manage, root_row);
        state.focus.current = Some(child_row);
        state.scroll.pos = 12.0;
        state.scroll.target = 18.0;
        let mut bp = BigPicture::default();
        bp.open(Page::Game(id), 1.0);
        bp.open(Page::GameManage(id), 2.0);
        let source = GearReturn { frame: ctx.cumulative_frame_nr(), owner: 7, app: id, row: child_row,
            scroll: state.scroll, root_row: state.root_return_focus, root_scroll: state.root_return_scroll };
        let key = GearReturn::key(id);
        ctx.data_mut(|d| d.insert_temp(key, source));
        assert!(GearReturn::take(&ctx, 8, id).is_none(), "never replay across accounts");
        ctx.data_mut(|d| d.insert_temp(key, source));
        assert!(GearReturn::take(&ctx, 7, id).unwrap().restore(&mut bp, 7, id, 3.0));
        assert!(GearReturn::take(&ctx, 7, id).is_none(), "one-shot");
        let child = bp.game_gear_menu.as_mut().unwrap();
        assert_eq!((child.view, child.focus.current), (GearMenuView::Manage, Some(child_row)));
        assert_eq!((child.scroll.pos, child.scroll.target), (12.0, 18.0));
        assert!(!child.handle_press(Press::B, 3.1));
        assert_eq!((child.view, child.focus.current), (GearMenuView::Root, Some(root_row)));
        assert_eq!((child.scroll.pos, child.scroll.target), (47.5, 61.0));
    }

    #[test]
    fn w195_gap6_f9_root_focus_activation_and_cancel_keep_the_app_id() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx,true);
        let mut model = sample_game_gear_model(false,true);
        model.gap6_keyboard_play = Some(true);
        let mut state = GameGearMenuState::new(model.app_id,0.0);
        state.observe_login(model.steam_account, 1);
        let screen = Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1004.0));
        let play = gear_row_id(model.app_id,GearMenuView::Root,"play_ready",0);
        for step in 0..3 {
            if step == 2 { assert!(!state.handle_press(Press::A,1.2)); }
            let mut action = (None,false);
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(1.0+step as f64*0.1),
                ..Default::default()},|ui|{
                action = draw_gear_menu(&mut state,ui,screen,1.8,1.0+step as f64*0.1,0.0,&model);
                let hit = ui.ctx().read_response(play).expect("measured Play row").rect;
                let unit = 1.8_f32 * 0.55;
                assert!((hit.width()-532.0*unit).abs()<0.1 && (hit.height()-91.5*unit).abs()<0.1);
            });
            out.textures_delta.clear();
            assert_eq!(state.focus.current,Some(play));
            if step < 2 { assert_eq!(action,(None,false)); }
            else { assert_eq!(action,(Some(GameGearAction::PlayReadyCopy(model.app_id)),true)); }
        }
        assert!(state.handle_press(Press::B,2.0));
    }

    #[test]
    fn gear_fully_clipped_properties_press_reveals_without_activating() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let model = sample_game_gear_model(false, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 230.0));
        let row = gear_row_id(model.app_id, GearMenuView::Root, "properties", 0);
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        state.focus.current = Some(row);

        let frame = |state: &mut GameGearMenuState, now| {
            let mut result = (None, false);
            let mut visible = false;
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                result = draw_gear_menu(state, ui, screen, 1.0, now, 0.0, &model);
                visible = ui.ctx().read_response(row).is_some();
            }).textures_delta.clear();
            (result, visible)
        };

        assert!(!state.handle_press(Press::A, 2.0));
        assert_eq!(frame(&mut state, 2.0), ((None, false), false));
        assert_eq!(state.focus.current, Some(row));
        assert!(state.scroll.target > 0.0);

        state.scroll.pos = state.scroll.target;
        assert!(!state.handle_press(Press::A, 2.1));
        assert_eq!(frame(&mut state, 2.1), (
            (Some(GameGearAction::OpenProperties(model.app_id, GamePropertiesTab::General)), true),
            true,
        ));
    }

    #[test]
    fn gear_manage_lays_out_restored_controller_before_hit_testing_and_keeps_scroll_safety() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let model = sample_game_gear_model(false, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 680.0));
        let origin = gear_row_id(model.app_id, GearMenuView::Root, "manage", 0);
        let controller = gear_row_id(model.app_id, GearMenuView::Manage, "controller", 0);
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        state.push_submenu(GearMenuView::Manage, origin);
        state.observe_login(model.steam_account, 1);
        state.focus.current = Some(controller);

        let render = |state: &mut GameGearMenuState, now| {
            let mut result = (None, false);
            let mut hit_height = 0.0;
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                result = draw_gear_menu(state, ui, screen, 1.0, now, 0.0, &model);
                // read_response can fall back to the previous pass after clipping.
                hit_height = ui.ctx().viewport(|v| v.this_pass.widgets.get(controller)
                    .map_or(0.0, |r| r.interact_rect.height()));
            }).textures_delta.clear();
            (result, hit_height)
        };

        let (action, hit_height) = render(&mut state, 2.0);
        assert_eq!(action, (None, false));
        assert!(hit_height >= SpMetrics::FIELD_ROW_HEIGHT - 0.01);
        assert!(state.scroll.pos > 0.0);
        assert_eq!(state.focus.current, Some(controller));

        // Once laid out, scrolling away from a selected row does not grant A
        // permission to invoke it while clipped. The first edge only reveals it.
        state.scroll.pos = 0.0;
        state.scroll.target = 0.0;
        assert!(!state.handle_press(Press::A, 2.1));
        assert_eq!(render(&mut state, 2.1), ((None, false), 0.0));
        assert!(state.scroll.target > 0.0);
        state.scroll.pos = state.scroll.target;
        assert!(!state.handle_press(Press::A, 2.2));
        assert_eq!(render(&mut state, 2.2).0, (None, false), "newly revealed geometry needs a genuine fresh edge");
        assert!(!state.take_accepted_confirm());
        assert_eq!(render(&mut state, 2.25).0, (None, false));
        assert!(!state.handle_press(Press::A, 2.3));
        let (action, hit_height) = render(&mut state, 2.3);
        assert_eq!(action, (Some(GameGearAction::OpenControllerLayout(model.app_id)), true));
        assert!(state.take_accepted_confirm());
        assert!(hit_height > 0.0);
    }

    #[test]
    fn w201_gap12_detail_root_geometry_and_fifth_down_opens_properties() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut model = sample_game_gear_model(false, true);
        model.detail_gear = true;
        model.local_collections.clear();
        model.steam_read_only_collections.clear();
        let roots = build_gear_menu_rows(&model, GearMenuView::Root);
        let keys: Vec<_> = roots.iter().map(|row| row.key).collect();
        assert_eq!(keys, ["favorite", "collections", "remove_collections", "manage", "developer", "properties", "cancel"]);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1003.0));
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        let id = |key| gear_row_id(model.app_id, GearMenuView::Root, key, 0);
        let mut tick = 0;
        let mut frame = |state: &mut GameGearMenuState| {
            tick += 1;
            let now = 2.0 + f64::from(tick) / 60.0;
            let mut actual = (None, false);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                actual = draw_gear_menu(state, ui, screen, 1.9, now, 0.0, &model);
                let rect = |k| ui.ctx().read_response(id(k)).unwrap().rect;
                // g12-17 / -18, real 1920x1080 PNGs: first white y222; Properties white y684.
                assert!((rect("favorite").top() - 222.0).abs() <= 3.0);
                assert!((rect("properties").top() - 684.0).abs() <= 3.0);
                assert!((rect("favorite").width() - 532.0).abs() < 0.01);
            }).textures_delta.clear();
            actual
        };
        assert_eq!(frame(&mut state), (None, false));
        assert_eq!(state.focus.current, Some(id("favorite")));
        for key in &keys[1..=5] {
            state.handle_press(Press::Move(Dir::Down), 2.0);
            assert_eq!(frame(&mut state), (None, false));
            assert_eq!(state.focus.current, Some(id(key)));
        }
        state.handle_press(Press::A, 2.0);
        assert_eq!(frame(&mut state), (Some(GameGearAction::OpenProperties(model.app_id, GamePropertiesTab::General)), true));
    }

    #[test]
    fn w201_gap12_remove_lists_only_real_members_and_never_writes_steam() {
        let mut model = sample_game_gear_model(false, true);
        model.detail_gear = true;
        model.steam_static_rows = vec![("a".into(), "Member".into(), true), ("b".into(), "Not a member".into(), false)];
        model.steam_read_only_collections = vec!["Dynamic".into()];
        let rows = build_gear_menu_rows(&model, GearMenuView::RemoveFromCollection);
        assert_eq!(rows.iter().filter_map(|r| r.local_collection_intent).collect::<Vec<_>>(), [(7, false)]);
        assert_eq!(rows.iter().filter_map(|r| r.steam_key.as_deref()).collect::<Vec<_>>(), ["a"]);
        assert!(rows.iter().filter(|r| r.key == "steam_collection_readonly").all(|r| r.local_collection_intent.is_none()));
        model.can_manage_local_collections = false;
        assert!(can_open_remove_collections(&model)); // real Steam memberships are informational
        assert!(build_gear_menu_rows(&model, GearMenuView::RemoveFromCollection).iter().all(|r| r.local_collection_intent.is_none()));
        model.steam_static_rows.clear();
        model.steam_read_only_collections.clear();
        assert!(!can_open_remove_collections(&model));
        model.can_manage_local_collections = true;
        model.local_collections.clear();
        assert!(can_open_remove_collections(&model)); // the real local backend can report its empty state
        let empty = build_gear_menu_rows(&model, GearMenuView::RemoveFromCollection);
        assert_eq!(empty.iter().map(|r| r.key).collect::<Vec<_>>(), ["back"]);
        model.detail_gear = false;
        assert!(!can_open_remove_collections(&model)); // not repurposed on Home, Library or keyboard F9
    }

    #[test]
    fn w12_gear_child_back_drops_a_in_either_order_and_next_frame_accepts_fresh_a() {
        let mut gear = GameGearMenuState::new(42, 0.0);
        let manage = gear_row_id(42, GearMenuView::Root, "manage", 0);
        for a_first in [true, false] {
            gear.push_submenu(GearMenuView::Manage, manage);
            if a_first { assert!(!gear.handle_press(Press::A, 1.0)); }
            assert!(!gear.handle_press(Press::B, 1.0));
            if !a_first { assert!(!gear.handle_press(Press::A, 1.0)); }
            assert_eq!(gear.view, GearMenuView::Root);
            assert!(std::mem::take(&mut gear.submenu_back_pending));
            assert!(!gear.pending_press);
            assert_eq!(gear.focus.current, Some(manage));
            assert!(!gear.handle_press(Press::A, 2.0));
            assert!(std::mem::take(&mut gear.pending_press));
        }
    }

    #[test]
    fn gear_menu_submenu_stack_and_soundtrack_safety() {
        // 1. Submenu push/pop lifecycle: `B` pops submenu back to Root before closing.
        let mut state = GameGearMenuState::new(440, 1.0);
        assert_eq!(state.view, GearMenuView::Root);

        state.push_submenu(
            GearMenuView::AddToCollection,
            gear_row_id(440, GearMenuView::Root, "collections", 1),
        );
        assert_eq!(state.view, GearMenuView::AddToCollection);
        assert!(!state.handle_press(Press::B, 2.0), "B in AddToCollection must pop to Root, not close");
        assert_eq!(state.view, GearMenuView::Root);

        state.push_submenu(
            GearMenuView::Manage,
            gear_row_id(440, GearMenuView::Root, "manage", 2),
        );
        assert_eq!(state.view, GearMenuView::Manage);
        assert!(!state.handle_press(Press::B, 3.0), "B in Manage must pop to Root, not close");
        assert_eq!(state.view, GearMenuView::Root);

        assert!(state.handle_press(Press::B, 4.0), "B on Root must close Gear Menu");

        // 2. Game Root / AddToCollection / Manage rows.
        let game_model = sample_game_gear_model(false, true);
        let root_rows = build_gear_menu_rows(&game_model, GearMenuView::Root);
        let root_keys: Vec<&str> = root_rows.iter().map(|r| r.key).collect();
        assert_eq!(
            root_keys,
            vec!["favorite", "collections", "remove_collections", "manage", "developer", "properties", "cancel"]
        );
        assert!(root_rows[1..=4].iter().all(|row| row.has_submenu));

        let col_rows = build_gear_menu_rows(&game_model, GearMenuView::AddToCollection);
        assert_eq!(col_rows[0].key, "back");
        assert!(col_rows.iter().any(|r| r.key == "local_collection" && r.checked == Some(true)));
        assert!(col_rows.iter().any(|r| r.key == "manage_local_collections"));
        assert!(col_rows.iter().any(|r| r.key == "steam_collection_readonly"));

        let manage_rows = build_gear_menu_rows(&game_model, GearMenuView::Manage);
        let manage_keys: Vec<&str> = manage_rows.iter().map(|r| r.key).collect();
        assert_eq!(
            manage_keys,
            if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
                vec!["hide", "private", "uninstall", "browse", "controller", "device_preferences", "move", "choose_copy", "back"]
            } else { vec!["hide", "private", "uninstall", "browse", "controller", "move", "choose_copy", "back"] }
        );
        assert!(manage_rows[2].danger);

        // 3. Strict Soundtrack safety across ALL views (downloaded and not downloaded).
        let ost_downloaded = sample_game_gear_model(true, true);
        for view in [GearMenuView::Root, GearMenuView::AddToCollection, GearMenuView::RemoveFromCollection, GearMenuView::Manage, GearMenuView::Developer] {
            let rows = build_gear_menu_rows(&ost_downloaded, view);
            let keys: Vec<&str> = rows.iter().map(|r| r.key).collect();
            assert_eq!(keys, vec!["favorite", "browse", "store", "support"]);
            for row in &rows {
                assert!(!row.danger, "soundtrack row must never be destructive");
                assert!(!row.has_submenu, "soundtrack row must never open Manage/Collections");
                assert!(
                    !matches!(
                        row.key,
                        "play" | "uninstall" | "move" | "compatibility" | "controller" | "properties" | "manage" | "collections"
                    ),
                    "soundtrack leaked forbidden key `{}`",
                    row.key
                );
            }
        }
        let ost_not_downloaded = sample_game_gear_model(true, false);
        let not_dl_keys: Vec<&str> = build_gear_menu_rows(&ost_not_downloaded, GearMenuView::Root)
            .iter()
            .map(|r| r.key)
            .collect();
        assert_eq!(not_dl_keys, vec!["favorite", "store", "support"]);

        // 4. Headless render + activation test for `draw_gear_menu`.
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 680.0));
        let mut live = GameGearMenuState::new(440, 1.0);
        live.observe_login(game_model.steam_account, 1);
        live.focus.current = Some(gear_row_id(440, GearMenuView::Root, "manage", 2));
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert_eq!(draw_gear_menu(&mut live, ui, screen, 1.0, 1.9, 0.0, &game_model), (None, false));
        }).textures_delta.clear();
        assert!(!live.handle_press(Press::A, 2.0));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let (action, close) =
                    draw_gear_menu(&mut live, ui, screen, 1.0, 2.0, 0.0, &game_model);
                assert_eq!(action, None);
                assert!(!close);
            },
        );
        out.textures_delta.clear();
        assert_eq!(
            live.view,
            GearMenuView::Manage,
            "activating Manage row must push Manage submenu"
        );
    }

    #[test]
    fn w15_gear_root_flat_rows_share_official_width_and_unfocusable_groups() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut model = sample_game_gear_model(false, true);
        model.local_collections = vec![GearLocalCollectionRow {
            group_key: 7, name: "Owned list".into(), count: 1, is_member: true,
        }];
        model.can_manage_local_collections = true;
        model.can_manage_controller_defaults = true;
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1003.0));
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            assert_eq!(draw_gear_menu(&mut state, ui, view, 1.9, 1.0, 0.0, &model), (None, false));
            let lookup = |key| ui.ctx().read_response(gear_row_id(model.app_id, GearMenuView::Root, key, 0)).unwrap().rect;
            let favorite = lookup("favorite");
            let developer = lookup("developer");
            let properties = lookup("properties");
            assert!((favorite.width() - 532.0).abs() < 1e-3);
            assert!((favorite.height() - 91.2).abs() < 1e-3);
            assert!((properties.top() - developer.bottom() - 3.8).abs() < 1e-3);
            assert!((lookup("cancel").top() - properties.bottom() - 3.8).abs() < 1e-3);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
            if rect.fill == Color32::BLACK && (rect.rect.width() - 532.0).abs() < 1e-3
                && (rect.rect.height() - 3.8).abs() < 1e-3)));
    }

    #[test]
    fn w15_manage_extra_rows_scroll_without_displacing_the_first_child() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut model = sample_game_gear_model(false, true);
        model.local_collections = vec![GearLocalCollectionRow {
            group_key: 7, name: "Owned list".into(), count: 1, is_member: true,
        }];
        model.can_manage_local_collections = true;
        model.can_manage_controller_defaults = true;
        model.has_multiple_copies = true;
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1003.0));
        let bounds = Rect::from_min_max(pos2(0.0, 76.0), view.max);
        let list = super::super::modals::FlatContextList::new(bounds, 1.9);
        let root = build_gear_menu_rows(&model, GearMenuView::Root);
        let children = build_gear_menu_rows(&model, GearMenuView::Manage);
        let i = root.iter().position(|r| r.key == "manage").unwrap();
        let (parent, child) = gear_manage_side_layout(bounds, list, &root, i, &children).unwrap();
        assert!((child.top() - (parent.top() + (i as f32 - 0.5) * list.row_h - list.center_bias)).abs() < 1e-3);
        assert!(child.height() < children.len() as f32 * list.row_h);
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        let root_focus = gear_row_id(model.app_id, GearMenuView::Root, "manage", i);
        let tail = gear_row_id(model.app_id, GearMenuView::Manage, "back", children.len() - 1);
        state.push_submenu(GearMenuView::Manage, root_focus);
        let mut tail_whole = false;
        for frame in 0..children.len() + 12 {
            if frame > 0 && state.focus.current != Some(tail) { state.pending_dir = Some(Dir::Down); }
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), time: Some(frame as f64 / 60.0), ..Default::default()
            }, |ui| {
                assert_eq!(draw_gear_menu(&mut state, ui, view, 1.9, 1.0, 0.0, &model), (None, false));
                assert!(!state.focus.exists(root_focus));
                tail_whole = state.focus.current == Some(tail) && ui.ctx().read_response(tail)
                    .is_some_and(|r| r.interact_rect.height() >= list.row_h - 1e-3);
            });
            out.textures_delta.clear();
            if tail_whole { break; }
        }
        assert!(tail_whole, "D-pad must reveal the entire final Back target");
        assert!(!state.handle_press(Press::B, 1.1));
        assert_eq!(state.focus.current, Some(root_focus));
    }

    #[test]
    fn w15_properties_rail_text_and_current_marker_do_not_depend_on_right_pane_focus() {
        let ctx = egui::Context::default();
        let viewport = Rect::from_min_max(pos2(0.0, 76.0), pos2(1920.0, 1003.0));
        let layout = compute_properties_layout(viewport, 1.9);
        let mut focus = Focus::default();
        let tabs = visible_property_tabs(false, false);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.current = Some(Id::unique("right properties pane"));
            focus.begin(ui, None, false);
            assert_eq!(paint_properties_left_rail(ui, &mut focus, layout, (440, "Fixture"), GamePropertiesTab::General, &tabs, false, (1.9, 1.9), RailProfile::Existing), None);
            let first = ui.ctx().read_response(GamePropertiesTab::General.id()).unwrap().rect;
            assert!((first.top() - 174.8).abs() < 0.01);
            assert!((first.height() - 79.8).abs() < 0.01);
            assert!(!focus.exists(GamePropertiesTab::Dlc.id()) && !focus.exists(GamePropertiesTab::Workshop.id()));
        });
        out.textures_delta.clear();
        let labels = collect_text_strings(&out.shapes);
        assert!(labels.iter().any(|label| label == t!("General")));
        assert!(labels.iter().all(|label| label != icons::GEAR));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
            if rect.fill == SpPalette::BLUE_8 && rect.rect.left() == 0.0 && (rect.rect.height() - 79.8).abs() < 0.01)));
    }

    #[test]
    fn w15_property_language_well_is_a_single_real_click_target() {
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let id = Id::unique(("bp-manage-language", 440_u32));
        // Press the trailing well at 1x and the label at 1.25x. Both belong to
        // the same row, and only releasing the real primary click activates it.
        for (s, width, on_label) in [(1.0, 880.0, false), (1.25, 700.0, true)] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let row = Rect::from_min_size(pos2(285.0, 220.0), vec2(width, 64.0 * s));
            let at = pos2(if on_label { row.left() + 24.0 } else { row.right() - 35.0 }, row.center().y);
            let pointer = |pressed| egui::Event::PointerButton {
                pos: at, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            // The current field is 250 CSS px, not 35% of the entire row.
            let well = Rect::from_min_max(
                pos2(row.right() - 262.0 * s, row.center().y - 20.0 * s),
                pos2(row.right() - 12.0 * s, row.center().y + 20.0 * s),
            );
            assert_eq!(well.contains(at), !on_label);
            for (i, events) in [vec![], vec![egui::Event::PointerMoved(at), pointer(true)], vec![pointer(false)]].into_iter().enumerate() {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), time: Some(i as f64 / 60.0), events, ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    let hit = paint_property_language(ui, &mut focus, id, row, bounds, "English", None, s);
                    assert_eq!(hit.activated, i == 2);
                    assert_eq!(hit.primary_clicked, i == 2);
                    assert_eq!(ui.ctx().read_response(id).unwrap().interact_rect, row);
                });
                out.textures_delta.clear();
                assert!(collect_text_strings(&out.shapes).iter().any(|label| label == "English"));
                assert_eq!(out.shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                    if (rect.fill == Color32::from_rgb(0x44, 0x46, 0x4d) || rect.fill == SpPalette::FOCUS_BG)
                        && rect.rect == well && shape.clip_rect.contains_rect(well))).count(), 1,
                    "one visible value well inside the single interactive row");
            }
        }
    }

    #[test]
    fn tb2_property_language_narrow_well_keeps_half_for_the_label() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 480.0));
        let s = 1.8;
        let row = Rect::from_min_size(pos2(280.0, 100.0), vec2(220.0, 64.0 * s));
        let id = Id::unique(("bp-manage-language", 440_u32));
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                focus.begin(ui, None, false);
                assert!(!paint_property_language(ui, &mut focus, id, row, screen, "English", None, s).activated);
                assert_eq!(ui.ctx().read_response(id).unwrap().interact_rect, row);
            },
        );
        out.textures_delta.clear();
        let well = out.shapes.iter().find_map(|item| match &item.shape {
            egui::Shape::Rect(r) if r.fill == Color32::from_rgb(0x44, 0x46, 0x4d) => Some(r.rect),
            _ => None,
        }).expect("painted language selector");
        let pad = (12.0 * s).min(row.width() * 0.08);
        assert!((well.width() - (row.width() - 2.0 * pad) * 0.5).abs() < 0.01);
        assert!(well.left() >= row.center().x && row.contains_rect(well));
        for shape in &out.shapes {
            if let egui::Shape::Text(text) = &shape.shape
                && text.galley.text() == t!("Language")
            {
                assert!(text.pos.x + text.galley.size().x < well.left());
            }
        }
        assert!(collect_text_strings(&out.shapes).iter().any(|label| label == t!("Language")));
    }

    #[test]
    fn w26_odin_properties_draws_real_interface_backdrop_and_one_calibrated_seam() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let header = Rect::from_min_max(screen.min, pos2(view.right(), view.top()));
        // Single 1.42× scale eliminates legacy user_scale=1.3 + 1/18 (1.9× -> 456px) double-inflation.
        assert!((detail_panel_reference_scale(view, 1.8, 1.0, true) - 1.42).abs() < 0.001);
        assert_eq!(detail_panel_reference_scale(view, 1.8, 1.0, false), 1.8);
        assert_eq!(detail_panel_reference_scale(view, 1.8, f32::NAN, true), 1.8);
        assert_eq!(detail_panel_reference_scale(Rect::from_min_size(Pos2::ZERO, vec2(650.0, 460.0)), 1.0, 1.0, true), 1.0);
        assert_eq!(detail_panel_reference_scale(view, 2.25, 1.0, true), 2.25);
        assert_eq!(detail_panel_reference_scale(view, 3.3, 1.0, true), primitives::sanitize_scale(3.3));
        let hidpi = Rect::from_min_size(pos2(0.0, 36.0), vec2(960.0, 468.0));
        let hidpi_s = detail_panel_reference_scale(hidpi, 0.9, 2.0, true);
        assert!((hidpi_s - 0.71).abs() < 0.001);
        assert!((compute_properties_layout(hidpi, hidpi_s).nav_rect.width() * 2.0 - 384.0).abs() < 0.001);

        for (i, (verified, inherited, interface, draw)) in [
            (true, true, Some(false), true), // FPS tint alone is not accessibility mode.
            (true, false, Some(true), false),
            (true, false, None, false), // Actual route is covered.
            (false, true, None, false),
            (false, false, None, true),
        ].into_iter().enumerate() {
            let scale = detail_panel_reference_scale(view, 1.8, 1.0, verified);
            let layout = compute_properties_layout(view, scale);
            let seam = if verified { 384.0 } else { 432.0 };
            assert!((layout.nav_rect.right() - seam).abs() <= 0.001);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + i as f64),
                ..Default::default() }, |ui| {
                if properties_header_allows_substrate(verified, inherited, interface) {
                    paint_properties_header_backdrop(ui.painter(), header, scale);
                }
            });
            out.textures_delta.clear();
            let backdrops = out.shapes.iter().filter(|item| matches!(&item.shape, egui::Shape::Rect(r)
                if r.fill == SpPalette::PROPERTIES_NAV_BG && (r.rect.right() - layout.nav_rect.right()).abs() < 0.001
                    && r.rect.bottom() == view.top())).count();
            assert_eq!(backdrops, usize::from(draw));
        }
    }

    #[test]
    fn w26_odin_manage_aperture_copies_reference_width_without_new_actions() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let s = detail_panel_reference_scale(screen, 1.8, 1.0, true);
        assert!((s - 1.42).abs() < 0.001);
        let header = chrome::header_height(screen, s);
        let bounds = Rect::from_min_max(pos2(0.0, header), screen.max);
        let list = super::super::modals::FlatContextList::new(bounds, s);
        let model = sample_game_gear_model(false, true);
        let root = build_gear_menu_rows(&model, GearMenuView::Root);
        let rows = build_gear_menu_rows(&model, GearMenuView::Manage);
        let anchor = root.iter().position(|r| r.key == "manage").unwrap();
        let anchor_id = gear_row_id(model.app_id, GearMenuView::Root, "manage", anchor);
        let (parent, child) = gear_manage_side_layout(bounds, list, &root, anchor, &rows).unwrap();
        assert_eq!(parent.right(), child.left());
        assert!((child.width() - 280.0 * 1.42).abs() < 0.01);
        assert!((list.row_h - 48.0 * 1.42).abs() < 0.01);
        assert_eq!(rows[..3].iter().map(|r| r.key).collect::<Vec<_>>(), vec!["hide", "private", "uninstall"]);
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        state.push_submenu(GearMenuView::Manage, anchor_id);
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert_eq!(draw_gear_menu(&mut state, ui, screen, s, 1.0, 0.0, &model), (None, false));
            assert!(ui.ctx().read_response(anchor_id).is_none(), "parent remains presentation-only");
            for k in ["hide", "private", "uninstall"] {
                let id = gear_row_id(model.app_id, GearMenuView::Manage, k, 0);
                assert!(ui.ctx().read_response(id).is_some_and(|r|
                    r.interact_rect.height() >= list.row_h - 0.001 && child.expand(0.001).contains_rect(r.interact_rect)));
            }
        });
        frame.textures_delta.clear();
        assert_eq!(state.focus.current, Some(gear_row_id(model.app_id, GearMenuView::Manage, "hide", 0)));
        assert!(!state.handle_press(Press::B, 1.1));
        assert_eq!(state.view, GearMenuView::Root);
        // Verify an already-restricted real action set remains restricted.
        let mut restricted = model.clone();
        restricted.can_manage_controller_defaults = false;
        restricted.local_collections.clear();
        restricted.installed = false;
        for (v, key) in [(GearMenuView::Root, "developer"), (GearMenuView::Root, "remove_collections"),
            (GearMenuView::Manage, "uninstall")] {
            assert!(!build_gear_menu_rows(&restricted, v).iter().any(|row| row.key == key));
        }
    }

    #[test]
    fn w16_manage_default_aperture_shows_only_three_complete_core_rows() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut model = sample_game_gear_model(false, true);
        model.local_collections.clear();
        model.can_manage_controller_defaults = false;
        let scale = 1.8;
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let bounds = Rect::from_min_max(pos2(0.0, 72.0), viewport.max);
        let list = super::super::modals::FlatContextList::new(bounds, scale);
        let parent = build_gear_menu_rows(&model, GearMenuView::Root);
        let children = build_gear_menu_rows(&model, GearMenuView::Manage);
        let anchor = parent.iter().position(|row| row.key == "manage").unwrap();
        let (_, child) = gear_manage_side_layout(bounds, list, &parent, anchor, &children).unwrap();
        assert_eq!(&children[..3].iter().map(|row| row.key).collect::<Vec<_>>(), &["hide", "private", "uninstall"]);
        assert!(children.iter().any(|row| row.key == "move"));
        assert!((child.width() - 504.0).abs() < 1e-3);
        assert!((child.height() - (3.0 * list.row_h + list.gap)).abs() < 1e-3);
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        state.push_submenu(GearMenuView::Manage, gear_row_id(model.app_id, GearMenuView::Root, "manage", anchor));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            assert_eq!(draw_gear_menu(&mut state, ui, viewport, scale, 1.0, 0.0, &model), (None, false));
            for key in ["hide", "private", "uninstall"] {
                let id = gear_row_id(model.app_id, GearMenuView::Manage, key, 0);
                assert!(ui.ctx().read_response(id).is_some_and(|r| r.interact_rect.height() >= list.row_h - 1e-3));
            }
            let browse = gear_row_id(model.app_id, GearMenuView::Manage, "browse", 0);
            assert!(ui.ctx().read_response(browse).is_none_or(|r| r.interact_rect.height() < 1e-3));
        });
        out.textures_delta.clear();
        assert_eq!(out.shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
            if rect.fill == Color32::from_white_alpha(76) && rect.rect.height() > 18.0
            && (rect.rect.width() - 3.0).abs() < 1e-3 && rect.rect.right() < child.right())).count(), 1);
    }

    #[test]
    fn w16_properties_header_paints_the_same_rail_boundary_without_action_targets() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let header = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 72.0));
        let body = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = compute_properties_layout(body, 1.8);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_properties_header_backdrop(ui.painter(), header, 1.8);
        });
        out.textures_delta.clear();
        let expected = Rect::from_min_max(header.min, pos2(layout.nav_rect.right(), header.bottom()));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
            if r.rect == expected && r.fill == SpPalette::PROPERTIES_NAV_BG)));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
            if r.rect == header && r.fill == SpPalette::PROPERTIES_CONTENT_BG)));
    }

    #[test]
    fn w16_gear_uses_flat_chevrons_without_changing_active_manage_key() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let model = sample_game_gear_model(false, true);
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        let id = gear_row_id(model.app_id, GearMenuView::Root, "manage", 0);
        state.focus.current = Some(id);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            assert_eq!(draw_gear_menu(&mut state, ui, viewport, 1.8, 1.0, 0.0, &model), (None, false));
            assert_eq!(state.focus.current, Some(id));
            assert!(state.focus.exists(id));
        });
        out.textures_delta.clear();
        assert!(collect_text_strings(&out.shapes).iter().all(|text| text != icons::CARET_RIGHT));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Path(path) if path.points.len() == 3)));
    }



    #[test]
    fn w22_properties_dropdown_visibility_is_read_only_and_for_the_same_game() {
        let ctx = egui::Context::default();
        let id = 440;
        let key = properties_dropdown_key();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!properties_dropdown_is_open(ui, id));
            let scope = PropertiesDropdownScope { owner: 7, app: id, visit: 1, tab: GamePropertiesTab::Controller };
            let sheet = PropertiesDropdownSession::new(scope, PropertiesDropdownKind::SteamInput,
                ui.ctx().cumulative_frame_nr()).unwrap();
            ui.ctx().data_mut(|d| d.insert_temp(key, sheet));
            assert!(properties_dropdown_is_open(ui, id));
            assert!(!properties_dropdown_is_open(ui, id + 1));
            assert_eq!(ui.ctx().data(|d| d.get_temp::<PropertiesDropdownSession>(key)), Some(sheet));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn w52ai_properties_dropdown_is_bound_to_exact_owner_app_visit_tab_and_frame() {
        use GamePropertiesTab::*;
        let live = PropertiesDropdownScope { owner: 7, app: 42, visit: 1, tab: Updates };
        let sheet = PropertiesDropdownSession::new(live, PropertiesDropdownKind::AutoUpdate, 100).unwrap();
        assert!(sheet.current(Some(live), 100) && sheet.current(Some(live), 101));
        for rival in [
            PropertiesDropdownScope { owner: 8, ..live },
            PropertiesDropdownScope { app: 43, ..live },
            PropertiesDropdownScope { visit: 2, ..live },
            PropertiesDropdownScope { tab: Controller, ..live },
        ] {
            assert!(!sheet.current(Some(rival), 101));
        }
        assert!(!sheet.current(None, 101));
        assert!(!sheet.current(Some(live), 99));
        assert!(!sheet.current(Some(live), 102));
        assert!(PropertiesDropdownSession::new(live, PropertiesDropdownKind::SteamInput, 100).is_none());
        assert!(PropertiesDropdownSession::new(PropertiesDropdownScope { owner: 0, ..live },
            PropertiesDropdownKind::AutoUpdate, 100).is_none());
    }

    fn w09_h6_picker_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_medium(30.0).family, fallback);
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn w09_h6_direction_and_confirm_only_move_all_three_pickers() {
        use super::super::gap5_geometry::Menu;
        for (menu, title) in [(Menu::Proton, "Compatibility"), (Menu::Language, "Language"),
            (Menu::Resolution, "Resolution")]
        {
            let ctx = w09_h6_picker_context();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 480.0));
            let id = Id::new(("h6", title));
            let mut focus = Focus::default();
            let mut input = PropertiesDropdownInput::default();
            let options = ["Default", "Option 1", "Option 2"];

            let mut draw = |dir, press, events| {
                let mut result = SpDropdownOutcome::Open;
                ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    let mut dir = dir;
                    let mut press = press;
                    for action in crate::bigpicture::input::keyboard(ui.ctx(), false) {
                        match action {
                            Press::Move(d) => dir = Some(d),
                            Press::A => press = true,
                            _ => {}
                        }
                    }
                    focus.begin(ui, dir, press);
                    result = show_properties_adaptive_picker(
                        ui, &mut focus, screen, id, menu, &options, Some(0), 1.0, title, &mut input,
                    );
                }).textures_delta.clear();
                (result, focus.current)
            };
            let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed,
                repeat: false, modifiers: egui::Modifiers::NONE };

            assert_eq!(draw(None, true, vec![]), (SpDropdownOutcome::Open, Some(id.with(0_usize))));
            assert_eq!(draw(Some(Dir::Down), true, vec![]),
                (SpDropdownOutcome::Open, Some(id.with(1_usize))));
            assert_eq!(draw(Some(Dir::Left), true, vec![]),
                (SpDropdownOutcome::Open, Some(id.with(1_usize))), "no confirm at a directional boundary");
            assert_eq!(draw(None, false, vec![key(egui::Key::ArrowDown, true), key(egui::Key::Enter, true)]),
                (SpDropdownOutcome::Open, Some(id.with(2_usize))));
            assert_eq!(draw(None, false, vec![key(egui::Key::ArrowDown, false), key(egui::Key::Enter, false)]).0,
                SpDropdownOutcome::Open);
            assert_eq!(draw(None, false, vec![key(egui::Key::Enter, true)]).0, SpDropdownOutcome::Selected(2));
        }
    }

    #[test]
    fn w09_h6_long_picker_keeps_scrolling_and_accepts_a_fresh_primary_tap() {
        use super::super::gap5_geometry::Menu;
        for menu in [Menu::Proton, Menu::Language, Menu::Resolution] {
            let ctx = w09_h6_picker_context();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 220.0));
            let id = Id::new("h6 long picker");
            let mut focus = Focus::default();
            let mut input = PropertiesDropdownInput::default();
            let labels: Vec<_> = (0..16).map(|i| format!("Available option {i}")).collect();
            let options: Vec<_> = labels.iter().map(String::as_str).collect();
            let mut draw = |dir, press, events| {
                let mut result = SpDropdownOutcome::Open;
                ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    focus.begin(ui, dir, press);
                    result = show_properties_adaptive_picker(
                        ui, &mut focus, screen, id, menu, &options, Some(0), 1.0, "Options", &mut input,
                    );
                }).textures_delta.clear();
                (result, focus.current)
            };
            let primary = |pos, pressed| egui::Event::PointerButton { pos, pressed, button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE };

            assert_eq!(draw(None, false, vec![]).0, SpDropdownOutcome::Open);
            assert_eq!(draw(None, false, vec![]).0, SpDropdownOutcome::Open);
            assert!(ctx.read_response(id.with(15_usize)).is_none(), "clipped row has no clickable response");

            // Use only visible primary hit rectangles for both ends of
            // each drag, then observe the final row without a D-pad step.
            for _ in 0..options.len() {
                if ctx.read_response(id.with(15_usize)).is_some() {
                    break;
                }
                let visible: Vec<_> = (0..options.len()).filter_map(|i| {
                    ctx.read_response(id.with(i)).map(|row| row.interact_rect.center())
                }).collect();
                let (start, end) = (*visible.last().unwrap(), visible[0]);
                assert!(start.y > end.y + 8.0);
                assert_eq!(draw(None, false, vec![egui::Event::PointerMoved(start), primary(start, true)]).0,
                    SpDropdownOutcome::Open);
                assert_eq!(draw(None, false, vec![egui::Event::PointerMoved(end)]).0, SpDropdownOutcome::Open);
                assert_eq!(draw(None, false, vec![primary(end, false), egui::Event::PointerGone]).0,
                    SpDropdownOutcome::Open);
                assert_eq!(draw(None, false, vec![]).0, SpDropdownOutcome::Open);
            }
            let last = ctx.read_response(id.with(15_usize)).expect("touch reaches the final option")
                .interact_rect.center();
            assert_eq!(draw(None, false, vec![egui::Event::PointerMoved(last), primary(last, true)]).0,
                SpDropdownOutcome::Open);
            assert_eq!(draw(None, false, vec![primary(last, false)]).0, SpDropdownOutcome::Selected(15));
        }
    }

    #[test]
    fn w09_h6_cancel_choice_and_scoped_back_restore_the_real_opener() {
        use super::super::gap5_geometry::Menu;
        let ctx = w09_h6_picker_context();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 480.0));
        let id = Id::new("h6 cancel");
        let mut focus = Focus::default();
        let mut input = PropertiesDropdownInput::default();
        for (dir, confirm, expected) in [
            (None, false, SpDropdownOutcome::Open),
            (Some(Dir::Down), true, SpDropdownOutcome::Open),
            (None, true, SpDropdownOutcome::Cancelled),
        ] {
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, dir, confirm);
                assert_eq!(show_properties_adaptive_picker(
                    ui, &mut focus, screen, id, Menu::Proton, &["Default"], Some(0), 1.0, "Options", &mut input,
                ), expected);
            }).textures_delta.clear();
        }
        for kind in [PropertiesDropdownKind::Language, PropertiesDropdownKind::Resolution] {
            let mut bp = BigPicture::default();
            bp.open(Page::GameManage(42), 1.0);
            let scope = PropertiesDropdownScope { owner: 7, app: 42, tab: kind.tab(), visit: bp.page_since.to_bits() };
            bp.manage.property_tab = scope.tab;
            let preference_key = if kind.requires_preference_key() {
                let mut state = client::State::default();
                state.steam_id = scope.owner;
                state.launch_epoch = 1;
                let mut key = None;
                ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    key = property_preference_key(&bp, ui, scope.app, Some(scope.owner), &state, false);
                }).textures_delta.clear();
                Some(key.expect("fixture has the live view preference key"))
            } else {
                None
            };
            let frame = ctx.cumulative_frame_nr();
            // Seed an already-open sheet on both targets to exercise cleanup,
            // without relaxing the platform gate on opening Resolution.
            let sheet = PropertiesDropdownSession {
                scope, kind, last_frame: frame, opened_frame: frame,
                input: PropertiesDropdownInput::default(), preference_key, resolution_more: false,
                steam_input_review: None, auto_update_expected: None,
                back: Some(PropertiesPickerReturn::capture(&bp, &ctx, scope, 1, kind.origin(42))),
            };
            assert!(sheet.preference_current(preference_key));
            assert!(!sheet.preference_current(None));
            assert!(!sheet.preference_current(preference_key.map(|live| live.with("new login"))));
            ctx.data_mut(|d| d.insert_temp(properties_dropdown_key(), sheet));
            assert!(!dismiss_properties_dropdown_on_back(&mut bp, &ctx, Some(8)), "wrong viewer");
            assert_eq!(
                ctx.data(|d| d.get_temp::<PropertiesDropdownSession>(properties_dropdown_key())),
                Some(sheet),
                "wrong viewer must not retire the current sheet"
            );
            assert!(dismiss_properties_dropdown_on_back(&mut bp, &ctx, Some(7)));
            assert!(matches!(bp.page(), Page::GameManage(42)));
            assert_eq!(bp.focus.current, Some(kind.tab().id()), "the live parent verifies before restoring");
            let opener = properties_picker_return_opener(&bp, &ctx, Some(scope), 1).unwrap();
            restore_properties_picker_opener(&mut bp.focus, opener);
            assert_eq!(bp.focus.current, Some(kind.origin(42)));
            assert!(!bp.focus.take_press());
            assert_eq!(bp.focus.last_dir, None);
            assert_eq!(properties_picker_return_opener(&bp, &ctx, Some(scope), 2), None,
                "a new login must not inherit the closed picker");
            assert!(!dismiss_properties_dropdown_on_back(&mut bp, &ctx, Some(7)), "already dismissed");
        }
    }

    #[test]
    fn w36_properties_picker_cancel_returns_to_the_live_field_after_focus_end() {
        use super::super::gap5_geometry::Menu;

        for (menu, tab, opener) in [
            (Menu::Language, GamePropertiesTab::General, PropertiesDropdownKind::Language.origin(42)),
            (Menu::Resolution, GamePropertiesTab::General, PropertiesDropdownKind::Resolution.origin(42)),
            (Menu::Proton, GamePropertiesTab::Compatibility, Id::unique(("bp-manage-compat-tool", 42_u32))),
        ] {
            for (scale, text_pct) in [(1.0, 100), (1.25, 125), (1.5, 150)] {
                let ctx = egui::Context::default();
                let mut fonts = egui::FontDefinitions::default();
                let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                for family in [w::font_medium(30.0).family, w::font_semibold(30.0).family, w::font_bold(30.0).family] {
                    fonts.families.insert(family, fallback.clone());
                }
                ctx.set_fonts(fonts);
                super::super::settings_paint::publish_native_text_scale(&ctx, text_pct);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
                let picker_view = Rect::from_min_max(pos2(8.0, 50.0), pos2(952.0, 486.0));
                let id = Id::new(("w36-properties-picker", tab));
                let mut bp = BigPicture::default();
                bp.open(Page::GameManage(42), 1.0);
                bp.manage.property_tab = tab;
                let scope = PropertiesDropdownScope { owner: 7, app: 42, visit: bp.page_since.to_bits(), tab };
                let mut input = PropertiesDropdownInput::default();
                let options = ["Previously saved verified option", "Another supported option with a deliberately long label"];
                let title = "Deliberately long localized option-sheet title";
                let paint_parent_field = |ui: &Ui, focus: &mut Focus| {
                    let layout = compute_properties_layout(picker_view, scale);
                    paint_properties_left_rail(
                        ui, focus, layout,
                        (42, "A very long synthetic game title with enough words to require ellipsis at every scale"),
                        tab, &GamePropertiesTab::ALL, false, (scale, scale), RailProfile::Existing,
                    );
                    let row = Rect::from_min_size(
                        layout.content_rect.min + vec2(12.0, 130.0 * scale), vec2(410.0, 64.0 * scale),
                    );
                    let activated = match menu {
                        Menu::Language => paint_property_language_entry(
                            ui, focus, opener, row, layout.content_rect, "Installed", None,
                            scale, PropertyLanguageAccess::Select, true,
                        ),
                        _ => paint_properties_card_dropdown(
                            ui, focus, opener, row, layout.content_rect, "Current preference",
                            None, "Previously saved verified option", scale,
                        ),
                    };
                    (row, activated)
                };
                // Page arrival retires old pointer geometry. Paint the live
                // opener before opening its picker, just as the real route does.
                ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    bp.focus.current = Some(opener);
                    bp.focus.begin(ui, None, false);
                    let (row, activated) = paint_parent_field(ui, &mut bp.focus);
                    assert!(!activated, "the initial parent frame is neutral");
                    bp.focus.end(&[tab.id()], tab.id());
                    assert_eq!(bp.focus.current, Some(opener));
                    assert_eq!(bp.focus.focused(), Some((row, Place::Page)));
                }).textures_delta.clear();
                for step in 0..3 {
                    ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        let cancel = step == 2;
                        if cancel {
                            bp.focus.current = Some(id.with(options.len()));
                        }
                        bp.focus.begin(ui, None, cancel);
                        let outcome = show_properties_adaptive_picker(
                            ui, &mut bp.focus, picker_view, id, menu, &options, Some(0), scale,
                            title, &mut input,
                        );
                        if !cancel {
                            assert_eq!(outcome, SpDropdownOutcome::Open);
                            // The actual response, including at 150%, never bleeds
                            // under the adjacent header or footer.
                            let first = id.with(0_usize);
                            let response = ui.ctx().read_response(first)
                                .expect("the painted saved option has a real pointer target");
                            let r = response.interact_rect;
                            assert!(r.is_positive() && picker_view.contains_rect(r));
                            assert!(response.enabled() && response.sense.senses_click());
                            assert!(r.height() + 0.01 >= paint::MIN_HIT_TARGET_PX);
                            assert_eq!(bp.focus.current, Some(first));
                            assert_eq!(bp.focus.focused(), Some((r, Place::Page)));
                            return;
                        }
                        assert_eq!(outcome, SpDropdownOutcome::Cancelled);
                        let rail = tab.id();
                        let target = Rect::from_min_size(pos2(4.0, 120.0), vec2(140.0, 62.0));
                        // Reproduce the original exit: the logical assignment
                        // alone loses to the currently registered modal options.
                        bp.focus.current = Some(opener);
                        bp.focus.end(&[rail], rail);
                        assert_ne!(bp.focus.current, Some(opener));

                        queue_properties_picker_return(&mut bp, ui.ctx(), scope, 3, opener);
                        assert!(!bp.focus.exists(opener));
                        assert!(!bp.focus.exists(id.with(0_usize)));
                        bp.focus.item(ui, rail, target, screen, Place::Bar);
                        // A late rail registration on this retired closing
                        // pass cannot overwrite the logical parent opener.
                        assert!(!bp.focus.end(&[rail], rail));
                        assert_eq!(bp.focus.current, Some(opener));
                        assert!(!bp.focus.exists(opener), "no surrogate opener geometry");
                    }).textures_delta.clear();
                }

                ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    bp.focus.begin(ui, Some(Dir::Down), true);
                    let actual = properties_picker_return_opener(&bp, ui.ctx(), Some(scope), 3);
                    assert_eq!(actual, Some(opener));
                    restore_properties_picker_opener(&mut bp.focus, actual.unwrap());
                    let (row, activated) = paint_parent_field(ui, &mut bp.focus);
                    assert!(!activated, "the closing action must not enter or write the parent field");
                    assert_eq!(bp.focus.last_dir, None);
                    bp.focus.end(&[tab.id()], tab.id());
                    assert_eq!(bp.focus.current, Some(opener));
                    assert_eq!(bp.focus.focused(), Some((row, Place::Page)));
                }).textures_delta.clear();
            }
        }
    }

    #[test]
    fn w36_properties_picker_return_rejects_different_scope_and_expired_frame() {
        let scope = PropertiesDropdownScope { owner: 7, app: 42, visit: 10, tab: GamePropertiesTab::General };
        let root = egui::ViewportId::ROOT;
        let pending = PropertiesPickerReturn {
            scope, login: 3, focus_epoch: 5, viewport: root,
            closed_frame: 20, opener: PropertiesDropdownKind::Language.origin(42),
        };
        assert!(pending.current(Some(scope), 3, 5, root, 20));
        assert!(pending.current(Some(scope), 3, 5, root, 21));
        assert!(!pending.current(None, 3, 5, root, 21));
        for other in [
            PropertiesDropdownScope { owner: 8, ..scope },
            PropertiesDropdownScope { app: 43, ..scope },
            PropertiesDropdownScope { visit: 11, ..scope },
            PropertiesDropdownScope { tab: GamePropertiesTab::Compatibility, ..scope },
        ] {
            assert!(!pending.current(Some(other), 3, 5, root, 21));
        }
        assert!(!pending.current(Some(scope), 4, 5, root, 21));
        assert!(!pending.current(Some(scope), 3, 6, root, 21));
        assert!(!pending.current(Some(scope), 3, 5, egui::ViewportId::from_hash_of("other"), 21));
        assert!(!pending.current(Some(scope), 3, 5, root, 19));
        assert!(!pending.current(Some(scope), 3, 5, root, 22));
    }

    #[test]
    fn w52ai_properties_dropdown_rejects_first_frame_old_option_focus_and_pointer_release() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let scope = PropertiesDropdownScope { owner: 7, app: 42, visit: 1, tab: GamePropertiesTab::Controller };
        let mut sheet = PropertiesDropdownSession::new(scope, PropertiesDropdownKind::SteamInput, 1).unwrap();
        let mut focus = Focus::default();
        let sig_a = Id::new("old choices");
        let sig_b = Id::new("changed choices");
        // The real painter uses the same title/index IDs for every app/visit.
        let option = Id::unique(("sp-dropdown-opt", "Fixture", 1_usize));
        for (frame, sig, pointer, expected_ready, expected_reset) in [
            (1, sig_a, true, false, true),
            (2, sig_a, true, false, false),
            (3, sig_a, false, true, false),
            (4, sig_b, false, false, true),
            (5, sig_b, false, true, false),
        ] {
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(option);
                focus.begin(ui, None, true);
                let (ready, reset) = sheet.observe(sig, frame, pointer, false);
                assert_eq!((ready, reset), (expected_ready, expected_reset));
                let controller = prepare_properties_dropdown_input(&mut focus, "Fixture", 3, 0, ready, reset);
                assert_eq!(controller, expected_ready.then_some(1));
                let outcome = primitives::sp_dropdown_overlay(ui, &mut focus, screen,
                    "Fixture", &["Default", "Enable", "Disable"], 0, 1.0);
                // No settings writer is invoked: observe the real painter only.
                assert_eq!(matches!(outcome, SpDropdownOutcome::Selected(1)), expected_ready);
                if reset { assert_eq!(focus.current, Some(Id::unique(("sp-dropdown-opt", "Fixture", 0_usize)))); }
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w52ai_properties_dropdown_cannot_transfer_a_from_an_invalid_option() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let mut focus = Focus::default();
        let title = "Fixture";
        let options = ["Default", "Enable", "Disable"];
        for (old_focus, expected) in [(GamePropertiesTab::Controller.id(), None),
            (properties_dropdown_option_id(title, 2), Some(2))]
        {
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(old_focus);
                focus.begin(ui, None, true);
                let controller = prepare_properties_dropdown_input(&mut focus, title, options.len(), 0, true, false);
                assert_eq!(controller, expected);
                let result = primitives::sp_dropdown_overlay(ui, &mut focus, screen, title, &options, 0, 1.0);
                assert_eq!(match result { SpDropdownOutcome::Selected(idx) => Some(idx), _ => None }, expected);
                if expected.is_none() {
                    assert_eq!(focus.current, Some(properties_dropdown_option_id(title, 0)));
                    assert!(!focus.take_press());
                }
            }).textures_delta.clear();
        }
        assert!(properties_dropdown_choice_deliberate(true, false, 2, Some(2), None));
        assert!(!properties_dropdown_choice_deliberate(true, true, 2, Some(2), None));
        assert!(!properties_dropdown_choice_deliberate(true, false, 2, Some(1), None));
        assert!(properties_dropdown_choice_deliberate(true, false, 2, None, Some(2)));
        assert!(!properties_dropdown_choice_deliberate(false, false, 2, None, Some(2)));
    }

    #[test]
    fn w52ai_properties_dropdown_fresh_pointer_press_never_crosses_signature_or_gap() {
        let scope = PropertiesDropdownScope { owner: 7, app: 42, visit: 1, tab: GamePropertiesTab::Controller };
        let mut sheet = PropertiesDropdownSession::new(scope, PropertiesDropdownKind::SteamInput, 1).unwrap();
        let a = Id::new("choices-a");
        let b = Id::new("choices-b");
        // A release arrives from a prior scope with no fresh press.
        assert_eq!(sheet.observe(a, 1, true, false), (false, true));
        assert!(!sheet.input.primary_press_armed);
        assert_eq!(sheet.observe(a, 2, false, false), (true, false));
        assert_eq!(sheet.observe(a, 3, true, false), (true, false));
        assert!(!sheet.input.primary_press_armed);
        sheet.observe(a, 4, false, false);
        // A genuine new press/release belongs only to these options.
        assert_eq!(sheet.observe(a, 5, true, true), (true, false));
        assert!(sheet.input.primary_press_armed);
        sheet.observe(a, 5, false, false); // consumed event in a second layout pass
        assert!(sheet.input.primary_press_armed);
        sheet.observe(a, 6, true, false); // release
        assert!(sheet.input.primary_press_armed);
        sheet.input.consume_primary_release(6);
        assert!(!sheet.input.primary_press_armed);
        sheet.observe(a, 6, true, true); // repeated layout, same event
        assert!(!sheet.input.primary_press_armed);
        sheet.observe(a, 7, false, false);
        assert!(!sheet.input.primary_press_armed);
        sheet.observe(a, 8, true, true);
        assert!(sheet.input.primary_press_armed);
        assert_eq!(sheet.observe(b, 9, true, false), (false, true));
        assert!(!sheet.input.primary_press_armed);
        sheet.observe(b, 10, false, false);
        sheet.observe(b, 11, true, true);
        assert!(sheet.input.primary_press_armed);
        assert_eq!(sheet.observe(b, 13, true, false), (false, true));
        assert!(!sheet.input.primary_press_armed);
        sheet.observe(b, 14, false, false);
        assert_eq!(sheet.observe(b, 15, true, true), (true, false));
        sheet.input.block_activation(15); // invalid/fallback focus, or rejected selection
        assert_eq!(sheet.observe(b, 15, true, true), (false, false));
        assert!(!sheet.input.primary_press_armed);
        assert_eq!(sheet.observe(b, 16, false, false), (true, false));
    }

    #[test]
    fn w52ai_properties_dropdown_fresh_primary_click_uses_real_response() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let title = "Fixture";
        let options = ["Default", "Enable", "Disable"];
        let scope = PropertiesDropdownScope { owner: 7, app: 42, visit: 1, tab: GamePropertiesTab::Controller };
        let signature = Id::new((scope, title, options, 0));
        let mut sheet = PropertiesDropdownSession::new(scope, PropertiesDropdownKind::SteamInput, ctx.cumulative_frame_nr()).unwrap();
        let mut focus = Focus::default();
        let mut frame_ix = 0;
        let mut render = |events: Vec<egui::Event>| {
            let mut accepted = None;
            let mut visible_target = None;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                time: Some(frame_ix as f64 * 0.1), events, ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let frame = ctx.cumulative_frame_nr();
                let (down, pressed, released) = ui.input(|i| (i.pointer.primary_down(),
                    i.pointer.button_pressed(egui::PointerButton::Primary),
                    i.pointer.button_released(egui::PointerButton::Primary)));
                let (ready, reset) = sheet.observe(signature, frame, down || released, pressed);
                let ready = ready && !reset && properties_dropdown_focused_index(&focus, title, options.len()).is_some();
                if !ready { sheet.input.block_activation(frame); }
                let controller = prepare_properties_dropdown_input(&mut focus, title, options.len(), 0, ready, reset);
                let outcome = primitives::sp_dropdown_overlay(ui, &mut focus, screen, title, &options, 0, 1.0);
                // Read this pass's real option geometry before egui swaps its
                // widget stores. Only a neutral painted option supplies a tap target.
                if !down && !pressed && !released {
                    visible_target = ctx.read_response(properties_dropdown_option_id(title, 1))
                        .filter(|r| r.interact_rect.is_positive()).map(|r| r.interact_rect.center());
                }
                let pointer = properties_shared_dropdown_pointer_choice(
                    &sheet.input, &outcome, options.len(), released,
                );
                if released { sheet.input.consume_primary_release(frame); }
                // Exercise actual animated modal hit-testing but never dispatch an action.
                // The old row Response is not authoritative on the modal-owned pointer pass.
                if let SpDropdownOutcome::Selected(idx) = outcome
                    && properties_dropdown_choice_deliberate(ready, focus.moved, idx, controller, pointer)
                {
                    accepted = Some(idx);
                }
            }).textures_delta.clear();
            frame_ix += 1;
            (accepted, visible_target)
        };
        assert_eq!(render(vec![]).0, None);
        let (accepted, visible_target) = render(vec![]);
        assert_eq!(accepted, None);
        let at = visible_target.expect("option is actually visible in this neutral paint");
        let pointer = |pressed| egui::Event::PointerButton {
            pos: at, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(render(vec![egui::Event::PointerMoved(at), pointer(true)]).0, None);
        assert_eq!(render(vec![pointer(false)]).0, Some(1));
        assert_eq!(render(vec![]).0, None);
    }

    #[test]
    fn m9_w19_properties_shared_dropdown_keeps_fresh_scope_and_release_guard() {
        let mut input = PropertiesDropdownInput::default();
        let signature = Id::new("fresh-modal");
        let other = Id::new("other-modal");
        let selected = SpDropdownOutcome::Selected(1);
        assert_eq!(input.observe(signature, 10, true, true), (false, true));
        assert_eq!(properties_shared_dropdown_pointer_choice(&input, &selected, 3, true), None);
        assert_eq!(input.observe(signature, 11, false, false), (true, false));
        input.observe(signature, 12, true, true);
        assert_eq!(properties_shared_dropdown_pointer_choice(&input, &selected, 3, false), None);
        input.observe(signature, 13, true, false);
        assert_eq!(properties_shared_dropdown_pointer_choice(&input, &selected, 1, true), None);
        assert_eq!(properties_shared_dropdown_pointer_choice(&input, &SpDropdownOutcome::Open, 3, true), None);
        assert_eq!(properties_shared_dropdown_pointer_choice(&input, &selected, 3, true), Some(1));
        input.consume_primary_release(13);
        assert_eq!(properties_shared_dropdown_pointer_choice(&input, &selected, 3, true), None);
        input.observe(signature, 14, false, false);
        input.observe(signature, 15, true, true);
        input.observe(other, 16, true, false);
        assert_eq!(properties_shared_dropdown_pointer_choice(&input, &selected, 3, true), None);
    }

    #[test]
    fn w52ai_properties_dropdown_rejected_choice_restores_authoritative_option() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let title = "Fixture";
        let mut focus = Focus::default();
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            // Model a rejected old pointer selection on a different option.
            focus.current = Some(properties_dropdown_option_id(title, 2));
            focus.begin(ui, None, true);
            focus.by_pointer = true;
            assert!(restore_properties_dropdown_selection(&mut focus, title, 3, 1));
            assert_eq!(focus.current, Some(properties_dropdown_option_id(title, 1)));
            assert!(!focus.by_pointer && !focus.take_press());
            let result = primitives::sp_dropdown_overlay(ui, &mut focus, screen, title,
                &["Default", "Enable", "Disable"], 1, 1.0);
            assert!(matches!(result, SpDropdownOutcome::Open));
        }).textures_delta.clear();
    }

    #[test]
    fn w21_manage_uninstall_focus_has_no_fade_until_the_real_list_scrolls() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let model = sample_game_gear_model(false, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let bounds = Rect::from_min_max(pos2(0.0, chrome::header_height(screen, 1.8)), screen.max);
        let root = build_gear_menu_rows(&model, GearMenuView::Root);
        let rows = build_gear_menu_rows(&model, GearMenuView::Manage);
        let idx = root.iter().position(|row| row.key == "manage").unwrap();
        let list = super::super::modals::FlatContextList::new(bounds, 1.8);
        let (_, child) = gear_manage_side_layout(bounds, list, &root, idx, &rows).unwrap();
        let i = rows.iter().position(|row| row.key == "uninstall").unwrap();
        let focus_id = gear_row_id(model.app_id, GearMenuView::Manage, "uninstall", i);
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        state.push_submenu(GearMenuView::Manage, gear_row_id(model.app_id, GearMenuView::Root, "manage", idx));
        let mut render = |offset: f32, now: f64| {
            state.scroll.pos = offset;
            state.scroll.target = offset;
            state.focus.current = Some(focus_id);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                ..Default::default() }, |ui| {
                assert_eq!(draw_gear_menu(&mut state, ui, screen, 1.8, now, 0.0, &model), (None, false));
                assert!(state.focus.exists(focus_id));
            });
            out.textures_delta.clear();
            out.shapes
        };
        let fade_at_bottom = |shapes: &[egui::epaint::ClippedShape]| shapes.iter().any(|item|
            matches!(&item.shape, egui::Shape::Mesh(mesh) if mesh.vertices.len() == 4
                && mesh.vertices.iter().any(|v| v.pos == child.right_bottom() && v.color == SpPalette::GREYNEUTRAL_6)
                && mesh.vertices.iter().any(|v| v.pos.x == child.left() && v.pos.y > child.top()
                    && v.color == Color32::TRANSPARENT)));
        let start = render(0.0, 1.0);
        assert!(start.iter().any(|item| matches!(&item.shape, egui::Shape::Rect(r)
            if r.fill == SpPalette::FOCUS_BG && (r.rect.bottom() - child.bottom()).abs() < 0.001
                && r.rect.left() == child.left() && r.rect.right() == child.right())));
        assert!(!fade_at_bottom(&start), "the complete focused row retains its white face");
        let shifted = render(list.row_h * 0.3, 1.1);
        assert!(fade_at_bottom(&shifted), "a truly scrolling list retains its overflow fade");
    }

    #[test]
    fn w17_manage_keeps_local_privacy_visible_inline_and_one_scrollbar() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let model = sample_game_gear_model(false, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let bounds = Rect::from_min_max(pos2(0.0, 72.0), screen.max);
        let root = build_gear_menu_rows(&model, GearMenuView::Root);
        let idx = root.iter().position(|row| row.key == "manage").unwrap();
        let (_, child) = gear_manage_side_layout(bounds, super::super::modals::FlatContextList::new(bounds, 1.8),
            &root, idx, &build_gear_menu_rows(&model, GearMenuView::Manage)).unwrap();
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        state.push_submenu(GearMenuView::Manage, gear_row_id(model.app_id, GearMenuView::Root, "manage", idx));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert_eq!(draw_gear_menu(&mut state, ui, screen, 1.8, 1.0, 0.0, &model), (None, false));
            assert!(state.focus.exists(gear_row_id(model.app_id, GearMenuView::Manage, "private", 1)));
        });
        out.textures_delta.clear();
        let lookup = |label| out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() * 0.5),
            _ => None,
        }).unwrap();
        let title = lookup(t!("Mark as private"));
        let scope = lookup(t!("Local only"));
        assert!((title.y - scope.y).abs() < 0.01 && scope.x > title.x + 100.0);
        let indicators = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect.width() >= 2.0 && r.rect.width() <= 3.1 && r.rect.height() > 25.0
                && r.rect.left() > child.right() - 11.0 && child.contains_rect(r.rect))).count();
        assert_eq!(indicators, 1, "the child uses exactly one shared scrolling affordance");
    }

    #[test]
    fn w14_manage_keeps_parent_visible_but_only_registers_child_on_wide_screen() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let model = sample_game_gear_model(false, true);
        let root = build_gear_menu_rows(&model, GearMenuView::Root);
        let anchor = root.iter().position(|r| r.key == "manage").unwrap();
        for (width, expect_side) in [(1280.0, true), (640.0, false)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 680.0));
            let bounds = Rect::from_min_max(pos2(0.0, chrome::header_height(screen, 1.0)), screen.max);
            let parent = gear_manage_side_layout(
                bounds, super::super::modals::FlatContextList::new(bounds, 1.0),
                &root, anchor, &build_gear_menu_rows(&model, GearMenuView::Manage),
            );
            assert_eq!(parent.is_some(), expect_side);
            if let Some((p, c)) = parent {
                assert!(bounds.contains_rect(p) && bounds.contains_rect(c));
                assert_eq!(p.right(), c.left());
            }
            let mut live = GameGearMenuState::new(440, 1.0);
            let manage = gear_row_id(440, GearMenuView::Root, "manage", anchor);
            live.push_submenu(GearMenuView::Manage, manage);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let (action, close) = draw_gear_menu(&mut live, ui, screen, 1.0, 2.0, 0.0, &model);
                assert_eq!((action, close), (None, false));
                assert!(!live.focus.exists(manage));
                assert!(!live.focus.exists(gear_row_id(440, GearMenuView::Root, "favorite", 0)));
                assert!(live.focus.exists(gear_row_id(440, GearMenuView::Manage, "hide", 0)));
            });
            out.textures_delta.clear();
            let labels = collect_text_strings(&out.shapes);
            assert_eq!(labels.iter().any(|l| l == t!("Add to Favorites")), expect_side);
            assert!(!live.handle_press(Press::B, 2.1));
            assert_eq!(live.view, GearMenuView::Root);
            assert_eq!(live.focus.current, Some(manage));
        }
    }

    #[test]
    fn w181_gear_preview_and_read_only_memberships_have_no_mutation_intent() {
        let mut model = sample_game_gear_model(false, true);
        model.can_reset_controller_defaults = false;
        model.can_manage_local_collections = false;
        let rows = build_gear_menu_rows(&model, GearMenuView::Root);
        assert!(rows.iter().any(|r| r.key == "developer"));
        assert!(rows.iter().any(|r| r.key == "collections" && r.label == t!("Collections")));
        assert!(!rows.iter().any(|r| r.key == "remove_collections"));
        let dev = build_gear_menu_rows(&model, GearMenuView::Developer);
        assert!(dev.iter().any(|r| r.key == "controller" && r.label == t!("Controller layout")));
        let cols = build_gear_menu_rows(&model, GearMenuView::AddToCollection);
        assert!(cols.iter().any(|r| r.key == "steam_collection_readonly" && r.local_collection_intent.is_none()));
        model.steam_read_only_collections.clear();
        assert!(!build_gear_menu_rows(&model, GearMenuView::Root).iter().any(|r| r.key == "collections"));
    }

    #[test]
    fn w185_static_gear_rows_preserve_identity_but_have_no_write_or_remove_action() {
        let mut model = sample_game_gear_model(false, true);
        model.can_manage_local_collections = false;
        model.steam_static_rows = vec![("uc-a".into(), "Same".into(), false), ("uc-b".into(), "Same".into(), true)];
        let root = build_gear_menu_rows(&model, GearMenuView::Root);
        assert!(root.iter().any(|r| r.key == "collections" && r.label == t!("Collections")));
        assert!(!root.iter().any(|r| r.key == "remove_collections"));
        let rows = build_gear_menu_rows(&model, GearMenuView::AddToCollection);
        let static_rows: Vec<_> = rows.iter().filter_map(|r| r.steam_key.as_deref().map(|key| (key, r.checked, r.key))).collect();
        assert_eq!(static_rows, [("uc-a", Some(false), "steam_collection_readonly"), ("uc-b", Some(true), "steam_collection_readonly")]);
        assert!(rows.iter().all(|r| r.local_collection_intent.is_none()));
        let rm = build_gear_menu_rows(&model, GearMenuView::RemoveFromCollection);
        assert!(rm.iter().all(|r| r.steam_key.is_none() && r.local_collection_intent.is_none()));
    }

    #[test]
    fn w11_gear_root_remove_is_local_only_and_developer_is_capability_gated() {
        let mut model = sample_game_gear_model(false, true);
        model.local_collections.push(GearLocalCollectionRow {
            group_key: 8, name: "Other".into(), count: 0, is_member: false,
        });
        let keys = |model: &GameGearMenuModel, view| {
            build_gear_menu_rows(model, view).iter().map(|row| row.key).collect::<Vec<_>>()
        };
        assert_eq!(keys(&model, GearMenuView::Root),
            ["favorite", "collections", "remove_collections", "manage", "developer", "properties", "cancel"]);
        let removal = build_gear_menu_rows(&model, GearMenuView::RemoveFromCollection);
        assert_eq!(removal.len(), 2);
        assert_eq!(removal[0].local_collection_intent, Some((7, false)));
        assert_eq!(removal[1].key, "back");
        assert!(!removal.iter().any(|r| r.label.contains("Valve Classics")));
        assert!(!keys(&model, GearMenuView::Manage).contains(&"developer"));
        assert_eq!(gear_row_id(440, GearMenuView::Root, "manage", 3), gear_row_id(440, GearMenuView::Root, "manage", 2));
        let add = GearMenuView::AddToCollection;
        let local = build_gear_menu_rows(&model, add);
        assert_ne!(gear_rendered_row_id(&model, add, &local[1], 1),
            gear_rendered_row_id(&model, add, &local[2], 2));

        model.local_collections[0].is_member = false;
        model.can_manage_controller_defaults = false;
        assert_eq!(keys(&model, GearMenuView::Root), ["favorite", "collections", "manage", "properties", "cancel"]);
        assert_eq!(keys(&model, GearMenuView::RemoveFromCollection), ["back"]);
        assert_eq!(keys(&model, GearMenuView::Developer), ["back"]);
        model.local_collections[0].is_member = true;
        model.can_manage_local_collections = false;
        assert_eq!(keys(&model, GearMenuView::RemoveFromCollection), ["back"]);
        assert!(!keys(&model, GearMenuView::AddToCollection).contains(&"local_collection"));
        assert!(keys(&model, GearMenuView::AddToCollection).contains(&"steam_collection_readonly"));
    }

    #[test]
    fn w11_gear_game_title_is_centered_above_the_root_panel() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 680.0));
        let model = sample_game_gear_model(false, true);
        let mut state = GameGearMenuState::new(440, 1.0);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert_eq!(draw_gear_menu(&mut state, ui, screen, 1.0, 2.0, 0.0, &model), (None, false));
        });
        out.textures_delta.clear();
        let title = out.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) if text.galley.text() == model.title.as_str() => {
                Some(Rect::from_min_size(text.pos, text.galley.size()))
            }
            _ => None,
        }).expect("gear caption");
        let rail = out.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Rect(rect) if rect.fill == SpPalette::GREYNEUTRAL_6 && rect.rect.width() >= 280.0 => {
                Some(rect.rect)
            }
            _ => None,
        }).expect("gear panel");
        assert!((title.center().x - rail.center().x).abs() < 0.75);
        assert!(title.bottom() < rail.top());
    }

    #[test]
    fn w11_gear_remove_cancel_and_developer_draw_through_existing_actions() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 680.0));
        let model = sample_game_gear_model(false, true);
        let mut frame_nr = 0_u32;
        let mut frame = |state: &mut GameGearMenuState| {
            frame_nr += 1;
            let now = 2.0 + f64::from(frame_nr) / 60.0;
            let mut actual = (None, false);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                actual = draw_gear_menu(state, ui, screen, 1.0, now, 0.0, &model);
            }).textures_delta.clear();
            actual
        };
        let mut state = GameGearMenuState::new(440, 1.0);
        let return_id = gear_row_id(440, GearMenuView::Root, "remove_collections", 2);
        state.focus.current = Some(return_id);
        assert!(!state.handle_press(Press::A, 2.0));
        assert_eq!(frame(&mut state), (None, false));
        assert_eq!(state.view, GearMenuView::RemoveFromCollection);
        assert!(!state.handle_press(Press::B, 2.0));
        assert_eq!(state.view, GearMenuView::Root);
        assert_eq!(state.focus.current, Some(return_id));
        assert!(!state.handle_press(Press::A, 2.0));
        assert_eq!(frame(&mut state), (None, false));
        assert_eq!(state.view, GearMenuView::Root, "return-frame A is retired");
        assert_eq!(state.focus.current, Some(return_id));
        assert!(!state.handle_press(Press::A, 2.1));
        assert_eq!(frame(&mut state), (None, false));
        let view = GearMenuView::RemoveFromCollection;
        assert_eq!(state.view, view);
        let removal = build_gear_menu_rows(&model, view);
        state.focus.current = Some(gear_rendered_row_id(&model, view, &removal[0], 0));
        assert_eq!(frame(&mut state), (None, false));
        assert!(!state.handle_press(Press::A, 2.2));
        assert_eq!(frame(&mut state), (Some(GameGearAction::ToggleLocalCollection {
            app_id: 440, group_key: 7, member: false,
        }), true));

        let mut state = GameGearMenuState::new(440, 1.0);
        state.focus.current = Some(gear_row_id(440, GearMenuView::Root, "developer", 4));
        assert!(!state.handle_press(Press::A, 2.0));
        assert_eq!(frame(&mut state), (None, false));
        assert_eq!(state.view, GearMenuView::Developer);
        assert!(!state.handle_press(Press::B, 2.0));
        let developer = gear_row_id(440, GearMenuView::Root, "developer", 4);
        assert_eq!(state.focus.current, Some(developer));
        assert!(!state.handle_press(Press::A, 2.0));
        assert_eq!(frame(&mut state), (None, false));
        assert_eq!(state.view, GearMenuView::Root);
        assert_eq!(state.focus.current, Some(developer));
        state.focus.current = Some(gear_row_id(440, GearMenuView::Root, "cancel", 6));
        assert!(!state.handle_press(Press::A, 2.1));
        assert_eq!(frame(&mut state), (None, true));
    }

    fn draw_collection_gear_test_frame(
        ctx: &egui::Context, state: &mut GameGearMenuState, model: &GameGearMenuModel, now: f64,
    ) -> (Option<GameGearAction>, bool) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 680.0));
        let mut actual = (None, false);
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
            actual = draw_gear_menu(state, ui, screen, 1.0, now, 0.0, model);
        }).textures_delta.clear();
        actual
    }

    #[test]
    fn tc7_gear_collection_focus_keeps_the_same_group_across_reorder() {
        for view in [GearMenuView::AddToCollection, GearMenuView::RemoveFromCollection] {
            let ctx = egui::Context::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut model = sample_game_gear_model(false, true);
            let mut other = model.local_collections[0].clone();
            other.group_key = 8;
            model.local_collections.push(other);
            let rows = build_gear_menu_rows(&model, view);
            let (idx, row) = rows.iter().enumerate().find(|(_, row)| row.local_collection_intent == Some((7, false))).unwrap();
            let focused = gear_rendered_row_id(&model, view, row, idx);
            let mut state = GameGearMenuState::new(model.app_id, 1.0);
            state.view = view;
            state.focus.current = Some(focused);
            assert_eq!(draw_collection_gear_test_frame(&ctx, &mut state, &model, 2.0), (None, false));

            // Equal labels and counts are not identities; only the group key is.
            model.local_collections.swap(0, 1);
            assert!(!state.handle_press(Press::A, 2.1));
            assert_eq!(draw_collection_gear_test_frame(&ctx, &mut state, &model, 2.1), (
                Some(GameGearAction::ToggleLocalCollection { app_id: model.app_id, group_key: 7, member: false }),
                view == GearMenuView::RemoveFromCollection,
            ));
            assert_eq!(state.focus.current, Some(focused));
        }
    }

    #[test]
    fn tc7_gear_collection_retirement_drops_pending_direction_and_activation() {
        for dir in [None, Some(Dir::Down)] {
            let ctx = egui::Context::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut model = sample_game_gear_model(false, true);
            let mut other = model.local_collections[0].clone();
            other.group_key = 8;
            model.local_collections.push(other);
            let view = GearMenuView::RemoveFromCollection;
            let rows = build_gear_menu_rows(&model, view);
            let mut state = GameGearMenuState::new(model.app_id, 1.0);
            state.view = view;
            state.focus.current = Some(gear_rendered_row_id(&model, view, &rows[0], 0));
            assert_eq!(draw_collection_gear_test_frame(&ctx, &mut state, &model, 2.0), (None, false));

            model.local_collections.remove(0);
            if let Some(dir) = dir { assert!(!state.handle_press(Press::Move(dir), 2.1)); }
            assert!(!state.handle_press(Press::A, 2.1));
            assert_eq!(draw_collection_gear_test_frame(&ctx, &mut state, &model, 2.1), (None, false));
            assert_eq!(state.view, view);
            assert!(!state.focus.take_press());
            let survivor = build_gear_menu_rows(&model, view);
            assert_eq!(state.focus.current, Some(gear_rendered_row_id(&model, view, &survivor[0], 0)));

            // Only a new edge after the replacement has been painted may act.
            assert!(!state.handle_press(Press::A, 2.2));
            assert_eq!(draw_collection_gear_test_frame(&ctx, &mut state, &model, 2.2), (
                Some(GameGearAction::ToggleLocalCollection { app_id: model.app_id, group_key: 8, member: false }),
                true,
            ));
        }
    }

    #[test]
    fn privacy_and_recording_rows_require_their_own_backend_evidence() {
        use super::super::super::system::recording::RecordingState as State;
        let mut game = sample_game_gear_model(false, true);
        for private in [None, Some(false), Some(true)] {
            game.private = private;
            let rows = build_gear_menu_rows(&game, GearMenuView::Manage);
            let row = rows.iter().find(|r| r.key == "private");
            assert_eq!(row.is_some(), private.is_some());
            assert_eq!(row.and_then(|r| r.checked), private);
        }
        for (source, target, expected) in [(None, 440, None), (Some(1), 440, None),
            (Some(0), 0, None), (Some(440), 440, Some(t!("Recording")))] {
            let state = State::Recording { started_unix_secs: 1, app_id: source };
            assert_eq!(recording_status_for_app(&state, target), expected);
        }
        assert_eq!(recording_status_for_app(&State::Unavailable { reason: "fixture" }, 440), Some("fixture"));
        assert_eq!(recording_status_for_app(&State::Saving, 440), None);
        assert_eq!(recording_status_for_app(&State::Idle, 440), None);
    }

    fn w29_gear_fixture(model: &GameGearMenuModel, view: GearMenuView, key: &'static str) -> GameGearMenuState {
        let mut state = GameGearMenuState::new(model.app_id, 0.0);
        state.observe_login(model.steam_account, 1);
        if view == GearMenuView::Manage {
            state.push_submenu(view, gear_row_id(model.app_id, GearMenuView::Root, "manage", 0));
        }
        state.focus.current = Some(gear_row_id(model.app_id, view, key, 0));
        state
    }

    #[test]
    fn w29_gear_full_row_and_exact_consecutive_geometry_not_one_pixel() {
        for scale in [1.0, 1.5] {
            let row = Rect::from_min_size(pos2(10.0, 20.0), vec2(280.0, 48.0) * scale);
            let clip = row.expand(2.0);
            assert!(gear_full_rect(row, clip));
            assert!(!gear_full_rect(row, Rect::from_min_max(pos2(row.left(), row.bottom()-1.0), row.max)));
            assert!(!gear_full_rect(row, Rect::from_min_max(row.min, pos2(row.right()-1.0, row.bottom()))));
            assert!(!gear_full_rect(row, Rect::NOTHING));
            let w = GearRowWitness { owner: 7, epoch: 1, app: 42, view: GearMenuView::Manage, visit: 2,
                id: Id::unique("private"), row: gear_row("private", "fixture"), rect: row, clip };
            let mut guard = GearInputGuard::default();
            assert!(guard.begin(10));
            guard.observed.push(w.clone());
            assert!(guard.begin(11) && guard.continuous(&w));
            assert!(!guard.continuous(&GearRowWitness { epoch: 2, ..w.clone() }));
            assert!(!guard.continuous(&GearRowWitness { visit: 3, ..w.clone() }));
            assert!(!guard.continuous(&GearRowWitness { rect: row.translate(vec2(0.0, 1.0)), ..w.clone() }));
            assert!(!guard.continuous(&GearRowWitness { row: gear_row("private", "changed"), ..w.clone() }));
            guard.consumed = true;
            assert!(!guard.begin(11) && guard.consumed);
            assert!(guard.begin(13) && !guard.continuous(&w)); // intervening overlay frame
        }
    }

    #[test]
    fn w29_gear_manage_partial_and_motion_only_reveal_fresh_pad_once() {
        let model = sample_game_gear_model(false, true);
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut state = w29_gear_fixture(&model, GearMenuView::Manage, "hide");
        let id = gear_row_id(model.app_id, GearMenuView::Manage, "hide", 0);
        let mut now = 1.0;
        let mut frame = |state: &mut GameGearMenuState, parent: Rect, press: bool| {
            now += 0.1;
            if press { assert!(!state.handle_press(Press::A, now)); }
            let mut result = (None, false);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                ui.set_clip_rect(parent);
                result = draw_gear_menu(state, ui, screen, 1.5, now, 0.0, &model);
            }).textures_delta.clear();
            result
        };
        assert_eq!(frame(&mut state, screen, false), (None, false));
        let row = state.focus.focused().unwrap().0;
        assert_eq!(state.focus.current, Some(id));
        let one = Rect::from_min_max(pos2(row.left(), row.bottom() - 1.0), row.max);
        assert_eq!(frame(&mut state, one, true), (None, false));
        assert!(!state.take_accepted_confirm());
        state.scroll = Scroller::default();
        state.focus.current = Some(id);
        assert_eq!(frame(&mut state, screen, true), (None, false), "first fully revealed frame is not permission");
        assert!(!state.take_accepted_confirm());
        state.scroll.target = state.scroll.pos + 16.0;
        assert_eq!(frame(&mut state, screen, true), (None, false), "moving target is not settled");
        assert!(!state.take_accepted_confirm());
        state.scroll = Scroller::default();
        assert_eq!(frame(&mut state, screen, false), (None, false));
        assert_eq!(frame(&mut state, screen, false), (None, false));
        assert_eq!(frame(&mut state, screen, true), (Some(GameGearAction::ToggleHidden(model.app_id)), true));
        assert!(state.take_accepted_confirm());
        assert!(!state.take_accepted_confirm(), "one actual pad receipt");
        assert_eq!(frame(&mut state, screen, false), (None, false));
        assert!(!state.take_accepted_confirm());
    }

    #[test]
    fn w29_gear_contact_requires_same_origin_and_never_survives_drag_or_lone_release() {
        let row = Rect::from_min_size(pos2(20.0, 20.0), vec2(420.0, 72.0));
        let w = GearRowWitness { owner: 7, epoch: 1, app: 42, view: GearMenuView::Manage, visit: 2,
            id: Id::unique("private"), row: gear_row("private", "fixture"), rect: row, clip: row };
        let pos = row.center();
        let button = |pos, pressed| egui::Event::PointerButton { pos, pressed,
            button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
        let (down, accepted) = gear_contact_edges(&[button(pos, true)], &w, None);
        assert!(down.is_some() && !accepted);
        assert!(gear_contact_edges(&[button(pos, false)], &w, down.clone()).1);
        assert!(!gear_contact_edges(&[button(pos, false)], &w, None).1);
        assert!(!gear_contact_edges(&[egui::Event::PointerMoved(pos+vec2(0.0,9.0)),
            button(pos, false)], &w, down.clone()).1);
        assert!(!gear_contact_edges(&[egui::Event::PointerGone, button(pos, false)], &w, down).1);
        let touch = |id, phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(id), phase, pos, force: None };
        let (native, accepted) = gear_contact_edges(&[touch(10, egui::TouchPhase::Start), button(pos, true)], &w, None);
        assert!(native.is_some() && !accepted);
        assert!(!gear_contact_edges(&[touch(11, egui::TouchPhase::End), button(pos, false)], &w, native.clone()).1);
        assert!(!gear_contact_edges(&[touch(10, egui::TouchPhase::Cancel), button(pos, false)], &w, native.clone()).1);
        assert!(gear_contact_edges(&[touch(10, egui::TouchPhase::End), button(pos, false)], &w, native).1,
            "native and projected primary are one qualified contact, not two");
        for _ in 0..2 {
            let (down, accepted) = gear_contact_edges(&[button(pos, true)], &w, None);
            assert!(!accepted && down.is_some());
            assert!(gear_contact_edges(&[button(pos, false)], &w, down).1);
        }
    }

    #[test]
    fn w51_detail_gear_favorited_row_keeps_the_same_confirm_action() {
        let mut model = sample_game_gear_model(false, true);
        model.detail_gear = true;
        model.favorite = true;
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut state = w29_gear_fixture(&model, GearMenuView::Root, "favorite");
        for (now, confirm) in [(1.1, false), (1.2, false), (1.3, true)] {
            if confirm { assert!(!state.handle_press(Press::A, now)); }
            let mut result = (None, false);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                result = draw_gear_menu(&mut state, ui, screen, 1.5, now, 0.0, &model);
            }).textures_delta.clear();
            assert_eq!(state.footer_back_label(i18n::Lang::SimplifiedChinese), "返回");
            assert_eq!(result, (confirm.then_some(GameGearAction::ToggleFavorite(model.app_id)), confirm));
        }
    }

    #[test]
    fn w29_gear_root_favorite_and_manage_need_actual_fresh_confirm() {
        let model = sample_game_gear_model(false, true);
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut now = 1.0;
        let mut render = |state: &mut GameGearMenuState, confirm: bool| {
            now += 0.1;
            if confirm { assert!(!state.handle_press(Press::A, now)); }
            let mut result = (None, false);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                result = draw_gear_menu(state, ui, screen, 1.5, now, 0.0, &model);
            }).textures_delta.clear();
            result
        };
        let mut favorite = w29_gear_fixture(&model, GearMenuView::Root, "favorite");
        assert_eq!(render(&mut favorite, true), (None, false), "opening frame A is only reveal");
        assert!(!favorite.take_accepted_confirm());
        assert_eq!(render(&mut favorite, false), (None, false));
        assert_eq!(render(&mut favorite, true), (Some(GameGearAction::ToggleFavorite(model.app_id)), true));
        assert!(favorite.take_accepted_confirm());
        assert!(!favorite.take_accepted_confirm());
        let mut manage = w29_gear_fixture(&model, GearMenuView::Root, "manage");
        assert_eq!(render(&mut manage, false), (None, false));
        assert_eq!(render(&mut manage, false), (None, false));
        assert_eq!(render(&mut manage, true), (None, false));
        assert_eq!(manage.view, GearMenuView::Manage);
        assert!(manage.take_accepted_confirm(), "one actual submenu entry receipt");
        assert!(!manage.take_accepted_confirm());
        assert_eq!(render(&mut manage, false), (None, false));
    }

    #[test]
    fn w52_account_privacy_gear_has_separate_uncached_readback_and_local_flag() {
        let mut model = sample_game_gear_model(false, true);
        model.host = Some(GearHostModel {
            state: GearHostState::Installed, primary: None, show_primary: false, can_uninstall: true,
            receipt: GearHostReceipt { key: Id::new("privacy-fixture"),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                volume: None },
        });
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let view = GearMenuView::Manage;
            let local = cached_gear_rows(ui, &model, view);
            let private = local.rows.iter().find(|row| row.key == "private").unwrap().clone();
            let read = cached_gear_rows_with_privacy(ui, &model, view,
                Some((AccountPrivacyStatus::Ready { private: true, dlc: 2, mixed: true }, 7, true)));
            let account = read.rows.iter().find(|row| row.key == "account_privacy").unwrap();
            assert_eq!(account.privacy_revision, Some(7));
            assert!(account.has_submenu && !account.unavailable);
            assert!(account.checked.is_none()); // never borrow local toggle badge
            assert_eq!(read.rows.iter().find(|row| row.key == "private"), Some(&private));
            assert_eq!(private.checked, Some(false));
            let expired = cached_gear_rows_with_privacy(ui, &model, view,
                Some((AccountPrivacyStatus::Unavailable, 8, false)));
            assert!(expired.rows.iter().find(|row| row.key == "account_privacy").unwrap().unavailable);
            let cached = cached_gear_rows(ui, &model, view);
            assert!(std::sync::Arc::ptr_eq(&local, &cached));
            assert!(cached.rows.iter().all(|row| row.key != "account_privacy"));
        }).textures_delta.clear();
    }

    #[test]
    fn w52_account_privacy_gear_ready_route_needs_same_visible_accepted_edge_and_retires() {
        let mut model = sample_game_gear_model(false, false);
        model.host = Some(GearHostModel {
            state: GearHostState::Unavailable, primary: None, show_primary: false, can_uninstall: false,
            receipt: GearHostReceipt { key: Id::new("privacy-visible-fixture"),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                volume: None },
        });
        let scope = AccountPrivacyScope { owner: model.steam_account, epoch: 1, app: model.app_id, visit: Id::new("fixture-visit") };
        let origin = (23, 45);
        let mut state = w29_gear_fixture(&model, GearMenuView::Manage, "account_privacy");
        state.account_privacy_scope = Some(scope);
        state.account_privacy_origin = Some(origin);
        let status = AccountPrivacyStatus::Ready { private: false, dlc: 1, mixed: false };
        state.account_privacy_projection = Some((status, 3, true));
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut now = 1.0;
        let mut render = |state: &mut GameGearMenuState, confirm: bool| {
            now += 0.1;
            if confirm { assert!(!state.handle_press(Press::A, now)); }
            let mut result = (None, false);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                result = draw_gear_menu(state, ui, screen, 1.0, now, 0.0, &model);
            }).textures_delta.clear();
            result
        };
        assert_eq!(render(&mut state, true), (None, false)); // no opening-frame action
        assert_eq!(render(&mut state, false), (None, false));
        state.account_privacy_projection = Some((status, 4, true)); // same label, replacement proof
        assert_eq!(render(&mut state, true), (None, false));
        assert_eq!(render(&mut state, false), (None, false));
        assert_eq!(render(&mut state, true), (Some(GameGearAction::OpenAccountPrivacy(scope, origin)), true));
        state.observe_login(model.steam_account, 2);
        assert!(state.account_privacy_scope.is_none());
        assert!(state.account_privacy_projection.is_none());
        assert!(state.account_privacy_read.is_none());
    }

    #[test]
    fn w29_gear_actual_touch_never_emits_pad_receipt_and_login_retires_visit() {
        let model = sample_game_gear_model(false, true);
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut state = w29_gear_fixture(&model, GearMenuView::Manage, "private");
        let mut now = 1.0;
        let mut frame = |state: &mut GameGearMenuState, events: Vec<egui::Event>| {
            now += 0.1;
            let mut result = (None, false);
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), events, ..Default::default() }, |ui| {
                result = draw_gear_menu(state, ui, screen, 1.5, now, 0.0, &model);
            }).textures_delta.clear();
            result
        };
        assert_eq!(frame(&mut state, vec![]), (None, false));
        assert_eq!(frame(&mut state, vec![]), (None, false));
        let pos = state.focus.focused().unwrap().0.center();
        let button = |pressed| egui::Event::PointerButton { pos, pressed,
            button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
        assert_eq!(frame(&mut state, vec![egui::Event::PointerMoved(pos), button(true)]), (None, false));
        assert_eq!(frame(&mut state, vec![button(false)]), (Some(GameGearAction::TogglePrivate(model.app_id)), true));
        assert!(!state.take_accepted_confirm());
        assert_eq!(frame(&mut state, vec![button(false)]), (None, false), "release cannot replay");
        assert_eq!(frame(&mut state, vec![button(true)]), (None, false));
        state.observe_login(model.steam_account, 2);
        assert_eq!(frame(&mut state, vec![button(false)]), (None, true));
        assert!(!state.take_accepted_confirm());
        let mut next = w29_gear_fixture(&model, GearMenuView::Manage, "private");
        assert!(!next.handle_press(Press::B, now));
        assert_eq!(next.view, GearMenuView::Root);
        assert!(!next.take_accepted_confirm());
        assert!(!next.handle_press(Press::A, now));
        assert!(!next.pending_press, "B consumes same-batch A");
    }

    #[test]
    fn w52_gear_unowned_touch_release_cannot_steal_manage_focus() {
        let model = sample_game_gear_model(false, true);
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut state = w29_gear_fixture(&model, GearMenuView::Manage, "hide");
        let hide = state.focus.current.unwrap();
        let private = gear_row_id(model.app_id, GearMenuView::Manage, "private", 0);
        let mut now = 1.0;
        let mut frame = |state: &mut GameGearMenuState, events| {
            now += 0.1;
            let mut result = (None, false);
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), events, ..Default::default()
            }, |ui| {
                result = draw_gear_menu(state, ui, screen, 1.5, now, 0.0, &model);
            }).textures_delta.clear();
            result
        };
        for _ in 0..2 {
            assert_eq!(frame(&mut state, vec![]), (None, false));
        }
        let pos = state.input_guard.observed.iter().find(|w| w.id == private)
            .expect("fully visible private row").rect.center();
        let touch = |id, phase| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(id), phase, pos, force: None,
        };
        let primary = |pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        // The projected pointer stream suggests a click, but a new touch
        // arrived on the release frame; it cannot finish the prior mouse tap.
        assert_eq!(frame(&mut state, vec![primary(true)]), (None, false));
        assert_eq!(frame(&mut state, vec![touch(2, egui::TouchPhase::Start), primary(false)]), (None, false));
        assert_eq!(state.focus.current, Some(hide));
        assert!(!state.take_accepted_confirm());
        assert_eq!(frame(&mut state, vec![touch(2, egui::TouchPhase::End)]), (None, false));
        assert_eq!(frame(&mut state, vec![touch(3, egui::TouchPhase::Start), primary(true)]), (None, false));
        assert_eq!(frame(&mut state, vec![touch(3, egui::TouchPhase::End), primary(false)]),
            (Some(GameGearAction::TogglePrivate(model.app_id)), true));
        assert!(!state.take_accepted_confirm(), "a valid touch is not a pad action");
    }

    #[test]
    fn w52_gear_host_cancel_never_consumes_the_replaced_attempt() {
        let mut model = sample_game_gear_model(false, true);
        model.host = Some(GearHostModel {
            state: GearHostState::Launching, primary: Some(GearHostAction::CancelLaunch),
            show_primary: true, can_uninstall: false,
            receipt: GearHostReceipt {
                key: Id::new(("w52-host-launch", 1)),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                volume: None,
            },
        });
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut state = w29_gear_fixture(&model, GearMenuView::Root, "host_cancel_launch");
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1004.0));
        let mut now = 1.0;
        let mut frame = |state: &mut GameGearMenuState, model: &GameGearMenuModel, confirm| {
            now += 0.1;
            if confirm { assert!(!state.handle_press(Press::A, now)); }
            let mut result = (None, false);
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                result = draw_gear_menu(state, ui, screen, 1.8, now, 0.0, model);
            }).textures_delta.clear();
            result
        };
        assert_eq!(frame(&mut state, &model, false), (None, false));
        model.host.as_mut().unwrap().receipt.key = Id::new(("w52-host-launch", 2));
        assert_eq!(frame(&mut state, &model, true), (None, false), "same row, different launch");
        assert!(!state.take_accepted_confirm());
        assert_eq!(frame(&mut state, &model, false), (None, false));
        let receipt = model.host.as_ref().unwrap().receipt.clone();
        assert_eq!(frame(&mut state, &model, true),
            (Some(GameGearAction::Host(model.app_id, GearHostAction::CancelLaunch, receipt)), true));
        assert!(state.take_accepted_confirm());
        assert!(!state.take_accepted_confirm());

        model.host.as_mut().unwrap().primary = None;
        let mut passive = w29_gear_fixture(&model, GearMenuView::Root, "host_launch_status");
        assert_eq!(frame(&mut passive, &model, true), (None, false));
        assert_ne!(passive.focus.current,
            Some(gear_row_id(model.app_id, GearMenuView::Root, "host_launch_status", 0)));
        assert!(!passive.take_accepted_confirm());
    }

    #[test]
    fn w52_gear_play_requires_the_same_settled_ready_row() {
        let mut model = sample_game_gear_model(false, true);
        model.gap6_keyboard_play = Some(true);
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut state = w29_gear_fixture(&model, GearMenuView::Root, "play_ready");
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1004.0));
        let mut now = 1.0;
        let mut frame = |state: &mut GameGearMenuState, model: &GameGearMenuModel, confirm| {
            now += 0.1;
            if confirm { assert!(!state.handle_press(Press::A, now)); }
            let mut action = (None, false);
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                action = draw_gear_menu(state, ui, screen, 1.8, now, 0.0, model);
            }).textures_delta.clear();
            action
        };
        assert_eq!(frame(&mut state, &model, true), (None, false), "no pre-paint launch");
        assert!(!state.take_accepted_confirm());
        assert_eq!(frame(&mut state, &model, false), (None, false));
        model.gap6_keyboard_play = Some(false);
        assert_eq!(frame(&mut state, &model, true), (None, false), "readiness retired");
        model.gap6_keyboard_play = Some(true);
        state.focus.current = Some(gear_row_id(model.app_id, GearMenuView::Root, "play_ready", 0));
        assert_eq!(frame(&mut state, &model, true), (None, false), "the restored row needs its own paint");
        assert_eq!(frame(&mut state, &model, false), (None, false));
        assert_eq!(frame(&mut state, &model, true), (Some(GameGearAction::PlayReadyCopy(model.app_id)), true));
        assert!(state.take_accepted_confirm());
        assert!(!state.take_accepted_confirm());
    }

    #[test]
    fn game_manage_draws_and_activates_privacy_controller_and_developer_routes() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 680.0));
        let model = sample_game_gear_model(false, true);
        for (key, label, expected) in [
            ("private", t!("Mark as private"), Some(GameGearAction::TogglePrivate(440))),
            ("controller", t!("Controller layout"), Some(GameGearAction::OpenControllerLayout(440))),
            ("developer", t!("Developer"), None),
        ] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            paint::set_reduced_motion_ctx(&ctx, true);
            let view = if key == "developer" { GearMenuView::Root } else { GearMenuView::Manage };
            let indices = build_gear_menu_rows(&model, view);
            let which = indices.iter().position(|row| row.key == key).expect("visible row");
            let mut state = GameGearMenuState::new(440, 1.0);
            let root_focus = gear_row_id(440, GearMenuView::Root, "manage", 2);
            let submenu_focus = gear_row_id(440, view, key, which);
            if view == GearMenuView::Manage {
                state.push_submenu(GearMenuView::Manage, root_focus);
            }
            state.focus.current = Some(submenu_focus);
            state.observe_login(model.steam_account, 1);
            // W29 requires the complete, same row/visit/scope on consecutive
            // settled production frames. Controller layout can be below the
            // compact Manage aperture; settle only the real reveal target.
            let mut now = 1.8;
            let mut settled = false;
            for _ in 0..8 {
                now += 0.1;
                ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() }, |ui| {
                    assert_eq!(draw_gear_menu(&mut state, ui, screen, 1.0, now, 0.0, &model), (None, false));
                }).textures_delta.clear();
                assert_eq!(state.focus.current, Some(submenu_focus));
                assert!(!state.take_accepted_confirm(), "revealing cannot emit {key}");
                if view != GearMenuView::Manage || state.input_guard.observed.iter().any(|w|
                    w.id == submenu_focus && gear_full_rect(w.rect, w.clip) && state.input_guard.continuous(w)) {
                    settled = true;
                    break;
                }
                state.scroll.pos = state.scroll.target;
            }
            assert!(settled, "actual fully visible consecutive witness for {key}");
            now += 0.1;
            assert!(!state.handle_press(Press::A, now));
            let mut actual = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() }, |ui| {
                let (action, close) = draw_gear_menu(&mut state, ui, screen, 1.0, now, 0.0, &model);
                assert_eq!(close, expected.is_some());
                actual = action;
            });
            out.textures_delta.clear();
            let labels = collect_text_strings(&out.shapes);
            assert!(labels.iter().any(|s| s == label));
            if view == GearMenuView::Manage {
                let private_index = indices.iter().position(|row| row.key == "private").unwrap();
                let private_id = gear_row_id(440, view, "private", private_index);
                let private_visible = state.input_guard.observed.iter().any(|w|
                    w.id == private_id && gear_full_rect(w.rect, w.clip));
                // A lower Controller row may legitimately scroll the
                // privacy badge out of the compact aperture. The actual
                // fully drawn private row must still carry the local-only
                // badge; no need to paint an offscreen duplicate.
                if key == "private" { assert!(private_visible, "real focused privacy row is visible"); }
                if private_visible {
                    assert!(labels.iter().any(|s| s == t!("Local only")));
                }
            }
            assert_eq!(actual, expected);
            if key == "developer" {
                assert_eq!(state.view, GearMenuView::Developer);
                assert!(!state.handle_press(Press::B, now + 0.1));
                assert_eq!(state.view, GearMenuView::Root);
                assert_eq!(state.focus.current, Some(submenu_focus));
            }
        }
    }

    #[test]
    fn properties_recording_and_customization_tabs_paint_and_accept_controller_input() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout = compute_properties_layout(view, 1.0);
        for tab in [GamePropertiesTab::GameRecording, GamePropertiesTab::Customization] {
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                focus.current = Some(tab.id());
                focus.begin(ui, None, true);
                assert_eq!(paint_properties_left_rail(ui, &mut focus, layout, (440, "Fixture"), GamePropertiesTab::General, &GamePropertiesTab::ALL,
                    false, (1.0, 1.0), RailProfile::Existing), Some(tab));
            });
            out.textures_delta.clear();
            let labels = collect_text_strings(&out.shapes);
            assert!(labels.iter().any(|s| s == t!("Game Recording")));
            assert!(labels.iter().any(|s| s == t!("Customization")));
            assert!(labels.iter().all(|s| s != t!("Language")));
        }
    }

    #[test]
    fn compact_properties_keeps_form_room_and_submenu_never_replays_input() {
        for scale in [0.8_f32, 1.0, 1.5, 2.0] {
            let view = Rect::from_min_size(pos2(14.0, 20.0), vec2(400.0 * scale, 320.0 * scale));
            let l = compute_properties_layout(view, scale);
            assert!((l.content_rect.width() - 320.0 * scale).abs() < 0.01);
            assert_eq!(l.nav_rect.right(), l.content_rect.left());
        }
        let mut gear = GameGearMenuState::new(7, 0.0);
        let origin = Id::unique("w26-gear-return");
        gear.pending_dir = Some(Dir::Down);
        gear.pending_press = true;
        gear.push_submenu(GearMenuView::Manage, origin);
        assert!(gear.pending_dir.is_none() && !gear.pending_press);
        gear.pop_submenu();
        assert_eq!(gear.focus.current, Some(origin));
    }

    #[test]
    fn properties_modal_has_240px_left_rail_and_all_11_official_tabs() {
        // 1280x720 @ 1.0x: SteamOS `width: 20vw; min-width: 240px` gives 256px (20vw).
        let vp_720 = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout_720 = compute_properties_layout(vp_720, 1.0);
        assert!((layout_720.nav_rect.width() - 256.0).abs() < 1e-4);
        assert!((layout_720.nav_rect.right() - 256.0).abs() < 1e-4);
        assert_eq!(layout_720.content_rect.left(), layout_720.nav_rect.right());
        assert!((layout_720.content_rect.right() - 1280.0).abs() < 1e-4);

        // 1920x1080 @ 1.42x and @ 1.5x: exact 384px left rail (`20vw` = golden `384.1px`).
        let vp_1080 = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        for scale in [1.42_f32, 1.5] {
            let layout_1080 = compute_properties_layout(vp_1080, scale);
            assert!((layout_1080.nav_rect.width() - 384.0).abs() < 1e-4);
            assert!((layout_1080.content_rect.width() - 1536.0).abs() < 1e-4);
            assert_eq!(layout_1080.content_rect.left(), layout_1080.nav_rect.right());
        }

        // At narrower viewport widths the `240px * s` minimum wins over `20vw`.
        let vp_narrow = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 640.0));
        let layout_narrow = compute_properties_layout(vp_narrow, 1.0);
        assert!((layout_narrow.nav_rect.width() - 240.0).abs() < 1e-4);
        assert!((compute_properties_layout(vp_1080, 1.9).nav_rect.width() - 456.0).abs() < 1e-3);
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 220.0));
        let layout_compact = compute_properties_layout(compact, 1.9);
        assert_eq!(layout_compact.content_rect.left(), layout_compact.nav_rect.right());
        assert!(layout_compact.content_rect.width() >= 360.0 * 0.58 - 1e-4);

        // NaN & degenerate rect guards.
        let layout_nan = compute_properties_layout(Rect::NOTHING, f32::NAN);
        assert!(layout_nan.content_rect.left().is_finite() && layout_nan.nav_rect.width() == 0.0);

        // Exact 11 official tabs in empirical `sp.js mod 78023` order.
        assert_eq!(GamePropertiesTab::ALL.len(), 11);
        assert_eq!(
            GamePropertiesTab::ALL,
            [
                GamePropertiesTab::General,
                GamePropertiesTab::Compatibility,
                GamePropertiesTab::Updates,
                GamePropertiesTab::InstalledFiles,
                GamePropertiesTab::Betas,
                GamePropertiesTab::Controller,
                GamePropertiesTab::Dlc,
                GamePropertiesTab::Workshop,
                GamePropertiesTab::GameRecording,
                GamePropertiesTab::Privacy,
                GamePropertiesTab::Customization,
            ]
        );
        let expected_labels = [
            t!("General"),
            t!("Compatibility"),
            t!("Updates"),
            t!("Installed Files"),
            t!("Game Versions & Betas"),
            t!("Controller"),
            t!("DLC"),
            t!("Workshop"),
            t!("Game Recording"),
            t!("Privacy"),
            t!("Customization"),
        ];
        let mut ids = std::collections::HashSet::new();
        for (tab, expected) in GamePropertiesTab::ALL.iter().zip(expected_labels.iter()) {
            assert_eq!(tab.label(), *expected);
            assert!(ids.insert(tab.id()), "duplicate tab focus ID for {tab:?}");
        }
    }

    #[test]
    fn w52_properties_auto_root_rail_uses_actual_reserved_top_not_double_delta() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference;
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let body=Rect::from_min_max(pos2(0.0,56.8),pos2(1920.0,1021.0));
        let tabs=visible_property_tabs(false,false);
        let mut focus=Focus::default();
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            super::super::chrome::publish_root_launcher_geometry(ui.ctx(),screen,
                Some(ViewScalePreference::Auto{restore:1.3}),1.38);
            let root=properties_auto_root_scale(ui,body,true,true).unwrap();
            assert!(properties_auto_root_scale(ui,body,true,false).is_none());
            assert!(properties_auto_root_scale(ui,body,false,true).is_none());
            let layout=compute_properties_layout(body,root);
            assert!((layout.nav_rect.width()-384.0).abs()<0.01);
            focus.current=Some(GamePropertiesTab::General.id());
            focus.begin(ui,None,false);
            assert_eq!(paint_properties_left_rail(ui,&mut focus,layout,(42,"fixture"),
                GamePropertiesTab::General,tabs,false,(root,root),RailProfile::OdinWide),None);
            let row=ui.ctx().read_response(GamePropertiesTab::General.id()).expect("native rail row").interact_rect;
            assert!((row.top()-92.0*1.42).abs()<0.05);
            assert!((row.height()-42.0*1.42).abs()<0.05);
            assert!(layout.nav_rect.contains_rect(row));
            assert!(!row.contains(row.right_center()+vec2(1.0,0.0)));
        });
        out.textures_delta.clear();
        ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            assert!(properties_auto_root_scale(ui,body,true,true).is_none());
        }).textures_delta.clear();
    }

    #[test]
    fn w90_properties_single_142_scale_matches_tb1d2_goldens_across_dpi() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let top_h = 40.0 * 1.42;
        let body = Rect::from_min_max(pos2(0.0, top_h), pos2(1920.0, 1080.0 - 41.5 * 1.42));
        // Standard 1080p launcher caps incoming user_scale=1.3 (1.8x) to single 1.42x.
        let s = properties_reference_scale(screen, body, 1.8, 1.0, true);
        assert!((s - 1.42).abs() < 1e-4);
        // Accessibility / high-contrast / AuroraDefault preserve incoming scale unchanged.
        assert_eq!(properties_reference_scale(screen, body, 1.8, 1.0, false), 1.8);

        let layout = compute_properties_layout(body, s);
        assert!((layout.nav_rect.width() - 384.0).abs() < 0.01);
        assert!((layout.content_rect.width() - 1536.0).abs() < 0.01);
        let content_pad = (body.width() * SpMetrics::PAGE_GUTTER_VW)
            .clamp(20.0 * s, 48.0 * s)
            .min(layout.content_rect.width() * 0.15);
        assert!((layout.content_rect.left() + content_pad - 437.76).abs() < 0.5);
        assert!((layout.content_rect.width() - 2.0 * content_pad - 1428.48).abs() < 0.5);

        // Verify left rail geometry against tb1d2.properties.* goldens (48 CSS title, 92 CSS first row, 42 CSS pitch).
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let tabs = visible_property_tabs(false, false);
        let mut focus = Focus::default();
        let mut first_row = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(GamePropertiesTab::General.id());
            focus.begin(ui, None, false);
            assert_eq!(
                paint_properties_left_rail(
                    ui, &mut focus, layout, (553420, "TUNIC"), GamePropertiesTab::General,
                    tabs, false, (s, 1.8), RailProfile::OdinWide,
                ),
                None,
            );
            first_row = ui.ctx().read_response(GamePropertiesTab::General.id()).unwrap().rect;
        });
        out.textures_delta.clear();
        assert!((first_row.top() - 92.0 * 1.42).abs() < 0.05);
        assert!((first_row.height() - 42.0 * 1.42).abs() < 0.05);
        let title_pos = out.shapes.iter().find_map(|sh| match &sh.shape {
            egui::Shape::Text(t) if t.galley.job.text == "TUNIC" => Some(t.pos),
            _ => None,
        }).expect("painted TUNIC title");
        assert!((title_pos.x - 31.0 * 1.42).abs() < 0.1);
        assert!((title_pos.y - 48.0 * 1.42).abs() < 0.1);
        let active_bar = out.shapes.iter().find_map(|sh| match &sh.shape {
            egui::Shape::Rect(r) if r.fill == SpPalette::BLUE_8 => Some(r.rect),
            _ => None,
        }).expect("painted BLUE_8 left accent bar");
        assert!((active_bar.width() - 2.0).abs() < 0.05);
        assert!((active_bar.height() - 42.0 * 1.42).abs() < 0.05);

        // Verify HiDPI ppp=2.0 produces identical physical pixel geometry (384px rail, 59.64px pitch).
        let hidpi_screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let hidpi_body = Rect::from_min_max(pos2(0.0, 40.0 * 0.71), pos2(960.0, 540.0 - 41.5 * 0.71));
        let hidpi_s = properties_reference_scale(hidpi_screen, hidpi_body, 0.9, 2.0, true);
        assert!((hidpi_s - 0.71).abs() < 1e-4);
        let hidpi_layout = compute_properties_layout(hidpi_body, hidpi_s);
        assert!((hidpi_layout.nav_rect.width() * 2.0 - 384.0).abs() < 0.01);
        let wide = WideBody { top: top_h, unit: s };
        assert!((wide.title() - 105.08).abs() < 0.1);
        assert!((wide.first() - 173.24).abs() < 0.1);
    }

    #[test]
    fn w91_odin_wide_properties_card_helpers_invert_on_focus_and_resist_tiny_rects() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.42;
        let toggle_id = Id::unique("w91-props-card-toggle");
        let drop_id = Id::unique("w91-props-card-drop");
        let act_id = Id::unique("w91-props-card-act");
        let r0 = Rect::from_min_size(pos2(438.0, 173.0), vec2(1428.0, 65.3));
        let r1 = Rect::from_min_size(pos2(438.0, 247.0), vec2(1428.0, 90.9));
        let r2 = Rect::from_min_size(pos2(438.0, 346.0), vec2(1428.0, 90.9));
        let tiny = Rect::from_min_size(pos2(438.0, 450.0), vec2(24.0, 6.0));
        let mut focus = Focus::default();
        focus.current = Some(drop_id);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let next_y = paint_properties_subheading(ui, screen, 438.0, 120.0, 1428.0, "Steam Play", 36.0 * s, s);
            assert!((next_y - (120.0 + 36.0 * s)).abs() < 0.01);
            assert!(!paint_properties_card_toggle(ui, &mut focus, toggle_id, r0, screen, "Toggle", None, true, s));
            assert!(!paint_properties_card_dropdown(ui, &mut focus, drop_id, r1, screen, "Tool", None, "Automatic", s));
            assert!(!paint_properties_card_action(ui, &mut focus, act_id, r2, screen, "Verify", None, Some("Verify"), false, s));
            paint_properties_card_info(ui, tiny, screen, "Tiny", "OK", s);
            // Tiny degenerate rect must never panic in clamp/toggle/dropdown/action math.
            assert!(!paint_properties_card_toggle(ui, &mut focus, Id::unique("w91-tiny-t"), tiny, screen, "T", Some("S"), false, s));
            assert!(!paint_properties_card_dropdown(ui, &mut focus, Id::unique("w91-tiny-d"), tiny, screen, "D", None, "V", s));
            assert!(!paint_properties_card_action(ui, &mut focus, Id::unique("w91-tiny-a"), tiny, screen, "A", None, Some("B"), false, s));
            assert_eq!(ui.ctx().read_response(toggle_id).unwrap().interact_rect, r0);
            assert_eq!(ui.ctx().read_response(drop_id).unwrap().interact_rect, r1);
            assert_eq!(ui.ctx().read_response(act_id).unwrap().interact_rect, r2);
        });
        out.textures_delta.clear();
        // Focused dropdown card uses SETTINGS_FOCUS_END and inverts its well to FOCUS_BG.
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
            if r.rect == r1 && r.fill == SpPalette::SETTINGS_FOCUS_END)));
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
            if r1.contains_rect(r.rect) && r.fill == SpPalette::FOCUS_BG)));
        // Unfocused toggle/action cards use GREYNEUTRAL_6 (#23262e).
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
            if r.rect == r0 && r.fill == SpPalette::GREYNEUTRAL_6)));
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
            if r.rect == r2 && r.fill == SpPalette::GREYNEUTRAL_6)));
    }

    #[test]
    fn w92_app_properties_15_page_cards_have_zero_hairlines_and_gpfocus_parity() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.42;
        let card = Rect::from_min_size(pos2(438.0, 173.0), vec2(1428.0, 65.3));

        // 1. paint_properties_card_info paints a #23262e card with ZERO stray bottom hairlines.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_properties_card_info(ui, card, screen, "Size on disk", "1.63 GB", s);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
            if r.rect == card && r.fill == SpPalette::GREYNEUTRAL_6)));
        assert!(!out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::LineSegment { .. })),
            "AppProperties info card must not paint a stray sp_row_info bottom hairline");

        // 2. Card-style Performance readout paints only N-1 internal dividers (no trailing bottom hairline).
        let first = Rect::from_min_size(pos2(438.0, 173.0), vec2(1428.0, 48.0 * s));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let end_y = paint_property_performance_inner(
                ui.painter(), first, PropertyPerformance::NotSaved, s, true,
            );
            assert!((end_y - (first.top() + 2.0 * first.height())).abs() < 0.01);
        });
        out.textures_delta.clear();
        let dividers = out.shapes.iter().filter(|sh| matches!(&sh.shape, egui::Shape::LineSegment { .. })).count();
        assert_eq!(dividers, 1, "2-row Performance card must emit exactly 1 internal divider");

        // 3. wide_update_selector uses SETTINGS_FOCUS_END on focus (not GREYNEUTRAL_8) and brightens subtext.
        let mut focus = Focus::default();
        let upd_id = Id::unique("w92-wide-upd-focus");
        focus.current = Some(upd_id);
        let form = WideBody { top: 40.0 * s, unit: s };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let _ = wide_update_selector(
                ui, &mut focus, upd_id, screen, 438.0, form.first(), 1428.0,
                "Background downloads", Some("Allow downloads while running?"), "Pause", None, form,
            );
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Rect(r)
            if r.fill == SpPalette::SETTINGS_FOCUS_END)));
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Text(t)
            if t.galley.job.text == "Allow downloads while running?"
                && t.galley.job.sections[0].format.color == SpPalette::FIELD_LABEL)));

        // 4. Dropdown card enforces official SteamOS 250 CSS px minimum control well width.
        let dd_id = Id::unique("w92-dd-min-width");
        let dd_card = Rect::from_min_size(pos2(438.0, 250.0), vec2(1007.0 * s, 64.0 * s));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let _ = paint_properties_card_dropdown(
                ui, &mut focus, dd_id, dd_card, screen, "Override", Some("Requires restart"), "Default", s,
            );
        });
        out.textures_delta.clear();
        let well_rect = out.shapes.iter().find_map(|sh| match &sh.shape {
            egui::Shape::Rect(r) if r.fill == Color32::from_rgb(0x44, 0x46, 0x4d) => Some(r.rect),
            _ => None,
        }).expect("unfocused dropdown well");
        assert!(well_rect.width() >= 250.0 * s - 0.1, "well_w={}", well_rect.width());
    }

    #[test]
    fn ui_w06_properties_regular_rail_matches_general_no_language_or_profile_page() {
        use GamePropertiesTab::*;
        let ordinary = visible_property_tabs(false, false);
        assert_eq!(ordinary, [General, Compatibility, Updates, InstalledFiles, Betas,
            Controller, GameRecording, Privacy, Customization]);
        assert_eq!(InstalledFiles.step(ordinary, 1), Betas);
        assert_eq!(Customization.step(ordinary, 1), General);
        assert_eq!(visible_property_tabs(true, true), GamePropertiesTab::ALL);
        assert_eq!(property_language_label(""), t!("Keep game language"));
        assert_eq!(property_language_label("zh-CN"), t!("Simplified Chinese"));
    }

    #[test]
    fn ui_w06_properties_language_picker_uses_clear_and_real_tokens_no_fabricated_current() {
        let app = model::OwnedApp { app_id: 42, supported_languages: vec!["schinese".into(), "english".into()],
            ..Default::default() };
        let (tokens, zh) = property_language_tokens(&app, "zh-CN");
        assert_eq!(tokens.first().map(String::as_str), Some(""));
        assert_eq!(tokens.get(zh).map(String::as_str), Some("schinese"));
        assert_eq!(property_language_tokens(&app, "").1, 0);
        assert_eq!(property_language_tokens(&app, "removed_token").1, usize::MAX);
        assert_eq!(PropertiesDropdownKind::Language.tab(), GamePropertiesTab::General);
        assert_eq!(PropertiesDropdownKind::Language.origin(42), Id::unique(("bp-manage-language", 42_u32)));
    }

    #[test]
    fn ui_w06_properties_language_band_shifts_all_lower_rows_only_when_visible() {
        use general_fold::{Band, Fold};
        let form = Fold { top: 42.0, left: 250.0, width: 900.0, s: 1.42 };
        for access in [PropertyLanguageAccess::Select, PropertyLanguageAccess::ReadOnly, PropertyLanguageAccess::Hidden] {
            let (row, lower) = properties_language_band(form, access);
            let dy = lower.top - form.top;
            if let Some(rect) = row {
                assert_ne!(access, PropertyLanguageAccess::Hidden);
                assert!((rect.top() - form.rect(Band::Overlay).bottom() - 6.0 * form.s).abs() < 0.01);
                assert!(rect.bottom() < lower.rect(Band::ResolutionTitle).top());
                assert!((dy - 70.0 * form.s).abs() < 0.01);
            } else {
                assert_eq!(access, PropertyLanguageAccess::Hidden);
                assert_eq!(dy, 0.0);
            }
            for band in [Band::Internal, Band::Cloud, Band::Launch] {
                assert!((lower.rect(band).top() - form.rect(band).top() - dy).abs() < 0.01);
            }
        }
    }

    #[test]
    fn w52_cross_device_move_readout_advances_the_whole_compact_form() {
        use general_fold::{Band, Fold};

        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (scale, width) in [(1.0, 370.0), (1.42, 310.0), (1.5, 260.0)] {
                let form = Fold { left: 123.0, top: 46.0, width, s: scale };
                let start = form.rect(Band::Title).top() + 48.0 * scale;
                let overlay = form.rect(Band::Overlay);
                assert_eq!(form.after_transfer_readout(start, start).rect(Band::Overlay), overlay);
                let text = format!("Move could not finish.\nFrom: /fixture/{}.\nTo: /fixture/{}", "a".repeat(90), "b".repeat(90));
                let mut job = egui::text::LayoutJob::simple(text, w::font(21.0 * scale), Color32::WHITE, width);
                job.wrap.break_anywhere = true;
                let end = start + ui.painter().layout_job(job).size().y + 12.0 * scale;
                let controls = form.after_transfer_readout(start, end);
                let shifted = controls.rect(Band::Overlay);
                assert!(shifted.top() > overlay.top());
                assert!((shifted.top() - end).abs() < 0.01);
                assert!((shifted.height() - overlay.height()).abs() < 0.01);
                let (row, lower) = properties_language_band(controls, PropertyLanguageAccess::Select);
                assert!(row.unwrap().top() > shifted.bottom());
                assert!(lower.rect(Band::Cloud).top() > shifted.bottom());
                let extent = form.height() + lower.top - form.top;
                assert!((extent + form.top - lower.top - lower.height()).abs() < 0.01);
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w52_properties_quota_typed_caption_has_scoped_truth_and_full_retry_rect() {
        use client::cloud::{PropertiesQuota, PropertiesQuotaOutcome as Quota,
            PropertiesQuotaReadout, PropertiesQuotaReadStatus::{Finished, Pending}};
        let readout = |used, limit, existing_files, max_files| PropertiesQuotaReadout {
            bytes: PropertiesQuota { used, limit }, existing_files, max_files,
        };
        let zero = Finished(Quota::Complete(readout(Some(0), Some(0), None, None)));
        let partial = Finished(Quota::Partial(readout(Some(0), None, None, None)));
        // A valid byte pair alone does not mask conflicting file counts.
        let conflict = Finished(Quota::Conflict(readout(Some(0), Some(0), Some(2), Some(1))));
        let bytes_zero = ui::bytes(0);
        let stored_zero = t!("Used: {size}", size = bytes_zero.clone());
        let available_zero = t!("Available: {size}", size = bytes_zero);
        let no_avail = t!("Available: {size}", size = "—");
        assert_eq!(properties_quota_caption_job(zero, 1.0).text, format!("{stored_zero} / {available_zero}"));
        let incomplete = properties_quota_caption_job(partial, 1.0).text;
        assert!(incomplete.contains(&stored_zero) && incomplete.contains(&no_avail));
        assert!(incomplete.ends_with(t!("Not confirmed")));
        let disagreement = properties_quota_caption_job(conflict, 1.0).text;
        assert!(disagreement.contains(&no_avail) && !disagreement.contains(&available_zero));
        assert!(disagreement.ends_with(t!("Not verified")));
        let reason = [
            (Pending, t!("Loading…"), false),
            (Finished(Quota::Empty), t!("Unknown"), true),
            (Finished(Quota::TimedOut), t!("request timed out"), true),
            (Finished(Quota::ServerUnavailable), t!("Steam is temporarily unavailable"), true),
            (Finished(Quota::TransportUnavailable), t!("Unavailable"), true),
            (Finished(Quota::ScopeUnavailable), t!("Unavailable"), true),
            (Finished(Quota::PermissionDenied), t!("Permission denied"), false),
            (Finished(Quota::IdentityLost), t!("Steam could not confirm the selected account. Sign in again."), false),
            (Finished(Quota::InvalidReply), t!("Readback unavailable"), true),
            (Finished(Quota::RequestFailed), t!("Failed"), true),
        ];
        let key = Id::new("typed-quota");
        let mut identities = std::collections::HashSet::new();
        for (status, label, retry) in reason {
            assert_eq!(properties_quota_caption_job(status, 1.0).text, label);
            assert_eq!(status.can_retry(), retry);
            assert!(identities.insert(properties_quota_layout_key(key, Some(status))));
        }

        for scale in [1.0, 1.15, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 900.0));
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let form = general_fold::Fold { left: 38.0, top: 0.0, width: 138.0 * scale, s: scale };
                let base = form.rect(general_fold::Band::Quota);
                let p = ui.painter();
                let long = properties_quota_caption_job(Finished(Quota::IdentityLost), scale);
                let short = properties_quota_caption_job(Finished(Quota::Empty), scale);
                let measured = |job: egui::text::LayoutJob| properties_quota_caption_galley(
                    p, job, base.width(), true).size().y + 4.0 * scale;
                let long_h = measured(long);
                assert!(long_h > measured(short), "actual localized label wraps");
                let passive = general_fold::quota_passive_row(base, long_h);
                assert!(passive.height() + 0.01 >= long_h);
                assert!(form.after_quota(passive).rect(general_fold::Band::Launch).top() > passive.bottom());
                let retry = general_fold::quota_retry_row(base, 38.0 * scale, base.width() * 2.0,
                    long_h, 91.0 * scale, scale);
                let hit = retry.button.expect("narrow pane stacks, does not hide Retry");
                assert!(retry.rect.contains_rect(hit) && hit.top() > retry.info.bottom());
                assert!(hit.width() >= 44.0 && hit.height() >= 44.0);
                assert!(form.after_quota(retry.rect).rect(general_fold::Band::Launch).top() > hit.bottom());
            });
            frame.textures_delta.clear();
        }
    }

    #[test]
    fn w52_cloud_retry_row_gesture_tracks_state_and_visible_geometry() {
        use client::cloud::{PropertiesQuota, PropertiesQuotaOutcome as Quota,
            PropertiesQuotaReadout, PropertiesQuotaReadStatus::Finished};
        for s in [1.0, 1.15, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 700.0));
            let clip = Rect::from_min_max(pos2(20.0, 20.0), pos2(940.0, 600.0));
            let id = Id::new("fixture-cloud-retry");
            let failed = properties_quota_layout_key(id, Some(Finished(Quota::TimedOut))).with(false);
            let partial = Finished(Quota::Partial(PropertiesQuotaReadout {
                bytes: PropertiesQuota { used: Some(0), limit: None }, existing_files: None, max_files: None,
            }));
            let incomplete = properties_quota_layout_key(id, Some(partial)).with(false);
            let confirm = properties_quota_layout_key(id, Some(partial)).with(true);
            assert_ne!(failed, incomplete);
            assert_ne!(incomplete, confirm);
            let label = "Подтвердить";
            let row = Rect::from_min_size(pos2(480.0, clip.bottom() - 12.0),
                vec2(230.0 * s, 46.0 * s));
            let revealed = row.translate(vec2(0.0, -100.0 * s));
            assert!(clip.contains_rect(revealed) && !clip.contains_rect(row));
            let mut focus = Focus::default();
            let mut draw = |rect: Rect, scope: Id, press: bool, events: Vec<egui::Event>| {
                let mut acted = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    focus.current = Some(id);
                    focus.begin(ui, None, press);
                    acted = paint_properties_quota_retry(ui, &mut focus, id, rect, clip, scope, label, s);
                    let (focused, place) = focus.focused().expect("retry remains revealable");
                    assert_eq!(place, Place::Page);
                    assert!(focused.min.distance(rect.min) < 0.01 && focused.max.distance(rect.max) < 0.01);
                    assert_eq!(ui.ctx().read_response(id).is_some(), clip.contains_rect(rect));
                });
                let painted = out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.text() == label));
                assert_eq!(painted, clip.contains_rect(rect));
                out.textures_delta.clear();
                acted
            };
            let at = pos2(row.center().x, clip.bottom() - 4.0);
            let pointer = |pos, pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            assert!(!draw(row, failed, true, vec![]));
            assert!(!draw(row, failed, false, vec![egui::Event::PointerMoved(at), pointer(at, true)]));
            let center = revealed.center();
            assert!(!draw(revealed, failed, false, vec![egui::Event::PointerMoved(center), pointer(center, false)]));
            assert!(!draw(revealed, failed, false, vec![]));
            assert!(draw(revealed, failed, true, vec![]), "fresh A on fully visible row");

            assert!(!draw(revealed, failed, false, vec![]));
            assert!(!draw(revealed, failed, false, vec![egui::Event::PointerMoved(center), pointer(center, true)]));
            assert!(!draw(revealed, incomplete, false, vec![pointer(center, false)]),
                "same-geometry Failed -> incomplete reply cannot inherit the release");
            assert!(!draw(revealed, incomplete, false, vec![]));
            assert!(!draw(revealed, incomplete, false, vec![pointer(center, true)]));
            assert!(!draw(revealed, confirm, false, vec![pointer(center, false)]),
                "Retry -> Confirm cannot inherit the release either");
            assert!(!draw(revealed, confirm, false, vec![]));
            assert!(draw(revealed, confirm, true, vec![]), "fresh confirm only");
        }
    }

    #[test]
    fn w52_cloud_retry_reflow_retires_a_held_launch_press() {
        use client::cloud::{PropertiesQuota, PropertiesQuotaOutcome as Quota,
            PropertiesQuotaReadout, PropertiesQuotaReadStatus::Finished};
        for s in [1.0, 1.15, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 900.0));
            let form = general_fold::Fold { left: 30.0, top: -100.0, width: 800.0, s };
            let base = form.rect(general_fold::Band::Quota);
            let grown = general_fold::quota_retry_row(base, 46.0 * s, 20.0 * s,
                22.0 * s, 65.0 * s, s);
            let launch = form.rect(general_fold::Band::Launch);
            let shifted = form.after_quota(grown.rect).rect(general_fold::Band::Launch);
            let overlap = launch.intersect(shifted);
            assert!(overlap.is_positive() && screen.contains_rect(launch) && screen.contains_rect(shifted));
            let id = Id::new("fixture-cloud-launch");
            let passive = properties_quota_layout_key(id, Some(Finished(Quota::Complete(PropertiesQuotaReadout {
                bytes: PropertiesQuota { used: Some(0), limit: Some(0) }, existing_files: None, max_files: None,
            })))).with(("launch", true, true));
            let failed = properties_quota_layout_key(id, Some(Finished(Quota::TransportUnavailable))).with(("launch", true, true));
            let mut focus = Focus::default();
            let mut draw = |rect: Rect, scope: Id, press: bool, events: Vec<egui::Event>| {
                let mut acted = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    focus.current = Some(id);
                    focus.begin(ui, None, press);
                    acted = guarded_complete_property_row(ui, &mut focus, id, rect, screen, Some(scope),
                        |ui, focus| general_fold::launch(ui, focus, id, rect, screen, "fixture", false, s));
                });
                out.textures_delta.clear();
                acted
            };
            let point = overlap.center();
            let edge = |pressed| egui::Event::PointerButton { pos: point, pressed,
                button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
            assert!(!draw(launch, passive, false, vec![]));
            assert!(!draw(launch, passive, false, vec![]));
            assert!(!draw(launch, passive, false, vec![egui::Event::PointerMoved(point), edge(true)]));
            assert!(!draw(shifted, failed, false, vec![edge(false)]),
                "release cannot activate the newly moved Launch target even in their overlap");
            assert!(!draw(shifted, failed, false, vec![]));
            assert!(draw(shifted, failed, true, vec![]), "fresh A reaches reflowed Launch");
        }
    }

    #[test]
    fn w41_general_cloud_switch_never_registers_or_eats_confirm_during_app_or_manual_sync() {
        use manage::PropertiesCloudActivity::{AppSyncing, CopyUpdated, Idle, ManualRequested};
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0));
        let rect = Rect::from_min_size(pos2(90.0, 120.0), vec2(680.0, 62.0));
        let row = Id::unique("w41-cloud-switch-fixture");
        for layout in [GeneralCloudSwitchLayout::Compact, GeneralCloudSwitchLayout::Odin, GeneralCloudSwitchLayout::Classic] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let mut writes = 0;
            let point = rect.center();
            let down = egui::Event::PointerButton { pos: point, button: egui::PointerButton::Primary,
                pressed: true, modifiers: egui::Modifiers::NONE };
            let up = egui::Event::PointerButton { pos: point, button: egui::PointerButton::Primary,
                pressed: false, modifiers: egui::Modifiers::NONE };
            let states = [
                (Idle, false, false, vec![]), // another AppID syncing is not this AppID
                (AppSyncing, true, true, vec![]),
                (ManualRequested, false, true, vec![down]),
                (CopyUpdated, false, true, vec![up]), // old release with the unlock receipt
                (CopyUpdated, false, false, vec![]),
                (CopyUpdated, false, true, vec![]), // only this fresh confirm can write
            ];
            for (activity, syncing, press, events) in states {
                let reason = general_cloud_switch_lock(syncing, activity);
                let scope = reason.is_none().then(|| row.with("same-game-copy"));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events, ..Default::default() }, |ui| {
                    focus.current = Some(row);
                    focus.begin(ui, None, press);
                    let had_confirm = focus.controller_press_on(row);
                    if paint_general_cloud_switch(ui, &mut focus, row, rect, clip, "Fixture Cloud",
                        reason, true, layout, 1.0, scope)
                    {
                        writes += 1;
                    }
                    if reason.is_some() {
                        assert!(!focus.exists(row));
                        assert_eq!(focus.controller_press_on(row), had_confirm);
                    }
                });
                if let Some(reason) = reason {
                    assert_eq!(writes, 0);
                    let ink = collect_text_strings(&out.shapes);
                    assert!(ink.iter().any(|line| line == reason));
                }
                out.textures_delta.clear();
            }
            assert_eq!(writes, 1);
        }
    }

    #[test]
    fn ui_w06_properties_internal_toggle_is_actionable_even_without_a_resolution_override() {
        let ctx = egui::Context::default();
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let rect = Rect::from_min_size(pos2(250.0, 300.0), vec2(850.0, 46.0));
        let id = Id::unique(("bp-manage-resolution-internal", 42_u32));
        for (compact, odin) in [(true, true), (false, true), (false, false)] {
            for resolution in [None, Some("Default".to_owned()), Some("Native".to_owned()), Some("1600x900".to_owned())] {
                let mut cfg = client::runtime_config::AppRuntimeConfig {
                    resolution_override: resolution.clone(), ..Default::default()
                };
                let mut focus = Focus::default();
                focus.current = Some(id);
                for press in [false, true] {
                    ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                        focus.begin(ui, None, press);
                        let hit = paint_internal_display_toggle(ui, &mut focus, id, rect, clip, cfg.apply_resolution_to_internal, 1.0, compact, odin);
                        assert!(focus.exists(id));
                        assert_eq!(hit, press);
                        if hit { cfg.apply_resolution_to_internal = !cfg.apply_resolution_to_internal; }
                    }).textures_delta.clear();
                }
                assert!(cfg.apply_resolution_to_internal);
                assert_eq!(cfg.resolution_override, resolution);
            }
        }
    }

    #[test]
    fn w52_steam_input_review_rejects_new_defaults_modes_and_generation() {
        let review = SteamInputReview { mode: 0, family_mask: 0b1111, revision: 7 };
        assert_eq!(steam_input_choice_index(review.mode), Some(1));
        assert_eq!(steam_input_choice_value(0), Some(2));
        assert_eq!(steam_input_choice_value(1), Some(0));
        assert_eq!(steam_input_choice_value(2), Some(1));
        for changed in [
            None,
            Some(SteamInputReview { family_mask: 0b0111, ..review }),
            Some(SteamInputReview { mode: 2, ..review }),
            Some(SteamInputReview { revision: 8, ..review }),
        ] {
            assert!(!commit_steam_input_review(Some(review), changed, 1, |_| panic!("stale review wrote")));
        }
        assert!(commit_steam_input_review(Some(review), Some(review), 0, |_| panic!("unchanged review wrote")));
        let mut wrote = None;
        assert!(commit_steam_input_review(Some(review), Some(review), 1, |choice| {
            wrote = Some(choice);
            Some((choice, choice))
        }));
        assert_eq!(wrote, Some(1));
    }

    #[test]
    fn w52_steam_input_dropdown_150_bottom_cancel_and_back_restore_own_selector() {
        let ctx = w09_h6_picker_context();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 450.0));
        // Force the real D01 painter to scroll down to its trailing Cancel row.
        let bounds = Rect::from_min_max(pos2(0.0, 88.0), pos2(800.0, 323.0));
        let title = "Steam input fixture";
        let labels = ["Disable Steam Input", "Use default settings", "Enable Steam Input"];
        let mut focus = Focus::default();
        let cancel = properties_dropdown_cancel_id(title);
        for confirm in [false, true] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(cancel);
                focus.begin(ui, None, confirm);
                let outcome = paint_properties_d01_dropdown(
                    ui, &mut focus, screen, bounds, title, &labels, 1, true, false, 1.5,
                );
                assert_eq!(outcome, if confirm { SpDropdownOutcome::Cancelled } else { SpDropdownOutcome::Open });
                let (rect, _) = focus.focused().expect("the trailing Cancel is in the visible focus geometry");
                assert!(bounds.contains_rect(rect) && rect.height() >= 48.0 * 1.5 - 0.1);
            });
            out.textures_delta.clear();
        }

        let mut bp = BigPicture::default();
        bp.open(Page::GameManage(42), 1.0);
        bp.manage.property_tab = GamePropertiesTab::Controller;
        let kind = PropertiesDropdownKind::SteamInput;
        let scope = PropertiesDropdownScope { owner: 7, app: 42, visit: bp.page_since.to_bits(), tab: kind.tab() };
        let frame = ctx.cumulative_frame_nr();
        let mut sheet = PropertiesDropdownSession::new(scope, kind, frame).unwrap();
        sheet.back = Some(PropertiesPickerReturn::capture(&bp, &ctx, scope, 1, kind.origin(42)));
        sheet.preference_key = Some(Id::new(scope));
        sheet.steam_input_review = Some(SteamInputReview { mode: 0, family_mask: 15, revision: 7 });
        ctx.data_mut(|d| d.insert_temp(properties_dropdown_key(), sheet));
        assert!(!dismiss_ordinary_properties_dropdown_on_back(&mut bp, &ctx, Some(8)));
        assert!(dismiss_ordinary_properties_dropdown_on_back(&mut bp, &ctx, Some(7)));
        assert!(matches!(bp.page(), Page::GameManage(42)));
        assert_eq!(bp.focus.current, Some(GamePropertiesTab::Controller.id()));
        let opener = properties_picker_return_opener(&bp, &ctx, Some(scope), 1).expect("same parent ticket");
        restore_properties_picker_opener(&mut bp.focus, opener);
        assert_eq!(bp.focus.current, Some(kind.origin(42)));
        assert!(!bp.focus.take_press());
        assert_eq!(properties_picker_return_opener(&bp, &ctx, Some(scope), 2), None);
        assert!(!dismiss_ordinary_properties_dropdown_on_back(&mut bp, &ctx, Some(7)));
    }

    #[test]
    fn ui_w25_preference_pickers_require_the_same_verified_login_and_live_view() {
        let scope = PropertiesDropdownScope { owner: 7, app: 42, visit: 9, tab: GamePropertiesTab::Controller };
        let mut picker = PropertiesDropdownSession::new(scope, PropertiesDropdownKind::SteamInput, 10).unwrap();
        let live = Id::new((scope, 3_u64));
        assert!(picker.current(Some(scope), 11));
        assert!(!picker.preference_current(Some(live)), "a session without a rendered preference key is not live");
        picker.preference_key = Some(live);
        assert!(picker.preference_current(Some(live)));
        assert!(!picker.preference_current(None));
        assert!(!picker.preference_current(Some(Id::new((scope, 4_u64)))), "same-account relogin");
        for stale in [PropertiesDropdownScope { owner: 8, ..scope }, PropertiesDropdownScope { app: 43, ..scope },
            PropertiesDropdownScope { visit: 10, ..scope }, PropertiesDropdownScope { tab: GamePropertiesTab::General, ..scope }]
        {
            assert!(!picker.current(Some(stale), 11));
            assert!(!picker.preference_current(Some(Id::new((stale, 3_u64)))));
        }
        for (owner, actual, generation) in [(None, 7, 3), (Some(8), 7, 3), (Some(7), 7, 0), (Some(0), 0, 3)] {
            assert_eq!(property_preference_epoch(owner, actual, generation), None);
        }
        assert_eq!(property_preference_epoch(Some(7), 7, 3), Some(3));
        for mode in 0..=2 {
            assert_eq!(verified_steam_input_mode(mode, mode), Some(mode));
        }
        assert_eq!(verified_steam_input_mode(0, 1), None);
        assert_eq!(verified_steam_input_mode(255, 255), None);
    }

    #[test]
    fn ui_w25_busy_preference_never_opens_and_requires_fresh_controller_or_pointer_input() {
        let ctx = egui::Context::default();
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 480.0));
        let rect = Rect::from_min_size(pos2(30.0, 40.0), vec2(700.0, 64.0));
        let id = Id::new("ui-w25-test-preference");
        let visit = Id::new(("owner-7", "login-3", "app-42"));
        let next_visit = Id::new(("owner-7", "login-4", "app-42"));
        let mut focus = Focus::default();
        focus.current = Some(id);
        let applied = property_managed_resolution_hint(
            Ok(Some((1280, 720, false))), true, Some((1280, 720, false)),
            Some(client::ManagedResolutionStatus::Applied { width: 960, height: 540 }),
        );
        let buffer_hint = format!("{applied} | {}", t!("Press Y or F4 to learn more"));
        let pointer = |pressed| vec![
            egui::Event::PointerMoved(rect.center()),
            egui::Event::PointerButton { pos: rect.center(), button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE },
        ];
        // Exercise the actual painter + input gate; no setters, fixture accounts
        // or hardware. Keyboard confirm and gamepad A use Focus's same edge.
        let mut frame = |scope: Option<Id>, help_focus: bool, press: bool, events: Vec<egui::Event>| {
            let mut applied = false;
            let mut drawn = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events,
                ..Default::default() }, |ui| {
                focus.begin(ui, None, press);
                applied = guarded_complete_property_row(ui, &mut focus, id, rect, clip, scope, |ui, focus| {
                    if scope.is_none() {
                        paint_readonly_property_preference(ui, focus, id, rect, clip, help_focus, |ui, focus| {
                            assert!(!ui.is_enabled());
                            assert!(!paint_properties_card_dropdown(ui, focus, id, rect, clip,
                                "Resolution", Some(&buffer_hint), "1280x720", 1.0));
                        });
                        false
                    } else {
                        paint_properties_card_dropdown(ui, focus, id, rect, clip,
                            "Resolution", None, "1280x720", 1.0)
                    }
                });
                assert!(focus.exists(id), "only the help row or an enabled control is navigable");
            });
            drawn.textures_delta.clear();
            let labels = drawn.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            });
            if scope.is_none() {
                let labels = labels.collect::<Vec<_>>();
                assert!(labels.iter().any(|label| label.contains("960x540")));
                assert!(labels.iter().any(|label| label.contains("1280x720")));
            }
            applied
        };
        assert!(!frame(None, true, true, vec![]), "confirm on busy help is absorbed");
        assert!(!frame(None, true, false, pointer(true)));
        assert!(!frame(Some(visit), false, false, pointer(false)), "blocked press cannot release on resume");
        assert!(!frame(Some(visit), false, false, vec![]));
        assert!(frame(Some(visit), false, true, vec![]), "new controller/keyboard edge works");
        assert!(!frame(Some(visit), false, false, pointer(true)));
        assert!(!frame(Some(next_visit), false, false, pointer(false)), "stale login release cannot write");
        assert!(!frame(Some(next_visit), false, false, vec![]));
        assert!(!frame(Some(next_visit), false, false, pointer(true)));
        assert!(frame(Some(next_visit), false, false, pointer(false)), "fresh primary click works");
    }

    #[test]
    fn ui_w25_unverified_internal_display_has_no_selected_switch_or_input_target() {
        let ctx = egui::Context::default();
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 480.0));
        let rect = Rect::from_min_size(pos2(30.0, 40.0), vec2(700.0, 46.0));
        let id = Id::new("ui-w25-test-readonly-switch");
        let mut focus = Focus::default();
        focus.current = Some(id);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            paint_readonly_property_preference(ui, &mut focus, id, rect, clip, false, |ui, _| {
                paint_unknown_internal_display(ui, rect, clip, "Not verified", 1.0);
            });
            assert!(!focus.exists(id));
            assert_eq!(focus.current, None);
            assert!(!focus.take_press());
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.job.text == "Not verified")));
        assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Circle(_))),
            "unknown draws a neutral outline/dash rather than an invented on/off thumb");
    }

    #[test]
    fn w52ac_properties_language_requires_real_chooser_or_installed_readout() {
        use PropertyLanguageAccess::{Hidden, ReadOnly, Select};
        let unsupported = model::OwnedApp {
            app_id: 42, supported_languages: vec!["not_a_steam_language".into()],
            ..Default::default()
        };
        let supported = model::OwnedApp {
            supported_languages: vec!["schinese".into()], ..unsupported.clone()
        };
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let rect = Rect::from_min_size(pos2(20.0, 40.0), vec2(480.0, 64.0));
        let row = Id::unique(("bp-manage-language", 42_u32));
        for (app, snapshot, saved, installed, expected) in [
            (None, true, "english", true, Hidden), // no verified owner
            (Some(&unsupported), true, "", false, Hidden),
            (Some(&supported), false, "english", false, Hidden), // no preference snapshot
            (Some(&supported), false, "", true, ReadOnly),
            (Some(&unsupported), true, "", true, ReadOnly),
            (Some(&unsupported), true, "english", false, Select), // allow real clear
            (Some(&supported), true, "", false, Select),
        ] {
            let access = property_language_access(app, snapshot, saved, installed);
            assert_eq!(access, expected);
            let tabs = visible_property_tabs(false, false);
            assert_eq!(tabs.len(), 9); // Language is a body capability, not a rail destination.
            assert!(!tabs.contains(&GamePropertiesTab::Shortcut));
            assert!(!tabs.contains(&GamePropertiesTab::Feedback));
            let mut focus = Focus::default();
            focus.current = Some(row); // stale remembered focus after capability loss
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, true);
                let action = paint_property_language_entry(ui, &mut focus, row, rect, screen,
                    "fixture", None, 1.0, access, true);
                assert_eq!(focus.exists(row), expected == Select);
                if expected != Select {
                    assert!(!action, "an unavailable or read-only row cannot open the native selector");
                }
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w52aa_performance_is_same_provider_resolution_and_never_reports_corrupt_defaults() {
        use client::perf_profile::{FpsLimit, GameProfileEntry, LoadStatus, PerformanceProfile, ProfileScope, ProfileStore};
        let global = PerformanceProfile { fps_limit: FpsLimit::Fps30, ..Default::default() };
        let custom = PerformanceProfile { fps_limit: FpsLimit::Fps60, ..Default::default() };
        let mut store = ProfileStore { global, ..Default::default() };
        store.per_game.insert(42, GameProfileEntry { enabled: true, profile: custom });
        store.per_game.insert(43, GameProfileEntry { enabled: false, profile: custom });
        let before = store.clone();
        for (id, expected) in [
            (42, PropertyPerformance::Resolved(ProfileScope::PerGame(42), custom)),
            (43, PropertyPerformance::Resolved(ProfileScope::Global, global)),
            (44, PropertyPerformance::Resolved(ProfileScope::Global, global)),
        ] {
            assert_eq!(PropertyPerformance::resolve(&store, LoadStatus::Loaded, id), expected);
        }
        assert_eq!(PropertyPerformance::resolve(&store, LoadStatus::Missing, 42), PropertyPerformance::NotSaved);
        assert_eq!(PropertyPerformance::resolve(&store, LoadStatus::CorruptFallback, 42), PropertyPerformance::Unavailable);
        assert_eq!(PropertyPerformance::resolve(&store, LoadStatus::Loaded, 0), PropertyPerformance::Unavailable);
        assert_eq!(PropertyPerformance::resolve(&store, LoadStatus::Missing, 0), PropertyPerformance::Unavailable);
        assert_eq!(store, before);
    }

    #[test]
    fn w52ae_properties_rail_registers_only_available_routes_for_every_capability_set() {
        use GamePropertiesTab::*;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_properties_layout(screen, 1.0);
        for mask in 0..8 {
            let tabs = visible_property_tabs_for_capabilities(mask & 1 != 0, mask & 2 != 0, mask & 4 != 0);
            let expected = |tab| match tab {
                Dlc => mask & 1 != 0,
                Workshop => mask & 2 != 0,
                Feedback => mask & 4 != 0,
                Shortcut => false,
                _ => true,
            };
            let mut focus = Focus::default();
            focus.current = Some(General.id());
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                assert_eq!(paint_properties_left_rail(ui, &mut focus, layout, (42, "Fixture"),
                    General, tabs, false, (1.0, 1.0), RailProfile::Existing), None);
                for tab in GamePropertiesTab::ROUTES {
                    assert_eq!(focus.exists(tab.id()), expected(tab), "{tab:?}, mask {mask}");
                }
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w52ae_properties_clears_pending_a_when_a_capability_disappears() {
        use GamePropertiesTab::*;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_properties_layout(screen, 1.0);
        let tabs = visible_property_tabs(false, false);
        let lang = Id::unique(("bp-manage-language", 42_u32));
        for (previous, focused, direction, access, fallback, blocked) in [
            (Dlc, Dlc.id(), None, PropertyLanguageAccess::ReadOnly, General, true),
            (General, Dlc.id(), Some(Dir::Right), PropertyLanguageAccess::ReadOnly, General, true),
            (Shortcut, Shortcut.id(), None, PropertyLanguageAccess::ReadOnly, General, true),
            (General, Feedback.id(), None, PropertyLanguageAccess::ReadOnly, General, true),
            (General, lang, None, PropertyLanguageAccess::ReadOnly, General, true),
            (General, General.id(), None, PropertyLanguageAccess::Select, General, false),
        ] {
            let mut focus = Focus::default();
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut active = previous;
                focus.current = Some(focused);
                focus.begin(ui, direction, true);
                assert_eq!(reconcile_property_focus(&mut focus, &mut active, tabs, lang, access), blocked);
                assert_eq!(active, fallback);
                assert_eq!(focus.current, Some(fallback.id()));
                let selection = paint_properties_left_rail(ui, &mut focus, layout, (42, "Fixture"),
                    active, tabs, false, (1.0, 1.0), RailProfile::Existing);
                assert_eq!(selection, (!blocked).then_some(fallback));
                assert_eq!(focus.take_first_page_entry(), !blocked);
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w52ae_properties_performance_paints_status_without_a_control() {
        use client::perf_profile::{FpsLimit, OverlayLevel, PerformanceProfile, ProfileScope, ScalingFilter, ScalingMode};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let first = Rect::from_min_size(pos2(20.0, 30.0), vec2(850.0, 48.0));
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60, overlay_level: OverlayLevel::Detailed,
            scaling_mode: ScalingMode::Fit, scaling_filter: ScalingFilter::Fsr,
            sharpness: 4, half_rate_shading: true, ..Default::default()
        };
        for (state, value, rows) in [
            (PropertyPerformance::Loading, t!("Loading…"), 2),
            (PropertyPerformance::NotSaved, t!("Not set"), 2),
            (PropertyPerformance::Unavailable, t!("Unavailable"), 2),
            (PropertyPerformance::Resolved(ProfileScope::PerGame(42), profile), "60 FPS", 10),
        ] {
            let mut focus = Focus::default();
            focus.current = Some(GamePropertiesTab::General.id());
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, true);
                let bottom = paint_property_performance(ui.painter(), first, state, 1.0);
                assert_eq!(bottom, first.top() + (rows as f32) * first.height());
                assert_eq!(focus.current, Some(GamePropertiesTab::General.id()));
                assert!(focus.take_press(), "a read-only diagnostic cannot consume A");
            });
            let labels = collect_text_strings(&out.shapes);
            assert!(labels.iter().any(|text| text == value), "{state:?}");
            for label in [t!("FPS limit"), t!("Performance overlay level"), t!("Scaling mode"),
                t!("Scaling filter"), t!("Sharpness"), t!("Half-rate shading"), t!("Fit"), "FSR"]
            {
                assert_eq!(labels.iter().any(|text| text == label), rows == 10, "{label}");
            }
            let status = if rows == 10 { format!("{} · {}", t!("Saved"), t!("Read-only")) }
                else { t!("Read-only").to_owned() };
            assert!(labels.iter().any(|text| text == t!("Status")));
            assert!(labels.iter().any(|text| text == &status));
            out.textures_delta.clear();
        }
    }

    #[test]
    fn w52ag_language_entrance_drops_old_a_until_same_visible_row_is_shown() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(480.0, 64.0));
        let row = Id::unique(("bp-manage-language", 42_u32));
        // Keep the shared row ID but change each input scope component.
        let scope = |owner, app, visit, tab, choices| Id::new((owner, app, visit, tab, choices));
        let general = scope(7, 42, 1, GamePropertiesTab::General, "");
        let language = scope(7, 42, 1, GamePropertiesTab::General, "english");
        let changed_owner = scope(8, 42, 1, GamePropertiesTab::General, "english");
        let changed_app = scope(8, 43, 1, GamePropertiesTab::General, "english");
        let changed_visit = scope(8, 43, 2, GamePropertiesTab::General, "english");
        let changed_choices = scope(8, 43, 2, GamePropertiesTab::General, "schinese");
        let mut focus = Focus::default();
        for (candidate, clip, pressed, moved, expected_ready, expected_open) in [
            (Some(general), screen, true, false, false, false),
            (Some(general), screen, true, false, true, true),
            (Some(language), screen, true, false, false, false),
            (Some(language), screen, true, true, true, false),
            (Some(changed_owner), screen, true, false, false, false),
            (Some(changed_app), screen, true, false, false, false),
            (Some(changed_visit), screen, true, false, false, false),
            (Some(changed_choices), screen, true, false, false, false),
            (Some(changed_choices), screen, true, false, true, true),
            (Some(changed_choices), Rect::NOTHING, true, false, false, false),
            (Some(changed_choices), screen, true, false, false, false),
            (None, screen, true, false, false, false), // covered or lost selector
            (Some(changed_choices), screen, true, false, false, false),
            (Some(changed_choices), screen, true, false, true, true),
        ] {
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(row);
                focus.begin(ui, None, pressed);
                focus.moved = moved;
                let mut painted = false;
                let ready = property_language_row_ready(&ctx, candidate, rect, clip, &mut painted);
                assert_eq!(ready, expected_ready);
                // A second layout pass in the same frame is not a fresh observation.
                assert_eq!(property_language_row_ready(&ctx, candidate, rect, clip, &mut painted), ready);
                assert_eq!(painted, candidate.is_some() && rect.intersect(clip).is_positive());
                let opened = paint_property_language_entry(ui, &mut focus, row, rect, clip,
                    "Fixture", None, 1.0, PropertyLanguageAccess::Select, ready);
                assert_eq!(opened, expected_open);
            }).textures_delta.clear();
        }
        // Skipping Properties entirely must also lose readiness on return.
        for _ in 0..2 {
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        }
        assert!(!property_language_ready(&ctx, Some(changed_choices)));
        retire_property_language(&ctx);
        assert!(!property_language_ready(&ctx, Some(changed_choices)));
    }

    #[test]
    fn w52ag_language_body_focus_is_retired_on_other_passive_tab() {
        let ctx = egui::Context::default();
        let tabs = visible_property_tabs(false, false);
        let row = Id::unique(("bp-manage-language", 42_u32));
        let mut focus = Focus::default();
        let mut active = GamePropertiesTab::Customization;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            focus.current = Some(row);
            focus.begin(ui, None, true);
            assert!(reconcile_property_focus(&mut focus, &mut active, tabs, row, PropertyLanguageAccess::Select));
            assert_eq!(active, GamePropertiesTab::Customization);
            assert_eq!(focus.current, Some(active.id()));
            assert!(!focus.take_press());
        }).textures_delta.clear();
    }

    #[test]
    fn w52ah_language_entrance_quarantines_pointer_release_across_scope_change() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(480.0, 64.0));
        let row = Id::unique(("bp-manage-language", 42_u32));
        let old = Id::new(("general", 7, 42));
        let new = Id::new(("language", 7, 42));
        let at = rect.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: at, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let mut focus = Focus::default();
        // Begin a click in General, change tab while it is held, then release
        // on the same widget ID after more than one Language frame.
        for (i, (scope, events, expected_ready, expected_open)) in [
            (Some(old), vec![], false, false),
            (Some(old), vec![], true, false),
            (Some(old), vec![egui::Event::PointerMoved(at), pointer(true)], true, false),
            (Some(new), vec![], false, false),
            (Some(new), vec![], false, false),
            (Some(new), vec![pointer(false)], false, false),
            (Some(new), vec![], true, false),
            (Some(new), vec![egui::Event::PointerMoved(at), pointer(true)], true, false),
            (Some(new), vec![pointer(false)], true, true),
            // A fresh press before covering is not carried into a later visit.
            (Some(new), vec![pointer(true)], true, false),
            (None, vec![], false, false),
            (Some(new), vec![pointer(false)], false, false),
            (Some(new), vec![], true, false),
        ].into_iter().enumerate() {
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(i as f64 * 0.2),
                events, ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let mut painted = false;
                let ready = property_language_row_ready(&ctx, scope, rect, screen, &mut painted);
                assert_eq!(ready, expected_ready);
                assert_eq!(property_language_row_ready(&ctx, scope, rect, screen, &mut painted), ready);
                let opened = paint_property_language_entry(ui, &mut focus, row, rect, screen,
                    "Fixture", None, 1.0, PropertyLanguageAccess::Select, ready);
                assert_eq!(opened, expected_open, "frame {i}");
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w52ah_language_quarantine_clears_only_on_a_later_neutral_frame() {
        let scope = Id::new("scope");
        let first = PropertiesInputShown::observe(None, scope, 10, true);
        assert!(!first.ready && first.wait_pointer_up);
        let same = PropertiesInputShown::observe(Some(first), scope, 10, false);
        assert!(!same.ready && same.wait_pointer_up);
        let release = PropertiesInputShown::observe(Some(same), scope, 11, true);
        assert!(release.ready && release.wait_pointer_up);
        let consumed = PropertiesInputShown::observe(Some(release), scope, 11, false);
        assert!(consumed.ready && consumed.wait_pointer_up);
        let neutral = PropertiesInputShown::observe(Some(consumed), scope, 12, false);
        assert!(neutral.ready && !neutral.wait_pointer_up);
        let fresh_down = PropertiesInputShown::observe(Some(neutral), scope, 13, true);
        assert!(fresh_down.ready && !fresh_down.wait_pointer_up);
        let after_gap = PropertiesInputShown::observe(Some(fresh_down), scope, 16, true);
        assert!(!after_gap.ready && after_gap.wait_pointer_up);
    }

    #[test]
    fn w52ah_language_entrance_cannot_accept_a_transferred_during_registration() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(480.0, 64.0));
        let row = Id::unique(("bp-manage-language", 42_u32));
        let mut focus = Focus::default();
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(GamePropertiesTab::General.id());
            focus.begin(ui, None, true);
            assert!(!focus.moved);
            focus.set_first_page_entry(true);
            assert!(!paint_property_language_entry(ui, &mut focus, row, rect, screen,
                "Fixture", None, 1.0, PropertyLanguageAccess::Select, true));
            assert_eq!(focus.current, Some(row));
            assert!(focus.moved);
            assert!(!focus.take_press());
        }).textures_delta.clear();
    }

    fn requested_performance_token(ctx: &egui::Context, scope: PerformanceReadScope) -> u64 {
        let PerformanceRead::Request(token) = begin_property_performance_read(ctx, scope) else {
            panic!("a fresh current-view read must be requested");
        };
        token
    }

    #[test]
    fn w52af_performance_retires_old_requests_even_with_same_frame_and_scope() {
        let ctx = egui::Context::default();
        let scope = (7, 42, 100);
        let first = requested_performance_token(&ctx, scope);
        assert_eq!(begin_property_performance_read(&ctx, scope), PerformanceRead::Display(PropertyPerformance::Loading));
        retire_property_performance(&ctx);
        assert!(!finish_property_performance_read(&ctx, scope, first, PropertyPerformance::NotSaved));
        let second = requested_performance_token(&ctx, scope);
        assert_ne!(first, second);
        assert!(!finish_property_performance_read(&ctx, scope, first, PropertyPerformance::Unavailable));
        assert!(finish_property_performance_read(&ctx, scope, second, PropertyPerformance::NotSaved));
        assert!(!finish_property_performance_read(&ctx, scope, second, PropertyPerformance::Unavailable));
        assert_eq!(begin_property_performance_read(&ctx, scope), PerformanceRead::Display(PropertyPerformance::NotSaved));
    }

    #[test]
    fn w52af_performance_readback_is_bound_to_owner_app_visit_and_continuous_paint() {
        let ctx = egui::Context::default();
        let initial = (7, 42, 100);
        let mut previous = (initial, requested_performance_token(&ctx, initial));
        // Each tuple changes only one identity component.
        for scope in [(8, 42, 100), (8, 43, 100), (8, 43, 101)] {
            let token = requested_performance_token(&ctx, scope);
            assert!(!finish_property_performance_read(&ctx, previous.0, previous.1, PropertyPerformance::NotSaved));
            assert!(!finish_property_performance_read(&ctx, scope, previous.1, PropertyPerformance::Unavailable));
            assert_ne!(token, previous.1);
            previous = (scope, token);
        }
        // Same route on the next visible frame is a single read, not polling.
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        assert_eq!(begin_property_performance_read(&ctx, previous.0), PerformanceRead::Display(PropertyPerformance::Loading));
        assert!(finish_property_performance_read(&ctx, previous.0, previous.1, PropertyPerformance::NotSaved));
        assert_eq!(begin_property_performance_read(&ctx, previous.0), PerformanceRead::Display(PropertyPerformance::NotSaved));
        // No Properties body painted while navigating away. Even an unchanged
        // page timestamp/cached scope cannot authorize that old sample on return.
        let frame = ctx.cumulative_frame_nr();
        for _ in 0..2 {
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        }
        assert!(!performance_contiguous(frame, ctx.cumulative_frame_nr()));
        let restarted = requested_performance_token(&ctx, previous.0);
        assert_ne!(restarted, previous.1);
        assert!(!finish_property_performance_read(&ctx, previous.0, previous.1, PropertyPerformance::Unavailable));
        assert_eq!(begin_property_performance_read(&ctx, previous.0), PerformanceRead::Display(PropertyPerformance::Loading));
        // A blocked, still-running reader can finish after an unrelated page
        // has been drawn; discard the stale Loading entry itself.
        for _ in 0..2 {
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        }
        assert!(!finish_property_performance_read(&ctx, previous.0, restarted, PropertyPerformance::NotSaved));
        assert!(ctx.data(|d| d.get_temp::<ScopedPerformance>(property_performance_key())).is_none());
    }

    #[test]
    fn w52aa_gear_properties_destination_is_one_shot_and_owner_app_frame_bound() {
        let ctx = egui::Context::default();
        let frame = ctx.cumulative_frame_nr();
        let key = gear_destination_key(42);
        let stage = |opened| ctx.data_mut(|d| {
            d.insert_temp(key, (7_u64, GamePropertiesTab::Compatibility, opened));
        });
        stage(frame);
        assert_eq!(take_gear_destination(&ctx, 7, 43), None);
        assert_eq!(take_gear_destination(&ctx, 7, 42), Some(GamePropertiesTab::Compatibility));
        assert_eq!(take_gear_destination(&ctx, 7, 42), None);
        stage(frame);
        assert_eq!(take_gear_destination(&ctx, 8, 42), None);
        assert_eq!(take_gear_destination(&ctx, 7, 42), None);
        stage(frame + 1);
        assert_eq!(take_gear_destination(&ctx, 7, 42), None);
    }

    fn w52as_controller_properties_request(
        ctx: &egui::Context, bp: &mut BigPicture, tab: GamePropertiesTab,
    ) {
        bp.stack.push(Page::Controller(42));
        ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            open_controller_properties(bp, ui, 7, 42, tab, 1.0);
        }).textures_delta.clear();
        assert_eq!(bp.page(), Page::GameManage(42));
    }

    #[test]
    fn w52as_controller_properties_destination_survives_refresh_without_reusing_confirm() {
        for tab in [GamePropertiesTab::Controller, GamePropertiesTab::Compatibility] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.manage.app_id = Some(42);
            bp.manage.property_tab = tab; // What the old navigation set before open().
            w52as_controller_properties_request(&ctx, &mut bp, tab);
            assert_eq!(bp.manage.app_id, None);
            bp.manage.refresh_if_needed(42, None, &[], false);
            assert_eq!(bp.manage.property_tab, GamePropertiesTab::General);
            ctx.run_ui(egui::RawInput::default(), |ui| {
                bp.focus.begin(ui, None, true);
                assert!(restore_properties_destination(&ctx, &mut bp, 7, 42, true));
                assert_eq!(bp.focus.current, Some(tab.id()));
                assert!(!bp.focus.take_press());
            }).textures_delta.clear();
            assert_eq!(bp.manage.property_tab, tab);
            bp.manage.property_tab = GamePropertiesTab::General;
            assert!(!restore_properties_destination(&ctx, &mut bp, 7, 42, true));
            assert_eq!(bp.manage.property_tab, GamePropertiesTab::General);
        }
    }

    #[test]
    fn w52as_controller_properties_destination_discards_wrong_scope_and_expired_frames() {
        for reject in 0..7 {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            w52as_controller_properties_request(&ctx, &mut bp, GamePropertiesTab::Controller);
            let (owner, app) = match reject { 0 => (8, 42), 1 => (7, 43), _ => (7, 42) };
            match reject {
                2 => {
                    let parent = bp.stack.len() - 2;
                    bp.stack[parent] = Page::Controller(43);
                }
                3 => bp.page_since = 2.0,
                4 => for _ in 0..3 { ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear(); },
                5 => { bp.stack.pop(); }
                _ => {}
            }
            assert!(!restore_properties_destination(&ctx, &mut bp, owner, app, reject != 6));
            assert_eq!(bp.manage.property_tab, GamePropertiesTab::General);
            assert!(!ctx.data(|d| d.get_temp::<ControllerPropertyDestination>(controller_destination_key()).is_some()));
        }
    }

    #[test]
    fn w14_properties_rail_only_registers_available_tabs_and_shoulders_wrap_them() {
        let tabs = visible_property_tabs(false, false);
        assert_eq!(tabs, [
            GamePropertiesTab::General, GamePropertiesTab::Compatibility, GamePropertiesTab::Updates,
            GamePropertiesTab::InstalledFiles, GamePropertiesTab::Betas, GamePropertiesTab::Controller,
            GamePropertiesTab::GameRecording, GamePropertiesTab::Privacy, GamePropertiesTab::Customization,
        ]);
        assert_eq!(GamePropertiesTab::Controller.step(&tabs, 1), GamePropertiesTab::GameRecording);
        assert_eq!(GamePropertiesTab::GameRecording.step(&tabs, -1), GamePropertiesTab::Controller);
        assert_eq!(GamePropertiesTab::General.step(&tabs, -1), GamePropertiesTab::Customization);
        assert_eq!(GamePropertiesTab::Dlc.step(&tabs, 1), GamePropertiesTab::General);
        assert!(visible_property_tabs(true, false).contains(&GamePropertiesTab::Dlc));
        assert!(!visible_property_tabs(true, false).contains(&GamePropertiesTab::Workshop));
        assert!(!visible_property_tabs(false, true).contains(&GamePropertiesTab::Dlc));
        assert!(visible_property_tabs(false, true).contains(&GamePropertiesTab::Workshop));
        assert_eq!(visible_property_tabs(true, true), GamePropertiesTab::ALL);

        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let layout = compute_properties_layout(
            Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0)), 1.0,
        );
        let mut focus = Focus::default();
        let mut frame = |s: &[GamePropertiesTab], dir, current| {
            let mut selected = None;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(current);
                focus.begin(ui, dir, false);
                selected = paint_properties_left_rail(
                    ui, &mut focus, layout, (440, "Fixture"), GamePropertiesTab::Controller, s, false, (1.0, 1.0), RailProfile::Existing,
                );
                for tab in GamePropertiesTab::ALL {
                    assert_eq!(focus.exists(tab.id()), s.contains(&tab), "{tab:?}");
                }
                focus.end(&[GamePropertiesTab::General.id()], GamePropertiesTab::General.id());
            }).textures_delta.clear();
            selected
        };
        assert_eq!(frame(&tabs, None, GamePropertiesTab::Controller.id()), None);
        assert_eq!(frame(&tabs, Some(Dir::Down), GamePropertiesTab::Controller.id()), Some(GamePropertiesTab::GameRecording));
        assert_eq!(frame(&GamePropertiesTab::ALL, None, GamePropertiesTab::Controller.id()), None);
        assert_eq!(frame(&GamePropertiesTab::ALL, Some(Dir::Down), GamePropertiesTab::Controller.id()), Some(GamePropertiesTab::Dlc));
    }

    #[test]
    fn properties_left_rail_preserves_hit_height_and_clicks_tail_at_compact_scales() {
        // Full-height geometry is unchanged when no rail scrolling is necessary.
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let first = GamePropertiesTab::General;
        let tail = GamePropertiesTab::Customization;

        for (scale, expected_h) in [(0.85, 44.0), (44.0 / 48.0, 44.0), (0.95, 45.6)] {
            let ctx = egui::Context::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            let layout = compute_properties_layout(view, scale);
            let mut focus = Focus::default();
            let frame = |focus: &mut Focus, time, events| {
                let mut result = None;
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        focus.begin(ui, None, false);
                        let selected = paint_properties_left_rail(
                            ui, focus, layout, (440, "TUNIC"), first, &GamePropertiesTab::ALL, false, (scale, scale), RailProfile::Existing,);
                        for tab in GamePropertiesTab::ALL {
                            let response = ui.ctx().read_response(tab.id()).unwrap_or_else(|| {
                                panic!("missing hit rectangle at {scale} for {tab:?}")
                            });
                            let height = response.interact_rect.height();
                            assert!(
                                (height - expected_h).abs() < 1e-3,
                                "{tab:?} at {scale}: expected {expected_h}px hit height, got {height}px"
                            );
                            if tab == tail {
                                result = Some((selected, response));
                            }
                        }
                        focus.end(&[first.id()], first.id());
                    },
                )
                .textures_delta
                .clear();
                result.expect("last tab registered by the properties painter")
            };

            let (idle, response) = frame(&mut focus, 1.0, Vec::new());
            assert_eq!(idle, None);
            assert_eq!(focus.current, Some(first.id()));
            let pos = response.interact_rect.center();
            let pointer = |pressed| {
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            };
            let (pressed, response) = frame(&mut focus, 2.0, pointer(true));
            assert_eq!(pressed, None, "pointer down alone must not change tabs");
            assert!(response.is_pointer_button_down_on(), "tail missed at {scale}");
            let (released, response) = frame(&mut focus, 2.05, pointer(false));
            assert!(response.clicked(), "tail click lost at {scale}");
            assert_eq!(released, Some(tail), "wrong tab selected at {scale}");
            assert_eq!(focus.current, Some(tail.id()));
        }
    }

    #[test]
    fn w08_properties_rail_reveal_resize_and_wheel_do_not_fight() {
        let mut state = PropertiesRailScroll::default();
        // A 298px list cannot show all eleven 44px tabs at once.
        assert_eq!(state.update(0, 11, 44.0, 298.0, 0.0), 0.0);
        assert_eq!(state.update(10, 11, 44.0, 298.0, 0.0), 186.0);
        assert_eq!(state.update(10, 11, 44.0, 240.0, 0.0), 244.0);
        assert_eq!(state.update(10, 11, 44.0, 240.0, 100.0), 144.0);
        assert_eq!(state.update(10, 11, 44.0, 240.0, 0.0), 144.0); // no idle snap-back
        assert_eq!(state.update(0, 11, 44.0, 240.0, 0.0), 0.0);
        assert_eq!(state.update(10, 11, 44.0, 30.0, 0.0), 440.0);
        assert_eq!(state.update(10, 11, 44.0, 600.0, 0.0), 0.0);
    }

    #[test]
    fn w08_properties_rail_keeps_visible_rows_still_and_clamps_both_wheel_edges() {
        let mut state = PropertiesRailScroll::default();
        assert_eq!(state.update(0, 11, 44.0, 298.0, -88.0), 88.0);
        // Rows two and three are already fully visible. Changing focus there
        // should not recenter the rail or cover the game title.
        assert_eq!(state.update(2, 11, 44.0, 298.0, 0.0), 88.0);
        assert_eq!(state.update(3, 11, 44.0, 298.0, 0.0), 88.0);
        assert_eq!(state.update(3, 11, 44.0, 298.0, -10_000.0), 186.0);
        assert_eq!(state.update(3, 11, 44.0, 298.0, 10_000.0), 0.0);
    }

    #[test]
    fn properties_new_anchor_wins_over_same_frame_wheel() {
        let mut state = PropertiesRailScroll::default();
        assert_eq!(state.update(0, 11, 44.0, 298.0, -96.0), 96.0);
        // Controller/shoulder activation moves to the tail while a wheel
        // sample in the opposite direction is still delivered this frame.
        assert_eq!(state.update(10, 11, 44.0, 298.0, 500.0), 186.0);
        assert_eq!(state.update(10, 11, 44.0, 298.0, 0.0), 186.0);
        // Wheel-only scrolling stays independent and does not snap back.
        assert_eq!(state.update(10, 11, 44.0, 298.0, 100.0), 86.0);
        assert_eq!(state.update(10, 11, 44.0, 298.0, 0.0), 86.0);
        assert_eq!(state.update(0, 11, 44.0, 298.0, -500.0), 0.0);
    }

    #[test]
    fn w08_properties_wheel_over_the_rail_does_not_scroll_another_app_or_the_right_pane() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 400.0));
        let layout = compute_properties_layout(Rect::from_min_max(pos2(0.0, 22.0), pos2(900.0, 378.0)), 1.0);
        let mut focus = Focus::default();
        let inside = layout.nav_rect.center();
        let outside = layout.content_rect.center();
        let frame = |focus: &mut Focus, tick, app_id, pos, wheel| {
            let mut result = (0.0, false);
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(tick), events: vec![egui::Event::PointerMoved(pos)], ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                // Deliver exactly the smoothed wheel sample the host would read.
                ui.ctx().input_mut(|i| i.smooth_scroll_delta.y = wheel);
                let _ = paint_properties_left_rail(ui, focus, layout, (app_id, "Fixture"), GamePropertiesTab::General, &GamePropertiesTab::ALL, false, (1.0, 1.0), RailProfile::Existing);
                let id = ui.make_persistent_id(("sp-properties-rail-scroll", app_id));
                let offset = ui.ctx().data(|d| d.get_temp::<PropertiesRailScroll>(id).unwrap().offset);
                result = (offset, ui.input(|i| i.smooth_scroll_delta.y != 0.0));
                focus.end(&[GamePropertiesTab::General.id()], GamePropertiesTab::General.id());
            }).textures_delta.clear();
            result
        };
        let _ = frame(&mut focus, 1.0, 440, inside, 0.0);
        assert_eq!(frame(&mut focus, 2.0, 440, inside, -96.0), (96.0, false));
        assert_eq!(frame(&mut focus, 3.0, 440, inside, 0.0), (96.0, false));
        assert_eq!(frame(&mut focus, 4.0, 441, outside, -96.0), (0.0, true));
        assert_eq!(frame(&mut focus, 5.0, 440, outside, -96.0), (96.0, true));
    }

    #[test]
    fn w08_short_properties_rail_reveals_dpad_tail_with_a_full_click_target() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 400.0));
        let layout = compute_properties_layout(Rect::from_min_max(pos2(0.0, 22.0), pos2(900.0, 378.0)), 1.0);
        let mut focus = Focus::default();
        let mut active = GamePropertiesTab::General;
        let tail = GamePropertiesTab::Customization;
        let frame = |focus: &mut Focus, active: &mut GamePropertiesTab, frame_nr: u32, dir, events| {
            let (mut selected, mut last) = (None, None);
            ctx.run_ui(egui::RawInput {
                // RawInput::time is in seconds. Adjacent 60 Hz frames model a tap, not a one-second hold.
                screen_rect: Some(screen), time: Some(f64::from(frame_nr) / 60.0), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, dir, false);
                selected = paint_properties_left_rail(ui, focus, layout, (440, "Fixture"), *active, &GamePropertiesTab::ALL, false, (1.0, 1.0), RailProfile::Existing);
                if let Some(tab) = selected { *active = tab; }
                focus.end(&[active.id()], active.id());
                last = ui.ctx().read_response(tail.id());
            }).textures_delta.clear();
            (selected, last)
        };
        assert!(frame(&mut focus, &mut active, 1, None, vec![]).1.is_none());
        for (index, expected) in GamePropertiesTab::ALL.into_iter().enumerate().skip(1) {
            assert_eq!(frame(&mut focus, &mut active, index as u32 + 1, Some(Dir::Down), vec![]).0, Some(expected));
        }
        let response = frame(&mut focus, &mut active, 12, None, vec![]).1.expect("focused tail must be on-screen");
        assert!((response.interact_rect.height() - paint::MIN_HIT_TARGET_PX).abs() < 1e-3);
        assert!((response.interact_rect.bottom() - (layout.nav_rect.bottom() - 8.0)).abs() < 1e-3);
        let pos = response.interact_rect.center();
        let button = |pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }];
        let (selected, pressed) = frame(&mut focus, &mut active, 13, None, button(true));
        assert_eq!(selected, None, "a press alone must not activate the tab");
        assert!(pressed.expect("visible tail on press").is_pointer_button_down_on());
        let (selected, response) = frame(&mut focus, &mut active, 14, None, button(false));
        assert!(response.expect("visible tail on release").clicked_by(egui::PointerButton::Primary));
        assert_eq!(selected, Some(tail));
        assert_eq!(focus.current, Some(tail.id()));
    }

    #[test]
    fn properties_compatibility_hosts_launch_preview_cleanly_and_soundtrack_is_readonly() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout = compute_properties_layout(view, 1.0);

        // Part A: Compatibility tab hosts Launch Preview, Reset Compatibility, and Refresh Launch Preview.
        let mut focus = Focus::default();
        let mut out_compat = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                let _ = paint_properties_left_rail(
                    ui,
                    &mut focus,
                    layout,
                    (440, "TUNIC"),
                    GamePropertiesTab::Compatibility, &GamePropertiesTab::ALL,
                    false,
                    (1.0, 1.0), RailProfile::Existing,);
                let (next_y, action) = paint_launch_preview_section(
                    ui,
                    &mut focus,
                    layout.content_rect.left() + 36.0,
                    layout.content_rect.width() - 72.0,
                    view.top() + 72.0,
                    553420,
                    "Proton 11 ARM64 + FEX",
                    Some("Proton 9.0"),
                    true,
                    1.0,
                );
                assert!(next_y > view.top() + 72.0);
                assert_eq!(action, LaunchPreviewAction::None);
            },
        );
        out_compat.textures_delta.clear();
        let compat_texts = collect_text_strings(&out_compat.shapes);
        assert!(
            compat_texts
                .iter()
                .any(|s| s.eq_ignore_ascii_case(t!("Launch preview")) || s.contains(t!("Launch preview"))),
            "Properties -> Compatibility must render Launch preview"
        );
        assert!(
            compat_texts
                .iter()
                .any(|s| s.contains(t!("Refresh launch preview without starting"))),
            "Properties -> Compatibility must host Refresh launch preview without starting"
        );
        assert!(
            compat_texts
                .iter()
                .any(|s| s.contains(t!("Reset compatibility preference"))),
            "Properties -> Compatibility must host Reset compatibility preference"
        );

        // Part B: Soundtrack Properties is strictly read-only (zero Uninstall/Compat/Play/Controller).
        let mut ost_focus = Focus::default();
        let mut ost_pref = None;
        let mut out_ost = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                ..Default::default()
            },
            |ui| {
                ost_focus.begin(ui, None, false);
                let (h, action) = paint_soundtrack_readonly_properties(
                    ui,
                    &mut ost_focus,
                    &mut ost_pref,
                    view,
                    view.top(),
                    9900,
                    "Portal 2 Soundtrack",
                    Some((128 * 1024 * 1024, "/games/music/Portal2".to_owned())),
                    1.0,
                );
                assert!(h > 100.0);
                assert_eq!(action, SoundtrackPropAction::None);
            },
        );
        out_ost.textures_delta.clear();
        let ost_texts = collect_text_strings(&out_ost.shapes);
        assert!(ost_texts.iter().any(|s| s.contains(t!("Browse files"))));
        assert!(ost_texts.iter().any(|s| s.contains(t!("Store Page"))));
        assert!(ost_texts.iter().any(|s| {
            s.contains(t!("Soundtracks are downloaded in Steam. Aurora only browses their files."))
        }));
        for forbidden in [
            t!("Uninstall"),
            t!("Compatibility"),
            t!("Controller"),
            t!("Verify integrity of game files"),
            t!("Launch preview"),
        ] {
            assert!(
                ost_texts.iter().all(|s| !s.contains(forbidden)),
                "Soundtrack Properties must NEVER expose `{forbidden}`"
            );
        }
    }

    #[test]
    fn w97_gear_menu_rows_emit_exact_qa_focused_labels() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let drawer = Rect::from_min_max(screen.min, pos2(screen.right(), 719.5));

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                paint::set_reduced_motion_ctx(&ctx, true);
                let mut model = sample_game_gear_model(false, true);
                model.detail_gear = true;
                let expected_rows = build_gear_menu_rows(&model, GearMenuView::Root);
                assert!(expected_rows.len() >= 3);

                let mut state = GameGearMenuState::new(model.app_id, 0.0);
                crate::bigpicture::qa_state::begin_explicit_labels(true);

                // Step through every row in GearMenuView::Root and verify focused_label never drops to None.
                for (step, expected) in expected_rows.iter().enumerate() {
                    if step > 0 {
                        state.pending_dir = Some(Dir::Down);
                    }
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            time: Some(1.0 + step as f64 * 0.05),
                            ..Default::default()
                        },
                        |ui| {
                            assert_eq!(
                                draw_gear_menu(&mut state, ui, drawer, 1.0, 1.0 + step as f64 * 0.05, 0.0, &model),
                                (None, false)
                            );
                        },
                    );
                    out.textures_delta.clear();
                    let (focused_rect, _) = state.focus.focused().expect("focused gear menu row rect");
                    let label = crate::bigpicture::qa_state::lookup_explicit_label(
                        state.focus.current,
                        focused_rect,
                    );
                    assert_eq!(
                        label.as_deref(),
                        Some(expected.label.as_str()),
                        "gear root row {step} ({lang:?})"
                    );
                }

                // Manage submenu also records exact localized row labels.
                let manage_rows = build_gear_menu_rows(&model, GearMenuView::Manage);
                state.view = GearMenuView::Manage;
                state.focus.current = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(2.0),
                        ..Default::default()
                    },
                    |ui| {
                        assert_eq!(
                            draw_gear_menu(&mut state, ui, drawer, 1.0, 2.0, 0.0, &model),
                            (None, false)
                        );
                    },
                );
                out.textures_delta.clear();
                let (manage_rect, _) = state.focus.focused().expect("focused manage row rect");
                let manage_label = crate::bigpicture::qa_state::lookup_explicit_label(
                    state.focus.current,
                    manage_rect,
                );
                assert_eq!(
                    manage_label.as_deref(),
                    Some(manage_rows[0].label.as_str()),
                    "gear manage first row ({lang:?})"
                );

                // When QA capture is disabled, lookup returns None.
                crate::bigpicture::qa_state::begin_explicit_labels(false);
                assert_eq!(
                    crate::bigpicture::qa_state::lookup_explicit_label(state.focus.current, manage_rect),
                    None
                );
            });
        }
    }

    #[test]
    fn w97_properties_rail_controls_and_d01_dropdown_emit_exact_qa_focused_labels() {
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let drawer = Rect::from_min_max(viewport.min, pos2(viewport.right(), 719.5));
        let layout = compute_properties_layout(drawer, 1.0);
        let app_id: AppId = 3405340;
        let compat_tool_id = Id::unique(("bp-manage-compat-tool", app_id));
        let reset_compat_id = Id::unique(("bp-manage-reset-compat", app_id));

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                paint::set_reduced_motion_ctx(&ctx, true);

                // Part A: GameManage left rail + Compatibility controls (`bp-manage-compat-tool` & `bp-manage-reset-compat`).
                let mut focus = Focus::default();
                focus.current = Some(GamePropertiesTab::Compatibility.id());
                crate::bigpicture::qa_state::begin_explicit_labels(true);
                let mut out_props = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    },
                    |ui| {
                        focus.begin(ui, None, false);
                        let _ = paint_properties_left_rail(
                            ui,
                            &mut focus,
                            layout,
                            (app_id, "Megabonk"),
                            GamePropertiesTab::Compatibility,
                            &GamePropertiesTab::ALL,
                            false,
                            (1.0, 1.0),
                            RailProfile::OdinWide,
                        );
                        let left = layout.content_rect.left() + 36.0;
                        let width = layout.content_rect.width() - 72.0;
                        let tool_rect = Rect::from_min_size(pos2(left, drawer.top() + 24.0), vec2(width, 64.0));
                        let _ = paint_properties_card_dropdown(
                            ui,
                            &mut focus,
                            compat_tool_id,
                            tool_rect,
                            layout.content_rect,
                            t!("Compatibility tool"),
                            None,
                            "Proton Experimental",
                            1.0,
                        );
                        let _ = paint_launch_preview_section(
                            ui,
                            &mut focus,
                            left,
                            width,
                            tool_rect.bottom() + 12.0,
                            app_id,
                            "Proton Experimental + FEX",
                            Some("Proton 9.0"),
                            true,
                            1.0,
                        );
                        focus.end(&[GamePropertiesTab::Compatibility.id()], GamePropertiesTab::Compatibility.id());
                    },
                );
                out_props.textures_delta.clear();

                let (rail_rect, _) = focus.focused().expect("focused Compatibility rail tab");
                assert_eq!(
                    crate::bigpicture::qa_state::lookup_explicit_label(focus.current, rail_rect).as_deref(),
                    Some(GamePropertiesTab::Compatibility.label()),
                    "Compatibility left-rail tab ({lang:?})"
                );
                let compat_rect = ctx.read_response(compat_tool_id).expect("bp-manage-compat-tool").interact_rect;
                assert_eq!(
                    crate::bigpicture::qa_state::lookup_explicit_label(Some(compat_tool_id), compat_rect).as_deref(),
                    Some(t!("Compatibility tool")),
                    "bp-manage-compat-tool ({lang:?})"
                );
                let reset_rect = ctx.read_response(reset_compat_id).expect("bp-manage-reset-compat").interact_rect;
                assert_eq!(
                    crate::bigpicture::qa_state::lookup_explicit_label(Some(reset_compat_id), reset_rect).as_deref(),
                    Some(t!("Reset compatibility preference")),
                    "bp-manage-reset-compat ({lang:?})"
                );

                // Part B: Compatibility D01 dropdown (trailing Cancel in `options`, `last_is_cancel = true`).
                let compat_opts = [t!("Automatic"), "Proton Experimental", "GE-Proton9-25", t!("Cancel")];
                let mut dd_focus = Focus::default();
                crate::bigpicture::qa_state::begin_explicit_labels(true);
                let mut out_dd = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    },
                    |ui| {
                        dd_focus.begin(ui, None, false);
                        let outcome = paint_properties_d01_dropdown(
                            ui,
                            &mut dd_focus,
                            viewport,
                            drawer,
                            t!("Compatibility tool"),
                            &compat_opts,
                            1,
                            false,
                            true,
                            1.0,
                        );
                        assert!(matches!(outcome, SpDropdownOutcome::Open));
                    },
                );
                out_dd.textures_delta.clear();

                let (dd_focused_rect, _) = dd_focus.focused().expect("focused D01 compat option");
                assert_eq!(
                    crate::bigpicture::qa_state::lookup_explicit_label(dd_focus.current, dd_focused_rect).as_deref(),
                    Some("Proton Experimental"),
                    "focused D01 compat option ({lang:?})"
                );
                for (idx, expected) in compat_opts.iter().enumerate() {
                    let opt_id = properties_dropdown_option_id(t!("Compatibility tool"), idx);
                    let opt_rect = ctx.read_response(opt_id).expect("D01 compat option rect").interact_rect;
                    assert_eq!(
                        crate::bigpicture::qa_state::lookup_explicit_label(Some(opt_id), opt_rect).as_deref(),
                        Some(*expected),
                        "D01 compat option {idx} ({lang:?})"
                    );
                }

                // Part C: Properties D01 dropdown with `append_cancel = true` resolves Cancel row too.
                let res_opts = ["Default", "1920x1080"];
                let cancel_id = properties_dropdown_cancel_id("Maximum game resolution");
                let mut res_focus = Focus::default();
                res_focus.current = Some(cancel_id);
                crate::bigpicture::qa_state::begin_explicit_labels(true);
                let mut out_res = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    },
                    |ui| {
                        res_focus.begin(ui, None, false);
                        let outcome = paint_properties_d01_dropdown(
                            ui,
                            &mut res_focus,
                            viewport,
                            drawer,
                            "Maximum game resolution",
                            &res_opts,
                            0,
                            true,
                            false,
                            1.0,
                        );
                        assert!(matches!(outcome, SpDropdownOutcome::Open));
                    },
                );
                out_res.textures_delta.clear();
                let (cancel_rect, _) = res_focus.focused().expect("focused D01 Cancel row");
                assert_eq!(
                    crate::bigpicture::qa_state::lookup_explicit_label(res_focus.current, cancel_rect).as_deref(),
                    Some(t!("Cancel")),
                    "D01 appended Cancel row ({lang:?})"
                );

                // When QA capture is disabled, lookup returns None.
                crate::bigpicture::qa_state::begin_explicit_labels(false);
                assert_eq!(
                    crate::bigpicture::qa_state::lookup_explicit_label(res_focus.current, cancel_rect),
                    None
                );
            });
        }
    }

    #[test]
    fn w112_compatibility_metadata_summary_preserves_keys_across_visits() {
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let key = "proton-cachyos-11.0-arm64".to_owned();
                let installed = vec![
                    (None, t!("Automatic").to_owned()),
                    (Some(key.clone()), "Proton 11.0 CachyOS (ARM64)".into()),
                ];
                let removed = vec![(None, t!("Automatic").to_owned())];
                let unknown_display = vec![
                    (None, t!("Automatic").to_owned()),
                    (Some(key.clone()), steam_compat_discovered_label(" \u{7}\u{202e} ")),
                ];
                assert_eq!(steam_compat_metadata_summary(Some(&key), &installed), installed[1].1);
                assert_eq!(steam_compat_metadata_summary(Some(&key), &removed), t!("Unavailable"));
                assert_eq!(steam_compat_metadata_summary(Some(&key), &unknown_display), t!("Unavailable"));
                assert_eq!(steam_compat_metadata_summary(None, &removed), t!("Automatic"));
                // Re-enter with the same pin after its tool is available again.
                assert_eq!(steam_compat_metadata_summary(Some(&key), &installed), installed[1].1);
                assert_eq!(installed[1].0.as_deref(), Some(key.as_str()));
                assert_eq!(unknown_display[1].0.as_deref(), Some(key.as_str()));
            });
        }
    }

    #[test]
    fn re8_steam_compatibility_renders_clean_two_row_steam_play_with_display_name() {
        use client::runtime_config::{CompatToolOrigin, DiscoveredTool};
        let tools = vec![
            DiscoveredTool {
                name: "proton-cachyos-11.0-arm64".into(),
                display: "Proton 11.0 CachyOS (ARM64)".into(),
                origin: CompatToolOrigin::CustomCompatTool,
                arm64: true,
            },
            DiscoveredTool {
                name: "GE-Proton11-7-aarch64".into(),
                display: "GE-Proton11-7-aarch64".into(),
                origin: CompatToolOrigin::WineCellar,
                arm64: true,
            },
        ];

        // Human-readable display_name must be resolved (never raw folder slug).
        let resolved = steam_compat_tool_display_summary(
            Some("proton-cachyos-11.0-arm64"),
            Some("Proton Stable"),
            &tools,
        );
        assert_eq!(resolved, "Proton 11.0 CachyOS (ARM64)");
        assert!(!resolved.contains("proton-cachyos-11.0-arm64"));
        assert_eq!(
            steam_compat_tool_display_summary(Some("GE-Proton11-7-aarch64"), None, &tools),
            "GE-Proton11-7-aarch64"
        );
        assert_eq!(
            steam_compat_tool_display_summary(None, Some("Proton Stable"), &tools),
            t!("Automatic")
        );

        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let drawer = Rect::from_min_max(viewport.min, pos2(viewport.right(), 719.5));
        let layout = compute_properties_layout(drawer, 1.0);
        let left = layout.content_rect.left() + 38.0;
        let width = layout.content_rect.width() - 76.0;

        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                // Collapsed, absent, auto and re-entered states retain exactly two rows.
                for (saved, discovered, expected) in [
                    (Some("proton-cachyos-11.0-arm64"), tools.as_slice(), "Proton 11.0 CachyOS (ARM64)"),
                    (Some("proton-cachyos-11.0-arm64"), &[], t!("Unavailable")),
                    (None, &[], t!("Automatic")),
                    (Some("proton-cachyos-11.0-arm64"), tools.as_slice(), "Proton 11.0 CachyOS (ARM64)"),
                ] {
                    let summary = steam_compat_tool_display_summary(saved, Some("Proton Stable"), discovered);
                    assert_eq!(summary, expected);
                    let ctx = egui::Context::default();
                    paint::set_reduced_motion_ctx(&ctx, true);
                    let mut focus = Focus::default();
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
                        |ui| {
                            focus.begin(ui, None, false);
                            let (next_y, outcome) = paint_steam_play_compatibility_rows(
                                ui,
                                &mut focus,
                                layout.content_rect,
                                left,
                                122.0,
                                width,
                                Id::unique("re8-compat-tool"),
                                Id::unique("re8-compat-show-all"),
                                Some(&summary),
                                None,
                                None,
                                false,
                                Some(true),
                                true,
                                58.0,
                                (46.0, 64.0, 36.0, 6.0),
                                1.0,
                            );
                            assert!(next_y > 270.0 && next_y < 320.0, "unexpected 2-row height {next_y}");
                            assert_eq!(outcome, SteamPlayCompatOutcome::default());
                        },
                    );
                    out.textures_delta.clear();
                    let texts = collect_text_strings(&out.shapes);
                    let expected_heading = i18n::steam_loc_or("#Settings_SteamPlay_SteamPlay", "Steam Play");
                    let expected_select = i18n::steam_loc_or("#AppProperties_Compat_SelectTool", "Select compatibility tool");
                    let expected_show_all = i18n::steam_loc_or("#Settings_SteamPlay_ShowAll", t!("Show all compatibility tools"));
                    assert!(texts.iter().any(|s| s == &expected_heading), "missing Steam Play heading: {texts:?}");
                    assert!(texts.iter().any(|s| s == &expected_select), "missing #AppProperties_Compat_SelectTool ({expected_select}): {texts:?}");
                    assert!(texts.iter().any(|s| s == expected), "missing compatibility summary: {texts:?}");
                    assert!(texts.iter().any(|s| s == &expected_show_all), "missing #Settings_SteamPlay_ShowAll ({expected_show_all}): {texts:?}");
                    // Zero raw slug, zero Aurora diagnostic / Launch preview / AURORA_ARM_GUEST_STEAMCLIENT text.
                    for forbidden in [
                        "proton-cachyos-11.0-arm64",
                        t!("Launch preview"),
                        t!("Refresh launch preview without starting"),
                        t!("Compatibility & Runtime"),
                        t!("Detected binary"),
                        t!("Active runtime"),
                        "AURORA_ARM_GUEST_STEAMCLIENT",
                    ] {
                        assert!(
                            texts.iter().all(|s| !s.contains(forbidden)),
                            "SteamGameMode Compatibility must hide `{forbidden}`: {texts:?}"
                        );
                    }
                }
            });
        }
    }
}
