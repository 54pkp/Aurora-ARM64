//! Production F3 sheet for the ordinary All Games and Installed grids. The
//! real tab and facets decide selection; geometry uses responsive design units.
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
    pub(super) started: bool,
}

pub(super) fn apply_id() -> Id {
    Id::unique("bp-library-apply-filter")
}

pub(super) fn ready_id() -> Id {
    Id::unique("bp-library-ready")
}

pub(super) fn more_filters_id() -> Id {
    Id::unique("gap16-more-filters")
}

fn rating_legend() -> String {
    format!("{}: {} · {} · {} · {}",
        t!("Steam Deck Compatibility"), t!("Verified"), t!("Playable"), t!("Unsupported"), t!("Untested"))
}

pub(super) fn paint_legend(p: &Painter, r: Rect, s: f32) {
    line(p, r.left_center(), r.width(), &rating_legend(), 14.0 * s, MUTED, false);
}

#[derive(Clone, Copy)]
pub(super) struct Profile {
    bounds: Rect,
    unit: f32,
    origin: Pos2,
    pixels_per_point: f32,
}
impl Profile {
    pub(super) fn panel_rect(self, scroll: f32) -> Rect {
        Rect::from_min_max(
            pos2(
                self.origin.x + 337. * self.unit,
                (self.origin.y + 125. * self.unit - scroll).max(self.bounds.top()),
            ),
            self.origin + vec2(1585., 1002.) * self.unit,
        )
    }

    // Idle option rows are presentation inside a group-sized focus target.
    // In edit mode each becomes a target: grow its pitch, not its hitbox,
    // so adjacent pointer rows never overlap on a HiDPI 1080p framebuffer.
    pub(super) fn choice_pitch(self, editing: bool) -> f32 {
        if editing {
            let minimum_points =
                (paint::MIN_HIT_TARGET_PX * self.pixels_per_point).ceil() / self.pixels_per_point;
            55_f32.max(minimum_points / self.unit)
        } else {
            55.
        }
    }
}

/// Explicit install scope takes precedence over the tab's implicit scope.
/// All Games with no scope selected must not claim Installed or set filters.
#[cfg(test)]
pub(super) fn scope_hint(m: &LibraryModel) -> Option<InstallScope> {
    scope_hint_for(m.active_tab, m.install_scope)
}

fn scope_hint_for(tab: LibraryTab, install: InstallScope) -> Option<InstallScope> {
    match (tab, install) {
        (LibraryTab::Installed, InstallScope::All) => Some(InstallScope::InstalledLocal),
        (_, InstallScope::All) => None,
        (_, selected) => Some(selected),
    }
}

pub(super) fn reference(
    ui: &Ui,
    screen: Rect,
    scale: f32,
    allowed: bool,
    m: &LibraryModel,
) -> Option<Profile> {
    if !allowed
        || !m.active_tab.has_gap16_filter_sheet()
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
    let ppp = ui.ctx().pixels_per_point();
    let u = sort_picker_reference(bounds, screen, s, ppp)?.unit;
    // The smallest outer action is 75 design pixels. Nested controls use
    // choice_pitch() while editing. Keep the original accessible fallback for
    // layouts where even the outer action is too small or the panel is clipped.
    if !(1600.0..=2240.0).contains(&(screen.width() * ppp))
        || (75. * u * ppp).floor() / ppp < paint::MIN_HIT_TARGET_PX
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
        pixels_per_point: ppp,
    })
}
#[derive(Clone)]
struct Choice {
    id: Id,
    label: String,
    checked: bool,
    // None means selected by the tab itself, not an editable stored facet.
    action: Option<LibraryAction>,
}
fn choices(group: Group, m: &LibraryModel, selection: &FilterValues) -> Vec<Choice> {
    let mut rows = Vec::new();
    let mut add = |id: Id, label: &str, checked: bool, action| {
        rows.push(Choice {
            id,
            label: label.into(),
            checked,
            action: Some(action),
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
                    selection.categories.contains(&n),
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
                    scope_hint_for(m.active_tab, selection.install).unwrap_or(InstallScope::All) == scope,
                    LibraryAction::SetInstallScope(scope),
                );
            }
            for (played, label) in [(true, t!("Played")), (false, t!("Never played"))] {
                let chosen = selection.played == Some(played);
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
                selection.categories.contains(&18),
                LibraryAction::ToggleCategory(18),
            );
            add(
                drawer_controller_full_id(),
                t!("Full controller support"),
                selection.controller_full,
                LibraryAction::ToggleControllerFull,
            );
        }
        Group::Language => {
            add(
                Id::unique("gap16-all-languages"),
                t!("All languages"),
                selection.language.is_none(),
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
                    selection.language.as_deref() == Some(lang.as_str()),
                    LibraryAction::SetFacetLanguage(Some(lang.clone())),
                );
            }
        }
        Group::Genre => {
            add(
                Id::unique("gap16-all-genres"),
                t!("All"),
                selection.tag.is_none(),
                LibraryAction::ToggleTag(None),
            );
            for tag in &m.available_tags {
                let on = selection
                    .tag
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
    if group == Group::Status
        && m.active_tab == LibraryTab::Installed
        && selection.install == InstallScope::All
    {
        if let Some(row) = rows
            .iter_mut()
            .find(|r| r.id == drawer_scope_id(InstallScope::InstalledLocal))
        {
            row.action = None;
        }
    }
    rows
}
#[cfg(test)]
pub(super) fn scope_row_state(m: &LibraryModel, wanted: InstallScope) -> (bool, bool) {
    let row = choices(Group::Status, m, &FilterValues::from_model(m, None))
        .into_iter()
        .find(|r| r.id == drawer_scope_id(wanted))
        .unwrap();
    (row.checked, row.action.is_some())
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
fn check(p: &Painter, r: Rect, on: bool, u: f32, focused: bool, enabled: bool) {
    p.rect_filled(
        r,
        primitives::corner_radius(3. * u),
        if !enabled {
            Color32::from_rgb(56, 63, 72)
        } else if on {
            CHECK
        } else if focused {
            FOCUS
        } else {
            Color32::from_rgb(20, 25, 30)
        },
    );
    if on {
        let a = r.min;
        let stroke = Stroke::new(3. * u, if enabled { Color32::WHITE } else { MUTED });
        p.line_segment([a + vec2(6., 15.) * u, a + vec2(13., 22.) * u], stroke);
        p.line_segment([a + vec2(13., 22.) * u, a + vec2(25., 8.) * u], stroke);
    }
}
/// Real binary facet, independent of the three catalog compatibility radios.
pub(super) fn ready_choice(
    ui: &Ui, focus: &mut Focus, rect: Rect, clip: Rect, checked: bool, scale: f32,
) -> bool {
    let label = t!("Ready to play");
    let hit = button(ui, focus, ready_id(), rect, clip, label);
    let p = ui.painter().with_clip_rect(rect.intersect(clip).intersect(ui.clip_rect()));
    let box_size = (19.0 * scale).min(rect.height() * 0.66).min(rect.width() * 0.24);
    let box_rect = Rect::from_center_size(
        pos2(rect.left() + 18.0 * scale + box_size / 2.0, rect.center().y), egui::Vec2::splat(box_size),
    );
    p.rect_filled(rect, CornerRadius::ZERO,
        if hit.focused { Color32::WHITE } else { SpPalette::GREYNEUTRAL_6 });
    check(&p, box_rect, checked, box_size / 31.0, hit.focused, ui.is_enabled());
    let text_x = box_rect.right() + 10.0 * scale;
    line(&p, pos2(text_x, rect.center().y), rect.right() - text_x - 8.0 * scale, label,
        16.0 * scale, if hit.focused { SpPalette::FOCUS_INK } else { INK }, false);
    hit.activated && rect.intersect(clip).is_positive()
}

#[cfg(test)]
fn marker() -> Id {
    Id::unique("gap16-installed-filter-return")
}
#[cfg(test)]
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
        ..
    } = profile;
    let touch = if state.w08_controls {
        state.w08_touch.read(ui, profile.panel_rect(state.scroll.pos.max(0.)))
    } else { W08TouchSample::default() };
    touch.apply(&mut state.scroll);
    let p0 = state.scroll.pos.max(0.);
    let panel = profile.panel_rect(p0);
    if draw_reference_sort_picker_shell(ui, bounds, panel) && !touch.blocks_tap {
        state.filter_draft = None;
        return (None, true);
    }
    let body = menu::clipped_child(ui, panel, panel);
    let p = body.painter().with_clip_rect(panel);
    p.rect_filled(panel, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    #[cfg(test)]
    if !state.w08_controls {
        if m.active_tab == LibraryTab::Installed {
            let frame = ui.ctx().cumulative_frame_nr();
            ui.data_mut(|d| d.insert_temp(marker(), frame));
        } else {
            ui.data_mut(|d| d.remove::<u64>(marker()));
        }
    }
    let pos = |x, y| o + vec2(x * u, y * u - p0);
    let rect = |x, y, xx, yy| Rect::from_min_max(pos(x, y), pos(xx, yy));
    let info_id = more_filters_id();
    let first = steamos_filter_id(m.steamos_filter);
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
    let mut stage_ready = None;
    let mut apply = false;
    let live = state.w08_controls.then(|| w08_live_view(ui, m)).flatten();
    let fresh = FilterDraft::fresh(m, live);
    let selection = if state.w08_controls { state.filter_selection(&fresh) } else { fresh.selected.clone() };
    let shown_steamos = selection.steamos;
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
    let [heading, compatible, untested, all] = steamos_filter_labels(i18n::language());
    line(&p, pos(390., 377.), 1138. * u, heading, 31. * u, INK, false);
    for (id, label, facet, top, h, sub) in [
        (steamos_filter_id(SteamOsFilter::Compatible), compatible, Some(SteamOsFilter::Compatible), 401., 75., ""),
        (steamos_filter_id(SteamOsFilter::CompatibleOrUntested), untested, Some(SteamOsFilter::CompatibleOrUntested), 480., 76., ""),
        (steamos_filter_id(SteamOsFilter::All), all, Some(SteamOsFilter::All), 559., 116., ""),
        (
            info_id,
            t!("Use Steam Deck filters|library-filter"),
            None,
            679.,
            115.,
            t!("Open the full library filter and sort controls."),
        ),
    ] {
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
        let x = if facet.is_none() { 417. } else { 478. };
        let y = if h < 90. { top + h * 0.5 } else { top + 38. };
        if let Some(v) = facet {
            let c = pos(436., top + h / 2.);
            p.circle_filled(
                c,
                15. * u,
                if shown_steamos == v {
                    CHECK
                } else {
                    SpPalette::GREYNEUTRAL_2
                },
            );
            if shown_steamos == v {
                p.circle_filled(c, 7. * u, bg);
            }
        }
        line(&p, pos(x, y), (1500. - x) * u, label, 31. * u, ink, false);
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
        if !touch.blocks_tap && hit.is_some_and(|h| h.activated) && r.intersect(panel).is_positive() {
            if let Some(v) = facet {
                if v != shown_steamos {
                    action = Some(LibraryAction::SetSteamOsFilter(v));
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
    // On Installed, the implicit tab scope is real. On the default grid show
    // this row only if the user actually selected an install-scope facet.
    let mut detail_y = 809.;
    if state.w08_controls {
        if let Some(checked) = selection.ready {
            let ready = rect(390., detail_y, 1531., detail_y + 76.);
            if editing.is_none() && ready_choice(&body, &mut state.focus, ready, panel, checked, 1.8 * u) {
                stage_ready = Some(!checked);
            } else if editing.is_some() {
                line(&p, ready.left_center() + vec2(20. * u, 0.), ready.width() - 40. * u,
                    t!("Ready to play"), 28. * u, MUTED, false);
            }
            detail_y += 83.;
        }
        // A rating legend is explanatory ink only: no focus target, cursor,
        // touch response, or mutation alongside the three real radio rows.
        line(&p, pos(401., detail_y + 20.), 1100. * u, &rating_legend(), 26. * u, MUTED, false);
        detail_y += 54.;
    }
    let hint = scope_hint_for(m.active_tab, selection.install);
    if let Some(scope) = hint {
        line(
            &p,
            pos(401., detail_y + 24.),
            1100. * u,
            &format!("{} {}", icons::CHECK, scope.localized_label()),
            26. * u,
            INK,
            false,
        );
    }
    let mut y = detail_y + if hint.is_some() { 55. } else { 0. };
    let apply_slot = state.w08_controls.then(|| rect(390., y, 1531., y + 76.));
    if editing.is_none() && let Some(draft) = state.filter_draft.as_ref()
        && let Some(r) = apply_slot
    {
        let available = state.filter_apply_available(draft);
        let hit = primitives::sp_row_action(&body, &mut state.focus, apply_id(), r, panel,
            t!("Apply"), (!available).then(|| t!("Unavailable")), None, !available, 1.8 * u);
        apply = available && hit.activated && r.intersect(panel).is_positive();
        y += 88.;
    }
    let mut reveal = None;
    for group in Group::ALL {
        let open = editing == Some(group);
        let rows = choices(group, m, &selection);
        let pitch = profile.choice_pitch(open);
        let height = group.height(rows.len(), open) + rows.len() as f32 * (pitch - 55.);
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
                        .find(|row| row.checked && row.action.is_some())
                        .or_else(|| rows.iter().find(|row| row.action.is_some()))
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
                let top = base + i as f32 * pitch;
                let cy = top + pitch / 2.;
                let r = rect(421., top, 1500., top + pitch);
                let enabled = choice.action.is_some();
                let hit = (open && enabled)
                    .then(|| button(&body, &mut state.focus, choice.id, r, panel, &choice.label));
                let selected = hit.as_ref().is_some_and(|h| h.focused);
                if selected {
                    p.rect_filled(r, CornerRadius::ZERO, Color32::WHITE);
                }
                check(
                    &p,
                    rect(443., cy - 16.5, 474., cy + 14.5),
                    choice.checked,
                    u,
                    selected,
                    enabled,
                );
                line(
                    &p,
                    pos(489., cy),
                    985. * u,
                    &choice.label,
                    28. * u,
                    if !enabled {
                        MUTED
                    } else if selected {
                        SpPalette::FOCUS_INK
                    } else {
                        INK
                    },
                    false,
                );
                if hit.is_some_and(|h| h.activated) && r.intersect(panel).is_positive() {
                    action = choice.action.clone();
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
    menu::scroll_body_with_follow(&body, &state.focus, &mut state.scroll, view, content,
        0., true, !touch.blocks_tap);
    if touch.blocks_tap { return (None, false); }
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
    if state.w08_controls {
        if apply {
            return state.filter_apply(ui, live);
        }
        if action.is_none() && stage_ready.is_none() {
            return (None, false);
        }
        state.stage_filter(fresh, action.take(), stage_ready, m.active_filter_count > 0);
        // Keep an expanded group available for multi-check; B returns to the
        // shared draft, while B on the main sheet leaves everything untouched.
        if editing.is_none() && state.filter_draft.is_some() {
            state.focus.current = Some(apply_id());
            if let Some(r) = apply_slot {
                state.scroll.reveal(r.top() - view.top() + p0, r.bottom() - view.top() + p0,
                    view.height(), 0.0);
                state.scroll.clamp(content + 88. * u, view.height());
            }
        }
        ui.ctx().request_repaint();
        return (None, false);
    }
    (action, false)
}

/// Same actual modal/facet controls at 100–150%, compact and high contrast.
/// Native row activation is immediate *in-memory*; B/outside never applies
/// a staged draft. Reference proportions are visually derived from the local
/// official filter-open capture; no screenshot asset or private title used.
pub(super) fn draw_centered_live(state:&mut LibraryFilterDrawerState,ui:&mut Ui,screen:Rect,
    scale:f32,m:&LibraryModel)->(Option<LibraryAction>,bool) {
    if !primitives::rect_is_finite(screen){return (None,false);}
    let s=primitives::sanitize_scale(scale);
    let bounds=Rect::from_min_max(pos2(screen.left(),(screen.top()+chrome::header_height(screen,s)).min(screen.bottom())),screen.max).intersect(ui.clip_rect());
    if !bounds.is_positive(){return (None,false);}
    let width=(screen.width()*0.488).max((376.0*s).min(bounds.width()*0.92)).min(bounds.width()*0.94);
    let top=(screen.top()+screen.height()*0.084).max(bounds.top());
    let panel=Rect::from_min_max(pos2(bounds.center().x-width*0.5,top),pos2(bounds.center().x+width*0.5,bounds.bottom()));
    if !panel.is_positive(){return (None,false);}
    let first=steamos_filter_id(m.steamos_filter);
    let opening=!state.gap16.started;
    if opening{state.gap16.started=true;state.focus.current=Some(first);state.scroll=Scroller::default();}
    let touch=if state.w08_controls { state.w08_touch.read(ui,panel) } else { W08TouchSample::default() };
    touch.apply(&mut state.scroll);
    let shell=primitives::sp_modal_shell(ui,bounds,panel,1.0,None,s);
    if shell.dismissed_outside && !touch.blocks_tap{return (None,true);}
    let p=ui.painter().with_clip_rect(panel.intersect(bounds));
    p.rect_filled(panel,CornerRadius::ZERO,Color32::from_rgb(16,22,29));
    let inset=(width*0.059).max(12.0*s).min(width*0.13);
    let viewport=Rect::from_min_max(panel.min+vec2(inset,12.0*s),panel.max-vec2(inset,0.0)).intersect(bounds);
    if !viewport.is_positive(){return (None,false);}
    let body=menu::clipped_child(ui,viewport,viewport);
    let paintp=body.painter().with_clip_rect(viewport);
    let raw_dir=state.dir.take();
    let dir=raw_dir.filter(|d|matches!(d,Dir::Up|Dir::Down));
    let press=std::mem::take(&mut state.press);
    state.focus.begin_drawer(&body,dir,!opening&&raw_dir.is_none()&&press&&!touch.blocks_tap,|_|false,false);
    let scroll=state.scroll.pos.max(0.0);
    let start=viewport.top()-scroll;
    let mut y=start+8.0*s;
    let row_h=(36.0*s).max(paint::MIN_HIT_TARGET_PX);
    let gap=6.0*s;
    let high=is_high_contrast_ctx(ui.ctx());
    let normal=if high{Color32::WHITE}else{INK};
    let mut action=None;
    let title=w::font_bold(25.0*s);
    paint::line(&paintp,pos2(viewport.left(),y),Align2::LEFT_TOP,t!("Library filters|library-filter"),title,Color32::WHITE,viewport.width());
    y+=34.0*s;
    let info=paint::wrapped(&paintp,pos2(viewport.left(),y),
        t!("Choose which games to show in your library and collections."),w::font(15.0*s),MUTED,viewport.width(),4);
    y=info.bottom()+18.0*s;
    let [heading,compatible,untested,all]=steamos_filter_labels(i18n::language());
    line(&paintp,pos2(viewport.left(),y+12.0*s),viewport.width(),heading,17.0*s,normal,false);
    y+=26.0*s;
    for (mode,label) in SteamOsFilter::MODES.into_iter().zip([compatible,untested,all]){
        let chosen=m.steamos_filter==mode;
        let desc=match mode{
            SteamOsFilter::Compatible=>t!("Show only games compatible with SteamOS."),
            SteamOsFilter::CompatibleOrUntested=>t!("Show compatible and untested games."),
            SteamOsFilter::All=>t!("Show all games, including those that may not run well on SteamOS."),
        };
        let h=if chosen{row_h+24.0*s}else{row_h};
        let r=Rect::from_min_size(pos2(viewport.left(),y),vec2(viewport.width(),h));
        let hit=button(&body,&mut state.focus,steamos_filter_id(mode),r,viewport,label);
        let focused=hit.focused;
        paintp.rect_filled(r,CornerRadius::ZERO,if focused{Color32::WHITE}else{SpPalette::GREYNEUTRAL_6});
        let ink=if focused{SpPalette::FOCUS_INK}else{normal};
        let c=pos2(r.left()+16.0*s,r.center().y);
        paintp.circle_filled(c,8.0*s,if chosen{CHECK}else{SpPalette::GREYNEUTRAL_2});
        if chosen{paintp.circle_filled(c,4.0*s,if focused{Color32::WHITE}else{SpPalette::GREYNEUTRAL_6});}
        line(&paintp,pos2(r.left()+34.0*s,r.top()+row_h*0.5),r.width()-47.0*s,label,17.0*s,ink,false);
        if chosen{line(&paintp,pos2(r.left()+34.0*s,r.bottom()-12.0*s),r.width()-44.0*s,desc,13.0*s,if focused{FOCUS}else{MUTED},false);}
        if !opening&&hit.activated&&!chosen&&action.is_none(){action=Some(LibraryAction::SetSteamOsFilter(mode));}
        y=r.bottom()+2.0*s;
    }
    let deck=Rect::from_min_size(pos2(viewport.left(),y),vec2(viewport.width(),row_h+22.0*s));
    let deck_label=t!("Use Steam Deck filters|library-filter");
    let hit=button(&body,&mut state.focus,Id::unique("bp-filter-deck-options"),deck,viewport,deck_label);
    paintp.rect_filled(deck,CornerRadius::ZERO,if hit.focused{Color32::WHITE}else{SpPalette::GREYNEUTRAL_6});
    line(&paintp,deck.left_top()+vec2(12.0*s,16.0*s),deck.width()-20.0*s,deck_label,16.0*s,if hit.focused{FOCUS}else{normal},false);
    line(&paintp,deck.left_top()+vec2(12.0*s,40.0*s),deck.width()-20.0*s,t!("Steam Deck ratings may not apply to your device."),
        13.0*s,if hit.focused{FOCUS}else{MUTED},false);
    if !opening&&!touch.blocks_tap&&hit.activated&&action.is_none(){state.gap16.advanced=!state.gap16.advanced;}
    y=deck.bottom()+gap;
    let mut ready_change=None;
    if state.w08_controls {
        if let Some(view)=w08_live_view(ui,m) {
            let ready=Rect::from_min_size(pos2(viewport.left(),y),vec2(viewport.width(),row_h));
            if ready_choice(&body,&mut state.focus,ready,viewport,view.ready,s)
                && !opening && !touch.blocks_tap && action.is_none() {
                ready_change=Some(W08View{ready:!view.ready,..view});
            }
            y=ready.bottom()+gap;
        }
        line(&paintp,pos2(viewport.left(),y+10.0*s),viewport.width(),&rating_legend(),13.0*s,MUTED,false);
        y+=24.0*s;
    }
    let mut checkbox=|state:&mut LibraryFilterDrawerState,y:&mut f32,row:Choice| {
        let r=Rect::from_min_size(pos2(viewport.left()+10.0*s,*y),vec2((viewport.width()-20.0*s).max(1.0),row_h));
        let hit=row.action.as_ref().map(|_|button(&body,&mut state.focus,row.id,r,viewport,&row.label));
        let focused=hit.as_ref().is_some_and(|h|h.focused);
        if focused{paintp.rect_filled(r,CornerRadius::ZERO,Color32::WHITE);}
        let u=(s*0.72).min(r.height()/32.0);
        check(&paintp,Rect::from_center_size(pos2(r.left()+15.0*s,r.center().y),vec2(30.0*u,30.0*u)),row.checked,u,focused,row.action.is_some());
        line(&paintp,pos2(r.left()+34.0*s,r.center().y),r.width()-40.0*s,&row.label,15.0*s,
            if focused{FOCUS}else{normal},false);
        if !opening&&hit.is_some_and(|h|h.activated)&&action.is_none(){action=row.action;}
        *y=r.bottom()+2.0*s;
    };
    // The centered sheet is a live memory-only view, not a staged draft.
    let selection=FilterValues::from_model(m,None);
    let installed=scope_hint_for(m.active_tab,selection.install)==Some(InstallScope::InstalledLocal);
    checkbox(state,&mut y,Choice{id:drawer_scope_id(InstallScope::InstalledLocal),label:InstallScope::InstalledLocal.localized_label().into(),
        checked:installed,action:if m.active_tab==LibraryTab::Installed&&selection.install==InstallScope::All{None}
        else{Some(LibraryAction::SetInstallScope(if installed{InstallScope::All}else{InstallScope::InstalledLocal}))}});
    if state.gap16.advanced {
        for (mode,id,label) in [(DeckFilter::Verified,drawer_deck_verified_id(),t!("Deck Verified")),
            (DeckFilter::PlayableOrVerified,drawer_deck_playable_id(),t!("Deck Playable"))] {
            checkbox(state,&mut y,Choice{id,label:label.into(),checked:m.deck_filter==mode,action:Some(LibraryAction::ToggleDeckFilter(mode))});
        }
    }
    for group in Group::ALL {
        let rows=choices(group,m,&selection);
        let rows:Vec<_>=rows.into_iter().filter(|row|row.id!=drawer_scope_id(InstallScope::InstalledLocal)
            && !matches!(&row.action,Some(LibraryAction::ToggleCategory(44)))).collect();
        if rows.is_empty(){continue;}
        let h=(30.0*s)+rows.len() as f32*(row_h+2.0*s)+12.0*s;
        let panel_group=Rect::from_min_size(pos2(viewport.left(),y),vec2(viewport.width(),h));
        paintp.rect_filled(panel_group,CornerRadius::ZERO,SpPalette::GREYNEUTRAL_6);
        line(&paintp,pos2(viewport.left()+12.0*s,y+15.0*s),viewport.width()-24.0*s,group.title(),17.0*s,normal,false);
        y+=32.0*s;
        for row in rows{checkbox(state,&mut y,row);}
        y=panel_group.bottom()+gap;
    }
    drop(checkbox);
    let clear=Rect::from_min_size(pos2(viewport.left(),y),vec2(viewport.width(),row_h));
    let hit=primitives::sp_row_action(&body,&mut state.focus,drawer_clear_filters_id(),clear,viewport,t!("Clear filters"),None,None,false,s);
    if !opening&&hit.activated&&action.is_none(){action=Some(LibraryAction::ClearFilters);}
    y=clear.bottom()+12.0*s;
    state.focus.end(&[first],drawer_clear_filters_id());
    menu::scroll_body_with_follow(&body,&state.focus,&mut state.scroll,viewport,(y-start).max(0.0),0.0,true,!touch.blocks_tap);
    if touch.blocks_tap || opening { return (None,false); }
    // Scope was validated by the owning overlay before any live control.
    // Ready remains a single explicit memory-only change for the same W08 view.
    if action.is_none() {
        if let Some(view)=ready_change {
            w08_store_view(ui,view);
            ui.ctx().request_repaint();
        }
    }
    (action,false)
}
