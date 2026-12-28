//! Steam QAM Notifications/Friends: render the host's redacted snapshots and
//! emit only typed user intents. The existing account-scoped host owns routing,
//! notification read state, persisted flags, chat, and B/Guide navigation.

use egui::{Align2, Color32, CornerRadius, Id, Rangef, Rect, Stroke, Ui, pos2, vec2};
use i18n::t;
use model::SteamId;
use ui::{icons, widgets as w};

use super::super::super::focus::{Focus, Place};
use super::super::super::paint;
use super::super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::primitives;

pub(crate) const MAX_NOTIFICATIONS: usize = 15;

/// Accept only the exact visible slot and ID from the current account snapshot.
/// A refresh/reorder invalidates the old selection; do not search by ID.
pub(crate) fn matching_notice<T>(
    actor_matches: bool,
    current: &[T],
    id: u64,
    index: usize,
    id_of: impl FnOnce(&T) -> u64,
) -> Option<&T> {
    if !actor_matches || index >= MAX_NOTIFICATIONS {
        return None;
    }
    current.get(index).filter(|item| id_of(item) == id)
}

/// Same account-specific permission as the legacy Mark-all receiver; use it
/// both for affordance construction and immediately before consuming intent.
pub(crate) const fn mark_all_allowed(
    actor_matches: bool,
    live: bool,
    demo: bool,
    unread: u32,
) -> bool {
    actor_matches && live && !demo && unread > 0
}

#[derive(Clone, Debug)]
pub(crate) struct NotificationRowItem {
    pub id: u64,
    pub index: usize,
    /// Output of the existing privacy-aware host preview projector, never raw data.
    pub preview_text: String,
    /// Host-provided chat classification, identical to the existing shell projector.
    pub is_chat: bool,
    pub age_label: String,
    pub read: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct NotificationsModel {
    pub unread: u32,
    pub can_mark_all: bool,
    pub do_not_disturb: bool,
    pub toast_messages: bool,
    pub hide_chat_previews: bool,
    pub pending_gifts: u32,
    pub pending_friends: u32,
    pub confirmations: u32,
    pub items: Vec<NotificationRowItem>,
    /// Cache presence, not a substitute for the host's live authorization.
    pub service_available: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct FriendRowItem {
    pub steam_id: SteamId,
    pub display_name: String,
    pub status_text: String,
    pub status_color: Color32,
    pub unread: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct FriendsModel {
    pub friends: Vec<FriendRowItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationSummaryKind {
    Gifts,
    FriendRequests,
    MobileConfirmations,
}

impl NotificationSummaryKind {
    /// Matches the legacy shell receiver's notification kinds.
    pub(crate) const fn steam_kind(self) -> u32 {
        match self {
            Self::Gifts => 2,
            Self::FriendRequests => 5,
            Self::MobileConfirmations => 26,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivityAction {
    ToggleNotificationPreferences,
    MarkAllRead,
    ToggleDoNotDisturb,
    ToggleChatToasts,
    ToggleHideChatPreviews,
    OpenNotificationsPage,
    OpenSummary(NotificationSummaryKind),
    /// The receiver must revalidate current account/snapshot and (index, id).
    /// A row selection does not itself authorize a new URL or mark anything.
    OpenNotification {
        id: u64,
        index: usize,
    },
    OpenFriendsPage,
    OpenChat(SteamId),
}

fn qa_id(key: &str) -> Id {
    Id::unique(("bp-qa", key))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SoundtrackAction {
    Previous,
    Pause,
    Resume,
    Next,
}

pub(crate) fn soundtrack_controls(
    paused: bool,
    can_previous: bool,
    can_next: bool,
) -> [(SoundtrackAction, bool); 3] {
    [
        (SoundtrackAction::Previous, can_previous),
        (if paused { SoundtrackAction::Resume } else { SoundtrackAction::Pause }, true),
        (SoundtrackAction::Next, can_next),
    ]
}

impl SoundtrackAction {
    fn caption(self) -> &'static str {
        match self {
            Self::Previous => t!("Previous"),
            Self::Pause => t!("Pause"),
            Self::Resume => t!("Resume"),
            Self::Next => t!("Next"),
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Self::Previous => icons::CARET_LEFT,
            Self::Pause => "\u{E39E}", // existing pause glyph in the bundled icon font
            Self::Resume => icons::PLAY,
            Self::Next => icons::CARET_RIGHT,
        }
    }
}

/// Register the card's real controls once. Clipped or unarmed items can be
/// revealed using focus, but no pointer or confirm may dispatch from them.
pub(crate) fn soundtrack_card(
    rows: &mut super::super::super::menu::DrawerRows<'_>,
    card: Rect,
    layout: super::panel_paint::SoundtrackCardLayout,
    title: &str,
    identity: Id,
    controls: [(SoundtrackAction, bool); 3],
    armed: bool,
) -> (Option<SoundtrackAction>, bool) {
    let viewport = rows.clip.intersect(rows.ui.clip_rect());
    let mut intent = None;
    let mut pressed = false;
    let visual = std::array::from_fn(|i| {
        let (action, available) = controls[i];
        let rect = layout.controls[i];
        let complete = super::rail::complete_activity_row(rect, viewport).is_some();
        let mut focused = false;
        if available {
            let live = armed && complete && rows.active;
            let hit = rows.focus.item(
                rows.ui,
                identity.with(action),
                rect,
                if live { rect } else { Rect::NOTHING },
                rows.place,
            );
            if let Some(response) = hit.response {
                let label = action.caption();
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
                let _ = response.on_hover_text(label);
            }
            focused = hit.focused && complete;
            if hit.focused {
                rows.focus.hide_ring();
            }
            pressed |= hit.activated;
            if live && hit.activated && intent.is_none() {
                intent = Some(action);
            }
        }
        super::panel_paint::SoundtrackControlVisual { glyph: action.glyph(), available, focused }
    });
    let painter = rows.ui.painter().with_clip_rect(viewport);
    super::panel_paint::paint_soundtrack_card(&painter, card, layout, title, visual, rows.s);
    (intent, pressed)
}

#[test]
fn w44_soundtrack_actions_follow_only_the_displayed_readback() {
    use SoundtrackAction::*;
    assert_eq!(soundtrack_controls(false, false, true), [(Previous, false), (Pause, true), (Next, true)]);
    assert_eq!(soundtrack_controls(true, true, false), [(Previous, true), (Resume, true), (Next, false)]);
}


fn record(slot: &mut Option<ActivityAction>, activated: bool, intent: ActivityAction) {
    if activated && slot.is_none() {
        *slot = Some(intent);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewKind {
    Notice,
    Friend,
}

#[derive(Clone, Copy)]
struct NoticePress {
    id: Id,
    rect: Rect,
    frame: u64,
    touch: Option<(egui::TouchDeviceId, egui::TouchId)>,
}

#[derive(Default)]
struct NoticeContact {
    press: Option<egui::Pos2>,
    release: Option<egui::Pos2>,
    touch: Option<(egui::TouchDeviceId, egui::TouchId)>,
    touch_start: bool,
    touch_end: bool,
    invalid: bool,
}

impl NoticeContact {
    fn from_events(events: &[egui::Event], rect: Rect) -> Self {
        use egui::{Event, PointerButton, TouchPhase};
        let mut input = Self::default();
        let mut gone = false;
        for event in events {
            match *event {
                Event::WindowFocused(false) => input.invalid = true,
                Event::PointerGone => gone = true,
                Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } => {
                    input.invalid |= pressed && input.release.is_some();
                    let point = if pressed { &mut input.press } else { &mut input.release };
                    input.invalid |= point.replace(pos).is_some();
                }
                Event::Touch { device_id, id, phase, pos, .. } => {
                    let id = (device_id, id);
                    input.invalid |= input.touch.replace(id).is_some_and(|old| old != id);
                    match phase {
                        TouchPhase::Start => {
                            input.invalid |= input.touch_start || input.touch_end || !rect.contains(pos);
                            input.touch_start = true;
                        }
                        TouchPhase::End => {
                            input.invalid |= input.touch_end || !rect.contains(pos);
                            input.touch_end = true;
                        }
                        TouchPhase::Cancel => input.invalid = true,
                        TouchPhase::Move => {}
                    }
                }
                _ => {}
            }
        }
        // Touch release is normally followed by PointerGone in the same batch.
        input.invalid |= gone && input.release.is_none();
        input
    }
}

/// Egui may attribute a release using the previous pass's widget bounds.
/// The host still validates (index, id) for routing; this visual receipt
/// additionally prevents an older press following the row through a relayout.
fn notice_pointer_allows(
    ui: &Ui,
    id: Id,
    rect: Rect,
    active: bool,
    response: Option<&egui::Response>,
) -> bool {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let key = ui.id().with(("qam-notice-press", ctx.viewport_id()));
    let (input, down) =
        ui.input(|i| (NoticeContact::from_events(&i.events, rect), i.pointer.primary_down()));
    let clicked = response.is_some_and(|r| r.clicked());
    let pointer_click = clicked
        && (input.release.is_some() || response.is_some_and(|r| r.interact_pointer_pos().is_some()));
    let eligible = active && ui.is_visible() && ui.is_enabled()
        && rect.is_positive() && rect.is_finite() && !ctx.will_discard();
    ctx.data_mut(|data| {
        let previous = data.get_temp::<NoticePress>(key);
        let same = previous.filter(|old| {
            old.id == id && old.rect == rect && eligible && !input.invalid
                && (old.frame == frame || old.frame.checked_add(1) == Some(frame))
                && input.touch.is_none_or(|touch| old.touch == Some(touch))
        });
        let fresh = eligible && !input.invalid
            && input.press.is_some_and(|pos| rect.contains(pos))
            && (input.touch.is_none() || input.touch_start)
            && response.is_some_and(|r| r.is_pointer_button_down_on() || r.clicked());
        if previous.is_some_and(|old| old.id == id) {
            data.remove::<NoticePress>(key);
        }
        if eligible && down && input.release.is_none() {
            if fresh {
                data.insert_temp(key, NoticePress { id, rect, frame, touch: input.touch });
            } else if let Some(old) = same {
                data.insert_temp(key, NoticePress { frame, ..old });
            }
        }
        if !pointer_click {
            return true;
        }
        if !eligible || input.invalid || !input.release.is_some_and(|pos| rect.contains(pos)) {
            return false;
        }
        let contact = if fresh {
            input.touch
        } else if let Some(old) = same.filter(|_| input.press.is_none()) {
            old.touch
        } else {
            return false;
        };
        match contact {
            Some(touch) => input.touch == Some(touch) && input.touch_end,
            None => input.touch.is_none(),
        }
    })
}

struct Preview<'a> {
    title: &'a str,
    meta: &'a str,
    status_color: Color32,
    unread_dot: bool,
    unread_count: usize,
}

// Independent paint clips keep glyph overhang out of thumbnails, unread badges and metadata.
fn preview_text_bands(visible: Rect, left: f32, right: f32, split: f32) -> (Rect, Rect) {
    let column = Rect::from_min_max(pos2(left, visible.top()), pos2(right, visible.bottom()))
        .intersect(visible);
    (Rect::from_min_max(column.min, pos2(column.right(), split.min(column.bottom()))),
     Rect::from_min_max(pos2(column.left(), split.max(column.top())), column.max))
}

struct Rows<'a> {
    ui: &'a Ui,
    focus: &'a mut Focus,
    clip: Rect,
    viewport: Rect,
    span: Rangef,
    y: f32,
    scale: f32,
    active: bool,
    place: Place,
    gap12: Option<super::Gap12>,
}

fn wide_notice_timeline(span: Rangef, scale: f32) -> bool {
    span.span() >= (320.0 * scale).max(320.0)
}

impl Rows<'_> {
    fn next(&mut self, height: f32) -> Rect {
        let bottom = self.y + paint::row_height(height, self.scale);
        let rect = Rect::from_min_max(pos2(self.span.min, self.y), pos2(self.span.max, bottom));
        self.y = bottom;
        rect
    }

    fn page_button(&mut self, key: &str, title: &str) -> bool {
        self.page_button_sized(key, title, SpMetrics::FIELD_ROW_HEIGHT)
    }

    fn page_button_sized(&mut self, key: &str, title: &str, height: f32) -> bool {
        let rect = self.next(height);
        self.button_at(key, title, None, None, rect)
    }

    /// Let an offscreen controller press initiate the existing reveal by
    /// registering its row; never forward it to an activity receiver.
    fn register_for_reveal(&mut self, id: Id, rect: Rect) {
        let hit = self.focus.item(self.ui, id, rect, Rect::NOTHING, self.place);
        if hit.focused {
            self.focus.hide_ring();
        }
    }

    fn button_at(&mut self, key: &str, title: &str, subtitle: Option<&str>, value: Option<&str>, rect: Rect) -> bool {
        let id = qa_id(key);
        let Some(visible) = super::rail::complete_activity_row(rect, self.viewport) else {
            self.register_for_reveal(id, rect);
            return false;
        };
        primitives::sp_row_action(
            self.ui,
            self.focus,
            id,
            rect,
            visible.intersect(self.clip),
            title,
            subtitle,
            value,
            false,
            self.scale,
        )
        .activated
            && self.active
    }

    fn toggle(&mut self, key: &str, title: &str, value: bool) -> bool {
        let rect = self.next(SpMetrics::FIELD_ROW_HEIGHT);
        let id = qa_id(key);
        let Some(visible) = super::rail::complete_activity_row(rect, self.viewport) else {
            self.register_for_reveal(id, rect);
            return false;
        };
        primitives::sp_row_toggle(
            self.ui,
            self.focus,
            id,
            rect,
            visible.intersect(self.clip),
            title,
            None,
            value,
            self.scale,
        )
        .activated
            && self.active
    }

    fn note(&mut self, text: &str) {
        let rect = self.next(SpMetrics::FIELD_ROW_HEIGHT);
        if let Some(clip) = super::rail::visible_row(rect, self.viewport, self.ui.clip_rect()) {
            primitives::sp_row_info(&self.ui.painter().with_clip_rect(clip), rect, text, "", self.scale);
        }
    }

    /// Registration is independent of clipping so D-pad scrolling still lands
    /// on every real row. The caller owns trusted media lookup and painting.
    fn preview(
        &mut self,
        id: Id,
        kind: PreviewKind,
        text: Option<Preview<'_>>,
        paint_image: impl FnOnce(&Ui, Rect),
    ) -> bool {
        let s = self.scale;
        let friend = kind == PreviewKind::Friend;
        let timeline = !friend && wide_notice_timeline(self.span, s);
        // Geometry belongs to the row, not to the preview's privacy state.
        let profile = self.gap12.filter(|_| friend);
        // Map each real friend to an 83 px pitch. The same rect owns focus,
        // pointer activation and scrolling; avatars are still resolved by host.
        let mut rect = self.next(if let Some(g) = profile { g.px(83.0) / s }
            else if friend { 56.0 } else if timeline { 89.0 } else { 72.0 });
        let viewport = self.viewport;
        if timeline {
            // The native timeline starts 20px after the rail, closer than
            // Friends and ordinary fields. Never extend it into the rail.
            let bleed = 7.0 * s;
            rect.min.x = (rect.left() - bleed).max(viewport.left()).min(rect.left());
            rect.max.x = (rect.right() + bleed).min(viewport.right()).max(rect.right());
        }
        // Keep every row in the navigation sequence so the host can scroll
        // it into view. A slice at any edge must not flash a half-card,
        // fetch an avatar, or become an invisible pointer/controller action.
        let Some(visible) = super::rail::complete_activity_row(rect, viewport) else {
            if !friend {
                notice_pointer_allows(self.ui, id, Rect::NOTHING, false, None);
            }
            self.register_for_reveal(id, rect);
            return false;
        };
        let hit_rect = visible.intersect(self.clip);
        let hit = self.focus.item(self.ui, id, rect, hit_rect, self.place);
        let pointer_ok = friend
            || notice_pointer_allows(self.ui, id, hit_rect, self.active, hit.response.as_ref());
        {
            let p = self.ui.painter().with_clip_rect(visible);
            if hit.focused {
                self.focus.hide_ring();
                p.rect_filled(rect, CornerRadius::same(2), SpPalette::GREYNEUTRAL_8);
            }
            if !friend {
                let ppp = self.ui.ctx().pixels_per_point().max(1.0);
                let sep_y = ((rect.bottom() * ppp - 0.55).floor() + 0.5) / ppp;
                p.line_segment(
                    [pos2(rect.left(), sep_y), pos2(rect.right(), sep_y)],
                    Stroke::new(1.0 / ppp, SpPalette::FIELD_SEPARATOR),
                );
            }
            if let Some(text) = text {
                // o-68 at 1920x1080 has a 59px square avatar and roughly
                // 84px row pitch. Match the density without changing the
                // account-scoped model (native Favorites is a different list).
                let (size, leading) = if let Some(g) = profile {
                    (g.px(59.0).min(rect.width() * 0.28), g.px(2.0))
                } else if friend {
                    ((39.0 * s).min(rect.height() - 8.0 * s).min(rect.width() * 0.28).max(1.0),
                     (2.0 * s).min(rect.width() * 0.04))
                } else if timeline {
                    ((55.5 * s).min(rect.height() - 10.0 * s).min(rect.width() * 0.24).max(1.0), 0.0)
                } else {
                    ((46.0 * s).min(rect.height() - 10.0 * s).min(rect.width() * 0.28).max(0.0),
                     (11.0 * s).min(rect.width() * 0.10))
                };
                let thumb = Rect::from_center_size(
                    rect.left_center() + vec2(leading + size * 0.5, 0.0),
                    vec2(size, size),
                );
                if thumb.is_positive() && visible.contains_rect(thumb) {
                    paint_image(self.ui, thumb);
                }
                let left = if friend {
                    let strip = Rect::from_min_size(
                        thumb.right_top() + vec2(profile.map_or(3.0 * s, |g| g.px(2.0)), 0.0),
                        vec2(profile.map_or(3.0 * s, |g| g.px(3.0)).min(rect.width() * 0.07), thumb.height()),
                    );
                    p.rect_filled(strip, 0.0, text.status_color);
                    strip.right() + profile.map_or(7.5 * s, |g| g.px(9.0))
                } else {
                    thumb.right() + if timeline { 19.5 * s } else { 10.0 * s }
                };
                let right = rect.right() - ((if timeline { 3.0 } else { 11.0 }) * s)
                    .min(rect.width() * 0.12);
                let label_right = if text.unread_count > 0 {
                    let count = if text.unread_count > 99 {
                        "99+".to_owned()
                    } else {
                        text.unread_count.to_string()
                    };
                    let badge_text = p.layout_no_wrap(count.clone(), w::font_bold(15.0 * s), SpPalette::HIGH_EMPHASIS);
                    let nominal_width = (badge_text.size().x + 18.0 * s).max(28.0 * s);
                    let shrink = (rect.width() * 0.44 / nominal_width)
                        .min(rect.height() * 0.75 / (28.0 * s))
                        .min(1.0);
                    let badge = paint::badge(
                        &p,
                        pos2(right, rect.center().y),
                        Align2::RIGHT_CENTER,
                        &count,
                        s * shrink,
                        SpPalette::BLUE_8,
                        SpPalette::HIGH_EMPHASIS,
                    );
                    badge.left() - 8.0 * s
                } else {
                    right - 9.0 * s
                };
                let split = if friend { rect.center().y } else {
                    rect.bottom() - (7.0 + SpTypography::ACTIVITY_META + 4.0) * s
                };
                let (title_clip, meta_clip) = preview_text_bands(visible, left, label_right, split);
                if title_clip.is_positive() && meta_clip.is_positive() {
                    let title_p = p.with_clip_rect(title_clip);
                    let meta_p = p.with_clip_rect(meta_clip);
                    let title_w = (label_right - left).max(1.0);
                    if friend {
                        // A single-line name keeps arbitrarily long nicknames
                        // out of the status/readout line at the compact pitch.
                        paint::line(
                            &title_p, pos2(left, rect.center().y - 11.0 * s), Align2::LEFT_CENTER,
                            text.title, w::font_medium(profile.map_or(SpTypography::FIELD_LABEL * s, |g| g.px(24.0))),
                            SpPalette::HIGH_EMPHASIS, title_w,
                        );
                        paint::line(
                            &meta_p, pos2(left, rect.center().y + 10.0 * s), Align2::LEFT_CENTER,
                            text.meta, w::font(profile.map_or(SpTypography::ACTIVITY_META * s, |g| g.px(22.0))),
                            text.status_color, title_w,
                        );
                    } else {
                        paint::wrapped(
                            &title_p,
                            pos2(left, rect.top() + if timeline { 13.0 * s } else { 7.0 * s }),
                            text.title,
                            w::font_medium(SpTypography::FIELD_LABEL * s),
                            SpPalette::HIGH_EMPHASIS,
                            title_w,
                            2,
                        );
                        let age_y = rect.bottom() - 7.0 * s;
                        paint::line(
                            &meta_p,
                            pos2(left, age_y),
                            Align2::LEFT_BOTTOM,
                            text.meta,
                            w::font(SpTypography::ACTIVITY_META * s),
                            text.status_color,
                            title_w,
                        );
                    }
                }
                if text.unread_dot {
                    let r = (3.0 * s).min(rect.width() * 0.10).min(rect.height() * 0.25);
                    p.circle_filled(pos2(right, rect.center().y), r, SpPalette::BLUE_8);
                }
            }
        }
        self.active && hit.activated && pointer_ok
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_notifications(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    span: Rangef,
    start_y: f32,
    scale: f32,
    active: bool,
    place: Place,
    model: &NotificationsModel,
    preferences_open: bool,
    mut paint_picture: impl FnMut(&Ui, u64, usize, Rect),
) -> (f32, Option<ActivityAction>) {
    use ActivityAction as A;
    use NotificationSummaryKind as K;

    let mut rows = Rows {
        ui,
        focus,
        clip: if active {
            clip.intersect(ui.clip_rect())
        } else {
            Rect::NOTHING
        },
        viewport: clip.intersect(ui.clip_rect()),
        span,
        y: start_y,
        scale: primitives::sanitize_scale(scale),
        active,
        place,
        gap12: None,
    };
    let unread = if model.service_available { t!("{n} unread", n = model.unread) }
        else { t!("Notifications").to_owned() };
    let mut summaries = [
        ("friends", model.pending_friends, t!("{n} friend requests", n = model.pending_friends), K::FriendRequests),
        ("gifts", model.pending_gifts, t!("{n} gifts waiting for you", n = model.pending_gifts), K::Gifts),
        ("confirmations", model.confirmations,
            t!("{n} confirmations waiting in the Steam Mobile app", n = model.confirmations), K::MobileConfirmations),
    ].into_iter().filter(|(_, count, _, _)| model.service_available && *count > 0);

    // Let the real activity surface lead. The auxiliary commands remain
    // available from one clearly labeled control instead of claiming the
    // first visible screen of a live inbox.
    let first_summary = summaries.next();
    // The count-only toolbar can follow the native ~45px entry without
    // undersizing the real Settings target. Two-line summaries keep their room.
    let head = rows.next(if first_summary.is_none() && wide_notice_timeline(span, rows.scale) { 30.0 } else { 36.0 });
    let s = rows.scale;
    let (lead, settings) = if head.width() >= (250.0 * s).max(108.0) {
        let width = (116.0 * s).min(head.width() * 0.46).max(44.0);
        let split = head.right() - width;
        (Rect::from_min_max(head.min, pos2(split - 6.0 * s, head.bottom())),
         Rect::from_min_max(pos2(split, head.top()), head.max))
    } else {
        (head, rows.next(36.0))
    };
    let mut action = None;
    if let Some((key, _, label, kind)) = first_summary {
        record(&mut action, rows.button_at(key, &label, Some(&unread), None, lead), A::OpenSummary(kind));
    } else if let Some(clip) = super::rail::visible_row(lead, rows.viewport, ui.clip_rect()) {
        primitives::sp_section_header(&ui.painter().with_clip_rect(clip), lead, &unread, s);
    }
    record(
        &mut action,
        rows.button_at("notification-preferences", t!("Settings"), None, Some(if preferences_open { "−" } else { "+" }), settings),
        A::ToggleNotificationPreferences,
    );
    if preferences_open {
        if model.service_available && model.can_mark_all && model.unread > 0 {
            record(&mut action, rows.page_button("mark-all", t!("Mark all as read")), A::MarkAllRead);
        }
        for (key, text, on, intent) in [
            ("notification-toasts", t!("Do Not Disturb"), model.do_not_disturb, A::ToggleDoNotDisturb),
            ("chat-toasts", t!("New chat messages"), model.toast_messages, A::ToggleChatToasts),
            ("hide-chat-previews", t!("Hide chat previews"), model.hide_chat_previews, A::ToggleHideChatPreviews),
        ] {
            record(&mut action, rows.toggle(key, text, on), intent);
        }
        record(&mut action, rows.page_button("notifications-page", t!("Notifications")), A::OpenNotificationsPage);
    }

    if !model.service_available {
        rows.note(t!("Notifications unavailable"));
        return (rows.y, action);
    }
    for (key, _, label, kind) in summaries {
        record(&mut action, rows.page_button(key, &label), A::OpenSummary(kind));
    }

    if model.items.is_empty() {
        rows.note(t!("You're all caught up."));
    }
    // Turning privacy on takes effect with the next host projection. Do not
    // paint previously unredacted previews in the intervening frame.
    let can_paint_previews = model.hide_chat_previews || action != Some(A::ToggleHideChatPreviews);
    let image_scale = rows.scale;
    for item in model.items.iter().take(MAX_NOTIFICATIONS) {
        let masked = model.hide_chat_previews && item.is_chat;
        let hit = rows.preview(
            Id::unique(("bp-qa-notification", item.id, item.index)),
            PreviewKind::Notice,
            can_paint_previews.then_some(Preview {
                title: if masked {
                    t!("New chat messages")
                } else {
                    &item.preview_text
                },
                meta: &item.age_label,
                status_color: SpPalette::LABEL_SUBTEXT,
                unread_dot: !item.read,
                unread_count: 0,
            }),
            |ui, rect| {
                if masked {
                    // Do not hand private chat items to the image receiver:
                    // legacy private=true suppresses the avatar but can still
                    // fall back to app art if the record carries an app ID.
                    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                    p.rect_filled(rect, CornerRadius::same(2), SpPalette::GREYNEUTRAL_7);
                    p.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        icons::CHATS,
                        w::font(20.0 * image_scale),
                        SpPalette::HIGH_EMPHASIS,
                    );
                } else {
                    paint_picture(ui, item.id, item.index, rect);
                }
            },
        );
        record(
            &mut action,
            hit,
            A::OpenNotification {
                id: item.id,
                index: item.index,
            },
        );
    }
    (rows.y, action)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_friends(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    span: Rangef,
    start_y: f32,
    scale: f32,
    active: bool,
    place: Place,
    model: &FriendsModel,
    gap12: Option<super::Gap12>,
    mut paint_avatar: impl FnMut(&Ui, SteamId, Rect),
) -> (f32, Option<ActivityAction>) {
    let mut rows = Rows {
        ui,
        focus,
        clip: if active {
            clip.intersect(ui.clip_rect())
        } else {
            Rect::NOTHING
        },
        viewport: clip.intersect(ui.clip_rect()),
        span,
        y: start_y,
        scale: primitives::sanitize_scale(scale),
        active,
        place,
        gap12,
    };
    let mut action = rows
        .page_button_sized("friends-page", t!("Friends"), 36.0)
        .then_some(ActivityAction::OpenFriendsPage);
    if model.friends.is_empty() {
        // An empty projection may also mean presence has not been received.
        rows.note(t!("No friends to show"));
    }
    for friend in &model.friends {
        let hit = rows.preview(
            Id::unique(("bp-qa-friend", friend.steam_id)),
            PreviewKind::Friend,
            Some(Preview {
                title: &friend.display_name,
                meta: &friend.status_text,
                status_color: friend.status_color,
                unread_dot: false,
                unread_count: friend.unread,
            }),
            |ui, rect| paint_avatar(ui, friend.steam_id, rect),
        );
        record(&mut action, hit, ActivityAction::OpenChat(friend.steam_id));
    }
    (rows.y, action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, Shape};

    #[test]
    fn wave29_caption_and_metadata_never_cross_thumbnail_or_badge_at_150_percent() {
        let row = Rect::from_min_size(pos2(10.5, 40.0), vec2(240.0, 108.0));
        for right in [65.0, 100.0, 234.0] {
            let (title, meta) = preview_text_bands(row, 79.5, right, 110.0);
            assert!(title.bottom() <= meta.top());
            assert!(title.left() >= 79.5 && meta.right() <= right);
            assert_eq!(title.is_positive(), right > 79.5);
        }
    }

    const MOCK_FRIEND: SteamId = 76561198000000001;
    const MOCK_CHAT: &str = "private fixture text";
    const REDACTED: &str = "redacted fixture";

    fn fixture() -> NotificationsModel {
        NotificationsModel {
            unread: 1,
            can_mark_all: true,
            do_not_disturb: false,
            toast_messages: true,
            hide_chat_previews: true,
            pending_gifts: 1,
            pending_friends: 1,
            confirmations: 1,
            items: vec![NotificationRowItem {
                id: 42,
                index: 0,
                preview_text: REDACTED.into(),
                is_chat: true,
                age_label: "2m".into(),
                read: false,
            }],
            service_available: true,
        }
    }

    fn has_text(shape: &Shape, expected: &str) -> bool {
        match shape {
            Shape::Text(text) => text.galley.job.text == expected,
            Shape::Vec(children) => children.iter().any(|child| has_text(child, expected)),
            _ => false,
        }
    }

    fn run(
        target: Id,
        active: bool,
        draw: impl Fn(&Ui, &mut Focus, Rect, Rangef, bool) -> (f32, Option<ActivityAction>),
    ) -> (Option<ActivityAction>, egui::FullOutput) {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 900.0));
        let span = Rangef::new(460.0, 880.0);
        let mut focus = Focus::default();
        let mut action = None;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                focus.current = Some(target);
                focus.begin(ui, None, true);
                (_, action) = draw(ui, &mut focus, screen, span, active);
            },
        );
        output.textures_delta.clear();
        (action, output)
    }

    fn notices(
        model: &NotificationsModel,
        target: Id,
        active: bool,
    ) -> (Option<ActivityAction>, egui::FullOutput, usize) {
        notices_with_preferences(model, target, active, true)
    }

    fn notices_with_preferences(
        model: &NotificationsModel,
        target: Id,
        active: bool,
        preferences_open: bool,
    ) -> (Option<ActivityAction>, egui::FullOutput, usize) {
        let pictures = std::cell::Cell::new(0);
        let (action, output) = run(target, active, |ui, focus, clip, span, active| {
            draw_notifications(
                ui,
                focus,
                clip,
                span,
                0.0,
                1.0,
                active,
                Place::Page,
                model,
                preferences_open,
                |_, id, index, rect| {
                    assert_eq!((id, index), (42, 0));
                    assert!(rect.is_positive());
                    pictures.set(pictures.get() + 1);
                },
            )
        });
        (action, output, pictures.get())
    }

    #[test]
    fn w24_qam_notice_inbox_leads_with_true_summary_and_prefs_take_one_action() {
        let mut model = fixture();
        model.hide_chat_previews = false;
        model.items[0].preview_text = "Visible notice fixture".to_owned();
        model.pending_gifts = 0;
        model.confirmations = 0;
        let item = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let pref = qa_id("notification-preferences");
        let control = qa_id("hide-chat-previews");

        let (action, out, pictures) = notices_with_preferences(&model, item, true, false);
        assert_eq!(action, Some(ActivityAction::OpenNotification { id: 42, index: 0 }));
        assert_eq!(pictures, 1);
        let notice_y = out.shapes.iter().find_map(|entry| match &entry.shape {
            Shape::Text(t) if t.galley.job.text == "Visible notice fixture" => Some(t.pos.y),
            _ => None,
        }).expect("visible real notice");
        assert!(notice_y < 68.0, "toolbar and real summary should share the first row: {notice_y}");
        assert!(out.shapes.iter().any(|entry| has_text(&entry.shape, t!("Settings"))));
        assert!(!out.shapes.iter().any(|entry| has_text(&entry.shape, t!("Hide chat previews"))));
        assert_eq!(notices_with_preferences(&model, pref, true, false).0, Some(ActivityAction::ToggleNotificationPreferences));
        assert_eq!(notices_with_preferences(&model, pref, false, false).0, None);
        assert_eq!(notices_with_preferences(&model, control, true, false).0, None);
        assert_eq!(notices_with_preferences(&model, qa_id("friends"), true, false).0,
            Some(ActivityAction::OpenSummary(NotificationSummaryKind::FriendRequests)));

        let (privacy, private, pictures) = notices_with_preferences(&model, control, true, true);
        assert_eq!(privacy, Some(ActivityAction::ToggleHideChatPreviews));
        assert_eq!(pictures, 0, "the normal privacy change still hides art this frame");
        assert!(!private.shapes.iter().any(|entry| has_text(&entry.shape, "Visible notice fixture")));

        model.service_available = false;
        let (action, unavailable, pictures) = notices_with_preferences(&model, qa_id("friends"), true, false);
        assert_eq!((action, pictures), (None, 0));
        assert!(unavailable.shapes.iter().any(|entry| has_text(&entry.shape, t!("Notifications unavailable"))));
    }

    #[test]
    fn m4_activity_notifications_preserve_typed_ui_intents_without_effects() {
        use ActivityAction as A;
        use NotificationSummaryKind as K;
        let mut m = fixture();
        for (key, intent) in [
            ("mark-all", A::MarkAllRead),
            ("notification-toasts", A::ToggleDoNotDisturb),
            ("chat-toasts", A::ToggleChatToasts),
            ("hide-chat-previews", A::ToggleHideChatPreviews),
            ("notifications-page", A::OpenNotificationsPage),
            ("gifts", A::OpenSummary(K::Gifts)),
            ("friends", A::OpenSummary(K::FriendRequests)),
            ("confirmations", A::OpenSummary(K::MobileConfirmations)),
        ] {
            assert_eq!(notices(&m, qa_id(key), true).0, Some(intent));
            assert_eq!(notices(&m, qa_id(key), false).0, None);
        }
        assert_eq!(
            [
                K::Gifts.steam_kind(),
                K::FriendRequests.steam_kind(),
                K::MobileConfirmations.steam_kind()
            ],
            [2, 5, 26]
        );
        let correct = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let wrong = Id::unique(("bp-qa-notification", 43u64, 0usize));
        assert_eq!(
            notices(&m, correct, true).0,
            Some(A::OpenNotification { id: 42, index: 0 })
        );
        assert_eq!(
            notices(&m, wrong, true).0,
            None,
            "a recycled index is not the same notice"
        );
        assert_eq!(notices(&m, correct, false).0, None);
        assert!(!m.items[0].read);
        m.can_mark_all = false;
        assert_eq!(notices(&m, qa_id("mark-all"), true).0, None);
        m.can_mark_all = true;
        m.unread = 0;
        assert_eq!(notices(&m, qa_id("mark-all"), true).0, None);
        m.service_available = false;
        assert_eq!(notices(&m, correct, true).0, None);
    }

    #[test]
    fn m4_activity_notify_refuses_reordered_missing_or_other_account_rows() {
        use ActivityAction::OpenNotification;
        let model = fixture();
        let target = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let Some(OpenNotification { id, index }) = notices(&model, target, true).0 else {
            panic!("fixture intent missing");
        };
        #[derive(Clone, Copy)]
        struct Row {
            id: u64,
            read: bool,
        }
        let selected = Row {
            id: 42,
            read: false,
        };
        let new_item = Row {
            id: 43,
            read: false,
        };
        let mut fake_effects = Vec::new();
        let mut receive = |actor_matches, items: &[Row], id, index| {
            if let Some(item) = matching_notice(actor_matches, items, id, index, |item| item.id) {
                fake_effects.push(("open", item.id));
                if !item.read {
                    fake_effects.push(("mark", item.id));
                }
            }
        };
        receive(false, &[selected], id, index);
        receive(true, &[new_item, selected], id, index);
        receive(true, &[new_item], id, index);
        receive(true, &[], id, index);
        let tail = [selected; MAX_NOTIFICATIONS + 1];
        receive(true, &tail, id, MAX_NOTIFICATIONS);
        receive(true, &[selected, new_item], id, index);
        assert_eq!(fake_effects, [("open", 42), ("mark", 42)]);
        assert!(!model.items[0].read);
    }

    #[test]
    fn m4_activity_mark_all_matrix_requires_current_actor_live_non_demo_unread() {
        for actor in [false, true] {
            for live in [false, true] {
                for demo in [false, true] {
                    for unread in [0, 2] {
                        let allowed = actor && live && !demo && unread > 0;
                        let mut model = fixture();
                        model.unread = unread;
                        model.can_mark_all = mark_all_allowed(actor, live, demo, unread);
                        assert_eq!(model.can_mark_all, allowed);
                        assert_eq!(
                            notices(&model, qa_id("mark-all"), true).0,
                            allowed.then_some(ActivityAction::MarkAllRead)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn m4_activity_privacy_blocks_private_text_and_avatar_even_with_raw_fixture() {
        let mut m = fixture();
        let target = Id::unique(("bp-qa-notification", 42u64, 0usize));
        m.items[0].preview_text = MOCK_CHAT.into();
        let (_, private, pictures) = notices(&m, target, true);
        assert_eq!(
            pictures, 0,
            "private chat must not call the identity/art receiver"
        );
        assert!(
            private
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, icons::CHATS))
        );
        assert!(
            !private
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, MOCK_CHAT))
        );

        m.hide_chat_previews = false;
        let (_, unhidden, pictures) = notices(&m, target, true);
        assert_eq!(pictures, 1);
        assert!(
            unhidden
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, MOCK_CHAT))
        );
        let (action, enabling, pictures) = notices(&m, qa_id("hide-chat-previews"), true);
        assert_eq!(action, Some(ActivityAction::ToggleHideChatPreviews));
        assert_eq!(
            pictures, 0,
            "do not paint the previous picture while turning privacy on"
        );
        assert!(
            !enabling
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, MOCK_CHAT))
        );
        assert_eq!(m.items[0].preview_text, MOCK_CHAT);

        m.hide_chat_previews = true;
        m.items[0].is_chat = false;
        m.items[0].preview_text = REDACTED.into();
        let (_, non_chat, pictures) = notices(&m, target, true);
        assert_eq!(
            pictures, 1,
            "privacy does not erase a non-chat notification picture"
        );
        assert!(
            non_chat
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, REDACTED))
        );
    }

    type W27NoticeProbe = (f32, Option<ActivityAction>, egui::FullOutput, Vec<(u64, usize, Rect)>);

    fn w27_notice_probe(
        model: &NotificationsModel,
        span: Rangef,
        target: Id,
        confirm: bool,
        preferences: bool,
    ) -> W27NoticeProbe {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let body = Rect::from_min_max(pos2(1350.4, 216.0), pos2(1920.0, 1006.0));
        let mut pictures = Vec::new();
        let mut state = (0.0, None);
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(body);
            focus.current = Some(target);
            focus.begin(ui, None, confirm);
            state = draw_notifications(
                ui, &mut focus, body, span, 224.51, 1.495, true, Place::Page, model, preferences,
                |_, id, index, rect| pictures.push((id, index, rect)),
            );
        });
        out.textures_delta.clear();
        (state.0, state.1, out, pictures)
    }

    fn w27_live_notice_fixture() -> NotificationsModel {
        let mut m = fixture();
        m.pending_friends = 0;
        m.pending_gifts = 0;
        m.confirmations = 0;
        m.hide_chat_previews = false;
        m.items[0].is_chat = true;
        m.items[0].preview_text = MOCK_CHAT.into();
        m.items[0].age_label = "17 hours ago fixture".into();
        let mut next = m.items[0].clone();
        next.id = 77;
        next.index = 1;
        next.is_chat = false;
        next.read = true;
        next.preview_text = "A deliberately longer second notice title to exercise the real two-line wrap without covering its time".into();
        next.age_label = "4 days ago fixture".into();
        m.items.push(next);
        m
    }

    #[test]
    fn w27_notice_timeline_matches_wide_media_pitch_without_faking_content() {
        let m = w27_live_notice_fixture();
        let first = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let second = Id::unique(("bp-qa-notification", 77u64, 1usize));
        let span = Rangef::new(1380.4, 1889.6);
        let (end, action, out, pictures) = w27_notice_probe(&m, span, second, true, false);
        assert_eq!(action, Some(ActivityAction::OpenNotification { id: 77, index: 1 }));
        assert_eq!(pictures.len(), 2);
        assert_eq!((pictures[0].0, pictures[0].1, pictures[1].0, pictures[1].1), (42, 0, 77, 1));
        let a = pictures[0].2;
        let b = pictures[1].2;
        assert!((82.0..=84.0).contains(&a.width()) && (82.0..=84.0).contains(&a.height()));
        assert!((132.0..=134.0).contains(&(b.top() - a.top())));
        assert!((1369.0..=1372.0).contains(&a.left()) && (292.0..=297.0).contains(&a.top()));
        assert!((534.0..=538.0).contains(&end));
        assert_eq!(w27_notice_probe(&m, span, first, true, false).1,
            Some(ActivityAction::OpenNotification { id: 42, index: 0 }));
        for item in &m.items {
            let title = out.shapes.iter().find_map(|d| match &d.shape {
                Shape::Text(t) if t.galley.text() == item.preview_text => Some(t),
                _ => None,
            }).expect("the actual item title stays visible");
            let age = out.shapes.iter().find_map(|d| match &d.shape {
                Shape::Text(t) if t.galley.text() == item.age_label => Some(t),
                _ => None,
            }).expect("the actual displayed age stays visible");
            assert!((1480.0..=1485.0).contains(&title.pos.x));
            assert!(title.pos.y + title.galley.size().y <= age.pos.y + 0.5);
        }
    }

    #[test]
    fn w27_notice_timeline_privacy_preserves_geometry_and_compact_fallback() {
        let mut m = w27_live_notice_fixture();
        let first = Id::unique(("bp-qa-notification", 42u64, 0usize));
        let wide = Rangef::new(1380.4, 1889.6);
        let (normal_end, _, _, actual) = w27_notice_probe(&m, wide, first, false, true);
        let (private_end, change, frame, pictures) = w27_notice_probe(&m, wide, qa_id("hide-chat-previews"), true, true);
        assert_eq!(change, Some(ActivityAction::ToggleHideChatPreviews));
        assert!((private_end - normal_end).abs() < 0.02);
        assert!(pictures.is_empty(), "no stale picture callbacks while enabling privacy");
        assert!(!frame.shapes.iter().any(|item| has_text(&item.shape, MOCK_CHAT)));
        assert!((82.0..=84.0).contains(&actual[0].2.width()));

        m.hide_chat_previews = true;
        let (masked_end, _, masked, media) = w27_notice_probe(&m, wide, first, false, true);
        assert!((masked_end - normal_end).abs() < 0.02);
        assert_eq!(media, vec![actual[1]], "only the genuine non-private attachment is returned");
        assert!(!masked.shapes.iter().any(|item| has_text(&item.shape, MOCK_CHAT)));
        assert!(masked.shapes.iter().any(|item| has_text(&item.shape, icons::CHATS)));

        m.hide_chat_previews = false;
        let narrow = Rangef::new(1420.0, 1738.0);
        let (_, action, _, compact) = w27_notice_probe(&m, narrow, first, true, false);
        assert_eq!(action, Some(ActivityAction::OpenNotification { id: 42, index: 0 }));
        assert!((compact[0].2.width() - 46.0 * 1.495).abs() < 0.02);
        assert!((compact[1].2.top() - compact[0].2.top() - 72.0 * 1.495).abs() < 0.02);
        assert!((compact[0].2.left() - narrow.min - 11.0 * 1.495).abs() < 0.02);
    }

    #[test]
    fn wave25_activity_reveals_whole_rows_before_paint_and_activation() {
        for s in [1.0, 1.5] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let span = Rangef::new(80.0, 380.0);
            let model = FriendsModel { friends: (0..3).map(|i| FriendRowItem {
                steam_id: MOCK_FRIEND + i, display_name: format!("Friend {i}"),
                status_text: "Online".into(), status_color: SpPalette::BLUE_8, unread: 0,
            }).collect() };
            let ctx = egui::Context::default();
            let first = 80.0 + paint::row_height(36.0, s);
            let pitch = paint::row_height(56.0, s);
            // Only the middle row fits; the suggested scroll owner must still
            // know the full bounds of both hidden neighbours for reveal.
            let pane = Rect::from_min_max(pos2(60.0, first + pitch / 2.0),
                pos2(400.0, first + pitch * 2.5));
            for n in 0..3 {
                let id = MOCK_FRIEND + n;
                let mut avatars = Vec::new();
                let mut action = None;
                let mut focus = Focus::default();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    avatars.clear();
                    focus.current = Some(Id::unique(("bp-qa-friend", id)));
                    focus.begin(ui, None, true);
                    (_, action) = draw_friends(ui, &mut focus, pane, span, 80.0, s, true, Place::Page,
                        &model, None, |_, id, _| avatars.push(id));
                    assert!(focus.exists(Id::unique(("bp-qa-friend", id))));
                });
                out.textures_delta.clear();
                assert_eq!(avatars, vec![MOCK_FRIEND + 1]);
                assert_eq!(action, (n == 1).then_some(ActivityAction::OpenChat(id)));
            }
        }
    }

    #[test]
    fn w36_activity_scroll_keeps_long_list_identity_until_a_whole_fresh_hit() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 720.0));
        let pane = Rect::from_min_max(pos2(60.0, 80.0), pos2(420.0, 410.0));
        let sliced = Rect::from_min_max(pane.min, pos2(310.0, pane.bottom()));
        let span = Rangef::new(80.0, 400.0);
        let model = FriendsModel { friends: (0..48).map(|i| FriendRowItem {
            steam_id: MOCK_FRIEND + i,
            display_name: format!("Long fixture friend {i}"),
            status_text: "Online".into(),
            status_color: SpPalette::BLUE_8,
            unread: if i == 47 { 123 } else { 0 },
        }).collect() };
        let target = Id::unique(("bp-qa-friend", MOCK_FRIEND + 47));
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        for s in [1.0, 1.25, 1.42, 1.5] {
            let mut focus = Focus::default();
            focus.current = Some(target);
            let frame = |focus: &mut Focus, visible: Rect, start: f32, press: bool| {
                let mut avatars = Vec::new();
                let mut result = (0.0, None);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    ui.set_clip_rect(visible);
                    focus.begin(ui, None, press);
                    result = draw_friends(ui, focus, pane, span, start, s, true, Place::Page, &model, None,
                        |_, id, avatar| {
                            assert!(visible.contains_rect(avatar));
                            avatars.push(id);
                        });
                    assert!(focus.exists(target));
                    assert_eq!(focus.current, Some(target));
                });
                out.textures_delta.clear();
                let badge = out.shapes.iter().any(|item| has_text(&item.shape, "99+"));
                (result.0, result.1, avatars, badge)
            };
            let (end, action, avatars, badge) = frame(&mut focus, pane, pane.top(), true);
            assert!(end > pane.bottom() && !avatars.contains(&(MOCK_FRIEND + 47)));
            assert_eq!((action, badge), (None, false));
            let scrolled = pane.top() - (end - pane.bottom()) - 1.0;
            let (_, action, avatars, badge) = frame(&mut focus, sliced, scrolled, true);
            assert_eq!((action, avatars.len(), badge), (None, 0, false));
            // A newly revealed row is not the release/replay of a previous A.
            let (_, action, avatars, badge) = frame(&mut focus, pane, scrolled, false);
            assert_eq!(action, None);
            assert!(avatars.contains(&(MOCK_FRIEND + 47)) && badge);
            assert_eq!(frame(&mut focus, pane, scrolled, true).1,
                Some(ActivityAction::OpenChat(MOCK_FRIEND + 47)));
        }
    }

    #[test]
    fn w36_activity_pointer_release_cannot_click_a_sliced_toolbar_or_notice() {
        use egui::{Event, Modifiers, PointerButton};
        let model = w27_live_notice_fixture();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(450.0, 550.0));
        // The pointer remains within the exposed strip, but the target itself
        // is incomplete. Use an actual synthetic egui press/release pair.
        let sliced = Rect::from_min_max(pane.min, pos2(260.0, pane.bottom()));
        let span = Rangef::new(72.0, 428.0);
        let pos = pos2(155.0, 136.0);
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        let mut frame = |clip, events| {
            let mut action = None;
            let mut avatars = 0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                ui.set_clip_rect(clip);
                focus.begin(ui, None, false);
                (_, action) = draw_notifications(ui, &mut focus, pane, span, 80.0, 1.0, true, Place::Page,
                    &model, false, |_, _, _, _| avatars += 1);
            });
            out.textures_delta.clear();
            (action, avatars)
        };
        assert_eq!(frame(pane, vec![Event::PointerMoved(pos)]).0, None);
        assert_eq!(frame(pane, vec![button(true)]).0, None);
        assert_eq!(frame(sliced, vec![button(false)]), (None, 0));
        assert_eq!(frame(pane, vec![]).0, None);
        assert_eq!(frame(pane, vec![button(true)]).0, None);
        assert_eq!(frame(pane, vec![button(false)]).0, Some(ActivityAction::OpenNotification { id: 42, index: 0 }));

        // No hidden settings/mark-all controller intent either.
        for target in [qa_id("notification-preferences"), qa_id("mark-all")] {
            let (action, _) = run(target, true, |ui, focus, _, _, _| {
                draw_notifications(ui, focus, sliced, span, 80.0, 1.0, true, Place::Page,
                    &model, true, |_, _, _, _| panic!("sliced notice has no thumbnail receiver"))
            });
            assert_eq!(action, None);
        }
    }

    #[test]
    #[test]
    fn w46_notice_press_does_not_follow_relayout_or_replacement() {
        use egui::{Event, Modifiers, PointerButton};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
        let pane = Rect::from_min_max(pos2(50.0, 60.0), pos2(450.0, 640.0));
        let span = Rangef::new(72.0, 428.0);
        let tap = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        for scale in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let mut model = w27_live_notice_fixture();
            let header = if wide_notice_timeline(span, scale) { 30.0 } else { 36.0 };
            let pos = pos2(155.0, 80.0 + paint::row_height(header, scale) + 33.0);
            let mut frame = |model: &NotificationsModel, start, events| {
                let mut action = None;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                    |ui| {
                        focus.begin(ui, None, false);
                        (_, action) = draw_notifications(
                            ui, &mut focus, pane, span, start, scale, true, Place::Page,
                            model, false, |_, _, _, _| {},
                        );
                    },
                );
                out.textures_delta.clear();
                action
            };

            assert_eq!(frame(&model, 80.0, vec![Event::PointerMoved(pos)]), None);
            assert_eq!(frame(&model, 80.0, vec![tap(pos, true)]), None);
            // The point is still inside both rectangles. A mere release containment
            // check would let the old down act on the moved card.
            assert_eq!(frame(&model, 92.0, vec![]), None);
            assert_eq!(frame(&model, 92.0, vec![tap(pos, false)]), None);
            assert_eq!(frame(&model, 92.0, vec![tap(pos, true)]), None);
            assert_eq!(
                frame(&model, 92.0, vec![tap(pos, false)]),
                Some(ActivityAction::OpenNotification { id: 42, index: 0 }),
            );

            assert_eq!(frame(&model, 92.0, vec![tap(pos, true)]), None);
            model.items.swap(0, 1);
            for (index, item) in model.items.iter_mut().enumerate() {
                item.index = index;
            }
            assert_eq!(frame(&model, 92.0, vec![tap(pos, false)]), None);
            assert_eq!(frame(&model, 92.0, vec![tap(pos, true)]), None);
            assert_eq!(
                frame(&model, 92.0, vec![tap(pos, false)]),
                Some(ActivityAction::OpenNotification { id: 77, index: 0 }),
            );
        }
    }

    #[test]
    fn w194_gap12_friends_live_id_and_avatar_pitch_survive_reference_layout() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let style = super::super::Gap12::for_surface(full, full, 1.0, 1.495, true).unwrap();
        let pane = Rect::from_min_max(pos2(1350.0, 76.0), pos2(1920.0, 1006.0));
        let model = FriendsModel { friends: [MOCK_FRIEND, MOCK_FRIEND + 1].into_iter()
            .map(|steam_id| FriendRowItem { steam_id, display_name: "Long synthetic name".repeat(6),
                status_text: "Online".into(), status_color: SpPalette::BLUE_8, unread: 3 }).collect() };
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut avatars = Vec::new();
        let mut action = None;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            focus.current = Some(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)));
            focus.begin(ui, None, true);
            (_, action) = draw_friends(ui, &mut focus, pane, style.span(pane), 219.0, 1.495, true,
                Place::Page, &model, Some(style), |_, id, rect| avatars.push((id, rect)));
        });
        output.textures_delta.clear();
        assert_eq!(action, Some(ActivityAction::OpenChat(MOCK_FRIEND + 1)));
        assert_eq!(avatars.len(), 2);
        assert_eq!(avatars[0].0, MOCK_FRIEND);
        assert!((avatars[0].1.left() - 1384.0).abs() < 0.01);
        assert!((avatars[0].1.top() - 285.0).abs() < 1.0);
        assert!((avatars[0].1.width() - 59.0).abs() < 0.01);
        assert!((avatars[1].1.top() - avatars[0].1.top() - 83.0).abs() < 0.01);
    }

    #[test]
    fn w23_friends_compact_geometry_uses_true_presence_and_keeps_real_actions() {
        let s = 1.495;
        let start = 224.51;
        let span = Rangef::new(1380.4, 1889.6);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let playing = Color32::from_rgb(120, 188, 75);
        let away = Color32::from_rgb(28, 163, 248);
        let names = ["First real fixture", "Second real fixture"];
        let states = ["In game", "Away"];
        let model = FriendsModel {
            friends: [playing, away].into_iter().enumerate().map(|(i, status_color)| FriendRowItem {
                steam_id: MOCK_FRIEND + i as u64,
                display_name: names[i].into(),
                status_text: states[i].into(),
                status_color,
                unread: if i == 0 { 3 } else { 0 },
            }).collect(),
        };
        let mut focus = Focus::default();
        let mut avatars = Vec::new();
        let mut bars = Vec::new();
        let mut action = None;
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            avatars.clear();
            focus.current = Some(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)));
            focus.begin(ui, None, true);
            (_, action) = draw_friends(ui, &mut focus, screen, span, start, s, true,
                Place::Page, &model, None, |_, id, rect| avatars.push((id, rect)));
        });
        out.textures_delta.clear();
        assert_eq!(action, Some(ActivityAction::OpenChat(MOCK_FRIEND + 1)));
        assert_eq!(avatars.len(), 2);
        assert_eq!(avatars[0].0, MOCK_FRIEND);
        assert_eq!(avatars[1].0, MOCK_FRIEND + 1);
        assert!((avatars[0].1.width() - 39.0 * s).abs() < 0.01);
        assert!((avatars[0].1.height() - 39.0 * s).abs() < 0.01);
        assert!((avatars[1].1.top() - avatars[0].1.top() - 56.0 * s).abs() < 0.01);
        assert!((avatars[0].1.left() - span.min - 2.0 * s).abs() < 0.01);
        assert!(avatars[0].1.top() < 294.0);
        for entry in &out.shapes {
            if let Shape::Rect(r) = &entry.shape
                && [playing, away].contains(&r.fill)
            {
                bars.push((r.fill, r.rect));
            }
        }
        assert_eq!(bars.len(), 2);
        for (i, (color, bar)) in bars.iter().enumerate() {
            assert_eq!(*color, model.friends[i].status_color);
            assert!((bar.height() - avatars[i].1.height()).abs() < 0.01);
            assert!((bar.left() - avatars[i].1.right() - 3.0 * s).abs() < 0.01);
        }
        for label in ["3", names[0], names[1], states[0], states[1], t!("Friends")] {
            assert!(out.shapes.iter().any(|item| has_text(&item.shape, label)), "missing {label}");
        }
    }

    #[test]
    fn m4_activity_friends_open_only_the_selected_existing_fixture() {
        let model = FriendsModel {
            friends: vec![FriendRowItem {
                steam_id: MOCK_FRIEND,
                display_name: "Offline fixture".into(),
                status_text: "In game".into(),
                status_color: SpPalette::FRIEND_IN_GAME,
                unread: 2,
            }],
        };
        let avatars = std::cell::Cell::new(0);
        let draw = |ui: &Ui, focus: &mut Focus, clip: Rect, span: Rangef, active| {
            draw_friends(
                ui,
                focus,
                clip,
                span,
                0.0,
                1.0,
                active,
                Place::Page,
                &model, None,
                |_, steam_id, rect| {
                    assert_eq!(steam_id, MOCK_FRIEND);
                    assert!(rect.is_positive());
                    avatars.set(avatars.get() + 1);
                },
            )
        };
        let row = Id::unique(("bp-qa-friend", MOCK_FRIEND));
        assert_eq!(
            run(qa_id("friends-page"), true, draw).0,
            Some(ActivityAction::OpenFriendsPage)
        );
        assert_eq!(
            run(row, true, draw).0,
            Some(ActivityAction::OpenChat(MOCK_FRIEND))
        );
        assert_eq!(run(row, false, draw).0, None);
        assert_eq!(
            run(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)), true, draw).0,
            None
        );
        let (_, output) = run(row, true, draw);
        assert!(output.shapes.iter().any(|item| has_text(&item.shape, "2")));
        assert!(
            output
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, "In game"))
        );
        assert_eq!(avatars.get(), 5);
        assert_eq!(model.friends[0].unread, 2);
    }
}
