//! Per-title language is a library preference, separate from the shell locale.
//! Only an explicit confirmation requests content. Reading this page never installs it.
use super::paint;
use super::screens::{compact_row, heading, with_library};
use super::settings::property_input::{PropertyCommit, commit_property_value};
use super::steam_ui::game_menus::begin_complete_property_row;
use super::steam_skin::SpPalette;
use super::{BigPicture, Frame, Page};
use client::game_language::{ContentPhase, choices, in_game_only};
use egui::{Align2, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, InstallState, InstalledGame, OwnedApp};
use std::borrow::Cow;
use std::path::PathBuf;
use ui::{icons, widgets as w};

pub(crate) fn label(key: &str) -> Cow<'_, str> {
    label_for_language(i18n::language(), key)
}

fn label_for_language(ui_language: i18n::Lang, key: &str) -> Cow<'_, str> {
    i18n::library_language_name(ui_language, key)
}

// Endonyms are presentation only. Use the same ordinary language names as
// the system-language display, without coupling game choices to that setting
// or changing shared library captions. Platform admission is independent.
fn property_option_endonym(key: &str) -> Option<&'static str> {
    if !client::game_language::platform_key(key) { return None; }
    match key {
        "spanish" => return Some("Español - España"),
        "latam" => return Some("Español - Latinoamérica"),
        "portuguese" => return Some("Português - Portugal"),
        "brazilian" => return Some("Português - Brasil"),
        _ => {}
    }
    if let Some(lang) = i18n::Lang::ALL.into_iter().find(|lang| lang.steam_name()==key) {
        return Some(lang.native_name());
    }
    Some(match key {
        "arabic" => "العربية",
        "bulgarian" => "Български",
        "tchinese" => "繁體中文",
        "czech" => "Čeština",
        "danish" => "Dansk",
        "dutch" => "Nederlands",
        "finnish" => "Suomi",
        "german" => "Deutsch",
        "greek" => "Ελληνικά",
        "hungarian" => "Magyar",
        "indonesian" => "Bahasa Indonesia",
        "italian" => "Italiano",
        "japanese" => "日本語",
        "koreana" => "한국어",
        "malay" => "Bahasa Melayu",
        "norwegian" => "Norsk",
        "polish" => "Polski",
        "romanian" => "Română",
        "swedish" => "Svenska",
        "thai" => "ไทย",
        "turkish" => "Türkçe",
        "ukrainian" => "Українська",
        "vietnamese" => "Tiếng Việt",
        _ => return None,
    })
}

// Keep existing localized regional names, but separate the region with a
// dash in this list so the enclosing bilingual parentheses remain clear.
fn property_region_caption(key: &str, label: &str) -> String {
    if matches!(key,"spanish"|"latam"|"portuguese"|"brazilian") {
        for (open,close) in [(" (",')'),("（",'）')] {
            if let Some((language,region))=label.split_once(open)
                && let Some(region)=region.strip_suffix(close)
                && !language.is_empty() && !region.is_empty()
            {
                return format!("{language} - {region}");
            }
        }
    }
    label.to_owned()
}

/// Only the Properties selectable list uses the two-name caption. The
/// closed selector, review readback, and in-game-only list keep label().
pub(super) fn property_option_label(ui_language: i18n::Lang, raw: &str) -> String {
    let canonical=client::game_language::canonical_token(raw);
    // Unknown/custom tags retain their own displayed spelling. Only an
    // admitted platform token may replace it with a bilingual Steam name.
    let key=canonical.as_deref().filter(|key| client::game_language::platform_key(key)).unwrap_or(raw);
    let local=label_for_language(ui_language,key);
    let Some(endonym)=property_option_endonym(key) else {return local.into_owned();};
    let local=property_region_caption(key,&local);
    if endonym==local {return local;}
    if matches!(ui_language,i18n::Lang::SimplifiedChinese) {
        format!("{endonym}（{local}）")
    } else {
        format!("{endonym} ({local})")
    }
}

fn in_game_language_names(ui_language: i18n::Lang, keys: &[String]) -> String {
    keys.iter()
        .map(|key| label_for_language(ui_language, key))
        .collect::<Vec<_>>()
        .join("  ·  ")
}

/// Capture exactly the selected installation and currently mounted branch.
/// This never applies a pending beta, DLC selection, platform or library move.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Update {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    target: Option<client::download::odin::Target>,
    scope: PreferenceScope,
    id: AppId,
    // Private preference as presented, independently of the canonical depot token.
    preference: String,
    language: String,
    library: PathBuf,
    install_dir: PathBuf,
    branch: String,
    installed_build: u64,
    target_build: u64,
    previous: Option<String>,
    depots: Vec<(u32, u64)>,
    platform: String,
    target_depots: Vec<(u32,u64)>,
    source: client::ipc::LanguageContent,
    copy: Option<client::download::LanguageCopy>,
}

impl Update {
    fn plan(
        app: &OwnedApp, game: &InstalledGame, chosen: &str,
        state: &super::manage::ManageState, scope: PreferenceScope,
    ) -> Option<Self> {
        let (build, branch) = &state.installed_build;
        let owner = scope.owner;
        if game.app_id != app.app_id || app.is_dlc()
            || owner == 0 || scope.login == 0 || scope.app != game.app_id
            || state.app_id != Some(game.app_id)
            || *build == 0
            || state.installed_depots.is_empty()
            || !matches!(game.state, InstallState::Installed | InstallState::UpdateRequired)
            || game.library.as_os_str().is_empty()
            || !local::is_valid_folder_name(&app.install_dir)
            || game.install_dir != game.library.join("steamapps/common").join(&app.install_dir)
        {
            return None;
        }
        // Use the installation resolver, not the shell locale. A legacy manifest
        // may spell the mounted Steam language as a locale (e.g. zh-CN).
        let canonical = client::game_language::canonical_token(chosen)?;
        let (source,platform) = state.language_scope(app,game,Some(owner))?;
        let previous = state.proven_language(Some(app),Some(game),Some(owner))
            .and_then(|value| client::game_language::canonical_token(&value));
        if previous.as_ref() == Some(&canonical) { return None; }
        let target_depots = client::game_language::content_target(app,platform,&source.branch,&canonical)?;
        let target = app
            .branches
            .iter()
            .find(|b| &b.name == branch && !b.password && b.build_id > 0)?;
        if !app.depots.iter().any(|d| {
            d.dlc_app.is_none() && !d.shared_install && d.is_global_realm() && !d.low_violence
                && (d.os.is_empty() || d.os.split(',').any(|o| o.trim() == platform))
                && source.depots.iter().any(|p| p.0 == d.id && p.1 != 0)
                && d.manifest(branch).is_some_and(|(gid,_)| gid != 0)
        }) { return None; }
        // A declared alternative can share all installed manifests.
        // Saving the next preference must not re-download these files.
        if current_language_files(app, source, platform, &canonical) { return None; }
        let mut depots: Vec<_> = state.installed_depots.iter().map(|d| (d.depot, d.manifest)).collect();
        depots.sort_unstable();
        Some(Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            scope,
            id: game.app_id,
            preference: chosen.to_owned(),
            language: canonical,
            library: game.library.clone(),
            install_dir: game.install_dir.clone(),
            branch: branch.clone(),
            installed_build: *build,
            target_build: target.build_id,
            previous,
            depots,
            platform: platform.to_owned(),
            target_depots,
            source: source.clone(), copy:None,
        })
    }

    fn matches_preference(&self, scope: PreferenceScope, saved: &str) -> bool {
        self.scope == scope && self.preference == saved
    }

    fn matches_installation(&self, game: &InstalledGame) -> bool {
        game.app_id == self.id && game.library == self.library && game.install_dir == self.install_dir
    }

    // Match the offered token and release against the original catalog, not
    // against the UI locale, a legacy cached option, or another installed copy.
    fn matches_catalog(&self, app: &OwnedApp) -> bool {
        app.app_id == self.id && !app.is_dlc()
            && local::is_valid_folder_name(&app.install_dir)
            && self.install_dir == self.library.join("steamapps/common").join(&app.install_dir)
            && app.branches.iter().any(|b|
                !b.password && b.name == self.branch && b.build_id == self.target_build)
            && client::game_language::content_target(app, &self.platform, &self.branch, &self.language)
                .as_ref() == Some(&self.target_depots)
    }

    // A review is not a download capability. Revalidate the exact account and
    // mounted installation at the only point that constructs an Install command.
    fn can_download(&self, online: bool, scope: Option<PreferenceScope>, current: Option<&Self>) -> bool {
        online && scope == Some(self.scope) && current == Some(self)
    }

    fn presentation_id(&self, visit: Id) -> Id {
        visit.with((
            self.scope, &self.language, &self.library, &self.install_dir,
            &self.branch, self.installed_build, self.target_build,
            &self.previous, &self.depots, &self.platform, &self.target_depots,
        )).with((&self.preference,&self.source.mounted,&self.source.platform,&self.source.depots))
    }

    fn request(&self, root: &std::path::Path) -> client::download::InstallRequest {
        client::download::InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: self.target.clone(),
            app_id: self.id,
            library: self.library.clone(),
            steam_root: if root.as_os_str().is_empty() {
                self.library.clone()
            } else {
                root.to_owned()
            },
            branch: self.branch.clone(),
            language: self.language.clone(),
            skip_dlc: Vec::new(),
            add_dlc: Vec::new(),
            platform: self.platform.clone(),
        }
    }
}

fn paragraph_at(ui: &Ui, f: &Frame, left: f32, y: &mut f32, width: f32, text: &str) {
    let color = if f.is_steam_skin() {
        SpPalette::GREYNEUTRAL_12
    } else {
        f.t.text_dim
    };
    let line = paint::wrapped(
        ui.painter(),
        pos2(left, *y),
        text,
        w::font(if f.is_steam_skin() { 16.0 * f.s } else { 20.0 * f.s }),
        color,
        width,
        usize::MAX,
    );
    *y = line.bottom() + 14.0 * f.s;
}

fn steam_lang_row_colors(
    focused: bool,
    selected: bool,
) -> (egui::Color32, egui::Color32, egui::Color32, egui::Color32, egui::Color32) {
    if focused {
        (
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
        )
    } else {
        let icon_color = if selected {
            SpPalette::BLUE_8
        } else {
            SpPalette::GREYNEUTRAL_11
        };
        (
            SpPalette::GREYNEUTRAL_6,
            SpPalette::HIGH_EMPHASIS,
            SpPalette::BLUE_8,
            SpPalette::GREYNEUTRAL_8,
            icon_color,
        )
    }
}

fn suppress_outer_ring_if_steam(bp: &mut BigPicture, steam_skin: bool, focused: bool) {
    if steam_skin && focused {
        bp.focus.hide_ring();
    }
}

// Keep focus and pointer bounds identical to the actual wrapped text row.
// Status is a separate column only while there is room for both readings.
#[derive(Clone, Copy, Debug)]
struct LanguageColumns {
    pad: f32,
    icon_lane: f32,
    title_w: f32,
    status_w: f32,
    stacked: bool,
}

fn language_columns(width: f32, s: f32, status_width: Option<f32>) -> LanguageColumns {
    let pad = (16.0 * s).min(width * 0.10);
    let icon_lane = (30.0 * s).min(width * 0.20);
    let usable = (width - 2.0 * pad - icon_lane).max(1.0);
    let Some(status_width) = status_width else {
        return LanguageColumns { pad, icon_lane, title_w: usable, status_w: 0.0, stacked: false };
    };
    if usable < 220.0 * s {
        LanguageColumns { pad, icon_lane, title_w: usable, status_w: usable, stacked: true }
    } else {
        let status_w = status_width.min(usable * 0.36).max(1.0);
        let gap = (12.0 * s).min(usable * 0.08);
        LanguageColumns { pad, icon_lane, title_w: (usable - status_w - gap).max(1.0),
            status_w, stacked: false }
    }
}

fn lang_row_columns(p: &egui::Painter, width: f32, s: f32, status: &str) -> LanguageColumns {
    language_columns(width, s, (!status.is_empty()).then(||
        paint::text_width(p, status, w::font_semibold(15.0 * s))))
}

fn language_text_extent(title_h: f32, status_h: f32, stacked: bool, s: f32) -> f32 {
    if stacked && status_h > 0.0 { title_h + 5.0 * s + status_h }
    else { title_h.max(status_h) }
}

fn lang_row_height(p: &egui::Painter, width: f32, s: f32, title: &str, status: &str) -> f32 {
    let c = lang_row_columns(p, width, s, status);
    let measure = |text: &str, font: egui::FontId, width: f32|
        p.layout(text.to_owned(), font, egui::Color32::WHITE, width).size().y;
    // Focus/selection changes the font weight, not the surrounding geometry.
    let title_h = measure(title, w::font(17.0 * s), c.title_w)
        .max(measure(title, w::font_semibold(17.0 * s), c.title_w));
    let status_h = if status.is_empty() { 0.0 }
        else { measure(status, w::font_semibold(15.0 * s), c.status_w) };
    (language_text_extent(title_h, status_h, c.stacked, s) + 16.0 * s).max(54.0 * s).max(44.0)
}

fn lang_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    label_text: &str,
    status: &str,
    selected: bool,
) -> super::focus::Hit {
    if !f.is_steam_skin() {
        return compact_row(bp, ui, f, id, rect, icon, label_text, status);
    }
    let s = f.s;
    let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
    suppress_outer_ring_if_steam(bp, f.is_steam_skin(), hit.focused);
    let p = ui.painter();
    let r = super::steam_ui::modals::zoo::scale_radius(super::steam_ui::modals::zoo::CARD_RADIUS_CSS, s);
    let (fill, ink, sub_ink, border, icon_color) = steam_lang_row_colors(hit.focused, selected);
    if hit.focused {
        super::steam_ui::modals::zoo::paint_button_focus_shadow(p, rect, s);
    }
    p.rect_filled(rect, r, fill);
    p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
    if selected && !hit.focused {
        let accent = Rect::from_min_size(
            pos2(rect.left(), rect.top() + 4.0 * s),
            vec2((3.0 * s).max(2.0), (rect.height() - 8.0 * s).max(4.0)),
        );
        p.rect_filled(accent, egui::CornerRadius::ZERO, SpPalette::BLUE_8);
    }
    let c = lang_row_columns(p, rect.width(), s, status);
    let content = p.with_clip_rect(rect.intersect(ui.clip_rect()));
    let cy = rect.center().y;
    let icon_x = rect.left() + c.pad;
    content.text(
        pos2(icon_x, cy), Align2::LEFT_CENTER, icon, w::font(18.0 * s), icon_color,
    );
    let title = content.layout(label_text.to_owned(),
        if hit.focused || selected { w::font_semibold(17.0 * s) } else { w::font(17.0 * s) },
        ink, c.title_w);
    let status = (!status.is_empty()).then(|| content.layout(status.to_owned(),
        w::font_semibold(15.0 * s), sub_ink, c.status_w));
    let status_h = status.as_ref().map_or(0.0, |g| g.size().y);
    let title_h = title.size().y;
    let text_x = icon_x + c.icon_lane;
    let extent = language_text_extent(title_h, status_h, c.stacked, s);
    let title_y = if c.stacked { cy - extent * 0.5 } else { cy - title_h * 0.5 };
    content.galley(pos2(text_x, title_y), title, ink);
    if let Some(status) = status {
        let (x, y) = if c.stacked { (text_x, title_y + title_h + 5.0 * s) }
            else { ((rect.right() - c.pad - status.size().x).max(text_x + c.title_w), cy - status_h * 0.5) };
        content.galley(pos2(x, y), status, sub_ink);
    }
    hit
}

fn next_update(bp: &BigPicture, f: &Frame, id: AppId, language: &str, busy: bool) -> Option<Update> {
    if busy || language.is_empty() {
        return None;
    }
    let scope = preference_scope(f, id)?;
    let game = bp.installation(f.app, id)?;
    // Cached options can describe a preference, but cannot offer a download
    // preview without a current catalog receipt for this title.
    let app = current_catalog_language_title(&f.app.state, id)?;
    // Guard a real live request before it appears in Downloads, but not a
    // receipt for a different observed preference/copy/eligible catalog.
    if active_language_phase(scope, language, Some(app), Some(game)).is_some() {
        return None;
    }
    Update::plan(app, game, language, &bp.manage, scope)
}

fn language_request_active(phase: ContentPhase) -> bool {
    matches!(phase, ContentPhase::Submitted | ContentPhase::Accepted)
}

fn active_language_phase(
    scope: PreferenceScope, saved: &str, catalog: Option<&OwnedApp>, copy: Option<&InstalledGame>,
) -> Option<ContentPhase> {
    LANGUAGE_RECEIPT.with_borrow(|slot| {
        let view = slot.get(&scope)?;
        let update = &view.update;
        // Unknown is not contradictory evidence. Keep real work protected
        // until its status or the specific changed input can be established.
        (update.matches_preference(scope, saved)
            && catalog.is_none_or(|app| update.matches_catalog(app))
            && copy.is_none_or(|game| update.matches_installation(game)))
            .then(|| view.signal.phase()).filter(|phase| language_request_active(*phase))
    })
}

fn active_phase_hold(phase: ContentPhase) -> Option<LanguageHold> {
    match phase {
        ContentPhase::Submitted => Some(LanguageHold::Downloading),
        ContentPhase::Accepted => Some(LanguageHold::QueuedOrPaused),
        _ => None,
    }
}

pub(super) fn active_language_hold(
    f: &Frame<'_>, id: AppId, saved: &str, catalog: Option<&OwnedApp>, copy: Option<&InstalledGame>,
) -> Option<LanguageHold> {
    let scope = preference_scope(f, id)?;
    active_language_phase(scope, saved, catalog, copy).and_then(active_phase_hold)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LanguageHold {
    Playing,
    Downloading,
    QueuedOrPaused,
    Other,
}

impl LanguageHold {
    pub(super) fn notice(self) -> &'static str {
        match self {
            Self::Playing => t!("Close the game first."),
            Self::Downloading => t!("Wait for the download to finish first."),
            Self::QueuedOrPaused => t!("Review the pending task in Downloads first."),
            Self::Other => t!("Another operation is in progress. Please wait."),
        }
    }
}

// Report only this title's operation. A global launch dialog still blocks
// writes, but it is not proof that the selected game is running.
pub(super) fn language_hold(
    state: &client::State, app: AppId, busy: bool, launch_pending: bool,
) -> Option<LanguageHold> {
    use model::DownloadPhase;
    if state.playing == Some(app) {
        return Some(LanguageHold::Playing);
    }
    if state.launching == Some(app) || launch_pending {
        return Some(LanguageHold::Other);
    }
    let download = state.downloads.get(&app).filter(|d| {
        d.app_id == app && !matches!(d.phase, DownloadPhase::Done | DownloadPhase::Failed)
    });
    // Native held plans may not be projected into the ordinary queue. Waiting
    // alone does not resolve a held or paused job.
    if state.download_held(app) || download.is_some_and(|d| d.paused || d.phase == DownloadPhase::Queued) {
        return Some(LanguageHold::QueuedOrPaused);
    }
    if let Some(download) = download {
        return Some(if download.verifying() { LanguageHold::Other } else { LanguageHold::Downloading });
    }
    if state.download_queue.contains(&app) {
        return Some(LanguageHold::QueuedOrPaused);
    }
    busy.then_some(LanguageHold::Other)
}

fn catalog_language_title(state: &client::State, id: AppId) -> Option<&OwnedApp> {
    state.apps.as_ref()?.get(&id).filter(|app| app.app_id == id && !app.is_dlc())
}

fn current_catalog_language_title(state: &client::State, id: AppId) -> Option<&OwnedApp> {
    if !state.has_current_catalog_license(id) {
        return None;
    }
    catalog_language_title(state, id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PreferenceScope {
    owner: model::SteamId,
    login: u64,
    app: AppId,
}

impl PreferenceScope {
    fn same_login(self, other: Self) -> bool {
        self.owner == other.owner && self.login == other.login
    }
}

pub(super) fn preference_scope(f: &Frame<'_>, id: AppId) -> Option<PreferenceScope> {
    let state = &f.app.state;
    let owner = super::identity::viewer(state)?;
    (!f.app.demo && state.launch_epoch != 0 && id != 0)
        .then_some(PreferenceScope { owner, login: state.launch_epoch, app: id })
}

// A staged choice is an index in one exact paint, not a writable preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreferenceReview {
    signature: Id,
    index: usize,
    frame: u64,
}

impl PreferenceReview {
    pub(super) fn stage(signature: Id, index: usize, frame: u64) -> Self {
        Self { signature, index, frame }
    }

    pub(super) fn index(self, signature: Id) -> Option<usize> {
        (self.signature == signature).then_some(self.index)
    }

    pub(super) fn confirmed(self, signature: Id, frame: u64) -> Option<usize> {
        (frame > self.frame).then(|| self.index(signature)).flatten()
    }
}

pub(super) fn preference_review_row(app: AppId, apply: bool) -> Id {
    Id::unique(("game-language-preference-confirm", app, apply))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ChoiceReadback {
    Keep,
    Installed,
    Available,
    Update,
    Pending,
    Unavailable,
}

impl ChoiceReadback {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Keep => "",
            Self::Installed => t!("Installed"),
            Self::Available => t!("Ready"),
            Self::Update => t!("Update required"),
            Self::Pending => t!("Pending"),
            Self::Unavailable => t!("Unavailable"),
        }
    }

    pub(super) fn selectable(self) -> bool {
        self != Self::Unavailable
    }
}

// Require the exact selected build and target manifests of this already
// scoped installation. This never publishes a different mounted token.
fn current_language_files(
    app: &OwnedApp, source: &client::ipc::LanguageContent, platform: &str, language: &str,
) -> bool {
    source.build != 0 && app.branches.iter().any(|b|
        !b.password && b.name == source.branch && b.build_id == source.build)
        && client::game_language::content_target(app, platform, &source.branch, language)
            .is_some_and(|target| client::game_language::content_proven(&target, &source.depots))
}

// A fresh catalog option can be saved independently of a mounted depot's
// readback. A download badge, however, requires the existing exact-copy plan.
pub(super) fn choice_readback(
    bp: &BigPicture, f: &Frame<'_>, id: AppId, code: &str,
    mounted: Option<&str>,
) -> (ChoiceReadback, Option<Id>) {
    use ChoiceReadback::{Available, Installed, Keep, Pending, Unavailable};
    if code.is_empty() { return (Keep, None); }
    if mounted.and_then(client::game_language::canonical_token).as_deref() == Some(code) {
        return (Installed, None);
    }
    let Some(app) = current_catalog_language_title(&f.app.state, id) else {
        return (Pending, None);
    };
    if !choices(app).iter().any(|token| token == code) { return (Unavailable, None); }
    let Some(copy) = bp.installation(f.app, id) else { return (Available, None); };
    let Some(scope) = preference_scope(f, id) else { return (Pending, None); };
    // Ready means files are present; Installed remains the exact mount.
    if bp.manage.language_scope(app, copy, Some(scope.owner))
        .is_some_and(|(source, platform)| current_language_files(app, source, platform, code))
    {
        return (Available, None);
    }
    if let Some(update) = Update::plan(app, copy, code, &bp.manage, scope) {
        return (ChoiceReadback::Update, Some(update.presentation_id(Id::new("language-choice-depots"))));
    }
    // A valid mounted receipt makes absence of a compatible target meaningful.
    // No receipt (or the same token with unidentified content) is still pending.
    if bp.manage.language_available(Some(app), Some(copy), Some(scope.owner), code) == Some(false) {
        (Unavailable, None)
    } else {
        (Pending, None)
    }
}

fn choice_epoch_build(manage: &super::manage::ManageState, id: AppId) -> Option<&(u64, String)> {
    (manage.app_id == Some(id)).then_some(&manage.installed_build)
}

pub(super) fn choice_epoch(bp: &BigPicture, f: &Frame<'_>, id: AppId) -> Id {
    let copy = bp.installation(f.app, id);
    let catalog = catalog_language_title(&f.app.state, id);
    let receipt = catalog.zip(copy).zip(preference_scope(f, id)).and_then(|((app, game), scope)|
        bp.manage.language_scope(app, game, Some(scope.owner)));
    let build = choice_epoch_build(&bp.manage, id);
    Id::new((
        preference_scope(f, id), f.app.state.online(), f.app.state.has_current_catalog_license(id),
        copy.map(|g| (g.app_id, &g.library, &g.install_dir, std::mem::discriminant(&g.state))),
        build,
        receipt.map(|(r, platform)| (&r.mounted, &r.depots, &r.platform, platform)),
    ))
}

pub(super) fn save_preference(
    f: &mut Frame<'_>, scope: PreferenceScope, displayed: &str, chosen: &str,
    installation: Option<&InstalledGame>,
) -> bool {
    let expected = displayed.to_owned();
    let app = catalog_language_title(&f.app.state, scope.app);
    let catalog = app.filter(|_| f.app.state.has_current_catalog_license(scope.app));
    let result = if preference_scope(f, scope.app) != Some(scope) || catalog.is_none() {
        PropertyCommit::Stale
    } else if let Some(phase) = active_language_phase(scope, displayed, catalog, installation) {
        // Both properties entry points use this commit path. The frozen
        // request can already be active before Downloads shows a row.
        let notice = if phase == ContentPhase::Submitted {
            t!("Download requested")
        } else {
            t!("Review the pending task in Downloads first.")
        };
        f.actions.push(extensions::Action::Toast(notice.to_owned()));
        return false;
    } else {
        with_library(f.app, f.actions, |lib, cx| {
            if language_hold(cx.state, scope.app, lib.is_app_busy(cx, scope.app), lib.launch_dialog_pending()).is_some() {
                return PropertyCommit::Stale;
            }
            let current = lib.game_manage_snapshot(scope.app).language;
            commit_property_value(&expected, Some(current), chosen.to_owned(), |wanted| {
                lib.commit_game_language(cx.state, scope.owner, scope.login, scope.app, &expected, wanted)
            })
        }).unwrap_or(PropertyCommit::Stale)
    };
    let notice = match result {
        PropertyCommit::Verified => {
            LANGUAGE_RECEIPT.with_borrow_mut(|pending| {
                if let Some(p)=pending.remove(&scope) {p.signal.retire();}
            });
            return true;
        }
        PropertyCommit::Unchanged => return false,
        PropertyCommit::Stale => t!("The game or its installation has changed. Return to the game and try again."),
        PropertyCommit::Failed(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            t!("Could not confirm the write. Check the saved value before trying again.")
        }
        PropertyCommit::Failed(_) => t!("Could not save the preference; previous preference retained"),
        PropertyCommit::Unverified => t!("Could not confirm the write. Check the saved value before trying again."),
    };
    f.actions.push(extensions::Action::Toast(notice.to_owned()));
    false
}

// Retain one presentation stamp, never the labels or another game's rows.
#[derive(Clone, Copy)]
struct Shown {
    frame: u64,
    visit: Id,
    rows: Id,
    empty: bool,
}

impl Shown {
    fn follows(self, previous: Option<Self>) -> (bool, bool) {
        let Some(old) = previous.filter(|old| {
            old.visit == self.visit && self.frame.checked_sub(old.frame) == Some(1)
        }) else { return (false, false) };
        (old.rows == self.rows, old.empty && !self.empty)
    }
}

fn readiness(bp: &BigPicture, ui: &Ui, visit: Id, rows: Id, empty: bool) -> (bool, bool) {
    let key = Id::unique("game-language-shown");
    if !ui.is_enabled() || !super::handoff::focused(ui.ctx()) || bp.menu.is_some()
        || bp.quick_access.is_some() || bp.game_gear_menu.is_some()
        || bp.launch_dialog || bp.osk_open()
    {
        ui.ctx().data_mut(|d| d.remove::<Shown>(key));
        return (false, false);
    }
    let shown = Shown { frame: ui.ctx().cumulative_frame_nr(), visit, rows, empty };
    let previous = ui.ctx().data_mut(|d| {
        let old = d.get_temp::<Shown>(key);
        d.insert_temp(key, shown);
        old
    });
    let result = shown.follows(previous);
    if !result.0 {
        ui.ctx().request_repaint();
    }
    result
}

fn ui_presentation_stamp(lang: i18n::Lang, text_pct: u8) -> (u8, u8) {
    (lang as u8, text_pct)
}

fn deliberate_activate(ready: bool, activated: bool, moved: bool, already_focused: bool, clicked: bool) -> bool {
    ready && activated && !moved && (already_focused || clicked)
}

fn missing_language_notice(saved: &str) -> String {
    let warning = t!("The saved language is missing from this version's list.");
    let key = saved.trim().to_ascii_lowercase();
    if client::game_language::platform_key(&key) {
        format!("{} · {warning}", label(&key))
    } else {
        warning.to_owned()
    }
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    use super::steam_ui::modals::zoo;

    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let snapshot = with_library(f.app, f.actions, |lib, cx| {
        (lib.game_manage_snapshot(id).language,
            language_hold(cx.state, id, lib.is_app_busy(cx, id), lib.launch_dialog_pending()))
    });
    let has_saved_readback = snapshot.is_some();
    let (saved, busy, hold) = snapshot.map_or((String::new(), true, None), |(saved, hold)| {
        (saved, hold.is_some(), hold)
    });
    let installed = bp.installation(f.app, id);
    bp.manage.refresh_if_needed(id, installed, &f.app.local.libraries, busy);
    bp.bg_want = Some(id);
    let owned = catalog_language_title(&f.app.state, id);
    let has_owned = owned.is_some();
    let options = owned.map(choices).unwrap_or_default();
    let extras = owned.map(in_game_only).unwrap_or_default();
    let game_name = f
        .app
        .state
        .app_name(id)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("App {id}"));
    let (left, width) = if steam_skin {
        let content = zoo::paint_paged_subpage_chrome(
            ui.painter(),
            f.view,
            &game_name,
            &[(t!("Language"), true, false)],
            s,
        );
        (content.left(), content.width())
    } else {
        (f.view.left() + f.pad, (f.view.width() - 2.0 * f.pad).min(1040.0 * s))
    };
    let mut y = top + 20.0 * s;
    // Compare Steam keys even for older preferences/manifests stored as locale tags.
    // The empty follow-game choice is an intentional sentinel, not a UI locale.
    let current = client::game_language::canonical_token(&saved).unwrap_or_else(|| saved.clone());
    let current_in_options = options.contains(&current);
    let visit = Id::unique(("language-list", f.app.state.steam_id, f.app.state.launch_epoch,
        id, bp.page_since.to_bits(), bp.page_focus_epoch, ui.ctx().viewport_id()));
    let job = poll_language_progress(bp, f, ui, id, has_saved_readback.then_some(saved.as_str()), visit);
    let current_catalog = current_catalog_language_title(&f.app.state, id);
    let busy = busy || preference_scope(f, id).and_then(|scope|
        active_language_phase(scope, &saved, current_catalog, installed)).is_some();
    let update = next_update(bp, f, id, &saved, busy);
    let clip = ui.clip_rect();
    let geometry = (left.to_bits(), width.to_bits(), s.to_bits(),
        clip.left().to_bits(), clip.top().to_bits(), clip.right().to_bits(), clip.bottom().to_bits());
    let target = update.as_ref().map(|u| u.presentation_id(visit));
    let language_owner = super::identity::viewer(&f.app.state).filter(|_| !f.app.demo);
    let mounted = bp.manage.proven_language(owned, installed, language_owner);
    let readbacks: Vec<_> = std::iter::once("").chain(options.iter().map(String::as_str))
        .map(|code| choice_readback(bp, f, id, code, mounted.as_deref())).collect();
    let epoch = choice_epoch(bp, f, id);
    let ui_stamp = ui_presentation_stamp(
        i18n::language(),
        super::steam_ui::settings_paint::native_text_scale_pct(ui.ctx()),
    );
    let rows = visit.with((&options, &saved, has_owned, busy, target, geometry, job.status, epoch, &readbacks, ui_stamp));
    let (ready, initial_load) = readiness(bp, ui, visit, rows, options.is_empty());
    if initial_load
        && current_in_options
        && bp.focus.current == Some(Id::unique(("game-language", id, "")))
    {
        bp.focus.current = None;
        bp.focus.moved = true;
    }
    if steam_skin {
        zoo::paint_zoo_section_heading(ui.painter(), left, &mut y, width, t!("Game language"), true, s);
    } else {
        heading(ui, f, &mut y, t!("Game language"));
    }
    paragraph_at(
        ui,
        f,
        left,
        &mut y,
        width,
        t!("This preference applies to the next installation or update. It does not change the menu language."),
    );
    if let Some(hold) = hold {
        paragraph_at(ui, f, left, &mut y, width, hold.notice());
    }
    if let Some(note) = job.toast {
        f.actions.push(extensions::Action::Toast(note.into()));
    }
    if current_catalog.is_some() && !current.is_empty() && !current_in_options {
        paragraph_at(
            ui,
            f,
            left,
            &mut y,
            width,
            &missing_language_notice(&current),
        );
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let review_key = Id::unique(("game-language-preference-review", ui.ctx().viewport_id()));
    let review = ui.ctx().data_mut(|d| {
        let previous = d.get_temp::<(PreferenceReview, u64)>(review_key);
        d.remove::<(PreferenceReview, u64)>(review_key);
        previous.filter(|(review, last)| *last == frame || last.checked_add(1) == Some(frame))
            .map(|(review, _)| review)
    });
    let preference = preference_scope(f, id).filter(|_| {
        !busy && f.app.state.has_current_catalog_license(id)
            && bp.page() == Page::GameLanguage(id) && ui.is_enabled()
            && super::handoff::focused(ui.ctx()) && bp.menu.is_none() && bp.quick_access.is_none()
            && bp.game_gear_menu.is_none() && !bp.launch_dialog && !bp.osk_open()
    });
    if let Some((review, index, scope)) = review.and_then(|review|
        review.index(rows).zip(preference).map(|(index, scope)| (review, index, scope)))
        && let Some(code) = std::iter::once("").chain(options.iter().map(String::as_str)).nth(index)
        && let Some((state, _)) = readbacks.get(index).filter(|(state, _)| state.selectable())
    {
        let name = if code.is_empty() {
            Cow::Borrowed(t!("Keep game language"))
        } else {
            label(code)
        };
        let apply = format!("{}: {name}", t!("Apply"));
        let mut accepted = None;
        // The follow-up is a separate pair of input targets. Returning with B
        // drops this visit's review; neither Cancel nor a row click can save.
        for (action, text, icon, status) in [
            (ReviewAction::Cancel, t!("Cancel"), icons::X, ""),
            (ReviewAction::Apply, apply.as_str(), icons::CHECK, state.label()),
        ] {
            let apply = action == ReviewAction::Apply;
            let row = preference_review_row(id, apply);
            if !apply { bp.preferred = Some(row); }
            let height = lang_row_height(ui.painter(), width, s, text, status);
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, height));
            let gesture = begin_complete_property_row(ui, &mut bp.focus, row, rect, clip, Some(rows.with(row)));
            let hit = lang_row(bp, ui, f, row, rect, icon, text, status, false);
            if gesture.accept(ui, row, hit.activated) && ready
                && review.confirmed(rows, frame) == Some(index) && !ui.ctx().will_discard()
            {
                accepted = Some(if accepted == Some(ReviewAction::Cancel) { ReviewAction::Cancel } else { action });
            }
            y += height + (8.0 * s).max(6.0);
        }
        match accepted {
            Some(ReviewAction::Apply) if choice_epoch(bp, f, id) == epoch => {
                let copy = bp.installation(f.app, id).cloned();
                save_preference(f, scope, &saved, code, copy.as_ref());
            }
            None => {
                ui.ctx().data_mut(|d| d.insert_temp(review_key, (review, frame)));
                return y - top + 22.0 * s;
            }
            _ => {}
        }
        bp.focus.take_press();
        ui.ctx().request_repaint();
        return y - top + 22.0 * s;
    }
    if review.is_some() {
        bp.focus.take_press();
        bp.focus.moved = true;
    }

    if let Some(update) = update {
        let update_label = t!("Update to use {language}", language = label(&update.language));
        let row_h = if steam_skin { lang_row_height(ui.painter(), width, s, &update_label, t!("Preview")) }
            else { (54.0 * s).max(44.0) };
        let step = row_h + (10.0 * s).max(6.0);
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        let update_id = Id::unique(("language-update", id, &update.language, update.target_build));
        // The visible row ID survives a catalog reorder or copy replacement.
        // A press on the old plan cannot open the new one on release.
        let gesture = begin_complete_property_row(ui, &mut bp.focus, update_id, rect, clip,
            ready.then_some(rows));
        let hit = lang_row(
            bp,
            ui,
            f,
            update_id,
            rect,
            icons::DOWNLOAD,
            &update_label,
            t!("Preview"),
            true,
        );
        if gesture.accept(ui, update_id, hit.activated) {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let update = {
                let mut selected = update;
                match bp.installation(f.app, id).filter(|g| g.library == selected.library)
                    .ok_or(local::odin_storage::StorageError::GameMissing).and_then(client::download::odin::Target::update)
                {
                    Ok(target) => selected.target = Some(target),
                    Err(error) => {
                        f.actions.push(extensions::Action::Toast(crate::builtin::library::install_storage::message(error).into()));
                        return y - top + step;
                    }
                }
                selected.copy=client::download::capture_language_copy(&selected.request(&f.app.local.steam_root));
                if selected.copy.is_none() {
                    f.actions.push(extensions::Action::Toast(ReviewNotice::Ineligible.text(i18n::language()).into()));
                    return y-top+step;
                }
                selected
            };
            bp.open(Page::LanguageUpdate(update), f.now);
            return y - top + step;
        }
        y += step;
    }
    let mut consumed = false;
    for (index, code) in std::iter::once("").chain(options.iter().map(String::as_str)).enumerate() {
        let row = Id::unique(("game-language", id, code));
        let selected = current.eq_ignore_ascii_case(code);
        if code.is_empty() || selected {
            bp.preferred = Some(row);
        }
        let title = if code.is_empty() {
            Cow::Borrowed(t!("Keep game language"))
        } else {
            label(code)
        };
        let state = readbacks[index].0;
        let status = if code.is_empty() {
            mounted.as_deref().map(label).unwrap_or(Cow::Borrowed(""))
        } else if let Some(status) = job.status.filter(|_| selected && state != ChoiceReadback::Installed) {
            Cow::Borrowed(i18n::tr(status))
        } else {
            Cow::Borrowed(state.label())
        };
        let row_h = if steam_skin { lang_row_height(ui.painter(), width, s, &title, &status) }
            else { (54.0 * s).max(44.0) };
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        let icon = if selected { icons::CHECK } else { icons::GLOBE };
        let gesture = begin_complete_property_row(ui, &mut bp.focus, row, rect, clip,
            preference.map(|scope| rows.with((scope, code))));
        let hit = lang_row(bp, ui, f, row, rect, icon, &title, &status, selected);
        if gesture.accept(ui, row, hit.activated) && ready && !selected && !consumed
            && preference.is_some() && state.selectable() && !ui.ctx().will_discard()
        {
            consumed = true;
            ui.ctx().data_mut(|d| d.insert_temp(review_key, (PreferenceReview::stage(rows, index, frame), frame)));
            bp.focus.take_press();
            ui.ctx().request_repaint();
        }
        y += row_h + (8.0 * s).max(6.0);
    }
    if !extras.is_empty() {
        y += 14.0 * s;
        let start = y;
        if steam_skin {
            zoo::paint_zoo_section_heading(ui.painter(), left, &mut y, width, t!("In-game language options"), false, s);
        } else {
            heading(ui, f, &mut y, t!("In-game language options"));
        }
        paragraph_at(
            ui,
            f,
            left,
            &mut y,
            width,
            t!("Check the game settings for these languages. They cannot be selected here."),
        );
        let names = in_game_language_names(i18n::language(), &extras);
        paragraph_at(ui, f, left, &mut y, width, &names);
        // Last selectable item may be a screenful above the store-only notes.
        // Keep the notes reachable by D-pad without pretending they toggle.
        let area = Rect::from_min_size(pos2(left, start), vec2(width, y - start));
        let hit = bp.focus.item(
            ui,
            Id::unique(("game-language-info", id)),
            area,
            ui.clip_rect(),
            super::focus::Place::Page,
        );
        if hit.focused {
            if steam_skin {
                bp.focus.hide_ring();
                zoo::paint_zoo_focus_ring(ui.painter(), area.expand(4.0 * s), zoo::ZooFocusStyle::FieldCard, s);
            } else {
                bp.focus.ring_around(area.expand(6.0 * s), 10.0 * s);
            }
        }
    }
    y - top + 22.0 * s
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewAction { Cancel, Apply }

fn presented_apply(ready: bool, rect: Rect, clip: Rect, activated: bool, moved: bool,
    already_focused: bool, clicked: bool) -> bool {
    rect.is_positive() && clip.contains_rect(rect)
        && deliberate_activate(ready, activated, moved, already_focused, clicked)
}

fn review_action(cancel: bool, apply: bool) -> Option<ReviewAction> {
    if cancel { Some(ReviewAction::Cancel) }
    else if apply { Some(ReviewAction::Apply) }
    else { None }
}

// Preview consults the current catalog and the cached mount snapshot. On the
// explicit apply action, also force a fresh mount read and target validation.
#[derive(Clone, Copy)]
enum ReviewChange {
    Changed,
    Waiting(LanguageHold),
}

impl ReviewChange {
    fn hold(self) -> Option<LanguageHold> {
        match self {
            Self::Changed => None,
            Self::Waiting(hold) => Some(hold),
        }
    }
}

fn current_review(bp: &mut BigPicture, f: &mut Frame, review: &Update, apply: bool) -> Result<Update, ReviewChange> {
    use ReviewChange::{Changed, Waiting};

    let id = review.id;
    if preference_scope(f, id) != Some(review.scope)
        || current_catalog_language_title(&f.app.state, id).is_none()
    {
        // Even if all cached inputs match, this visit cannot re-arm when
        // the license returns. Back and a fresh preview are still available.
        return Err(Changed);
    }
    let (choice, hold) = with_library(f.app, f.actions, |lib, cx| {
        (lib.game_manage_snapshot(id).language,
            language_hold(cx.state, id, lib.is_app_busy(cx, id), lib.launch_dialog_pending()))
    }).ok_or(Changed)?;
    if !review.matches_preference(review.scope, &choice) {
        return Err(Changed);
    }
    if let Some(hold) = hold {
        return Err(Waiting(hold));
    }
    let game = bp.installation(f.app, id).ok_or(Changed)?;
    if apply {
        if !game.install_dir.is_dir() { return Err(Changed); }
        bp.manage.app_id = None;
    }
    bp.manage.refresh_if_needed(id, Some(game), &f.app.local.libraries, false);
    let plan = next_update(bp, f, id, &choice, false).ok_or(Changed)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let plan = {
        let target = review.target.as_ref().ok_or(Changed)?;
        if apply { target.check(id).map_err(|_| Changed)?; }
        if apply && client::download::capture_language_copy(&review.request(&f.app.local.steam_root)).as_ref()!=review.copy.as_ref() {
            return Err(Changed);
        }
        Update { target: Some(target.clone()), copy:review.copy.clone(), ..plan }
    };
    Ok(plan)
}

fn blocked_review_notice(online: bool, hold: Option<LanguageHold>) -> &'static str {
    if let Some(hold) = hold {
        hold.notice()
    } else if !online {
        t!("Preview only. Reconnect to download this language update.")
    } else {
        t!("The game or its installation has changed. Return to the game and try again.")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewNotice {
    Requested,
    Ineligible,
}

impl ReviewNotice {
    fn text(self, lang: i18n::Lang) -> &'static str {
        i18n::tr_for_language(lang, match self {
            Self::Requested => "Download requested",
            Self::Ineligible => "The game or its installation has changed. Return to the game and try again.",
        })
    }
}

fn submit_review(
    action: ReviewAction,
    valid: bool,
    send_install: impl FnOnce() -> bool,
) -> Option<ReviewNotice> {
    match action {
        ReviewAction::Cancel => None,
        ReviewAction::Apply if !valid => Some(ReviewNotice::Ineligible),
        ReviewAction::Apply => {
            Some(if send_install() {ReviewNotice::Requested} else {ReviewNotice::Ineligible})
        }
    }
}

struct LanguageView {
    update: Update,
    signal: client::game_language::PendingContent,
    shown: ContentPhase,
    accepted_mount: AcceptedReadback,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mount_sample: Option<std::time::Instant>,
    submitted_at: std::time::Instant,
}

type LanguageReceipts = std::collections::HashMap<PreferenceScope, LanguageView>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type LanguageRetryStamp = (Option<PathBuf>, Option<String>, u64, u64, u64, u64);

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct LanguageRetryOrigin {
    dir: PathBuf,
    library: PathBuf,
    signal: client::game_language::PendingContent,
    // This is only a navigation guard. It cannot revive the retired UI
    // receipt or use the old plan to dispatch a new content operation.
    observed_failure: Option<LanguageRetryStamp>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
thread_local! {
    static LANGUAGE_RETRY: std::cell::RefCell<std::collections::HashMap<PreferenceScope, LanguageRetryOrigin>>
        = std::cell::RefCell::default();
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn retry_requires_language_review(
    f: &Frame<'_>, id: AppId, copy: Option<&InstalledGame>, failure: Option<&model::DownloadStatus>,
) -> bool {
    let scope = preference_scope(f, id);
    LANGUAGE_RETRY.with_borrow_mut(|origins| {
        origins.retain(|key, _| scope.is_some_and(|current| current.same_login(*key)));
        let Some(scope) = scope else { return false };
        let Some(origin) = origins.get_mut(&scope) else { return false };
        let phase = origin.signal.phase();
        if (!language_request_active(phase) && phase != ContentPhase::Failed)
            || copy.is_some_and(|game| origin.dir != game.install_dir || origin.library != game.library)
        {
            origins.remove(&scope);
            return false;
        }
        if phase != ContentPhase::Failed || copy.is_none() { return false; }
        let stamp = failure.filter(|row| row.app_id == id && row.phase == model::DownloadPhase::Failed
            && row.install_dir.as_ref().is_none_or(|dir| dir == &origin.dir))
            .map(|row| (row.install_dir.clone(), row.error.clone(), row.downloaded, row.download_total,
                row.disk_done, row.disk_total));
        if let Some(seen) = &origin.observed_failure
            && stamp.as_ref() != Some(seen)
        {
            origins.remove(&scope);
            return false;
        }
        if let Some(stamp) = stamp {
            origin.observed_failure = Some(stamp);
            true
        } else {
            false
        }
    })
}

// Per-copy signals never cross between titles or logins on the desktop UI thread.
thread_local! { static LANGUAGE_RECEIPT: std::cell::RefCell<LanguageReceipts> = std::cell::RefCell::default(); }

fn retire_other_language_logins(slot: &mut LanguageReceipts, current: Option<PreferenceScope>) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    LANGUAGE_RETRY.with_borrow_mut(|origins| {
        origins.retain(|key, origin| {
            let phase = origin.signal.phase();
            current.is_some_and(|scope| scope.same_login(*key))
                && (language_request_active(phase) || phase == ContentPhase::Failed)
        });
    });
    slot.retain(|scope, view| {
        let keep = current.is_some_and(|now| now.same_login(*scope));
        if !keep {
            view.signal.retire();
        }
        keep
    });
}

fn remember_language_receipt(slot: &mut LanguageReceipts, view: LanguageView) {
    let scope = view.update.scope;
    retire_other_language_logins(slot, Some(scope));
    if let Some(old) = slot.insert(scope, view) {
        old.signal.retire();
    }
    for old in old_language_outcomes(slot.iter()
        .map(|(scope, view)| (*scope, view.signal.phase(), view.submitted_at)))
    {
        slot.remove(&old);
    }
}

fn old_language_outcomes(
    entries: impl IntoIterator<Item = (PreferenceScope, ContentPhase, std::time::Instant)>,
) -> Vec<PreferenceScope> {
    // A new title must not consume an unread result. Bound terminal mount
    // handles for the current login without evicting any live request.
    const RECENT_OUTCOMES: usize = 8;
    let mut finished: Vec<_> = entries.into_iter()
        .filter(|(_, phase, _)| !language_request_active(*phase))
        .collect();
    let remove = finished.len().saturating_sub(RECENT_OUTCOMES);
    if remove == 0 {
        return Vec::new();
    }
    finished.sort_unstable_by_key(|(_, _, time)| *time);
    finished.into_iter().take(remove).map(|(scope, _, _)| scope).collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReceiptVisibility { Hidden, Current, Retire }

fn receipt_visibility(
    current_license: bool, preference: Option<bool>, installation: Option<bool>, catalog: Option<bool>,
) -> ReceiptVisibility {
    // A missing read is not a different value. In particular an offline
    // cache is not the current license/catalogue and cannot retire a job.
    if !current_license {
        ReceiptVisibility::Hidden
    } else if [preference, installation, catalog].contains(&Some(false)) {
        ReceiptVisibility::Retire
    } else if [preference, installation, catalog].into_iter().all(|same| same == Some(true)) {
        ReceiptVisibility::Current
    } else {
        ReceiptVisibility::Hidden
    }
}

const LANGUAGE_RECEIPT_POLL: std::time::Duration = std::time::Duration::from_millis(400);

#[derive(Default)]
struct AcceptedReadback {
    sample: Option<(Id, std::time::Instant)>,
    current: bool,
    announced: bool,
}

impl AcceptedReadback {
    fn hide(&mut self) {
        self.sample = None;
        self.current = false;
    }

    fn observe(
        &mut self, visit: Id, now: std::time::Instant, read_mount: impl FnOnce() -> bool,
    ) -> bool {
        if self.sample.is_none_or(|(old, at)|
            old != visit || now.saturating_duration_since(at) >= LANGUAGE_RECEIPT_POLL)
        {
            self.sample = Some((visit, now));
            self.current = read_mount();
        }
        if self.current && !self.announced {
            self.announced = true;
            true
        } else {
            false
        }
    }
}

fn language_phase_status(phase: ContentPhase, accepted_mount: bool) -> Option<&'static str> {
    match phase {
        ContentPhase::Submitted => Some("Download requested"),
        ContentPhase::Accepted if accepted_mount => Some("Added to downloads"),
        ContentPhase::Failed => Some("Download failed"),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct LanguageProgress {
    pub(super) status: Option<&'static str>,
    pub(super) toast: Option<&'static str>,
    mounted: Option<bool>,
}

// Both language surfaces consume the same receipt. Refresh only the language
// cache (not the Properties selection, focus, or unrelated review state).
pub(super) fn poll_language_progress(
    bp: &mut BigPicture, f: &Frame<'_>, ui: &Ui, app: AppId, saved: Option<&str>, visit: Id,
) -> LanguageProgress {
    let job = language_progress(bp, f, ui, app, saved, visit);
    if let Some(verified) = job.mounted
        && bp.manage.app_id == Some(app)
    {
        let copy = bp.installation(f.app, app);
        refresh_language_manifest(&mut bp.manage, verified, app, copy);
    }
    job
}

fn refresh_language_manifest(
    manage: &mut super::manage::ManageState, verified: bool, app: AppId, copy: Option<&InstalledGame>,
) {
    let copy = copy.filter(|copy| verified && copy.app_id == app);
    manage.language_content = copy.and_then(|copy| client::ipc::manifest_language_content(app, &copy.install_dir));
    if let Some((copy, receipt)) = copy.zip(manage.language_content.as_ref()) {
        // The verified manifest already carries the current build and branch;
        // do not reuse installed_build's separate path/mtime/size cache.
        manage.installed_build = (receipt.build, receipt.branch.clone());
        manage.installed_depots = local::manage::installed_depots(copy);
    }
}

fn project_language_progress(
    shown: &mut ContentPhase, accepted_mount: &mut AcceptedReadback, phase: ContentPhase,
    visit: Id, now: std::time::Instant, check_mount: impl Fn(bool) -> bool,
) -> LanguageProgress {
    use ContentPhase::*;
    let changed = phase != *shown;
    let first_confirmed_acceptance = phase == Accepted
        && accepted_mount.observe(visit, now, || check_mount(false));
    let status = language_phase_status(phase, accepted_mount.current);
    if !changed && !first_confirmed_acceptance {
        return LanguageProgress { status, ..LanguageProgress::default() };
    }
    *shown = phase;
    // A terminal actor receipt alone never makes an installation label.
    let mounted = (phase == Mounted).then(|| check_mount(true));
    let toast = match phase {
        Submitted => Some(t!("Download requested")),
        Accepted if first_confirmed_acceptance => Some(t!("Added to downloads")),
        Accepted | Cancelled => None, // Downloads already presents normal cancellation
        Rejected => Some(t!("The game or its installation has changed. Return to the game and try again.")),
        Failed => Some(t!("Download failed")),
        Mounted if mounted == Some(true) => Some(t!("Installed")),
        Unverified | Mounted => Some(t!("Could not confirm the write. Check the saved value before trying again.")),
    };
    LanguageProgress { status, toast, mounted }
}

fn project_current_language_progress(
    shown: &mut ContentPhase, accepted_mount: &mut AcceptedReadback, phase: ContentPhase,
    visit: Id, now: std::time::Instant, source: &client::ipc::LanguageContent,
    current: Option<&client::ipc::LanguageContent>, check_mount: impl Fn(bool) -> bool,
) -> Option<LanguageProgress> {
    use ContentPhase::*;
    // The same path can already represent a newer build, depot or mounted
    // language. An old failure cannot describe it, and a nonmatching
    // completion must not invalidate its independently read manifest.
    let source_replaced = current.is_some_and(|current| current != source);
    if source_replaced && matches!(phase, Rejected | Unverified | Failed | Cancelled) {
        return None;
    }
    let progress = project_language_progress(shown, accepted_mount, phase, visit, now, check_mount);
    if source_replaced && phase == Mounted && progress.mounted != Some(true) {
        return None;
    }
    Some(progress)
}

fn language_progress(
    bp: &BigPicture, f: &Frame<'_>, ui: &Ui, app: AppId, saved: Option<&str>, visit: Id,
) -> LanguageProgress {
    use ContentPhase::*;
    LANGUAGE_RECEIPT.with_borrow_mut(|slot| {
        let scope = preference_scope(f, app);
        retire_other_language_logins(slot, scope);
        let Some(scope) = scope else { return LanguageProgress::default() };
        let Some(view) = slot.get_mut(&scope) else { return LanguageProgress::default() };
        let u = &view.update;
        let current_license = f.app.state.has_current_catalog_license(app);
        let preference = saved.map(|saved| u.matches_preference(scope, saved));
        let installation = bp.installation(f.app, app).map(|g| u.matches_installation(g));
        let phase = view.signal.phase();
        let now = std::time::Instant::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let installation = if current_license && preference == Some(true) && installation == Some(true)
            && language_request_active(phase)
            && let Some(copy) = &u.copy
            && view.mount_sample.is_none_or(|at| now.saturating_duration_since(at) >= LANGUAGE_RECEIPT_POLL)
        {
            view.mount_sample = Some(now);
            // Detect a replaced directory even when the scan kept the same
            // displayed path. Compare the held native identity, not mtimes.
            Some(client::download::capture_language_copy(&u.request(&f.app.local.steam_root))
                .as_ref() == Some(copy))
        } else {
            installation
        };
        let catalog = current_license.then(|| catalog_language_title(&f.app.state, app))
            .flatten().map(|a| u.matches_catalog(a));
        match receipt_visibility(current_license, preference, installation, catalog) {
            ReceiptVisibility::Hidden => {
                view.accepted_mount.hide();
                // Do not display an unverified receipt, but stay awake while
                // the actor still has work (offline or incomplete scan).
                if language_request_active(phase) {
                    ui.ctx().request_repaint_after(LANGUAGE_RECEIPT_POLL);
                }
                return LanguageProgress::default();
            }
            ReceiptVisibility::Retire => {
                view.signal.retire();
                slot.remove(&scope);
                return LanguageProgress::default();
            }
            ReceiptVisibility::Current => {}
        }
        let current = if language_request_active(phase) {
            ui.ctx().request_repaint_after(LANGUAGE_RECEIPT_POLL);
            None
        } else {
            catalog_language_title(&f.app.state, app)
                .zip(bp.installation(f.app, app))
                .and_then(|(app, copy)| bp.manage.language_scope(app, copy, Some(scope.owner)))
                .map(|(current, _)| current)
        };
        let signal = &view.signal;
        let Some(job) = project_current_language_progress(
            &mut view.shown, &mut view.accepted_mount, phase, visit, now, &u.source, current,
            |mounted| signal.current_mount(mounted),
        ) else {
            signal.retire();
            slot.remove(&scope);
            return LanguageProgress::default();
        };
        // Keep a failed attempt visible until a fresh preview is submitted or
        // the selection changes; it is terminal and never blocks a retry.
        if matches!(phase, Rejected | Unverified | Cancelled | Mounted) {
            slot.remove(&scope);
        }
        job
    })
}

fn finish_review(bp: &mut BigPicture, f: &mut Frame, update: &Update, action: Option<ReviewAction>) {
    let Some(action) = action else { return };
    // Never reread the installation on Cancel. Apply uses an exact new
    // read, including a removed card or a newly busy game or download.
    let current = (action == ReviewAction::Apply).then(|| current_review(bp, f, update, true));
    let plan = current.as_ref().and_then(|read| read.as_ref().ok());
    let online = f.app.state.online();
    let valid = plan.is_some() && f.app.state.has_current_catalog_license(update.id)
        && update.can_download(online, preference_scope(f, update.id), plan);
    if let Some(notice) = submit_review(action, valid, || {
        let Some(signal)=f.app.client.try_submit_language(update.request(&f.app.local.steam_root),
            update.scope.login,update.source.clone(),update.depots.clone(),update.target_build,update.target_depots.clone(),update.copy.clone()) else {return false;};
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        LANGUAGE_RETRY.with_borrow_mut(|origins| {
            origins.retain(|scope, _| update.scope.same_login(*scope));
            origins.insert(update.scope, LanguageRetryOrigin {
                dir: update.install_dir.clone(), library: update.library.clone(),
                signal: signal.clone(), observed_failure: None,
            });
        });
        LANGUAGE_RECEIPT.with_borrow_mut(|slot| remember_language_receipt(slot, LanguageView {
            update: update.clone(),
            signal,
            shown: ContentPhase::Submitted,
            accepted_mount: AcceptedReadback::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            mount_sample: None,
            submitted_at: std::time::Instant::now(),
        }));
        true
    }) {
        let hold = current.and_then(Result::err).and_then(ReviewChange::hold);
        let text = if notice == ReviewNotice::Ineligible && hold.is_some() {
            blocked_review_notice(online, hold)
        } else {
            notice.text(i18n::language())
        };
        f.actions.push(extensions::Action::Toast(text.into()));
    }
    bp.back(f.now);
}

// Once this visit observed a changed choice, mount or job, seeing the same
// values again is not a fresh review. Offline by itself is preview-only.
#[derive(Clone, Copy)]
struct ReviewLifetime {
    visit: Id,
    retired: bool,
}

impl ReviewLifetime {
    fn observe(old: Option<Self>, visit: Id, same_plan: bool) -> Self {
        Self {
            visit,
            retired: !same_plan || old.is_some_and(|old| old.visit == visit && old.retired),
        }
    }
}

struct NativeReviewCopy {
    title: std::sync::Arc<egui::Galley>,
    description: std::sync::Arc<egui::Galley>,
    info: [std::sync::Arc<egui::Galley>; 3],
    notice: Option<std::sync::Arc<egui::Galley>>,
}

impl NativeReviewCopy {
    fn measure(ui: &Ui, width: f32, s: f32, text_s: f32, lines: [&str; 5], notice: Option<&str>) -> Self {
        use super::steam_ui::modals::zoo::ZooTypeStyle as Style;

        let wrap = |text, style: Style, width| {
            let mut job = style.layout_job(text, width, text_s);
            job.wrap.max_rows = usize::MAX;
            job.wrap.break_anywhere = true;
            ui.painter().layout_job(job)
        };
        let info_w = (width - 24.0 * s).max(1.0);
        Self {
            title: wrap(lines[0], Style::HeadingEmphasis, width),
            description: wrap(lines[1], Style::BodySmall, width),
            info: [
                wrap(lines[2], Style::BodySmall, info_w),
                wrap(lines[3], Style::BodyEmphasis, info_w),
                wrap(lines[4], Style::Caption, info_w),
            ],
            notice: notice.map(|text| wrap(text, Style::BodySmall, width)),
        }
    }

    fn info_height(&self, s: f32) -> f32 {
        self.info.iter().map(|line| line.size().y).sum::<f32>() + 36.0 * s
    }

    fn height(&self, s: f32) -> f32 {
        self.title.size().y + self.description.size().y + self.info_height(s) + 24.0 * s
            + self.notice.as_ref().map_or(0.0, |line| line.size().y + 12.0 * s)
    }

    fn paint(&self, ui: &mut Ui, aperture: Rect, id: Id, s: f32, active: bool, stick: f32) -> f32 {
        use super::steam_ui::modals::zoo;
        if !aperture.is_positive() {
            return 0.0;
        }
        let width = (aperture.width() - 16.0 * s).max(1.0);
        let mut body_ui = ui.new_child(egui::UiBuilder::new()
            .id_salt(id)
            .max_rect(aperture)
            .layout(egui::Layout::top_down(egui::Align::Min)));
        body_ui.set_clip_rect(aperture);
        egui::ScrollArea::vertical()
            .id_salt("language-review-copy")
            .max_width(aperture.width())
            .max_height(aperture.height())
            .min_scrolled_height(0.0)
            .auto_shrink([false, false])
            .scroll_source(if active { egui::scroll_area::ScrollSource::ALL } else { egui::scroll_area::ScrollSource::NONE })
            .show(&mut body_ui, |ui| {
                if active && stick.is_finite() && stick != 0.0 {
                    ui.scroll_with_delta_animation(vec2(0.0, -stick), egui::style::ScrollAnimation::none());
                }
                let (rect, _) = ui.allocate_exact_size(vec2(width, self.height(s)), egui::Sense::hover());
                let p = ui.painter().with_clip_rect(aperture.intersect(ui.clip_rect()));
                let mut y = rect.top();
                let text = |left, y: &mut f32, line: &std::sync::Arc<egui::Galley>, gap| {
                    p.galley(pos2(left, *y), line.clone(), SpPalette::GREYNEUTRAL_12);
                    *y += line.size().y + gap;
                };
                text(rect.left(), &mut y, &self.title, 12.0 * s);
                if let Some(notice) = &self.notice {
                    text(rect.left(), &mut y, notice, 12.0 * s);
                }
                text(rect.left(), &mut y, &self.description, 12.0 * s);
                let info = Rect::from_min_size(pos2(rect.left(), y), vec2(width, self.info_height(s)));
                zoo::paint_field_card(&p, info, false, s);
                let mut iy = y + 12.0 * s;
                for line in &self.info {
                    text(info.left() + 12.0 * s, &mut iy, line, 6.0 * s);
                }
            })
            .state.offset().y
    }
}

struct NativeReviewAperture {
    clip: Rect,
    body: Rect,
    cancel: Option<Rect>,
    apply: Option<Rect>,
}

fn native_language_review_aperture(card: Rect, view: Rect, pad: f32, button_h: f32, s: f32, offers_download: bool) -> NativeReviewAperture {
    use super::steam_ui::modals::zoo;
    let clip = card.intersect(view);
    let min_hit = paint::MIN_HIT_TARGET_PX;
    // Always give the complete Cancel hit priority over decorative padding
    // and explanatory copy. The body never paints in the footer.
    let pad_x = pad.min(((clip.width() - min_hit) * 0.5).max(0.0));
    let pad_y = pad.min(((clip.height() - button_h - 16.0 * s) * 0.25).max(0.0));
    let left = clip.left() + pad_x;
    let top = clip.top() + pad_y;
    let width = (clip.width() - 2.0 * pad_x).max(0.0);
    let bottom = (clip.bottom() - pad_y).max(top);
    let has_footer = clip.is_positive() && width >= min_hit && bottom - top >= button_h;
    let footer_top = if has_footer { bottom - button_h } else { bottom };
    let body_bottom = if has_footer { (footer_top - 8.0 * s).max(top) } else { bottom };
    let body = Rect::from_min_size(pos2(left, top), vec2(width, body_bottom - top));
    let gap = (zoo::MODAL_BUTTON_ROW_GAP_CSS * s).min(width * 0.2);
    let half = (width - gap) * 0.5;
    let has_apply = has_footer && offers_download && half >= min_hit && body.height() >= 32.0 * s;
    let button = |x, w| Rect::from_min_size(pos2(x, footer_top), vec2(w, button_h));
    NativeReviewAperture {
        clip,
        body,
        cancel: has_footer.then(|| button(left, if has_apply { half } else { width })),
        apply: has_apply.then(|| button(left + half + gap, half)),
    }
}

pub(super) fn confirm(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, update: Update) -> f32 {
    use super::steam_ui::modals::{confirm_card_width, zoo};

    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let id = update.id;
    let scope = preference_scope(f, id);
    if scope != Some(update.scope) {
        // Do not render an installation or reuse input from a retired login.
        bp.focus.take_press();
        bp.back(f.now);
        return 0.0;
    }
    let title = f
        .app
        .state
        .app_name(id)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("App {id}"));
    let mut old = vec![
        t!("Current installation").to_owned(),
        update.branch.clone(),
        update.installed_build.to_string(),
    ];
    if let Some(lang) = &update.previous {
        old.push(label(lang).into_owned());
    }
    let old_line = old.join("  ·  ");
    let new = format!(
        "{}  ·  {}  ·  {}",
        t!("Language on next update"),
        label(&update.language),
        update.target_build
    );
    let lib_line = update.library.display().to_string();

    let visit = Id::unique(("language-review", f.app.state.steam_id, f.app.state.launch_epoch,
        id, bp.page_since.to_bits(), bp.page_focus_epoch, ui.ctx().viewport_id()));
    let online = f.app.state.online();
    let current = current_review(bp, f, &update, false);
    let review = update.presentation_id(visit);
    let lifetime_key = Id::unique(("game-language-review-lifetime", ui.ctx().viewport_id()));
    let retired = ui.ctx().data_mut(|d| {
        let next = ReviewLifetime::observe(d.get_temp(lifetime_key), review, current.as_ref().ok() == Some(&update));
        d.insert_temp(lifetime_key, next);
        next.retired
    });
    let eligible = !retired && f.app.state.has_current_catalog_license(update.id)
        && update.can_download(online, scope, current.as_ref().ok());
    let hold = current.err().and_then(ReviewChange::hold);
    // A catalog title refresh or UI locale/text-scale switch is visible
    // immediately; never accept input left over from the preceding layout.
    let ui_stamp = ui_presentation_stamp(
        i18n::language(),
        super::steam_ui::settings_paint::native_text_scale_pct(ui.ctx()),
    );
    let rows = review.with((&title, eligible, ui_stamp));
    if steam_skin {
        let view = f.view.intersect(ui.clip_rect());
        if !view.is_positive() {
            bp.focus.take_press();
            return f.view.height();
        }
        let card_w = confirm_card_width(view, s).max(paint::MIN_HIT_TARGET_PX.min(view.width()));
        let pad = (24.0 * s).min(card_w * 0.08);
        let text_s = s * f32::from(ui_stamp.1) / 100.0;
        let btn_h = (zoo::BUTTON_HEIGHT_CSS * s + (text_s - s).max(0.0) * 24.0)
            .max(paint::MIN_HIT_TARGET_PX);
        let max_h = (view.height() - 32.0 * s).max(btn_h).min(view.height());
        let max_card = Rect::from_center_size(view.center(), vec2(card_w, max_h));
        let max_layout = native_language_review_aperture(max_card, view, pad, btn_h, s, eligible);
        let offers_download = max_layout.apply.is_some();
        let notice = if !eligible { Some(blocked_review_notice(online, hold)) }
            else if !offers_download { Some(t!("Unavailable")) } else { None };
        let heading = t!("Update {game}?", game = title.as_str());
        let copy = NativeReviewCopy::measure(ui, (max_layout.body.width() - 16.0 * s).max(1.0), s, text_s, [
            &heading,
            t!("The download may include game updates as well as language files. Your library, platform and branch will stay the same."),
            &old_line, &new, &lib_line,
        ], notice);
        let card_h = (copy.height(s) + 2.0 * pad + 8.0 * s + btn_h)
            .max(if offers_download { 32.0 * s + 2.0 * pad + 8.0 * s + btn_h } else { btn_h })
            .min(max_h);
        let card = Rect::from_center_size(view.center(), vec2(card_w, card_h));
        let identity = rows.with((
            card.left().to_bits(), card.top().to_bits(), card.width().to_bits(), card.height().to_bits(),
            view.left().to_bits(), view.top().to_bits(), view.right().to_bits(), view.bottom().to_bits(),
            btn_h.to_bits(), offers_download,
        ));
        let (can_act, _) = readiness(bp, ui, visit, identity, false);
        let active = ui.is_enabled() && super::handoff::focused(ui.ctx()) && bp.menu.is_none()
            && bp.quick_access.is_none() && bp.game_gear_menu.is_none() && !bp.launch_dialog && !bp.osk_open();
        let (card, chrome, entrance) = zoo::paint_d01_entrance_gated(ui, view, card, s, active, identity, true, 1.0);
        let layout = native_language_review_aperture(card, view, pad, btn_h, s, offers_download);
        let stick = if ui.ctx().current_pass_index() == 0 { f.stick_scroll } else { 0.0 };
        copy.paint(ui, layout.body, identity, s, active, stick);
        let can_act = can_act && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
        let cancel = Id::unique(("language-cancel", id)).with(identity);
        bp.preferred = layout.cancel.map(|_| cancel);
        if !can_act && active {
            bp.focus.current = bp.preferred;
        }
        let cancel_clicked = layout.cancel.is_some_and(|rect| {
            let hit = zoo::zoo_focus_button(
                ui, &mut bp.focus, cancel, rect, layout.clip, Some(icons::X), t!("Cancel"),
                zoo::ZooButtonState::Idle, false, true, s,
            );
            let pointer = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
            // Controller/keyboard Cancel can still preempt Apply. A pointer
            // release needs the same retired-on-change entrance witness as
            // the other pointer targets, including after an overlay returns.
            hit.activated && (!pointer || entrance.confirmation_allowed())
        });
        let apply_ready = can_act && entrance.confirmation_allowed() && layout.apply.is_some();
        let apply = layout.apply.is_some_and(|rect| {
            let accept = Id::unique(("language-accept", id, &update.language, update.target_build)).with(identity);
            let already_focused = bp.focus.current == Some(accept);
            let hit = zoo::zoo_focus_button(
                ui, &mut bp.focus, accept, rect, layout.clip, Some(icons::DOWNLOAD), t!("Download update"),
                zoo::ZooButtonState::PrimaryBlue, false, true, s,
            );
            let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
            presented_apply(apply_ready, rect, layout.clip, hit.activated, bp.focus.moved, already_focused, clicked)
        });
        if !apply_ready { bp.focus.take_press(); }
        let outside = chrome.dismissed_outside && entrance.confirmation_allowed();
        let action = review_action((cancel_clicked || outside) && !bp.focus.moved && can_act, apply);
        finish_review(bp, f, &update, action);
        return f.view.height();
    }

    let (can_act, _) = readiness(bp, ui, visit, rows, false);
    let cancel = Id::unique(("language-cancel", id));
    bp.preferred = Some(cancel);
    if !can_act && ui.is_enabled() && super::handoff::focused(ui.ctx())
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.launch_dialog {
        bp.focus.current = Some(cancel);
    }

    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1040.0 * s);
    let mut y = top + 24.0 * s;
    heading(ui, f, &mut y, &t!("Update {game}?", game = title.as_str()));
    paragraph_at(
        ui,
        f,
        left,
        &mut y,
        width,
        t!(
            "The download may include game updates as well as language files. Your library, platform and branch will stay the same."
        ),
    );
    paragraph_at(ui, f, left, &mut y, width, &old_line);
    paragraph_at(ui, f, left, &mut y, width, &new);
    paragraph_at(ui, f, left, &mut y, width, &lib_line);
    let row_h = (56.0 * s).max(44.0);
    let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
    let cancel_hit = lang_row(bp, ui, f, cancel, rect, icons::GLOBE, t!("Cancel"), "", false);
    if !eligible {
        // Do not register an affirmative focus target while offline or signed out.
        if cancel_hit.activated && !bp.focus.moved && can_act { bp.back(f.now); }
        y += row_h + (10.0 * s).max(6.0);
        paragraph_at(ui, f, left, &mut y, width, blocked_review_notice(online, hold));
        return y - top + 22.0 * s;
    }
    let accept = Id::unique(("language-accept", id, &update.language, update.target_build));
    let already_focused = bp.focus.current == Some(accept);
    let accept_hit = lang_row(
        bp,
        ui,
        f,
        accept,
        rect.translate(vec2(0.0, row_h + (10.0 * s).max(6.0))),
        icons::DOWNLOAD,
        t!("Download update"),
        "",
        true,
    );
    let accept_clicked = accept_hit
        .response
        .as_ref()
        .is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let action = review_action(
        cancel_hit.activated && !bp.focus.moved && can_act,
        deliberate_activate(can_act, accept_hit.activated, bp.focus.moved, already_focused, accept_clicked),
    );
    finish_review(bp, f, &update, action);
    y - top + 155.0 * s
}

#[cfg(test)]
mod tests {
    use super::super::manage::ManageState;
    use super::*;
    use crate::builtin::library::Library;
    use std::fs;

    #[test]
    fn w53_language_native_review_scrolls_long_copy_without_covering_cancel() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 260.0));
        let view = screen.shrink(12.0);
        let card = view.shrink2(vec2(32.0, 4.0));
        let id = Id::new("language-review-short");
        let s = 1.5;
        let title = "Long title / 很长的已安装游戏标题 ".repeat(20);
        let library = "D:/synthetic game library/安装路径/".repeat(20);
        let notice = "The verified installation changed. 已核实的安装已变更。".repeat(10);
        let mut frame = |time, events| {
            let mut geometry = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), focused: true, events, ..Default::default()
            }, |ui| {
                let layout = native_language_review_aperture(card, view, 30.0, 64.0, s, false);
                let copy = NativeReviewCopy::measure(ui, layout.body.width() - 16.0 * s, s, 2.25,
                    [&title, "Language confirmed only after an explicit action.", "Current: English",
                        "Next: 中文", &library], Some(&notice));
                let offset = copy.paint(ui, layout.body, id, s, true, 0.0);
                geometry = Some((layout, copy.height(s), offset));
            });
            textures.finish(&mut out);
            let (layout, content, offset) = geometry.expect("native review painted");
            let cancel = layout.cancel.expect("Cancel fits");
            assert!(layout.clip.contains_rect(cancel));
            assert!(view.contains_rect(cancel));
            assert!(!layout.body.intersect(cancel).is_positive());
            assert!(layout.apply.is_none());
            assert!(content > layout.body.height() * 2.0);
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(_))));
            for shape in out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Text(_))) {
                assert!(layout.body.contains_rect(shape.clip_rect));
                assert!(!shape.clip_rect.intersect(cancel).is_positive());
            }
            (layout.body.center(), cancel, offset)
        };
        let (point, initial_cancel, initial_offset) = frame(1.0, vec![]);
        assert_eq!(initial_offset, 0.0);
        frame(1.016, vec![egui::Event::PointerMoved(point)]);
        frame(1.032, vec![
            egui::Event::PointerMoved(point),
            egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -260.0),
                phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE },
        ]);
        let (_, stable_cancel, scrolled) = frame(1.096, vec![]);
        assert_eq!(initial_cancel, stable_cancel);
        assert!(scrolled > 0.0, "the real body ScrollArea owns the scroll");
    }

    #[test]
    fn w53_language_native_review_limited_aperture_keeps_only_full_cancel() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 320.0));
        let wide = native_language_review_aperture(view.shrink(32.0), view, 30.0, 64.0, 1.5, true);
        let accept = wide.apply.expect("normal viewport provides both buttons");
        assert!(wide.clip.contains_rect(accept));
        assert!(presented_apply(true, accept, wide.clip, true, false, true, false));
        assert!(!presented_apply(false, accept, wide.clip, true, false, true, true));
        assert_eq!(review_action(true, true), Some(ReviewAction::Cancel));

        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(96.0, 93.0));
        let layout = native_language_review_aperture(view, narrow, 30.0, 64.0, 1.5, true);
        let cancel = layout.cancel.expect("the last real complete button is Cancel");
        assert!(layout.clip.contains_rect(cancel));
        assert!(narrow.contains_rect(cancel));
        assert!(cancel.height() >= paint::MIN_HIT_TARGET_PX);
        assert!(layout.apply.is_none());
        assert!(!layout.body.intersect(cancel).is_positive());

        let clipped = Rect::from_min_size(pos2(0.0, 0.0), vec2(30.0, 34.0));
        let preview = native_language_review_aperture(view, clipped, 30.0, 64.0, 1.5, true);
        assert!(preview.cancel.is_none() && preview.apply.is_none(), "no partial hit targets");
    }

    #[test]
    fn w112_language_d01_consumes_early_a_and_cancel_beats_apply() {
        use super::super::focus::{Focus,Place};
        use super::super::steam_ui::modals::zoo;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,false);
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,220.0));
        let accept=Id::new("language-fixture-accept");
        let cancel=Id::new("language-fixture-cancel");
        let identity=Id::new("language-fixture");
        let mut focus=Focus::default();
        let mut run=|time,press,cancel_selected,visit| {
            let mut action=None;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(time),focused:true,..Default::default()},|ui| {
                let (shown,_,guard)=zoo::paint_d01_entrance_gated(ui,screen,card,1.0,true,visit,true,1.0);
                let rect=Rect::from_center_size(shown.center(),vec2(140.0,54.0));
                let cancel_rect=rect.translate(vec2(-150.0,0.0));
                focus.current=Some(if cancel_selected {cancel} else {accept});
                focus.begin(ui,None,press);
                let back=focus.item(ui,cancel,cancel_rect,screen,Place::Page);
                let hit=focus.item(ui,accept,rect,screen,Place::Page);
                let ready=guard.confirmation_allowed();
                let apply=presented_apply(ready,rect,shown.intersect(screen),hit.activated,false,!cancel_selected,false);
                if !ready {focus.take_press();}
                action=review_action(back.activated,apply);
            });
            textures.finish(&mut out);
            action
        };
        assert_eq!(run(1.0,true,false,identity),None);
        assert_eq!(run(1.1,true,true,identity),Some(ReviewAction::Cancel));
        if !zoo::motion_low_power() {assert_eq!(run(1.25,true,false,identity),None);}
        run(1.5,false,false,identity);
        assert_eq!(run(1.516,false,false,identity),None);
        assert_eq!(run(1.533,true,false,identity),Some(ReviewAction::Apply));
        assert_eq!(run(1.55,true,false,identity.with("changed rows")),None);
        assert_eq!(review_action(true,true),Some(ReviewAction::Cancel));
    }

    #[test]
    fn m24g_preference_review_only_accepts_a_later_exact_offer() {
        let scope = Id::new(("owner-login-visit", 42, 5));
        let original = scope.with(("online", "english", [11_u64, 12]));
        let review = PreferenceReview::stage(original, 2, 64);
        assert_eq!(review.confirmed(original, 64), None);
        assert_eq!(review.confirmed(original, 65), Some(2));
        for changed in [
            scope.with(("offline", "english", [11_u64, 12])),
            scope.with(("online", "german", [11_u64, 12])),
            scope.with(("online", "english", [11_u64, 19])),
            original.with("new visit"),
        ] {
            assert_eq!(review.index(changed), None);
            assert_eq!(review.confirmed(changed, 65), None);
        }
        assert!(!ChoiceReadback::Unavailable.selectable());
        assert!(ChoiceReadback::Keep.selectable());
    }

    #[test]
    fn game_language_missing_preference_identifies_only_known_languages() {
        assert!(missing_language_notice("tchinese").starts_with(label("tchinese").as_ref()));
        assert!(missing_language_notice("schinese").starts_with(label("schinese").as_ref()));
        assert!(!missing_language_notice("custom_pack").contains("custom_pack"));
    }


    #[test]
    fn w53_m34v_property_language_endonyms_cover_real_platform_choices_without_unknowns() {
        use i18n::Lang;
        let zh=Lang::SimplifiedChinese;
        let en=Lang::English;
        for (code,expected) in [
            ("english","English（英语）"),("german","Deutsch（德语）"),
            ("japanese","日本語（日语）"),("tchinese","繁體中文（繁体中文）"),
            ("schinese","简体中文"),("zh-CN","简体中文"),
            ("spanish","Español - España（西班牙语 - 西班牙）"),
        ] {
            assert_eq!(property_option_label(zh,code),expected);
        }
        assert_eq!(property_option_label(en,"english"),"English");
        assert_eq!(property_option_label(en,"german"),"Deutsch (German)");
        assert_eq!(property_option_label(Lang::French,"french"),"Français");
        assert_eq!(property_option_label(Lang::Spanish,"spanish"),"Español - España");
        assert_eq!(property_option_label(Lang::Spanish,"latam"),"Español - Latinoamérica");
        for &key in client::game_language::PLATFORM {
            let native=property_option_endonym(key).expect("every actual platform choice has an endonym");
            assert!(!native.is_empty() && native!=key);
            let caption=property_option_label(en,key);
            assert!(caption.starts_with(native));
        }
        for raw in ["custom_pack","hindi","maori","bad,value"] {
            assert!(property_option_endonym(raw).is_none());
            assert_eq!(property_option_label(zh,raw),label_for_language(zh,raw).as_ref());
        }
        // Shared non-picker labels have their original single-name contract.
        assert_eq!(label_for_language(zh,"german"),"德语");
        assert_eq!(in_game_language_names(zh,&["hindi".into(),"japanese".into()]),"印地语  ·  日语");
    }

    #[test]
    fn m53w_property_captions_and_review_indices_are_not_content_identity() {
        use i18n::Lang;
        let mut app = OwnedApp {
            app_id: 42, supported_languages: ["schinese", "tchinese", "spanish", "latam",
                "portuguese", "brazilian"].into_iter().map(String::from).collect(),
            ..Default::default()
        };
        let before = client::game_language::choices(&app);
        let visit = Id::unique(("property-language", 11u64, 5u64, 42u32, 1u64));
        let offer = visit.with((&before, "tchinese", ui_presentation_stamp(Lang::English, 100)));
        let staged = PreferenceReview::stage(offer, 1, 20);
        assert_eq!(before[staged.confirmed(offer, 21).unwrap()], "tchinese");
        for locale in Lang::ALL {
            for (left, right) in [("schinese", "tchinese"), ("spanish", "latam"), ("portuguese", "brazilian")] {
                assert_ne!(property_option_label(locale, left), property_option_label(locale, right));
            }
            for raw in ["es-ES-x-synthetic", "zh-Hant-TW-extra", "pt-Latn-XX"] {
                assert_eq!(property_option_label(locale, raw), label_for_language(locale, raw).as_ref());
            }
            let relocalized = visit.with((&before, "tchinese", ui_presentation_stamp(locale, 100)));
            assert_eq!(staged.confirmed(relocalized, 21).is_some(), locale == Lang::English);
        }
        app.supported_languages.reverse();
        let after = client::game_language::choices(&app);
        let refreshed = visit.with((&after, "tchinese", ui_presentation_stamp(Lang::English, 100)));
        assert_eq!(staged.confirmed(refreshed, 21), None);
        // Cancel/reopen and another title must have independent presentation.
        for changed in [Id::unique(("property-language", 11u64, 5u64, 42u32, 2u64)),
                        Id::unique(("property-language", 11u64, 5u64, 43u32, 1u64))] {
            assert_eq!(staged.confirmed(changed.with((&before, "tchinese",
                ui_presentation_stamp(Lang::English, 100))), 21), None);
        }
        let fresh_index = after.iter().position(|code| code == "tchinese").unwrap();
        let fresh = PreferenceReview::stage(refreshed, fresh_index, 22);
        assert_eq!(after[fresh.confirmed(refreshed, 23).unwrap()], "tchinese");
    }

    #[test]
    fn m29d_properties_in_game_language_names_are_localized() {
        let keys = [
            "hindi", "hebrew", "serbian", "slovak", "estonian",
            "sc_schinese", "pt-br", "es-419", "korean",
        ];
        let app = OwnedApp {
            supported_languages: keys.iter().map(|key| (*key).to_owned()).collect(),
            ..Default::default()
        };
        let extras = in_game_only(&app);
        assert_eq!(extras, keys);
        let cases = [
            (i18n::Lang::English, ["Hindi", "Hebrew", "Serbian", "Slovak", "Estonian", "Simplified Chinese", "Portuguese (Brazil)", "Spanish (Latin America)", "Korean"]),
            (i18n::Lang::French, ["Hindi", "Hébreu", "Serbe", "Slovaque", "Estonien", "Chinois simplifié", "Portugais (Brésil)", "Espagnol (Amérique latine)", "Coréen"]),
            (i18n::Lang::Spanish, ["Hindi", "Hebreo", "Serbio", "Eslovaco", "Estonio", "Chino simplificado", "Portugués (Brasil)", "Español (Latinoamérica)", "Coreano"]),
            (i18n::Lang::Russian, ["Хинди", "Иврит", "Сербский", "Словацкий", "Эстонский", "Китайский (упрощённый)", "Португальский (Бразилия)", "Испанский (Латинская Америка)", "Корейский"]),
            (i18n::Lang::SimplifiedChinese, ["印地语", "希伯来语", "塞尔维亚语", "斯洛伐克语", "爱沙尼亚语", "简体中文", "葡萄牙语（巴西）", "西班牙语（拉丁美洲）", "韩语"]),
        ];
        for (locale, expected) in cases {
            assert_eq!(in_game_language_names(locale, &extras), expected.join("  ·  "));
            for (key, name) in keys.into_iter().zip(expected) {
                assert_ne!(name, key);
                assert_eq!(label_for_language(locale, key), name);
            }
            for (alias, canonical) in [
                ("sc_schinese", "schinese"), ("pt-br", "brazilian"),
                ("es-419", "latam"), ("korean", "koreana"),
            ] {
                assert_eq!(label_for_language(locale, alias), label_for_language(locale, canonical));
            }
        }
    }

    #[test]
    fn game_language_interface_ids_have_labels_and_settings_are_per_game() {
        for id in client::game_language::PLATFORM {
            assert_ne!(label(id), *id);
        }
        let mut lib = Library::default();
        lib.set_game_language(42, "japanese");
        lib.set_game_language(43, "schinese");
        lib.set_game_language(42, "welsh");
        assert_eq!(lib.game_manage_snapshot(42).language, "japanese");
        lib.set_game_language(42, "");
        assert_eq!(lib.game_manage_snapshot(42).language, "");
        assert_eq!(lib.game_manage_snapshot(43).language, "schinese");
    }

    #[test]
    fn game_language_update_keeps_card_branch_and_platform_and_rechecks_media() {
        let tmp = tempfile::tempdir().unwrap();
        let card = tmp.path().join("card");
        let root = tmp.path().join("internal");
        let folder = card.join("steamapps/common/Demo");
        fs::create_dir_all(&folder).unwrap();
        let file = card.join("steamapps/appmanifest_42.acf");
        let original = r#""AppState" {
            "appid" "42" "installdir" "Demo" "buildid" "11" "StateFlags" "4"
            "InstalledDepots" { "43" { "manifest" "111" "size" "4096" } }
            "LastOwner" "11"
            "UserConfig" { "language" "japanese" "BetaKey" "preview" }
            "MountedConfig" { "language" "japanese" "BetaKey" "preview" "AuroraPlatform" "linux" }
        }"#;
        fs::write(&file, original).unwrap();
        let mut game = InstalledGame {
            app_id: 42,
            name: "Demo".into(),
            install_dir: folder,
            library: card.clone(),
            size_on_disk: 4096,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        };
        let mut app = OwnedApp {
            app_id: 42,
            name: "Demo".into(),
            install_dir: "Demo".into(),
            supported_languages: vec!["japanese".into(), "schinese".into(), "welsh".into()],
            branches: vec![model::Branch {
                name: "preview".into(),
                build_id: 12,
                ..Default::default()
            }],
            depots: vec![model::DepotInfo {
                id: 43,
                os: "linux".into(),
                manifests: vec![("preview".into(), 222, 8192)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let read = |game: &InstalledGame| {
            let mut state = ManageState::default();
            state.refresh_if_needed(42, Some(game), &[], false);
            state
        };
        let state = read(&game);
        let plan = Update::plan(&app, &game, "schinese", &state, test_scope(11)).unwrap();
        assert_eq!(plan.platform,"linux");
        assert_eq!(plan.target_depots,vec![(43,222)]);
        assert!(Update::plan(&app,&game,"schinese",&state,test_scope(12)).is_none());
        // User preference cannot substitute for the mounted receipt; an
        // old manifest remains pending, and a same-build catalog change
        // must change the exact reviewed target.
        assert!(state.proven_language(Some(&app),Some(&game),Some(11)).is_none());
        let mut different_target=app.clone();
        different_target.depots[0].manifests[0].1=333;
        assert_ne!(Update::plan(&different_target,&game,"schinese",&state,test_scope(11)).as_ref(),Some(&plan));
        let mut unavailable=app.clone();
        unavailable.depots.push(model::DepotInfo { id:44, os:"windows".into(),
            language:"schinese".into(), manifests:vec![("preview".into(),444,1)], ..Default::default() });
        assert!(Update::plan(&unavailable,&game,"schinese",&state,test_scope(11)).is_none());
        assert_eq!(state.language_available(Some(&unavailable),Some(&game),Some(11),"schinese"),Some(false));
        // Another viewer must see unknown, not this installation's unavailable result.
        assert_eq!(state.language_available(Some(&unavailable), Some(&game), Some(12), "schinese"), None);
        assert_eq!(state.language_available(Some(&unavailable), Some(&game), None, "schinese"), None);
        // Same-copy exact current neutral pack legitimately proves its
        // recorded language; a different viewer/copy cannot borrow it.
        let current=original.replace("111","222");
        fs::write(&file,&current).unwrap();
        let current_state=read(&game);
        assert_eq!(current_state.proven_language(Some(&app),Some(&game),Some(11)).as_deref(),Some("japanese"));
        // A new catalog refusal changes future choices without rewriting a valid disk receipt.
        let mut denied = app.clone();
        denied.denied_languages.push("japanese".into());
        assert_eq!(current_state.proven_language(Some(&denied), Some(&game), Some(11)).as_deref(), Some("japanese"));
        assert_eq!(current_state.language_available(Some(&denied), Some(&game), Some(11), "japanese"), Some(false));
        assert!(current_state.proven_language(Some(&denied), Some(&game), Some(12)).is_none());
        assert!(state.proven_language(Some(&denied), Some(&game), Some(11)).is_none());
        assert!(Update::plan(&denied, &game, "japanese", &current_state, test_scope(11)).is_none());
        assert!(Update::plan(&app,&game,"japanese",&current_state,test_scope(11)).is_none());
        assert!(current_state.proven_language(Some(&app),Some(&game),Some(12)).is_none());
        let mut wrong_copy=game.clone();
        wrong_copy.library=root.clone();
        wrong_copy.install_dir=root.join("steamapps/common/Demo");
        assert!(current_state.proven_language(Some(&app),Some(&wrong_copy),Some(11)).is_none());
        fs::write(&file,original).unwrap();
        for invalid in ["Demo:extra", "Demo.", "NUL"] {
            let mut candidate = app.clone();
            candidate.install_dir = invalid.to_string();
            let mut install = game.clone();
            install.install_dir = game.library.join("steamapps/common").join(invalid);
            assert!(Update::plan(&candidate, &install, "schinese", &state, test_scope(11)).is_none());
        }
        // Clear the per-game override: with the original mounted Japanese build,
        // following the installed game must not stage any language or library move.
        let mut lib = Library::default();
        lib.set_game_language(42, &plan.language);
        assert_eq!(lib.game_manage_snapshot(42).language, "schinese");
        lib.set_game_language(42, "");
        let restored = lib.game_manage_snapshot(42).language;
        assert!(Update::plan(&app, &game, &restored, &state, test_scope(11)).is_none());
        for menu in ["english", "zh-CN"] {
            assert!(state.proven_language(Some(&app),Some(&game),Some(11)).is_none());
            // Runtime preference compatibility is independent of proof on UI.
            assert_eq!(client::game_language::resolve(Some(&app), &restored, client::ipc::manifest_info(42,&game.install_dir).0.as_deref(), Some(menu)).current, "japanese");
        }
        let req = plan.request(&root);
        assert_eq!(req.library, card);
        assert_eq!(req.steam_root, root);
        assert_eq!(req.branch, "preview");
        assert!(req.add_dlc.is_empty() && req.skip_dlc.is_empty());
        assert_eq!(
            client::download::platform_for(&app, &req, &std::collections::HashSet::from([43])),
            "linux"
        );
        assert_eq!(req.language, "schinese");
        // The download target is canonical, but the exact private preference
        // is part of the review/CAS witness. Legacy aliases may target exactly
        // the same depots without authorizing a review made for another value.
        let variants = ["schinese", "SCHINESE", "zh-CN"].map(|raw| {
            let alias = Update::plan(&app, &game, raw, &state, test_scope(11))
                .expect("supported alias must produce a plan");
            // Keep the original whole-structure comparison: only the raw
            // preference may differ, including on ARM where target is present.
            assert_eq!(alias, Update { preference: raw.to_owned(), ..plan.clone() });
            assert!(alias.matches_installation(&game));
            assert!(alias.matches_catalog(&app));
            let alias_req = alias.request(&root);
            assert_eq!(alias_req.app_id, req.app_id);
            assert_eq!(alias_req.library, req.library);
            assert_eq!(alias_req.steam_root, req.steam_root);
            assert_eq!(alias_req.branch, req.branch);
            assert_eq!(alias_req.language, req.language);
            assert_eq!(alias_req.platform, req.platform);
            assert_eq!(alias_req.add_dlc, req.add_dlc);
            assert_eq!(alias_req.skip_dlc, req.skip_dlc);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            assert_eq!(alias_req.target, req.target);
            (raw, alias)
        });
        // Same depot target is not the same displayed private preference:
        // a held confirmation/old receipt cannot carry across either alias.
        let visit = Id::unique("game-language-raw-preference-alias");
        for (presented, reviewed) in &variants {
            for (saved, current) in &variants {
                let same = presented == saved;
                assert_eq!(reviewed.matches_preference(test_scope(11), saved), same);
                assert_eq!(reviewed.can_download(true, Some(test_scope(11)), Some(current)), same);
                assert_eq!(reviewed.presentation_id(visit) == current.presentation_id(visit), same);
            }
            assert!(!reviewed.matches_preference(test_scope(12), presented));
            assert!(!reviewed.can_download(false, Some(test_scope(11)), Some(reviewed)));
        }
        for unsupported in ["", "bad,value", "welsh", "english"] {
            assert!(Update::plan(&app, &game, unsupported, &state, test_scope(11)).is_none());
        }
        app.branches[0].password = true;
        assert!(Update::plan(&app, &game, "schinese", &state, test_scope(11)).is_none());
        app.branches[0].password = false;
        app.branches[0].build_id += 1;
        assert_ne!(Update::plan(&app, &game, "schinese", &state, test_scope(11)).as_ref(), Some(&plan));
        app.branches[0].build_id -= 1;
        game.state = InstallState::Downloading;
        assert!(Update::plan(&app, &game, "schinese", &state, test_scope(11)).is_none());
        game.state = InstallState::Installed;
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        fs::write(&file, original.replace("111", "777")).unwrap();
        assert_ne!(Update::plan(&app, &game, "schinese", &read(&game), test_scope(11)).as_ref(), Some(&plan));
        fs::rename(&card, tmp.path().join("ejected")).unwrap();
        assert!(Update::plan(&app, &game, "schinese", &read(&game), test_scope(11)).is_none());
        assert!(!card.exists() && !root.exists());
    }

    #[test]
    fn m44d_shared_language_files_do_not_offer_a_redundant_update() {
        use super::super::manage::ManageState;
        let library = PathBuf::from("synthetic-card");
        let game = InstalledGame {
            app_id: 42, name:"Title".into(), install_dir:library.join("steamapps/common/Title"),
            library, size_on_disk:1, last_updated:None, last_update_bytes:None,
            last_played:None, playtime_minutes:None, state:InstallState::Installed,
        };
        let shared = model::DepotInfo {
            id:1, os:"linux".into(), manifests:vec![("public".into(),11,1)],
            ..Default::default()
        };
        let mut app = OwnedApp {
            app_id:42, install_dir:"Title".into(),
            supported_languages:vec!["japanese".into(),"schinese".into(),"welsh".into()],
            branches:vec![model::Branch{name:"public".into(),build_id:12,..Default::default()}],
            depots:vec![shared], ..Default::default()
        };
        let state = |records:&[(u32,u64)]| {
            let mut state=ManageState::default();
            state.app_id=Some(42);
            state.installed_build=(12,"public".into());
            state.installed_depots=records.iter().map(|&(depot,manifest)| local::manage::InstalledDepot {
                depot,manifest,size:1,dlc_app:None,
            }).collect();
            state.language_content=Some(client::ipc::LanguageContent {
                app_id:42,owner:Some(11),install_dir:game.install_dir.clone(),
                branch:"public".into(),build:12,mounted:Some("japanese".into()),
                platform:Some("linux".into()),depots:records.to_vec(),
            });
            state
        };
        let installed=state(&[(1,11)]);
        let original=installed.language_content.clone();
        assert_eq!(installed.proven_language(Some(&app),Some(&game),Some(11)).as_deref(),Some("japanese"));
        assert_eq!(installed.language_available(Some(&app),Some(&game),Some(11),"schinese"),Some(true));
        assert!(Update::plan(&app,&game,"zh-CN",&installed,test_scope(11)).is_none(),
            "the same current-build shared pack already contains the language files");
        assert_eq!(installed.language_content,original,"a preference review must not publish a different mount");
        assert!(Update::plan(&app,&game,"zh-CN",&installed,test_scope(12)).is_none());
        assert!(installed.language_scope(&app,&game,Some(12)).is_none());
        let other=InstalledGame { install_dir:game.install_dir.with_file_name("Other"),..game.clone() };
        assert!(installed.language_scope(&app,&other,Some(11)).is_none());
        // A newer required manifest may not borrow the old proof.
        let stale=state(&[(1,10)]);
        assert!(Update::plan(&app,&game,"zh-CN",&stale,test_scope(11)).is_some());
        app.branches[0].build_id=13;
        assert!(Update::plan(&app,&game,"zh-CN",&installed,test_scope(11)).is_some());
        app.branches[0].build_id=12;
        for (id, lang, gid) in [(2,"japanese",22),(3,"schinese",33)] {
            app.depots.push(model::DepotInfo {
                id,os:"linux".into(),language:lang.into(),manifests:vec![("public".into(),gid,1)],
                ..Default::default()
            });
        }
        let old=state(&[(1,11),(2,22)]);
        let update=Update::plan(&app,&game,"zh-CN",&old,test_scope(11)).unwrap();
        assert_eq!(update.target_depots,vec![(1,11),(3,33)]);
        let wrong=state(&[(1,11),(2,22),(3,30)]);
        assert!(Update::plan(&app,&game,"zh-CN",&wrong,test_scope(11)).is_some());
        let both=state(&[(1,11),(2,22),(3,33)]);
        assert!(Update::plan(&app,&game,"zh-CN",&both,test_scope(11)).is_none());
        assert_eq!(both.proven_language(Some(&app),Some(&game),Some(11)).as_deref(),Some("japanese"));
        assert_eq!(both.language_content.as_ref().unwrap().mounted.as_deref(),Some("japanese"));
        app.denied_languages.push("schinese".into());
        assert_eq!(both.language_available(Some(&app),Some(&game),Some(11),"schinese"),Some(false));
        assert!(Update::plan(&app,&game,"zh-CN",&both,test_scope(11)).is_none());
        assert!(Update::plan(&app,&game,"welsh",&both,test_scope(11)).is_none());
    }

    fn test_scope(owner: model::SteamId) -> PreferenceScope {
        PreferenceScope { owner, login: 5, app: 42 }
    }

    fn reviewed_language_update() -> Update {
        Update {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            scope: test_scope(11), id: 42, preference: "german".into(),
            language: "german".into(), library: PathBuf::from("card-a"),
            install_dir: PathBuf::from("card-a/steamapps/common/Original"), branch: "public".into(),
            installed_build: 1, target_build: 2, previous: None, depots: vec![(7, 9)],
            platform:"linux".into(),target_depots:vec![(7,10)],
            copy:None, source:client::ipc::LanguageContent {app_id:42,owner:Some(11),install_dir:"card-a/steamapps/common/Original".into(),branch:"public".into(),build:1,mounted:None,platform:Some("linux".into()),depots:vec![(7,9)]},
        }
    }

    #[test]
    fn w51_language_preview_drops_a_held_press_when_the_presented_plan_changes() {
        use super::super::focus::{Focus, Place};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 450.0));
        let rect = Rect::from_center_size(screen.center(), vec2(600.0, 80.0));
        let mut focus = Focus::default();
        let mut plan = reviewed_language_update();
        let row = Id::unique(("language-update", plan.id, &plan.language, plan.target_build));
        let visit = Id::unique("language-list-fixture");
        let first = plan.presentation_id(visit);
        plan.target_depots = vec![(7, 11)];
        let second = plan.presentation_id(visit);
        assert_ne!(first, second);
        let button = |pressed| egui::Event::PointerButton {
            pos: rect.center(), pressed, button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        let mut paint = |scope, events, press| {
            let mut preview = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, events, ..Default::default()
            }, |ui| {
                focus.current = Some(row);
                focus.begin(ui, None, press);
                let gesture = begin_complete_property_row(ui, &mut focus, row, rect, screen, scope);
                let hit = focus.item(ui, row, rect, screen, Place::Page);
                preview |= gesture.accept(ui, row, hit.activated);
            });
            textures.finish(&mut out);
            preview
        };
        assert!(!paint(Some(first), vec![], false));
        assert!(!paint(Some(first), vec![egui::Event::PointerMoved(rect.center()), button(true)], false));
        assert!(!paint(None, vec![], false));
        assert!(!paint(Some(second), vec![], false));
        assert!(!paint(Some(second), vec![button(false)], false));
        assert!(!paint(Some(second), vec![], false));
        assert!(!paint(Some(second), vec![button(true)], false));
        assert!(paint(Some(second), vec![button(false)], false));
        assert!(paint(Some(second), vec![], true));
    }

    #[test]
    fn w51_language_request_stays_busy_before_queue_projection_and_until_terminal_receipt() {
        use ContentPhase::*;
        for phase in [Submitted, Accepted] {
            let result = submit_review(ReviewAction::Apply, !language_request_active(phase),
                || panic!("a second request would invalidate the live receipt"));
            assert_eq!(result, Some(ReviewNotice::Ineligible));
        }
        for phase in [Rejected, Failed, Cancelled, Unverified, Mounted] {
            assert!(!language_request_active(phase));
        }
    }

    #[test]
    fn w52_language_wait_tracks_only_the_selected_title_and_never_replays() {
        use model::DownloadPhase;
        let mut state = client::State::default();
        let review = reviewed_language_update();
        let id = review.id;
        let other = id + 1;
        let visit = review.presentation_id(Id::new("deferred-language"));
        let mut lifetime = ReviewLifetime::observe(None, visit, true);
        state.playing = Some(other);
        state.download_queue.push(other);
        assert_eq!(language_hold(&state, id, false, false), None);

        state.playing = Some(id);
        for expected in [LanguageHold::Playing, LanguageHold::Downloading, LanguageHold::QueuedOrPaused] {
            let hold = language_hold(&state, id, false, false);
            assert_eq!(hold, Some(expected));
            assert_eq!(blocked_review_notice(true, hold), expected.notice());
            lifetime = ReviewLifetime::observe(Some(lifetime), visit, false);
            assert_eq!(
                submit_review(ReviewAction::Cancel, false, || panic!("Cancel may not enqueue content")),
                None,
            );
            state.playing = None;
            let row = state.downloads.entry(id).or_insert_with(|| model::DownloadStatus {
                app_id: id, phase: DownloadPhase::Downloading, ..Default::default()
            });
            row.paused = expected != LanguageHold::Playing;
        }
        state.downloads.get_mut(&id).unwrap().phase = DownloadPhase::Done;
        assert_eq!(language_hold(&state, id, false, false), None);
        assert!(ReviewLifetime::observe(Some(lifetime), visit, true).retired);
        let fresh = review.presentation_id(Id::new("fresh-language"));
        assert!(!ReviewLifetime::observe(Some(lifetime), fresh, true).retired);
    }

    #[test]
    fn w52_catalog_language_title_rejects_a_misindexed_title_or_dlc() {
        let mut state = client::State::default();
        let app = OwnedApp { app_id: 42, ..Default::default() };
        let row = |app| Some(std::collections::BTreeMap::from([(42, app)]));
        state.apps = row(OwnedApp { app_id: 43, ..app.clone() });
        assert!(catalog_language_title(&state, 42).is_none());
        state.apps = row(OwnedApp { kind: "dlc".into(), ..app.clone() });
        assert!(catalog_language_title(&state, 42).is_none());
        state.apps = row(app);
        assert_eq!(catalog_language_title(&state, 42).unwrap().app_id, 42);
    }

    #[test]
    fn m43f_cached_language_catalog_cannot_offer_an_update_or_revive_a_review() {
        let id = 42;
        let mut state = client::State::default();
        let title = OwnedApp {
            app_id: id,
            supported_languages: vec!["english".into(), "schinese".into()],
            ..Default::default()
        };
        state.apps = Some(std::collections::BTreeMap::from([(id, title)]));
        assert!(catalog_language_title(&state, id).is_some());
        assert!(current_catalog_language_title(&state, id).is_none());

        let visit = Id::new("m43f-same-language-preview");
        let open = ReviewLifetime::observe(None, visit, true);
        let stale = ReviewLifetime::observe(
            Some(open), visit, current_catalog_language_title(&state, id).is_some(),
        );
        let restored = ReviewLifetime::observe(Some(stale), visit, true);
        assert!(!open.retired && stale.retired && restored.retired);
        let reopened = ReviewLifetime::observe(Some(restored), Id::new("m43f-fresh-preview"), true);
        assert!(!reopened.retired);
    }

    #[test]
    fn w52_language_receipt_hidden_until_licence_is_current_never_crosses_login() {
        let current = test_scope(11);
        assert!(current.same_login(PreferenceScope { app: 43, ..current }));
        assert!(!current.same_login(PreferenceScope { login: 6, ..current }));
        assert!(!current.same_login(test_scope(12)));
        use ReceiptVisibility::{Current, Hidden, Retire};
        let yes = Some(true);
        let no = Some(false);
        assert_eq!(receipt_visibility(false, yes, no, no), Hidden);
        assert_eq!(receipt_visibility(true, None, yes, yes), Hidden);
        assert_eq!(receipt_visibility(true, yes, None, yes), Hidden);
        assert_eq!(receipt_visibility(true, yes, yes, None), Hidden);
        assert_eq!(receipt_visibility(true, yes, no, yes), Retire);
        assert_eq!(receipt_visibility(true, yes, yes, no), Retire);
        assert_eq!(receipt_visibility(false, no, yes, yes), Hidden);
        assert_eq!(receipt_visibility(true, no, yes, yes), Retire);
        assert_eq!(receipt_visibility(true, yes, yes, yes), Current);
    }

    #[test]
    fn w52_language_receipt_keeps_raw_preference_and_selected_copy_separate() {
        let update = Update {
            preference: "de-DE".into(),
            ..reviewed_language_update()
        };
        let mut copy = InstalledGame {
            app_id: update.id,
            name: "Synthetic".into(),
            library: update.library.clone(),
            install_dir: update.install_dir.clone(),
            size_on_disk: 1,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        };
        assert!(update.matches_preference(update.scope, "de-DE"));
        assert!(!update.matches_preference(update.scope, "german"));
        assert!(!update.matches_preference(update.scope, ""));
        assert!(!update.matches_preference(PreferenceScope { login: 6, ..update.scope }, "de-DE"));
        assert!(!update.matches_preference(PreferenceScope { app: 43, ..update.scope }, "de-DE"));
        assert_ne!(update.presentation_id(Id::new("lang")),
            reviewed_language_update().presentation_id(Id::new("lang")));
        assert!(update.matches_installation(&copy));
        copy.install_dir = PathBuf::from("card-b/steamapps/common/Replacement");
        assert!(!update.matches_installation(&copy));
    }

    #[test]
    fn w53_language_mounted_readback_reads_changed_manifest_without_waiting_for_cache() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("steamapps/common/Synthetic");
        std::fs::create_dir_all(&dir).unwrap();
        let acf = root.path().join("steamapps/appmanifest_42.acf");
        let old = r#""AppState" { "appid" "42" "installdir" "Synthetic" "StateFlags" "4"
            "buildid" "11" "LastOwner" "77" "MountedConfig" { "language" "english" "AuroraPlatform" "linux" }
            "InstalledDepots" { "1" { "manifest" "11" } } }"#;
        std::fs::write(&acf, old).unwrap();
        let game = InstalledGame {
            app_id: 42, name: "Synthetic".into(), library: root.path().into(),
            install_dir: dir, size_on_disk: 1, state: InstallState::Installed,
            last_updated: Some(1), last_update_bytes: None, last_played: None, playtime_minutes: None,
        };
        let mut manage = super::super::manage::ManageState::default();
        manage.refresh_if_needed(42, Some(&game), &[], false);
        let before = manage.language_content.clone().unwrap();
        assert_eq!(before.mounted.as_deref(), Some("english"));
        use super::super::steam_ui::game_menus::GamePropertiesTab;
        manage.property_tab = GamePropertiesTab::InstalledFiles;
        let updated = old.replace("english", "german").replace(r#""buildid" "11""#, r#""buildid" "12""#)
            .replace(r#""manifest" "11""#, r#""manifest" "12""#);
        std::fs::write(&acf, updated).unwrap();
        refresh_language_manifest(&mut manage, false, 42, Some(&game));
        assert!(manage.language_content.is_none());
        refresh_language_manifest(&mut manage, true, 42, Some(&game));
        let after = manage.language_content.as_ref().unwrap();
        assert_eq!(after.build, 12);
        assert_eq!(manage.installed_build.0, 12);
        assert_eq!(after.depots, vec![(1, 12)]);
        assert_eq!(manage.installed_depots[0].manifest, 12);
        assert_eq!(after.mounted.as_deref(), Some("german"));
        assert!(manage.property_tab == GamePropertiesTab::InstalledFiles);
        let wrong = InstalledGame { install_dir: game.install_dir.with_file_name("Wrong"), ..game };
        refresh_language_manifest(&mut manage, true, 42, Some(&wrong));
        assert!(manage.language_content.is_none());
    }

    #[test]
    fn w52_language_receipt_rejects_retired_catalog_option_or_release() {
        let update = reviewed_language_update();
        let mut app = OwnedApp {
            app_id: 42,
            install_dir: "Original".into(),
            supported_languages: vec!["english".into(), "german".into()],
            branches: vec![model::Branch { name: "public".into(), build_id: 2, ..Default::default() }],
            depots: vec![model::DepotInfo {
                id: 7,
                os: "linux".into(),
                language: "german".into(),
                manifests: vec![("public".into(), 10, 1)],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(update.matches_catalog(&app));
        app.supported_languages = vec!["english".into()];
        assert!(!update.matches_catalog(&app));
        app.supported_languages.push("german".into());
        app.branches[0].build_id += 1;
        assert!(!update.matches_catalog(&app));
        app.branches[0].build_id -= 1;
        app.install_dir = "Different".into();
        assert!(!update.matches_catalog(&app));
    }

    #[test]
    fn w52_language_accepted_readback_recovers_without_reannouncing_or_carryover() {
        use std::time::{Duration, Instant};
        let first = Id::new("first-language-visit");
        let return_visit = Id::new("reopened-language-visit");
        let now = Instant::now();
        let mut readback = AcceptedReadback::default();
        assert!(!readback.observe(first, now, || false));
        assert!(!readback.current);
        assert!(!readback.observe(first, now + Duration::from_millis(1),
            || panic!("no second mount read in the same poll interval")));
        assert!(readback.observe(first, now + LANGUAGE_RECEIPT_POLL, || true));
        assert!(readback.current);
        assert!(!readback.observe(return_visit, now + LANGUAGE_RECEIPT_POLL, || false));
        assert!(!readback.current);
        readback.hide();
        assert!(!readback.observe(return_visit, now + LANGUAGE_RECEIPT_POLL, || true));
        assert!(readback.current);
    }

    #[test]
    fn w52_language_row_uses_only_admitted_progress_and_failure_does_not_block_fresh_review() {
        use ContentPhase::*;
        let now = std::time::Instant::now();
        let original = Id::new("language-page");
        let returned = Id::new("properties-general");
        for outcome in [Mounted, Failed, Cancelled, Unverified, Rejected] {
            let mut shown = Submitted;
            let mut readback = AcceptedReadback::default();
            let mut project = |phase, visit, tick, verified| {
                project_language_progress(&mut shown, &mut readback, phase, visit,
                    now + LANGUAGE_RECEIPT_POLL * tick, |_| verified)
            };
            assert_eq!(project(Submitted, original, 0, false).status, Some("Download requested"));
            assert!(project(Accepted, original, 1, false).status.is_none());
            let accepted = project(Accepted, returned, 1, true);
            assert_eq!(accepted.status, Some("Added to downloads"));
            assert!(accepted.toast.is_some());
            assert!(project(Accepted, returned, 2, true).toast.is_none());
            let terminal = project(outcome, returned, 3, true);
            assert_eq!(terminal.mounted, (outcome == Mounted).then_some(true));
            assert_eq!(terminal.status, (outcome == Failed).then_some("Download failed"));
            assert!(project(outcome, returned, 4, true).toast.is_none());
            assert!(!language_request_active(outcome));
        }
        assert_eq!(language_phase_status(Submitted, false), Some("Download requested"));
        assert_eq!(language_phase_status(Accepted, false), None);
        assert_eq!(language_phase_status(Accepted, true), Some("Added to downloads"));
        assert_eq!(language_phase_status(Failed, true), Some("Download failed"));
        assert_eq!(language_phase_status(Cancelled, true), None);
        assert_eq!(language_phase_status(Mounted, true), None);
        assert!(!language_request_active(Failed));
        assert_eq!(submit_review(ReviewAction::Apply, !language_request_active(Failed), || true),
            Some(ReviewNotice::Requested));
    }

    #[test]
    fn w53_language_superseded_terminal_preserves_independent_readback() {
        use ContentPhase::*;
        let visit = Id::new("current-language-visit");
        let now = std::time::Instant::now();
        let mut shown = Accepted;
        let mut accepted = AcceptedReadback::default();
        let source = client::ipc::LanguageContent {
            app_id: 42, owner: Some(11), install_dir: "synthetic/steamapps/common/Game".into(),
            branch: "public".into(), build: 11, mounted: Some("spanish".into()),
            platform: Some("linux".into()), depots: vec![(1, 11)],
        };
        let newer = client::ipc::LanguageContent {
            build: 12, mounted: Some("latam".into()), depots: vec![(2, 12)], ..source.clone()
        };
        for phase in [Failed, Cancelled, Unverified, Rejected] {
            assert!(project_current_language_progress(
                &mut shown, &mut accepted, phase, visit, now, &source, Some(&newer),
                |_| panic!("retired failure cannot read a replacement"),
            ).is_none());
        }
        assert!(project_current_language_progress(
            &mut shown, &mut accepted, Mounted, visit, now, &source, Some(&newer), |completed| {
                assert!(completed);
                false
            },
        ).is_none(), "do not erase the independent readback for a newer build");

        // Successful current completion also changes the old source. Only
        // the same request's mount proof, not the change, admits the result.
        shown = Accepted;
        let checks = std::cell::Cell::new(0);
        let completion = project_current_language_progress(
            &mut shown, &mut accepted, Mounted, visit, now, &source, Some(&newer), |completed| {
                assert!(completed);
                checks.set(checks.get() + 1);
                true
            },
        ).unwrap();
        assert_eq!(checks.get(), 1);
        assert_eq!(completion.mounted, Some(true));
        assert_eq!(completion.toast, Some(t!("Installed")));

        // Do not turn a missing proof into evidence of replacement: the
        // unchanged-copy unconfirmed completion must still invalidate stale
        // mounted readback, and the current failure stays visible for retry.
        shown = Accepted;
        let uncertain = project_current_language_progress(
            &mut shown, &mut accepted, Mounted, visit, now, &source, None, |_| false,
        ).unwrap();
        assert_eq!(uncertain.mounted, Some(false));
        shown = Accepted;
        let failure = project_current_language_progress(
            &mut shown, &mut accepted, Failed, visit, now, &source, Some(&source),
            |_| panic!("failure doesn't prove a mount"),
        ).unwrap();
        assert_eq!(failure.status, Some("Download failed"));
        assert!(failure.toast.is_some());
    }

    #[test]
    fn w52_new_title_keeps_the_original_unread_failure_and_live_jobs() {
        use ContentPhase::*;
        use std::time::{Duration, Instant};
        let original = test_scope(11);
        let next = PreferenceScope { app: 43, ..original };
        let time = Instant::now();
        let first = (original, Failed, time);
        let live = (next, Submitted, time);
        assert!(old_language_outcomes([first, live]).is_empty());
        let later = (44..=51).map(|app| (
            PreferenceScope { app, ..original },
            Unverified,
            time + Duration::from_secs(1),
        ));
        assert_eq!(old_language_outcomes([first, live].into_iter().chain(later)), vec![original]);
    }

    #[test]
    fn w41_cancel_refusal_and_mailbox_delivery_are_not_actor_acceptance() {
        use ReviewNotice::{Ineligible, Requested};
        assert_eq!(submit_review(ReviewAction::Cancel,true,||panic!("no send")),None);
        assert_eq!(submit_review(ReviewAction::Apply,false,||panic!("no send")),Some(Ineligible));
        assert_eq!(submit_review(ReviewAction::Apply,true,||false),Some(Ineligible));
        assert_eq!(submit_review(ReviewAction::Apply,true,||true),Some(Requested));
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();
        let fake=client::Client::from_sender(tx);
        let u=reviewed_language_update();
        assert!(fake.try_submit_language(u.request(&u.library),u.scope.login,u.source.clone(),
            u.depots.clone(),u.target_build,u.target_depots.clone(),None).is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w05_game_language_request_and_refusal_use_existing_locales() {
        use i18n::Lang::{English, French, Russian, SimplifiedChinese, Spanish};
        for (lang, requested) in [
            (English, "Download requested"),
            (French, "Téléchargement demandé"),
            (Russian, "Запрос на загрузку отправлен"),
            (Spanish, "Descarga solicitada"),
            (SimplifiedChinese, "已请求下载"),
        ] {
            assert_eq!(ReviewNotice::Requested.text(lang), requested);
            assert_ne!(requested, i18n::tr_for_language(lang, "Added to downloads"));
            let changed = "The game or its installation has changed. Return to the game and try again.";
            let refusal = ReviewNotice::Ineligible.text(lang);
            assert_eq!(refusal, i18n::tr_for_language(lang, changed));
            assert_ne!(refusal, requested);
            assert_eq!(refusal == changed, lang == English);
        }
    }

    #[test]
    fn language_review_is_preview_only_until_exact_online_receipt_matches() {
        let reviewed = reviewed_language_update();
        let moved = Update { library: PathBuf::from("card-b"), ..reviewed.clone() };
        assert!(!reviewed.can_download(false, Some(test_scope(11)), Some(&reviewed)));
        assert!(!reviewed.can_download(true, None, Some(&reviewed)));
        assert!(!reviewed.can_download(true, Some(test_scope(12)), Some(&reviewed)));
        assert!(!reviewed.can_download(true, Some(test_scope(11)), Some(&moved)));
        let renamed = Update { install_dir: PathBuf::from("card-a/steamapps/common/Renamed"), ..reviewed.clone() };
        assert!(!reviewed.can_download(true, Some(test_scope(11)), Some(&renamed)));
        assert!(!reviewed.can_download(true, Some(test_scope(11)), None));
        assert!(reviewed.can_download(true, Some(test_scope(11)), Some(&reviewed)));
        assert_eq!(reviewed.request(std::path::Path::new("internal")).library, reviewed.library);
    }

    #[test]
    fn w40_language_review_cannot_cross_relogin_or_revive_after_plan_change() {
        let reviewed = reviewed_language_update();
        let relogin = PreferenceScope { login: 6, ..reviewed.scope };
        let new = Update { scope: relogin, ..reviewed.clone() };
        assert!(!reviewed.can_download(true, Some(relogin), Some(&new)));
        assert!(!reviewed.can_download(true, Some(relogin), Some(&reviewed)));
        let blank = Update { scope: PreferenceScope { login: 0, ..reviewed.scope }, ..reviewed.clone() };
        assert_ne!(blank.presentation_id(Id::new(1)), reviewed.presentation_id(Id::new(1)));

        let old_visit = reviewed.presentation_id(Id::new(1));
        let opened = ReviewLifetime::observe(None, old_visit, true);
        assert!(!opened.retired);
        assert!(!reviewed.can_download(false, Some(reviewed.scope), Some(&reviewed)));
        let changed = ReviewLifetime::observe(Some(opened), old_visit, false);
        let restored = ReviewLifetime::observe(Some(changed), old_visit, true);
        assert!(changed.retired && restored.retired);
        let fresh = ReviewLifetime::observe(Some(restored), reviewed.presentation_id(Id::new(2)), true);
        assert!(!fresh.retired);
    }

    #[test]
    fn preview_and_cancel_never_select_an_install_action() {
        assert_eq!(review_action(false, false), None);
        assert_eq!(review_action(true, false), Some(ReviewAction::Cancel));
        assert_eq!(review_action(true, true), Some(ReviewAction::Cancel));
        assert_eq!(review_action(false, true), Some(ReviewAction::Apply));
    }

    #[test]
    fn game_language_requires_a_stable_visit_before_applying() {
        let first = Shown { frame: 10, visit: Id::unique(1), rows: Id::unique("none"), empty: true };
        let list = Shown { frame: 11, rows: Id::unique("schinese"), empty: false, ..first };
        let steady = Shown { frame: 12, ..list };
        assert_eq!(first.follows(None), (false, false));
        assert_eq!(list.follows(Some(first)), (false, true));
        assert_eq!(steady.follows(Some(list)), (true, false));
        assert_eq!((Shown { visit: Id::unique(2), ..steady }).follows(Some(list)), (false, false));
        assert_eq!((Shown { rows: Id::unique("other"), ..steady }).follows(Some(list)), (false, false));
        assert_eq!((Shown { frame: 14, ..steady }).follows(Some(list)), (false, false));
        assert!(!deliberate_activate(false, true, false, true, true));
        assert!(!deliberate_activate(true, true, true, true, false));
        assert!(!deliberate_activate(true, true, false, false, false));
        assert!(deliberate_activate(true, true, false, true, false));
        assert!(deliberate_activate(true, true, false, false, true));
    }

    #[test]
    fn w36_language_row_columns_preserve_long_names_and_status_at_large_text_scale() {
        for s in [1.20, 1.35, 1.50] {
            let width = 440.0;
            let c = language_columns(width, s, Some(3000.0));
            let usable = width - 2.0 * c.pad - c.icon_lane;
            assert!(c.title_w > usable * 0.5);
            assert!(c.status_w <= usable * 0.36 + 0.01);
            assert!(c.title_w + c.status_w <= usable + 0.01);
            let narrow = language_columns(200.0, s, Some(2000.0));
            assert!(narrow.stacked && narrow.title_w == narrow.status_w);
            let full = language_columns(width, s, None);
            assert_eq!(full.title_w, usable);
            assert!(language_text_extent(48.0, 35.0, true, s) > 83.0);
            assert_eq!(language_text_extent(48.0, 35.0, false, s), 48.0);
        }
    }

    #[test]
    fn w36_language_activation_rejects_replacement_scope_and_clipped_row() {
        let row = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 120.0));
        let visible = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 200.0));
        let original = Id::unique(("lang", 1u64, 2u64, 9u32));
        let old = Shown { frame: 10, visit: original, rows: Id::unique("rows"), empty: false };
        let same = Shown { frame: 11, ..old };
        for visit in [Id::unique(("lang", 1u64, 3u64, 9u32)),
            Id::unique(("lang", 1u64, 2u64, 10u32))] {
            let new = Shown { visit, ..same };
            assert!(!new.follows(Some(old)).0);
        }
        assert!(same.follows(Some(old)).0);
        let relayout = Shown { rows: Id::unique("different geometry"), ..same };
        assert!(!relayout.follows(Some(old)).0);
        assert!(!presented_apply(true, row, visible.shrink2(vec2(0.0, 70.0)), true, false, true, true));
        assert!(!presented_apply(false, row, visible, true, false, true, true));
        assert!(presented_apply(true, row, visible, true, false, true, true));
    }

    #[test]
    fn steam_skin_lang_row_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
        assert_eq!(
            steam_lang_row_colors(true, false),
            (
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
                SpPalette::GREYNEUTRAL_6,
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
            )
        );
        assert_eq!(
            steam_lang_row_colors(false, true),
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::BLUE_8,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::BLUE_8,
            )
        );
        assert_eq!(
            steam_lang_row_colors(false, false),
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::BLUE_8,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::GREYNEUTRAL_11,
            )
        );

        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = Id::unique("lang-row-ring-test");
            let bounds = Rect::from_min_size(pos2(16.0, 40.0), vec2(280.0, 54.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, bounds, screen, crate::bigpicture::focus::Place::Page);
                suppress_outer_ring_if_steam(&mut bp, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 8.0, screen);
            });
            textures.finish(&mut output);
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }

    #[test]
    fn m28e_active_phase_hold_and_choice_epoch_build_isolate_foreign_app_ids() {
        use ContentPhase::*;
        assert_eq!(active_phase_hold(Submitted), Some(LanguageHold::Downloading));
        assert_eq!(active_phase_hold(Accepted), Some(LanguageHold::QueuedOrPaused));
        for terminal in [Rejected, Failed, Cancelled, Unverified, Mounted] {
            assert_eq!(active_phase_hold(terminal), None);
        }

        let mut manage = ManageState::default();
        manage.app_id = Some(43);
        manage.installed_build = (9001, "beta".into());
        assert_eq!(
            choice_epoch_build(&manage, 42),
            None,
            "a late/cached build from another AppID must not pollute this title's choice_epoch"
        );
        assert_eq!(
            choice_epoch_build(&manage, 43),
            Some(&(9001, "beta".to_owned()))
        );
        manage.app_id = Some(42);
        manage.installed_build = (1002, "public".into());
        assert_eq!(
            choice_epoch_build(&manage, 42),
            Some(&(1002, "public".to_owned()))
        );
        assert_eq!(choice_epoch_build(&manage, 43), None);
    }

    #[test]
    fn m28u_locale_switch_and_text_scale_invalidate_staged_review_and_readiness() {
        let visit = Id::unique(("language-list-locale-switch", 42_u32));
        let base = visit.with(("schinese", "public"));
        let en_100 = base.with(ui_presentation_stamp(i18n::Lang::English, 100));
        let zh_100 = base.with(ui_presentation_stamp(i18n::Lang::SimplifiedChinese, 100));
        let zh_125 = base.with(ui_presentation_stamp(i18n::Lang::SimplifiedChinese, 125));
        assert_ne!(en_100, zh_100);
        assert_ne!(zh_100, zh_125);

        let before = Shown { frame: 20, visit, rows: en_100, empty: false };
        let steady = Shown { frame: 21, visit, rows: en_100, empty: false };
        assert_eq!(steady.follows(Some(before)), (true, false));

        // Switching UI language between English and Simplified Chinese or
        // changing text scale resets readiness and drops any staged review.
        let staged = PreferenceReview::stage(en_100, 2, 21);
        assert_eq!(staged.confirmed(en_100, 22), Some(2));
        let switched = Shown { frame: 22, visit, rows: zh_100, empty: false };
        assert_eq!(switched.follows(Some(steady)), (false, false));
        assert_eq!(staged.index(zh_100), None);
        assert_eq!(staged.confirmed(zh_100, 22), None);

        let scaled = Shown { frame: 23, visit, rows: zh_125, empty: false };
        assert_eq!(scaled.follows(Some(switched)), (false, false));
        assert_eq!(PreferenceReview::stage(zh_100, 2, 22).confirmed(zh_125, 23), None);
    }

    #[test]
    fn m56i_saved_content_identity_survives_catalog_retirement_and_refresh() {
        use i18n::Lang;
        let mut app = OwnedApp {
            app_id: 42,
            supported_languages: ["english", "schinese", "tchinese", "japanese", "arabic"]
                .map(str::to_owned).to_vec(),
            ..Default::default()
        };
        let full = choices(&app);
        assert_eq!(full, ["english", "schinese", "tchinese", "japanese", "arabic"]);
        let visit = Id::unique(("m56i-lang", app.app_id));
        for locale in Lang::ALL {
            assert_ne!(property_option_label(locale, "schinese"), property_option_label(locale, "tchinese"));
            assert_eq!(property_option_label(locale, "zh-Hans"), property_option_label(locale, "schinese"));
            assert_eq!(property_option_label(locale, "zh-Hant"), property_option_label(locale, "tchinese"));
            assert!(property_option_label(locale, "japanese").starts_with("日本語"));
            assert!(property_option_label(locale, "arabic").starts_with("العربية"));
        }
        // A known library alias is not necessarily an admitted content alias.
        assert!(i18n::library_languages_match("en", "english"));
        assert_eq!(client::game_language::canonical_token("en").as_deref(), Some("en"));
        // A readback can survive without becoming a writable choice.
        for (saved, canonical) in [
            ("zh-Hant", "tchinese"), ("zh-Hans", "schinese"),
            ("english", "english"), ("japanese", "japanese"),
            ("arabic", "arabic"), ("en", "en"), ("zh-Hant-extra", "zh-hant-extra"),
        ] {
            app.supported_languages = full.clone();
            let before = choices(&app);
            let raw = saved.to_owned();
            let stamp = visit.with((&before, &raw, Lang::English as u8));
            let old_index = before.iter().position(|v| v == canonical);
            let staged = old_index.map(|idx| PreferenceReview::stage(stamp, idx, 20));
            app.supported_languages.retain(|v| v != canonical);
            app.supported_languages.reverse();
            let now = choices(&app);
            assert!(!now.iter().any(|v| v == canonical));
            let new_stamp = visit.with((&now, &raw, Lang::English as u8));
            if let Some(staged) = staged {
                assert_eq!(staged.confirmed(new_stamp, 21), None);
            }
            let resolved = client::game_language::resolve(Some(&app), &raw, Some("english"), Some("schinese"));
            assert_eq!(resolved.current, canonical);
            // A changed raw preference defeats even an otherwise identical
            // observed key; the CAS callback must not be run.
            let stale = commit_property_value(&raw, Some("other_title_value".to_owned()), "english".into(),
                |_| -> Result<Option<String>, ()> { panic!("stale language must not write") });
            assert!(matches!(stale, PropertyCommit::Stale));
            assert_eq!(raw, saved);
            app.supported_languages = full.clone();
            let restored = choices(&app);
            let readback = client::game_language::resolve(Some(&app), &raw, None, Some("schinese"));
            assert_eq!(readback.current, canonical);
            assert_eq!(restored.contains(&canonical.to_owned()), old_index.is_some());
        }
    }
}
