//! Steam QAM Friends: paint the existing friend snapshot and return only local navigation intents.
//! The account-scoped host owns the friend cache, avatar, chat routes, and B/Guide.

use egui::{Align2, Color32, CornerRadius, Id, Rangef, Rect, Stroke, Ui, pos2, vec2};
use i18n::t;
use model::SteamId;
use ui::widgets as w;

use super::super::super::focus::{Focus, Place};
use super::super::super::paint;
use super::super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::primitives;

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
pub(crate) enum ActivityAction {
    OpenFriendsPage,
    OpenChat(SteamId),
}

fn qa_id(key: &str) -> Id {
    Id::unique(("bp-qa", key))
}

fn record(slot: &mut Option<ActivityAction>, activated: bool, intent: ActivityAction) {
    if activated && slot.is_none() {
        *slot = Some(intent);
    }
}

struct Preview<'a> {
    title: &'a str,
    meta: &'a str,
    status_color: Color32,
    unread_count: usize,
}

struct Rows<'a> {
    ui: &'a Ui,
    focus: &'a mut Focus,
    clip: Rect,
    span: Rangef,
    y: f32,
    scale: f32,
    active: bool,
    place: Place,
}

impl Rows<'_> {
    fn next(&mut self, height: f32) -> Rect {
        let bottom = self.y + paint::row_height(height, self.scale);
        let rect = Rect::from_min_max(pos2(self.span.min, self.y), pos2(self.span.max, bottom));
        self.y = bottom;
        rect
    }

    fn page_button(&mut self, key: &str, title: &str) -> bool {
        let rect = self.next(SpMetrics::FIELD_ROW_HEIGHT);
        primitives::sp_row_action(
            self.ui,
            self.focus,
            qa_id(key),
            rect,
            self.clip,
            title,
            None,
            None,
            false,
            self.scale,
        )
        .activated
            && self.active
    }

    fn note(&mut self, text: &str) {
        let rect = self.next(SpMetrics::FIELD_ROW_HEIGHT);
        primitives::sp_row_info(self.ui.painter(), rect, text, "", self.scale);
    }

    /// Keep registration for scrolling; use only host-projected identity and presence fields.
    fn preview(
        &mut self,
        id: Id,
        height: f32,
        text: Option<Preview<'_>>,
        paint_image: impl FnOnce(&Ui, Rect),
    ) -> bool {
        let rect = self.next(height);
        let hit = self.focus.item(self.ui, id, rect, self.clip, self.place);
        let visible = rect.intersect(self.ui.clip_rect());
        if visible.is_positive() {
            let s = self.scale;
            let p = self.ui.painter().with_clip_rect(visible);
            if hit.focused {
                self.focus.hide_ring();
                p.rect_filled(rect, CornerRadius::same(2), SpPalette::GREYNEUTRAL_8);
            }
            p.line_segment(
                [pos2(rect.left(), rect.bottom()), rect.right_bottom()],
                Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR),
            );
            if let Some(text) = text {
                let size = (46.0 * s).min(rect.height() - 10.0 * s).max(1.0);
                let thumb = Rect::from_center_size(
                    rect.left_center() + vec2(11.0 * s + size * 0.5, 0.0),
                    vec2(size, size),
                );
                if thumb.intersect(visible).is_positive() {
                    paint_image(self.ui, thumb);
                }
                let left = thumb.right() + 10.0 * s;
                let right = rect.right() - 11.0 * s;
                let label_right = if text.unread_count > 0 {
                    let count = if text.unread_count > 99 {
                        "99+".to_owned()
                    } else {
                        text.unread_count.to_string()
                    };
                    let badge = paint::badge(
                        &p,
                        pos2(right, rect.center().y),
                        Align2::RIGHT_CENTER,
                        &count,
                        s,
                        SpPalette::BLUE_8,
                        SpPalette::HIGH_EMPHASIS,
                    );
                    badge.left() - 8.0 * s
                } else {
                    right - 9.0 * s
                };
                let title_w = (label_right - left).max(1.0);
                paint::wrapped(
                    &p,
                    pos2(left, rect.top() + 7.0 * s),
                    text.title,
                    w::font_medium(SpTypography::FIELD_LABEL * s),
                    SpPalette::HIGH_EMPHASIS,
                    title_w,
                    2,
                );
                paint::line(
                    &p,
                    pos2(left, rect.bottom() - 7.0 * s),
                    Align2::LEFT_BOTTOM,
                    text.meta,
                    w::font(SpTypography::ACTIVITY_META * s),
                    text.status_color,
                    title_w,
                );
            }
        }
        self.active && hit.activated
    }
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
        span,
        y: start_y,
        scale: primitives::sanitize_scale(scale),
        active,
        place,
    };
    let mut action = rows
        .page_button("friends-page", t!("Friends"))
        .then_some(ActivityAction::OpenFriendsPage);
    if model.friends.is_empty() {
        rows.note(t!("No friends online"));
    }
    for friend in &model.friends {
        let hit = rows.preview(
            Id::unique(("bp-qa-friend", friend.steam_id)),
            64.0,
            Some(Preview {
                title: &friend.display_name,
                meta: &friend.status_text,
                status_color: friend.status_color,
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

    const MOCK_FRIEND: SteamId = 76561198000000001;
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
                &model,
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
