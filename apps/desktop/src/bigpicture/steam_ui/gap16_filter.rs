//! W196 gap16 F3. The measured 1920-wide sheet consumes only the real Installed
//! library model. Coordinates are design units, not screenshot pixels or art.
use super::*;

const INK: Color32 = Color32::from_rgb(196, 199, 201);
const MUTED: Color32 = Color32::from_rgb(150, 157, 164);
const FOCUS: Color32 = Color32::from_rgb(61, 68, 80);
const CHECK: Color32 = Color32::from_rgb(21, 158, 240);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Group {
    Mode,
    Status,
    Hardware,
    Features,
    Language,
    Genre,
}
impl Group {
    const ALL: [Self; 6] = [
        Self::Mode,
        Self::Status,
        Self::Hardware,
        Self::Features,
        Self::Language,
        Self::Genre,
    ];
    pub(super) fn id(self) -> Id {
        Id::unique(("gap16-filter-group", self))
    }
    fn title(self) -> &'static str {
        match self {
            Self::Mode => t!("Game Modes"),
            Self::Status => t!("Game status|library-filter"),
            Self::Hardware => t!("Hardware support|library-filter"),
            Self::Features => t!("Game features|library-filter"),
            Self::Language => t!("Language"),
            Self::Genre => t!("Genre"),
        }
    }
    fn height(self, count: usize, editing: bool) -> f32 {
        match self {
            Self::Mode => 341.,
            Self::Status | Self::Features => 396.,
            Self::Hardware => 426.,
            Self::Language | Self::Genre if !editing => 208.,
            Self::Language | Self::Genre => 130. + count.max(1) as f32 * 55.,
        }
    }
}
#[derive(Default)]
pub(super) struct Navigation {
    pub(super) edit: Option<Group>,
    pub(super) advanced: bool,
    started: bool,
}
#[derive(Clone, Copy)]
pub(super) struct Profile {
    bounds: Rect,
    unit: f32,
    origin: Pos2,
}

pub(super) fn reference(
    ui: &Ui,
    screen: Rect,
    scale: f32,
    allowed: bool,
    m: &LibraryModel,
) -> Option<Profile> {
    if !allowed
        || m.active_tab != LibraryTab::Installed
        || m.search_open
        || !m.search_query.is_empty()
        || m.drilled_collection.is_some()
        || !ui.is_enabled()
        || !ui.is_visible()
        || is_high_contrast_ctx(ui.ctx())
    {
        return None;
    }
    let s = primitives::sanitize_scale(scale);
    let bounds = Rect::from_min_max(
        pos2(
            screen.left(),
            screen.top() + chrome::header_height(screen, s),
        ),
        screen.max,
    )
    .intersect(ui.clip_rect());
    let u = sort_picker_reference(bounds, screen, s, ui.ctx().pixels_per_point())?.unit;
    // A standard 55-design-pixel checkbox must still meet the logical hit floor.
    if !(1600.0..=2240.0).contains(&(screen.width() * ui.ctx().pixels_per_point()))
        || 55. * u < paint::MIN_HIT_TARGET_PX
    {
        return None;
    }
    let nominal = Rect::from_min_max(
        screen.min + vec2(337., 125.) * u,
        screen.min + vec2(1585., 1002.) * u,
    );
    if !bounds.contains_rect(nominal) {
        return None;
    }
    Some(Profile {
        bounds,
        unit: u,
        origin: screen.min,
    })
}
#[derive(Clone)]
struct Choice {
    id: Id,
    label: String,
    checked: bool,
    action: LibraryAction,
}
fn choices(group: Group, m: &LibraryModel) -> Vec<Choice> {
    let mut rows = Vec::new();
    let mut add = |id: Id, label: &str, checked: bool, action| {
        rows.push(Choice {
            id,
            label: label.into(),
            checked,
            action,
        })
    };
    let cat = |n: u32| Id::unique(("gap16-category", n));
    match group {
        Group::Mode | Group::Features => {
            let items: &[(u32, &str)] = if group == Group::Mode {
                &[
                    (2, t!("Single-player")),
                    (1, t!("Multi-player")),
                    (9, t!("Co-op")),
                    (24, t!("Shared/split screen")),
                ]
            } else {
                &[
                    (29, t!("Steam Trading Cards")),
                    (30, t!("Workshop")),
                    (22, t!("Achievements")),
                    (44, t!("Remote Play Together")),
                    (23, t!("Steam Cloud")),
                ]
            };
            for &(n, label) in items {
                add(
                    cat(n),
                    label,
                    m.gap16_facets.categories.contains(&n),
                    LibraryAction::ToggleCategory(n),
                );
            }
        }
        Group::Status => {
            for scope in [
                InstallScope::All,
                InstallScope::InstalledLocal,
                InstallScope::NotInstalled,
            ] {
                add(
                    drawer_scope_id(scope),
                    scope.localized_label(),
                    m.install_scope == scope,
                    LibraryAction::SetInstallScope(scope),
                );
            }
            for (played, label) in [(true, t!("Played")), (false, t!("Never played"))] {
                let chosen = m.gap16_facets.played == Some(played);
                add(
                    Id::unique(("gap16-played", played)),
                    label,
                    chosen,
                    LibraryAction::SetPlayed((!chosen).then_some(played)),
                );
            }
        }
        Group::Hardware => {
            add(
                cat(18),
                t!("Partial controller support"),
                m.gap16_facets.categories.contains(&18),
                LibraryAction::ToggleCategory(18),
            );
            add(
                drawer_controller_full_id(),
                t!("Full controller support"),
                m.controller_full_only,
                LibraryAction::ToggleControllerFull,
            );
        }
        Group::Language => {
            add(
                Id::unique("gap16-all-languages"),
                t!("All languages"),
                m.gap16_facets.language.is_none(),
                LibraryAction::SetFacetLanguage(None),
            );
            for lang in &m.gap16_languages {
                let label = i18n::Lang::ALL
                    .into_iter()
                    .find(|l| l.steam_name().eq_ignore_ascii_case(lang))
                    .map_or(lang.as_str(), |l| l.native_name());
                add(
                    Id::unique(("gap16-language", lang)),
                    label,
                    m.gap16_facets.language.as_deref() == Some(lang.as_str()),
                    LibraryAction::SetFacetLanguage(Some(lang.clone())),
                );
            }
        }
        Group::Genre => {
            add(
                Id::unique("gap16-all-genres"),
                t!("All"),
                m.selected_tag.is_none(),
                LibraryAction::ToggleTag(None),
            );
            for tag in &m.available_tags {
                let on = m
                    .selected_tag
                    .as_deref()
                    .is_some_and(|v| v.eq_ignore_ascii_case(tag));
                add(
                    drawer_tag_id(tag),
                    tag,
                    on,
                    LibraryAction::ToggleTag((!on).then(|| tag.clone())),
                );
            }
        }
    }
    rows
}
fn line(p: &Painter, at: Pos2, width: f32, label: &str, size: f32, color: Color32, bold: bool) {
    paint::line(
        p,
        at,
        Align2::LEFT_CENTER,
        label,
        if bold {
            w::font_bold(size)
        } else {
            w::font(size)
        },
        color,
        width.max(1.),
    );
}
fn button(ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, text: &str) -> Hit {
    let hit = focus.item(ui, id, rect, clip, Place::Page);
    if let Some(r) = hit.response.as_ref() {
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text));
        let _ = r.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    hit
}
fn check(p: &Painter, r: Rect, on: bool, u: f32, focused: bool) {
    p.rect_filled(
        r,
        primitives::corner_radius(3. * u),
        if on {
            CHECK
        } else if focused {
            FOCUS
        } else {
            Color32::from_rgb(20, 25, 30)
        },
    );
    if on {
        let a = r.min;
        let stroke = Stroke::new(3. * u, Color32::WHITE);
        p.line_segment([a + vec2(6., 15.) * u, a + vec2(13., 22.) * u], stroke);
        p.line_segment([a + vec2(13., 22.) * u, a + vec2(25., 8.) * u], stroke);
    }
}
fn marker() -> Id {
    Id::unique("gap16-installed-filter-return")
}
pub(super) fn paint_return_chip(
    ui: &Ui,
    m: &LibraryModel,
    left: f32,
    strip: Rect,
    unit: Option<f32>,
) -> bool {
    let Some(u) = unit else { return false };
    let id = marker();
    let frame = ui.ctx().cumulative_frame_nr();
    if !ui.is_enabled()
        || m.active_tab != LibraryTab::Installed
        || m.active_filter_count != 0
        || m.sort_mode != LibrarySortMode::Title
        || m.search_open
        || !m.search_query.is_empty()
        || !ui
            .data(|d| d.get_temp::<u64>(id))
            .is_some_and(|n| n <= frame && frame - n <= 1)
    {
        return false;
    }
    ui.data_mut(|d| d.insert_temp(id, frame));
    let p = ui.painter().with_clip_rect(strip.intersect(ui.clip_rect()));
    let label = InstallScope::InstalledLocal.localized_label();
    let size = w::font(24. * u);
    let width = (p.layout_no_wrap(label.into(), size, INK).size().x + 24. * u)
        .max(150. * u)
        .min(strip.width());
    let r = Rect::from_center_size(
        pos2(left + width / 2., strip.center().y),
        vec2(width, (48. * u).min(strip.height())),
    );
    p.rect_filled(
        r,
        primitives::corner_radius(6. * u),
        Color32::from_rgb(37, 44, 49),
    );
    line(
        &p,
        r.left_center() + vec2(10. * u, 0.),
        width - 20. * u,
        label,
        24. * u,
        INK,
        false,
    );
    true
}
pub(super) fn draw(
    state: &mut LibraryFilterDrawerState,
    ui: &mut Ui,
    _screen: Rect,
    profile: Profile,
    m: &LibraryModel,
) -> (Option<LibraryAction>, bool) {
    let Profile {
        bounds,
        unit: u,
        origin: o,
    } = profile;
    let p0 = state.scroll.pos.max(0.);
    let max = o + vec2(1585., 1002.) * u;
    let panel = Rect::from_min_max(
        pos2(o.x + 337. * u, (o.y + 125. * u - p0).max(bounds.top())),
        max,
    );
    if draw_reference_sort_picker_shell(ui, bounds, panel) {
        return (None, true);
    }
    let body = menu::clipped_child(ui, panel, panel);
    let p = body.painter().with_clip_rect(panel);
    p.rect_filled(panel, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    let frame = ui.ctx().cumulative_frame_nr();
    ui.data_mut(|d| d.insert_temp(marker(), frame));
    let pos = |x, y| o + vec2(x * u, y * u - p0);
    let rect = |x, y, xx, yy| Rect::from_min_max(pos(x, y), pos(xx, yy));
    let any_id = Id::unique("gap16-deck-any");
    let info_id = Id::unique("gap16-more-filters");
    let first = match m.deck_filter {
        DeckFilter::Any => any_id,
        DeckFilter::Verified => drawer_deck_verified_id(),
        DeckFilter::PlayableOrVerified => drawer_deck_playable_id(),
    };
    let opening = !state.gap16.started;
    if opening {
        state.gap16.started = true;
        state.focus.current = Some(first);
    }
    let dir = state
        .dir
        .take()
        .filter(|d| matches!(d, Dir::Up | Dir::Down));
    let press = std::mem::take(&mut state.press);
    state.focus.begin_drawer(
        &body,
        dir,
        !opening && dir.is_none() && press,
        |_| false,
        false,
    );
    let editing = state.gap16.edit;
    let mut next_edit = None;
    let mut action = None;
    line(
        &p,
        pos(390., 204.),
        1138. * u,
        t!("Library filters|library-filter"),
        48. * u,
        Color32::WHITE,
        true,
    );
    line(
        &p,
        pos(390., 272.),
        1138. * u,
        t!("Choose which games to show in your library and collections."),
        28. * u,
        MUTED,
        false,
    );
    line(
        &p,
        pos(390., 377.),
        1138. * u,
        t!("Steam Deck compatibility|library-filter"),
        31. * u,
        INK,
        false,
    );
    for (idx, (id, label, facet, top, h, sub)) in [
        (
            drawer_deck_verified_id(),
            t!("Deck Verified"),
            Some(DeckFilter::Verified),
            401.,
            75.,
            "",
        ),
        (
            drawer_deck_playable_id(),
            t!("Deck Playable"),
            Some(DeckFilter::PlayableOrVerified),
            480.,
            76.,
            "",
        ),
        (
            any_id,
            t!("All Games"),
            Some(DeckFilter::Any),
            559.,
            116.,
            t!("Show games regardless of their Steam Deck rating."),
        ),
        (
            info_id,
            t!("Use Steam Deck filters|library-filter"),
            None,
            679.,
            115.,
            t!("Open the full library filter and sort controls."),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let r = rect(390., top, 1531., top + h);
        let hit = editing
            .is_none()
            .then(|| button(&body, &mut state.focus, id, r, panel, label));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        let bg = if focused {
            Color32::WHITE
        } else {
            SpPalette::GREYNEUTRAL_6
        };
        let ink = if focused { SpPalette::FOCUS_INK } else { INK };
        p.rect_filled(r, CornerRadius::ZERO, bg);
        let x = if idx == 3 { 417. } else { 478. };
        let y = if h < 90. { top + h * 0.5 } else { top + 38. };
        if let Some(v) = facet {
            let c = pos(436., top + h / 2.);
            p.circle_filled(
                c,
                15. * u,
                if m.deck_filter == v {
                    CHECK
                } else {
                    SpPalette::GREYNEUTRAL_2
                },
            );
            if m.deck_filter == v {
                p.circle_filled(c, 7. * u, bg);
            }
        }
        // Accepted Deck-rating symbols use geometry, never a capture. Unknown/missing
        // metadata is included only by All. They are explanatory, not extra controls.
        if facet.is_some() {
            let cy = top + h * 0.5;
            let c = pos(1389., cy);
            p.circle_filled(c, 16. * u, CHECK);
            let st = Stroke::new(3.5 * u, bg);
            p.line_segment([c + vec2(-8., 0.) * u, c + vec2(-2., 6.) * u], st);
            p.line_segment([c + vec2(-2., 6.) * u, c + vec2(9., -7.) * u], st);
            for (i, mark) in ["!", "⋯"].into_iter().enumerate() {
                let c = pos(1431. + i as f32 * 42., cy);
                let tone = if idx > i {
                    ink
                } else {
                    Color32::from_rgb(78, 83, 89)
                };
                p.circle_stroke(c, 15. * u, Stroke::new(3. * u, tone));
                p.text(c, Align2::CENTER_CENTER, mark, w::font_bold(21. * u), tone);
            }
        }
        let right = if facet.is_some() { 1354. } else { 1500. };
        line(&p, pos(x, y), (right - x) * u, label, 31. * u, ink, false);
        if !sub.is_empty() {
            line(
                &p,
                pos(x, top + 85.),
                (1500. - x) * u,
                sub,
                25. * u,
                if focused { FOCUS } else { MUTED },
                false,
            );
        }
        if hit.is_some_and(|h| h.activated) && r.intersect(panel).is_positive() {
            if let Some(v) = facet {
                if v != m.deck_filter {
                    action = Some(LibraryAction::ToggleDeckFilter(v));
                }
            } else {
                state.gap16.advanced = true;
                state.scroll = Default::default();
                state.focus = Default::default();
                state.focus.current = Some(drawer_deck_verified_id());
                ui.ctx().request_repaint();
                return (None, false);
            }
        }
    }
    // Status from the tab itself (not a stored filter and never a fabricated count).
    line(
        &p,
        pos(401., 833.),
        1100. * u,
        &format!(
            "{} {}",
            icons::CHECK,
            InstallScope::InstalledLocal.localized_label()
        ),
        26. * u,
        INK,
        false,
    );
    let mut y = 864.;
    let mut reveal = None;
    for group in Group::ALL {
        let open = editing == Some(group);
        let rows = choices(group, m);
        let height = group.height(rows.len(), open);
        let card = rect(390., y, 1531., y + height);
        let section = editing.is_none().then(|| {
            button(
                &body,
                &mut state.focus,
                group.id(),
                card,
                panel,
                group.title(),
            )
        });
        let hot = open || section.as_ref().is_some_and(|h| h.focused);
        if hot {
            p.rect_filled(
                card.expand(6. * u),
                CornerRadius::ZERO,
                Color32::from_rgb(76, 82, 87),
            );
            p.rect_filled(
                card.expand(4. * u),
                CornerRadius::ZERO,
                Color32::from_rgb(26, 30, 36),
            );
        }
        p.rect_filled(
            card,
            CornerRadius::ZERO,
            if hot { FOCUS } else { SpPalette::GREYNEUTRAL_6 },
        );
        line(
            &p,
            pos(421., y + 52.),
            1080. * u,
            group.title(),
            34. * u,
            INK,
            false,
        );
        if let Some(hit) = section {
            if hit.focused && state.focus.moved {
                reveal = Some((
                    card,
                    if group == Group::Mode {
                        52. * u
                    } else {
                        114. * u
                    },
                ));
            }
            if hit.activated && card.intersect(panel).is_positive() {
                next_edit = Some((
                    group,
                    rows.iter()
                        .find(|row| row.checked)
                        .or_else(|| rows.first())
                        .map(|row| row.id),
                ));
            }
        }
        let selector = matches!(group, Group::Language | Group::Genre);
        if group == Group::Hardware || (selector && !open) {
            let r = rect(421., y + 96., 1500., y + 172.);
            p.rect_filled(
                r,
                CornerRadius::ZERO,
                if hot {
                    Color32::from_rgb(90, 96, 106)
                } else {
                    Color32::from_rgb(68, 70, 77)
                },
            );
            let selected = rows
                .iter()
                .find(|row| row.checked)
                .map(|row| row.label.as_str())
                .unwrap_or(t!("Any"));
            let label = if group == Group::Hardware {
                t!("Controller")
            } else {
                selected
            };
            line(
                &p,
                r.left_center() + vec2(30. * u, 0.),
                995. * u,
                label,
                30. * u,
                INK,
                false,
            );
            if selector {
                let c = r.right_center() - vec2(35. * u, 0.);
                p.add(Shape::convex_polygon(
                    vec![
                        c + vec2(-7., -3.) * u,
                        c + vec2(7., -3.) * u,
                        c + vec2(0., 4.) * u,
                    ],
                    INK,
                    Stroke::NONE,
                ));
            }
        }
        if !selector || open {
            let base = y + 91. + if group == Group::Hardware { 86. } else { 0. };
            for (i, choice) in rows.iter().enumerate() {
                let top = base + i as f32 * 55.;
                let r = rect(421., top, 1500., top + 55.);
                let hit = open
                    .then(|| button(&body, &mut state.focus, choice.id, r, panel, &choice.label));
                let selected = hit.as_ref().is_some_and(|h| h.focused);
                if selected {
                    p.rect_filled(r, CornerRadius::ZERO, Color32::WHITE);
                }
                check(
                    &p,
                    rect(443., top + 11., 474., top + 42.),
                    choice.checked,
                    u,
                    selected,
                );
                line(
                    &p,
                    pos(489., top + 27.5),
                    985. * u,
                    &choice.label,
                    28. * u,
                    if selected { SpPalette::FOCUS_INK } else { INK },
                    false,
                );
                if hit.is_some_and(|h| h.activated) && r.intersect(panel).is_positive() {
                    action = Some(choice.action.clone());
                }
            }
        }
        y += height + 15.;
    }
    let clear = rect(390., y, 1531., y + 75.);
    let hit = editing.is_none().then(|| {
        button(
            &body,
            &mut state.focus,
            drawer_clear_filters_id(),
            clear,
            panel,
            t!("Clear filters"),
        )
    });
    let hot = hit.as_ref().is_some_and(|h| h.focused);
    p.rect_filled(
        clear,
        CornerRadius::ZERO,
        if hot {
            Color32::WHITE
        } else {
            SpPalette::GREYNEUTRAL_6
        },
    );
    line(
        &p,
        clear.left_center() + vec2(30. * u, 0.),
        1000. * u,
        t!("Clear filters"),
        30. * u,
        if hot { SpPalette::FOCUS_INK } else { INK },
        false,
    );
    if hit.is_some_and(|h| h.activated) && clear.intersect(panel).is_positive() {
        action = Some(LibraryAction::ClearFilters);
    }
    state.focus.hide_ring();
    state.focus.end(&[first], first);
    // The scrolling region always starts below the real header, even during the top inset transition.
    let view = Rect::from_min_max(pos2(panel.left(), bounds.top()), panel.max);
    let content = (o.y + (y + 104.) * u - bounds.top()).max(view.height());
    menu::scroll_body(
        &body,
        &state.focus,
        &mut state.scroll,
        view,
        content,
        0.,
        true,
    );
    if let Some((card, trail)) = reveal {
        state.scroll.reveal(
            card.top() - view.top() + p0,
            card.bottom() - view.top() + p0 + trail,
            view.height(),
            0.,
        );
        state.scroll.clamp(content, view.height());
        ui.ctx().request_repaint();
    }
    if let Some((group, target)) = next_edit {
        state.gap16.edit = Some(group);
        state.focus.current = target.or(Some(group.id()));
        ui.ctx().request_repaint();
    }
    (action, false)
}
