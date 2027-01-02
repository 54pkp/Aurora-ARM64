//! Production F3 sheet for the ordinary All Games and Installed grids. The
//! real tab and facets decide selection; geometry uses responsive design units.
use super::*;
#[path = "gap16_filter/language_names.rs"]
mod language_names;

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
    pub(super) suppress_input: bool,
    pub(super) reveal: Option<Id>,
    anchors: [Option<Id>; 6],
    choice_order: [Vec<Id>; 6],
    layout_anchor: Option<(Id, f32)>,
    language_locale: Option<i18n::Lang>,
    steamos_taps: [SteamosRadioTap; 3],
    live_scope: Option<FilterDrawerScope>,
    live_input: FilterDrawerInput,
    footer_front_frame: Option<u64>,
    manual_scroll: bool,
    scroll_extent: Option<(Rect, f32)>,
    painted_layout: Option<(Rect, FilterUnits, f32)>,
}

#[derive(Debug, PartialEq, Eq)]
struct FilterDrawerScope {
    visit: Option<FilterScope>,
    tab: LibraryTab,
    collection: Option<CollectionKey>,
    query: (bool, String),
    sort: (LibrarySortMode, Option<LibrarySortMode>),
}

#[derive(Clone, Copy)]
struct FilterHint {
    frame: u64,
    scope: FilterScope,
    family: GlyphFamily,
}

fn filter_hint_key(ui: &Ui) -> Id {
    Id::new(("filter-device-hint", ui.ctx().viewport_id()))
}

pub(super) fn publish_filter_hint(ui: &Ui, model: &LibraryModel, keyboard: bool, family: GlyphFamily) {
    let hint = model.filter_scope.filter(|_| ui.ctx().viewport_id() == egui::ViewportId::ROOT)
        .and_then(|scope| {
            let family = if keyboard { GlyphFamily::Keyboard } else if family != GlyphFamily::Keyboard {
                family
            } else { return None; };
            Some(FilterHint { frame: ui.ctx().cumulative_frame_nr(), scope, family })
        });
    let key = filter_hint_key(ui);
    ui.data_mut(|d| match hint {
        Some(hint) => { d.insert_temp(key, hint); }
        None => d.remove::<FilterHint>(key),
    });
}

fn live_filter_hint(ui: &Ui, model: &LibraryModel) -> Option<GlyphFamily> {
    let key = filter_hint_key(ui);
    ui.data(|d| d.get_temp::<FilterHint>(key))
        .filter(|hint| hint.frame == ui.ctx().cumulative_frame_nr() && Some(hint.scope) == model.filter_scope)
        .map(|hint| hint.family)
}

impl FilterDrawerScope {
    fn of(model: &LibraryModel) -> Self {
        Self {
            visit: model.filter_scope,
            tab: model.active_tab,
            collection: model.drilled_collection.as_ref().map(|(key, _)| key.clone()),
            query: (model.search_open, model.search_query.clone()),
            sort: (model.sort_mode, model.explicit_search_sort),
        }
    }
}

// Offscreen rows remain navigable for reveal, but only a currently visible
// control from the preceding paint can authorize a new action.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FilterControlPaint {
    rect: Rect,
    clip: Rect,
}

impl FilterControlPaint {
    fn leading_rect(rect: Rect, clip: Rect) -> Rect {
        if rect.height() > clip.height() {
            let height = clip.height().max(0.0).min(paint::MIN_HIT_TARGET_PX);
            Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + height))
        } else {
            rect
        }
    }

    fn visible(rect: Rect, clip: Rect) -> Option<Self> {
        if !primitives::rect_is_finite(rect) || !primitives::rect_is_finite(clip)
            || !rect.is_positive() || !clip.is_positive()
        {
            return None;
        }
        // A long translated row can be taller than the viewport. Its
        // leading hit band remains usable; a clipped tail alone never is.
        clip.contains_rect(Self::leading_rect(rect, clip)).then_some(Self { rect, clip })
    }

    fn matches(self, other: Self) -> bool {
        let near = |a: Rect, b: Rect| a.min.distance_sq(b.min) <= 0.25
            && a.max.distance_sq(b.max) <= 0.25;
        near(self.rect, other.rect) && near(self.clip, other.clip)
    }
}

#[derive(Default)]
struct FilterDrawerInput {
    prior: std::collections::HashMap<Id, (FilterControlPaint, SteamosRadioTap, Option<(LibraryAction, bool)>)>,
    painted: std::collections::HashMap<Id, (FilterControlPaint, SteamosRadioTap, Option<(LibraryAction, bool)>)>,
    frame: Option<u64>,
    selection: Option<FilterValues>,
    outside_tap: SteamosRadioTap,
}

impl FilterDrawerInput {
    // A layer transition may reuse the same physical row and ID, but its
    // previous paint did not witness the new layer or its pointer contact.
    fn retire_layer(&mut self) {
        self.prior.clear();
        self.painted.clear();
        self.outside_tap.armed = false;
    }

    fn begin(&mut self, frame: u64, active: bool, selection: &FilterValues) {
        if !active {
            *self = Self::default();
            return;
        }
        if self.frame == Some(frame) { return; }
        if self.frame.is_some_and(|seen| seen.checked_add(1) == Some(frame)) {
            std::mem::swap(&mut self.prior, &mut self.painted);
        } else {
            self.prior.clear();
            self.outside_tap.armed = false;
        }
        self.painted.clear();
        if self.selection.as_ref() != Some(selection) {
            self.outside_tap.armed = false;
            for (_, tap, _) in self.prior.values_mut() { tap.armed = false; }
            // Apply, Clear and Save are exact draft intents, not context-free
            // buttons. A new draft must first own a real paint of its action.
            self.prior.remove(&centered_apply_id());
            self.prior.remove(&drawer_clear_filters_id());
            self.prior.remove(&Id::unique("bp-filter-save-dynamic"));
            self.selection = Some(selection.clone());
        }
        self.frame = Some(frame);
    }

    fn control(&mut self, ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
        blocked: bool, draw: impl FnOnce(&mut Focus) -> Option<Hit>) -> (Option<Hit>, bool)
    {
        self.control_meaning(ui, focus, id, rect, clip, blocked, None, draw)
    }

    fn control_meaning(&mut self, ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
        blocked: bool, meaning: Option<(LibraryAction, bool)>, draw: impl FnOnce(&mut Focus) -> Option<Hit>)
        -> (Option<Hit>, bool)
    {
        let previous_focus = (focus.current, focus.by_pointer);
        let hit = draw(focus);
        let active = self.frame == Some(ui.ctx().cumulative_frame_nr())
            && ui.ctx().current_pass_index() == 0 && ui.is_enabled();
        let old = if ui.ctx().current_pass_index() == 0 { self.prior.remove(&id) } else { None };
        let paint = FilterControlPaint::visible(rect, clip.intersect(ui.clip_rect()));
        let activated = if let (true, Some(paint), Some(hit)) = (active, paint, hit.as_ref()) {
            let retained = old.filter(|(previous, _, old_meaning)| previous.matches(paint) && *old_meaning == meaning);
            let stable = retained.is_some();
            let mut tap = retained.map(|(_, tap, _)| tap).unwrap_or_default();
            let activated = tap.accepts(ui, Some(hit), stable && !blocked && !focus.moved);
            self.painted.insert(id, (paint, tap, meaning));
            activated
        } else { false };
        if !activated && hit.as_ref().and_then(|h| h.response.as_ref())
            .is_some_and(|r| r.clicked_by(egui::PointerButton::Primary))
        {
            (focus.current, focus.by_pointer) = previous_focus;
        }
        (hit, activated)
    }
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

impl Navigation {
    /// Regression harness reads the exact current, production-populated
    /// paint receipt; never synthesize eligibility from a focus rectangle
    /// or egui's previous-pass pointer response.
    #[cfg(test)]
    pub(super) fn test_current_control_paint(&self,id:Id,frame:u64)->Option<(Rect,Rect)> {
        if self.live_input.frame!=Some(frame) {return None;}
        self.live_input.painted.get(&id).map(|(paint,_,_)|(paint.rect,paint.clip))
    }

    fn observed_neighbor(&self, group: Group, wanted: Id, rows: &[Choice]) -> Option<Id> {
        crate::bigpicture::screens::library_search::Gap16Facets::retained_neighbor(&self.choice_order[group as usize],
            wanted, rows.iter().filter(|row| row.action.is_some()).map(|row| row.id))
    }

    fn choice_order_changed(&self, groups: &[(Group, Vec<Choice>)]) -> bool {
        Group::ALL.into_iter().any(|group| {
            let current = groups.iter().find(|(key, _)| *key == group)
                .into_iter().flat_map(|(_, rows)| rows)
                .filter(|row| row.action.is_some()).map(|row| row.id);
            self.choice_order[group as usize].iter().copied().ne(current)
        })
    }

    fn remember_choices(&mut self, groups: &[(Group, Vec<Choice>)]) {
        for order in &mut self.choice_order { order.clear(); }
        for (group, rows) in groups {
            self.choice_order[*group as usize]
                .extend(rows.iter().filter(|row| row.action.is_some()).map(|row| row.id));
        }
    }

    // Group children remain registered for independent visible pointer hits.
    // Only the explicit layer participates in controller reading order.
    fn pad_skips(edit: Option<Group>, groups: &[(Group, Vec<Choice>)], id: Id) -> bool {
        match edit {
            Some(group) => !groups.iter().any(|(key, rows)| *key == group
                && rows.iter().any(|row| row.id == id && row.action.is_some())),
            None => Self::choice_group(groups, id).is_some(),
        }
    }

    fn choice_group(groups: &[(Group, Vec<Choice>)], id: Id) -> Option<Group> {
        groups.iter().find_map(|(group, rows)|
            rows.iter().any(|row| row.id == id).then_some(*group))
    }

    fn choice_anchor(&self, group: Group, rows: &[Choice]) -> Option<Id> {
        self.anchors[group as usize].and_then(|id| self.observed_neighbor(group, id, rows))
            .or_else(|| rows.iter().find(|row| row.checked && row.action.is_some()).map(|row| row.id))
            .or_else(|| rows.iter().find(|row| row.action.is_some()).map(|row| row.id))
    }

    /// Compare content coordinates, not screen coordinates: scroll animation
    /// must not be mistaken for a catalog reflow. Stable keys survive reorder.
    fn anchor_shift(&mut self, next: Option<(Id, f32)>) -> f32 {
        let prior = std::mem::replace(&mut self.layout_anchor, next);
        match (prior, next) {
            (Some((a, y)), Some((b, z))) if a == b && y.is_finite() && z.is_finite() => z - y,
            _ => 0.0,
        }
    }
}

pub(super) fn deck_options_id() -> Id { Id::unique("bp-filter-deck-options") }
fn centered_apply_id() -> Id { Id::unique("bp-filter-apply") }
fn cancel_id() -> Id { Id::unique("bp-filter-cancel") }

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn dynamic_save_label() -> &'static str {
    use i18n::Lang::*;
    match i18n::language() {
        English => "Save as dynamic collection",
        SimplifiedChinese => "另存为动态合集",
        Russian => "Сохранить как динамическую коллекцию",
        French => "Enregistrer comme collection dynamique",
        Spanish => "Guardar como colección dinámica",
    }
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
fn unique_language_choices(values: &[String]) -> impl Iterator<Item = &str> {
    let mut identities = std::collections::HashSet::new();
    values.iter().map(String::as_str).map(str::trim).filter(move |lang| {
        let key = i18n::library_language_key(lang);
        !key.is_empty() && identities.insert(key.into_owned())
    })
}

fn deck_filter_options(selected: DeckFilter) -> [Choice; 2] {
    [
        (DeckFilter::Verified, drawer_deck_verified_id(), t!("Deck Verified").to_string()),
        // This predicate admits both ratings, not the Playable badge alone.
        (DeckFilter::PlayableOrVerified, drawer_deck_playable_id(),
            format!("{} + {}", t!("Deck Playable"), t!("Verified"))),
    ].map(|(mode, id, label)| Choice {
        id, label, checked: selected == mode, action: Some(LibraryAction::ToggleDeckFilter(mode)),
    })
}

fn player_filter_labels(lang: i18n::Lang) -> [&'static str; 2] {
    const SINGLE: &str = "Single-player games";
    const SHARED_SCREEN: &str = "Local multiplayer (shared or split screen)";
    let [single, local] = match lang {
        i18n::Lang::English => [SINGLE, SHARED_SCREEN],
        i18n::Lang::SimplifiedChinese => ["单人游戏", "本地多人（同屏或分屏）"],
        i18n::Lang::French => ["Jeux en solo", "Multijoueur local (écran commun ou scindé)"],
        i18n::Lang::Spanish => ["Juegos para un jugador", "Multijugador local (pantalla compartida o dividida)"],
        i18n::Lang::Russian => ["Одиночные игры", "Локальная игра (общий или разделённый экран)"],
    };
    [
        library_filter_catalog_or(t!("Single-player games|library-filter", @lang lang), SINGLE, single),
        library_filter_catalog_or(t!("Local multiplayer (shared or split screen)|library-filter", @lang lang), SHARED_SCREEN, local),
    ]
}

fn ready_filter_label(lang: i18n::Lang) -> &'static str {
    const EN: &str = "Ready to launch";
    let fallback = match lang {
        i18n::Lang::English => EN,
        i18n::Lang::SimplifiedChinese => "准备就绪",
        i18n::Lang::French => "Prêts à démarrer",
        i18n::Lang::Spanish => "Listos para iniciar",
        i18n::Lang::Russian => "Готовые к запуску",
    };
    library_filter_catalog_or(t!("Ready to launch|library-filter", @lang lang), EN, fallback)
}

// Exactly the canonical public catalogue keys emitted by steam_genre_name.
// A translation is a display label only, never a filter key, sort key, action
// payload or focus ID. Historical and unknown spellings remain verbatim.
fn genre_display_label(tag: &str, lang: i18n::Lang) -> &str {
    match tag {
        "Action" => t!("Action", @lang lang),
        "Strategy" => t!("Strategy", @lang lang),
        "RPG" => t!("RPG", @lang lang),
        "Casual" => t!("Casual", @lang lang),
        "Racing" => t!("Racing", @lang lang),
        "Sports" => t!("Sports", @lang lang),
        "Indie" => t!("Indie", @lang lang),
        "Adventure" => t!("Adventure", @lang lang),
        "Simulation" => t!("Simulation", @lang lang),
        "Massively Multiplayer" => t!("Massively Multiplayer", @lang lang),
        "Free to Play" => t!("Free to Play", @lang lang),
        "Animation & Modeling" => t!("Animation & Modeling", @lang lang),
        "Utilities" => t!("Utilities", @lang lang),
        "Video Production" => t!("Video Production", @lang lang),
        "Game Development" => t!("Game Development", @lang lang),
        "Early Access" => t!("Early Access", @lang lang),
        _ => tag,
    }
}

fn effective_genre_choices<'a>(available: &'a [String], active: &'a GenreTags) -> Vec<(&'a str, bool)> {
    use crate::bigpicture::search_rank::cmp_normalized;
    let mut rows = Vec::<(&str, bool)>::with_capacity(MAX_VISIBLE_DRAWER_TAGS);
    for label in available.iter().map(String::as_str) {
        if rows.len() == MAX_VISIBLE_DRAWER_TAGS { break; }
        if label.trim().is_empty() || rows.iter().any(|(known, _)| cmp_normalized(known, label).is_eq()) {
            continue;
        }
        rows.push((label, active.contains(label)));
    }
    // The catalogue budget bounds suggestions, never the user's removable
    // selections. Evict only unselected suggestions when retaining missing tags.
    for chosen in active.iter() {
        if rows.iter().any(|(label, _)| cmp_normalized(label, chosen).is_eq()) { continue; }
        if rows.len() >= MAX_VISIBLE_DRAWER_TAGS
            && let Some(i) = rows.iter().rposition(|(_, checked)| !*checked) { rows.remove(i); }
        rows.push((chosen, true));
    }
    rows
}

fn choices(group: Group, m: &LibraryModel, selection: &FilterValues) -> Vec<Choice> {
    choices_for_language(group, m, selection, i18n::language())
}

fn choices_for_language(group: Group, m: &LibraryModel, selection: &FilterValues, lang: i18n::Lang)
    -> Vec<Choice>
{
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
            let modes;
            let features;
            let items: &[(u32, &str)] = if group == Group::Mode {
                let [single, local_shared_screen] = player_filter_labels(i18n::language());
                modes = [
                    (2, single),
                    (1, t!("Multi-player")),
                    (9, t!("Co-op")),
                    // Category 24 means shared/split screen, not the
                    // broader local co-op / local multiplayer union.
                    (24, local_shared_screen),
                ];
                &modes
            } else {
                features = [
                    (29, t!("Steam Trading Cards")),
                    (30, t!("Workshop")),
                    (22, t!("Achievements")),
                    (44, t!("Remote Play Together")),
                    (23, t!("Steam Cloud")),
                ];
                &features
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
            if let Some(ready) = selection.ready {
                add(Id::unique("gap16-ready-to-play"), ready_filter_label(i18n::language()), ready, LibraryAction::ToggleReady);
            }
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
            rows.extend(language_names::choices(m,selection,lang));
        }
        Group::Genre => {
            // Keep the original catalog order and actual action identities.
            // Localized known tags, retained historical tags and All may
            // share one caption. Assign cues in canonical-key order before
            // restoring the product's existing row order.
            let active = &selection.tags;
            let all_label = t!("All", @lang lang);
            add(Id::unique("gap16-all-genres"), all_label, active.is_empty(),
                LibraryAction::ToggleTag(None));
            let mut options: Vec<_> = effective_genre_choices(&m.available_tags, active)
                .into_iter().map(|(tag, checked)| {
                    let label = if m.available_tags.iter().any(|candidate| candidate.as_str() == tag) {
                        genre_display_label(tag, lang)
                    } else { tag };
                    let id = drawer_tag_id(tag);
                    (label.to_lowercase(), GenreTags::key(tag), Choice {
                        id, label: label.to_owned(), checked,
                        action: Some(LibraryAction::ToggleTag(Some(tag.to_owned()))),
                    })
                }).collect();
            let order: std::collections::HashMap<_, _> = options.iter().enumerate()
                .map(|(i, (_, _, row))| (row.id, i)).collect();
            options.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
            language_names::distinguish_labels(all_label, &mut options, true);
            options.sort_unstable_by_key(|(_, _, row)| order[&row.id]);
            rows.extend(options.into_iter().map(|(_, _, row)| row));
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
pub(super) fn ready_group_state(m: &LibraryModel, selection: &FilterValues) -> Option<(bool, LibraryAction)> {
    let row = choices(Group::Status, m, selection).into_iter()
        .find(|row| row.id == Id::unique("gap16-ready-to-play"))?;
    Some((row.checked, row.action?))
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
fn facet_hit(ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
             label: &str, role: egui::Role, checked: bool, enabled: bool) -> Option<Hit> {
    let visible = rect.intersect(clip);
    let info = || egui::WidgetInfo::selected(role, enabled && ui.is_enabled(), checked, label);
    if !enabled {
        if visible.is_positive() { ui.interact(visible, id, egui::Sense::hover()).widget_info(info); }
        return None;
    }
    let hit = focus.item(ui, id, rect, clip, Place::Page);
    if let Some(response) = hit.response.as_ref() {
        response.widget_info(info);
        let _ = response.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    Some(hit)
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
    paint_ready_choice(ui, focus, rect, clip, checked, scale).activated
        && rect.intersect(clip).is_positive()
}

fn paint_ready_choice(ui: &Ui, focus: &mut Focus, rect: Rect, clip: Rect, checked: bool, scale: f32) -> Hit {
    let label = ready_filter_label(i18n::language());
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
    hit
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
    screen: Rect,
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
    state.gap16.suppress_input = false; // legacy reference fixture consumes the Back edge.
    let p0 = state.scroll.pos.max(0.);
    let panel = profile.panel_rect(p0);
    paint_library_dialog_backdrop(ui, screen, bounds, u * 1.8);
    if reference_sort_outside_clicked(ui, bounds, panel) && !touch.blocks_tap {
        state.batch_filter_draft = None;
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
    let fresh = BatchFilterDraft::fresh(m, live);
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
                    ready_filter_label(i18n::language()), 28. * u, MUTED, false);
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
    if editing.is_none() && let Some(draft) = state.batch_filter_draft.as_ref()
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
            let selected_count = rows.iter().filter(|row| row.checked).count();
            let summary;
            let label = if group == Group::Hardware {
                t!("Controller")
            } else if group == Group::Genre && selected_count > 1 {
                summary = format!("{selected} (+{})", selected_count - 1);
                &summary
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
                let hit = if open {
                    facet_hit(&body, &mut state.focus, choice.id, r, panel, &choice.label,
                              egui::Role::CheckBox, choice.checked, enabled)
                } else { None };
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
        state.stage_batch_filter(fresh, action.take(), stage_ready, m.active_filter_count > 0);
        // Keep an expanded group available for multi-check; B returns to the
        // shared draft, while B on the main sheet leaves everything untouched.
        if editing.is_none() && state.batch_filter_draft.is_some() {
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

/// CSS geometry and type are independent. ROOT already resolved Auto/Manual
/// (and egui already converted the screen to points); neither is another zoom
/// multiplier. Only typography receives the native text preference.
#[derive(Clone, Copy, PartialEq)]
struct FilterUnits { css: f32, text: f32 }

impl From<f32> for FilterUnits {
    fn from(css: f32) -> Self { Self { css, text: css } }
}

impl FilterUnits {
    fn for_sheet(ui: &Ui, frame: f32) -> Self {
        let css = chrome::root_launcher_glass_scale(ui.ctx())
            .unwrap_or_else(|| primitives::sanitize_scale(frame));
        let text = super::super::settings_paint::text_scale_factor(
            super::super::settings_paint::native_text_scale_pct(ui.ctx()));
        Self { css, text: css * text }
    }
}

/// Preserve the centered W09 sheet, with the existing flat group/facet forms.
/// Changes stay in a small draft; one explicit Apply yields one scoped action.
fn row_text_height(p: &Painter, width: f32, text: &str, size: f32, margin: f32) -> f32 {
    p.layout(text.to_owned(), w::font(size), Color32::WHITE, width.max(1.0)).size().y + margin
}

fn wrapped_row_text(p: &Painter, rect: Rect, label: &str, size: f32, ink: Color32) {
    let galley = p.layout(label.to_owned(), w::font(size), ink, rect.width().max(1.0));
    p.galley(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, ink);
}

fn filter_text_block(
    p: &Painter, text: &str, font_id: egui::FontId, line_height: f32, width: f32, color: Color32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width.max(1.0);
    job.append(text, 0.0, egui::TextFormat {
        font_id, color, line_height: Some(line_height), ..Default::default()
    });
    p.layout_job(job)
}

/// Reserve the complete three-status column even for wrapped translations.
/// At exceptionally narrow widths shrink the graphic unit, not the text font,
/// so the labels still wrap in a disjoint positive column.
#[derive(Clone, Copy)]
struct SteamosRowColumns {
    unit: f32,
    text_left: f32,
    text_right: f32,
    icons_left: f32,
}
impl SteamosRowColumns {
    fn new(width: f32, scale: f32) -> Self {
        let unit = scale.min(width / 200.0);
        let icons_left = width - (20.0 + 64.0) * unit;
        // Leave the same radio-to-label gutter on all three compatibility rows.
        Self { unit, text_left: 48.0 * unit, text_right: icons_left - 10.0 * unit, icons_left }
    }
    fn text_width(self) -> f32 { (self.text_right - self.text_left).max(1.0) }
    fn text_rect(self, r: Rect, top: f32, bottom: f32) -> Rect {
        Rect::from_min_max(pos2(r.left() + self.text_left, top),
            pos2(r.left() + self.text_right, bottom))
    }
    fn indicator(self, r: Rect, clip: Rect) -> Pos2 {
        pos2(r.left() + 24.0 * self.unit, FilterControlPaint::leading_rect(r, clip).center().y)
    }
    fn icons(self, r: Rect, clip: Rect) -> [Rect; 3] {
        let y = self.indicator(r, clip).y;
        std::array::from_fn(|i| Rect::from_center_size(
            pos2(r.left() + self.icons_left + (10.0 + 22.0 * i as f32) * self.unit, y),
            vec2(20.0, 20.0) * self.unit))
    }
}

const COMPAT_STATUS_BLUE: Color32 = Color32::from_rgb(25, 159, 255);
fn included_statuses(mode: SteamOsFilter) -> usize {
    match mode {
        SteamOsFilter::Compatible => 1,
        SteamOsFilter::CompatibleOrUntested => 2,
        SteamOsFilter::All => 3,
    }
}

fn status_ink(included: bool, focused: bool, normal: Color32) -> Color32 {
    if included {
        if focused { SpPalette::FOCUS_INK } else { normal }
    } else if focused {
        Color32::from_rgb(198, 205, 211)
    } else {
        Color32::from_rgb(55, 61, 70)
    }
}

/// Original vector marks, not copied assets or separately interactive controls.
/// Each row describes an included-status prefix: check / unknown / unsupported.
fn paint_steamos_statuses(p: &Painter, slots: [Rect; 3], mode: SteamOsFilter,
    focused: bool, normal: Color32) {
    let included = included_statuses(mode);
    let hover_bg = if focused { Color32::WHITE } else { SpPalette::GREYNEUTRAL_6 };
    for (i, r) in slots.into_iter().enumerate() {
        let c = r.center();
        let u = r.width() / 20.0;
        let radius = 8.8 * u;
        let ink = status_ink(i < included, focused, normal);
        let pp = p.with_clip_rect(r);
        match i {
            0 => {
                pp.circle_filled(c, radius, COMPAT_STATUS_BLUE);
                let mark = Stroke::new(2.8 * u, hover_bg);
                pp.line_segment([c + vec2(-5.0, -0.2) * u, c + vec2(-1.4, 4.0) * u], mark);
                pp.line_segment([c + vec2(-1.4, 4.0) * u, c + vec2(5.4, -4.1) * u], mark);
            }
            1 => {
                // Dotted ring and a hand-drawn question mark. The separated
                // arcs stay legible at small scale without relying on a font.
                let stroke = Stroke::new(1.6 * u, ink);
                for dash in 0..12 {
                    let a = dash as f32 * std::f32::consts::TAU / 12.0;
                    let b = a + std::f32::consts::TAU / 12.0 * 0.58;
                    let mid = (a + b) * 0.5;
                    let point = |t: f32| c + vec2(t.cos(), t.sin()) * radius;
                    pp.line_segment([point(a), point(mid)], stroke);
                    pp.line_segment([point(mid), point(b)], stroke);
                }
                let coords = [(-2.4,-3.4),(-1.1,-4.4),(1.2,-4.4),(2.7,-3.2),
                    (2.7,-1.8),(0.2,0.0),(0.0,1.6)];
                for seg in coords.windows(2) {
                    pp.line_segment([c + vec2(seg[0].0, seg[0].1) * u,
                        c + vec2(seg[1].0, seg[1].1) * u], Stroke::new(1.8 * u, ink));
                }
                pp.circle_filled(c + vec2(0.0, 4.2) * u, 1.1 * u, ink);
            }
            _ => {
                let stroke = Stroke::new(2.0 * u, ink);
                pp.circle_stroke(c, radius, stroke);
                pp.line_segment([c + vec2(-6.2,-6.2) * u, c + vec2(6.2,6.2) * u], stroke);
            }
        }
    }
}

#[derive(Default)]
struct SteamosRadioTap {
    armed: bool,
}

impl SteamosRadioTap {
    // egui acquires pointer ownership against the preceding pass. A retained
    // click ID can otherwise select a row that scrolled away from the finger.
    fn accepts(&mut self, body: &Ui, hit: Option<&Hit>, eligible: bool) -> bool {
        if !eligible {
            self.armed = false;
            return false;
        }
        let Some(hit) = hit else {
            self.armed = false;
            return false;
        };
        let Some(response) = hit.response.as_ref() else {
            self.armed = false;
            return hit.activated;
        };
        let to_local = body.ctx().layer_transform_from_global(response.layer_id);
        let visible = response.interact_rect;
        let contains = |pos| visible.contains(to_local.map_or(pos, |transform| transform * pos));
        let released_inside = self.primary_release(body, contains);
        // Focus's controller A and egui's keyboard/accessibility activation
        // do not produce a physical primary click.
        hit.activated && (!response.clicked_by(egui::PointerButton::Primary) || released_inside)
    }

    fn primary_release(&mut self, body: &Ui, contains: impl Fn(Pos2) -> bool) -> bool {
        body.input(|input| {
            // A cancelled touch can carry a synthetic primary up in either order.
            // It is never an authorized release, even on the modal scrim.
            if input.raw.events.iter().any(|event| matches!(event,
                egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. }))
            {
                self.armed = false;
                return false;
            }
            let mut released_inside = false;
            for event in &input.raw.events {
                match event {
                    egui::Event::PointerButton {
                        pos, button: egui::PointerButton::Primary, pressed, ..
                    } => {
                        if *pressed {
                            self.armed = contains(*pos);
                            released_inside = false;
                        } else {
                            released_inside = std::mem::take(&mut self.armed) && contains(*pos);
                        }
                    }
                    egui::Event::PointerGone => self.armed = false,
                    egui::Event::WindowFocused(false) => {
                        self.armed = false;
                        released_inside = false;
                    }
                    _ => {}
                }
            }
            // A relayout may move a held contact off this radio without any
            // pointer edge. It cannot re-arm until there is a fresh press.
            if !input.pointer.primary_down()
                || !input.pointer.interact_pos().is_some_and(contains)
            {
                self.armed = false;
            }
            released_inside
        })
    }
}

// Keep the measured horizontal edges. Reconstructing right as left + width
// can exceed the viewport by one f32 ULP and invalidate a genuinely visible
// full-width control in the drawer's exact paint/activation fence.
fn full_width_filter_row(viewport: Rect, y: f32, height: f32) -> Rect {
    Rect::from_min_max(pos2(viewport.left(), y), pos2(viewport.right(), y + height))
}

fn draw_steamos_filter_row(body: &Ui, p: &Painter, focus: &mut Focus,
    tap: &mut SteamosRadioTap, viewport: Rect,
    y: f32, row_h: f32, units: impl Into<FilterUnits>, normal: Color32, mode: SteamOsFilter, label: &str,
    desc: &str, chosen: bool, blocked: bool, live_input: Option<&mut FilterDrawerInput>) -> (Rect, bool) {
    let FilterUnits { css: s, text: t } = units.into();
    let columns = SteamosRowColumns::new(viewport.width(), s);
    let title = filter_text_block(p, label, w::font(16.0 * t), 24.0 * t,
        columns.text_width(), Color32::PLACEHOLDER);
    let description = (chosen && !desc.is_empty()).then(|| filter_text_block(
        p, desc, w::font(14.0 * t), 21.0 * t, columns.text_width(), Color32::PLACEHOLDER,
    ));
    let block_h = title.size().y + description.as_ref().map_or(0.0, |galley| galley.size().y);
    let height = row_h.max(block_h + 16.0 * s);
    let r = full_width_filter_row(viewport, y, height);
    let accessible_label = if description.is_some() {
        std::borrow::Cow::Owned(format!("{label}. {desc}"))
    } else {
        std::borrow::Cow::Borrowed(label)
    };
    // Single whole-row radio and interaction. The three icon slots are paint-only.
    let id = steamos_filter_id(mode);
    let clip = viewport.intersect(body.clip_rect()).intersect(p.clip_rect());
    let clipped_painter = p.with_clip_rect(clip);
    let p = &clipped_painter;
    let activated = if let Some(input) = live_input {
        input.control(body, focus, id, r, clip, blocked,
            |focus| facet_hit(body, focus, id, r, clip, &accessible_label, egui::Role::RadioButton, chosen, true)).1
    } else {
        let previous_focus = (focus.current, focus.by_pointer);
        let hit = facet_hit(body, focus, id, r, clip, &accessible_label, egui::Role::RadioButton, chosen, true);
        let eligible = !blocked && body.is_enabled() && actionable(r, clip);
        let activated = tap.accepts(body, hit.as_ref(), eligible);
        if !activated && hit.as_ref().and_then(|hit| hit.response.as_ref())
            .is_some_and(|response| response.clicked_by(egui::PointerButton::Primary))
        {
            (focus.current, focus.by_pointer) = previous_focus;
        }
        activated
    };
    let focused = focus.current == Some(id);
    let bg = if focused { Color32::WHITE } else { SpPalette::GREYNEUTRAL_6 };
    p.rect_filled(r, CornerRadius::ZERO, bg);
    let ink = if focused { SpPalette::FOCUS_INK } else { normal };
    // A row taller than its viewport is actionable from its leading band.
    // Keep its radio and paint-only status marks visible with that band.
    let c = columns.indicator(r, clip);
    p.circle_filled(c, 8.0*columns.unit, if chosen { CHECK } else { SpPalette::GREYNEUTRAL_2 });
    if chosen { p.circle_filled(c, 4.0*columns.unit, bg); }
    // The selected explanation follows the actual last title line, not
    // the center of a separate fixed-height band. Measure and paint the
    // same galleys inside the one actionable radio.
    let top = r.center().y - block_h * 0.5;
    let split = top + title.size().y;
    let label_rect = columns.text_rect(r, top, split);
    let title_origin = label_rect.min - title.rect.min.to_vec2();
    p.with_clip_rect(label_rect).galley(title_origin, title, ink);
    if let Some(description) = description {
        let desc_ink = if normal == Color32::WHITE { ink }
            else if focused { Color32::from_rgb(103, 112, 123) } else { MUTED };
        let desc_rect = columns.text_rect(r, split, split + description.size().y);
        let desc_origin = desc_rect.min - description.rect.min.to_vec2();
        p.with_clip_rect(desc_rect).galley(desc_origin, description, desc_ink);
    }
    paint_steamos_statuses(p, columns.icons(r, clip), mode, focused, normal);
    (r, activated && !chosen)
}

fn deck_disclosure_rows(p: &Painter, viewport: Rect, y: f32, radio_h: f32, units: impl Into<FilterUnits>,
    title: &str, description: &str) -> (Rect, Rect, Rect)
{
    let FilterUnits { css: s, text: t } = units.into();
    let left = (16.0 * s).min(viewport.width() * 0.15);
    let right = (8.0 * s).min(viewport.width() * 0.10);
    let x0 = viewport.left() + left;
    let x1 = viewport.right() - right;
    let width = x1 - x0;
    let title_h = (32.0 * s).max(row_text_height(p, width, title, 16.0 * t, 8.0 * s));
    let desc_h = (radio_h + 21.0 * s - title_h)
        .max(row_text_height(p, width, description, 14.0 * t, 6.0 * s));
    let split = y + title_h;
    let bottom = split + desc_h;
    let row = Rect::from_min_max(pos2(viewport.left(), y), pos2(viewport.right(), bottom));
    let title_rect = Rect::from_min_max(pos2(x0, y), pos2(x1, split));
    let desc_rect = Rect::from_min_max(pos2(x0, split), pos2(x1, bottom));
    (row, title_rect, desc_rect)
}

fn actionable(rect: Rect, clip: Rect) -> bool {
    // Offscreen focus rows are registered for the controller, but a press
    // while scrolling must not activate an invisible/too-clipped option.
    let visible = rect.intersect(clip);
    visible.is_positive() && visible.height() + 0.01 >= rect.height().min(clip.height()).min(paint::MIN_HIT_TARGET_PX)
}

struct FacetCheckboxLayout {
    row: Rect,
    label: Rect,
    unit: f32,
}

impl FacetCheckboxLayout {
    fn new(viewport: Rect, y: f32, h: f32, scale: f32) -> Self {
        let inset = (16.0 * scale).min(viewport.width() * 0.12);
        let row = Rect::from_min_size(pos2(viewport.left() + inset, y),
            vec2((viewport.width() - 2.0 * inset).max(1.0), h));
        let unit = scale.min(row.width() / 90.0);
        let label = Rect::from_min_max(pos2(row.left() + 36.0 * unit, row.top()),
            pos2(row.right() - 6.0 * unit, row.bottom()));
        Self { row, label, unit }
    }
}

fn checkbox_height(p: &Painter, viewport: Rect, row_h: f32, units: impl Into<FilterUnits>, row: &Choice) -> f32 {
    let FilterUnits { css: scale, text: t } = units.into();
    let layout = FacetCheckboxLayout::new(viewport, viewport.top(), row_h, scale);
    row_h.max(row_text_height(p, layout.label.width(), &row.label, 14.0 * t, 6.0 * scale))
}

/// The centered sheet owns the exact global Steam-facet draft for every
/// Steam view, not just the older W08 ordinary-grid Ready mirror. Favorites
/// and compatibility views already filter by this same predicate in the host.
fn centered_filter_values(tab: LibraryTab, draft: &FilterDraft) -> FilterValues {
    FilterValues {
        deck: draft.deck_filter, steamos: draft.steamos_filter,
        controller_full: draft.controller_full_only, install: draft.install_scope,
        categories: draft.gap16_facets.categories.iter().copied().collect(),
        played: draft.gap16_facets.played, language: draft.gap16_facets.language.clone(),
        tags: draft.selected_tags.clone(), ready: uses_steam_facets(tab).then_some(draft.ready_only),
    }
}

/// Exact Play state caption from the native FilterElement_ReadyToPlay
/// control. Keep the older catalog-backed ready_filter_label intact for the
/// other Ready surfaces; the centered status uses this five-locale context.
fn centered_ready_status_label(lang: i18n::Lang) -> &'static str {
    match lang {
        i18n::Lang::English => "Ready to play",
        i18n::Lang::SimplifiedChinese => "\u{51c6}\u{5907}\u{5c31}\u{7eea}",
        i18n::Lang::French => "Pr\u{ea}ts \u{e0} \u{ea}tre lanc\u{e9}s",
        i18n::Lang::Spanish => "Listo para jugar",
        i18n::Lang::Russian => "\u{413}\u{43e}\u{442}\u{43e}\u{432}\u{44b}\u{435} \u{43a} \u{437}\u{430}\u{43f}\u{443}\u{441}\u{43a}\u{443}",
    }
}

fn centered_groups(m: &LibraryModel, selection: &FilterValues, lang: i18n::Lang)
    -> Vec<(Group, Vec<Choice>)>
{
    Group::ALL.into_iter().map(|group| {
        let options = choices_for_language(group, m, selection, lang);
        let mut rows = options.into_iter().filter(|row|
            !matches!(&row.action, Some(LibraryAction::ToggleCategory(44))) || row.checked
        ).collect::<Vec<_>>();
        if group == Group::Status {
            if let Some(ready) = rows.iter_mut().find(|row| row.action == Some(LibraryAction::ToggleReady)) {
                ready.label = centered_ready_status_label(lang).into();
            }
            // The top tick is a read-only summary. The actual installed facet
            // lives here, immediately after the one and only Ready checkbox.
            let index = usize::from(selection.ready.is_some());
            if let Some(old) = rows.iter().position(|row| row.id == drawer_scope_id(InstallScope::InstalledLocal)) {
                let mut row = rows.remove(old);
                // Preserve the old actual toggle from the standalone row.
                // Installed-tab implicit selection stays read-only.
                if row.checked && row.action.is_some() {
                    row.action = Some(LibraryAction::SetInstallScope(InstallScope::All));
                }
                rows.insert(index.min(rows.len()), row);
            }
        }
        (group, rows)
    }).filter(|(_, rows)| !rows.is_empty()).collect()
}

fn inline_installed_summary(p: &Painter, viewport: Rect, y: f32, units: FilterUnits, ink: Color32) -> f32 {
    let FilterUnits { css: s, text: t } = units;
    let label = InstallScope::InstalledLocal.localized_label();
    let h = (29.0*s).max(row_text_height(p, viewport.width()-28.0*s, label, 14.0*t, 4.0*s));
    let center = pos2(viewport.left()+11.0*s, y+h*0.5);
    let stroke=Stroke::new(1.6*s,ink);
    p.line_segment([center+vec2(-5.0,0.0)*s,center+vec2(-1.5,4.0)*s],stroke);
    p.line_segment([center+vec2(-1.5,4.0)*s,center+vec2(6.0,-5.0)*s],stroke);
    let text=Rect::from_min_max(pos2(viewport.left()+23.0*s,y),pos2(viewport.right(),y+h));
    wrapped_row_text(p,text,label,14.0*t,ink);
    y+h
}

/// Footer actions are the tail of the same scroll content, never reserved
/// above the global footer or painted over the status group.
fn scroll_tail_buttons(viewport: Rect, y: f32, height: f32, gap: f32) -> (Rect, Rect) {
    let width=((viewport.width()-gap)*0.5).max(1.0);
    let cancel=Rect::from_min_size(pos2(viewport.left(), y), vec2(width,height));
    let apply=Rect::from_min_size(pos2(cancel.right()+gap,y),vec2(width,height));
    (cancel,apply)
}

// A very long translated label may exceed the entire scroll viewport.
// Keep its checkbox in the same leading, actionable band that is revealed.
fn checkbox_center_y(rect: Rect, scale: f32) -> f32 {
    rect.top() + 0.5 * rect.height().min((29.0 * scale).max(paint::MIN_HIT_TARGET_PX))
}

fn checkbox_role(row: &Choice) -> egui::Role {
    // An already selected Played option can be unchecked. Its enum payload
    // enforces a history predicate, not a persistent radio selection.
    if row.id != drawer_scope_id(InstallScope::InstalledLocal) && matches!(&row.action,
        Some(LibraryAction::SetInstallScope(_) | LibraryAction::SetFacetLanguage(_)
            | LibraryAction::ToggleDeckFilter(_))) {
        egui::Role::RadioButton
    } else {
        egui::Role::CheckBox
    }
}

fn draw_checkbox(state: &mut LibraryFilterDrawerState, body: &Ui, p: &Painter,
    viewport: Rect, y: f32, h: f32, units: impl Into<FilterUnits>, normal: Color32, row: &Choice, blocked: bool) -> bool {
    let FilterUnits { css: s, text: t } = units.into();
    let FacetCheckboxLayout { row: r, label, unit } = FacetCheckboxLayout::new(viewport, y, h, s);
    let role = checkbox_role(row);
    let (_, activated) = state.gap16.live_input.control_meaning(body, &mut state.focus, row.id, r, viewport,
        blocked, row.action.clone().map(|action| (action, row.checked)),
        |focus| facet_hit(body, focus, row.id, r, viewport, &row.label, role, row.checked, row.action.is_some()));
    let focused=state.focus.current==Some(row.id) && row.action.is_some();
    if focused { p.rect_filled(r,CornerRadius::ZERO,Color32::WHITE); }
    let u=(16.0*unit/30.0).min(r.height()/32.0);
    check(p,Rect::from_center_size(pos2(r.left()+20.0*unit,checkbox_center_y(r,s)),vec2(30.0*u,30.0*u)),
        row.checked,u,focused,row.action.is_some());
    wrapped_row_text(&p.with_clip_rect(label), label, &row.label, 14.0*t,
        if focused{FOCUS}else{normal});
    activated
}

// Use the host's exact active-facet count. The model's games vector has
// already been filtered by COMMITTED settings, so it cannot prove a preview
// result total for the pending draft (especially offline).
fn pending_facet_count(draft: &FilterDraft, sort: LibrarySortMode) -> usize {
    filter_for_draft(draft, sort).active_filter_count()
}

fn filter_for_draft(draft: &FilterDraft, sort: LibrarySortMode) -> crate::bigpicture::screens::library_search::LibraryFilterState {
    crate::bigpicture::screens::library_search::LibraryFilterState {
        extra: draft.gap16_facets.clone(),
        deck_verified_only: draft.deck_filter == DeckFilter::Verified,
        deck_playable_or_verified: draft.deck_filter == DeckFilter::PlayableOrVerified,
        steamos: draft.steamos_filter,
        controller_full: draft.controller_full_only,
        ready_only: draft.ready_only,
        install_scope: draft.install_scope,
        genre_tags: draft.selected_tags.clone(),
        sort_mode: sort,
    }
}

// A transparent, measured inline object participates in the SAME text wrap
// as the translated sentence. It never becomes a separate right-aligned
// footer prompt, clickable control, or fixed-width locale spacer.
const FILTER_HINT_OBJECT: &str = "\u{fffc}";

// Same supported locales as the native SteamOS radio labels. Describe this
// sheet's actual two-way shortcut and staged Apply rather than suggesting
// that the shortcut is the only way out, or that it commits the draft.
fn filter_shortcut_copy(lang: i18n::Lang) -> &'static str {
    match lang {
        i18n::Lang::English => "Use {key} to open or close this panel. Only Apply updates library views.",
        i18n::Lang::SimplifiedChinese => "按 {key} 打开或关闭面板。只有选择“应用”才会更新库视图。",
        i18n::Lang::French => "Ouvrez ou fermez le panneau avec {key}. Seul « Appliquer » met à jour les vues de la bibliothèque.",
        i18n::Lang::Spanish => "Abre o cierra el panel con {key}. Solo «Aplicar» actualiza las vistas de la biblioteca.",
        i18n::Lang::Russian => "Нажмите {key}, чтобы открыть или закрыть панель. Виды библиотеки обновляет только «Применить».",
    }
}

struct FilterIntro {
    text: String,
    galley: std::sync::Arc<egui::Galley>,
    badge: Option<(Rect, SteamGlyph, GlyphFamily)>,
}

fn filter_intro_width(viewport: Rect, s: f32) -> f32 {
    // The existing scroll thumb occupies the rightmost 8 logical points.
    // Keep clear of it and leave breathing room even at narrow scales.
    (viewport.width() - (8.0 + 4.0*s).min(viewport.width()*0.15)).max(1.0)
}

fn layout_filter_intro(p: &Painter, width: f32, s: f32, base: &str,
    hint: Option<(GlyphFamily, &str)>, ink: Color32) -> FilterIntro {
    let width = width.max(1.0);
    let format = egui::TextFormat { font_id: w::font(14.0*s),
        color: ink, line_height: Some(27.5*s), ..Default::default() };
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width;
    job.append(base, 0.0, format.clone());

    let Some((family, sentence, before, after)) = hint.and_then(|(family,sentence)| {
        let (before,after) = sentence.split_once(FILTER_HINT_OBJECT)?;
        (!after.contains(FILTER_HINT_OBJECT)).then_some((family,sentence,before,after))
    }) else {
        return FilterIntro { text: base.into(), galley: p.layout_job(job), badge: None };
    };
    let glyph = if family == GlyphFamily::Keyboard { SteamGlyph::KeyCap("F3") }
        else { SteamGlyph::from_press(Press::X,family) };
    let glyph_h = 18.5*s;
    let glyph_w = super::super::glyphs::measure_glyph(p,glyph,family,glyph_h,s);
    let padding = (3.0*s).min(width*0.07);
    let desired = (glyph_w+2.0*padding).min(width);
    // The object is a single non-whitespace glyph (so line breaking will not
    // discard it). Adjust its own font size using measured advance, not a
    // fixed number of spaces or a guessed glyph width. Paint the actual
    // controller glyph/keyboard keycap inside its final advance.
    let marker_width = |size| p.layout_no_wrap(FILTER_HINT_OBJECT.into(),
        w::font(size), Color32::TRANSPARENT).size().x;
    let mut marker_size = 14.0*s;
    for _ in 0..3 {
        let measured = marker_width(marker_size);
        if !measured.is_finite() || measured <= 0.0 { break; }
        marker_size = (marker_size * desired/measured).clamp(1.0, 64.0*s);
    }
    let prefix = format!(" {before}");
    job.append(&prefix, 0.0, format.clone());
    job.append(FILTER_HINT_OBJECT, 0.0, egui::TextFormat {
        font_id: w::font(marker_size), color: Color32::TRANSPARENT,
        line_height: Some(27.5*s), ..Default::default()
    });
    job.append(after, 0.0, format);
    let galley = p.layout_job(job);
    let marker = FILTER_HINT_OBJECT.chars().next().unwrap();
    let badge = galley.rows.iter().find_map(|row| {
        let slot = row.glyphs.iter().find(|g| g.chr==marker)?;
        let local_x = row.pos.x+slot.pos.x;
        let usable = (slot.advance_width-2.0*padding).min(glyph_w)
            .min((width-local_x).max(0.0));
        if !usable.is_finite() || usable <= 0.0 || glyph_w <= 0.0 { return None; }
        let h = glyph_h * (usable/glyph_w).min(1.0);
        let rect = Rect::from_center_size(
            pos2(local_x+slot.advance_width*0.5,row.rect().center().y),
            vec2(usable,h));
        (rect.left()>=-0.5 && rect.right()<=width+0.5).then_some((rect,glyph,family))
    });
    // If an extreme viewport or font cannot admit the measured object,
    // omit the complete shortcut sentence rather than leave an invisible
    // key in the middle of an instruction.
    if badge.is_none() {
        let mut fallback = egui::text::LayoutJob::default();
        fallback.wrap.max_width=width;
        fallback.append(base,0.0,egui::TextFormat { font_id:w::font(14.0*s),
            color:ink,line_height:Some(27.5*s),..Default::default() });
        return FilterIntro {text:base.into(),galley:p.layout_job(fallback),badge:None};
    }
    let label = if family==GlyphFamily::Keyboard { "F3" } else { "X" };
    FilterIntro { text: format!("{base} {}",sentence.replace(FILTER_HINT_OBJECT,label)),
        galley, badge }
}

fn paint_filter_intro(p: &Painter, at: Pos2, intro: FilterIntro, s: f32, ink: Color32) -> Rect {
    let origin = at - intro.galley.rect.min.to_vec2();
    let rect = paint::line_galley(p,at,Align2::LEFT_TOP,&intro.text,intro.galley,ink);
    if let Some((badge,glyph,family))=intro.badge {
        super::super::glyphs::paint_glyph(p,badge.translate(origin.to_vec2()),glyph,
            family,super::super::glyphs::GlyphStyle::FooterLight,s);
    }
    rect
}

// An oversized localized row reveals its leading control AND as much of its
// label as fits, rather than making the bottom of the label the input target.
// Touch/wheel may then read the rest without automatic focus snapping back.
fn follow_centered_filter_row(scroll: &mut Scroller, row: Rect, viewport: Rect, pos: f32) {
    let top = row.top() - viewport.top() + pos;
    let view = viewport.height();
    if row.height() > view {
        scroll.target = top.max(0.0);
    } else {
        scroll.reveal(top, top + row.height(), view, 10.0);
    }
}

fn apply_anchor_reflow(scroll: &mut Scroller, shift: f32, content: f32, view: f32) {
    scroll.pos += shift;
    scroll.target += shift;
    scroll.clamp(content, view);
}

pub(super) fn draw_centered_live(state:&mut LibraryFilterDrawerState,ui:&mut Ui,screen:Rect,
    scale:f32,m:&LibraryModel)->(Option<LibraryAction>,bool) {
    draw_centered_live_for_language(state, ui, screen, scale, m, i18n::language())
}

fn draw_centered_live_for_language(state: &mut LibraryFilterDrawerState, ui: &mut Ui,
    screen: Rect, scale: f32, m: &LibraryModel, lang: i18n::Lang) -> (Option<LibraryAction>, bool)
{
    if !primitives::rect_is_finite(screen){return (None,false);}
    let scope = FilterDrawerScope::of(m);
    if let Some(prior) = &state.gap16.live_scope {
        if *prior != scope {
            // A drill or actual sort rebuild can replace/reorder the grid
            // without changing the tab, page visit or committed facets.
            state.gap16.live_input = FilterDrawerInput::default();
            return state.finish_filter(false);
        }
    } else {
        state.gap16.live_scope = Some(scope);
    }
    let live=state.w08_controls.then(|| w08_live_view(ui,m)).flatten();
    let Some(draft) = state.draft_for_live(m, live) else { return state.finish_filter_live(ui,live,false); };
    let selection=centered_filter_values(m.active_tab, &draft);
    let units = FilterUnits::for_sheet(ui, scale);
    let FilterUnits { css: s, text: t } = units;
    let bounds=Rect::from_min_max(pos2(screen.left(),(screen.top()+chrome::header_height(screen,s)).min(screen.bottom())),screen.max).intersect(ui.clip_rect());
    if !bounds.is_positive(){return (None,false);}
    let width=(screen.width()*0.488).max((376.0*s).min(bounds.width()*0.92)).min(bounds.width()*0.94);
    // screen ends at the persistent footer. The top margin is taken from
    // the full window, not the already-shortened scroll area.
    let top=(screen.top()+ui.ctx().content_rect().height()*0.084).max(bounds.top());
    let panel=Rect::from_min_max(pos2(bounds.center().x-width*0.5,top),pos2(bounds.center().x+width*0.5,bounds.bottom()));
    if !panel.is_positive(){return (None,false);}
    let first=steamos_filter_id(selection.steamos);
    let opening=!state.gap16.started;
    if opening{state.gap16.started=true;state.focus.current=Some(first);state.scroll=Scroller::default();}
    let first_pass = ui.ctx().current_pass_index() == 0;
    let active = ui.is_enabled() && crate::bigpicture::handoff::focused(ui.ctx())
        && ui.is_visible() && ui.opacity() >= 0.99;
    let locale_changed = first_pass && active
        && state.gap16.language_locale.replace(lang).is_some_and(|old| old != lang);
    let suppress_input = (first_pass && std::mem::take(&mut state.gap16.suppress_input))
        || locale_changed;
    if first_pass {
        state.gap16.live_input.begin(ui.ctx().cumulative_frame_nr(), active, &selection);
        // Caption changes retire old input even if this catalog happens
        // to sort into the same order and its hit rectangles are unchanged.
        if locale_changed { state.gap16.live_input.retire_layer(); }
    }
    let inset=(width*0.059).max(12.0*s).min(width*0.13);
    let viewport=Rect::from_min_max(panel.min+vec2(inset,18.0*s),
        pos2(panel.right()-inset,panel.bottom()-2.0*s)).intersect(bounds);
    if !viewport.is_positive(){return (None,false);}
    // The true body excludes the caller's persistent footer. A touch that
    // starts on the frame/scrim isn't a scroll for this sheet.
    let touch = if state.w08_controls && first_pass && active && !opening && !suppress_input {
        state.w08_touch.read_gesture(ui, viewport, true)
    } else {
        if first_pass { state.w08_touch = W08Touch::default(); }
        W08TouchSample::default()
    };
    if touch.scrolled {
        state.gap16.manual_scroll = true;
        let old_pos = state.scroll.pos;
        // A held drag owns position before paint and cannot overshoot the
        // last known extent for a frame when it reaches the bottom.
        state.scroll.target = state.scroll.pos;
        touch.apply(&mut state.scroll);
        if let Some((_, height)) = state.gap16.scroll_extent.filter(|(clip, _)| *clip == viewport) {
            state.scroll.clamp(height, viewport.height());
        }
        if state.scroll.pos != old_pos { ui.ctx().request_repaint(); }
    }
    // A settled frame can immediately follow a final sub-point scroll step,
    // or a font/scale change can leave one row's rectangle unchanged. Retire
    // the old contact in either case, without stealing a new pad direction.
    let painted = (viewport, units, state.scroll.pos.max(0.0));
    let layout_changed = first_pass && state.gap16.painted_layout.replace(painted)
        .is_some_and(|previous| previous != painted);
    if layout_changed { state.gap16.live_input.retire_layer(); }
    let dialog_receipt = library_dialog_contrast(ui);
    let dialog_high = dialog_receipt.unwrap_or_else(|| is_high_contrast_ctx(ui.ctx()));
    let shell = if !dialog_high && crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ui.ctx()) {
        paint_library_dialog_backdrop(ui, screen, bounds, s);
        primitives::sp_modal_shell_without_scrim(ui, bounds, panel, None, s)
    } else {
        primitives::sp_modal_shell(ui, bounds, panel, 1.0, None, s)
    };
    if first_pass {
        // The shell lives outside Focus's drawer input fence. Its egui hit ID
        // survives an inner Back/disclosure transition, but that old contact
        // must not cancel the new layer or discard the entire draft.
        let tap = &mut state.gap16.live_input.outside_tap;
        if !active || opening || suppress_input || touch.blocks_tap || layout_changed
            || state.press || state.dir.is_some()
        {
            tap.armed = false;
        } else {
            let to_local = ui.ctx().layer_transform_from_global(ui.layer_id());
            let released = tap.primary_release(ui, |pos| {
                let pos = to_local.map_or(pos, |transform| transform * pos);
                bounds.contains(pos) && !panel.contains(pos)
            });
            if shell.dismissed_outside && released {
                return state.finish_filter_live(ui,live,false);
            }
        }
    }
    let p=ui.painter().with_clip_rect(panel.intersect(bounds));
    p.rect_filled(panel,CornerRadius::ZERO,Color32::from_rgb(16,22,29));
    let row_h=(29.0*s).max(paint::MIN_HIT_TARGET_PX);
    let radio_h=(40.0*s).max(paint::MIN_HIT_TARGET_PX);
    let footer_h=(40.0*s).max(24.0*t+12.0*s).max(paint::MIN_HIT_TARGET_PX);
    let body=menu::clipped_child(ui,viewport,viewport);
    let paintp=body.painter().with_clip_rect(viewport);
    // Input from the first wheel frame arrives before the scroller has
    // diverged from its target. Retire a concurrent press/release now,
    // including raw wheel input whose smooth delta was already consumed.
    let manual_wheel = body.rect_contains_pointer(viewport.intersect(body.clip_rect()))
        && body.input(library_vertical_wheel_active);
    let mut blocked=opening || suppress_input || touch.blocks_tap || !first_pass || !active;
    // The Library producer stamps this exact pass only when its open drawer
    // is the front layer (no QAM/menu/game/OSK/PIN/other modal). Require a
    // consecutive admitted paint too: resumed or newly opened layers cannot
    // consume a key that belonged to the previous layer.
    let frame=ui.ctx().cumulative_frame_nr();
    let front=first_pass && active && dialog_receipt.is_some() && m.filter_scope.is_some()
        && ui.ctx().viewport_id()==egui::ViewportId::ROOT
        && !m.search_open && !ui.ctx().egui_wants_keyboard_input();
    let previously_front=state.gap16.footer_front_frame
        .and_then(|old|old.checked_add(1))==Some(frame);
    if first_pass {
        state.gap16.footer_front_frame=front.then_some(frame);
    }

    let groups = centered_groups(m, &selection, lang);
    // begin_drawer walks the preceding paint's registration order. A
    // catalog re-rank or collapse must publish the new order before a
    // direction edge (or hover at the old row position) can claim it.
    let reconcile = first_pass && active && !opening && state.gap16.choice_order_changed(&groups);

    // A dynamic option can disappear on refresh. Recover only a stable
    // surviving neighbor from the preceding observed choice order, not a new
    // occupant of its position. A recovered focus never claims this pass's A.
    if first_pass && active {
        if let Some(group) = state.gap16.edit {
            let current = state.focus.current;
            if !current.is_some_and(|id| !Navigation::pad_skips(Some(group), &groups, id)) {
                let neighbor = groups.iter().find(|(g, _)| *g == group)
                    .and_then(|(_, rows)| current.and_then(|id| state.gap16.observed_neighbor(group, id, rows)));
                let target = neighbor.unwrap_or_else(|| group.id());
                // A surviving old key is still a member of this entered
                // group. If none survives, return to the actual group header.
                if neighbor.is_none() {
                    state.gap16.edit = None;
                    state.gap16.live_input.retire_layer();
                }
                state.focus.current = Some(target);
                state.focus.by_pointer = false;
                state.gap16.reveal = Some(target);
                blocked = true;
            }
        } else if let Some(group) = state.focus.current.and_then(|id| Navigation::choice_group(&groups, id)) {
            // A retained pointer hover or fallback cannot admit a child to
            // the outer pad layer or lend its old A to the group header.
            state.focus.current = Some(group.id());
            state.gap16.reveal = Some(group.id());
            blocked = true;
        }
    }
    let current = state.focus.current;
    let in_footer = current == Some(cancel_id()) || current == Some(centered_apply_id());
    // Give the two horizontal footer buttons a real controller path. Do
    // not redirect left/right from content rows or select a disabled Apply.
    let raw_dir = state.dir.take();
    let dir = raw_dir.filter(|d| {
        matches!(d, Dir::Up | Dir::Down) || in_footer && matches!(d, Dir::Left | Dir::Right)
    });
    let press=std::mem::take(&mut state.press);
    let scroll_in_motion=(state.scroll.pos-state.scroll.target).abs()>0.5;
    if front && (!previously_front || opening || suppress_input)
        && ui.input(|i| i.events.iter().any(|event| matches!(event,
            egui::Event::Key {key:egui::Key::F3,pressed:true,repeat:false,modifiers,..}
                if *modifiers==egui::Modifiers::NONE)))
    {
        // The opening/resumed frame belongs to neither old F3 nor an A
        // paired with it. Do not consume that key on behalf of a stale layer.
        blocked=true;
    }
    if front && previously_front && !opening && !suppress_input
        && crate::bigpicture::input::take_footer_key(ui.ctx(),egui::Key::F3)
    {
        let competing=press || raw_dir.is_some() || touch.blocks_tap || scroll_in_motion || manual_wheel
            || ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space)
                || i.pointer.primary_down() || i.pointer.primary_pressed() || i.pointer.primary_released());
        // Mixed contact/confirmation and cancel must not apply a draft or
        // retarget a press. Consume the fresh F3 edge, suppress the mixed
        // frame, and leave the original draft untouched.
        if !blocked && !competing {
            return state.finish_filter_live(ui,live,false);
        }
        blocked=true;
    }
    blocked |= reconcile;
    let edit = state.gap16.edit;
    let step_direction = dir.filter(|_| !blocked && !manual_wheel);
    state.focus.begin_drawer(&body,step_direction,
        !blocked&&!layout_changed&&!scroll_in_motion&&!manual_wheel&&raw_dir.is_none()&&press,
        |id| Navigation::pad_skips(edit, &groups, id), false);
    if manual_wheel || touch.blocks_tap || reconcile || locale_changed || layout_changed {
        // Keep clipped hit geometry registered for the next fresh tap,
        // but do not let this frame claim a click or its focus cue.
        state.focus.retire_drawer_pointer_for_repaint();
    }
    if reconcile { ui.ctx().request_repaint(); }
    // The scroll tail is a two-button row. Override the tentative horizontal
    // move before any item consumes input, including when the tail is clipped.
    if in_footer && matches!(step_direction, Some(Dir::Left | Dir::Right)) {
        let target = match (current, raw_dir) {
            (Some(id), Some(Dir::Right)) if id == cancel_id() && state.draft_dirty() => centered_apply_id(),
            (Some(id), Some(Dir::Left)) if id == centered_apply_id() => cancel_id(),
            (Some(id), _) if id == centered_apply_id() && state.draft_dirty() => centered_apply_id(),
            _ => cancel_id(),
        };
        state.focus.redirect_direction(target);
    }
    let moved_by_pad = step_direction.is_some() && state.focus.moved;
    // Directions still navigate while revealing a target; an old A/pointer
    // edge must not authorize a partially animated tail or facet.
    blocked |= scroll_in_motion || manual_wheel || layout_changed;
    let pad_current = state.focus.current;
    let scroll=state.scroll.pos.max(0.0);
    let start=viewport.top()-scroll;
    let mut y=start+13.0*s;
    let gap=6.0*s;
    let high=is_high_contrast_ctx(ui.ctx());
    let normal=if high{Color32::WHITE}else{INK};
    let mut action=None;
    let mut enter_group=None;
    let mut chosen_group=None;
    let lang = i18n::language();
    let text_width = filter_intro_width(viewport, s);
    let title = t!("Library filters|library-filter");
    let title_galley = filter_text_block(&paintp, title, w::font_bold(26.0 * t),
        32.5 * t, text_width, Color32::WHITE);
    let title = paint::line_galley(&paintp, pos2(viewport.left(), y), Align2::LEFT_TOP,
        title, title_galley, Color32::WHITE);
    y = title.bottom() + 5.0 * s;
    let info_label=format!("{} {}", t!("Choose which games to show in your library and collections."),
        t!("These filters affect all library views and collections."));
    let hint = filter_shortcut_copy(lang).replace("{key}", FILTER_HINT_OBJECT);
    let hint_family=live_filter_hint(ui,m);
    let intro_ink=if high { Color32::WHITE } else { Color32::from_rgb(184,188,191) };
    let intro=layout_filter_intro(&paintp,text_width,t,&info_label,
        hint_family.map(|family|(family,hint.as_str())),intro_ink);
    let info=paint_filter_intro(&paintp,pos2(viewport.left(),y),intro,t,intro_ink);
    y=info.bottom()+4.0*s;
    let [heading,compatible,untested,all]=steamos_filter_labels(lang);
    let heading_galley = filter_text_block(&paintp, heading, w::font(16.0 * t),
        24.0 * t, text_width, normal);
    let heading = paint::line_galley(&paintp, pos2(viewport.left(), y), Align2::LEFT_TOP,
        heading, heading_galley, normal);
    y = heading.bottom();
    for (index, (mode, label)) in SteamOsFilter::MODES.into_iter().zip([compatible,untested,all]).enumerate() {
        let chosen=selection.steamos==mode;
        let desc=match mode{
            SteamOsFilter::Compatible=>t!("Show only games compatible with SteamOS."),
            SteamOsFilter::CompatibleOrUntested=>steamos_compatible_or_untested_filter_description(lang),
            SteamOsFilter::All=>t!("Show all games, including those that may not run well on SteamOS."),
        };
        let (r, activated) = draw_steamos_filter_row(&body, &paintp, &mut state.focus,
            &mut state.gap16.steamos_taps[index], viewport, y, radio_h, units, normal, mode, label, desc, chosen,
            blocked, Some(&mut state.gap16.live_input));
        if activated&&action.is_none(){
            action=Some(LibraryAction::SetSteamOsFilter(mode));
        }
        y=r.bottom()+2.0*s;
    }
    let deck_label = t!("Use Steam Deck filters|library-filter");
    let deck_caution = t!("Steam Deck ratings may not apply to your device.");
    let deck_options = deck_filter_options(selection.deck);
    let deck_selected = deck_options.iter().find(|row| row.checked);
    // Closing the disclosure must not conceal an active Deck predicate,
    // particularly when the independent SteamOS radio reads All games.
    let deck_desc = deck_selected.map_or_else(|| deck_caution.to_string(),
        |row| format!("{deck_caution}\n{}", row.label));
    let deck_a11y = deck_selected.map_or_else(|| deck_label.to_string(),
        |row| format!("{deck_label}: {}", row.label));
    let (deck, deck_title, deck_details) =
        deck_disclosure_rows(&paintp, viewport, y, radio_h, units, deck_label, &deck_desc);
    let deck_id = deck_options_id();
    let (_, toggle_advanced) = state.gap16.live_input.control(&body, &mut state.focus, deck_id,
        deck, viewport, blocked, |focus| Some(button(&body, focus, deck_id, deck, viewport, &deck_a11y)));
    let deck_focused = state.focus.current == Some(deck_id);
    paintp.rect_filled(deck, CornerRadius::ZERO,
        if deck_focused { Color32::WHITE } else { SpPalette::GREYNEUTRAL_6 });
    wrapped_row_text(&paintp.with_clip_rect(deck_title), deck_title, deck_label, 16.0*t,
        if deck_focused { FOCUS } else { normal });
    wrapped_row_text(&paintp.with_clip_rect(deck_details), deck_details, &deck_desc, 14.0*t,
        if deck_focused { if high { SpPalette::FOCUS_INK } else { FOCUS } }
        else if high { normal } else { MUTED });
    y=deck.bottom()+4.0*s;
    if scope_hint_for(m.active_tab,selection.install)==Some(InstallScope::InstalledLocal) {
        y=inline_installed_summary(&paintp,viewport,y,units,normal)+4.0*s;
    }
    if state.gap16.advanced {
        for row in deck_options {
            let h=checkbox_height(&paintp,viewport,row_h,units,&row);
            if draw_checkbox(state,&body,&paintp,viewport,y,h,units,normal,&row,blocked)&&action.is_none(){action=row.action;}
            y+=h+2.0*s;
        }
    }
    for (group,rows) in &groups {
        let header_h=(42.0*s).max(row_text_height(&paintp,viewport.width()-32.0*s,group.title(),18.0*t,12.0*s));
        let heights: Vec<_>=rows.iter().map(|row|checkbox_height(&paintp,viewport,row_h,units,row)).collect();
        let h=header_h+heights.iter().map(|h|*h+2.0*s).sum::<f32>()+8.0*s;
        let panel_group=full_width_filter_row(viewport,y,h);
        let group_id = group.id();
        let within = edit == Some(*group) || state.focus.current == Some(group_id);
        paintp.rect_filled(panel_group,CornerRadius::ZERO,
            if within { FOCUS } else { SpPalette::GREYNEUTRAL_6 });
        let heading=full_width_filter_row(viewport,y,header_h);
        let (_, activate_group) = state.gap16.live_input.control(&body, &mut state.focus, group_id,
            heading, viewport, blocked, |focus| Some(button(&body, focus, group_id, heading, viewport, group.title())));
        let group_focused = state.focus.current == Some(group_id);
        if group_focused {paintp.rect_filled(heading,CornerRadius::ZERO,Color32::WHITE);}
        wrapped_row_text(&paintp,Rect::from_min_max(heading.min+vec2(16.0*s,0.0),pos2((heading.right()-16.0*s).max(heading.left()+17.0*s),heading.bottom())),
            group.title(),18.0*t,if group_focused{FOCUS}else{Color32::WHITE});
        if activate_group && enter_group.is_none() {
            enter_group=state.gap16.choice_anchor(*group,rows).map(|id|(*group,id));
        }
        y+=header_h;
        for (row,h) in rows.iter().zip(heights) {
            if draw_checkbox(state,&body,&paintp,viewport,y,h,units,normal,row,blocked)&&action.is_none(){
                action=row.action.clone();
                // Actual accepted contact on a visible child, or A in the
                // admitted group, not mere pointer hover or traversal.
                chosen_group=Some((*group,row.id));
            }
            y+=h+2.0*s;
        }
        y=panel_group.bottom()+gap;
    }
    let count_label = t!("Filters ({n})", n = pending_facet_count(&draft, m.sort_mode));
    let count_h = row_text_height(&paintp, viewport.width(), &count_label, 15.0*t, 8.0*s).max(26.0*s);
    wrapped_row_text(&paintp, Rect::from_min_size(pos2(viewport.left(), y),
        vec2(viewport.width(), count_h)), &count_label, 15.0*t, normal);
    y += count_h + gap;
    let clear=full_width_filter_row(viewport,y,row_h.max(24.0*t+6.0*s));
    let clear_id = drawer_clear_filters_id();
    let (_, activate_clear) = state.gap16.live_input.control(&body, &mut state.focus, clear_id,
        clear, viewport, blocked, |focus| Some(primitives::sp_row_action(&body, focus, clear_id,
            clear, viewport, t!("Clear filters"), None, None, false, t)));
    if activate_clear && action.is_none() { action = Some(LibraryAction::ClearFilters); }
    y=clear.bottom()+12.0*s;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let save_dynamic = if state.w08_controls && m.can_manage_local_collections
        && m.active_tab.has_gap16_filter_sheet() && !m.search_open && m.search_query.is_empty()
        && m.drilled_collection.is_none()
    {
        let same_scope = ui.data(|d| d.get_temp::<FilterScope>(w08_view_id().with("scope")))
            == m.filter_scope;
        let prepared = state.dynamic_save_draft(m, live.filter(|_| same_scope && ui.is_enabled()),
            ui.ctx().cumulative_frame_nr());
        let label = if prepared.is_some() { std::borrow::Cow::Borrowed(dynamic_save_label()) }
            else { std::borrow::Cow::Owned(format!("{} · {}", dynamic_save_label(), t!("Unavailable"))) };
        let label = label.as_ref();
        let h = row_h.max(row_text_height(&paintp, viewport.width() - 28.0*s, label, 15.0*t, 8.0*s));
        let save = full_width_filter_row(viewport, y, h);
        let id = Id::unique("bp-filter-save-dynamic");
        let (_, activated) = state.gap16.live_input.control(&body, &mut state.focus, id, save,
            viewport, blocked, |focus| facet_hit(&body, focus, id, save, viewport,
                label, egui::Role::Button, false, prepared.is_some()));
        let focused = prepared.is_some() && state.focus.current == Some(id);
        paintp.rect_filled(save, CornerRadius::ZERO,
            if focused { Color32::WHITE } else { SpPalette::GREYNEUTRAL_6 });
        let text_rect = Rect::from_min_max(save.min + vec2(12.0*s, 0.0),
            pos2((save.right() - 12.0*s).max(save.left() + 13.0*s), save.bottom()));
        wrapped_row_text(&paintp, text_rect, label, 15.0*t,
            if focused { FOCUS } else if prepared.is_some() { normal } else { MUTED });
        y = save.bottom() + 12.0*s;
        if activated { prepared } else { None }
    } else { None };

    // Both actions are ordinary clipped scroll content. They never obscure
    // the official first viewport or receive a click before being revealed.
    let (cancel,apply)=scroll_tail_buttons(viewport,y,footer_h,gap);
    let (_, activate_cancel) = state.gap16.live_input.control(&body, &mut state.focus, cancel_id(),
        cancel, viewport, blocked, |focus| Some(primitives::sp_button_with_text_scale(&body, focus, cancel_id(), cancel,
            viewport, None, t!("Cancel"), SpButtonKind::Neutral, s, t/s)));
    let dirty=state.draft_dirty();
    let apply_id = centered_apply_id();
    let activate_apply=if dirty {
        state.gap16.live_input.control(&body, &mut state.focus, apply_id, apply, viewport, blocked,
            |focus| Some(primitives::sp_button_with_text_scale(&body, focus, apply_id, apply, viewport, None,
                t!("Apply"), SpButtonKind::Neutral, s, t/s))).1
    } else {
        paintp.rect_filled(apply,CornerRadius::ZERO,SpPalette::GREYNEUTRAL_6);
        wrapped_row_text(&paintp,apply.shrink(8.0*s),t!("Apply"),16.0*t,MUTED);
        let visible=apply.intersect(viewport);
        if visible.is_positive(){body.interact(visible,centered_apply_id(),egui::Sense::hover()).widget_info(||
            egui::WidgetInfo::labeled(egui::Role::Button,false,t!("Apply")));}
        false
    };

    y=cancel.bottom()+12.0*s;
    if activate_cancel && actionable(cancel,viewport) {return state.finish_filter_live(ui,live,false);}
    if activate_apply && action.is_none() && enter_group.is_none() && !toggle_advanced {
        return state.finish_filter_live(ui,live,true);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(draft) = save_dynamic && action.is_none()
        && enter_group.is_none() && !toggle_advanced
    {
        // The outer drawer wraps this intent in the same FilterScope. It
        // remains open; C10 owns the naming, catalog review and real receipt.
        return (Some(LibraryAction::SaveDynamic { draft }), false);
    }
    if toggle_advanced {
        state.gap16.edit=None;
        state.gap16.advanced=!state.gap16.advanced;
        state.focus.current=Some(deck_options_id());
        state.focus.by_pointer=false;
        state.gap16.reveal=Some(deck_options_id());
        action=None;
        ui.ctx().request_repaint();
    } else if let Some((group,id))=enter_group {
        state.gap16.edit=Some(group);
        state.focus.current=Some(id);
        state.focus.by_pointer=false;
        state.gap16.reveal=Some(id);
        action=None;
        ui.ctx().request_repaint();
    } else if let Some((group,id))=chosen_group {
        // A real pointer selection can enter this group directly. It stages
        // only the activated child; hovering does not enter any group.
        state.gap16.edit=Some(group);
        state.focus.current=Some(id);
    } else if action.is_some() {
        // Independent explicit pointer actions (radio, Deck, Clear) stay
        // reachable; they leave the entered group rather than trap focus.
        state.gap16.edit=None;
    }
    if toggle_advanced {
        state.gap16.live_input.outside_tap.armed = false;
    }
    if edit != state.gap16.edit {
        state.gap16.live_input.retire_layer();
        ui.ctx().request_repaint();
    }

    // A focused Apply which became clean through a simultaneous refresh/
    // toggle must not become a latent confirmation or hop to another action.
    if state.focus.current==Some(centered_apply_id()) && !dirty {
        state.focus.current=Some(cancel_id());
        state.focus.by_pointer=false;
        state.gap16.reveal=Some(cancel_id());
    }
    state.focus.end(&[first,cancel_id()],cancel_id());
    if first_pass && active {
        if let Some(group)=state.gap16.edit {
            // Hovering a different visible control does not move pad focus
            // out of an explicitly entered group. Only a real activation
            // above or the existing B handler may change the layer.
            if !state.focus.current.is_some_and(|id| !Navigation::pad_skips(Some(group), &groups, id)) {
                let target = pad_current.filter(|id| !Navigation::pad_skips(Some(group), &groups, *id));
                state.focus.current=target.or(Some(group.id()));
                if target.is_none() {
                    state.gap16.edit=None;
                    state.gap16.live_input.retire_layer();
                }
                state.focus.by_pointer=false;
            }
            if let Some(id)=state.focus.current.filter(|id| !Navigation::pad_skips(Some(group), &groups, *id)) {
                state.gap16.anchors[group as usize]=Some(id);
            }
        } else if let Some(group)=state.focus.current.and_then(|id| Navigation::choice_group(&groups,id)) {
            // Keep direct child contact available but restore the logical
            // outer target after an unaccepted contact or hover.
            state.focus.current=Some(group.id());
        }
        state.gap16.remember_choices(&groups);
    }
    let current=state.focus.current;
    let focused_content=state.focus.focused().and_then(|(r,_)|
        current.map(|id|(id,r.top()-viewport.top()+scroll)));
    let shift=state.gap16.anchor_shift(focused_content);
    let content=(y-start).max(0.0);
    if first_pass { state.gap16.scroll_extent = Some((viewport, content)); }
    let reveal = if first_pass && active && !touch.blocks_tap && !manual_wheel {
        state.gap16.reveal.take().filter(|id| Some(*id) == current)
    } else { None };
    if manual_wheel {
        state.gap16.manual_scroll = true;
    } else if first_pass && !touch.blocks_tap
        && (reveal.is_some() || moved_by_pad || (!blocked && press && !state.focus.by_pointer))
    {
        // A deliberate pad edge regains focus-follow. Merely lifting a
        // finger, leaving the pointer hovering or refreshing rows doesn't.
        state.gap16.manual_scroll = false;
    }
    let reflow = first_pass && !state.gap16.manual_scroll && !moved_by_pad && reveal.is_none()
        && shift.is_finite() && shift.abs()>0.5;
    // Apply the signed content delta to the old coordinates before the
    // scroller clamps them to the NEW extent. A shrinking tail otherwise
    // loses the removed height twice. Do not additionally follow focus;
    // that would substitute a different screen anchor.
    if reflow {
        apply_anchor_reflow(&mut state.scroll, shift, content, viewport.height());
        ui.ctx().request_repaint();
    }
    if first_pass && active && !state.gap16.manual_scroll && !reflow
        && (!state.focus.by_pointer || reveal.is_some())
        && let Some((row, Place::Page)) = state.focus.focused()
    {
        // Resolve the live target before stepping/drawing the thumb. New
        // directional edges remain legal even while the previous reveal is
        // moving; only activation must wait for settled painted geometry.
        follow_centered_filter_row(&mut state.scroll, row, viewport, scroll);
    }
    // Don't add synthetic wheel movement on top of the same owned touch.
    menu::scroll_body_with_follow(&body,&state.focus,&mut state.scroll,viewport,content,0.0,
        first_pass && active && !touch.blocks_tap,false);
    if !blocked && !toggle_advanced && enter_group.is_none() {
        if let Some(action)=action {
            state.stage_filter(action);
            ui.ctx().request_repaint();
        }
    }
    (None,false)
}


#[cfg(test)]
mod w40_library_filter_tests {
    use super::*;

    fn model(tab: LibraryTab, id: &str) -> LibraryModel {
        LibraryModel {
            filter_scope: Some(FilterScope { owner: 41, visit: 11, epoch: 19 }),
            ready_only: false, shortcut_view: Default::default(), shortcut_revision: 0,
            import_scope: None, active_tab: tab, counts: Default::default(),
            sort_mode: LibrarySortMode::Title, explicit_search_sort: None, active_filter_count: 0,
            search_open: false, search_query: String::new(), deck_filter: DeckFilter::Any,
            steamos_filter: SteamOsFilter::All, controller_full_only: false, install_scope: InstallScope::All,
            selected_tags: Default::default(), gap16_facets: Default::default(), gap16_languages: Vec::new(),
            available_tags: Vec::new(),
            drilled_collection: (tab == LibraryTab::Collections).then(|| (
                CollectionKey::AccountStatic { owner: 41, id: id.into() }, "Same title".into())),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            typed_members: Default::default(),
            games: Vec::new(), collections: Vec::new(), shortcuts: Vec::new(),
            can_manage_local_collections: false, remote_play_notice: None,
            loading_library: false, offline_library_empty: false,
        }
    }

    #[test]
    fn w52_context_copy_keeps_category_keys_and_ready_action() {
        let m = model(LibraryTab::AllGames, "");
        let mut selected = FilterValues::from_model(&m, None);
        selected.categories.insert(24);
        selected.ready = Some(false);
        let groups = centered_groups(&m, &selected, i18n::language());
        let modes = &groups[0].1;
        let [single, local] = player_filter_labels(i18n::language());
        assert_eq!(modes.len(), 4);
        for (row, category) in modes.iter().zip([2_u32, 1, 9, 24]) {
            assert_eq!(row.id, Id::unique(("gap16-category", category)));
            assert_eq!(row.action, Some(LibraryAction::ToggleCategory(category)));
            assert_eq!(row.checked, category == 24);
        }
        assert_eq!(modes[0].label, single);
        assert_eq!(modes[3].label, local);
        let ready = &groups[1].1[0];
        assert_eq!(ready.action, Some(LibraryAction::ToggleReady));
        assert_eq!(ready.label, centered_ready_status_label(i18n::language()));
        // The previous contextual catalog remains intact for the other
        // surfaces and must still resolve the original localized caption.
        assert_eq!(choices(Group::Status, &m, &selected)[0].label,
            ready_filter_label(i18n::language()));
        assert!(!ready.checked);
        assert_eq!(player_filter_labels(i18n::Lang::English),
            ["Single-player games", "Local multiplayer (shared or split screen)"]);
        // These are actual signed catalog entries, not the older
        // fallback text used only when a translation is absent.
        assert_eq!(player_filter_labels(i18n::Lang::SimplifiedChinese),
            ["单人游戏", "本地多人游戏（共享屏幕或分屏）"]);
        assert_eq!(ready_filter_label(i18n::Lang::SimplifiedChinese), "可启动");
        assert_eq!(library_filter_catalog_or("catalog", "English", "fallback"), "catalog");
        assert_eq!(library_filter_catalog_or("English", "English", "fallback"), "fallback");
        assert!(SteamOsFilter::CompatibleOrUntested.includes(Some(0)));
        assert!(SteamOsFilter::CompatibleOrUntested.includes(Some(2)));
        assert!(!SteamOsFilter::CompatibleOrUntested.includes(Some(1)));
        assert!(!SteamOsFilter::Compatible.includes(Some(0)));
    }

    #[test]
    fn m34v_genre_display_locale_keeps_canonical_keys_and_wrapped_measurement() {
        use i18n::Lang::{English, SimplifiedChinese};
        let keys = ["Action", "Strategy", "RPG", "Casual", "Racing", "Sports", "Indie",
            "Adventure", "Simulation", "Massively Multiplayer", "Free to Play", "Animation & Modeling",
            "Utilities", "Video Production", "Game Development", "Early Access"];
        let long = "An unknown historical genre with several very long words ".repeat(5);
        let mut m = model(LibraryTab::AllGames, "");
        // Keep within the real 12-row drawer budget while testing the
        // display table itself for all sixteen known catalogue keys.
        m.available_tags = keys[..10].iter().map(|key| (*key).to_owned()).collect();
        m.available_tags.push(long.clone());
        m.selected_tags = "RPG".into();
        m.sort_mode = LibrarySortMode::Size;
        let selection = FilterValues::from_model(&m, None);
        let en = centered_groups(&m, &selection, English).into_iter()
            .find(|(group, _)| *group == Group::Genre).unwrap().1;
        let zh = centered_groups(&m, &selection, SimplifiedChinese).into_iter()
            .find(|(group, _)| *group == Group::Genre).unwrap().1;
        assert_eq!(en[1].label, "Action");
        assert_eq!(zh[1].label, "\u{52a8}\u{4f5c}");
        assert_eq!(en[3].label, "RPG");
        assert_eq!(zh[3].label, "\u{89d2}\u{8272}\u{626e}\u{6f14}");
        for lang in i18n::Lang::ALL {
            let rows = choices_for_language(Group::Genre, &m, &selection, lang);
            assert_eq!(rows.len(), en.len());
            for (row, original) in rows.iter().zip(&en) {
                assert_eq!((row.id, row.checked, &row.action), (original.id, original.checked, &original.action));
                assert!(!row.label.is_empty());
            }
            for key in keys {
                let label = genre_display_label(key, lang);
                assert!(!label.is_empty());
                if lang == English { assert_eq!(label, key); }
                if lang == SimplifiedChinese { assert_ne!(label, key); }
            }
            for (index, key) in keys[..10].iter().enumerate() {
                assert_eq!(en[index+1].label, *key);
                assert_eq!(rows[index+1].id, drawer_tag_id(key));
                assert_eq!(rows[index+1].action,
                    Some(LibraryAction::ToggleTag(Some((*key).to_owned()))));
                if lang == SimplifiedChinese {
                    assert_ne!(rows[index+1].label, *key, "existing Chinese catalogue label {key}");
                }
            }
            assert_eq!(rows.last().unwrap().label, long);
            assert_eq!(pending_facet_count(&FilterDraft::from_model(&m), m.sort_mode), 1);
        }
        let filter = filter_for_draft(&FilterDraft::from_model(&m), m.sort_mode);
        use crate::bigpicture::screens::library_search::LibraryFacetEntry;
        assert!(filter.matches(&LibraryFacetEntry { genres_and_tags: &["RPG"], ..Default::default() }));
        assert!(!filter.matches(&LibraryFacetEntry { genres_and_tags: &["\u{89d2}\u{8272}\u{626e}\u{6f14}"], ..Default::default() }));
        assert_eq!(filter.sort_mode, LibrarySortMode::Size);
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut checks = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for lang in i18n::Lang::ALL {
                let rows = choices_for_language(Group::Genre, &m, &selection, lang);
                for scale in [1.0, 1.42, 1.5] {
                    for width in [188.0, 300.0, 581.5] {
                        let view = Rect::from_min_size(Pos2::ZERO, vec2(width, 800.0));
                        let minimum = (29.0_f32 * scale).max(paint::MIN_HIT_TARGET_PX);
                        for row in &rows[1..] {
                            let h = checkbox_height(ui.painter(), view, minimum, scale, row);
                            let layout = FacetCheckboxLayout::new(view, 0.0, h, scale);
                            let text_h = row_text_height(ui.painter(), layout.label.width(), &row.label, 14.0 * scale, 0.0);
                            checks.push(h >= minimum && text_h > 0.0 && text_h <= layout.label.height()+0.1
                                && layout.row.contains_rect(layout.label));
                        }
                    }
                }
            }
        });
        textures.finish(&mut out);
        assert!(!checks.is_empty() && checks.into_iter().all(|fits| fits));

        m.available_tags.clear();
        let retained = choices_for_language(Group::Genre, &m, &selection, SimplifiedChinese);
        let retained = retained.iter().find(|row| row.id == drawer_tag_id("RPG")).unwrap();
        assert_eq!(retained.label, "RPG", "retained-only historical value remains verbatim");
        assert!(retained.checked);
        assert_eq!(retained.action, Some(LibraryAction::ToggleTag(Some("RPG".into()))));
    }

    #[test]
    fn m34v_genre_locale_real_painter_reader_and_retired_input() {
        use i18n::Lang::{English, SimplifiedChinese};
        let id = drawer_tag_id("RPG");
        let english = "RPG";
        let chinese = "\u{89d2}\u{8272}\u{626e}\u{6f14}";
        for (tab, scale) in [(LibraryTab::AllGames, 1.0), (LibraryTab::AllGames, 1.42), (LibraryTab::Installed, 1.5)] {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 600.0));
            let mut m = model(tab, "");
            m.available_tags = ["Action", "RPG", "Massively Multiplayer", "Animation & Modeling", "Early Access"]
                .map(str::to_owned).to_vec();
            m.selected_tags = "RPG".into();
            m.sort_mode = LibrarySortMode::Size;
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.unwrap());
            let time = std::cell::Cell::new(1.0);
            let mut frame = |drawer: &mut LibraryFilterDrawerState, m: &LibraryModel, lang, events| {
                time.set(time.get()+0.1);
                let mut result = (None, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time.get()), focused: true, events,
                    ..Default::default()
                }, |ui| result=draw_centered_live_for_language(drawer,ui,screen,scale,m,lang));
                textures.finish(&mut out);
                let label = out.platform_output.accesskit_update.as_ref().and_then(|tree|
                    tree.nodes.iter().find(|(node_id,_)| *node_id == id.accesskit_id()))
                    .and_then(|(_,node)| node.label().map(str::to_owned));
                let painted: Vec<String> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.job.text.clone()), _ => None,
                }).collect();
                (result,label,painted)
            };
            assert_eq!(frame(&mut drawer,&m,English,vec![]).0,(None,false));
            drawer.focus.current=Some(Group::Genre.id());
            for _ in 0..4 {
                drawer.scroll.pos=drawer.scroll.target;
                assert_eq!(frame(&mut drawer,&m,English,vec![]).0,(None,false));
            }
            assert!(!drawer.handle_press(Press::A,time.get()+0.05));
            assert_eq!(frame(&mut drawer,&m,English,vec![]).0,(None,false));
            assert_eq!(drawer.focus.current,Some(id));
            let mut en_seen=false;
            for _ in 0..4 {
                drawer.scroll.pos=drawer.scroll.target;
                let (result,label,painted)=frame(&mut drawer,&m,English,vec![]);
                assert_eq!(result,(None,false));
                en_seen |= label.as_deref()==Some(english) && painted.iter().any(|s| s==english);
            }
            assert!(en_seen, "the visible row and readout use the same English label");
            let before = drawer.draft_for_live(&m,None).unwrap();

            // A contact armed on the old row, then a locale-change A+release:
            // both belong to the previous paint, even at an identical row ID.
            let rect=drawer.gap16.live_input.painted.get(&id).unwrap().0.rect;
            let pos=rect.center();
            let edge=|pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE },
                egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                    phase: if pressed {egui::TouchPhase::Start} else {egui::TouchPhase::End},
                    pos, force:None },
            ];
            assert_eq!(frame(&mut drawer,&m,English,edge(true)).0,(None,false));
            assert!(!drawer.handle_press(Press::A,time.get()+0.05));
            let (result,label,painted)=frame(&mut drawer,&m,SimplifiedChinese,edge(false));
            assert_eq!(result,(None,false));
            assert_eq!(drawer.draft_for_live(&m,None),Some(before.clone()));
            assert_eq!(drawer.focus.current,Some(id));
            let mut zh_seen=label.as_deref()==Some(chinese) && painted.iter().any(|s|s==chinese);
            for _ in 0..4 {
                drawer.scroll.pos=drawer.scroll.target;
                let (result,label,painted)=frame(&mut drawer,&m,SimplifiedChinese,vec![]);
                assert_eq!(result,(None,false));
                zh_seen |= label.as_deref()==Some(chinese) && painted.iter().any(|s|s==chinese);
            }
            assert!(zh_seen, "the real Chinese paint/readout share one label");
            // Same canonical key and removal action survive a reordered and
            // then empty source catalogue; a fresh A is required.
            m.available_tags.reverse();
            assert!(!drawer.handle_press(Press::A,time.get()+0.05));
            assert_eq!(frame(&mut drawer,&m,SimplifiedChinese,vec![]).0,(None,false));
            assert_eq!(drawer.draft_for_live(&m,None),Some(before.clone()));
            m.available_tags.clear();
            assert_eq!(frame(&mut drawer,&m,SimplifiedChinese,vec![]).0,(None,false));
            assert_eq!(drawer.focus.current,Some(id));
            for _ in 0..4 {
                drawer.scroll.pos=drawer.scroll.target;
                assert_eq!(frame(&mut drawer,&m,SimplifiedChinese,vec![]).0,(None,false));
            }
            assert!(drawer.gap16.live_input.painted.contains_key(&id));
            assert!(!drawer.handle_press(Press::A,time.get()+0.05));
            assert_eq!(frame(&mut drawer,&m,SimplifiedChinese,vec![]).0,(None,false));
            assert!(drawer.draft_for_live(&m,None).unwrap().selected_tags.is_empty());
            assert_eq!(drawer.finish_filter(false),(None,true));
            assert_eq!(m.selected_tags.iter().collect::<Vec<_>>(), ["RPG"]);
            assert_eq!(m.sort_mode,LibrarySortMode::Size);

            // Existing real draft transaction, with localized choices never
            // persisted. Clear+Cancel restores original; Clear+Apply supplies
            // one canonical empty draft and does not carry a sort change.
            for apply in [false,true] {
                let mut fresh=LibraryFilterDrawerState::new(1.0);
                fresh.bind_scope(m.filter_scope.unwrap());
                fresh.draft_for_live(&m,None).unwrap();
                fresh.stage_filter(LibraryAction::ClearFilters);
                let cleared=fresh.draft_for_live(&m,None).unwrap();
                assert!(cleared.selected_tags.is_empty());
                if apply {
                    assert_eq!(fresh.finish_filter(true),(Some(LibraryAction::ApplyFilters(cleared)),true));
                    assert_eq!(fresh.finish_filter(true),(None,true));
                } else {
                    assert_eq!(fresh.finish_filter(false),(None,true));
                }
                assert_eq!(m.selected_tags.iter().collect::<Vec<_>>(), ["RPG"]);
                assert_eq!(m.sort_mode,LibrarySortMode::Size);
            }
        }
    }

    #[test]
    fn w52_context_copy_keeps_labels_in_wrapped_filter_rows() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut observations = Vec::new();
        let mut wrapped = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            for lang in i18n::Lang::ALL {
                let [single, local] = player_filter_labels(lang);
                let [_, only, mixed, _] = steamos_filter_labels(lang);
                for scale in [1.0_f32, 1.25, 1.42, 1.5] {
                    for width in [188.0_f32, 300.0, 581.5] {
                        let view = Rect::from_min_size(Pos2::ZERO, vec2(width, 800.0));
                        let minimum = (29.0 * scale).max(paint::MIN_HIT_TARGET_PX);
                        for label in [single, local, ready_filter_label(lang), centered_ready_status_label(lang)] {
                            let choice = Choice { id: Id::NULL, label: label.into(), checked: false, action: None };
                            let h = checkbox_height(p, view, minimum, scale, &choice);
                            let layout = FacetCheckboxLayout::new(view, 0.0, h, scale);
                            let text_h = row_text_height(p, layout.label.width(), label, 14.0 * scale, 0.0);
                            observations.push((lang, scale, width, label,
                                h >= minimum && text_h > 0.0 && text_h <= layout.label.height() + 0.1
                                    && layout.label.left() > layout.row.left() + 28.0 * layout.unit
                                    && layout.row.contains_rect(layout.label)));
                        }
                        let columns = SteamosRowColumns::new(width, scale);
                        let icons = columns.icons(view, view);
                        for (label, size, line_height) in [
                            (only, 16.0, 24.0),
                            (mixed, 16.0, 24.0),
                            (steamos_compatible_or_untested_filter_description(lang), 14.0, 21.0),
                        ] {
                            let galley = filter_text_block(p, label, w::font(size * scale),
                                line_height * scale, columns.text_width(), Color32::WHITE);
                            wrapped |= galley.size().y > line_height * scale;
                            observations.push((lang, scale, width, label,
                                galley.size().is_finite() && galley.size().y > 0.0
                                    && columns.text_right < icons[0].left()
                                    && icons.iter().all(|rect| view.contains_rect(*rect))));
                        }
                    }
                }
            }
        });
        // The offline harness has no renderer consuming the generated font atlas.
        textures.finish(&mut out);
        // Four facet labels (including the centered Ready copy), plus three SteamOS texts.
        assert_eq!(observations.len(), i18n::Lang::ALL.len() * 4 * 3 * (4 + 3));
        assert!(wrapped, "at least one narrow localized row should wrap");
        for (lang, scale, width, label, fits) in observations {
            assert!(fits && !label.contains('|') && !label.is_empty(),
                "{lang:?}, scale {scale}, width {width}, label {label:?}");
        }
    }


    #[test]
    fn m52d_installed_summary_uses_native_text_size_and_preserves_scroll_tail() {
        let label = InstallScope::InstalledLocal.localized_label();
        for css in [0.8_f32, 1.0, 1.42] {
            for factor in [1.0_f32, 1.25, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 700.0));
                let viewport = Rect::from_min_size(pos2(34.0, 48.0), vec2(182.0, 600.0));
                let unit = FilterUnits { css, text: css * factor };
                let long = Choice {
                    id: Id::unique("long-facet"), label: "Shared screen cooperative adventure".into(),
                    checked: true, action: None,
                };
                let mut measured = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let painter = ui.painter().with_clip_rect(viewport);
                    let y = viewport.top() + 10.0;
                    let end = inline_installed_summary(&painter, viewport, y, unit, Color32::WHITE);
                    let h = checkbox_height(&painter, viewport, (29.0*css).max(paint::MIN_HIT_TARGET_PX), unit, &long);
                    let row = FacetCheckboxLayout::new(viewport, end+4.0*css, h, css);
                    let text_h = row_text_height(&painter, row.label.width(), &long.label, 14.0*unit.text, 0.0);
                    wrapped_row_text(&painter.with_clip_rect(row.label), row.label, &long.label, 14.0*unit.text, Color32::WHITE);
                    let tail_y = row.row.bottom()+12.0*css;
                    let tail_h = (40.0*css).max(24.0*unit.text+12.0*css).max(paint::MIN_HIT_TARGET_PX);
                    let (cancel, apply) = scroll_tail_buttons(viewport, tail_y, tail_h, 6.0*css);
                    assert!(row.row.top() >= end && row.label.height() >= text_h);
                    assert!(cancel.top() > row.row.bottom() && apply.top() > row.row.bottom());
                    assert!(cancel.right() < apply.left() && viewport.contains_rect(cancel) && viewport.contains_rect(apply));
                    assert!(FilterControlPaint::visible(cancel,viewport).is_some() && FilterControlPaint::visible(apply,viewport).is_some());
                    measured = Some((y, end));
                });
                textures.finish(&mut out);
                let (start,end) = measured.unwrap();
                let painted = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => Some(text),
                    _ => None,
                }).expect("actual installed summary text");
                let font = painted.galley.job.sections[0].format.font_id.size;
                assert!((font-14.0*unit.text).abs() < 0.05,
                    "installed summary uses text preference: css={css} factor={factor}, painted={font}");
                assert!(painted.pos.y >= start-0.05 && painted.pos.y+painted.galley.size().y <= end+0.05);
            }
        }
    }


    #[test]
    fn m52d_mixed_tag_removal_keeps_stable_focus_and_clear_receipt() {
        let mut committed = FilterDraft::default();
        let a = "A cooperative";
        let b = "B long intermediate tag that wraps over multiple lines";
        let c = "C strategy";
        for tag in [a,b,c] { committed.stage(LibraryAction::ToggleTag(Some(tag.into()))); }
        committed.stage(LibraryAction::SetInstallScope(InstallScope::InstalledLocal));
        committed.stage(LibraryAction::SetSteamOsFilter(SteamOsFilter::CompatibleOrUntested));
        let mut draft = committed.clone();
        assert_eq!(pending_facet_count(&draft,LibrarySortMode::Recent), 5);
        for (mode, count, allowed) in [
            (SteamOsFilter::Compatible,5,[false,false,true]),
            (SteamOsFilter::CompatibleOrUntested,5,[true,false,true]),
            (SteamOsFilter::All,4,[true,true,true]),
        ] {
            let mut switched=draft.clone();
            switched.stage(LibraryAction::SetSteamOsFilter(mode));
            assert_eq!([None,Some(1),Some(2)].map(|rating| mode.includes(rating)),allowed);
            assert_eq!(pending_facet_count(&switched,LibrarySortMode::Recent),count);
            switched.stage(LibraryAction::SetInstallScope(InstallScope::All));
            assert_eq!(pending_facet_count(&switched,LibrarySortMode::Recent),count-1);
        }
        let selection = |draft: &FilterDraft| FilterValues {
            deck: draft.deck_filter, steamos: draft.steamos_filter, controller_full: draft.controller_full_only,
            install: draft.install_scope, categories: draft.gap16_facets.categories.iter().copied().collect(),
            played: draft.gap16_facets.played, language: draft.gap16_facets.language.clone(),
            tags: draft.selected_tags.clone(), ready: Some(draft.ready_only),
        };
        let catalog = [a,b,c].map(str::to_owned);
        let rows = |draft: &FilterDraft, catalog: &[String]| effective_genre_choices(catalog,&draft.selected_tags)
            .into_iter().map(|(name,checked)| Choice {
                id: drawer_tag_id(name), label: name.into(), checked,
                action: Some(LibraryAction::ToggleTag(Some(name.into()))),
            }).collect::<Vec<_>>();
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 640.0));
        let viewport = screen.shrink(48.0);
        let units = FilterUnits { css: 1.0, text: 1.5 };
        let mut time = 0.0;
        let middle = drawer_tag_id(b);
        let mut frame = |drawer: &mut LibraryFilterDrawerState, draft: &FilterDraft, rows: &[Choice], press: bool| {
            time += 0.016;
            let mut activated = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(time), ..Default::default()
            }, |ui| {
                if ui.ctx().current_pass_index()!=0 {return;}
                drawer.gap16.live_input.begin(ui.ctx().cumulative_frame_nr(), true, &selection(draft));
                drawer.focus.begin_drawer(ui,None,press, |_| false,false);
                let p = ui.painter().with_clip_rect(viewport);
                let mut y = viewport.top();
                for row in rows {
                    let height = checkbox_height(&p,viewport,paint::MIN_HIT_TARGET_PX,units,row);
                    if draw_checkbox(drawer,ui,&p,viewport,y,height,units,Color32::WHITE,row,false) {
                        activated.extend(row.action.clone());
                    }
                    y += height+2.0;
                }
                drawer.focus.end(&[middle],middle);
            });
            textures.finish(&mut out);
            activated
        };
        let initial = rows(&draft,&catalog);
        drawer.gap16.remember_choices(&[(Group::Genre, initial.clone())]);
        drawer.gap16.anchors[Group::Genre as usize] = Some(middle);
        drawer.focus.current = Some(middle);
        assert!(frame(&mut drawer,&draft,&initial,false).is_empty());
        let fired = frame(&mut drawer,&draft,&initial,true);
        assert_eq!(fired,[LibraryAction::ToggleTag(Some(b.into()))]);
        for action in fired { draft.stage(action); }
        assert_eq!(pending_facet_count(&draft,LibrarySortMode::Recent),4);
        assert!(draft.selected_tags.contains(a) && !draft.selected_tags.contains(b) && draft.selected_tags.contains(c));
        assert_eq!(draft.steamos_filter,committed.steamos_filter);
        assert_eq!(draft.install_scope,committed.install_scope);
        let retained=rows(&draft,&catalog);
        assert_eq!(drawer.gap16.choice_anchor(Group::Genre,&retained),Some(middle));
        assert!(frame(&mut drawer,&draft,&retained,false).is_empty());
        assert_eq!(drawer.focus.current,Some(middle));
        let removed=rows(&draft,&[c.to_owned(),a.to_owned()]);
        assert_eq!(drawer.gap16.choice_anchor(Group::Genre,&removed),Some(drawer_tag_id(c)),
            "when the unchecked middle choice disappears, recover its old surviving neighbor");
        let mut cleared = draft.clone();
        cleared.stage(LibraryAction::ClearFilters);
        assert_eq!(pending_facet_count(&cleared,LibrarySortMode::Recent),0);
        assert_eq!(pending_facet_count(&committed,LibrarySortMode::Recent),5);
        assert!(committed.selected_tags.contains(b), "a draft-only clear cannot mutate committed tags");
    }


    #[test]
    fn full_width_filter_paint_uses_viewport_edges_and_rejects_actual_clipping() {
        // The centered 640-wide sheet has non-integral insets. For the
        // first span, left + (right - left) lies one ULP beyond right.
        for (left, right) in [(154.184_f32, 485.816_f32), (12.75, 201.125)] {
            let viewport = Rect::from_min_max(pos2(left, 32.0), pos2(right, 240.0));
            let row = full_width_filter_row(viewport, 96.0, 50.0);
            assert_eq!(row.x_range(), viewport.x_range());
            assert!(FilterControlPaint::visible(row, viewport).is_some());
            // A true clip, even by one representable coordinate, stays ineligible.
            let clipped = Rect::from_min_max(viewport.min,
                pos2(f32::from_bits(right.to_bits() - 1), viewport.bottom()));
            assert!(FilterControlPaint::visible(row, clipped).is_none());
        }
    }

    #[test]
    fn m52d_mixed_filter_middle_tag_and_cancel_clear_live_drawer() {
        let mut m = model(LibraryTab::AllGames, "");
        let tags = ["Cooperative", "Long shared screen adventure with translated multiplayer", "Strategy"];
        m.available_tags = tags.map(str::to_owned).to_vec();
        for tag in tags { m.selected_tags.toggle(Some(tag.into())); }
        m.steamos_filter = SteamOsFilter::CompatibleOrUntested;
        m.install_scope = InstallScope::InstalledLocal;
        m.sort_mode = LibrarySortMode::Recent;
        m.active_filter_count = 5;
        let original = FilterDraft::from_model(&m);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 620.0));
        let view = Rect::from_min_max(screen.min, pos2(screen.right(), 564.0));
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let middle = drawer_tag_id(tags[1]);
        let mut now = 1.0;
        let mut frame = |drawer: &mut LibraryFilterDrawerState| {
            now += 0.1;
            let mut painted = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(now), ..Default::default()
            }, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                assert_eq!(draw_centered_live(drawer,ui,view,1.0,&m),(None,false));
                if ui.ctx().current_pass_index()==0 {painted=Some(ui.ctx().cumulative_frame_nr());}
            });
            textures.finish(&mut out);
            painted.unwrap()
        };
        let settle = |drawer: &mut LibraryFilterDrawerState, target, frame: &mut dyn FnMut(&mut LibraryFilterDrawerState)->u64| {
            for _ in 0..96 {
                let nr = frame(drawer);
                // The scroller steps after these controls are painted. A snapped
                // target alone can still describe the previous, moving paint.
                if drawer.focus.current==Some(target)
                    && (drawer.scroll.pos-drawer.scroll.target).abs()<=0.01
                    && drawer.gap16.painted_layout.is_some_and(|(_, _, offset)| offset == drawer.scroll.pos)
                    && let Some((r,clip))=drawer.gap16.test_current_control_paint(target,nr)
                {
                    assert!(clip.bottom() < view.bottom());
                    return (r,clip);
                }
            }
            panic!("focus target must have an actual settled paint");
        };
        frame(&mut drawer);
        drawer.focus.current=Some(Group::Genre.id());
        settle(&mut drawer,Group::Genre.id(),&mut frame);
        assert!(!drawer.handle_press(Press::A,2.0));
        frame(&mut drawer);
        assert_eq!(drawer.focus.current,Some(drawer_tag_id(tags[0])));
        assert!(!drawer.handle_press(Press::Move(Dir::Down),2.1));
        frame(&mut drawer);
        settle(&mut drawer,middle,&mut frame);
        assert!(!drawer.handle_press(Press::A,2.2));
        frame(&mut drawer);
        let reduced=drawer.draft_for_live(&m,None).unwrap();
        assert_eq!(pending_facet_count(&reduced,m.sort_mode),4);
        assert!(!reduced.selected_tags.contains(tags[1]));
        assert_eq!(drawer.focus.current,Some(middle));
        assert!(!drawer.handle_press(Press::B,2.3));
        settle(&mut drawer,Group::Genre.id(),&mut frame);
        assert!(!drawer.handle_press(Press::A,2.4));
        frame(&mut drawer);
        settle(&mut drawer,middle,&mut frame);
        assert!(!drawer.handle_press(Press::B,2.5));
        frame(&mut drawer);
        drawer.focus.current=Some(drawer_clear_filters_id());
        settle(&mut drawer,drawer_clear_filters_id(),&mut frame);
        assert!(!drawer.handle_press(Press::A,2.6));
        frame(&mut drawer);
        assert_eq!(pending_facet_count(&drawer.draft_for_live(&m,None).unwrap(),m.sort_mode),0);
        drawer.focus.current=Some(centered_apply_id());
        let (apply,clip)=settle(&mut drawer,centered_apply_id(),&mut frame);
        assert!(clip.contains_rect(apply));
        assert!(drawer.handle_press(Press::B,2.7));
        assert_eq!(drawer.finish_filter(false),(None,true));
        assert_eq!(FilterDraft::from_model(&m),original);
        assert_eq!(m.active_filter_count,5);
        assert_eq!(m.sort_mode,LibrarySortMode::Recent);
    }

    #[test]
    fn m53p_centered_status_projects_real_ready_and_only_truthful_install_scope() {
        let locales = [
            (i18n::Lang::English, "Ready to play"),
            (i18n::Lang::SimplifiedChinese, "\u{51c6}\u{5907}\u{5c31}\u{7eea}"),
            (i18n::Lang::French, "Pr\u{ea}ts \u{e0} \u{ea}tre lanc\u{e9}s"),
            (i18n::Lang::Spanish, "Listo para jugar"),
            (i18n::Lang::Russian, "\u{413}\u{43e}\u{442}\u{43e}\u{432}\u{44b}\u{435} \u{43a} \u{437}\u{430}\u{43f}\u{443}\u{441}\u{43a}\u{443}"),
        ];
        for tab in LibraryTab::ALL {
            let m = model(tab, "fixture-collection");
            for ready in [false, true] {
                let mut draft = FilterDraft::from_model(&m);
                draft.ready_only = ready;
                let selection = centered_filter_values(tab, &draft);
                assert_eq!(selection.ready, (tab != LibraryTab::NonSteam).then_some(ready));
                for (lang, expected) in locales {
                    let groups = centered_groups(&m, &selection, lang);
                    let rows = &groups.iter().find(|(group, _)| *group == Group::Status).unwrap().1;
                    if tab != LibraryTab::NonSteam {
                        assert_eq!(rows[0].action, Some(LibraryAction::ToggleReady));
                        assert_eq!(rows[0].checked, ready);
                        assert_eq!(rows[0].label, expected);
                        assert_eq!(rows.iter().filter(|r| r.action == Some(LibraryAction::ToggleReady)).count(), 1);
                    } else {
                        assert!(rows.iter().all(|r| r.action != Some(LibraryAction::ToggleReady)));
                    }
                    let local = rows.iter().find(|r| r.id == drawer_scope_id(InstallScope::InstalledLocal)).unwrap();
                    let implicit = tab == LibraryTab::Installed;
                    assert_eq!((local.checked, local.action.is_none()), (implicit, implicit));
                    assert_eq!(scope_hint_for(tab, selection.install), implicit.then_some(InstallScope::InstalledLocal));
                }
            }
        }
    }

    #[test]
    fn m53p_favorites_ready_draft_cancel_apply_switch_keeps_global_scope() {
        let mut fav = model(LibraryTab::Favorites, "");
        let ready_action = |m: &LibraryModel, d: &FilterDraft| {
            let selection = centered_filter_values(m.active_tab, d);
            let groups = centered_groups(m, &selection, i18n::Lang::English);
            groups.into_iter().find(|(g,_)|*g==Group::Status).unwrap().1
                .into_iter().next().unwrap().action.unwrap()
        };
        let open = |m: &LibraryModel| {
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.unwrap());
            let draft = drawer.draft_for_live(m, None).unwrap();
            (drawer, draft)
        };
        let (mut cancelled, initial) = open(&fav);
        assert_eq!(ready_action(&fav, &initial), LibraryAction::ToggleReady);
        cancelled.stage_filter(ready_action(&fav, &initial));
        let edited = cancelled.draft_for_live(&fav, None).unwrap();
        assert!(edited.ready_only && cancelled.draft_dirty());
        assert_eq!(pending_facet_count(&edited, fav.sort_mode), 1);
        assert!(!filter_for_draft(&edited, fav.sort_mode).allows_ready(false));
        assert!(filter_for_draft(&edited, fav.sort_mode).allows_ready(true));
        assert_eq!(cancelled.finish_filter(false), (None, true));
        assert!(!fav.ready_only);

        let (mut applying, initial) = open(&fav);
        applying.stage_filter(ready_action(&fav, &initial));
        let (Some(LibraryAction::ApplyFilters(committed)), true) = applying.finish_filter(true) else {
            panic!("one exact applied draft");
        };
        assert!(committed.ready_only);
        assert_eq!(committed.install_scope, InstallScope::All);
        assert_eq!(applying.finish_filter(true), (None, true));
        fav.ready_only = committed.ready_only;
        let (_, retained) = open(&fav);
        assert_eq!(centered_filter_values(fav.active_tab,&retained).ready, Some(true));

        let mut installed = fav.clone();
        installed.active_tab = LibraryTab::Installed;
        let (mut retiring, retained) = open(&fav);
        retiring.stage_filter(ready_action(&fav, &retained));
        assert!(retiring.draft_for_live(&installed, None).is_none(), "tab switch retires an unfinished draft");
        assert_eq!(retiring.finish_filter(true), (None, true));
        let (_, new_tab) = open(&installed);
        assert!(new_tab.ready_only);
        assert_eq!(scope_hint_for(installed.active_tab, new_tab.install_scope), Some(InstallScope::InstalledLocal));
        // The installed tab's implicit filter is not stored or counted.
        assert_eq!(pending_facet_count(&new_tab, installed.sort_mode), 1);
        assert_eq!(scope_hint_for(fav.active_tab, retained.install_scope), None);

        let (mut remove, retained) = open(&fav);
        remove.stage_filter(ready_action(&fav,&retained));
        let (Some(LibraryAction::ApplyFilters(cleared)), true) = remove.finish_filter(true) else {panic!("remove exact ready");};
        assert!(!cleared.ready_only && filter_for_draft(&cleared, fav.sort_mode).allows_ready(false));
        assert_eq!(pending_facet_count(&cleared, fav.sort_mode), 0);
    }
    #[test]
    fn w49_centered_filter_status_has_one_ready_and_real_installed_toggle() {
        let mut m=model(LibraryTab::AllGames,"");
        let mut selected=FilterValues::from_model(&m,None);
        selected.ready=Some(true);
        for install in [InstallScope::All,InstallScope::InstalledLocal] {
            selected.install=install;
            let groups=centered_groups(&m,&selected,i18n::language());
            assert_eq!(groups[0].0,Group::Mode);
            assert_eq!(groups[1].0,Group::Status);
            let rows=&groups[1].1;
            assert_eq!(rows[0].id,Id::unique("gap16-ready-to-play"));
            assert_eq!(rows[0].action,Some(LibraryAction::ToggleReady));
            assert_eq!(rows[1].id,drawer_scope_id(InstallScope::InstalledLocal));
            assert_eq!(rows[1].checked,install==InstallScope::InstalledLocal);
            assert_eq!(rows[1].action,Some(LibraryAction::SetInstallScope(
                if rows[1].checked {InstallScope::All}else{InstallScope::InstalledLocal})));
            assert_eq!(groups.iter().flat_map(|(_, rows)|rows).filter(|row|
                row.action==Some(LibraryAction::ToggleReady)).count(),1);
        }
        m.active_tab=LibraryTab::Installed;
        selected.install=InstallScope::All;
        let groups=centered_groups(&m,&selected,i18n::language());
        assert!(groups[1].1[1].checked && groups[1].1[1].action.is_none());
        selected.ready=None;
        assert_eq!(centered_groups(&m,&selected,i18n::language())[1].1[0].id,drawer_scope_id(InstallScope::InstalledLocal));
    }

    #[test]
    fn w49_scroll_tail_is_not_visible_until_revealed_and_uses_same_input_gate() {
        for scale in [1.0_f32,1.42,1.5] {
            let viewport=Rect::from_min_size(pos2(20.0,70.0),vec2(300.0,420.0));
            let h=(40.0*scale).max(paint::MIN_HIT_TARGET_PX);
            let y=viewport.bottom()+124.0;
            let (cancel,apply)=scroll_tail_buttons(viewport,y,h,6.0*scale);
            assert!(!cancel.intersects(viewport)&&!apply.intersects(viewport));
            assert!(FilterControlPaint::visible(cancel,viewport).is_none());
            assert!(FilterControlPaint::visible(apply,viewport).is_none());
            let delta=y+h-viewport.bottom();
            let (cancel,apply)=scroll_tail_buttons(viewport,y-delta,h,6.0*scale);
            assert!(cancel.right()<apply.left());
            assert!(FilterControlPaint::visible(cancel,viewport).is_some());
            assert!(FilterControlPaint::visible(apply,viewport).is_some());
        }
    }

    #[test]
    fn w49_filter_hint_requires_current_paint_scope_and_real_device() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let m=model(LibraryTab::AllGames,"");
        let mut other=model(LibraryTab::AllGames,"");
        other.filter_scope=Some(FilterScope{owner:42,visit:11,epoch:19});
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            assert_eq!(live_filter_hint(ui,&m),None);
            publish_filter_hint(ui,&m,true,GlyphFamily::Xbox);
            assert_eq!(live_filter_hint(ui,&m),Some(GlyphFamily::Keyboard));
            assert_eq!(live_filter_hint(ui,&other),None);
            publish_filter_hint(ui,&m,false,GlyphFamily::SteamDeck);
            assert_eq!(live_filter_hint(ui,&m),Some(GlyphFamily::SteamDeck));
            publish_filter_hint(ui,&m,false,GlyphFamily::Keyboard);
            assert_eq!(live_filter_hint(ui,&m),None);
            let key = filter_hint_key(ui);
            assert!(ui.data(|d| d.get_temp::<FilterHint>(key)).is_none());
            publish_filter_hint(ui,&m,false,GlyphFamily::Xbox);
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            assert_eq!(live_filter_hint(ui,&m),None);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w50_filter_intro_wraps_real_inline_keys_without_scrollbar_overlap() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let base="Choose which games to show in your library and collections. These filters affect all library views and collections.";
        let long="A long description with additional words describing the library and collections. The changes remain staged until Apply.";
        let sentence=format!("Press {FILTER_HINT_OBJECT} to close and discard unsaved changes.");
        for s in [1.0_f32,1.25,1.42,1.5] {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                for family in [GlyphFamily::Keyboard,GlyphFamily::Xbox,GlyphFamily::SteamDeck] {
                    let mut heights=Vec::new();
                    for (css_width,text) in [(581.5,base),(183.0,long)] {
                        let viewport=Rect::from_min_size(pos2(50.0,140.0),vec2(css_width*s,750.0));
                        let max_width=filter_intro_width(viewport,s);
                        let intro=layout_filter_intro(ui.painter(),max_width,s,text,Some((family,&sentence)),MUTED);
                        let marker=FILTER_HINT_OBJECT.chars().next().unwrap();
                        let marker_row=intro.galley.rows.iter().find(|r|r.glyphs.iter().any(|g|g.chr==marker))
                            .expect("measured inline object");
                        let (badge,_,actual_family)=intro.badge.expect("real matching badge in wrapped text");
                        assert_eq!(actual_family,family);
                        assert!(badge.is_positive() && marker_row.rect().expand(0.5).contains_rect(badge));
                        assert!(badge.left()>=-0.5 && badge.right()<=max_width+0.5);
                        let i=marker_row.glyphs.iter().position(|g|g.chr==marker).unwrap();
                        if let Some(next)=marker_row.glyphs.get(i+1) {
                            assert!(badge.right()<=marker_row.pos.x+next.pos.x+0.5);
                        }
                        if i>0 {
                            assert!(badge.left()+0.5>=marker_row.pos.x+marker_row.glyphs[i-1].max_x());
                        }
                        assert!(!intro.galley.elided);
                        let h=intro.galley.size().y;
                        let occupied=paint_filter_intro(ui.painter(),viewport.min,intro,s,MUTED);
                        assert!((occupied.height()-h).abs()<0.5);
                        assert!(occupied.right()<=viewport.right()-8.0+0.5,
                            "paint must not cover the existing thumb at this scale");
                        heights.push(h);
                    }
                    assert!(heights[1]>heights[0],"narrow long translated blocks grow naturally");
                }
                let intro=layout_filter_intro(ui.painter(),200.0*s,s,base,None,MUTED);
                assert!(intro.badge.is_none());
                assert_eq!(intro.text,base);
                assert!(!intro.galley.job.text.contains(FILTER_HINT_OBJECT));
                let _=paint_filter_intro(ui.painter(),pos2(900.0,200.0),intro,s,MUTED);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_filter_intro_guides_five_locales_with_real_keycaps_and_measured_title() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let mut measured = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            for lang in i18n::Lang::ALL {
                let tr = |text| i18n::tr_for_language(lang, text);
                let title = tr("Library filters|library-filter");
                let base = format!("{} {}", tr("Choose which games to show in your library and collections."),
                    tr("These filters affect all library views and collections."));
                let shortcut = filter_shortcut_copy(lang).replace("{key}", FILTER_HINT_OBJECT);
                for scale in [1.0_f32, 1.42, 1.5] {
                    for (family, width, ink) in [
                        (GlyphFamily::Keyboard, 582.0 * scale, INK),
                        (GlyphFamily::SteamDeck, 188.0, Color32::WHITE),
                        (GlyphFamily::Xbox, 188.0, INK),
                    ] {
                        let viewport = Rect::from_min_size(pos2(30.0, 40.0), vec2(width, 820.0));
                        let available = filter_intro_width(viewport, scale);
                        let title_galley = filter_text_block(p, title, w::font_bold(26.0 * scale),
                            32.5 * scale, available, Color32::WHITE);
                        let bold = title_galley.job.sections[0].format.font_id == w::font_bold(26.0 * scale)
                            && !title_galley.elided;
                        let title_rect = paint::line_galley(p, viewport.min, Align2::LEFT_TOP,
                            title, title_galley, Color32::WHITE);
                        let intro = layout_filter_intro(p, available, scale, &base, Some((family, &shortcut)), ink);
                        let key = if family == GlyphFamily::Keyboard { "F3" } else { "X" };
                        let key_matches = intro.badge.is_some_and(|(badge, glyph, actual)| {
                            actual == family && badge.is_positive() && badge.right() <= available + 0.5
                                && match glyph {
                                    SteamGlyph::KeyCap("F3") => family == GlyphFamily::Keyboard,
                                    _ => family != GlyphFamily::Keyboard,
                                }
                        });
                        let guide = shortcut.contains(tr("Apply")) && intro.text == format!("{base} {}", shortcut.replace(FILTER_HINT_OBJECT, key))
                            && !intro.galley.elided && intro.galley.job.sections[0].format.font_id == w::font(14.0 * scale)
                            && intro.galley.job.sections[0].format.color == ink;
                        let intro_rect = paint_filter_intro(p, pos2(viewport.left(), title_rect.bottom() + 5.0 * scale),
                            intro, scale, ink);
                        measured.push((bold, guide, key_matches, title_rect, intro_rect, available, viewport.left()));
                    }
                }
            }
        });
        textures.finish(&mut out);
        assert_eq!(measured.len(), 5 * 3 * 3);
        for (bold, guide, key_matches, title, intro, available, left) in measured {
            assert!(bold && guide && key_matches);
            assert!(title.bottom() < intro.top());
            assert!(title.right() <= left + available + 0.5 && intro.right() <= left + available + 0.5);
        }
    }

    #[test]
    fn w50_filter_f3_current_front_edge_only_discards_without_applying() {
        use egui::{Event,Key,Modifiers};
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,720.0));
        let m=model(LibraryTab::AllGames,"");
        let mut drawer=LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let key=|pressed,repeat,modifiers| Event::Key {
            key:Key::F3,physical_key:Some(Key::F3),pressed,repeat,modifiers
        };
        let mut draw=|drawer:&mut LibraryFilterDrawerState, front:bool, events:Vec<Event>| {
            let mut result=(None,false);
            let mut output=ctx.run_ui(egui::RawInput {
                screen_rect:Some(screen),focused:true,events,..Default::default()
            },|ui|{
                if front {
                    // The actual covered Library producer supplies this exact
                    // pass receipt only for its own unobscured filter sheet.
                    let pass=ui.ctx().cumulative_pass_nr();
                    ui.data_mut(|d|d.insert_temp(Id::unique("bp-library-dialog-pass"),(pass,false)));
                }
                publish_filter_hint(ui,&m,true,GlyphFamily::Xbox);
                let step=draw_centered_live(drawer,ui,screen,1.0,&m);
                if step.1 { result=step; }
            });
            textures.finish(&mut output);
            result
        };
        assert_eq!(draw(&mut drawer,true,vec![key(true,false,Modifiers::NONE)]),(None,false),
            "opening edge cannot dismiss the freshly opened sheet");
        drawer.stage_filter(LibraryAction::SetInstallScope(InstallScope::InstalledLocal));
        assert!(drawer.draft_dirty());
        assert_eq!(draw(&mut drawer,true,vec![key(true,true,Modifiers::NONE)]),(None,false));
        assert!(drawer.draft_dirty(),"held F3 cannot close or apply");
        assert_eq!(draw(&mut drawer,true,vec![key(false,false,Modifiers::NONE)]),(None,false));
        assert_eq!(draw(&mut drawer,true,vec![key(true,false,Modifiers::CTRL)]),(None,false));
        assert!(drawer.draft_dirty(),"modified F3 belongs to neither filter action");
        assert_eq!(draw(&mut drawer,true,vec![key(false,false,Modifiers::CTRL)]),(None,false));

        assert!(!drawer.handle_press(Press::A,2.0));
        assert_eq!(draw(&mut drawer,true,vec![key(true,false,Modifiers::NONE)]),(None,false));
        assert!(drawer.draft_dirty(),"mixed controller A / F3 cannot apply or close");
        assert_eq!(draw(&mut drawer,true,vec![key(false,false,Modifiers::NONE)]),(None,false));

        assert_eq!(draw(&mut drawer,false,vec![key(true,false,Modifiers::NONE)]),(None,false),
            "no current front receipt: do not intercept or close");
        assert_eq!(draw(&mut drawer,false,vec![key(false,false,Modifiers::NONE)]),(None,false));
        assert_eq!(draw(&mut drawer,true,vec![key(true,false,Modifiers::NONE)]),(None,false),
            "first resumed frame cannot inherit old key");
        assert_eq!(draw(&mut drawer,true,vec![key(false,false,Modifiers::NONE)]),(None,false));
        assert!(drawer.draft_dirty());
        assert_eq!(draw(&mut drawer,true,vec![key(true,false,Modifiers::NONE)]),(None,true));
        assert!(!drawer.draft_dirty(),"fresh exact F3 uses Cancel, not Apply");
        assert_eq!(m.install_scope,InstallScope::All);

        let mut x_drawer=LibraryFilterDrawerState::new(3.0);
        x_drawer.bind_scope(m.filter_scope.unwrap());
        let _=draw(&mut x_drawer,true,vec![key(false,false,Modifiers::NONE)]);
        x_drawer.stage_filter(LibraryAction::SetInstallScope(InstallScope::InstalledLocal));
        assert!(x_drawer.handle_press(Press::X,3.0));
        assert!(!x_drawer.draft_dirty(),"controller X retains whole-draft discard");
    }

    #[test]
    fn w52_filter_first_wheel_frame_does_not_confirm_or_discard() {
        use egui::{Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase};

        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
            let m = model(LibraryTab::AllGames, "");
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.unwrap());

            let mut now = 1.0;
            let mut draw = |drawer: &mut LibraryFilterDrawerState, events: Vec<Event>| {
                now += 0.1;
                let mut result = (None, false);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen), focused: true, time: Some(now), events,
                        ..Default::default()
                    },
                    |ui| {
                        let pass = ui.ctx().cumulative_pass_nr();
                        ui.data_mut(|d| d.insert_temp(Id::unique("bp-library-dialog-pass"), (pass, false)));
                        let step = draw_centered_live(drawer, ui, screen, scale, &m);
                        if step.1 { result = step; }
                    },
                );
                textures.finish(&mut out);
                result
            };

            let option = steamos_filter_id(SteamOsFilter::Compatible);
            assert_eq!(draw(&mut drawer, vec![]), (None, false));
            drawer.focus.current = Some(option);
            assert_eq!(draw(&mut drawer, vec![]), (None, false));
            let point = drawer.focus.focused().expect("real radio geometry").0.center();
            assert!(drawer.gap16.live_input.painted.contains_key(&option));
            assert_eq!(drawer.scroll.pos, drawer.scroll.target);

            let wheel = || Event::MouseWheel {
                unit: MouseWheelUnit::Point, delta: vec2(0.0, -12.0),
                phase: TouchPhase::Move, source: MouseWheelSource::Unknown,
                modifiers: Modifiers::NONE,
            };
            assert!(!drawer.handle_press(Press::A, 1.2));
            assert_eq!(draw(&mut drawer, vec![Event::PointerMoved(point), wheel()]), (None, false));
            assert!(!drawer.draft_dirty(), "wheel and A must not select the pre-scroll row");
            assert!(drawer.scroll.target > 0.0, "real wheel must still scroll");

            // A later independent A still stages the original radio, but
            // neither the scroll nor an old held A may authorize it.
            for _ in 0..64 {
                assert_eq!(draw(&mut drawer, vec![]), (None, false));
                assert!(!drawer.draft_dirty());
                if (drawer.scroll.pos - drawer.scroll.target).abs() <= 0.5
                    && !ctx.input(library_vertical_wheel_active)
                {
                    break;
                }
            }
            drawer.focus.current = Some(option);
            assert_eq!(draw(&mut drawer, vec![]), (None, false));
            assert_eq!(draw(&mut drawer, vec![]), (None, false));
            assert!(!drawer.handle_press(Press::A, 2.0));
            assert_eq!(draw(&mut drawer, vec![]), (None, false));
            assert!(drawer.draft_dirty(), "fresh A after a settled paint still works");

            let f3 = |pressed| Event::Key {
                key: Key::F3, physical_key: Some(Key::F3), pressed, repeat: false,
                modifiers: Modifiers::NONE,
            };
            assert_eq!(draw(&mut drawer, vec![wheel(), f3(true)]), (None, false));
            assert!(drawer.draft_dirty(), "mixed wheel/F3 must not discard pending edits");
            assert_eq!(m.steamos_filter, SteamOsFilter::All, "no action was applied");
            assert_eq!(draw(&mut drawer, vec![f3(false)]), (None, false));
            for _ in 0..64 {
                assert_eq!(draw(&mut drawer, vec![]), (None, false));
                assert!(drawer.draft_dirty(), "scroll/repaint alone must not apply or cancel");
                if (drawer.scroll.pos - drawer.scroll.target).abs() <= 0.5
                    && !ctx.input(library_vertical_wheel_active)
                {
                    break;
                }
            }
            assert_eq!(draw(&mut drawer, vec![f3(true)]), (None, true),
                "a new shortcut edge after the focused row settles is explicit Cancel");
            assert!(!drawer.draft_dirty());
            assert_eq!(m.steamos_filter, SteamOsFilter::All, "closing did not commit");
        }
    }

    #[test]
    fn w52_filter_pad_outer_groups_inner_children_and_back_keep_one_draft() {
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let textures = std::cell::RefCell::new(crate::test_textures::FrameTextures::default());
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
            let mut m = model(LibraryTab::Installed, "");
            m.available_tags = (0..24).map(|i| format!("Synthetic {i:02} {}", "long genre ".repeat(8))).collect();
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.unwrap());
            let clock = std::cell::Cell::new(1.0);
            let frame = |drawer: &mut LibraryFilterDrawerState| {
                let now=clock.get()+0.10;
                clock.set(now);
                let mut step=(None,false);
                let mut out=ctx.run_ui(egui::RawInput {
                    screen_rect:Some(screen), time:Some(now), focused:true, ..Default::default()
                }, |ui| {
                    let pass=ui.ctx().cumulative_pass_nr();
                    ui.data_mut(|d| d.insert_temp(Id::unique("bp-library-dialog-pass"),(pass,false)));
                    step=draw_centered_live(drawer,ui,screen,scale,&m);
                });
                textures.borrow_mut().with_frame(&mut out, |_, out| {
                    assert_eq!(step,(None,false),"navigation and checkbox staging must not emit a host write");
                    out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                        if rect.fill==FOCUS && rect.rect.height()>100.0*scale))
                })
            };
            let go=|drawer:&mut LibraryFilterDrawerState, press:Press| {
                assert!(!drawer.handle_press(press,clock.get()));
                frame(drawer)
            };
            let settle=|drawer:&mut LibraryFilterDrawerState| {
                let mut stable=0;
                for _ in 0..96 {
                    frame(drawer);
                    let painted=drawer.focus.current.is_some_and(|id| drawer.gap16.live_input.painted.contains_key(&id));
                    if painted && (drawer.scroll.pos-drawer.scroll.target).abs()<=0.5 {stable+=1;} else {stable=0;}
                    if stable>=2 {return;}
                }
                panic!("the real current control must be revealed and painted twice");
            };
            frame(&mut drawer);
            assert_eq!(drawer.focus.current,Some(steamos_filter_id(SteamOsFilter::All)));
            for target in [deck_options_id(),Group::Mode.id(),Group::Status.id()] {
                go(&mut drawer,Press::Move(Dir::Down));
                assert_eq!(drawer.focus.current,Some(target),"outer moves skip all group children");
                assert_eq!(drawer.gap16.edit,None);
            }
            go(&mut drawer,Press::Move(Dir::Up));
            assert_eq!(drawer.focus.current,Some(Group::Mode.id()));
            settle(&mut drawer);
            assert!(frame(&mut drawer),"the outer group has a full focus-within paint");
            let single=Id::unique(("gap16-category",2_u32));
            let multi=Id::unique(("gap16-category",1_u32));
            go(&mut drawer,Press::A);
            assert_eq!(drawer.gap16.edit,Some(Group::Mode));
            assert_eq!(drawer.focus.current,Some(single));
            assert!(!drawer.draft_dirty(),"entry A is not the first checkbox action");
            // No same-frame or immediately following stale activation can
            // use the outer sheet's previous child receipt.
            go(&mut drawer,Press::A);
            assert!(!drawer.draft_dirty());
            settle(&mut drawer);
            assert!(frame(&mut drawer),"entered group retains full focus-within paint");
            go(&mut drawer,Press::A);
            assert!(drawer.draft_for_live(&m,None).unwrap().gap16_facets.categories.contains(&2));
            go(&mut drawer,Press::Move(Dir::Down));
            assert_eq!(drawer.focus.current,Some(multi));
            settle(&mut drawer);
            go(&mut drawer,Press::A);
            let staged=drawer.draft_for_live(&m,None).unwrap();
            assert!(staged.gap16_facets.categories.contains(&2) && staged.gap16_facets.categories.contains(&1));
            for _ in 0..6 {go(&mut drawer,Press::Move(Dir::Down));}
            assert_eq!(drawer.focus.current,Some(Id::unique(("gap16-category",24_u32))));
            assert_eq!(drawer.gap16.edit,Some(Group::Mode),"inner boundary never advances to Status");
            assert_eq!(drawer.draft_for_live(&m,None),Some(staged.clone()));
            assert!(!drawer.handle_press(Press::B,clock.get()));
            assert!(!drawer.handle_press(Press::A,clock.get()),"same-frame A is retired by existing B");
            frame(&mut drawer);
            settle(&mut drawer);
            assert_eq!(drawer.focus.current,Some(Group::Mode.id()));
            assert_eq!(drawer.gap16.edit,None);
            go(&mut drawer,Press::Move(Dir::Down));
            assert_eq!(drawer.focus.current,Some(Group::Status.id()),"B then Down cannot reenter Mode");
            settle(&mut drawer);
            go(&mut drawer,Press::A);
            assert_eq!(drawer.gap16.edit,Some(Group::Status));
            assert_ne!(drawer.focus.current,Some(drawer_scope_id(InstallScope::InstalledLocal)),"implicit Installed row is disabled");
            for _ in 0..6 {
                go(&mut drawer,Press::Move(Dir::Down));
                assert_ne!(drawer.focus.current,Some(drawer_scope_id(InstallScope::InstalledLocal)));
                assert_eq!(drawer.gap16.edit,Some(Group::Status));
            }
            assert_eq!(drawer.draft_for_live(&m,None),Some(staged.clone()));
            assert!(!drawer.handle_press(Press::B,clock.get()));
            frame(&mut drawer);
            settle(&mut drawer);
            for group in [Group::Hardware,Group::Features,Group::Language,Group::Genre] {
                go(&mut drawer,Press::Move(Dir::Down));
                assert_eq!(drawer.focus.current,Some(group.id()));
            }
            settle(&mut drawer);
            go(&mut drawer,Press::A);
            let first=drawer.focus.current;
            for _ in 0..12 {go(&mut drawer,Press::Move(Dir::Down));}
            assert_ne!(drawer.focus.current,first);
            assert_eq!(drawer.gap16.edit,Some(Group::Genre));
            settle(&mut drawer);
            let current=drawer.focus.current.unwrap();
            assert!(drawer.gap16.live_input.painted.contains_key(&current),"long group scroll reveals the real child");
            assert_eq!(drawer.draft_for_live(&m,None),Some(staged));
            assert!(drawer.handle_press(Press::X,clock.get()));
            assert!(!drawer.draft_dirty());
            assert!(m.gap16_facets.categories.is_empty(),"X discards all staged changes");
        }
    }

    fn filter_paint_at_rest(painted_pos: f32, scroll: &Scroller) -> bool {
        painted_pos.is_finite() && painted_pos == scroll.pos && scroll.pos == scroll.target
    }

    #[test]
    fn w52_filter_post_step_snap_is_not_the_settled_paint() {
        let mut scroll = Scroller::default();
        scroll.pos = 79.125;
        scroll.target = 80.0;
        let animated_paint = scroll.pos;
        assert!(!filter_paint_at_rest(animated_paint, &scroll));

        // The animated frame was already drawn when its trailing step snapped
        // to target. The old post-step-only check would accept the stale paint.
        scroll.pos = scroll.target;
        assert_eq!(scroll.pos, scroll.target);
        assert!(!filter_paint_at_rest(animated_paint, &scroll));
        assert!(filter_paint_at_rest(scroll.pos, &scroll));
        assert!(!filter_paint_at_rest(f32::NAN, &scroll));
    }

    #[test]
    fn w52_filter_150_percent_continuous_down_reveals_status_and_long_final_tag() {
        let ctx = egui::Context::default();
        let textures = std::cell::RefCell::new(crate::test_textures::FrameTextures::default());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 620.0));
        let drawer_screen = Rect::from_min_max(screen.min, pos2(screen.right(), 540.0));
        let mut m = model(LibraryTab::AllGames, "");
        let long_tag = "Édition internationale avec interfaces et sous-titres localisés ".repeat(60);
        m.available_tags = vec!["A".into(), "B".into(), long_tag.clone()];
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let now = std::cell::Cell::new(1.0);
        let frame = |drawer: &mut LibraryFilterDrawerState, input: Option<Press>| {
            now.set(now.get() + 0.1);
            if let Some(input) = input { assert!(!drawer.handle_press(input, now.get())); }
            let mut drawn = None;
            let mut staged_only = true;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(now.get()), ..Default::default()
            }, |ui| {
                if ui.ctx().current_pass_index() == 0 {
                    // In this already-open, no-pointer fixture the body uses
                    // this offset; follow/clamp/step happen after its paint.
                    drawn = Some((ui.ctx().cumulative_frame_nr(), drawer.scroll.pos));
                }
                staged_only &= draw_centered_live(drawer, ui, drawer_screen, 1.5, &m) == (None, false);
            });
            textures.borrow_mut().finish(&mut out);
            assert!(staged_only, "the navigation fixture must not emit a host write");
            drawn.expect("a first pass must be drawn")
        };
        let down = |drawer: &mut LibraryFilterDrawerState| {
            frame(drawer, Some(Press::Move(Dir::Down)));
        };
        let settled = |drawer: &mut LibraryFilterDrawerState, id: Id| {
            for _ in 0..96 {
                let (frame_nr, painted_pos) = frame(drawer, None);
                if drawer.focus.current == Some(id)
                    && filter_paint_at_rest(painted_pos, &drawer.scroll)
                    && let Some((rect, clip)) = drawer.gap16.test_current_control_paint(id, frame_nr)
                {
                    assert!(clip.bottom() < drawer_screen.bottom());
                    return FilterControlPaint { rect, clip };
                }
            }
            panic!("actual focus target needs a complete settled paint above the footer");
        };
        frame(&mut drawer, None);
        assert_eq!(drawer.focus.current, Some(steamos_filter_id(SteamOsFilter::All)));
        for expected in [deck_options_id(), Group::Mode.id(), Group::Status.id()] {
            down(&mut drawer);
            assert_eq!(drawer.focus.current, Some(expected));
        }
        settled(&mut drawer, Group::Status.id());
        frame(&mut drawer, Some(Press::A));
        assert_eq!(drawer.gap16.edit, Some(Group::Status));
        for _ in 0..8 { down(&mut drawer); }
        let last_status = Id::unique(("gap16-played", false));
        let status = settled(&mut drawer, last_status);
        assert!(status.clip.contains_rect(status.rect));
        frame(&mut drawer, Some(Press::B));
        settled(&mut drawer, Group::Status.id());
        for group in [Group::Hardware, Group::Features, Group::Language, Group::Genre] {
            down(&mut drawer);
            assert_eq!(drawer.focus.current, Some(group.id()));
        }
        settled(&mut drawer, Group::Genre.id());
        frame(&mut drawer, Some(Press::A));
        assert_eq!(drawer.gap16.edit, Some(Group::Genre));
        for _ in 0..8 { down(&mut drawer); }
        let tag = settled(&mut drawer, drawer_tag_id(&long_tag));
        assert!(tag.rect.height() > tag.clip.height());
        assert!((tag.rect.top() - tag.clip.top()).abs() < 1.0);
        assert!(tag.clip.contains_rect(FilterControlPaint::leading_rect(tag.rect, tag.clip)));
        frame(&mut drawer, Some(Press::B));
        settled(&mut drawer, Group::Genre.id());
        assert!(!drawer.draft_dirty());
        assert_eq!(m.sort_mode, LibrarySortMode::Title);
    }

    #[test]
    fn m44a_filter_root_units_paint_type_and_radio_once() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference::{Auto, Manual};
        use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
        let title = t!("Library filters|library-filter");
        for ppp in [1.0_f32, 1.42] {
            for (mode, picture, css_px) in [
                (Auto { restore: 1.25 }, 1.0, 1.42),
                (Manual(1.25), 1.25, 1.25), (Manual(1.5), 1.5, 1.5),
            ] {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)/ppp);
                let view = Rect::from_min_max(screen.min, screen.max - vec2(0.0, 58.0/ppp));
                let m = model(LibraryTab::Installed, "");
                let ctx = egui::Context::default();
                let mut fonts = egui::FontDefinitions::default();
                let family = fonts.families[&egui::FontFamily::Proportional].clone();
                for name in ["bold", "medium", "semibold"] {
                    fonts.families.insert(egui::FontFamily::Name(name.into()), family.clone());
                }
                ctx.set_fonts(fonts);
                let mut cache = crate::test_textures::FrameTextures::default();
                let mut drawer = LibraryFilterDrawerState::new(0.0);
                drawer.bind_scope(m.filter_scope.unwrap());
                for pct in [100_u8, 125, 150] {
                    let mut raw = egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(ppp);
                    let mut out = ctx.run_ui(raw, |ui| {
                        chrome::publish_root_launcher_geometry_with_text(ui.ctx(), screen, Some(mode),
                            picture/ppp, f32::from(pct)/100.0);
                        publish_native_text_scale(ui.ctx(), pct);
                        draw_centered_live(&mut drawer, ui, view, picture/ppp, &m);
                    });
                    cache.finish(&mut out);
                    let title_size=out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text==title =>
                            Some(text.galley.job.sections[0].format.font_id.size),
                        _=>None,
                    }).expect("painted filter title")*ppp;
                    assert!((title_size-26.0*css_px*f32::from(pct)/100.0).abs()<0.05);
                    let radio=out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Circle(c) if c.fill==CHECK =>Some(c),
                        _=>None,
                    }).expect("painted selected SteamOS radio");
                    assert!((radio.radius*ppp-8.0*css_px).abs()<0.05, "text size does not zoom controls");
                    assert!(drawer.gap16.live_input.painted[&steamos_filter_id(SteamOsFilter::All)].0
                        .rect.contains(radio.center));
                    assert!(!drawer.draft_dirty());
                }
            }
        }
    }

    #[test]
    fn m44a_filter_last_fractional_scroll_retires_old_release_only() {
        let m=model(LibraryTab::Installed,"");
        let mut drawer=LibraryFilterDrawerState::new(0.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let mut frames=W53FilterFrames::new(vec2(1920.0,1080.0));
        let mut fonts=egui::FontDefinitions::default();
        let family=fonts.families[&egui::FontFamily::Proportional].clone();
        for name in ["bold","medium","semibold"] {
            fonts.families.insert(egui::FontFamily::Name(name.into()),family.clone());
        }
        frames.ctx.set_fonts(fonts);
        let id=steamos_filter_id(SteamOsFilter::Compatible);
        for _ in 0..3 { assert_eq!(frames.draw(&mut drawer,&m,1.0,vec![]),(None,false)); }
        let pt=drawer.gap16.live_input.painted[&id].0.rect.center();
        let edge=|pressed| vec![egui::Event::PointerMoved(pt), w53_primary(pt,pressed)];
        frames.draw(&mut drawer,&m,1.0,vec![egui::Event::PointerMoved(pt)]);
        frames.draw(&mut drawer,&m,1.0,edge(true));
        // The previous paint was at zero. The scroller has just reached its
        // target before this pass; a sub-point displacement still ends contact.
        drawer.gap16.manual_scroll=true;
        drawer.scroll.pos=0.25;
        drawer.scroll.target=0.25;
        assert_eq!(frames.draw(&mut drawer,&m,1.0,edge(false)),(None,false));
        assert!(!drawer.draft_dirty());
        frames.draw(&mut drawer,&m,1.0,vec![]);
        frames.draw(&mut drawer,&m,1.0,edge(true));
        assert_eq!(frames.draw(&mut drawer,&m,1.0,edge(false)),(None,false));
        assert_eq!(drawer.draft_for_live(&m,None).unwrap().steamos_filter,SteamOsFilter::Compatible);
    }

    struct W53FilterFrames {
        ctx: egui::Context,
        textures: crate::test_textures::FrameTextures,
        screen: Rect,
        now: f64,
    }

    impl W53FilterFrames {
        fn new(size: egui::Vec2) -> Self {
            Self { ctx: egui::Context::default(), textures: Default::default(),
                screen: Rect::from_min_size(Pos2::ZERO, size), now: 1.0 }
        }

        fn draw(&mut self, drawer: &mut LibraryFilterDrawerState, m: &LibraryModel,
            scale: f32, events: Vec<egui::Event>) -> (Option<LibraryAction>, bool) {
            self.now += 1.0 / 60.0;
            let mut step = (None, false);
            let mut out = self.ctx.run_ui(egui::RawInput {screen_rect: Some(self.screen),
                time: Some(self.now), events, focused: true, ..Default::default()}, |ui| {
                let result = draw_centered_live(drawer, ui, self.screen, scale, m);
                if ui.ctx().current_pass_index() == 0 { step = result; }
            });
            self.textures.finish(&mut out);
            step
        }
    }

    fn w53_touch(phase: egui::TouchPhase, pos: Pos2) -> egui::Event {
        egui::Event::Touch {device_id: egui::TouchDeviceId(11), id: egui::TouchId(7), phase, pos, force: None}
    }
    fn w53_primary(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE}
    }
    fn w53_down(pos: Pos2) -> Vec<egui::Event> {
        vec![w53_touch(egui::TouchPhase::Start, pos), egui::Event::PointerMoved(pos), w53_primary(pos, true)]
    }
    fn w53_up(raw_end: Pos2, last_pointer: Pos2) -> Vec<egui::Event> {
        // egui-winit posts the actual Touch End, releases at the last pointer
        // position (not necessarily the End position), then projects PointerGone.
        vec![w53_touch(egui::TouchPhase::End, raw_end), w53_primary(last_pointer, false), egui::Event::PointerGone]
    }

    #[test]
    fn w53_filter_unmoved_cancel_keeps_pad_target_but_vertical_cancel_keeps_owned_tail() {
        for tab in [LibraryTab::AllGames, LibraryTab::Installed] {
            for scale in [1.0, 1.5] {
                let mut frames = W53FilterFrames::new(vec2(960.0, 400.0));
                let m = model(tab, "");
                let mut d = LibraryFilterDrawerState::new(1.0);
                d.bind_scope(m.filter_scope.unwrap());
                d.w08_controls = true;
                for _ in 0..4 { assert_eq!(frames.draw(&mut d, &m, scale, vec![]), (None, false)); }
                let (clip, content) = d.gap16.scroll_extent.unwrap();
                let body = clip.center();
                // Use a real directional move, not an injected scroll target.
                for _ in 0..32 {
                    assert!(!d.handle_press(Press::Move(Dir::Down), frames.now));
                    assert_eq!(frames.draw(&mut d, &m, scale, vec![]), (None, false));
                    if d.scroll.target > d.scroll.pos + 3.0 { break; }
                }
                assert_eq!(frames.draw(&mut d, &m, scale, vec![w53_touch(egui::TouchPhase::Start, body)]), (None,false));
                assert!(d.scroll.target > d.scroll.pos + 0.5, "pad chase must actually be in flight");
                let (pos, target, focus) = (d.scroll.pos, d.scroll.target, d.focus.current);
                assert!(!d.handle_press(Press::A, frames.now));
                assert_eq!(frames.draw(&mut d, &m, scale, vec![w53_touch(egui::TouchPhase::Cancel, body)]), (None,false));
                assert!(!d.gap16.manual_scroll && !d.draft_dirty());
                assert_eq!(d.focus.current, focus);
                assert!((d.scroll.target - target).abs() < 0.5 && d.scroll.pos > pos,
                    "an unscrolled Cancel blocks A but must not cut off the old pad chase");

                assert_eq!(frames.draw(&mut d, &m, scale, vec![w53_touch(egui::TouchPhase::Start, body)]), (None,false));
                let far = body - vec2(0.0, content + clip.height());
                assert_eq!(frames.draw(&mut d, &m, scale, vec![w53_touch(egui::TouchPhase::Move, far)]), (None,false));
                assert!(!d.handle_press(Press::A, frames.now));
                assert_eq!(frames.draw(&mut d, &m, scale, vec![w53_touch(egui::TouchPhase::Cancel, far)]), (None,false));
                for _ in 0..3 { assert_eq!(frames.draw(&mut d, &m, scale, vec![]), (None,false)); }
                assert!(d.gap16.manual_scroll && !d.draft_dirty());
                assert!((d.scroll.pos - (content - clip.height())).abs() < 0.5);
                assert_eq!(d.scroll.target, d.scroll.pos);
            }
        }
    }

    #[test]
    fn w53_filter_projected_horizontal_release_and_scrim_cancel_never_consume_draft() {
        for tab in [LibraryTab::AllGames, LibraryTab::Installed] {
            for scale in [1.0, 1.5] {
                let mut f = W53FilterFrames::new(vec2(1920.0, 1800.0));
                let m = model(tab, "");
                let mut d = LibraryFilterDrawerState::new(1.0);
                d.bind_scope(m.filter_scope.unwrap());
                d.w08_controls = true;
                for _ in 0..4 { assert_eq!(f.draw(&mut d,&m,scale,vec![]), (None,false)); }
                let row = d.gap16.live_input.painted.get(&Id::unique(("gap16-category",2_u32))).unwrap().0;
                let p = row.rect.center();
                let q = p + vec2(60.0,4.0);
                assert!(row.rect.intersect(row.clip).contains(q));
                for moved in [true,false] {
                    assert_eq!(f.draw(&mut d,&m,scale,vec![egui::Event::PointerMoved(p)]), (None,false));
                    assert_eq!(f.draw(&mut d,&m,scale,w53_down(p)), (None,false));
                    if moved {
                        assert_eq!(f.draw(&mut d,&m,scale,vec![w53_touch(egui::TouchPhase::Move,q),egui::Event::PointerMoved(q)]), (None,false));
                    }
                    assert_eq!(f.draw(&mut d,&m,scale,w53_up(q,if moved {q} else {p})), (None,false));
                    assert!(!d.draft_dirty() && d.gap16.edit.is_none() && !d.gap16.manual_scroll);
                }
                // The next independent tap on the same row still stages exactly one change.
                assert_eq!(f.draw(&mut d,&m,scale,vec![egui::Event::PointerMoved(p)]), (None,false));
                assert_eq!(f.draw(&mut d,&m,scale,w53_down(p)), (None,false));
                assert_eq!(f.draw(&mut d,&m,scale,w53_up(p,p)), (None,false));
                let staged = d.draft_for_live(&m,None).unwrap();
                assert!(staged.gap16_facets.categories.contains(&2));
                assert_eq!(d.gap16.edit, Some(Group::Mode));
                assert_eq!(f.draw(&mut d,&m,scale,vec![]), (None,false));
                let outside = pos2(12.0, f.screen.center().y);
                for cancel_first in [true,false] {
                    assert_eq!(f.draw(&mut d,&m,scale,w53_down(outside)), (None,false));
                    let cancel = w53_touch(egui::TouchPhase::Cancel,outside);
                    let up = w53_primary(outside,false);
                    let events = if cancel_first {vec![cancel,up,egui::Event::PointerGone]} else {vec![up,cancel,egui::Event::PointerGone]};
                    assert_eq!(f.draw(&mut d,&m,scale,events), (None,false));
                    assert_eq!(d.draft_for_live(&m,None).as_ref(), Some(&staged));
                }
                assert_eq!(f.draw(&mut d,&m,scale,w53_down(outside)), (None,false));
                assert_eq!(f.draw(&mut d,&m,scale,w53_up(outside,outside)), (None,true));
                assert!(!d.draft_dirty() && m.gap16_facets.categories.is_empty());
            }
        }
    }


    #[test]
    fn w52_filter_touch_tail_stays_put_and_does_not_admit_release_or_footer() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 620.0));
        let drawer_screen = Rect::from_min_max(screen.min, pos2(screen.right(), 540.0));
        let mut m = model(LibraryTab::AllGames, "");
        m.available_tags = vec!["Synthetic A".into(), "Synthetic B".into(), "Synthetic tail".into()];
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        drawer.w08_controls = true;
        let now = std::cell::Cell::new(1.0);
        let mut frame = |drawer: &mut LibraryFilterDrawerState, events: Vec<egui::Event>| {
            now.set(now.get() + 0.1);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(now.get()), events, ..Default::default()
            }, |ui| assert_eq!(draw_centered_live(drawer, ui, drawer_screen, 1.5, &m), (None, false)));
            textures.finish(&mut out);
        };
        frame(&mut drawer, vec![]);
        frame(&mut drawer, vec![]);
        let (clip, height) = drawer.gap16.scroll_extent.unwrap();
        let maximum = height - clip.height();
        let start = pos2(clip.center().x, clip.bottom() - 2.0);
        let end = pos2(start.x, clip.top() + 2.0);
        let touch = |phase, pos| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None,
        };
        for _ in 0..((maximum / (start.y - end.y)).ceil() as usize + 1) {
            frame(&mut drawer, vec![touch(egui::TouchPhase::Start, start)]);
            frame(&mut drawer, vec![touch(egui::TouchPhase::Move, end)]);
            assert!(!drawer.handle_press(Press::A, now.get()));
            frame(&mut drawer, vec![touch(egui::TouchPhase::End, end)]);
            assert!(!drawer.draft_dirty(), "drag release cannot donate A to a staged facet");
        }
        for _ in 0..8 { frame(&mut drawer, vec![]); }
        assert!((drawer.scroll.pos - maximum).abs() < 0.5);
        let cancel = drawer.gap16.live_input.painted.get(&cancel_id()).unwrap().0;
        assert!(cancel.clip.contains_rect(cancel.rect));
        assert!(cancel.rect.bottom() < drawer_screen.bottom());

        let global_footer = pos2(clip.center().x, drawer_screen.bottom() + 20.0);
        frame(&mut drawer, vec![touch(egui::TouchPhase::Start, global_footer)]);
        frame(&mut drawer, vec![touch(egui::TouchPhase::Move, end)]);
        frame(&mut drawer, vec![touch(egui::TouchPhase::End, end)]);
        assert!((drawer.scroll.pos - maximum).abs() < 0.5);
        assert!(!drawer.draft_dirty());
        assert!(!drawer.handle_press(Press::Move(Dir::Down), now.get()));
        frame(&mut drawer, vec![]);
        assert_eq!(drawer.focus.current, Some(deck_options_id()));
        assert!(!drawer.gap16.manual_scroll, "a new D-pad edge owns reveal again");
        assert!(drawer.scroll.target < maximum);
    }

    #[test]
    fn w52_filter_direct_visible_touch_enters_only_on_accepted_release() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1400.0));
        let m=model(LibraryTab::AllGames,"");
        let mut drawer=LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let clock=std::cell::Cell::new(1.0);
        let mut frame=|drawer:&mut LibraryFilterDrawerState,events:Vec<egui::Event>| {
            let now=clock.get()+0.25;
            clock.set(now);
            let mut step=(None,false);
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),focused:true,time:Some(now),events,..Default::default()},|ui|{
                step=draw_centered_live(drawer,ui,screen,1.0,&m);
            });
            textures.finish(&mut out);
            assert_eq!(step,(None,false));
        };
        frame(&mut drawer,vec![]);
        for _ in 0..4 {frame(&mut drawer,vec![]);}
        let id=Id::unique(("gap16-category",2_u32));
        let point=drawer.gap16.live_input.painted.get(&id).expect("independent visible Mode child").0.rect.center();
        let edge=|pressed| vec![egui::Event::PointerMoved(point),egui::Event::PointerButton {
            pos:point,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE }];
        frame(&mut drawer,vec![egui::Event::PointerMoved(point)]);
        assert_eq!(drawer.gap16.edit,None,"hover cannot enter the child layer");
        assert!(!drawer.draft_dirty());
        frame(&mut drawer,edge(true));
        assert!(!drawer.draft_dirty(),"down is not a selection");
        frame(&mut drawer,edge(false));
        assert_eq!(drawer.gap16.edit,Some(Group::Mode));
        assert_eq!(drawer.focus.current,Some(id));
        assert!(drawer.draft_for_live(&m,None).unwrap().gap16_facets.categories.contains(&2));
        frame(&mut drawer,vec![]);
        frame(&mut drawer,vec![]);
        assert!(drawer.draft_for_live(&m,None).unwrap().gap16_facets.categories.contains(&2),"the release cannot replay");
        assert!(!drawer.handle_press(Press::B,clock.get()));
        frame(&mut drawer,vec![]);
        assert_eq!(drawer.gap16.edit,None);
        assert_eq!(drawer.focus.current,Some(Group::Mode.id()));
        assert!(drawer.draft_dirty());
        assert!(drawer.handle_press(Press::X,clock.get()));
        assert!(!drawer.draft_dirty());
    }

    fn draw_catalog_refresh_frame(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures, drawer: &mut LibraryFilterDrawerState, m: &LibraryModel,
        screen: Rect, scale: f32, now: &mut f64,
    ) {
        *now += 0.1;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(*now), focused: true, ..Default::default()
        }, |ui| {
            assert_eq!(draw_centered_live(drawer, ui, screen, scale, m), (None, false),
                "a refresh, navigation, and a staged facet produce no host action");
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_filter_catalog_refresh_fences_old_direction_and_recovers_by_identity() {
        let picked = "Synthetic draft genre";
        let formerly_next = "Synthetic old neighbor";
        let now_next = "Synthetic new neighbor";
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 500.0));
            let mut m = model(LibraryTab::AllGames, "");
            m.available_tags = [picked, formerly_next, now_next].map(str::to_owned).to_vec();
            m.gap16_languages = vec!["english".into(), "russian".into()];
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.unwrap());
            let mut now = 1.0;
            let mut frame = |drawer: &mut LibraryFilterDrawerState, m: &LibraryModel| {
                draw_catalog_refresh_frame(&ctx, &mut textures, drawer, m, screen, scale, &mut now);
            };
            frame(&mut drawer, &m);
            drawer.stage_filter(LibraryAction::ToggleCategory(2));
            drawer.stage_filter(LibraryAction::ToggleCategory(29));
            drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("english".into())));
            drawer.stage_filter(LibraryAction::ToggleTag(Some(picked.into())));
            let draft = drawer.draft_for_live(&m, None).unwrap();

            let picked_id = drawer_tag_id(picked);
            // This fixture starts at the explicit group header and enters
            // its selected draft tag using the real visible A path.
            drawer.focus.current = Some(Group::Genre.id());
            for _ in 0..3 {
                drawer.scroll.pos = drawer.scroll.target;
                frame(&mut drawer, &m);
            }
            assert!(drawer.gap16.live_input.painted.contains_key(&Group::Genre.id()));
            assert!(!drawer.handle_press(Press::A, 1.9));
            frame(&mut drawer, &m);
            assert_eq!(drawer.focus.current, Some(picked_id));
            assert_eq!(drawer.gap16.edit, Some(Group::Genre));
            m.available_tags.swap(1, 2);

            assert!(!drawer.handle_press(Press::Move(Dir::Down), 2.0));
            frame(&mut drawer, &m);
            assert_eq!(drawer.focus.current, Some(picked_id),
                "the refresh frame must not use the old next row");
            assert_eq!(drawer.draft_for_live(&m, None), Some(draft.clone()));

            assert!(!drawer.handle_press(Press::Move(Dir::Down), 2.1));
            frame(&mut drawer, &m);
            assert_eq!(drawer.focus.current, Some(drawer_tag_id(now_next)),
                "a fresh direction follows the new painted order");

            m.available_tags.clear();
            assert!(m.games.is_empty());
            assert!(!drawer.handle_press(Press::A, 2.2));
            frame(&mut drawer, &m);
            assert_eq!(drawer.focus.current, Some(picked_id),
                "recover the surviving old key, not a replacement at that ordinal");
            assert_eq!(drawer.draft_for_live(&m, None), Some(draft.clone()),
                "the retired A cannot clear the recovered tag or apply the draft");
            let rows = choices(Group::Genre, &m, &FilterValues {
                tags: draft.selected_tags.clone(), ..FilterValues::from_model(&m, None)
            });
            assert_eq!(rows.len(), 2, "only All and the removable draft tag survive");
            assert!(rows.iter().any(|row| row.id == picked_id && row.checked
                && row.action == Some(LibraryAction::ToggleTag(Some(picked.into())))));

            for _ in 0..3 {
                drawer.scroll.pos = drawer.scroll.target;
                frame(&mut drawer, &m);
            }
            assert!(drawer.gap16.live_input.painted.contains_key(&picked_id));
            assert!(!drawer.handle_press(Press::A, 2.3));
            frame(&mut drawer, &m);
            let cleared = drawer.draft_for_live(&m, None).unwrap();
            assert!(cleared.selected_tags.is_empty(), "fresh A removes only the absent tag");
            assert_eq!(cleared.gap16_facets, draft.gap16_facets);
            frame(&mut drawer, &m);
            assert_eq!(drawer.focus.current, Some(Id::unique("gap16-all-genres")));

            assert!(!drawer.handle_press(Press::B, 2.4));
            assert_eq!(drawer.focus.current, Some(Group::Genre.id()));
            frame(&mut drawer, &m);
            assert_eq!(drawer.draft_for_live(&m, None), Some(cleared));
            assert!(drawer.handle_press(Press::B, 2.5));
            assert!(!drawer.draft_dirty());
            assert!(m.selected_tags.is_empty() && m.gap16_facets.categories.is_empty());
        }
    }

    #[test]
    fn w52_filter_outside_release_cannot_cross_back_layers() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1400.0));
        let mut m = model(LibraryTab::AllGames, "");
        m.sort_mode = LibrarySortMode::Size;
        m.deck_filter = DeckFilter::PlayableOrVerified;
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let clock = std::cell::Cell::new(1.0);
        let mut draw = |drawer: &mut LibraryFilterDrawerState, events| {
            let now = clock.get() + 0.1;
            clock.set(now);
            let mut output = (None, false);
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                time: Some(now), focused: true, ..Default::default() },
                |ui| output = draw_centered_live(drawer, ui, screen, 1.0, &m));
            textures.finish(&mut frame);
            output
        };
        let outside = pos2(96.0, screen.center().y);
        let edge = |pressed| vec![egui::Event::PointerMoved(outside), egui::Event::PointerButton {
            pos: outside, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }];
        assert_eq!(draw(&mut drawer, vec![]), (None, false));
        drawer.gap16.advanced = true;
        drawer.gap16.edit = Some(Group::Mode);
        drawer.focus.current = Some(Id::unique(("gap16-category", 2_u32)));
        for action in [LibraryAction::ToggleCategory(2), LibraryAction::ToggleCategory(1),
            LibraryAction::ToggleDeckFilter(DeckFilter::Verified)] {
            drawer.stage_filter(action);
        }
        let staged = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(staged.deck_filter, DeckFilter::Verified);
        assert_eq!(staged.gap16_facets.categories.len(), 2);
        assert_eq!(draw(&mut drawer, vec![]), (None, false));

        assert_eq!(draw(&mut drawer, edge(true)), (None, false));
        assert!(!drawer.handle_press(Press::B, clock.get()));
        assert_eq!(draw(&mut drawer, edge(false)), (None, false),
            "outside release racing inner Back must not discard the parent draft");
        assert_eq!(drawer.focus.current, Some(Group::Mode.id()));
        assert_eq!(drawer.gap16.edit, None);
        assert!(drawer.gap16.advanced);
        assert_eq!(drawer.draft_for_live(&m, None), Some(staged.clone()));

        assert_eq!(draw(&mut drawer, edge(true)), (None, false));
        assert!(!drawer.handle_press(Press::B, clock.get()));
        assert_eq!(draw(&mut drawer, vec![]), (None, false));
        assert_eq!(draw(&mut drawer, edge(false)), (None, false),
            "contact held across collapse cannot dismiss its replacement layer");
        assert_eq!(drawer.focus.current, Some(deck_options_id()));
        assert!(!drawer.gap16.advanced);
        assert_eq!(drawer.draft_for_live(&m, None), Some(staged));

        assert_eq!(draw(&mut drawer, edge(true)), (None, false));
        assert_eq!(draw(&mut drawer, edge(false)), (None, true),
            "an independent outside tap still cancels the draft, never applies it");
        assert!(!drawer.draft_dirty());
        assert_eq!(m.deck_filter, DeckFilter::PlayableOrVerified);
        assert!(m.gap16_facets.categories.is_empty());
        assert_eq!(m.sort_mode, LibrarySortMode::Size);
    }

    #[test]
    fn w52_filter_shrinking_tail_rebases_before_new_extent_clamp() {
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(460.0, 440.0));
            let mut m = model(LibraryTab::AllGames, "");
            m.available_tags = vec![
                "Synthetic short genre".into(),
                "A synthetic label with several long localized words ".repeat(18),
                "Synthetic final genre".into(),
            ];
            m.gap16_languages = vec!["english".into(), "russian".into()];
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.unwrap());
            let mut now = 1.0;
            let mut frame = |drawer: &mut LibraryFilterDrawerState, m: &LibraryModel| {
                draw_catalog_refresh_frame(&ctx, &mut textures, drawer, m, screen, scale, &mut now);
            };
            frame(&mut drawer, &m);
            drawer.focus.current = Some(cancel_id());
            // Start from the real tail extent, not a guessed fixed offset.
            drawer.scroll.pos = 100_000.0;
            drawer.scroll.target = 100_000.0;
            frame(&mut drawer, &m);
            frame(&mut drawer, &m);
            let (old_id, old_y) = drawer.gap16.layout_anchor.unwrap();
            let old_scroll = drawer.scroll.pos;
            assert_eq!(old_id, cancel_id());
            assert!(drawer.gap16.live_input.painted.contains_key(&old_id));

            m.available_tags.clear();
            m.gap16_languages.clear();
            frame(&mut drawer, &m);
            let (live_id, live_y) = drawer.gap16.layout_anchor.unwrap();
            assert_eq!(live_id, old_id);
            assert!(old_y - live_y > paint::MIN_HIT_TARGET_PX);
            assert!((drawer.scroll.pos - (old_scroll + live_y - old_y)).abs() < 0.5,
                "a shrinking tail must not subtract the same extent twice");
            frame(&mut drawer, &m);
            assert!(drawer.gap16.live_input.painted.contains_key(&live_id));
            assert_eq!(drawer.focus.current, Some(cancel_id()));
        }
    }

    #[test]
    fn w40_library_filter_discards_draft_on_true_route_rebuild_but_not_rename() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(1280., 720.));
        let original = model(LibraryTab::Collections, "authoritative-key-A");
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(original.filter_scope.unwrap());
        let mut draw = |m: &LibraryModel, drawer: &mut LibraryFilterDrawerState| {
            let mut output = (None, false);
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                output = draw_centered_live(drawer, ui, screen, 1.0, m);
            });
            // No backend in the source/route fixture; explicitly retire the
            // texture deltas after drawing the actual controls.
            textures.finish(&mut frame);
            output
        };
        assert_eq!(draw(&original, &mut drawer), (None, false));
        drawer.stage_filter(LibraryAction::SetInstallScope(InstallScope::InstalledLocal));
        assert!(drawer.draft_dirty());
        let mut renamed = original.clone();
        renamed.drilled_collection.as_mut().unwrap().1 = "Same real key, another display name".into();
        assert_eq!(draw(&renamed, &mut drawer), (None, false));
        assert!(drawer.draft_dirty());

        drawer.gap16.edit = Some(Group::Language);
        assert!(!drawer.handle_press(Press::B, 2.0));
        assert_eq!(drawer.focus.current, Some(Group::Language.id()));
        assert!(drawer.draft_dirty());
        let _ = draw(&renamed, &mut drawer);
        assert!(drawer.handle_press(Press::B, 2.1));
        assert!(!drawer.draft_dirty(), "B does not publish the draft");
        assert_eq!(original.install_scope, InstallScope::All);

        for changed in [model(LibraryTab::Collections, "authoritative-key-B"), model(LibraryTab::Favorites, ""), {
            let mut next = original.clone();
            next.filter_scope = None;
            next
        }, {
            let mut next = original.clone();
            next.sort_mode = LibrarySortMode::Size;
            next
        }, {
            let mut next = original.clone();
            next.explicit_search_sort = Some(LibrarySortMode::Playtime);
            next
        }] {
            let mut drawer = LibraryFilterDrawerState::new(3.0);
            drawer.bind_scope(original.filter_scope.unwrap());
            assert_eq!(draw(&original, &mut drawer), (None, false));
            drawer.stage_filter(LibraryAction::SetInstallScope(InstallScope::InstalledLocal));
            assert!(drawer.draft_dirty());
            assert_eq!(draw(&changed, &mut drawer), (None, true));
            assert!(!drawer.draft_dirty(), "same display text cannot inherit a retired draft");
        }
    }

    #[test]
    fn w40_library_filter_contact_and_controller_require_a_current_painted_target() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(640., 480.));
        let clip = Rect::from_min_max(pos2(80., 80.), pos2(540., 390.));
        let row = Rect::from_min_size(pos2(100., 130.), vec2(400., 60.));
        let peer = row.translate(vec2(0., 12.));
        let long = Rect::from_min_size(row.min, vec2(400., 500.));
        let clipped_tail = row.translate(vec2(0., -71.));
        let m = model(LibraryTab::Favorites, "");
        let selection = FilterValues::from_model(&m, None);
        let id = Id::unique(("gap16-language", "english"));
        let point = row.center();
        let edge = |pressed| vec![egui::Event::PointerMoved(point), egui::Event::PointerButton {
            pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }];
        assert!(FilterControlPaint::visible(long, clip).is_some());
        assert!(FilterControlPaint::visible(clipped_tail, clip).is_none());
        let mut guard = FilterDrawerInput::default();
        let mut focus = Focus::default();
        let mut draw = |now, row, controller_a, events| {
            let mut did = false;
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), events,
                focused: true, ..Default::default() }, |ui| {
                let pass_zero = ui.ctx().current_pass_index() == 0;
                if pass_zero {
                    guard.begin(ui.ctx().cumulative_frame_nr(), true, &selection);
                }
                focus.current = Some(id);
                focus.begin_drawer(ui, None, controller_a && pass_zero, |_| false, false);
                let activate = guard.control(ui, &mut focus, id, row, clip, !pass_zero, |focus| {
                    facet_hit(ui, focus, id, row, clip, "Long language text", egui::Role::RadioButton, false, true)
                }).1;
                if pass_zero { did = activate; }
                focus.end(&[id], id);
            });
            textures.finish(&mut frame);
            did
        };
        assert!(!draw(1.0, row, false, vec![]));
        assert!(!draw(1.1, row, false, edge(true)));
        assert!(!draw(1.2, peer, false, edge(false)), "touch release cannot follow reflow");
        assert!(!draw(1.3, clipped_tail, true, vec![]), "A on the clipped tail only reveals");
        assert!(!draw(1.4, peer, true, vec![]), "first sight after reveal is not one paint old");
        assert!(draw(1.5, peer, true, vec![]), "separate A on settled identity works");
        assert!(!draw(1.6, peer, false, edge(true)));
        assert!(draw(1.7, peer, false, edge(false)), "fresh touch on settled identity works");
    }

    #[test]
    fn w47_filter_counts_use_actual_draft_and_clear_keeps_sort_independent() {
        let mut m = model(LibraryTab::AllGames, "");
        m.gap16_facets.categories = vec![2, 29, 2];
        m.gap16_facets.language = Some("  ".into());
        m.steamos_filter = SteamOsFilter::Compatible;
        m.sort_mode = LibrarySortMode::Size;
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let original = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(pending_facet_count(&original, m.sort_mode), 3);
        drawer.stage_filter(LibraryAction::ToggleCategory(2));
        drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("schinese".into())));
        drawer.stage_filter(LibraryAction::SetPlayed(Some(false)));
        let draft = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(pending_facet_count(&draft, m.sort_mode), 4);
        assert_eq!(m.gap16_facets.categories, vec![2, 29, 2], "draft not published");
        // A late catalog result does not change the committed choice or
        // the pending selection; the projected games vector is not reused
        // as an invented draft match total.
        m.gap16_languages.push("schinese".into());
        m.available_tags.push("Synthetic genre".into());
        assert_eq!(drawer.draft_for_live(&m, None).unwrap(), draft);
        drawer.stage_filter(LibraryAction::ClearFilters);
        let cleared = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(pending_facet_count(&cleared, m.sort_mode), 0);
        assert_eq!(pending_facet_count(&cleared, LibrarySortMode::Title), 0);
        assert_eq!(drawer.finish_filter(true), (Some(LibraryAction::ApplyFilters(cleared)), true));
        assert_eq!(drawer.finish_filter(true), (None, true), "one host intent only");
        assert_eq!(m.sort_mode, LibrarySortMode::Size);
    }



    #[test]
    fn m42d_genre_catalog_budget_never_evicts_a_checked_row() {
        let catalog: Vec<_> = (0..MAX_VISIBLE_DRAWER_TAGS).map(|n| format!("catalog {n}")).collect();
        let mut selected = GenreTags::default();
        selected.toggle(Some(catalog[0].clone()));
        for n in 0..=MAX_VISIBLE_DRAWER_TAGS { selected.toggle(Some(format!("offline {n}"))); }
        let rows = effective_genre_choices(&catalog, &selected);
        assert_eq!(rows.len(), MAX_VISIBLE_DRAWER_TAGS + 2);
        assert!(rows.iter().all(|(label, on)| *on && selected.contains(label)));
        for label in selected.iter() {
            assert!(rows.iter().any(|(row, _)| drawer_tag_id(row) == drawer_tag_id(label)));
        }
        let mut reordered = GenreTags::default();
        for raw in selected.iter().collect::<Vec<_>>().into_iter().rev() {
            reordered.toggle(Some(format!(" {} ", raw.to_uppercase())));
        }
        assert_eq!(selected, reordered, "catalog casing and selection order are not dirty state");
    }

    #[test]
    fn m42d_genre_checkboxes_intersect_keep_all_selections_and_clear_transactionally() {
        use crate::bigpicture::screens::library_search::LibraryFacetEntry;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let long = "Very long cooperative adventure 冒险与合作 ".repeat(8);
        let model_rows = |m: &LibraryModel, draft: &FilterDraft, lang| {
            let selection = FilterValues { tags: draft.selected_tags.clone(), ..FilterValues::from_model(m, None) };
            choices_for_language(Group::Genre, m, &selection, lang)
        };
        let begin = |m: &LibraryModel| {
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.unwrap());
            drawer.draft_for_live(m, None).unwrap();
            drawer
        };
        let stage = |drawer: &mut LibraryFilterDrawerState, m: &LibraryModel, key: Id| {
            let draft = drawer.draft_for_live(m, None).unwrap();
            let action = model_rows(m, &draft, i18n::Lang::English).into_iter()
                .find(|row| row.id == key).unwrap().action.unwrap();
            drawer.stage_filter(action);
        };
        for tab in [LibraryTab::AllGames, LibraryTab::Installed] {
            let mut m = model(tab, "");
            m.sort_mode = LibrarySortMode::Size;
            m.available_tags = vec!["RPG".into(), " ｒＰＧ ".into(), long.clone()];
            let mut drawer = begin(&m);
            let rpg = drawer_tag_id("RPG");
            let adventure = drawer_tag_id(&long);
            let all = Id::unique("gap16-all-genres");
            assert_eq!(rpg, drawer_tag_id(" ｒＰＧ "));
            stage(&mut drawer, &m, rpg);
            stage(&mut drawer, &m, adventure);
            let two = drawer.draft_for_live(&m, None).unwrap();
            assert_eq!(pending_facet_count(&two, m.sort_mode), 2);
            let filter = filter_for_draft(&two, m.sort_mode);
            assert_eq!(filter.sort_mode, m.sort_mode);
            let matches = |labels: &[&str]| filter.matches(&LibraryFacetEntry {
                genres_and_tags: labels, ..Default::default()
            });
            assert!(matches(&[long.as_str(), " ｒＰＧ "]));
            assert!(!matches(&["RPG"]) && !matches(&[&long]) && !matches(&[]));
            assert!(m.selected_tags.is_empty(), "unapplied checkboxes never change the grid");

            // Catalogue order and spelling change; both selected identities survive.
            m.available_tags = vec![long.clone(), " ｒＰＧ ".into(), "RPG".into()];
            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                let rows = model_rows(&m, &two, lang);
                assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [all, adventure, rpg]);
                assert!(!rows[0].checked && rows[1].checked && rows[2].checked);
                assert!(rows.iter().all(|row| checkbox_role(row) == egui::Role::CheckBox));
                for scale in [1.0_f32, 1.5] {
                    let mut geometry = None;
                    let mut output = ctx.run_ui(Default::default(), |ui| {
                        let view = Rect::from_min_size(Pos2::ZERO, vec2(220.0, 1200.0));
                        let min = (29.0 * scale).max(paint::MIN_HIT_TARGET_PX);
                        let h = checkbox_height(ui.painter(), view, min, scale, &rows[1]);
                        let layout = FacetCheckboxLayout::new(view, 0.0, h, scale);
                        let text_h = row_text_height(ui.painter(), layout.label.width(), &rows[1].label, 14.0*scale, 0.0);
                        wrapped_row_text(ui.painter(), layout.label, &rows[1].label, 14.0*scale, Color32::WHITE);
                        geometry = Some((h, min, text_h, layout.label.height()));
                    });
                    textures.finish(&mut output);
                    let (h, min, text_h, label_h) = geometry.unwrap();
                    assert!(h > min && text_h > min && text_h <= label_h + 0.1, "scale {scale}");
                }
            }
            m.available_tags.clear();
            let rows = model_rows(&m, &two, i18n::Lang::English);
            assert_eq!(rows.len(), 3);
            for id in [adventure, rpg] { assert!(rows.iter().any(|r| r.id == id && r.checked)); }
            stage(&mut drawer, &m, rpg);
            let one = drawer.draft_for_live(&m, None).unwrap();
            assert_eq!(pending_facet_count(&one, m.sort_mode), 1);
            assert!(one.selected_tags.contains(&long) && !one.selected_tags.contains("RPG"));
            m.available_tags = vec!["ｒＰＧ".into()];
            stage(&mut drawer, &m, rpg);
            assert_eq!(drawer.draft_for_live(&m, None).unwrap(), two, "alias is the same selection");
            let (Some(LibraryAction::ApplyFilters(applied)), true) = drawer.finish_filter(true)
                else { panic!("expected the exact two-tag draft") };
            m.active_filter_count = pending_facet_count(&applied, m.sort_mode);
            m.selected_tags = applied.selected_tags;
            m.available_tags.clear();
            let mut all_drawer = begin(&m);
            stage(&mut all_drawer, &m, all);
            assert!(all_drawer.draft_for_live(&m, None).unwrap().selected_tags.is_empty());
            assert!(all_drawer.finish_filter(false).0.is_none());
            for accept in [false, true] {
                let mut clear = begin(&m);
                clear.stage_filter(LibraryAction::ClearFilters);
                assert_eq!(pending_facet_count(&clear.draft_for_live(&m, None).unwrap(), m.sort_mode), 0);
                let action = clear.finish_filter(accept).0;
                if accept {
                    let Some(LibraryAction::ApplyFilters(cleared)) = action else { panic!("expected clear/apply") };
                    let final_filter = filter_for_draft(&cleared, m.sort_mode);
                    assert!(final_filter.genre_tags.is_empty() && final_filter.active_filter_count() == 0);
                    assert_eq!(final_filter.sort_mode, LibrarySortMode::Size);
                } else {
                    assert!(action.is_none());
                    assert_eq!(m.active_filter_count, 2);
                    assert!(m.selected_tags.contains(&long) && m.selected_tags.contains("RPG"));
                }
            }
        }
    }

    #[test]
    fn w52_m24k_mixed_filters_reorder_empty_remove_clear_and_keep_sort() {
        use crate::bigpicture::screens::library_search::{LibraryFacetEntry, LibrarySortKey};

        let long = "Édition internationale avec sous-titres et options localisées ".repeat(6);
        let equivalent = format!("  {}  ", long.trim().to_uppercase().replace(' ', "  "));
        let mut m = model(LibraryTab::AllGames, "");
        m.sort_mode = LibrarySortMode::Recent;
        m.available_tags = vec![long.clone(), "Other".into()];
        let synthetic = [
            (1, "Alpha", 10, Some(2), &[2][..], long.as_str()),
            (2, "Beta", 20, Some(2), &[2][..], long.as_str()),
            (3, "Unknown", 30, None, &[2, 29][..], long.as_str()),
            (4, "Unsupported", 40, Some(1), &[2, 29][..], long.as_str()),
            (5, "Other genre", 50, Some(2), &[2, 29][..], "Other"),
        ];
        let sort = m.sort_mode;
        let project = |draft: &FilterDraft| {
            let filter = filter_for_draft(draft, sort);
            let mut rows: Vec<_> = synthetic.iter().filter_map(|&(app_id, title, last_played, steamos, categories, tag)| {
                (filter.extra.catalog_matches(categories, &[])
                    && filter.matches(&LibraryFacetEntry {
                        deck_compat: Some(3), steamos_compat: steamos, genres_and_tags: &[tag],
                        ..Default::default()
                    })).then_some(LibrarySortKey { app_id, title, last_played, ..Default::default() })
            }).collect();
            rows.sort_by(|a,b| filter.sort_mode.cmp_entries(a,b));
            rows.iter().map(|r| r.app_id).collect::<Vec<_>>()
        };
        // These actions are the ones emitted by the real choice rows. The
        // fixture supplies catalogue facts, not a simulated facet predicate.
        let choose = |state: &mut LibraryFilterDrawerState, model: &LibraryModel, group, id| {
            let draft = state.draft_for_live(model, None).unwrap();
            let mut config = FilterValues::from_model(model, None);
            config.categories = draft.gap16_facets.categories.iter().copied().collect();
            config.tags = draft.selected_tags;
            let action = choices(group, model, &config).into_iter()
                .find(|row| row.id == id).unwrap().action.unwrap();
            state.stage_filter(action);
        };
        let begin = |model: &LibraryModel| {
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(model.filter_scope.unwrap());
            drawer.draft_for_live(model, None).unwrap();
            drawer
        };
        let take_apply = |drawer: &mut LibraryFilterDrawerState| {
            let (Some(LibraryAction::ApplyFilters(draft)), true) = drawer.finish_filter(true)
                else { panic!("expected one exact filter transaction") };
            assert_eq!(drawer.finish_filter(true), (None, true));
            draft
        };
        let category = |n: u32| Id::unique(("gap16-category", n));
        let id = drawer_tag_id(&long);
        let mut drawer = begin(&m);
        choose(&mut drawer, &m, Group::Features, category(29));
        choose(&mut drawer, &m, Group::Mode, category(2));
        choose(&mut drawer, &m, Group::Genre, id);
        drawer.stage_filter(LibraryAction::SetSteamOsFilter(SteamOsFilter::Compatible));

        // Refresh the order and spelling while a long tag is selected.
        m.available_tags = vec!["Other".into(), equivalent.clone(), long.clone()];
        let draft = drawer.draft_for_live(&m, None).unwrap();
        let selected = FilterValues { tags: draft.selected_tags.clone(), ..FilterValues::from_model(&m, None) };
        let genre = choices(Group::Genre, &m, &selected);
        assert_eq!(genre.len(), 3, "All, Other and exactly one equivalent active tag");
        assert_eq!(genre[2].id, id, "refresh cannot relocate focus to an alias identity");
        assert_eq!(genre[2].label, equivalent);
        assert!(genre[2].checked);
        assert_eq!(genre[2].action, Some(LibraryAction::ToggleTag(Some(equivalent.clone()))));
        assert_eq!(pending_facet_count(&draft, m.sort_mode), 4);
        assert!(project(&draft).is_empty(), "verified Deck alone is not a positive SteamOS result");
        assert_eq!(project(&FilterDraft::from_model(&m)), [5, 4, 3, 2, 1], "draft is not live");

        let applied = take_apply(&mut drawer);
        m.gap16_facets.clone_from(&applied.gap16_facets);
        m.selected_tags.clone_from(&applied.selected_tags);
        m.steamos_filter = applied.steamos_filter;
        m.active_filter_count = pending_facet_count(&applied, m.sort_mode);
        m.available_tags.clear();
        let mut drawer = begin(&m);
        choose(&mut drawer, &m, Group::Mode, category(2));
        choose(&mut drawer, &m, Group::Mode, category(2));
        assert!(!drawer.draft_dirty(), "same selected set in a new activation order isn't a change");
        choose(&mut drawer, &m, Group::Features, category(29));
        let fewer = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(pending_facet_count(&fewer, m.sort_mode), 3);
        assert_eq!(project(&fewer), [2, 1], "one removal restores only supported entries in current sort");
        assert!(project(&FilterDraft::from_model(&m)).is_empty());
        let mut bp = BigPicture::default();
        bp.toggle_library_filter_drawer(1.9);
        bp.library_filter_drawer = Some(drawer);
        // An empty committed projection cannot retain the old scrolled page.
        // As in the host frame, clamp the page scroller independently of the drawer.
        let page = bp.scroller("page");
        page.pos = 560.0;
        page.target = 560.0;
        page.clamp(0.0, 500.0);
        let press_back = |bp: &mut BigPicture, now| {
            let drawer = bp.library_filter_drawer.as_mut().unwrap();
            assert!(drawer.handle_press(Press::B, now), "outer Back is an actual cancel");
            assert!(!drawer.draft_dirty());
            bp.close_library_filter_drawer();
        };
        press_back(&mut bp, 2.0);
        assert!(project(&FilterDraft::from_model(&m)).is_empty());
        assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (0.0, 0.0));

        let mut drawer = begin(&m);
        choose(&mut drawer, &m, Group::Features, category(29));
        let reduced = take_apply(&mut drawer);
        m.gap16_facets.clone_from(&reduced.gap16_facets);
        m.active_filter_count = pending_facet_count(&reduced, m.sort_mode);
        assert_eq!(project(&FilterDraft::from_model(&m)), [2, 1]);
        let mut drawer = begin(&m);
        drawer.stage_filter(LibraryAction::ClearFilters);
        bp.toggle_library_filter_drawer(2.9);
        bp.library_filter_drawer = Some(drawer);
        // The surviving result layout still has room to scroll. Closing a
        // draft-only clear must not reset or borrow the independent sheet offset.
        let page = bp.scroller("page");
        page.pos = 48.0;
        page.target = 48.0;
        page.clamp(600.0, 500.0);
        bp.library_filter_drawer.as_mut().unwrap().scroll.pos = 220.0;
        press_back(&mut bp, 3.0);
        assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (48.0, 48.0));
        assert_eq!(project(&FilterDraft::from_model(&m)), [2, 1]);

        let mut drawer = begin(&m);
        drawer.stage_filter(LibraryAction::ClearFilters);
        let cleared = take_apply(&mut drawer);
        assert_eq!(pending_facet_count(&cleared, m.sort_mode), 0);
        assert_eq!(project(&cleared), [5, 4, 3, 2, 1]);
        assert_eq!(m.sort_mode, LibrarySortMode::Recent);
    }

    #[test]
    fn w52_m26c_compat_language_install_combination_counts_and_back() {
        use crate::bigpicture::screens::library_search::LibraryFacetEntry;

        let mut m = model(LibraryTab::AllGames, "");
        m.sort_mode = LibrarySortMode::Recent;
        m.steamos_filter = SteamOsFilter::Compatible;
        m.gap16_facets.language = Some("schinese".into());
        let begin = |m: &LibraryModel| {
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.unwrap());
            drawer.draft_for_live(m, None).unwrap();
            drawer
        };
        // Deck Verified is deliberately constant: the native SteamOS signal,
        // known catalogue language, and installation fact must all agree.
        let facts = [
            (1, Some(2), Some("  SCHINESE "), true, false),
            (2, Some(2), Some("schinese"), false, true),
            (3, Some(2), Some("schinese"), false, false),
            (4, None, Some("schinese"), true, false),
            (5, Some(2), None, true, false),
            (6, Some(2), Some("english"), true, false),
        ];
        let project = |draft: &FilterDraft| {
            let filter = filter_for_draft(draft, m.sort_mode);
            facts
                .iter()
                .filter_map(|&(id, steamos_compat, lang, installed_local, installed_remote)| {
                    let languages = lang.map(str::to_owned).into_iter().collect::<Vec<_>>();
                    (filter.extra.catalog_matches(&[], &languages)
                        && filter.matches(&LibraryFacetEntry {
                            deck_compat: Some(3),
                            steamos_compat,
                            installed_local,
                            installed_remote,
                            ..Default::default()
                        }))
                    .then_some(id)
                })
                .collect::<Vec<_>>()
        };
        let committed = FilterDraft::from_model(&m);
        assert_eq!(pending_facet_count(&committed, m.sort_mode), 2);
        assert_eq!(project(&committed), [1, 2, 3]);

        let mut drawer = begin(&m);
        for (scope, id) in [
            (InstallScope::InstalledLocal, 1),
            (InstallScope::InstalledRemote, 2),
            (InstallScope::NotInstalled, 3),
        ] {
            drawer.stage_filter(LibraryAction::SetInstallScope(scope));
            let draft = drawer.draft_for_live(&m, None).unwrap();
            assert_eq!(pending_facet_count(&draft, m.sort_mode), 3);
            assert_eq!(project(&draft), [id]);
        }
        drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("english".into())));
        let empty = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(pending_facet_count(&empty, m.sort_mode), 3);
        assert!(project(&empty).is_empty(), "selection count is not result count");

        drawer.stage_filter(LibraryAction::ClearFilters);
        let cleared = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(pending_facet_count(&cleared, m.sort_mode), 0);
        assert_eq!(project(&cleared), [1, 2, 3, 4, 5, 6]);
        assert!(drawer.handle_press(Press::B, 2.0));
        assert!(!drawer.draft_dirty());
        assert_eq!(drawer.finish_filter(false), (None, true));
        assert_eq!(FilterDraft::from_model(&m), committed);
        assert_eq!(m.sort_mode, LibrarySortMode::Recent);
    }

    #[test]
    fn w47_filter_draft_actions_and_same_rect_option_reject_old_draft_or_changed_meaning() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 480.));
        let clip = Rect::from_min_max(pos2(80., 80.), pos2(540., 390.));
        let rect = Rect::from_min_size(pos2(100., 130.), vec2(400., 60.));
        let selection = FilterValues::from_model(&model(LibraryTab::AllGames, ""), None);
        let mut changed = selection.clone();
        changed.played = Some(true);
        let mut guard = FilterDrawerInput::default();
        guard.begin(1, true, &selection);
        guard.painted.insert(centered_apply_id(), (FilterControlPaint::visible(rect, clip).unwrap(), SteamosRadioTap::default(), None));
        guard.painted.insert(Id::unique("bp-filter-save-dynamic"), (FilterControlPaint::visible(rect, clip).unwrap(), SteamosRadioTap::default(), None));
        guard.painted.insert(drawer_clear_filters_id(), (FilterControlPaint::visible(rect, clip).unwrap(), SteamosRadioTap::default(), None));
        guard.begin(2, true, &changed);
        assert!(!guard.prior.contains_key(&drawer_clear_filters_id()));
        assert!(!guard.prior.contains_key(&centered_apply_id()));
        assert!(!guard.prior.contains_key(&Id::unique("bp-filter-save-dynamic")));

        let id = Id::unique(("gap16-language", "english"));
        let mut guard = FilterDrawerInput::default();
        let mut focus = Focus::default();
        let original = LibraryAction::SetFacetLanguage(Some("English".into()));
        let updated = LibraryAction::SetFacetLanguage(Some("english".into()));
        let edge = |pressed| vec![egui::Event::PointerMoved(rect.center()), egui::Event::PointerButton {
            pos: rect.center(), button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }];
        let mut frame = |now, action: &LibraryAction, controller, events| {
            let mut did = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
            }, |ui| {
                let first = ui.ctx().current_pass_index() == 0;
                if first { guard.begin(ui.ctx().cumulative_frame_nr(), true, &selection); }
                focus.current = Some(id);
                focus.begin_drawer(ui, None, controller && first, |_| false, false);
                let (_, ok) = guard.control_meaning(ui, &mut focus, id, rect, clip, !first,
                    Some((action.clone(), false)), |focus| facet_hit(ui, focus, id, rect, clip,
                        "English", egui::Role::RadioButton, false, true));
                if first { did = ok; }
                focus.end(&[id], id);
            });
            textures.finish(&mut out);
            did
        };
        assert!(!frame(1.0, &original, false, vec![]));
        assert!(!frame(1.1, &original, false, edge(true)));
        assert!(!frame(1.2, &updated, false, edge(false)));
        assert!(!frame(1.3, &original, true, vec![]));
        assert!(frame(1.4, &original, true, vec![]));
        assert!(!frame(1.5, &original, false, edge(true)));
        assert!(frame(1.6, &original, false, edge(false)));
    }

    #[test]
    fn m46t_multilingual_tail_back_restores_key_and_rejects_stale_pointer() {
        for scale in [1.0, 1.5] {
            let m = model(LibraryTab::Installed, "");
            let selection = FilterValues::from_model(&m, None);
            let mut state = LibraryFilterDrawerState::new(0.0);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 520.0));
            let clip = Rect::from_min_size(pos2(80.0, 84.0), vec2(310.0, 190.0));
            let tag = "tail-checked";
            let id = drawer_tag_id(tag);
            let tail = Choice {
                id, label: "Édition multilingue — Русский — 冒険 — 繁體中文 ".repeat(36),
                checked: true, action: Some(LibraryAction::ToggleTag(Some(tag.into()))),
            };
            let other = |name: &str| Choice {
                id: drawer_tag_id(name), label: name.to_owned(), checked: false,
                action: Some(LibraryAction::ToggleTag(Some(name.into()))),
            };
            let genre = Group::Genre;
            state.gap16.remember_choices(&[(Group::Features, vec![other("feature")]),
                (genre, vec![other("short"), tail.clone()])]);
            state.gap16.anchors[genre as usize] = Some(id);
            state.gap16.edit = Some(genre);
            state.focus.current = Some(id);
            let mut time = 1.0;
            let mut frame = |state: &mut LibraryFilterDrawerState, y, events| {
                time += 0.10;
                let mut observed = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), focused: true, events,
                    ..Default::default()
                }, |ui| {
                    let first = ui.ctx().current_pass_index() == 0;
                    if first {
                        state.gap16.live_input.begin(ui.ctx().cumulative_frame_nr(), true, &selection);
                    }
                    let suppress = first && std::mem::take(&mut state.gap16.suppress_input);
                    let mut body = ui.new_child(egui::UiBuilder::new().max_rect(clip));
                    body.set_clip_rect(clip);
                    state.focus.begin_drawer(&body, None, false, |_| false, false);
                    let paint = body.painter().with_clip_rect(clip);
                    let height = checkbox_height(&paint, clip, 44.0, scale, &tail);
                    let rect = FacetCheckboxLayout::new(clip, y, height, scale).row;
                    let hit = draw_checkbox(state, &body, &paint, clip, y, height, scale, INK, &tail, suppress || !first);
                    let response = body.ctx().read_response(id);
                    if first {
                        observed = Some((rect, hit, state.gap16.live_input.painted.contains_key(&id),
                            response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary))));
                    }
                    state.focus.end(&[id], id);
                });
                textures.finish(&mut out);
                observed.expect("first production row pass")
            };
            let leading_y = clip.top() + 2.0;
            let (row, hit, painted, _) = frame(&mut state, leading_y, vec![]);
            assert!(!hit && painted && row.height() > clip.height());
            assert!(clip.contains_rect(FilterControlPaint::leading_rect(row, clip)));
            let contact = pos2(row.left() + 16.0, row.top() + 10.0);
            let edge = |pressed| vec![egui::Event::PointerMoved(contact), egui::Event::PointerButton {
                pos: contact, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            }];

            // A genuine prior-frame egui press must not select a row after
            // scrolling it completely out of the clip.
            assert!(!frame(&mut state, leading_y, edge(true)).1);
            let (_, hit, painted, _) = frame(&mut state, clip.bottom() + 6.0, edge(false));
            assert!(!hit && !painted, "scrolled-out row must lose input authority");

            let tail_only_y = clip.bottom() - row.height() - 2.0;
            let (clipped, hit, painted, _) = frame(&mut state, tail_only_y, vec![]);
            assert!(clipped.contains(contact), "only the oversized row's tail is under the pointer");
            assert!(!hit && !painted);
            assert!(!frame(&mut state, tail_only_y, edge(true)).1);
            let (_, hit, painted, clicked) = frame(&mut state, tail_only_y, edge(false));
            assert!(clicked, "the real egui tail returns a click that the production gate must reject");
            assert!(!hit && !painted, "visible tail without its leading band is not a valid target");

            // B leaves the entered group, and a reorder must not turn the
            // selected key into the newly occupying ordinal on reentry.
            assert!(!state.handle_press(Press::B, 2.0));
            assert_eq!(state.gap16.edit, None);
            assert_eq!(state.focus.current, Some(genre.id()));
            assert_eq!(state.gap16.reveal, Some(genre.id()));
            assert!(state.gap16.suppress_input);
            let reordered = [tail.clone(), other("new"), other("short")];
            assert_eq!(state.gap16.choice_anchor(genre, &reordered), Some(id));
            state.gap16.edit = Some(genre);
            state.focus.current = state.gap16.choice_anchor(genre, &reordered);
            let mut scroll = Scroller::default();
            scroll.pos = 630.0;
            scroll.target = 630.0;
            follow_centered_filter_row(&mut scroll, clipped, clip, 630.0);
            assert_eq!(scroll.target, (clipped.top() - clip.top() + 630.0).max(0.0));
            assert!(frame(&mut state, leading_y, vec![]).2);
            assert!(!frame(&mut state, leading_y, edge(true)).1);
            assert!(frame(&mut state, leading_y, edge(false)).1, "fresh visible contact must work");
            assert!(!frame(&mut state, leading_y, vec![]).1, "only one activation");
        }
    }

    #[test]
    fn w47_reflow_applies_one_anchor_delta_and_long_checkbox_stays_in_leading_hit() {
        let mut nav = Navigation::default();
        let id = Id::unique("w47-same-facet");
        let mut scroll = Scroller::default();
        scroll.pos = 120.0;
        scroll.target = 150.0;
        assert_eq!(nav.anchor_shift(Some((id, 200.0))), 0.0);
        let shift = nav.anchor_shift(Some((id, 260.0)));
        apply_anchor_reflow(&mut scroll, shift, 1000.0, 400.0);
        assert_eq!((scroll.pos, scroll.target), (180.0, 210.0));
        assert_eq!(260.0 - scroll.pos, 200.0 - 120.0);
        assert_eq!(nav.anchor_shift(Some((id, 260.0))), 0.0);
        apply_anchor_reflow(&mut scroll, -500.0, 1000.0, 400.0);
        assert_eq!((scroll.pos, scroll.target), (0.0, 0.0));

        for scale in [1.0, 1.25, 1.5] {
            let clip = Rect::from_min_size(pos2(20.0, 80.0), vec2(240.0, 180.0));
            let tall = Rect::from_min_size(clip.min, vec2(clip.width(), 720.0));
            assert!(FilterControlPaint::visible(tall, clip).is_some());
            assert!(checkbox_center_y(tall, scale) < clip.bottom());
            assert!(checkbox_center_y(tall, scale) < tall.center().y);
        }
    }

    #[test]
    fn w52_long_filter_label_uses_the_same_width_for_measure_and_paint() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut matrix = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let label = "Only include compatible games in this library";
                let size = 14.0 * scale;
                let natural = ui.painter().layout_no_wrap(label.into(), w::font(size), INK).size().x;
                // Put the actual paint column just below one line, but the
                // old 66-point allowance just above it.
                let viewport = Rect::from_min_size(pos2(30.0, 40.0), vec2(natural + 70.0 * scale, 300.0));
                let min = (29.0_f32 * scale).max(paint::MIN_HIT_TARGET_PX);
                let row = Choice {
                    id: Id::unique("w52-long-facet-label"),
                    label: label.into(),
                    checked: false,
                    action: Some(LibraryAction::ToggleCategory(2)),
                };
                let h = checkbox_height(ui.painter(), viewport, min, scale, &row);
                let layout = FacetCheckboxLayout::new(viewport, viewport.top(), h, scale);
                let painted = ui.painter().layout(label.into(), w::font(size), INK, layout.label.width()).size().y;
                let old = row_text_height(ui.painter(), viewport.width() - 66.0 * scale, label, size, 6.0 * scale);
                matrix.push((painted, old, h, layout));
            }
        });
        textures.finish(&mut out);
        assert!(matrix.len() >= 4);
        for (painted, old, h, layout) in matrix {
            assert!(painted > old, "fixture must overflow the original one-line measurement");
            assert!(painted < h && layout.row.contains_rect(layout.label));
        }
    }

    #[test]
    fn w52_compat_disclosure_names_both_deck_ratings_without_changing_independent_filters() {
        let mut m = model(LibraryTab::AllGames, "");
        m.steamos_filter = SteamOsFilter::CompatibleOrUntested;
        m.deck_filter = DeckFilter::PlayableOrVerified;
        m.gap16_facets.categories.push(2);
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let draft = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(pending_facet_count(&draft, m.sort_mode), 3);
        let [verified, playable_or_verified] = deck_filter_options(draft.deck_filter);
        assert!(!verified.checked && playable_or_verified.checked);
        assert!(playable_or_verified.label.contains(t!("Deck Playable")));
        assert!(playable_or_verified.label.contains(t!("Verified")));
        drawer.stage_filter(playable_or_verified.action.unwrap());
        let draft = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(draft.deck_filter, DeckFilter::Any);
        assert_eq!(draft.steamos_filter, SteamOsFilter::CompatibleOrUntested);
        assert_eq!(draft.gap16_facets.categories, vec![2]);
        assert_eq!(pending_facet_count(&draft, m.sort_mode), 2);
        for (from, checked) in [
            (DeckFilter::Any, [false, false]),
            (DeckFilter::Verified, [true, false]),
            (DeckFilter::PlayableOrVerified, [false, true]),
        ] {
            assert_eq!(deck_filter_options(from).map(|row| row.checked), checked);
            for row in deck_filter_options(from) {
                let mut exact = FilterDraft::from_model(&m);
                exact.deck_filter = from;
                let action = row.action.unwrap();
                let LibraryAction::ToggleDeckFilter(mode) = action else {
                    panic!("only real Deck rating controls may be exposed");
                };
                exact.stage(LibraryAction::ToggleDeckFilter(mode));
                assert_eq!(exact.deck_filter, if from == mode { DeckFilter::Any } else { mode });
                assert_eq!(exact.steamos_filter, m.steamos_filter);
                assert_eq!(exact.gap16_facets.categories, vec![2]);
            }
        }
        assert_eq!(m.deck_filter, DeckFilter::PlayableOrVerified);
    }

    #[test]
    fn w52_compat_disclosure_keeps_long_summary_inside_the_measured_button() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut checked = 0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let title = "Use Steam Deck compatibility filters";
            let detail = "Steam Deck ratings may not apply to your device.\nDeck Playable + Verified";
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let viewport = Rect::from_min_size(pos2(30.0, 40.0), vec2(108.0, 360.0));
                let p = ui.painter();
                let (row, heading, body) = deck_disclosure_rows(p, viewport, 40.0, 44.0, scale,
                    title, detail);
                assert!(row.contains_rect(heading) && row.contains_rect(body));
                assert_eq!(heading.bottom(), body.top());
                let height = p.layout(detail.into(), w::font(13.0 * scale), INK,
                    body.width()).size().y;
                assert!(height < body.height());
                assert!(height > p.layout_no_wrap("Deck Playable + Verified".into(),
                    w::font(13.0 * scale), INK).size().y);
                checked += 1;
            }
        });
        textures.finish(&mut out);
        assert!(checked >= 4);
    }

    #[test]
    fn w52_played_facet_exposes_a_checkable_and_removable_value() {
        let m = model(LibraryTab::AllGames, "");
        let mut selection = FilterValues::from_model(&m, None);
        for played in [true, false] {
            let id = Id::unique(("gap16-played", played));
            let row = choices(Group::Status, &m, &selection).into_iter().find(|row| row.id == id).unwrap();
            assert_eq!(checkbox_role(&row), egui::Role::CheckBox);
            assert!(!row.checked && selection.stage(row.action.unwrap()));
            let row = choices(Group::Status, &m, &selection).into_iter().find(|row| row.id == id).unwrap();
            assert_eq!(checkbox_role(&row), egui::Role::CheckBox);
            assert!(row.checked && selection.stage(row.action.unwrap()));
            assert_eq!(selection.played, None);
        }
    }

    #[test]
    fn w52_m24p_filter_language_labels_change_without_changing_filter_identity_or_back() {
        let mut m=model(LibraryTab::AllGames,"");
        let long="Հայերեն العربية हिन्दी ქართული ".repeat(8);
        m.gap16_languages=vec!["turkmen".into(),"UKRAINIAN".into(),"  ukrainian ".into(),
            "schinese".into(),"Simplified Chinese".into(),"foo_bar".into(),"foo bar".into(),
            long.clone(),"uyghur".into()];
        let mut selection=FilterValues::from_model(&m,None);
        let id=Id::unique(("gap16-language","ukrainian"));
        let chinese=language_names::choices(&m,&selection,i18n::Lang::SimplifiedChinese);
        let english=language_names::choices(&m,&selection,i18n::Lang::English);
        let lookup=|rows:&[Choice],key|rows.iter().find(|row|row.id==key).cloned().unwrap();
        assert_eq!(chinese.len(),english.len());
        let identities = |rows: &[Choice]| rows.iter().map(|row| row.id)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(identities(&chinese), identities(&english));
        assert_ne!(chinese.iter().map(|row| row.id).collect::<Vec<_>>(),
            english.iter().map(|row| row.id).collect::<Vec<_>>());
        assert_eq!(lookup(&chinese,id).label,"乌克兰语");
        assert_eq!(lookup(&english,id).label,"Ukrainian");
        let choice=lookup(&chinese,id);
        assert_eq!(choice.action,Some(LibraryAction::SetFacetLanguage(Some("ukrainian".into()))));
        // Known aliases still merge; distinct unknown keys retain their action
        // and now get a visible cue when their ordinary captions collide.
        assert_eq!(chinese.iter().filter(|row| row.label == "简体中文").count(), 1);
        assert_eq!(lookup(&chinese, Id::unique(("gap16-language", "schinese"))).action,
            Some(LibraryAction::SetFacetLanguage(Some("schinese".into()))));
        let keys=[Id::unique(("gap16-language","foo bar")),Id::unique(("gap16-language","foo_bar"))];
        assert_eq!(lookup(&chinese,keys[0]).label,r"Foo bar [foo\u{20}bar]");
        assert_eq!(lookup(&chinese,keys[1]).label,"Foo bar [foo_bar]");
        assert_ne!(lookup(&chinese,keys[0]).action,lookup(&chinese,keys[1]).action);
        let mut drawer=LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        drawer.draft_for_live(&m,None).unwrap();
        drawer.stage_filter(choice.action.unwrap());
        let draft=drawer.draft_for_live(&m,None).unwrap();
        assert_eq!(draft.gap16_facets.language.as_deref(),Some("ukrainian"));
        let filter=filter_for_draft(&draft,m.sort_mode);
        assert!(filter.extra.catalog_matches(&[],&["ukrainian".into()]));
        assert!(!filter.extra.catalog_matches(&[],&["乌克兰语".into()]));
        assert!(!filter.extra.catalog_matches(&[],&[]));
        selection.language=draft.gap16_facets.language.clone();

        // Repaint after locale and inventory order change; B returns to the
        // same Language group and preserves the staged raw selected value.
        m.gap16_languages.reverse();
        let french_rows=language_names::choices(&m,&selection,i18n::Lang::French);
        let selected=lookup(&french_rows,id);
        assert_eq!(selected.label,"Ukrainien");
        assert!(selected.checked);
        assert_eq!(selected.action,Some(LibraryAction::SetFacetLanguage(None)));
        drawer.gap16.edit=Some(Group::Language);
        drawer.focus.current=Some(id);
        assert!(!drawer.handle_press(Press::B,2.0));
        assert_eq!(drawer.focus.current,Some(Group::Language.id()));
        assert_eq!(drawer.draft_for_live(&m,None),Some(draft.clone()));
        // Refresh may remove the original row, but the selected facet stays removable.
        m.gap16_languages.retain(|raw|!raw.trim().eq_ignore_ascii_case("ukrainian"));
        let refreshed=language_names::choices(&m,&selection,i18n::Lang::Russian);
        assert_eq!(lookup(&refreshed,id).label,"Украинский");
        assert!(lookup(&refreshed,id).checked);
        drawer.stage_filter(lookup(&refreshed,id).action.unwrap());
        assert!(drawer.draft_for_live(&m,None).unwrap().gap16_facets.language.is_none());
        let long_id=Id::unique(("gap16-language",long.trim().to_ascii_lowercase()));
        let row=lookup(&refreshed,long_id);
        assert_eq!(row.label,long.trim());
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out=ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0,1.25,1.5] {
                let viewport=Rect::from_min_size(pos2(30.0,40.0),vec2(220.0,600.0));
                let h=checkbox_height(ui.painter(),viewport,29.0*scale,scale,&row);
                let layout=FacetCheckboxLayout::new(viewport,viewport.top(),h,scale);
                let galley=ui.painter().layout(row.label.clone(),w::font(14.0*scale),INK,layout.label.width());
                assert!(galley.size().y<h && layout.row.contains_rect(layout.label));
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m25j_live_language_reorder_retires_old_press_and_restores_the_raw_choice() {
        use i18n::Lang::{English, French, SimplifiedChinese};
        let mut m = model(LibraryTab::AllGames, "");
        let rtl = "\u{0644}\u{063a}\u{0629} \u{0645}\u{062d}\u{0644}\u{064a}\u{0629} ".repeat(9);
        m.gap16_languages = ["german", "english", "french", "zh-cn", "schinese", "custom_lang", "custom lang"]
            .map(str::to_owned).to_vec();
        m.gap16_languages.push(rtl.clone());
        let id = |key: &str| Id::unique(("gap16-language", key));
        let all = Id::unique("gap16-all-languages");
        let selection = FilterValues::from_model(&m, None);
        for lang in [English, French, SimplifiedChinese] {
            let rows = language_names::choices(&m, &selection, lang);
            assert_eq!(rows[0].id, all);
            assert!(rows[1..].windows(2).all(|pair|
                pair[0].label.to_lowercase() <= pair[1].label.to_lowercase()));
            let unknown = rows.iter().find(|row| row.id == id(rtl.trim())).unwrap();
            assert_eq!(unknown.label, rtl.trim());
            assert_eq!(unknown.action, Some(LibraryAction::SetFacetLanguage(Some(rtl.trim().into()))));
            let merged_sc: Vec<_> = rows.iter().filter(|row|
                row.id == id("zh-cn") || row.id == id("schinese")).collect();
            assert_eq!(merged_sc.len(), 1);
            assert_eq!(merged_sc[0].id, id("schinese"));
            let disambiguated: Vec<_> = rows.iter().filter(|row|
                row.id == id("custom lang") || row.id == id("custom_lang")).collect();
            assert_eq!(disambiguated[0].id, id("custom lang"));
            assert_eq!(disambiguated[1].id, id("custom_lang"));
            assert_eq!(disambiguated[0].label, r"Custom lang [custom\u{20}lang]");
            assert_eq!(disambiguated[1].label, "Custom lang [custom_lang]");
        }

        // Drive the actual centered drawer at narrow width and 150%.
        // A stale press from the old captions cannot clear the selected English key.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(440.0, 510.0));
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let mut now = 1.0;
        let mut frame = |drawer: &mut LibraryFilterDrawerState, lang| {
            now += 0.1;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
            }, |ui| {
                assert_eq!(draw_centered_live_for_language(drawer, ui, screen, 1.5, &m, lang),
                    (None, false));
            });
            textures.finish(&mut out);
        };
        frame(&mut drawer, English);
        drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("english".into())));
        drawer.focus.current = Some(Group::Language.id());
        for _ in 0..4 {
            drawer.scroll.pos = drawer.scroll.target;
            frame(&mut drawer, English);
        }
        assert!(drawer.gap16.live_input.painted.contains_key(&Group::Language.id()));
        assert!(!drawer.handle_press(Press::A, 1.6));
        frame(&mut drawer, English);
        assert_eq!(drawer.gap16.edit, Some(Group::Language));
        assert_eq!(drawer.focus.current, Some(id("english")));
        for _ in 0..4 {
            drawer.scroll.pos = drawer.scroll.target;
            frame(&mut drawer, English);
        }
        assert!(drawer.gap16.live_input.painted.contains_key(&id("english")));

        assert!(!drawer.handle_press(Press::A, 2.1));
        frame(&mut drawer, French);
        assert_eq!(drawer.focus.current, Some(id("english")));
        assert_eq!(drawer.draft_for_live(&m, None).unwrap().gap16_facets.language.as_deref(),
            Some("english"));
        for _ in 0..4 {
            drawer.scroll.pos = drawer.scroll.target;
            frame(&mut drawer, French);
        }
        assert!(drawer.gap16.live_input.painted.contains_key(&id("english")));
        assert!(!drawer.handle_press(Press::Move(Dir::Up), 2.6));
        frame(&mut drawer, French);
        assert_eq!(drawer.focus.current, Some(id("german")), "fresh direction uses translated order");
        assert!(!drawer.handle_press(Press::B, 2.7));
        assert_eq!(drawer.focus.current, Some(Group::Language.id()));
        for _ in 0..4 {
            drawer.scroll.pos = drawer.scroll.target;
            frame(&mut drawer, SimplifiedChinese);
        }
        assert!(!drawer.handle_press(Press::A, 3.1));
        frame(&mut drawer, SimplifiedChinese);
        assert_eq!(drawer.focus.current, Some(id("german")), "reopening restores the raw anchor");
        assert_eq!(drawer.draft_for_live(&m, None).unwrap().gap16_facets.language.as_deref(),
            Some("english"));
    }

    #[test]
    fn m30g_language_collision_captions_keep_distinct_favorites_matches_at_narrow_scale() {
        use i18n::Lang::{English, SimplifiedChinese};
        let mut m = model(LibraryTab::Favorites, "");
        m.gap16_languages = [
            "custom_lang", "custom__lang", "All languages",
            "french", "fr", "\u{202e}blocked", "\u{2066}blocked",
            r"Blocked [\u{202e}blocked]",
        ].map(str::to_owned).to_vec();
        let id = |key: &str| Id::unique(("gap16-language", key));
        let should_match = ["custom_lang".to_owned()];
        let other = ["custom__lang".to_owned()];
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let selection = FilterValues::from_model(&m, None);
        let initial = language_names::choices(&m, &selection, English);
        assert_eq!(initial[0].label, "All languages");
        let action = initial.iter().find(|row| row.id == id("custom_lang"))
            .unwrap().action.clone().unwrap();
        assert!(!drawer.draft_for_live(&m, None).unwrap().gap16_facets.language.is_some());
        drawer.stage_filter(action);
        drawer.focus.current = Some(id("custom_lang"));
        let draft = drawer.draft_for_live(&m, None).unwrap();
        let filter = filter_for_draft(&draft, m.sort_mode);
        assert!(filter.extra.catalog_matches(&[], &should_match));
        assert!(!filter.extra.catalog_matches(&[], &other));
        assert!(!filter.extra.catalog_matches(&[], &[]));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(220.0, 400.0));
        m.gap16_languages.reverse();
        for (frame, lang) in [English, SimplifiedChinese].into_iter().enumerate() {
            let mut selection = FilterValues::from_model(&m, None);
            selection.language = draft.gap16_facets.language.clone();
            let choices = language_names::choices(&m, &selection, lang);
            let lookup = |key| choices.iter().find(|row| row.id == id(key)).unwrap();
            let first = lookup("custom_lang");
            let second = lookup("custom__lang");
            assert_eq!(first.label, "Custom lang [custom_lang]");
            assert_eq!(second.label, "Custom lang [custom__lang]");
            assert!(first.checked && !second.checked);
            assert_eq!(first.action, Some(LibraryAction::SetFacetLanguage(None)));
            assert_eq!(second.action,
                Some(LibraryAction::SetFacetLanguage(Some("custom__lang".into()))));
            assert_eq!(choices.iter().filter(|row| row.id == id("french")).count(), 1);
            assert_eq!(lookup("french").label, i18n::library_language_name(lang, "french").into_owned());
            let unsafe_keys = [lookup("\u{202e}blocked"), lookup("\u{2066}blocked")];
            assert_eq!(unsafe_keys[0].label, r"Blocked [\u{202e}blocked] [\u{202e}blocked]");
            assert_ne!(unsafe_keys[0].label, unsafe_keys[1].label);
            assert!(unsafe_keys.iter().all(|row| row.label.is_ascii()));
            assert!(choices.iter().map(|row| row.label.to_lowercase())
                .collect::<std::collections::HashSet<_>>().len() == choices.len());

            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(frame as f64 + 1.0),
                focused: true, ..Default::default()
            }, |ui| {
                let p = ui.painter();
                let scale = 1.5;
                let mut y = 20.0;
                for row in [first, second] {
                    let h = checkbox_height(p, screen, 29.0 * scale, scale, row);
                    let layout = FacetCheckboxLayout::new(screen, y, h, scale);
                    let galley = p.layout(row.label.clone(), w::font(14.0 * scale), INK,
                        layout.label.width());
                    assert!(galley.size().y < h && screen.contains_rect(layout.label));
                    assert!(!draw_checkbox(&mut drawer, ui, p, screen, y, h, scale, INK, row, false));
                    y += h + 4.0;
                }
            });
            textures.finish(&mut out);
            for row in [first, second] {
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.job.text == row.label)));
            }
            assert_eq!(drawer.focus.current, Some(first.id));
        }
        drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("custom__lang".into())));
        let draft = drawer.draft_for_live(&m, None).unwrap();
        let filter = filter_for_draft(&draft, m.sort_mode);
        assert!(!filter.extra.catalog_matches(&[], &should_match));
        assert!(filter.extra.catalog_matches(&[], &other));
    }

    #[test]
    fn w40_language_receipts_keep_one_canonical_value_across_duplicate_labels() {
        let mut m = model(LibraryTab::Favorites, "");
        m.gap16_languages = vec!["English".into(), "english".into(), "  ENGLISH ".into(), "  ".into(),
            "Simplified Chinese".into(), "R".repeat(300)];
        let selection = FilterValues::from_model(&m, None);
        let rows = choices(Group::Language, &m, &selection);
        let ids: std::collections::HashSet<_> = rows.iter().map(|row| row.id).collect();
        assert_eq!(rows.len(), 4); // All + 3 distinct source values.
        assert_eq!(ids.len(), rows.len());
        assert!(ids.contains(&Id::unique(("gap16-language", "english"))));
        assert!(rows.iter().any(|row| row.label.len() == 300));
    }

    #[test]
    fn m27n_korean_and_known_aliases_merge_preserving_saved_focus_matching_sort_locale_and_clear() {
        use i18n::Lang::{English, French, SimplifiedChinese};
        let mut m = model(LibraryTab::Installed, "");
        m.gap16_languages = [
            "korean", "koreana", "KO", "  Korean ",
            "schinese", "zh-cn", "Simplified Chinese",
            "tchinese", "zh-tw",
            "spanish", "es", "latam", "es-419",
            "portuguese", "pt-pt", "brazilian", "pt-br",
            "en-us", "en-gb", "english",
            "foo_bar", "foo bar",
        ].map(str::to_owned).to_vec();
        // Old saved alias value must bind to the single canonical Korean row.
        m.gap16_facets.language = Some("korean".into());
        let id = |key: &str| Id::unique(("gap16-language", key));
        let selection = FilterValues::from_model(&m, None);

        let zh = language_names::choices(&m, &selection, SimplifiedChinese);
        assert_eq!(zh.iter().filter(|r| r.label == "韩语").count(), 1);
        assert_eq!(zh.iter().filter(|r| r.label == "简体中文").count(), 1);
        assert_eq!(zh.iter().filter(|r| r.label == "繁体中文").count(), 1);
        assert_eq!(zh.iter().filter(|r| r.label == "西班牙语（西班牙）").count(), 1);
        assert_eq!(zh.iter().filter(|r| r.label == "西班牙语（拉丁美洲）").count(), 1);
        assert_eq!(zh.iter().filter(|r| r.label == "葡萄牙语（葡萄牙）").count(), 1);
        assert_eq!(zh.iter().filter(|r| r.label == "葡萄牙语（巴西）").count(), 1);
        // Regional and unknown variants with same or similar captions stay separate.
        for distinct in ["schinese", "tchinese", "spanish", "latam", "portuguese", "brazilian",
            "english", "en-us", "en-gb", "foo bar", "foo_bar"] {
            assert!(zh.iter().any(|r| r.id == id(distinct)), "missing distinct key {distinct}");
        }
        let ko_row = zh.iter().find(|r| r.id == id("koreana")).unwrap();
        assert_eq!(ko_row.label, "韩语");
        assert!(ko_row.checked);
        assert_eq!(ko_row.action, Some(LibraryAction::SetFacetLanguage(None)));

        // Real grid predicate matches all Korean aliases for both the old saved
        // value and the canonicalized value, without leaking to other languages.
        let catalog = [
            (1, vec!["koreana".to_owned()]),
            (2, vec!["korean".to_owned()]),
            (3, vec!["ko".to_owned()]),
            (4, vec!["japanese".to_owned()]),
            (5, vec!["韩语".to_owned()]),
        ];
        let matched = |draft: &FilterDraft| {
            let filter = filter_for_draft(draft, m.sort_mode);
            catalog.iter().filter(|(_, langs)| filter.extra.catalog_matches(&[], langs))
                .map(|(app, _)| *app).collect::<Vec<_>>()
        };
        assert_eq!(matched(&FilterDraft::from_model(&m)), [1, 2, 3]);

        // Drive the real centered drawer at 150% on Installed: open Language
        // group with old saved "korean", switch UI language, add a new item,
        // verify focus identity survives, then toggle to clear and re-select canonical.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(440.0, 510.0));
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(m.filter_scope.unwrap());
        let mut now = 1.0;
        let mut frame = |drawer: &mut LibraryFilterDrawerState, m: &LibraryModel, lang, now: &mut f64| {
            *now += 0.1;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(*now), focused: true, ..Default::default()
            }, |ui| {
                assert_eq!(draw_centered_live_for_language(drawer, ui, screen, 1.5, m, lang),
                    (None, false));
            });
            textures.finish(&mut out);
        };
        frame(&mut drawer, &m, SimplifiedChinese, &mut now);
        drawer.focus.current = Some(Group::Language.id());
        for _ in 0..4 {
            drawer.scroll.pos = drawer.scroll.target;
            frame(&mut drawer, &m, SimplifiedChinese, &mut now);
        }
        assert!(!drawer.handle_press(Press::A, now + 0.05));
        frame(&mut drawer, &m, SimplifiedChinese, &mut now);
        assert_eq!(drawer.gap16.edit, Some(Group::Language));
        assert_eq!(drawer.focus.current, Some(id("koreana")),
            "old saved alias must focus the canonical Korean row");

        // Add a new language and switch UI language; rows re-sort and focus stays on koreana.
        m.gap16_languages.push("japanese".into());
        for lang in [English, French, SimplifiedChinese] {
            let rows = language_names::choices(&m, &selection, lang);
            assert!(rows[1..].windows(2).all(|pair|
                pair[0].label.to_lowercase() <= pair[1].label.to_lowercase()));
            assert!(rows.iter().any(|r| r.id == id("japanese")));
            for _ in 0..3 {
                drawer.scroll.pos = drawer.scroll.target;
                frame(&mut drawer, &m, lang, &mut now);
            }
            assert_eq!(drawer.focus.current, Some(id("koreana")));
        }

        // Toggle the focused Korean row to clear the old saved alias.
        assert!(!drawer.handle_press(Press::A, now + 0.05));
        frame(&mut drawer, &m, SimplifiedChinese, &mut now);
        let cleared = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(cleared.gap16_facets.language, None);
        assert_eq!(matched(&cleared), [1, 2, 3, 4, 5]);

        // Re-select Korean: emits canonical "koreana" regardless of raw input order.
        for _ in 0..2 {
            drawer.scroll.pos = drawer.scroll.target;
            frame(&mut drawer, &m, SimplifiedChinese, &mut now);
        }
        assert!(!drawer.handle_press(Press::A, now + 0.05));
        frame(&mut drawer, &m, SimplifiedChinese, &mut now);
        let canonical = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(canonical.gap16_facets.language.as_deref(), Some("koreana"));
        assert_eq!(matched(&canonical), [1, 2, 3]);

        // ClearFilters resets back to All languages.
        drawer.stage_filter(LibraryAction::ClearFilters);
        let reset = drawer.draft_for_live(&m, None).unwrap();
        assert_eq!(reset.gap16_facets.language, None);
        assert_eq!(matched(&reset), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn m28u_compat_tiers_unknown_tab_switch_badges_and_zero_result_reset() {
        use crate::bigpicture::screens::library_search::LibraryFacetEntry;
        use client::collections::facets::{deck_rating, steamos_rating};

        // 1. Verify all 3 SteamOS tiers + unknown/unrecognized ratings + Deck ratings.
        let catalog = [
            (1_u32, steamos_rating(2), deck_rating(3), &[2_u32][..], &["koreana"][..]),
            (2, steamos_rating(0), deck_rating(2), &[2][..], &["korean"][..]),
            (3, steamos_rating(255), deck_rating(0), &[2][..], &["ko"][..]),
            (4, steamos_rating(1), deck_rating(1), &[2][..], &["koreana"][..]),
            (5, None, deck_rating(255), &[29][..], &["english"][..]),
        ];
        let project = |draft: &FilterDraft, sort: LibrarySortMode| {
            let filter = filter_for_draft(draft, sort);
            catalog
                .iter()
                .filter_map(|&(id, steamos_compat, deck_compat, categories, langs)| {
                    let languages: Vec<String> = langs.iter().map(|s| (*s).to_owned()).collect();
                    (filter.extra.catalog_matches(categories, &languages)
                        && filter.matches(&LibraryFacetEntry {
                            deck_compat,
                            steamos_compat,
                            ..Default::default()
                        }))
                    .then_some(id)
                })
                .collect::<Vec<_>>()
        };

        let mut base_draft = FilterDraft::default();
        assert_eq!(project(&base_draft, LibrarySortMode::Recent), [1, 2, 3, 4, 5]);
        base_draft.steamos_filter = SteamOsFilter::Compatible;
        assert_eq!(project(&base_draft, LibrarySortMode::Recent), [1]);
        base_draft.steamos_filter = SteamOsFilter::CompatibleOrUntested;
        assert_eq!(project(&base_draft, LibrarySortMode::Recent), [1, 2, 3, 5]);
        base_draft.deck_filter = DeckFilter::PlayableOrVerified;
        assert_eq!(project(&base_draft, LibrarySortMode::Recent), [1, 2]);
        base_draft.deck_filter = DeckFilter::Verified;
        assert_eq!(project(&base_draft, LibrarySortMode::Recent), [1]);

        // 2. Simultaneous open filter drawer + tab switch discards draft with zero write,
        //    and committed filter counts/badges remain consistent across tabs.
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let mut now = 1.0_f64;
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            let mut m = model(LibraryTab::AllGames, "");
            m.sort_mode = LibrarySortMode::Recent;
            m.gap16_languages = vec!["koreana".into(), "english".into()];
            let mut drawer = LibraryFilterDrawerState::new(now);
            drawer.bind_scope(m.filter_scope.unwrap());

            let run_frame = |drawer: &mut LibraryFilterDrawerState, m: &LibraryModel, now: &mut f64| {
                *now += 0.1;
                let mut result = (None, false);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(*now),
                        focused: true,
                        ..Default::default()
                    },
                    |ui| {
                        result = draw_centered_live(drawer, ui, screen, scale, m);
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);
                result
            };

            assert_eq!(run_frame(&mut drawer, &m, &mut now), (None, false));
            drawer.stage_filter(LibraryAction::SetSteamOsFilter(SteamOsFilter::Compatible));
            drawer.stage_filter(LibraryAction::ToggleDeckFilter(DeckFilter::Verified));
            drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("koreana".into())));
            drawer.stage_filter(LibraryAction::ToggleCategory(29));
            let staged = drawer.draft_for_live(&m, None).unwrap();
            assert_eq!(pending_facet_count(&staged, m.sort_mode), 4);
            assert_eq!(m.active_filter_count, 0);
            assert!(project(&staged, m.sort_mode).is_empty());

            // Switching tab while drawer is open closes and discards without committing.
            let mut switched = m.clone();
            switched.active_tab = LibraryTab::Installed;
            assert_eq!(run_frame(&mut drawer, &switched, &mut now), (None, true));
            assert!(!drawer.draft_dirty());
            assert_eq!(m.active_filter_count, 0);

            // Commit the 4-facet zero-result filter and verify counts + badges across tabs.
            let mut drawer = LibraryFilterDrawerState::new(now);
            drawer.bind_scope(m.filter_scope.unwrap());
            let _ = drawer.draft_for_live(&m, None).unwrap();
            drawer.stage_filter(LibraryAction::SetSteamOsFilter(SteamOsFilter::Compatible));
            drawer.stage_filter(LibraryAction::ToggleDeckFilter(DeckFilter::Verified));
            drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("koreana".into())));
            drawer.stage_filter(LibraryAction::ToggleCategory(29));
            let (Some(LibraryAction::ApplyFilters(applied)), true) = drawer.finish_filter(true)
            else {
                panic!("expected one exact ApplyFilters transaction");
            };
            m.steamos_filter = applied.steamos_filter;
            m.deck_filter = applied.deck_filter;
            m.gap16_facets = applied.gap16_facets.clone();
            m.active_filter_count = pending_facet_count(&applied, m.sort_mode);
            assert_eq!(m.active_filter_count, 4);

            // Zero results + cleared catalog metadata: selected language stays removable
            // and tab switching preserves exact active count & badge (implicit Installed never inflates).
            m.games.clear();
            m.gap16_languages.clear();
            m.available_tags.clear();
            for tab in [
                LibraryTab::AllGames,
                LibraryTab::Installed,
                LibraryTab::GreatOnDeck,
                LibraryTab::Favorites,
            ] {
                let mut tab_model = m.clone();
                tab_model.active_tab = tab;
                let draft = FilterDraft::from_model(&tab_model);
                assert_eq!(pending_facet_count(&draft, tab_model.sort_mode), 4);
                assert_eq!(
                    applied_filter_label(&tab_model),
                    Some(t!("Filters ({n})", n = 4).to_string())
                );
                assert!(matches!(
                    EmptyClearSelection::from_model(&tab_model),
                    Some(EmptyClearSelection::Steam(_))
                ));
                if tab == LibraryTab::Installed {
                    assert_eq!(
                        scope_hint_for(tab_model.active_tab, tab_model.install_scope),
                        Some(InstallScope::InstalledLocal)
                    );
                }
            }
            let mut non_steam = m.clone();
            non_steam.active_tab = LibraryTab::NonSteam;
            non_steam.active_filter_count = 0;
            assert_eq!(applied_filter_label(&non_steam), None);

            // Selected language stays visible and checked on 0-result view.
            let lang_rows = language_names::choices(
                &m,
                &FilterValues::from_model(&m, None),
                i18n::Lang::SimplifiedChinese,
            );
            assert!(lang_rows.iter().any(|r| r.id == Id::unique(("gap16-language", "koreana"))
                && r.checked
                && r.action == Some(LibraryAction::SetFacetLanguage(None))));

            // 3. Zero-result reset: Clear + Cancel preserves committed filters;
            //    Clear + Apply resets to 0 and restores all games while preserving sort_mode.
            let mut drawer = LibraryFilterDrawerState::new(now);
            drawer.bind_scope(m.filter_scope.unwrap());
            assert_eq!(run_frame(&mut drawer, &m, &mut now), (None, false));
            drawer.stage_filter(LibraryAction::ClearFilters);
            let cleared_draft = drawer.draft_for_live(&m, None).unwrap();
            assert_eq!(pending_facet_count(&cleared_draft, m.sort_mode), 0);
            assert!(drawer.handle_press(Press::B, now + 0.05));
            assert!(!drawer.draft_dirty());
            assert_eq!(m.active_filter_count, 4);

            let mut drawer = LibraryFilterDrawerState::new(now);
            drawer.bind_scope(m.filter_scope.unwrap());
            let _ = drawer.draft_for_live(&m, None).unwrap();
            drawer.stage_filter(LibraryAction::ClearFilters);
            let (Some(LibraryAction::ApplyFilters(reset)), true) = drawer.finish_filter(true)
            else {
                panic!("expected one exact Clear+Apply transaction");
            };
            assert_eq!(pending_facet_count(&reset, m.sort_mode), 0);
            assert_eq!(project(&reset, m.sort_mode), [1, 2, 3, 4, 5]);
            assert_eq!(m.sort_mode, LibrarySortMode::Recent);
        }
    }
}

#[cfg(test)]
mod w34_steamos_status_tests {
    use super::*;

    fn steamos_status_input(
        screen: Rect,
        density: f32,
        events: Vec<egui::Event>,
    ) -> egui::RawInput {
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(density);
        input
    }

    #[test]
    fn w34_steamos_status_columns_and_ink_follow_each_radio_at_large_scales() {
        let label = "Compatible and untested games including a long translated title";
        let description = "Show the games that this compatibility category includes, including those with no test results yet.";
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 800.0));
        let mut saw_full_row = false;
        let mut saw_overflow = false;
        for scale in [1.0, 1.42, 1.5, 1.8] {
            for (width, density) in [
                (280.0, 1.0), (280.0, 1.42), (280.0, 2.0),
                (520.0, 1.0), (520.0, 1.42), (520.0, 2.0),
            ] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let viewport = Rect::from_min_size(pos2(40.0, 40.0), vec2(width, 700.0));
                for (mode, count) in SteamOsFilter::MODES.into_iter().zip([1, 2, 3]) {
                    assert_eq!(included_statuses(mode), count);
                    let mut focus = Focus::default();
                    let id = steamos_filter_id(mode);
                    let (mut row, mut activated) = (Rect::NOTHING, false);
                    let mut tap = SteamosRadioTap::default();
                    let mut radio = None;
                    let mut out = ctx.run_ui(steamos_status_input(screen, density, vec![]), |ui| {
                        let body = menu::clipped_child(ui, viewport, viewport);
                        focus.current = Some(id);
                        focus.begin_drawer(&body, None, false, |_| false, false);
                        let p = body.painter().with_clip_rect(viewport);
                        (row, activated) = draw_steamos_filter_row(&body, &p, &mut focus, &mut tap, viewport,
                            viewport.top() + 8.0, 36.0 * scale, scale, INK, mode, label, description,
                            true, false, None);
                        radio = body.ctx().read_response(id);
                        focus.end(&[id], id);
                    });
                    // Check retained paint with this frame uploaded, before frees.
                    textures.with_frame(&mut out, |_, out| {
                        assert!((ctx.pixels_per_point() - density).abs() < 0.001);
                        assert!(!activated);
                        assert!(row.height() > 60.0 * scale, "the long chosen label/description must wrap");
                        let columns = SteamosRowColumns::new(width, scale);
                        let slots = columns.icons(row, viewport);
                        assert!(columns.text_width() > 0.0);
                        assert!(row.left() + columns.text_right < slots[0].left());
                        assert!(slots[0].right() < slots[1].left() && slots[1].right() < slots[2].left());
                        assert!(slots.iter().all(|slot| row.contains_rect(*slot)));

                        // Focus/navigation and scrolling own the whole measured row.
                        // Pointer interaction and painting share the viewport clip.
                        assert!(matches!(focus.focused(), Some((bounds, Place::Page)) if bounds == row));
                        let visible = row.intersect(viewport);
                        assert!(visible.is_positive());
                        let radio = radio.expect("one visible whole-row radio");
                        assert_eq!(radio.rect, visible);
                        assert_eq!(radio.interact_rect, visible);
                        saw_full_row |= visible == row;
                        saw_overflow |= visible.bottom() < row.bottom();

                        let shapes = &out.shapes;
                        assert!(shapes.iter().any(|shape| shape.clip_rect == slots[0].intersect(visible)
                            && matches!(&shape.shape, egui::Shape::Circle(c)
                            if c.center.distance(slots[0].center()) < 0.01 && c.fill == COMPAT_STATUS_BLUE)));
                        for (index, slot) in slots.into_iter().enumerate().skip(1) {
                            let expected = status_ink(index < count, true, INK);
                            assert!(shapes.iter().any(|shape| shape.clip_rect == slot.intersect(visible)
                                && matches!(&shape.shape, egui::Shape::LineSegment { points, stroke }
                                if stroke.color == expected && points.iter().all(|point| slot.contains(*point)))),
                                "the focused question/slash mark stays in its own visible slot");
                        }
                        let texts: Vec<_> = shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                            if t.galley.job.text == label || t.galley.job.text == description)).collect();
                        assert_eq!(texts.len(), 2, "both long strings are actually painted");
                        assert!(texts.iter().all(|shape| visible.contains_rect(shape.clip_rect)
                            && shape.clip_rect.right() <= row.left() + columns.text_right + 0.01));
                    });
                }
            }
        }
        assert!(saw_full_row && saw_overflow, "the matrix must exercise both geometry contracts");
        assert_ne!(status_ink(false, true, INK), status_ink(true, true, INK));
        assert_ne!(status_ink(false, false, INK), status_ink(true, false, INK));
    }

    #[test]
    fn w52_oversize_steamos_row_keeps_its_marks_in_the_revealed_hit_band() {
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let viewport = Rect::from_min_size(pos2(40.0, 70.0), vec2(260.0 * scale, 85.0));
            let row = Rect::from_min_size(viewport.min, vec2(viewport.width(), 250.0));
            let cols = SteamosRowColumns::new(row.width(), scale);
            let leading = FilterControlPaint::leading_rect(row, viewport);
            assert!(FilterControlPaint::visible(row, viewport).is_some());
            assert!(!viewport.contains(row.center()));
            let radio = cols.indicator(row, viewport);
            assert!(leading.contains_rect(Rect::from_center_size(radio, egui::Vec2::splat(16.0 * cols.unit))));
            assert_eq!(radio.x, row.left() + 24.0 * cols.unit);
            assert_eq!(cols.text_left, 48.0 * cols.unit);
            assert!(cols.icons(row, viewport).iter().all(|r| leading.contains_rect(*r)));

            let tail_only = row.translate(vec2(0.0, -row.height() + viewport.height()));
            assert!(FilterControlPaint::visible(tail_only, viewport).is_none());
        }
    }

    #[test]
    fn w34_steamos_radio_scroll_reveals_full_focus_and_only_hits_visible_pixels() {
        let mode = SteamOsFilter::CompatibleOrUntested;
        let id = steamos_filter_id(mode);
        let viewport = Rect::from_min_size(pos2(50.0, 50.0), vec2(280.0, 300.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 750.0));
        for (scale, density) in [(1.0, 1.0), (1.42, 1.42), (1.5, 2.0), (1.8, 1.0)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let min_hit = paint::MIN_HIT_TARGET_PX;
            let mut tap = SteamosRadioTap::default();
            let mut frame = |focus: &mut Focus, y, press, events| {
                let (mut row, mut activated) = (Rect::NOTHING, false);
                let mut response = None;
                let mut out = ctx.run_ui(steamos_status_input(screen, density, events), |ui| {
                    let body = menu::clipped_child(ui, viewport, viewport);
                    focus.current = Some(id);
                    focus.begin_drawer(&body, None, press, |_| false, false);
                    let p = body.painter().with_clip_rect(viewport);
                    // Force a tall row to cover both sides of the real hit threshold.
                    (row, activated) = draw_steamos_filter_row(&body, &p, focus, &mut tap, viewport, y,
                        3.0 * min_hit, scale, INK, mode, "Compatible and untested",
                        "", false, false, None);
                    // end_pass swaps this/prev pass. A lookup after run_ui
                    // can return the previous row, even though this pass has
                    // already registered the new visible rectangle.
                    response = body.ctx().read_response(id);
                    focus.end(&[id], id);
                });
                textures.finish(&mut out);
                (row, activated, response)
            };
            let pointer_event = |at, pressed| vec![egui::Event::PointerMoved(at),
                egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE }];

            let (too_short, activated, _) = frame(&mut focus, viewport.bottom() - min_hit / 2.0, true, vec![]);
            assert!(too_short.intersect(viewport).is_positive() && !actionable(too_short, viewport));
            assert!(!activated, "controller A on a clipped sliver must not select");

            let y = viewport.bottom() - min_hit - 2.0;
            let (partial, initial, response) = frame(&mut focus, y, false, vec![]);
            assert!(!initial && actionable(partial, viewport) && !viewport.contains_rect(partial));
            let response = response.expect("only the visible part is interactive");
            assert_eq!(response.interact_rect, partial.intersect(viewport));
            let invisible = pos2(partial.center().x, partial.bottom() - 2.0);
            assert!(partial.contains(invisible) && !viewport.contains(invisible));
            for pressed in [true, false] {
                assert!(!frame(&mut focus, y, false, pointer_event(invisible, pressed)).1);
            }
            assert!(matches!(focus.focused(), Some((bounds, Place::Page)) if bounds == partial));
            let mut scroll = Scroller::default();
            scroll.follow_drawer(&focus, viewport, false);
            assert!(scroll.target > 0.0, "follow must use the complete row, not the cropped hit");
            let revealed_y = y - scroll.target;
            let (revealed, initial, response) = frame(&mut focus, revealed_y, false, vec![]);
            assert!(!initial && viewport.contains_rect(revealed));
            assert_eq!(response.unwrap().interact_rect, revealed);
            let icon = SteamosRowColumns::new(revealed.width(), scale).icons(revealed, viewport)[1].center();
            assert!(revealed.contains(icon));
            assert!(!frame(&mut focus, revealed_y, false, pointer_event(icon, true)).1);
            assert!(frame(&mut focus, revealed_y, false, pointer_event(icon, false)).1);
            assert!(!frame(&mut focus, revealed_y, false, vec![]).1);

            let shifted_y = icon.y + 8.0;
            // Press a visible pixel; the same row slides beneath it before
            // release. egui still owns the earlier click, but the row must not.
            assert!(!frame(&mut focus, revealed_y, false, pointer_event(icon, true)).1);
            let (shifted, activated, response) =
                frame(&mut focus, shifted_y, false, pointer_event(icon, false));
            assert!(actionable(shifted, viewport) && !shifted.contains(icon));
            let response = response.unwrap();
            assert_eq!(response.interact_rect, shifted.intersect(viewport));
            assert!(response.clicked_by(egui::PointerButton::Primary), "exercise actual stale egui click");
            assert!(!activated, "release outside the current visible radio must not select");

            // Conversely a press acquired through old geometry cannot be
            // repaired by the row moving under it on the release pass.
            assert!(!frame(&mut focus, revealed_y, false, vec![]).1);
            assert!(!frame(&mut focus, shifted_y, false, pointer_event(icon, true)).1);
            let (_, activated, response) =
                frame(&mut focus, revealed_y, false, pointer_event(icon, false));
            assert!(response.unwrap().clicked_by(egui::PointerButton::Primary));
            assert!(!activated, "a press outside the visible radio cannot arm it");
            assert!(frame(&mut focus, revealed_y, true, vec![]).1, "controller A still selects the revealed row");
        }
    }

    #[test]
    fn w34_steamos_status_marks_share_one_radio_and_do_not_bypass_touch_gate() {
        let mode = SteamOsFilter::CompatibleOrUntested;
        let id = steamos_filter_id(mode);
        let viewport = Rect::from_min_size(pos2(50.0,50.0),vec2(440.0,400.0));
        let screen = Rect::from_min_size(Pos2::ZERO,vec2(600.0,500.0));
        for (chosen,blocked,expected) in [(false,false,1_usize),(false,true,0),(true,false,0)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut row = Rect::NOTHING;
            let mut tap = SteamosRadioTap::default();
            let mut run = |events| {
                let mut activated = false;
                let mut response = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                    ..Default::default() }, |ui| {
                    focus.begin_drawer(ui,None,false,|_| false,false);
                    let p = ui.painter().with_clip_rect(viewport);
                    let (r,a) = draw_steamos_filter_row(ui,&p,&mut focus,&mut tap,viewport,
                        viewport.top()+5.0,36.0,1.0,INK,mode,"Compatible and untested",
                        "Show compatible and untested games.",chosen,blocked,None);
                    row = r;
                    activated = a;
                    response = ui.ctx().read_response(id);
                    focus.end(&[id],id);
                });
                textures.finish(&mut out);
                (row,activated,response)
            };
            let (r, initial, response) = run(vec![]);
            assert!(!initial);
            let pointer = SteamosRowColumns::new(r.width(),1.0).icons(r, viewport)[1].center();
            let mut count = 0;
            for pressed in [true,false] {
                let (_, activated, _) = run(vec![egui::Event::PointerMoved(pointer),
                    egui::Event::PointerButton { pos:pointer, button:egui::PointerButton::Primary,
                        pressed, modifiers:egui::Modifiers::NONE }]);
                count += if activated { 1 } else { 0 };
            }
            assert_eq!(count, expected, "status marks cannot create a second activation or commit while blocked");
            // The actual one-row response includes the painted slots; the
            // separate Apply/Cancel buttons are still owned by the sheet.
            assert_eq!(response.unwrap().rect,r);
        }
    }
}

#[cfg(test)]
mod w16_anchor_tests {
    use super::*;

    #[test]
    fn w52_filter_disappeared_choice_recovers_prior_key_not_new_ordinal() {
        let mut navigation = Navigation::default();
        let group = Group::Genre;
        let row = |name: &str, enabled: bool| Choice {
            id: drawer_tag_id(name), label: name.to_owned(), checked: false,
            action: enabled.then(|| LibraryAction::ToggleTag(Some(name.to_owned()))),
        };
        let prior = vec![row("冒険", true), row("旧组", true), row("全角Ａ", true), row("Русский", true)];
        let wanted = prior[1].id;
        let old_next = prior[2].id;
        navigation.anchors[group as usize] = Some(wanted);
        navigation.remember_choices(&[(group, prior)]);
        let reordered = vec![row("Русский", true), row("全角Ａ", true), row("新组", true), row("冒険", true)];
        assert_eq!(navigation.observed_neighbor(group, wanted, &reordered), Some(old_next));
        assert_eq!(navigation.choice_anchor(group, &reordered), Some(old_next));
        let disabled_next = vec![row("全角Ａ", false), row("新组", true), row("冒険", true)];
        assert_eq!(navigation.observed_neighbor(group, wanted, &disabled_next), Some(drawer_tag_id("冒険")));
        assert_eq!(navigation.observed_neighbor(group, wanted, &[row("新组", true)]), None);
        assert_eq!(navigation.observed_neighbor(group, wanted, &[]), None);
    }

    #[test]
    fn w16_filter_anchor_is_keyed_not_ordinal_and_reflow_retains_baseline() {
        let mut navigation = Navigation::default();
        let stable = Id::unique("w16-facet-stable");
        let first = Id::unique("w16-facet-first");
        let row = |id, selected| Choice {
            id,
            label: "synthetic".into(),
            checked: selected,
            action: Some(LibraryAction::SetPlayed(Some(selected))),
        };
        navigation.anchors[Group::Language as usize] = Some(stable);
        assert_eq!(navigation.choice_anchor(Group::Language, &[row(first, true), row(stable, false)]), Some(stable));
        assert_eq!(navigation.choice_anchor(Group::Language, &[row(first, true)]), Some(first));
        assert_eq!(navigation.anchor_shift(Some((stable, 130.0))), 0.0);
        assert_eq!(navigation.anchor_shift(Some((stable, 171.0))), 41.0);
        assert_eq!(navigation.anchor_shift(Some((first, 450.0))), 0.0);
        assert_eq!(navigation.anchor_shift(None), 0.0);
    }
}

#[cfg(test)]
mod m29l_library_facets_tests {
    use super::*;

    fn empty_tab_model(tab: LibraryTab) -> LibraryModel {
        LibraryModel {
            filter_scope: Some(FilterScope { owner: 53, visit: 1, epoch: 1 }),
            ready_only: false,
            shortcut_view: ShortcutView::default(),
            shortcut_revision: 0,
            import_scope: None,
            active_tab: tab,
            counts: Default::default(),
            sort_mode: LibrarySortMode::Title,
            explicit_search_sort: None,
            active_filter_count: 0,
            search_open: false,
            search_query: String::new(),
            deck_filter: DeckFilter::Any,
            steamos_filter: SteamOsFilter::All,
            controller_full_only: false,
            install_scope: InstallScope::All,
            selected_tags: Default::default(),
            gap16_facets: Default::default(),
            gap16_languages: Vec::new(),
            available_tags: Vec::new(),
            drilled_collection: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            typed_members: Default::default(),
            games: Vec::new(),
            collections: Vec::new(),
            shortcuts: Vec::new(),
            can_manage_local_collections: false,
            remote_play_notice: None,
            loading_library: false,
            offline_library_empty: false,
        }
    }

    #[test]
    fn m29l_installed_and_steamos_drawer_choices_preserve_and_clear_unavailable_facets() {
        // Invalid/duplicate source entries must not consume the real drawer
        // budget. Supply one more distinct genre than the budget, and compare
        // every displayed row to the exact valid prefix, not a fixed ordinal.
        let mut valid_tags = vec!["Action".to_owned()];
        valid_tags.extend((1..=MAX_VISIBLE_DRAWER_TAGS).map(|i| format!("Genre-{i:02}")));
        let mut raw_tags = vec![String::new(), "   ".into(), "Action".into(), "action".into()];
        raw_tags.extend(valid_tags.iter().skip(1).cloned());
        let expected: Vec<_> = valid_tags.iter().take(MAX_VISIBLE_DRAWER_TAGS)
            .map(|tag| (tag.as_str(), false)).collect();
        let no_genres = GenreTags::default();
        let chosen = effective_genre_choices(&raw_tags, &no_genres);
        assert_eq!(chosen.len(), MAX_VISIBLE_DRAWER_TAGS);
        assert_eq!(chosen, expected);
        let overflow = valid_tags.last().expect("one valid genre beyond the cap");
        assert!(!chosen.iter().any(|(tag, _)| *tag == overflow.as_str()));

        // Initial unknown / drive swap on Installed & SteamOS Compatible:
        // active but currently unavailable genre & language stay checked and removable,
        // and disappear once removed.
        for tab in [LibraryTab::Installed, LibraryTab::GreatOnDeck] {
            let mut m = empty_tab_model(tab);
            if tab == LibraryTab::GreatOnDeck {
                m.steamos_filter = SteamOsFilter::Compatible;
            }
            m.available_tags.clone_from(&raw_tags);
            let capped = choices(Group::Genre, &m, &FilterValues::from_model(&m, None));
            assert_eq!(capped.len(), MAX_VISIBLE_DRAWER_TAGS + 1, "All is not a catalog slot");
            let tail = expected.last().expect("nonempty drawer budget").0;
            let row = capped.last().expect("last visible genre");
            assert_eq!((&*row.label, row.id, row.checked), (tail, drawer_tag_id(tail), false));
            assert_eq!(row.action, Some(LibraryAction::ToggleTag(Some(tail.to_owned()))));

            m.selected_tags = overflow.as_str().into();
            let retained = choices(Group::Genre, &m, &FilterValues::from_model(&m, None));
            assert_eq!(retained.len(), capped.len());
            let row = retained.last().expect("retained genre outside the visible prefix");
            assert_eq!((&*row.label, row.id, row.checked),
                (overflow.as_str(), drawer_tag_id(overflow), true));
            assert_eq!(row.action, Some(LibraryAction::ToggleTag(Some(overflow.clone()))));
            assert!(!retained.iter().any(|row| row.id == drawer_tag_id(tail)));

            m.available_tags = vec!["Sports".into()];
            m.gap16_languages = vec!["thai".into()];
            m.selected_tags = "Racing".into();
            m.gap16_facets.language = Some("japanese".into());

            let active = FilterValues::from_model(&m, None);
            let genres = choices(Group::Genre, &m, &active);
            assert_eq!(genres.len(), 3, "All + Sports + retained unavailable Racing");
            assert!(genres.iter().any(|r| r.label == "Sports" && !r.checked));
            assert!(genres.iter().any(|r| r.label == "Racing" && r.checked
                && r.action == Some(LibraryAction::ToggleTag(Some("Racing".into())))));

            let langs = choices(Group::Language, &m, &active);
            assert_eq!(langs.len(), 3, "All languages + thai + retained unavailable japanese");
            assert!(langs.iter().any(|r| r.checked
                && r.action == Some(LibraryAction::SetFacetLanguage(None))));

            // Initial unknown: empty available_tags / gap16_languages still retains active choices.
            m.available_tags.clear();
            m.gap16_languages.clear();
            let unk_genres = choices(Group::Genre, &m, &active);
            assert_eq!(unk_genres.len(), 2);
            assert!(unk_genres[1].checked && unk_genres[1].action == Some(LibraryAction::ToggleTag(Some("Racing".into()))));
            let unk_langs = choices(Group::Language, &m, &active);
            assert_eq!(unk_langs.len(), 2);
            assert!(unk_langs[1].checked && unk_langs[1].action == Some(LibraryAction::SetFacetLanguage(None)));

            // Execute the real removable rows, keeping the other active facet
            // and SteamOS mode intact until the one exact Apply transaction.
            let mut drawer = LibraryFilterDrawerState::new(1.0);
            drawer.bind_scope(m.filter_scope.expect("same live drawer scope"));
            assert!(drawer.draft_for_live(&m, None).is_some());
            drawer.stage_filter(unk_genres[1].action.clone().expect("clear unavailable genre"));
            let genre_cleared = drawer.draft_for_live(&m, None).expect("live draft");
            assert!(genre_cleared.selected_tags.is_empty());
            assert_eq!(genre_cleared.gap16_facets.language, m.gap16_facets.language);
            drawer.stage_filter(unk_langs[1].action.clone().expect("clear unavailable language"));
            let (Some(LibraryAction::ApplyFilters(applied)), true) = drawer.finish_filter(true)
                else { panic!("expected one exact filter apply") };
            assert_eq!(drawer.finish_filter(true), (None, true));
            assert!(applied.selected_tags.is_empty() && applied.gap16_facets.language.is_none());
            assert_eq!(applied.steamos_filter, m.steamos_filter);
            assert_eq!(applied.install_scope, m.install_scope);
            assert_eq!(m.selected_tags.iter().collect::<Vec<_>>(), ["Racing"], "draft did not mutate the model");
            assert_eq!(m.gap16_facets.language.as_deref(), Some("japanese"));

            // The accepted clear removes unavailable rows, leaving All plus the live choices.
            m.available_tags = vec!["Sports".into()];
            m.gap16_languages = vec!["thai".into()];
            m.selected_tags = applied.selected_tags;
            m.gap16_facets.language = applied.gap16_facets.language;
            let cleared = FilterValues::from_model(&m, None);
            let genres_after = choices(Group::Genre, &m, &cleared);
            assert_eq!(genres_after.len(), 2);
            assert!(genres_after[0].checked);
            assert_eq!(genres_after[1].label, "Sports");
            let langs_after = choices(Group::Language, &m, &cleared);
            assert_eq!(langs_after.len(), 2);
            assert!(langs_after[0].checked);

            // Whitespace-only selections never inject blank facet rows.
            let mut blank_sel = cleared;
            blank_sel.tags = "   ".into();
            blank_sel.language = Some("  ".into());
            assert_eq!(choices(Group::Genre, &m, &blank_sel).len(), 2);
            assert_eq!(choices(Group::Language, &m, &blank_sel).len(), 2);
        }
    }

    #[test]
    fn m53h_same_caption_tags_keep_independent_zero_result_and_language_tail() {
        for css in [1.0_f32, 1.5] {
        use crate::bigpicture::screens::library_search::LibraryFacetEntry;
        use i18n::Lang::{English, SimplifiedChinese};
        let raw_cn = "\u{52a8}\u{4f5c}";
        let mut m = empty_tab_model(LibraryTab::AllGames);
        // Distinct canonical catalogue and historical keys can share a
        // translated caption. The real "All" key also collides with Clear.
        m.available_tags = ["Action", raw_cn, "All", "[1] All", "Strategy"].map(str::to_owned).to_vec();
        m.gap16_languages = (0..30).map(|n| format!("Unknown dialect {n:02}")).collect();
        let tail = format!("Zzz dialect {}", "very long regional caption ".repeat(18)).trim_end().to_owned();
        m.gap16_languages.extend(["english".into(),"schinese".into(),"zh-cn".into(),tail.clone()]);
        let mut draft = FilterDraft::default();
        for action in [LibraryAction::SetSteamOsFilter(SteamOsFilter::Compatible),
            LibraryAction::SetFacetLanguage(Some("schinese".into())),
            LibraryAction::ToggleTag(Some("Action".into())),
            LibraryAction::ToggleTag(Some("Strategy".into()))] {
            draft.stage(action);
        }
        let selection = |draft: &FilterDraft| FilterValues {
            deck: draft.deck_filter, steamos: draft.steamos_filter,
            controller_full: draft.controller_full_only, install: draft.install_scope,
            categories: draft.gap16_facets.categories.iter().copied().collect(),
            played: draft.gap16_facets.played, language: draft.gap16_facets.language.clone(),
            tags: draft.selected_tags.clone(), ready: Some(draft.ready_only),
        };
        let facts = [
            (1, Some(2), &["schinese"][..], &["Action","Strategy"][..]),
            (2, Some(2), &["zh-cn"][..], &[raw_cn,"Strategy"][..]),
            (3, Some(0), &["schinese"][..], &["Action","Strategy"][..]),
            (4, Some(2), &["english"][..], &["Action","Strategy"][..]),
            (5, None, &[][..], &[][..]),
        ];
        let project = |draft:&FilterDraft| {
            let f = filter_for_draft(draft, LibrarySortMode::Recent);
            facts.iter().filter_map(|&(app, steamos_compat, languages, genres_and_tags)| {
                let langs=languages.iter().map(|v|(*v).to_owned()).collect::<Vec<_>>();
                (f.extra.catalog_matches(&[], &langs) && f.matches(&LibraryFacetEntry {
                    steamos_compat, genres_and_tags, ..Default::default()
                })).then_some(app)
            }).collect::<Vec<_>>()
        };
        let genre = |m: &LibraryModel, d: &FilterDraft, locale| choices_for_language(Group::Genre, m, &selection(d), locale);
        let en = genre(&m, &draft, English);
        let zh = genre(&m, &draft, SimplifiedChinese);
        let a = drawer_tag_id("Action");
        let c = drawer_tag_id(raw_cn);
        let sentinel = Id::unique("gap16-all-genres");
        let all = drawer_tag_id("All");
        let index = |rows: &[Choice], id| rows.iter().position(|r|r.id==id).unwrap();
        let row = |rows: &[Choice], id| rows[index(rows,id)].clone();
        assert_eq!(en.iter().map(|r|r.id).collect::<Vec<_>>(), zh.iter().map(|r|r.id).collect::<Vec<_>>());
        assert_ne!(row(&zh,a).label, row(&zh,c).label, "different actionable tags have the same localized caption");
        assert_ne!(row(&en,sentinel).label, row(&en,all).label, "clear and real tag must be distinguishable");
        assert_eq!(row(&en,sentinel).label, "All");
        assert_eq!(row(&en,sentinel).action, Some(LibraryAction::ToggleTag(None)));
        assert_eq!(row(&en,all).action, Some(LibraryAction::ToggleTag(Some("All".into()))));
        assert_eq!(row(&zh,c).action, Some(LibraryAction::ToggleTag(Some(raw_cn.into()))));
        assert!(row(&zh,a).checked && !row(&zh,c).checked);
        assert_eq!(pending_facet_count(&draft,LibrarySortMode::Recent),4);
        assert_eq!(project(&draft),[1]);
        let committed=draft.clone();
        let mut reordered=m.clone();
        reordered.available_tags.reverse();
        let refreshed=genre(&reordered,&draft,SimplifiedChinese);
        for id in [a,c,sentinel] {
            assert_eq!(row(&zh,id).label,row(&refreshed,id).label,"catalog order changed caption identity");
        }

        // Actual published checkbox, real Focus and pointer release.
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(440.0,510.0));
        let clip=Rect::from_min_size(pos2(80.0,84.0),vec2(240.0,170.0));
        let units=FilterUnits {css,text:1.5};
        let mut state=LibraryFilterDrawerState::new(1.0);
        let mut time=1.0;
        let mut frame=|state:&mut LibraryFilterDrawerState,draft:&FilterDraft,choice:&Choice,
                       events:Vec<egui::Event>,retire:bool,y:f32|{
            time+=0.1;
            let mut observed=None;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(time),
                focused:true,events,..Default::default()},|ui|{
                if ui.ctx().current_pass_index()!=0{return;}
                state.gap16.live_input.begin(ui.ctx().cumulative_frame_nr(),true,&selection(draft));
                if retire{state.gap16.live_input.retire_layer();}
                state.focus.current=Some(choice.id);
                let mut body=ui.new_child(egui::UiBuilder::new().max_rect(clip));
                body.set_clip_rect(clip);
                state.focus.begin_drawer(&body,None,false,|_|false,false);
                let p=body.painter().with_clip_rect(clip);
                let h=checkbox_height(&p,clip,29.0,units,choice);
                let rect=FacetCheckboxLayout::new(clip,y,h,units.css).row;
                let hit=draw_checkbox(state,&body,&p,clip,y,h,units,Color32::WHITE,choice,false);
                let painted=state.gap16.live_input.painted.contains_key(&choice.id);
                state.focus.end(&[choice.id],choice.id);
                observed=Some((rect,hit,painted));
            });
            textures.finish(&mut out);
            let leading=out.shapes.iter().find_map(|shape|match &shape.shape{
                egui::Shape::Text(t) if t.galley.job.text==choice.label=>Some(t.galley.rows[0].glyphs.iter().map(|g|g.chr).collect::<String>()),
                _=>None,
            });
            (observed.unwrap(),leading)
        };
        let x=row(&zh,a);let y=row(&zh,c);
        let top=clip.top()+3.0;
        let (r,first)=frame(&mut state,&draft,&x,vec![],false,top);
        assert!(r.2);
        let (_,second)=frame(&mut state,&draft,&y,vec![],true,top);
        assert_ne!(first.unwrap(),second.unwrap(),"first visible painted line must distinguish same caption");
        let point=pos2(r.0.left()+16.0,top+12.0);
        let edge=|pressed|vec![egui::Event::PointerMoved(point),egui::Event::PointerButton{
            pos:point,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        assert!(!frame(&mut state,&draft,&y,edge(true),false,top).0.1);
        // Locale/reflow invalidates old press, even at the same physical slot.
        let en_raw=row(&en,c);
        assert!(!frame(&mut state,&draft,&en_raw,edge(false),true,top).0.1);
        assert!(frame(&mut state,&draft,&en_raw,vec![],false,top).0.2);
        assert!(!frame(&mut state,&draft,&en_raw,edge(true),false,top).0.1);
        assert!(frame(&mut state,&draft,&en_raw,edge(false),false,top).0.1);
        draft.stage(en_raw.action.clone().unwrap());
        assert_eq!(pending_facet_count(&draft,LibrarySortMode::Recent),5);
        assert!(project(&draft).is_empty(),"three independent tags must intersect");
        assert_eq!(project(&committed),[1]);
        let current=genre(&m,&draft,SimplifiedChinese);
        draft.stage(row(&current,a).action.unwrap());
        assert_eq!(project(&draft),[2]);
        assert_eq!(pending_facet_count(&draft,LibrarySortMode::Recent),4);

        // Actual multilingual inventory: the final over-height row's leading
        // band is revealed by the production scroll helper, then clicks once.
        let languages=choices_for_language(Group::Language,&m,&selection(&draft),English);
        let last=languages.last().unwrap();
        assert_eq!(last.action,Some(LibraryAction::SetFacetLanguage(Some(tail.clone()))));
        let id=last.id;
        let (hidden,_)=frame(&mut state,&draft,last,vec![],true,clip.bottom()+1.0);
        assert!(!hidden.2);
        let mut scroll=Scroller::default();
        scroll.pos=630.0;scroll.target=630.0;
        follow_centered_filter_row(&mut scroll,hidden.0,clip,630.0);
        let revealed=hidden.0.top()-(scroll.target-630.0);
        let (visible,_)=frame(&mut state,&draft,last,vec![],true,revealed);
        assert!(visible.2 && clip.contains_rect(FilterControlPaint::leading_rect(visible.0,clip)));
        let contact=pos2(visible.0.left()+16.0,visible.0.top()+12.0);
        let edges=|pressed|vec![egui::Event::PointerMoved(contact),egui::Event::PointerButton{
            pos:contact,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        assert!(!frame(&mut state,&draft,last,edges(true),false,revealed).0.1);
        assert!(frame(&mut state,&draft,last,edges(false),false,revealed).0.1);
        assert!(!frame(&mut state,&draft,last,vec![],false,revealed).0.1);
        draft.stage(last.action.clone().unwrap());
        assert!(project(&draft).is_empty());
        assert_eq!(pending_facet_count(&draft,LibrarySortMode::Recent),4);
        assert_eq!(languages.last().unwrap().id,id);
        draft.stage(LibraryAction::ClearFilters);
        assert_eq!(pending_facet_count(&draft,LibrarySortMode::Recent),0);
        assert_eq!(project(&draft),[1,2,3,4,5]);
        assert_eq!(pending_facet_count(&committed,LibrarySortMode::Recent),4);
        assert_eq!(project(&committed),[1],"discard leaves committed result untouched");
        }
    }
}
