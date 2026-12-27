//! Built-in extensions. Every page in the app lives here and uses the same
//! public API as third-party extensions. To add your own, write a type that
//! implements `extensions::Extension` and register it below. For scripts that
//! users install themselves, see the `plugins` crate.

pub(crate) mod achievement_summary;
pub mod community;
pub mod community_home;
mod chat_image_picker;
pub mod chat_render;
pub mod group_chat;
pub(crate) mod downloads;
pub mod hub;
pub mod inventory;
pub mod library;
mod plugins;
pub(crate) mod screenshots;
mod servers;
mod support;
pub(crate) use support::support_game_label;
pub(crate) mod profile;
mod reviews;
pub mod settings;
mod settings_account;
pub(crate) mod settings_controller;
mod storage_ui;
pub mod store;
mod workshop;

use extensions::Registry;

pub fn registry(
    rt: tokio::runtime::Handle,
    ctx: egui::Context,
    flags: settings::SharedFlags,
    themes: crate::app::SharedThemeManager,
    library_layout: crate::app::SharedLibraryLayout,
) -> Registry {
    let mut r = Registry::default();
    r.register(store::Store::new(rt.clone(), ctx.clone()));
    r.register(library::Library::new(rt.clone(), ctx.clone(), flags.clone(), library_layout));
    r.register(community_home::CommunityHome::new(rt.clone(), ctx.clone()));
    r.register(community::Community::default());
    r.register(profile::Profile::new(flags.clone()));
    r.register(downloads::Downloads::new(flags.clone()));
    r.register(workshop::Workshop::default());
    r.register(hub::Hub::default());
    r.register(inventory::Inventory::default());
    r.register(screenshots::Screenshots::new(rt.clone(), ctx.clone()));
    r.register(servers::Servers::default());
    r.register(support::Support::default());
    r.register(plugins::Plugins::new());
    r.register(settings::Settings::new(flags, themes));
    r
}

/// One row of the library: owned and/or installed.
pub struct Entry<'a> {
    pub app_id: model::AppId,
    pub name: &'a str,
    pub installed: Option<&'a model::InstalledGame>,
    pub owned: Option<&'a model::OwnedApp>,
}

/// Merge owned apps (from Steam) with games found on disk.
pub fn entries<'a>(state: &'a client::State, local: &'a local::LocalState) -> Vec<Entry<'a>> {
    let mut installed: std::collections::HashMap<_, _> = local.games.iter().map(|g| (g.app_id, g)).collect();
    let mut out = Vec::with_capacity(state.apps.as_ref().map_or(0, |apps| apps.len()) + installed.len());
    if let Some(apps) = &state.apps {
        for a in apps.values().filter(|a| !a.is_dlc()) {
            out.push(Entry { app_id: a.app_id, name: &a.name, installed: installed.remove(&a.app_id), owned: Some(a) });
        }
    }
    for g in &local.games {
        if installed.remove(&g.app_id).is_some() {
            out.push(Entry { app_id: g.app_id, name: &g.name, installed: Some(g), owned: None });
        }
    }
    out
}

/// One row of the soundtrack decision. PICS `music` wins even if the manifest
/// row fell back to `common`; a real `steamapps/music` path is the offline
/// fallback. Use [`is_soundtrack_app`] for the whole app (all copies).
pub(crate) fn is_soundtrack_entry(
    owned: Option<&model::OwnedApp>,
    local: Option<&model::InstalledGame>,
) -> bool {
    local::app_is_soundtrack(owned.map(|o| o.kind.as_str()), local.is_some_and(local::is_soundtrack))
}

fn has_music_copy(local: &local::LocalState, id: model::AppId) -> bool {
    if local.games.iter().any(|g| g.app_id == id && is_soundtrack_entry(None, Some(g))) {
        return true;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if local.installations.iter().any(|g| g.app_id == id && is_soundtrack_entry(None, Some(g))) {
        return true;
    }
    false
}

/// Unified soundtrack classification: PICS kind plus every known copy (not
/// only the AppId-deduplicated `games` list on ARM).
pub(crate) fn is_soundtrack_app(
    state: &client::State,
    local: &local::LocalState,
    id: model::AppId,
) -> bool {
    let owned = state.apps.as_ref().and_then(|apps| apps.get(&id));
    is_soundtrack_entry(owned, None) || has_music_copy(local, id)
}

fn music_copy_from(game: &model::InstalledGame, owned_music: bool) -> Option<model::InstalledGame> {
    let dir = local::music_content_dir(game, owned_music)?;
    let mut copy = game.clone();
    copy.install_dir = dir;
    Some(copy)
}

/// The real audio folder of an app, if it is a soundtrack and its content is
/// present. Resolves a same-named `common` manifest row to
/// `steamapps/music/<folder>` when that folder exists.
pub(crate) fn music_copy(
    state: &client::State,
    local: &local::LocalState,
    id: model::AppId,
) -> Option<model::InstalledGame> {
    if !is_soundtrack_app(state, local, id) {
        return None;
    }
    let owned_music = state.apps.as_ref().and_then(|apps| apps.get(&id))
        .is_some_and(|o| local::is_music_kind(&o.kind));
    if let Some(copy) = local.games.iter().filter(|g| g.app_id == id)
        .find_map(|g| music_copy_from(g, owned_music))
    {
        return Some(copy);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(copy) = local.installations.iter().filter(|g| g.app_id == id)
        .find_map(|g| music_copy_from(g, owned_music))
    {
        return Some(copy);
    }
    None
}

/// Steam returns free prices as untranslated English text. Map those labels
/// to the shared `"Free"` localization key (`"免费"` in Simplified Chinese)
/// without touching real currency amounts.
fn free_price_key(label: &str) -> Option<&'static str> {
    let trimmed = label.trim();
    if trimmed.eq_ignore_ascii_case("free") || trimmed.eq_ignore_ascii_case("free to play") {
        Some("Free")
    } else {
        None
    }
}

/// Display a store price label, localizing free prices while leaving paid
/// amounts (including discounts) untouched.
pub(crate) fn localized_price_label(label: &str) -> String {
    match free_price_key(label) {
        Some(key) => i18n::tr(key).to_string(),
        None => label.to_string(),
    }
}

/// Display price text for a store details page (`store::Details`), handling
/// structured 0-cent/paid `Price` values as well as raw `price_text`
/// fallbacks and `is_free`.
pub(crate) fn localized_details_price(details: &::store::Details) -> Option<String> {
    let known_paid = details.price.as_ref().and_then(|p| p.final_).is_some_and(|c| c > 0);
    if let Some(price) = &details.price {
        let label = price.label();
        if !label.trim().is_empty() {
            return Some(localized_price_label(&label));
        }
    }
    // An empty structured label is not a quote: it must not mask an explicit
    // raw label or free flag. A known positive amount still cannot become Free
    // merely because its currency is missing or another source contradicts it.
    if let Some(text) = details.price_text.as_deref().map(str::trim) {
        if !text.is_empty() && !(known_paid && free_price_key(text).is_some()) {
            return Some(localized_price_label(text));
        }
    }
    (details.is_free && !known_paid).then(|| i18n::tr("Free").to_string())
}

#[cfg(test)]
pub(crate) fn with_language<R>(lang: i18n::Lang, f: impl FnOnce() -> R) -> R {
    use std::sync::Mutex;
    static LOCK: Mutex<()> = Mutex::new(());
    struct Reset(i18n::Lang);
    impl Drop for Reset {
        fn drop(&mut self) {
            i18n::set_language(self.0);
        }
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = Reset(i18n::language());
    i18n::set_language(lang);
    f()
}

/// The games whose page data (store details, news…) is kept in memory: the
/// most recently shown ones. Older games' data is dropped; it comes back
/// from the disk cache (`store::disk`) when the game is shown again.
pub(crate) struct RecentApps {
    order: std::collections::VecDeque<model::AppId>,
    cap: usize,
}

impl Default for RecentApps {
    fn default() -> Self {
        Self::new(16)
    }
}

impl RecentApps {
    /// `cap` must be above the number of games one screen shows at once.
    pub fn new(cap: usize) -> Self {
        Self { order: Default::default(), cap }
    }

    /// Mark `id` as just shown; returns the game to forget, if any.
    pub fn touch(&mut self, id: model::AppId) -> Option<model::AppId> {
        if self.order.back() == Some(&id) {
            return None;
        }
        self.order.retain(|x| *x != id);
        self.order.push_back(id);
        if self.order.len() > self.cap { self.order.pop_front() } else { None }
    }

    pub fn clear(&mut self) {
        self.order.clear();
    }
}

#[cfg(test)]
mod price_label_tests {
    use super::*;

    #[test]
    fn free_price_labels_map_to_localization_keys_and_paid_amounts_stay_untouched() {
        assert_eq!(free_price_key("Free"), Some("Free"));
        assert_eq!(free_price_key("FREE"), Some("Free"));
        assert_eq!(free_price_key(" Free "), Some("Free"));
        assert_eq!(free_price_key("Free to Play"), Some("Free"));
        assert_eq!(free_price_key("FREE TO PLAY"), Some("Free"));
        assert_eq!(free_price_key(" Free to Play "), Some("Free"));
        assert_eq!(free_price_key("$19.99"), None);
        assert_eq!(free_price_key("¥ 68.00"), None);
        assert_eq!(free_price_key(""), None);

        with_language(i18n::Lang::English, || {
            assert_eq!(localized_price_label("Free"), "Free");
            assert_eq!(localized_price_label("Free to Play"), "Free");
            assert_eq!(localized_price_label("$19.99"), "$19.99");
            assert_eq!(localized_price_label("4 480₸"), "4 480₸");
        });
    }

    #[test]
    fn simplified_chinese_localizes_free_and_zero_cent_prices_without_touching_paid_or_discounts() {
        with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(localized_price_label("Free"), "免费");
            assert_eq!(localized_price_label("FREE"), "免费");
            assert_eq!(localized_price_label(" Free "), "免费");
            assert_eq!(localized_price_label("Free to Play"), "免费");
            assert_eq!(localized_price_label("FREE TO PLAY"), "免费");
            assert_eq!(localized_price_label(" Free to Play "), "免费");

            // Only the explicit zero-cent quote is free; missing stays unknown.
            let zero_cent = ::store::Price {
                initial: Some(0),
                final_: Some(0),
                discount: 0,
                currency: "CNY".into(),
            };
            assert_eq!(localized_price_label(&zero_cent.label()), "免费");
            let missing = ::store::Price::default();
            assert_eq!(localized_price_label(&missing.label()), "");
            assert_ne!(localized_price_label(&missing.label()), "免费");

            // 100%-off giveaway keeps original price & discount badge while localizing final price.
            let giveaway = ::store::Price {
                initial: Some(6800),
                final_: Some(0),
                discount: 100,
                currency: "CNY".into(),
            };
            assert_eq!(localized_price_label(&giveaway.label()), "免费");
            assert_eq!(giveaway.original_label().as_deref(), Some("¥ 68.00"));
            assert_eq!(giveaway.discount, 100);

            // Paid prices and discounts stay intact.
            assert_eq!(localized_price_label("$19.99"), "$19.99");
            assert_eq!(localized_price_label("¥ 68.00"), "¥ 68.00");
            assert_eq!(localized_price_label("4 480₸"), "4 480₸");
            assert_eq!(localized_price_label("1 999 ₽"), "1 999 ₽");
            let discounted = ::store::Price {
                initial: Some(6800),
                final_: Some(3400),
                discount: 50,
                currency: "CNY".into(),
            };
            assert_eq!(localized_price_label(&discounted.label()), "¥ 34.00");
            assert_eq!(discounted.original_label().as_deref(), Some("¥ 68.00"));
            assert_eq!(discounted.discount, 50);

            // Details helper localizes structured 0-cent, raw price_text, and is_free.
            let mut details = ::store::Details::default();
            assert_eq!(localized_details_price(&details), None);
            details.is_free = true;
            assert_eq!(localized_details_price(&details).as_deref(), Some("免费"));
            details.is_free = false;
            details.price_text = Some("Free to Play".into());
            assert_eq!(localized_details_price(&details).as_deref(), Some("免费"));
            details.price_text = Some("Free".into());
            assert_eq!(localized_details_price(&details).as_deref(), Some("免费"));
            details.price_text = Some("¥ 68.00".into());
            assert_eq!(localized_details_price(&details).as_deref(), Some("¥ 68.00"));
            details.price = Some(zero_cent);
            assert_eq!(localized_details_price(&details).as_deref(), Some("免费"));
            details.price = Some(discounted);
            assert_eq!(localized_details_price(&details).as_deref(), Some("¥ 34.00"));

            // Unknown structured data is not a free quote and cannot hide
            // explicit raw or is_free evidence, including blank raw text.
            details.price = Some(missing);
            details.price_text = None;
            details.is_free = false;
            assert_eq!(localized_details_price(&details), None);
            details.price_text = Some("  ".into());
            assert_eq!(localized_details_price(&details), None);
            details.is_free = true;
            assert_eq!(localized_details_price(&details).as_deref(), Some("免费"));
            details.is_free = false;
            details.price_text = Some("Free to Play".into());
            assert_eq!(localized_details_price(&details).as_deref(), Some("免费"));
            details.price_text = Some("¥ 68.00".into());
            assert_eq!(localized_details_price(&details).as_deref(), Some("¥ 68.00"));

            // A positive amount with unknown currency cannot become free.
            details.price = Some(::store::Price { final_: Some(6800), ..Default::default() });
            details.price_text = Some("Free".into());
            details.is_free = true;
            assert_eq!(localized_details_price(&details), None);
            details.price_text = Some("¥ 68.00".into());
            assert_eq!(localized_details_price(&details).as_deref(), Some("¥ 68.00"));
        });
    }
}

#[cfg(test)]
mod soundtrack_tests {
    use super::*;
    use model::InstallState;
    use std::path::Path;

    fn owned(id: model::AppId, kind: &str) -> model::OwnedApp {
        model::OwnedApp { app_id: id, kind: kind.into(), ..Default::default() }
    }

    fn state(apps: Vec<model::OwnedApp>) -> client::State {
        let mut state = client::State::default();
        state.apps = Some(apps.into_iter().map(|app| (app.app_id, app)).collect());
        state
    }

    fn row(id: model::AppId, dir: &Path) -> model::InstalledGame {
        model::InstalledGame {
            app_id: id,
            name: "Track".into(),
            install_dir: dir.to_owned(),
            library: Path::new("/fixture").into(),
            size_on_disk: 2048,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }
    }

    #[test]
    fn soundtrack_app_checks_pics_kind_and_all_local_copies() {
        let common = row(10, Path::new("/fixture/steamapps/common/Same"));
        let music = row(10, Path::new("/fixture/steamapps/music/Same"));
        let mut local = local::LocalState { games: vec![common.clone()], ..Default::default() };

        // PICS music wins even though the manifest row fell back to common.
        assert!(is_soundtrack_app(&state(vec![owned(10, "music")]), &local, 10));
        // A normal game in common stays a game.
        assert!(!is_soundtrack_app(&state(vec![owned(10, "game")]), &local, 10));
        // Offline, no PICS, common-only: path fallback cannot tell it is audio.
        assert!(!is_soundtrack_app(&state(vec![]), &local, 10));
        // Offline, no PICS, real music path: path fallback classifies it.
        local.games = vec![music];
        assert!(is_soundtrack_app(&state(vec![]), &local, 10));
        // ARM keeps the deduplicated game row but all copies live in installations.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            local.games = vec![common];
            local.installations = vec![row(10, Path::new("/fixture/steamapps/music/Same"))];
            assert!(is_soundtrack_app(&state(vec![]), &local, 10));
        }
    }

    #[test]
    fn music_copy_resolves_a_same_named_music_folder() {
        let base = std::env::temp_dir().join(format!("sir-desktop-music-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let common = base.join("steamapps/common/Same");
        let music = base.join("steamapps/music/Same");
        std::fs::create_dir_all(&common).unwrap();
        std::fs::create_dir_all(&music).unwrap();
        let mut common_row = row(10, &common);
        common_row.library = base.clone();
        let local = local::LocalState { games: vec![common_row.clone()], ..Default::default() };
        let music_state = state(vec![owned(10, "music")]);

        let resolved = music_copy(&music_state, &local, 10).expect("owned music resolves the real audio folder");
        assert_eq!(resolved.install_dir, music);
        // A game with the same common row must not resolve audio.
        assert!(music_copy(&state(vec![owned(10, "game")]), &local, 10).is_none());
        assert!(music_copy(&state(vec![]), &local, 10).is_none());

        // Missing music content is never reported as downloaded audio.
        std::fs::remove_dir_all(&music).unwrap();
        assert!(music_copy(&music_state, &local, 10).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
