//! Stage 5 QoL — Handheld scene layout, default focus policy, and ergonomics verifier.
//!
//! Enforces handheld usability, minimum hit-target ergonomics, safe default focus
//! anchors, and bounded back-navigation focus restoration across all 24 Big Picture
//! scenes at 1080p@150% (Odin 3, 1280x720 logical) and 800p@100% (1280x800 logical).

#![allow(dead_code)]

use egui::{Id, Rect, Vec2, pos2, vec2};
use std::collections::VecDeque;

/// Minimum height (and minimum width for standard labeled buttons) in logical pixels.
pub(crate) const MIN_BUTTON_HEIGHT_PX: f32 = 44.0;
/// Minimum width and height for icon-only buttons in logical pixels.
pub(crate) const MIN_ICON_BUTTON_PX: f32 = 40.0;
/// Minimum vertical gap between stacked interactive rows in logical pixels.
pub(crate) const MIN_ROW_GAP_PX: f32 = 6.0;
/// Minimum horizontal bezel safe margin from the viewport edges in logical pixels.
pub(crate) const SAFE_HORIZONTAL_MARGIN_PX: f32 = 20.0;
/// Maximum readable line width for prose/descriptions in logical pixels.
pub(crate) const MAX_READABLE_LINE_WIDTH_PX: f32 = 1100.0;
/// Maximum depth for [`FocusBreadcrumbStack`] to bound memory under deep navigation.
pub(crate) const MAX_BREADCRUMB_DEPTH: usize = 16;

/// Target handheld display profile used for ergonomics verification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HandheldViewportProfile {
    pub name: &'static str,
    pub physical_width: u32,
    pub physical_height: u32,
    pub scale_factor: f32,
}

impl HandheldViewportProfile {
    /// Odin 3 handheld profile: 1920x1080 physical at 150% UI scale (1280x720 logical).
    pub(crate) const ODIN3_1080P_150: Self = Self {
        name: "Odin 3 1080p@150%",
        physical_width: 1920,
        physical_height: 1080,
        scale_factor: 1.5,
    };

    /// Standard 16:10 handheld profile: 1280x800 physical at 100% UI scale (1280x800 logical).
    pub(crate) const DECK_800P_100: Self = Self {
        name: "Handheld 800p@100%",
        physical_width: 1280,
        physical_height: 800,
        scale_factor: 1.0,
    };

    /// Logical viewport dimensions in egui points.
    pub(crate) fn logical_size(self) -> Vec2 {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        vec2(
            self.physical_width as f32 / scale,
            self.physical_height as f32 / scale,
        )
    }

    /// Logical viewport rectangle rooted at `(0.0, 0.0)`.
    pub(crate) fn logical_rect(self) -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), self.logical_size())
    }

    /// Safe horizontal content rectangle honoring [`SAFE_HORIZONTAL_MARGIN_PX`] and
    /// clamped to [`MAX_READABLE_LINE_WIDTH_PX`].
    pub(crate) fn safe_readable_rect(self) -> Rect {
        let viewport = self.logical_rect();
        let inner_width = (viewport.width() - 2.0 * SAFE_HORIZONTAL_MARGIN_PX).max(0.0);
        let clamped_width = inner_width.min(MAX_READABLE_LINE_WIDTH_PX);
        let left = viewport.left() + (viewport.width() - clamped_width) * 0.5;
        Rect::from_min_size(pos2(left, viewport.top()), vec2(clamped_width, viewport.height()))
    }
}

/// All 24 Big Picture scenes subject to handheld ergonomics and focus policy checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BigPictureScene {
    Home,
    Library,
    GameDetail,
    LeftSteamMenu,
    RightQam,
    Settings,
    Downloads,
    FriendsChat,
    MediaGallery,
    Store,
    ManageProperties,
    OnScreenKeyboard,
    ConfirmModal,
    FamilyPinModal,
    DynamicCollections,
    InGameOverlayDrawer,
    ExitDownloadConfirm,
    Wishlist,
    LibraryFilterDrawer,
    SettingsKeyboard,
    SettingsGameRecording,
    OverlayTimer,
    DeckyFilePicker,
    DeckyCollectionSyncConfirm,
}

impl BigPictureScene {
    /// Complete ordered list of all 24 Big Picture scenes.
    pub(crate) const ALL: [Self; 24] = [
        Self::Home,
        Self::Library,
        Self::GameDetail,
        Self::LeftSteamMenu,
        Self::RightQam,
        Self::Settings,
        Self::Downloads,
        Self::FriendsChat,
        Self::MediaGallery,
        Self::Store,
        Self::ManageProperties,
        Self::OnScreenKeyboard,
        Self::ConfirmModal,
        Self::FamilyPinModal,
        Self::DynamicCollections,
        Self::InGameOverlayDrawer,
        Self::ExitDownloadConfirm,
        Self::Wishlist,
        Self::LibraryFilterDrawer,
        Self::SettingsKeyboard,
        Self::SettingsGameRecording,
        Self::OverlayTimer,
        Self::DeckyFilePicker,
        Self::DeckyCollectionSyncConfirm,
    ];

    /// Stable canonical identifier for diagnostics and deterministic `egui::Id` derivation.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Library => "library",
            Self::GameDetail => "game_detail",
            Self::LeftSteamMenu => "left_steam_menu",
            Self::RightQam => "right_qam",
            Self::Settings => "settings",
            Self::Downloads => "downloads",
            Self::FriendsChat => "friends_chat",
            Self::MediaGallery => "media_gallery",
            Self::Store => "store",
            Self::ManageProperties => "manage_properties",
            Self::OnScreenKeyboard => "on_screen_keyboard",
            Self::ConfirmModal => "confirm_modal",
            Self::FamilyPinModal => "family_pin_modal",
            Self::DynamicCollections => "dynamic_collections",
            Self::InGameOverlayDrawer => "in_game_overlay_drawer",
            Self::ExitDownloadConfirm => "exit_download_confirm",
            Self::Wishlist => "wishlist",
            Self::LibraryFilterDrawer => "library_filter_drawer",
            Self::SettingsKeyboard => "settings_keyboard",
            Self::SettingsGameRecording => "settings_game_recording",
            Self::OverlayTimer => "overlay_timer",
            Self::DeckyFilePicker => "decky_file_picker",
            Self::DeckyCollectionSyncConfirm => "decky_collection_sync_confirm",
        }
    }

    /// Returns `true` if this scene renders as an overlay drawer, keyboard, or modal.
    pub(crate) const fn is_overlay(self) -> bool {
        matches!(
            self,
            Self::LeftSteamMenu
                | Self::RightQam
                | Self::OnScreenKeyboard
                | Self::ConfirmModal
                | Self::FamilyPinModal
                | Self::InGameOverlayDrawer
                | Self::ExitDownloadConfirm
                | Self::LibraryFilterDrawer
                | Self::OverlayTimer
                | Self::DeckyFilePicker
                | Self::DeckyCollectionSyncConfirm
        )
    }

    /// Returns `true` for confirmation modals and gated pickers that MUST enforce Cancel-first default focus.
    pub(crate) const fn is_confirm_modal(self) -> bool {
        matches!(
            self,
            Self::ConfirmModal
                | Self::ExitDownloadConfirm
                | Self::DeckyFilePicker
                | Self::DeckyCollectionSyncConfirm
        )
    }

    /// Minimum interactive control height (in logical px) enforced for `self`.
    pub(crate) const fn min_hit_target_px(self) -> f32 {
        match self {
            Self::FamilyPinModal => 48.0,
            _ => MIN_BUTTON_HEIGHT_PX,
        }
    }

    /// Derive a deterministic `egui::Id` for a `(scene, anchor)` pair.
    pub(crate) fn focus_id(self, anchor: FocusAnchor) -> Id {
        Id::unique(("bp_qol_focus", self.as_str(), anchor.as_str()))
    }
}

/// Ergonomic violation detected during handheld layout auditing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ErgonomicViolation {
    /// Either the control rectangle or viewport rectangle contains NaN/infinite or negative size.
    NonFiniteRect,
    /// Interactive hit target is smaller than the handheld minimum threshold.
    UndersizedHitTarget {
        width: f32,
        height: f32,
        min_width: f32,
        min_height: f32,
        is_icon_only: bool,
    },
    /// Control extends outside the visible viewport bounds on one or more edges.
    OffScreenOrClipped {
        left_overflow: f32,
        right_overflow: f32,
        top_overflow: f32,
        bottom_overflow: f32,
    },
    /// Control sits inside the viewport but closer than [`SAFE_HORIZONTAL_MARGIN_PX`] to a bezel edge.
    InsufficientBezelMargin {
        left_margin: f32,
        right_margin: f32,
        min_margin: f32,
    },
    /// Vertical spacing between consecutive interactive rows is below [`MIN_ROW_GAP_PX`].
    InsufficientRowGap {
        gap: f32,
        min_gap: f32,
    },
    /// Readable text/content container exceeds [`MAX_READABLE_LINE_WIDTH_PX`].
    ExcessiveLineWidth {
        width: f32,
        max_width: f32,
    },
}

fn rect_is_finite(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
}

/// Audit an interactive control's rectangle against a logical viewport for handheld ergonomics.
///
/// Detects:
/// - Non-finite or inverted rectangles
/// - Undersized hit targets (`< 40x40` for icon-only buttons, `< 44x44` for standard controls)
/// - Clipped or off-screen controls extending beyond `viewport`
/// - Insufficient horizontal bezel margins (`< 20px` from left/right viewport edges)
pub(crate) fn audit_control_rect(
    rect: Rect,
    viewport: Rect,
    is_icon_only: bool,
) -> Vec<ErgonomicViolation> {
    let mut violations = Vec::new();

    if !rect_is_finite(rect)
        || !rect_is_finite(viewport)
        || rect.width() < 0.0
        || rect.height() < 0.0
        || viewport.width() <= 0.0
        || viewport.height() <= 0.0
    {
        violations.push(ErgonomicViolation::NonFiniteRect);
        return violations;
    }

    let (min_width, min_height) = if is_icon_only {
        (MIN_ICON_BUTTON_PX, MIN_ICON_BUTTON_PX)
    } else {
        (MIN_BUTTON_HEIGHT_PX, MIN_BUTTON_HEIGHT_PX)
    };

    if rect.width() < min_width || rect.height() < min_height {
        violations.push(ErgonomicViolation::UndersizedHitTarget {
            width: rect.width(),
            height: rect.height(),
            min_width,
            min_height,
            is_icon_only,
        });
    }

    let left_overflow = (viewport.left() - rect.left()).max(0.0);
    let right_overflow = (rect.right() - viewport.right()).max(0.0);
    let top_overflow = (viewport.top() - rect.top()).max(0.0);
    let bottom_overflow = (rect.bottom() - viewport.bottom()).max(0.0);

    if left_overflow > 0.0 || right_overflow > 0.0 || top_overflow > 0.0 || bottom_overflow > 0.0 {
        violations.push(ErgonomicViolation::OffScreenOrClipped {
            left_overflow,
            right_overflow,
            top_overflow,
            bottom_overflow,
        });
    }

    let left_margin = rect.left() - viewport.left();
    let right_margin = viewport.right() - rect.right();
    let left_bezel_violation = left_margin >= 0.0 && left_margin < SAFE_HORIZONTAL_MARGIN_PX;
    let right_bezel_violation = right_margin >= 0.0 && right_margin < SAFE_HORIZONTAL_MARGIN_PX;

    if left_bezel_violation || right_bezel_violation {
        violations.push(ErgonomicViolation::InsufficientBezelMargin {
            left_margin,
            right_margin,
            min_margin: SAFE_HORIZONTAL_MARGIN_PX,
        });
    }

    violations
}

/// Audit vertical spacing between two consecutive stacked rows (`upper` above `lower`).
pub(crate) fn audit_row_gap(upper: Rect, lower: Rect) -> Option<ErgonomicViolation> {
    if !rect_is_finite(upper) || !rect_is_finite(lower) {
        return Some(ErgonomicViolation::NonFiniteRect);
    }
    let gap = lower.top() - upper.bottom();
    if gap < MIN_ROW_GAP_PX {
        Some(ErgonomicViolation::InsufficientRowGap {
            gap,
            min_gap: MIN_ROW_GAP_PX,
        })
    } else {
        None
    }
}

/// Audit a prose/description block width against [`MAX_READABLE_LINE_WIDTH_PX`].
pub(crate) fn audit_readable_line_width(rect: Rect) -> Option<ErgonomicViolation> {
    if !rect_is_finite(rect) || rect.width() < 0.0 {
        return Some(ErgonomicViolation::NonFiniteRect);
    }
    if rect.width() > MAX_READABLE_LINE_WIDTH_PX {
        Some(ErgonomicViolation::ExcessiveLineWidth {
            width: rect.width(),
            max_width: MAX_READABLE_LINE_WIDTH_PX,
        })
    } else {
        None
    }
}

/// Audit a batch of `(rect, is_icon_only)` controls within a viewport.
/// Returns `(control_index, violation)` pairs in deterministic order.
pub(crate) fn audit_controls_batch(
    viewport: Rect,
    controls: &[(Rect, bool)],
) -> Vec<(usize, ErgonomicViolation)> {
    let mut out = Vec::new();
    for (idx, &(rect, is_icon_only)) in controls.iter().enumerate() {
        for violation in audit_control_rect(rect, viewport, is_icon_only) {
            out.push((idx, violation));
        }
    }
    out
}

/// Audit a scene's interactive controls against its handheld viewport profile and
/// scene-specific minimum hit-target floor (`>= 44px`, or `>= 48px` for PIN keypad cells).
pub(crate) fn audit_scene_controls(
    scene: BigPictureScene,
    profile: HandheldViewportProfile,
    controls: &[(Rect, bool)],
) -> Vec<(usize, ErgonomicViolation)> {
    let viewport = profile.logical_rect();
    let scene_min = scene.min_hit_target_px();
    let mut out = Vec::new();
    for (idx, &(rect, is_icon_only)) in controls.iter().enumerate() {
        let mut violations = audit_control_rect(rect, viewport, is_icon_only);
        if !is_icon_only
            && rect_is_finite(rect)
            && rect.width() >= 0.0
            && rect.height() >= 0.0
            && scene_min > MIN_BUTTON_HEIGHT_PX
            && (rect.width() < scene_min || rect.height() < scene_min)
            && !violations
                .iter()
                .any(|v| matches!(v, ErgonomicViolation::UndersizedHitTarget { .. }))
        {
            violations.push(ErgonomicViolation::UndersizedHitTarget {
                width: rect.width(),
                height: rect.height(),
                min_width: scene_min,
                min_height: scene_min,
                is_icon_only: false,
            });
        }
        for violation in violations {
            out.push((idx, violation));
        }
    }
    out
}

/// Safe default focus anchor for each Big Picture scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FocusAnchor {
    /// Home: first card in the Recent Games shelf.
    FirstRecentCard,
    /// Library: first visible game tile in the active grid.
    FirstLibraryTile,
    /// GameDetail: primary Play / Install / Resume / Update action.
    PrimaryPlayOrInstall,
    /// LeftSteamMenu: first navigation row in the left Steam drawer.
    SteamMenuFirstItem,
    /// RightQam: first interactive control in the active QAM tab.
    QamActiveTabFirstControl,
    /// Settings: currently active category row in the left rail.
    ActiveCategoryRow,
    /// Downloads: active download card or top queued item.
    ActiveDownloadItem,
    /// FriendsChat: active friend or chat conversation row.
    ActiveFriendOrChatRow,
    /// MediaGallery: first media/screenshot thumbnail.
    FirstMediaThumbnail,
    /// Store: featured spotlight / hero item.
    StoreFeaturedHero,
    /// ManageProperties: first non-destructive tab in Game Properties.
    PropertiesFirstTab,
    /// OnScreenKeyboard: home/center key on the active layout plane.
    OskHomeKey,
    /// ConfirmModal / ExitDownloadConfirm: ALWAYS the safe Cancel / Stay option, never destructive confirm.
    ModalCancelSafe,
    /// FamilyPinModal: first numeric keypad cell (non-destructive entry; B/Esc always cancels).
    PinKeypadFirstDigit,
    /// DynamicCollections: first read-only dynamic collection row in Library Collections.
    DynamicCollectionFirstRow,
    /// InGameOverlayDrawer: safe Resume Game action at the top of the in-game drawer.
    OverlayDrawerResumeGame,
    /// Wishlist: first wishlist item row or filter bar (never Remove from wishlist).
    WishlistFirstItem,
    /// LibraryFilterDrawer: first non-destructive filter toggle in the Filter & Sort drawer.
    LibraryFilterFirstOption,
    /// SettingsKeyboard: first interactive keyboard preference control.
    SettingsKeyboardFirstControl,
    /// SettingsGameRecording: first interactive Game Recording setting control.
    SettingsRecordingFirstControl,
    /// OverlayTimer: non-destructive Start/Pause timer control in Timer & Clock overlay.
    OverlayTimerPrimaryControl,
}

impl FocusAnchor {
    /// Stable identifier for deterministic `egui::Id` derivation.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::FirstRecentCard => "first_recent_card",
            Self::FirstLibraryTile => "first_library_tile",
            Self::PrimaryPlayOrInstall => "primary_play_or_install",
            Self::SteamMenuFirstItem => "steam_menu_first_item",
            Self::QamActiveTabFirstControl => "qam_active_tab_first_control",
            Self::ActiveCategoryRow => "active_category_row",
            Self::ActiveDownloadItem => "active_download_item",
            Self::ActiveFriendOrChatRow => "active_friend_or_chat_row",
            Self::FirstMediaThumbnail => "first_media_thumbnail",
            Self::StoreFeaturedHero => "store_featured_hero",
            Self::PropertiesFirstTab => "properties_first_tab",
            Self::OskHomeKey => "osk_home_key",
            Self::ModalCancelSafe => "modal_cancel_safe",
            Self::PinKeypadFirstDigit => "pin_keypad_first_digit",
            Self::DynamicCollectionFirstRow => "dynamic_collection_first_row",
            Self::OverlayDrawerResumeGame => "overlay_drawer_resume_game",
            Self::WishlistFirstItem => "wishlist_first_item",
            Self::LibraryFilterFirstOption => "library_filter_first_option",
            Self::SettingsKeyboardFirstControl => "settings_keyboard_first_control",
            Self::SettingsRecordingFirstControl => "settings_recording_first_control",
            Self::OverlayTimerPrimaryControl => "overlay_timer_primary_control",
        }
    }

    /// Returns `true` if this anchor is guaranteed non-destructive.
    pub(crate) const fn is_safe_non_destructive(self) -> bool {
        // Every defined FocusAnchor is explicitly non-destructive by design.
        true
    }
}

/// Categories of confirmation dialogs audited for the Cancel-first safety invariant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ConfirmDialogKind {
    UninstallGame,
    DeleteScreenshot,
    ClearDownloadCache,
    CancelActiveDownload,
    RemoveNonSteamShortcut,
    FactoryResetSettings,
    SignOutAccount,
    ShutdownOrRestart,
    ExitBigPicture,
    ExitWithActiveDownloads,
    DeckyLocalCollectionSync,
    DeckyBackendManagementAction,
    ExportTrimmedClip,
    DiscardOrStopRecording,
    GenericDestructive,
}

impl ConfirmDialogKind {
    /// Complete list of confirmation dialog kinds.
    pub(crate) const ALL: [Self; 15] = [
        Self::UninstallGame,
        Self::DeleteScreenshot,
        Self::ClearDownloadCache,
        Self::CancelActiveDownload,
        Self::RemoveNonSteamShortcut,
        Self::FactoryResetSettings,
        Self::SignOutAccount,
        Self::ShutdownOrRestart,
        Self::ExitBigPicture,
        Self::ExitWithActiveDownloads,
        Self::DeckyLocalCollectionSync,
        Self::DeckyBackendManagementAction,
        Self::ExportTrimmedClip,
        Self::DiscardOrStopRecording,
        Self::GenericDestructive,
    ];
}

/// Maps every [`BigPictureScene`] to its exact safe default focus anchor and `egui::Id`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DefaultFocusPolicy;

impl DefaultFocusPolicy {
    /// Return the exact safe default [`FocusAnchor`] for `scene`.
    pub(crate) const fn default_anchor(scene: BigPictureScene) -> FocusAnchor {
        match scene {
            BigPictureScene::Home => FocusAnchor::FirstRecentCard,
            BigPictureScene::Library => FocusAnchor::FirstLibraryTile,
            BigPictureScene::GameDetail => FocusAnchor::PrimaryPlayOrInstall,
            BigPictureScene::LeftSteamMenu => FocusAnchor::SteamMenuFirstItem,
            BigPictureScene::RightQam => FocusAnchor::QamActiveTabFirstControl,
            BigPictureScene::Settings => FocusAnchor::ActiveCategoryRow,
            BigPictureScene::Downloads => FocusAnchor::ActiveDownloadItem,
            BigPictureScene::FriendsChat => FocusAnchor::ActiveFriendOrChatRow,
            BigPictureScene::MediaGallery => FocusAnchor::FirstMediaThumbnail,
            BigPictureScene::Store => FocusAnchor::StoreFeaturedHero,
            BigPictureScene::ManageProperties => FocusAnchor::PropertiesFirstTab,
            BigPictureScene::OnScreenKeyboard => FocusAnchor::OskHomeKey,
            BigPictureScene::ConfirmModal => FocusAnchor::ModalCancelSafe,
            BigPictureScene::FamilyPinModal => FocusAnchor::PinKeypadFirstDigit,
            BigPictureScene::DynamicCollections => FocusAnchor::DynamicCollectionFirstRow,
            BigPictureScene::InGameOverlayDrawer => FocusAnchor::OverlayDrawerResumeGame,
            BigPictureScene::ExitDownloadConfirm => FocusAnchor::ModalCancelSafe,
            BigPictureScene::Wishlist => FocusAnchor::WishlistFirstItem,
            BigPictureScene::LibraryFilterDrawer => FocusAnchor::LibraryFilterFirstOption,
            BigPictureScene::SettingsKeyboard => FocusAnchor::SettingsKeyboardFirstControl,
            BigPictureScene::SettingsGameRecording => FocusAnchor::SettingsRecordingFirstControl,
            BigPictureScene::OverlayTimer => FocusAnchor::OverlayTimerPrimaryControl,
            BigPictureScene::DeckyFilePicker => FocusAnchor::ModalCancelSafe,
            BigPictureScene::DeckyCollectionSyncConfirm => FocusAnchor::ModalCancelSafe,
        }
    }

    /// Return the safe default anchor for any confirmation dialog kind.
    ///
    /// Invariant: ALWAYS [`FocusAnchor::ModalCancelSafe`], NEVER the destructive confirm action.
    pub(crate) const fn confirm_modal_anchor(_kind: ConfirmDialogKind) -> FocusAnchor {
        FocusAnchor::ModalCancelSafe
    }

    /// Return the deterministic default `egui::Id` for `scene`.
    pub(crate) fn default_focus_id(scene: BigPictureScene) -> Id {
        scene.focus_id(Self::default_anchor(scene))
    }

    /// Resolve an initial focus target for `scene`, preferring `candidate` only if it is
    /// still valid AND the scene is not `ConfirmModal`.
    ///
    /// For [`BigPictureScene::ConfirmModal`], this unconditionally returns the Cancel-safe
    /// default ID so accidental A/Enter presses never trigger destructive actions.
    pub(crate) fn resolve_focus_id<F>(
        scene: BigPictureScene,
        candidate: Option<Id>,
        is_alive: F,
    ) -> Id
    where
        F: Fn(Id) -> bool,
    {
        if scene.is_confirm_modal() {
            return Self::default_focus_id(scene);
        }
        if let Some(id) = candidate {
            if is_alive(id) {
                return id;
            }
        }
        Self::default_focus_id(scene)
    }
}

/// A single saved focus and scroll snapshot pushed before descending into a child scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FocusBreadcrumb {
    pub scene: BigPictureScene,
    pub focus_id: Id,
    pub scroll_offset: f32,
}

/// Result returned when popping a breadcrumb on B/Esc Back navigation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RestoredFocus {
    pub scene: BigPictureScene,
    pub focus_id: Id,
    pub scroll_offset: f32,
    /// `true` when the saved `focus_id` was stale (or overridden for modal safety)
    /// and [`DefaultFocusPolicy`] was used as fallback.
    pub used_fallback: bool,
}

/// Bounded LIFO stack (max depth [`MAX_BREADCRUMB_DEPTH`] = 16) that records
/// `(scene, focus_id, scroll_offset)` when descending into a sub-screen, drawer,
/// or modal, and restores exact prior focus & scroll offset on B/Esc Back.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FocusBreadcrumbStack {
    entries: VecDeque<FocusBreadcrumb>,
}

impl FocusBreadcrumbStack {
    /// Create an empty breadcrumb stack.
    pub(crate) fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(MAX_BREADCRUMB_DEPTH),
        }
    }

    /// Maximum number of entries retained before evicting the oldest breadcrumb.
    pub(crate) const fn max_depth() -> usize {
        MAX_BREADCRUMB_DEPTH
    }

    /// Current number of saved breadcrumbs.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the stack has no saved breadcrumbs.
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Inspect the top breadcrumb without popping it.
    pub(crate) fn peek(&self) -> Option<&FocusBreadcrumb> {
        self.entries.back()
    }

    /// Clear all saved breadcrumbs (e.g., on account switch or leaving Big Picture).
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    /// Push `(scene, focus_id, scroll_offset)` before descending into a sub-screen/modal/drawer.
    ///
    /// - Non-finite or negative `scroll_offset` values are sanitized to `0.0`.
    /// - If the stack is already at [`MAX_BREADCRUMB_DEPTH`], the oldest entry is evicted
    ///   so the most recent navigation trail is preserved without unbounded growth.
    pub(crate) fn push(&mut self, scene: BigPictureScene, focus_id: Id, scroll_offset: f32) {
        let sanitized_scroll = if scroll_offset.is_finite() && scroll_offset > 0.0 {
            scroll_offset
        } else {
            0.0
        };
        if self.entries.len() >= MAX_BREADCRUMB_DEPTH {
            self.entries.pop_front();
        }
        self.entries.push_back(FocusBreadcrumb {
            scene,
            focus_id,
            scroll_offset: sanitized_scroll,
        });
    }

    /// Pop the top breadcrumb without stale-ID validation.
    pub(crate) fn pop_raw(&mut self) -> Option<FocusBreadcrumb> {
        self.entries.pop_back()
    }

    /// Pop the top breadcrumb on B/Esc Back and validate its saved `focus_id`.
    ///
    /// - If `is_id_valid(scene, focus_id)` returns `true` (and `scene != ConfirmModal`),
    ///   restores the exact prior `focus_id` and `scroll_offset` (`used_fallback = false`).
    /// - If the saved `focus_id` is stale (e.g., item removed/filtered out) or `scene`
    ///   is `ConfirmModal`, falls back to [`DefaultFocusPolicy::default_focus_id`] and
    ///   resets `scroll_offset` to `0.0` (`used_fallback = true`).
    pub(crate) fn pop_restored<F>(&mut self, is_id_valid: F) -> Option<RestoredFocus>
    where
        F: Fn(BigPictureScene, Id) -> bool,
    {
        let entry = self.entries.pop_back()?;
        if !entry.scene.is_confirm_modal() && is_id_valid(entry.scene, entry.focus_id)
        {
            Some(RestoredFocus {
                scene: entry.scene,
                focus_id: entry.focus_id,
                scroll_offset: entry.scroll_offset,
                used_fallback: false,
            })
        } else {
            Some(RestoredFocus {
                scene: entry.scene,
                focus_id: DefaultFocusPolicy::default_focus_id(entry.scene),
                scroll_offset: 0.0,
                used_fallback: true,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn handheld_constants_and_profiles_match_spec() {
        assert_eq!(MIN_BUTTON_HEIGHT_PX, 44.0);
        assert_eq!(MIN_ICON_BUTTON_PX, 40.0);
        assert_eq!(MIN_ROW_GAP_PX, 6.0);
        assert_eq!(SAFE_HORIZONTAL_MARGIN_PX, 20.0);
        assert_eq!(MAX_READABLE_LINE_WIDTH_PX, 1100.0);
        assert_eq!(MAX_BREADCRUMB_DEPTH, 16);

        let odin = HandheldViewportProfile::ODIN3_1080P_150.logical_rect();
        assert_eq!(odin.width(), 1280.0);
        assert_eq!(odin.height(), 720.0);

        let deck = HandheldViewportProfile::DECK_800P_100.logical_rect();
        assert_eq!(deck.width(), 1280.0);
        assert_eq!(deck.height(), 800.0);

        let readable = HandheldViewportProfile::ODIN3_1080P_150.safe_readable_rect();
        assert!(readable.width() <= MAX_READABLE_LINE_WIDTH_PX);
        assert!(readable.left() >= SAFE_HORIZONTAL_MARGIN_PX);
        assert!(odin.right() - readable.right() >= SAFE_HORIZONTAL_MARGIN_PX);
    }

    #[test]
    fn all_24_scenes_have_unique_ids_and_safe_default_anchors() {
        assert_eq!(BigPictureScene::ALL.len(), 24);

        let mut names = HashSet::new();
        let mut focus_ids = HashSet::new();
        for scene in BigPictureScene::ALL {
            assert!(names.insert(scene.as_str()), "duplicate scene name: {}", scene.as_str());
            let anchor = DefaultFocusPolicy::default_anchor(scene);
            assert!(anchor.is_safe_non_destructive());
            assert!(
                focus_ids.insert(DefaultFocusPolicy::default_focus_id(scene)),
                "duplicate default focus id for scene {:?}",
                scene
            );
        }

        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::Home),
            FocusAnchor::FirstRecentCard
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::GameDetail),
            FocusAnchor::PrimaryPlayOrInstall
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::Settings),
            FocusAnchor::ActiveCategoryRow
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::ConfirmModal),
            FocusAnchor::ModalCancelSafe
        );
    }

    #[test]
    fn audit_control_rect_passes_compliant_controls_on_odin3_and_800p() {
        for profile in [
            HandheldViewportProfile::ODIN3_1080P_150,
            HandheldViewportProfile::DECK_800P_100,
        ] {
            let viewport = profile.logical_rect();
            let standard_btn = Rect::from_min_size(pos2(24.0, 120.0), vec2(260.0, 44.0));
            assert!(audit_control_rect(standard_btn, viewport, false).is_empty());

            let icon_btn = Rect::from_min_size(
                pos2(viewport.right() - 20.0 - 40.0, 20.0),
                vec2(40.0, 40.0),
            );
            assert!(audit_control_rect(icon_btn, viewport, true).is_empty());
        }
    }

    #[test]
    fn audit_control_rect_detects_undersized_targets() {
        let viewport = HandheldViewportProfile::ODIN3_1080P_150.logical_rect();

        let short_button = Rect::from_min_size(pos2(40.0, 100.0), vec2(200.0, 36.0));
        let violations = audit_control_rect(short_button, viewport, false);
        assert_eq!(
            violations,
            vec![ErgonomicViolation::UndersizedHitTarget {
                width: 200.0,
                height: 36.0,
                min_width: MIN_BUTTON_HEIGHT_PX,
                min_height: MIN_BUTTON_HEIGHT_PX,
                is_icon_only: false,
            }]
        );

        let tiny_icon = Rect::from_min_size(pos2(40.0, 100.0), vec2(32.0, 40.0));
        let icon_violations = audit_control_rect(tiny_icon, viewport, true);
        assert_eq!(
            icon_violations,
            vec![ErgonomicViolation::UndersizedHitTarget {
                width: 32.0,
                height: 40.0,
                min_width: MIN_ICON_BUTTON_PX,
                min_height: MIN_ICON_BUTTON_PX,
                is_icon_only: true,
            }]
        );
    }

    #[test]
    fn audit_control_rect_detects_clipped_offscreen_and_bezel_margins() {
        let viewport = HandheldViewportProfile::ODIN3_1080P_150.logical_rect();

        // Clipped past right and bottom edges.
        let clipped = Rect::from_min_size(pos2(1200.0, 700.0), vec2(120.0, 48.0));
        let clipped_violations = audit_control_rect(clipped, viewport, false);
        assert!(clipped_violations.iter().any(|v| matches!(
            v,
            ErgonomicViolation::OffScreenOrClipped {
                left_overflow,
                right_overflow,
                top_overflow,
                bottom_overflow,
            } if *left_overflow == 0.0
                && (*right_overflow - 40.0).abs() < 0.001
                && *top_overflow == 0.0
                && (*bottom_overflow - 28.0).abs() < 0.001
        )));

        // Inside viewport but violates left bezel safe margin (< 20px).
        let tight_left = Rect::from_min_size(pos2(8.0, 100.0), vec2(220.0, 48.0));
        let bezel_violations = audit_control_rect(tight_left, viewport, false);
        assert_eq!(
            bezel_violations,
            vec![ErgonomicViolation::InsufficientBezelMargin {
                left_margin: 8.0,
                right_margin: 1052.0,
                min_margin: SAFE_HORIZONTAL_MARGIN_PX,
            }]
        );

        // Non-finite rect rejected cleanly.
        let nan_rect = Rect::from_min_size(pos2(f32::NAN, 10.0), vec2(100.0, 48.0));
        assert_eq!(
            audit_control_rect(nan_rect, viewport, false),
            vec![ErgonomicViolation::NonFiniteRect]
        );
    }

    #[test]
    fn row_gap_and_readable_line_width_audits_enforce_thresholds() {
        let row1 = Rect::from_min_size(pos2(24.0, 100.0), vec2(400.0, 48.0));
        let row2_ok = Rect::from_min_size(pos2(24.0, 154.0), vec2(400.0, 48.0));
        let row2_tight = Rect::from_min_size(pos2(24.0, 151.0), vec2(400.0, 48.0));

        assert!(audit_row_gap(row1, row2_ok).is_none());
        assert_eq!(
            audit_row_gap(row1, row2_tight),
            Some(ErgonomicViolation::InsufficientRowGap {
                gap: 3.0,
                min_gap: MIN_ROW_GAP_PX,
            })
        );

        let prose_ok = Rect::from_min_size(pos2(40.0, 200.0), vec2(1100.0, 120.0));
        let prose_wide = Rect::from_min_size(pos2(40.0, 200.0), vec2(1180.0, 120.0));
        assert!(audit_readable_line_width(prose_ok).is_none());
        assert_eq!(
            audit_readable_line_width(prose_wide),
            Some(ErgonomicViolation::ExcessiveLineWidth {
                width: 1180.0,
                max_width: MAX_READABLE_LINE_WIDTH_PX,
            })
        );
    }

    #[test]
    fn confirm_modal_always_defaults_to_safe_cancel_across_destructive_dialogs() {
        let cancel_id = DefaultFocusPolicy::default_focus_id(BigPictureScene::ConfirmModal);
        let destructive_id = Id::unique("destructive_confirm_button");

        for kind in ConfirmDialogKind::ALL {
            assert_eq!(
                DefaultFocusPolicy::confirm_modal_anchor(kind),
                FocusAnchor::ModalCancelSafe,
                "dialog {:?} must default to Cancel/safe option",
                kind
            );
        }

        // Even if a caller passes a live destructive confirm ID as candidate,
        // ConfirmModal MUST override it to ModalCancelSafe.
        let resolved = DefaultFocusPolicy::resolve_focus_id(
            BigPictureScene::ConfirmModal,
            Some(destructive_id),
            |_| true,
        );
        assert_eq!(resolved, cancel_id);
        assert_ne!(resolved, destructive_id);
    }

    #[test]
    fn nested_breadcrumb_push_pop_restores_exact_focus_and_scroll() {
        let mut stack = FocusBreadcrumbStack::new();
        assert!(stack.is_empty());

        let home_card = Id::unique(("home_recent", 42u32));
        let lib_tile = Id::unique(("lib_tile", 730u32));
        let detail_manage = Id::unique(("detail_btn", "manage"));
        let props_uninstall = Id::unique(("props_row", "uninstall"));

        stack.push(BigPictureScene::Home, home_card, 120.0);
        stack.push(BigPictureScene::Library, lib_tile, 640.5);
        stack.push(BigPictureScene::GameDetail, detail_manage, 48.0);
        stack.push(BigPictureScene::ManageProperties, props_uninstall, 180.25);

        assert_eq!(stack.len(), 4);

        let r1 = stack.pop_restored(|_, _| true).expect("ManageProperties");
        assert_eq!(
            r1,
            RestoredFocus {
                scene: BigPictureScene::ManageProperties,
                focus_id: props_uninstall,
                scroll_offset: 180.25,
                used_fallback: false,
            }
        );

        let r2 = stack.pop_restored(|_, _| true).expect("GameDetail");
        assert_eq!(
            r2,
            RestoredFocus {
                scene: BigPictureScene::GameDetail,
                focus_id: detail_manage,
                scroll_offset: 48.0,
                used_fallback: false,
            }
        );

        let r3 = stack.pop_restored(|_, _| true).expect("Library");
        assert_eq!(
            r3,
            RestoredFocus {
                scene: BigPictureScene::Library,
                focus_id: lib_tile,
                scroll_offset: 640.5,
                used_fallback: false,
            }
        );

        let r4 = stack.pop_restored(|_, _| true).expect("Home");
        assert_eq!(
            r4,
            RestoredFocus {
                scene: BigPictureScene::Home,
                focus_id: home_card,
                scroll_offset: 120.0,
                used_fallback: false,
            }
        );

        assert!(stack.pop_restored(|_, _| true).is_none());
        assert!(stack.is_empty());
    }

    #[test]
    fn stale_focus_id_falls_back_to_default_focus_policy() {
        let mut stack = FocusBreadcrumbStack::new();
        let removed_download = Id::unique(("download_row", 999u32));
        let live_game_tile = Id::unique(("lib_tile", 570u32));

        stack.push(BigPictureScene::Library, live_game_tile, 300.0);
        stack.push(BigPictureScene::Downloads, removed_download, 95.0);

        // Downloads item was removed while user was in a sub-screen.
        let popped_downloads = stack
            .pop_restored(|scene, id| scene == BigPictureScene::Library && id == live_game_tile)
            .expect("Downloads breadcrumb");
        assert_eq!(popped_downloads.scene, BigPictureScene::Downloads);
        assert_eq!(
            popped_downloads.focus_id,
            DefaultFocusPolicy::default_focus_id(BigPictureScene::Downloads)
        );
        assert_eq!(popped_downloads.scroll_offset, 0.0);
        assert!(popped_downloads.used_fallback);

        // Library tile is still alive, so exact focus and scroll offset restore.
        let popped_library = stack
            .pop_restored(|scene, id| scene == BigPictureScene::Library && id == live_game_tile)
            .expect("Library breadcrumb");
        assert_eq!(popped_library.scene, BigPictureScene::Library);
        assert_eq!(popped_library.focus_id, live_game_tile);
        assert_eq!(popped_library.scroll_offset, 300.0);
        assert!(!popped_library.used_fallback);
    }

    #[test]
    fn breadcrumb_stack_enforces_bounded_depth_16_and_sanitizes_scroll() {
        let mut stack = FocusBreadcrumbStack::new();

        let non_modal_scenes: Vec<BigPictureScene> = BigPictureScene::ALL
            .iter()
            .copied()
            .filter(|s| !s.is_confirm_modal())
            .collect();
        for i in 0..25usize {
            let scene = non_modal_scenes[i % non_modal_scenes.len()];
            let scroll = if i == 24 { f32::NAN } else if i == 23 { -50.0 } else { i as f32 * 10.0 };
            stack.push(scene, Id::unique(("depth_item", i)), scroll);
            assert!(stack.len() <= MAX_BREADCRUMB_DEPTH);
        }

        assert_eq!(stack.len(), MAX_BREADCRUMB_DEPTH);

        // Topmost entry (i = 24) had NaN scroll -> sanitized to 0.0.
        let top = stack.pop_restored(|_, _| true).expect("top entry");
        assert_eq!(top.focus_id, Id::unique(("depth_item", 24usize)));
        assert_eq!(top.scroll_offset, 0.0);

        // Next entry (i = 23) had negative scroll -> sanitized to 0.0.
        let second = stack.pop_restored(|_, _| true).expect("second entry");
        assert_eq!(second.focus_id, Id::unique(("depth_item", 23usize)));
        assert_eq!(second.scroll_offset, 0.0);

        // Remaining 14 entries should be 22 down to 9 (0..9 were evicted).
        let mut popped_count = 2;
        let mut expected_idx = 22usize;
        while let Some(entry) = stack.pop_restored(|_, _| true) {
            assert_eq!(entry.focus_id, Id::unique(("depth_item", expected_idx)));
            assert_eq!(entry.scroll_offset, expected_idx as f32 * 10.0);
            popped_count += 1;
            expected_idx = expected_idx.saturating_sub(1);
        }
        assert_eq!(popped_count, MAX_BREADCRUMB_DEPTH);
        assert!(stack.is_empty());
    }

    #[test]
    fn wave22_scenes_enforce_hit_targets_and_cancel_default_focus() {
        // 1. ExitDownloadConfirm unconditionally forces ModalCancelSafe ("Stay in Aurora")
        //    even if a destructive "Exit anyway" button is passed as candidate.
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::ExitDownloadConfirm),
            FocusAnchor::ModalCancelSafe
        );
        let cancel_exit_id =
            DefaultFocusPolicy::default_focus_id(BigPictureScene::ExitDownloadConfirm);
        let exit_anyway_id = Id::unique("exit_anyway_destructive");
        assert_eq!(
            DefaultFocusPolicy::resolve_focus_id(
                BigPictureScene::ExitDownloadConfirm,
                Some(exit_anyway_id),
                |_| true
            ),
            cancel_exit_id
        );

        // 2. FamilyPinModal, DynamicCollections, and InGameOverlayDrawer all have safe
        //    non-destructive defaults and enforce >= 44px (>= 48px for PIN keypad cells).
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::FamilyPinModal),
            FocusAnchor::PinKeypadFirstDigit
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::DynamicCollections),
            FocusAnchor::DynamicCollectionFirstRow
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::InGameOverlayDrawer),
            FocusAnchor::OverlayDrawerResumeGame
        );

        let pin_cell_ok = Rect::from_min_size(pos2(400.0, 200.0), vec2(64.0, 48.0));
        let pin_cell_small = Rect::from_min_size(pos2(400.0, 200.0), vec2(64.0, 44.0));
        assert!(audit_scene_controls(
            BigPictureScene::FamilyPinModal,
            HandheldViewportProfile::ODIN3_1080P_150,
            &[(pin_cell_ok, false)],
        )
        .is_empty());
        assert!(!audit_scene_controls(
            BigPictureScene::FamilyPinModal,
            HandheldViewportProfile::ODIN3_1080P_150,
            &[(pin_cell_small, false)],
        )
        .is_empty());

        for scene in [
            BigPictureScene::DynamicCollections,
            BigPictureScene::InGameOverlayDrawer,
            BigPictureScene::ExitDownloadConfirm,
        ] {
            let row_ok = Rect::from_min_size(pos2(40.0, 120.0), vec2(320.0, 44.0));
            let row_short = Rect::from_min_size(pos2(40.0, 120.0), vec2(320.0, 40.0));
            assert!(
                audit_scene_controls(scene, HandheldViewportProfile::ODIN3_1080P_150, &[(row_ok, false)])
                    .is_empty(),
                "{scene:?} 44px row must pass"
            );
            assert!(
                !audit_scene_controls(scene, HandheldViewportProfile::ODIN3_1080P_150, &[(row_short, false)])
                    .is_empty(),
                "{scene:?} 40px row must fail >=44px audit"
            );
        }
    }

    #[test]
    fn wave23_scenes_enforce_hit_targets_and_cancel_default_focus() {
        let wave23_scenes = [
            BigPictureScene::Wishlist,
            BigPictureScene::LibraryFilterDrawer,
            BigPictureScene::SettingsKeyboard,
            BigPictureScene::SettingsGameRecording,
            BigPictureScene::OverlayTimer,
            BigPictureScene::DeckyFilePicker,
            BigPictureScene::DeckyCollectionSyncConfirm,
        ];

        assert_eq!(BigPictureScene::ALL.len(), 24);
        for scene in wave23_scenes {
            assert!(
                BigPictureScene::ALL.contains(&scene),
                "{scene:?} must be registered in BigPictureScene::ALL"
            );
            assert!(
                scene.min_hit_target_px() >= MIN_BUTTON_HEIGHT_PX,
                "{scene:?} must enforce >= 44px hit target floor"
            );
        }

        // 1. DeckyFilePicker & DeckyCollectionSyncConfirm MUST strictly enforce Cancel-default
        //    non-destructive focus even when a live Confirm/Allow/Select ID is supplied.
        for modal_scene in [
            BigPictureScene::DeckyFilePicker,
            BigPictureScene::DeckyCollectionSyncConfirm,
        ] {
            assert!(modal_scene.is_overlay(), "{modal_scene:?} must be an overlay");
            assert!(
                modal_scene.is_confirm_modal(),
                "{modal_scene:?} must enforce confirm-modal Cancel-first policy"
            );
            assert_eq!(
                DefaultFocusPolicy::default_anchor(modal_scene),
                FocusAnchor::ModalCancelSafe
            );
            let cancel_id = DefaultFocusPolicy::default_focus_id(modal_scene);
            let allow_id = Id::unique(("wave23_confirm_action", modal_scene.as_str()));
            assert_eq!(
                DefaultFocusPolicy::resolve_focus_id(modal_scene, Some(allow_id), |_| true),
                cancel_id,
                "{modal_scene:?} must override non-cancel candidate with ModalCancelSafe"
            );

            // Breadcrumb restoration onto a confirm modal must also fall back to ModalCancelSafe.
            let mut stack = FocusBreadcrumbStack::new();
            stack.push(modal_scene, allow_id, 64.0);
            let restored = stack
                .pop_restored(|_, _| true)
                .expect("modal breadcrumb restored");
            assert_eq!(restored.focus_id, cancel_id);
            assert_eq!(restored.scroll_offset, 0.0);
            assert!(restored.used_fallback);
        }

        // 2. Wave 23 Decky & clip-trim/recording confirmations must always default to Cancel.
        for kind in [
            ConfirmDialogKind::DeckyLocalCollectionSync,
            ConfirmDialogKind::DeckyBackendManagementAction,
            ConfirmDialogKind::ExportTrimmedClip,
            ConfirmDialogKind::DiscardOrStopRecording,
        ] {
            assert!(ConfirmDialogKind::ALL.contains(&kind));
            assert_eq!(
                DefaultFocusPolicy::confirm_modal_anchor(kind),
                FocusAnchor::ModalCancelSafe
            );
        }

        // 3. Non-modal Wave 23 scenes map to explicit safe non-destructive anchors.
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::Wishlist),
            FocusAnchor::WishlistFirstItem
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::LibraryFilterDrawer),
            FocusAnchor::LibraryFilterFirstOption
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::SettingsKeyboard),
            FocusAnchor::SettingsKeyboardFirstControl
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::SettingsGameRecording),
            FocusAnchor::SettingsRecordingFirstControl
        );
        assert_eq!(
            DefaultFocusPolicy::default_anchor(BigPictureScene::OverlayTimer),
            FocusAnchor::OverlayTimerPrimaryControl
        );

        // 4. All 7 Wave 23 scenes enforce >= 44px hit targets on both Odin 3 1080p@150% and 800p@100%.
        for profile in [
            HandheldViewportProfile::ODIN3_1080P_150,
            HandheldViewportProfile::DECK_800P_100,
        ] {
            for scene in wave23_scenes {
                let row_ok = Rect::from_min_size(pos2(40.0, 120.0), vec2(320.0, 44.0));
                let row_short = Rect::from_min_size(pos2(40.0, 120.0), vec2(320.0, 40.0));
                assert!(
                    audit_scene_controls(scene, profile, &[(row_ok, false)]).is_empty(),
                    "{scene:?} 44px row must pass on {}",
                    profile.name
                );
                let violations = audit_scene_controls(scene, profile, &[(row_short, false)]);
                assert!(
                    violations
                        .iter()
                        .any(|(_, v)| matches!(v, ErgonomicViolation::UndersizedHitTarget { .. })),
                    "{scene:?} 40px row must fail >=44px audit on {}",
                    profile.name
                );
            }
        }
    }
}
