//! Account, library, friends, home, interface, store and general settings.

use super::*;
use crate::bigpicture::quick_access::steam_offline_switch::{self as transition, Surface};

#[path = "store_discovery.rs"]
mod store_discovery;
#[path = "account/chat_filter.rs"]
pub(super) mod chat_filter;

pub(super) fn consume_store_preferences_back(bp:&mut BigPicture)->bool { store_discovery::consume_back(bp) }
pub(super) fn store_manage_card_content(key:&str)->Option<(String,String)> {
    store_discovery::management_pane(key).map(|pane|(pane.title(),pane.note()))
}

pub(super) const SIZES: [f32; 6] = [0.85, 1.0, 1.15, 1.25, 1.3, 1.5];
pub(super) const SCROLL_SPEEDS: [f32; 7] = [0.75, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0];
pub(super) const DEFAULT_BP_SCALE: f32 = 1.0;
pub(super) const DEFAULT_SCROLL_SPEED: f32 = 2.0;

pub(super) const STATUSES: [PersonaState; 5] = [
    PersonaState::Online,
    PersonaState::Away,
    PersonaState::Busy,
    PersonaState::Invisible,
    PersonaState::Offline,
];

/// Clamp Big Picture interface scale cleanly to its supported bounds.
/// Non-finite or non-positive values fall back to 100% without touching desktop zoom.
pub(crate) fn clamp_bp_scale(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(SIZES[0], SIZES[SIZES.len() - 1])
    } else {
        DEFAULT_BP_SCALE
    }
}

/// Clamp scroll speed multiplier cleanly to its supported Big Picture bounds.
pub(crate) fn clamp_scroll_speed(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(SCROLL_SPEEDS[0], SCROLL_SPEEDS[SCROLL_SPEEDS.len() - 1])
    } else {
        DEFAULT_SCROLL_SPEED
    }
}

pub(super) fn nearest_f32_index(list: &[f32], value: f32) -> usize {
    if list.is_empty() {
        return 0;
    }
    let clamped = if value.is_finite() {
        value.clamp(list[0], list[list.len() - 1])
    } else {
        list[0]
    };
    list.iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - clamped).abs().total_cmp(&(*b - clamped).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0)
}

pub(super) fn step_f32(list: &[f32], now: f32, delta: i32) -> f32 {
    if list.is_empty() {
        return now;
    }
    let idx = nearest_f32_index(list, now);
    list[step_index(list.len(), idx, delta, delta > 1)]
}

pub(crate) fn step_bp_scale(current: f32, delta: i32) -> f32 {
    step_f32(&SIZES, clamp_bp_scale(current), delta)
}

// The manual View row can show an exact, restored value between detents.
// Use its real neighbors for horizontal input, not the nearest detent's neighbors.
fn step_view_scale(current: f32, is_auto: bool, delta: i32) -> Option<f32> {
    match (is_auto, delta) {
        (false, -1) => SIZES.into_iter().rev().find(|&size| size < current),
        (false, 1) => SIZES.into_iter().find(|&size| size > current),
        // Keep Auto transitions and the existing confirm/wrap behavior.
        _ => Some(step_bp_scale(current, delta)),
    }
}

#[cfg(test)]
#[test]
fn w36_view_scale_preserves_exact_125_percent_detent() {
    assert_eq!(SIZES, [0.85, 1.0, 1.15, 1.25, 1.3, 1.5]);
    assert_eq!(SIZES.iter().position(|size| *size == 1.25), Some(3));
    assert_eq!(nearest_f32_index(&SIZES, 1.25), 3);
    assert_eq!(step_bp_scale(1.15, 1), 1.25);
    assert_eq!(step_bp_scale(1.3, -1), 1.25);
    assert_eq!(step_bp_scale(1.25, -1), 1.15);
    assert_eq!(step_bp_scale(1.25, 1), 1.3);
    assert_eq!(clamp_bp_scale(1.25), 1.25);
}

#[cfg(test)]
#[test]
fn w42_manual_view_scale_steps_from_exact_auto_restore() {
    use crate::bigpicture::system::display_ergonomics::ViewScalePreference;

    let restored = ViewScalePreference::Auto { restore: 1.42 }
        .request_auto(false)
        .expect("Auto restores an exact legal manual value");
    assert_eq!(restored, ViewScalePreference::Manual(1.42));
    for (delta, adjacent) in [(-1, 1.3), (1, 1.5)] {
        let stepped = step_view_scale(restored.manual_restore_value(), restored.is_auto(), delta);
        assert_eq!(stepped, Some(adjacent));
        assert_eq!(
            stepped.and_then(|scale| restored.request_manual(scale)),
            Some(ViewScalePreference::Manual(adjacent)),
        );
    }
    assert_eq!(restored.manual_restore_value(), 1.42);
}

#[cfg(test)]
#[test]
fn w42_manual_view_scale_strict_neighbors_and_unchanged_auto_confirm() {
    assert_eq!(step_view_scale(1.37, false, -1), Some(1.3));
    assert_eq!(step_view_scale(1.23, false, 1), Some(1.25));
    assert_eq!(step_view_scale(1.25, false, -1), Some(1.15));
    assert_eq!(step_view_scale(1.25, false, 1), Some(1.3));
    assert_eq!(step_view_scale(0.85, false, -1), None);
    assert_eq!(step_view_scale(0.85, false, 1), Some(1.0));
    assert_eq!(step_view_scale(1.5, false, -1), Some(1.3));
    assert_eq!(step_view_scale(1.5, false, 1), None);
    assert_eq!(step_view_scale(0.85, true, -1), Some(0.85));
    assert_eq!(step_view_scale(1.5, true, 1), Some(1.5));
    assert_eq!(step_view_scale(1.5, false, 2), Some(step_bp_scale(1.5, 2)));
}

pub(crate) fn step_scroll_speed(current: f32, delta: i32) -> f32 {
    step_f32(&SCROLL_SPEEDS, clamp_scroll_speed(current), delta)
}

pub(crate) fn step_button_hints(current: ButtonHintMode, delta: i32) -> ButtonHintMode {
    let modes = ButtonHintMode::ALL;
    let idx = modes.iter().position(|mode| *mode == current).unwrap_or(0);
    modes[step_index(modes.len(), idx, delta, delta > 1)]
}

/// What the library opens on: 0 installed, 1 runs here, 2 everything.
pub(super) fn library_name(v: u8) -> &'static str {
    match v {
        1 => t!("Runs on this computer"),
        2 => t!("All games"),
        _ => t!("Installed"),
    }
}

fn system_language_title(interface: i18n::Lang) -> &'static str {
    match interface {
        i18n::Lang::English => "Select preferred language",
        i18n::Lang::French => "Choisir la langue préférée",
        i18n::Lang::Spanish => "Elige el idioma preferido",
        i18n::Lang::Russian => "Выберите предпочитаемый язык",
        i18n::Lang::SimplifiedChinese => "选择首选语言",
    }
}

fn aurora_language_for_steam_key(key: &str) -> Option<i18n::Lang> {
    i18n::Lang::ALL.into_iter().find(|lang| lang.steam_name() == key)
}

// Endonyms for the client's runtime catalog. The five Aurora interface locales
// keep using the same native names as the separate General setting.
fn steam_language_endonym(key: &'static str) -> &'static str {
    if let Some(lang) = aurora_language_for_steam_key(key) {
        return lang.native_name();
    }
    match key {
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
        "portuguese" => "Português (Portugal)",
        "brazilian" => "Português (Brasil)",
        "romanian" => "Română",
        "latam" => "Español (Latinoamérica)",
        "swedish" => "Svenska",
        "thai" => "ไทย",
        "turkish" => "Türkçe",
        "ukrainian" => "Українська",
        "vietnamese" => "Tiếng Việt",
        _ => key,
    }
}

fn system_language_choice(current: usize, change: ChoiceChange) -> Option<(&'static str, Option<i18n::Lang>)> {
    let keys = client::game_language::PLATFORM;
    let next = change.index(keys.len(), current);
    let key = *keys.get(next)?;
    (next != current).then(|| (key, aurora_language_for_steam_key(key)))
}

fn known_system_language(raw: Option<&str>) -> Option<&'static str> {
    let raw=raw?;
    client::game_language::PLATFORM.iter().copied().find(|&key|key==raw)
}

fn system_language_receipt_current(
    interface:i18n::Lang, preferred:Option<&str>, generation:u64,
    live_interface:i18n::Lang, ipc:Option<&str>, saved:Option<&str>, live_generation:u64,
)->bool{
    generation!=u64::MAX && generation==live_generation && interface==live_interface
        && preferred==known_system_language(ipc) && preferred==known_system_language(saved)
}

/// A runtime preference is not proof that Aurora switched its interface.
fn system_language_note(interface: i18n::Lang, preferred: Option<&str>) -> String {
    let Some(key) = preferred.filter(|&key| key != interface.steam_name()) else {
        return String::new();
    };
    let current = interface.native_name();
    let untranslated = aurora_language_for_steam_key(key).is_none();
    // Like the row title, use the frame's actual locale, not the runtime key.
    let (label, reason) = match interface {
        i18n::Lang::English => ("Aurora UI: ", ". Preferred language not translated."),
        i18n::Lang::French => ("Interface Aurora : ", ". Langue préférée non traduite."),
        i18n::Lang::Spanish => ("Interfaz de Aurora: ", ". Idioma preferido sin traducir."),
        i18n::Lang::Russian => ("Интерфейс Aurora: ", ". Нет перевода для выбранного языка."),
        i18n::Lang::SimplifiedChinese => ("Aurora 界面：", "。首选语言暂无界面翻译。"),
    };
    format!("{label}{current}{}", if untranslated { reason } else { "" })
}

pub(super) fn system_language_row_for(interface: i18n::Lang, preferred: Option<&str>) -> Row {
    let keys = client::game_language::PLATFORM;
    let preferred=known_system_language(preferred);
    let generation=super::security::personal_action_generation();
    let current = preferred
        .and_then(|key| keys.iter().position(|&candidate| candidate == key))
        .or_else(|| keys.iter().position(|&key| key == interface.steam_name()))
        .unwrap_or(0);
    choice(
        "gen-lang",
        system_language_title(interface),
        &system_language_note(interface, preferred),
        steam_language_endonym(keys[current]).to_owned(),
        current == 0,
        current + 1 == keys.len(),
        keyed_menu_step(
            keys.iter().map(|&key| (key.to_owned(), steam_language_endonym(key).to_owned())),
            Some(current),
            move |bp, f, ctx, change| {
                // This is the machine's selected runtime language, not
                // a Steam account preference. Do not apply a stale painted
                // action after login/link, locale or preference replacement.
                if !bp.active || bp.page()!=Page::Settings || bp.settings.section!=SYSTEM
                    || f.app.demo || f.app.exiting || bp.pin_modal_open()
                    || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
                    || ctx.current_pass_index()!=0 || ctx.will_discard()
                    || !crate::bigpicture::handoff::focused(ctx)
                    || !system_language_receipt_current(interface,preferred,generation,i18n::language(),
                        client::ipc::preferred_steam_ui_language(),f.app.prefs.steam_ui_language.as_deref(),
                        super::security::personal_action_generation()){
                    return;
                }
                let Some((key, translated)) = system_language_choice(current, change) else { return };
                f.app.prefs.steam_ui_language = Some(key.to_owned());
                client::ipc::set_preferred_steam_ui_language(Some(key));
                // A valid Steam runtime language may have no Aurora UI
                // translation. Do not replace the existing UI locale or touch
                // the separate per-game preference in that case.
                if let Some(next) = translated {
                    f.actions.push(Action::SetLanguage(next.code().into()));
                }
                ctx.request_repaint();
            },
        ),
    )
}

pub(super) fn interface_language_row(steam_system: bool) -> Row {
    let lang = i18n::language();
    if steam_system {
        return system_language_row_for(lang, client::ipc::preferred_steam_ui_language());
    }
    let langs = i18n::Lang::ALL;
    let lang_idx = langs.iter().position(|l| *l == lang).unwrap_or(0);
    choice("gen-lang", t!("Language"), "", lang.native_name().to_string(),
        lang_idx == 0, lang_idx + 1 >= langs.len(),
        menu_step(langs.map(i18n::Lang::native_name), Some(lang_idx), move |_, f, _, change| {
            let next = langs[change.index(langs.len(), lang_idx)];
            f.actions.push(Action::SetLanguage(next.code().into()));
        }))
}

#[test]
fn w51_system_language_rejects_stale_generation_and_different_readback_sources() {
    let en=i18n::Lang::English;
    let fr=i18n::Lang::French;
    let matched=|ipc,saved,generation|system_language_receipt_current(en,Some("latam"),5,en,ipc,saved,generation);
    assert!(matched(Some("latam"),Some("latam"),5));
    assert!(!matched(Some("latam"),Some("latam"),6));
    assert!(!matched(Some("english"),Some("latam"),5));
    assert!(!matched(Some("latam"),None,5));
    assert!(!system_language_receipt_current(en,Some("latam"),5,fr,Some("latam"),Some("latam"),5));
    assert!(!system_language_receipt_current(en,None,u64::MAX,en,None,None,u64::MAX));
    assert!(system_language_receipt_current(en,None,5,en,None,Some("invalid"),5));
}

#[test]
fn w50_system_language_row_keeps_the_full_runtime_catalog_and_local_locale_independent() {
    let keys = client::game_language::PLATFORM;
    let chinese = i18n::Lang::SimplifiedChinese;
    let Row::Choice { key, label, note, value, step, .. } =
        system_language_row_for(chinese, Some("latam"))
    else {
        panic!("expected the real System language choice");
    };
    let menu = step.menu.expect("language picker has a real menu");
    let current = menu.selected.expect("preserved Steam preference");
    assert_eq!((key.as_str(), label.as_str(), note.as_str()), ("gen-lang", "选择首选语言", "Aurora 界面：简体中文。首选语言暂无界面翻译。"));
    assert_eq!(value, "Español (Latinoamérica)");
    assert_eq!(menu.entries[current].0, "latam");
    assert!(menu.entries.iter().map(|(key, _)| key.as_str()).eq(keys.iter().copied()));
    assert_eq!(menu.entries.iter().map(|(_, label)| label).collect::<std::collections::HashSet<_>>().len(), keys.len());
    assert!(menu.entries.iter().all(|(key, label)| label != key && !label.is_empty()));
    let french = keys.iter().position(|&key| key == "french").unwrap();
    let japanese = keys.iter().position(|&key| key == "japanese").unwrap();
    assert_eq!(system_language_choice(current, ChoiceChange::Pick(current)), None);
    assert_eq!(system_language_choice(current, ChoiceChange::Pick(keys.len())), None);
    assert_eq!(system_language_choice(current, ChoiceChange::Pick(japanese)), Some(("japanese", None)));
    assert_eq!(system_language_choice(current, ChoiceChange::Pick(french)), Some(("french", Some(i18n::Lang::French))));
    let Row::Choice { label, value, step, .. } =
        system_language_row_for(i18n::Lang::French, Some("french"))
    else {
        panic!("expected the same System language choice after the supported locale changes");
    };
    assert_eq!(label, "Choisir la langue préférée");
    assert_eq!(value, "Français");
    assert_eq!(step.menu.unwrap().selected, Some(french));

    for preferred in [None, Some("invalid")] {
        let Row::Choice { value, step, .. } = system_language_row_for(chinese, preferred) else {
            panic!("expected the System language choice");
        };
        let menu = step.menu.unwrap();
        assert_eq!(value, "简体中文");
        assert_eq!(menu.entries[menu.selected.unwrap()].0, "schinese");
    }
}

#[test]
fn w53_system_preferred_locale_readout_preserves_real_ui_and_saved_runtime_key() {
    let keys = client::game_language::PLATFORM;
    let japanese = keys.iter().position(|&key| key == "japanese").unwrap();
    let expected = [
        (i18n::Lang::English, "Aurora UI: English", ". Preferred language not translated."),
        (i18n::Lang::French, "Interface Aurora : Français", ". Langue préférée non traduite."),
        (i18n::Lang::Spanish, "Interfaz de Aurora: Español", ". Idioma preferido sin traducir."),
        (i18n::Lang::Russian, "Интерфейс Aurora: Русский", ". Нет перевода для выбранного языка."),
        (i18n::Lang::SimplifiedChinese, "Aurora 界面：简体中文", "。首选语言暂无界面翻译。"),
    ];
    for (lang, actual, reason) in expected {
        let language = lang.steam_name();
        let start = keys.iter().position(|&key| key == language).unwrap();
        let Row::Choice { key, note, value, .. } = system_language_row_for(lang, Some(language))
        else { panic!("native first choice"); };
        assert_eq!(key, "gen-lang");
        assert_eq!(value, lang.native_name());
        assert!(note.is_empty(), "a matching choice must keep the original face");
        assert_eq!(system_language_choice(japanese, ChoiceChange::Pick(start)), Some((language, Some(lang))));

        // Use the actual Prefs serialization. No process-wide preferences or
        // account/host data are written. Restoring the runtime key does not
        // imply a new translated Aurora interface.
        let (runtime, translation) = system_language_choice(start, ChoiceChange::Pick(japanese)).unwrap();
        assert!(translation.is_none());
        let mut prefs = crate::app::Prefs::default();
        prefs.language = Some(lang.code().to_owned());
        prefs.steam_ui_language = Some(runtime.to_owned());
        let saved = serde_json::to_string(&prefs).unwrap();
        let decoded: crate::app::Prefs = serde_json::from_str(&saved).unwrap();
        let current = decoded.language.as_deref().and_then(i18n::Lang::from_code).unwrap();
        let readback = decoded.steam_ui_language.as_deref();
        let Row::Choice { key, value, note, step, .. } = system_language_row_for(current, readback)
        else { panic!("reopened native first choice"); };
        assert_eq!(key, "gen-lang");
        assert_eq!(value, "日本語");
        assert_eq!(note, format!("{actual}{reason}"));
        let menu = step.menu.unwrap();
        assert_eq!(menu.entries[menu.selected.unwrap()].0, "japanese");
        assert_eq!(system_language_choice(japanese, ChoiceChange::Pick(japanese)), None);
        assert!(system_language_receipt_current(current, Some(runtime), 9, current, readback, readback, 9));
        assert!(!system_language_receipt_current(current, Some(language), 9, current, readback, readback, 9));
        assert!(!system_language_receipt_current(current, Some(runtime), 8, current, readback, readback, 9));

        // General can independently set another translated interface. A
        // supported runtime mismatch reports the actual UI but no absence.
        let other = if lang == i18n::Lang::French { "english" } else { "french" };
        let Row::Choice { note, .. } = system_language_row_for(lang, Some(other)) else { panic!() };
        assert_eq!(note, actual);
        let Row::Choice { note, .. } = system_language_row_for(lang, Some("invalid")) else { panic!() };
        assert!(note.is_empty(), "unknown values follow the real locale fallback");
    }
}

#[test]
fn w53_system_preferred_locale_readout_fits_native_selector_at_100_and_150_percent() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    for view_scale in [1.0, 1.5] {
        for lang in i18n::Lang::ALL {
            let mut checks = Vec::new();
            let mut frame = ctx.run_ui(
                egui::RawInput { screen_rect: Some(view), ..Default::default() },
                |ui| {
                    checks.clear();
                    let Row::Choice { key, label, note, value, step, .. } =
                        system_language_row_for(lang, Some("japanese")) else { panic!() };
                    let (label_rows, note_rows) = dropdowns::choice_text_row_limits(
                        SYSTEM, &key, step.menu.is_some(), false, false,
                    );
                    for width in [590.0, 1007.0] {
                        let p = ui.painter();
                        let plan = dropdowns::settings_dropdown_layout(width, view_scale,
                            dropdowns::settings_dropdown_preferred_width(&key, 0.0, view_scale));
                        let cols = plan.columns;
                        let room = cols.label_right - cols.label_left;
                        let subtitle = layout_wrapped(p, &note, w::font(12.0 * view_scale),
                            Color32::WHITE, room, note_rows);
                        let title = layout_wrapped(p, &label, w::font(16.0 * view_scale),
                            Color32::WHITE, room, label_rows);
                        let gap = dropdowns::settings_dropdown_note_gap(false, view_scale);
                        let row_height = steam_field_height(title.size().y, subtitle.size().y, true, view_scale);
                        let row = Rect::from_min_size(pos2(48.0, 88.0), vec2(width, row_height));
                        let face = dropdowns::settings_dropdown_box(row, plan.paint_scale, cols);
                        let text_height = title.size().y + gap + subtitle.size().y;
                        let top = pos2(row.left() + cols.label_left, row.center().y - text_height * 0.5);
                        let pos = top + vec2(0.0, title.size().y + gap);
                        checks.push((
                            width,
                            !title.elided && !subtitle.elided && title.job.text == label && subtitle.job.text == note,
                            top.x + title.size().x.max(subtitle.size().x) <= face.left() - 1.0,
                            top.y >= row.top() && pos.y + subtitle.size().y <= row.bottom(),
                            row.contains_rect(face) && face.height() >= 40.0,
                        ));
                        p.galley(top, title, Color32::WHITE);
                        p.galley(pos, subtitle, Color32::WHITE);
                        dropdowns::paint_settings_dropdown_box(p, face, &value, false, plan.paint_scale);
                    }
                },
            );
            textures.finish(&mut frame);
            assert_eq!(checks.len(), 2);
            for (width, complete, separate, inside, target) in checks {
                let case = format!("{lang:?} at {view_scale}x, width {width}");
                assert!(complete, "truncated locale readout for {case}");
                assert!(separate, "text overlaps the selector for {case}");
                assert!(inside, "text exceeds the row for {case}");
                assert!(target, "selector outside row or too small for {case}");
            }
        }
    }
}

// Settings controls belong to the launcher model, not to a particular screenshot geometry.
// W12's fallback painter must expose the same semantic rows and focus order.
pub(super) fn w198_home_controls(list_rows: &mut Vec<Row>, large_art: bool, updates_only: bool) {
    // Preserve the real store/news/manager closures and the account guard on Hidden Games.
    list_rows.insert(0, toggle("gap7-home-art", t!("Large artwork mode"),
        t!("Show a large game artwork backdrop on Home."),
        large_art, act(|_, f, _| f.app.prefs.bp_home_large_art = !f.app.prefs.bp_home_large_art)));
    if let Some(Row::Toggle { note, .. }) = list_rows.iter_mut()
        .find(|r| matches!(r, Row::Toggle { key, .. } if key == "home-store-recs")) { note.clear(); }
    if let Some(i) = list_rows.iter().position(|r| matches!(r, Row::Toggle { key, .. } if key == "lib-whats-new")) {
        // Update filtering and visibility are distinct. Keep the existing visibility switch reachable.
        let visibility = list_rows.remove(i);
        list_rows.insert(i, toggle("gap7-news-updates", t!("Only show product updates in What's New"), "", updates_only,
            act(|_, f, _| f.app.prefs.bp_home_updates_only = !f.app.prefs.bp_home_updates_only)));
        list_rows.push(visibility);
    }
}

pub(super) fn local_home_news_row(on: bool, action: Act, home_scope: bool) -> Row {
    let note = if home_scope {
        t!("Show recent news from the games you play on Aurora Home.")
    } else {
        t!("Show recent news from the games you play on the library home.")
    };
    toggle("lib-whats-new", t!("Show What's new"), note, on, action)
}

pub(super) fn library_product_row() -> Row {
    Row::Button {
        key: "library-activate".into(), icon: icons::KEY, label: t!("Activate a product…").into(),
        danger: false, checked: false,
        act: act(|bp, f, ctx| {
            let open_keyboard = gap7_unit(bp, ctx, f).is_some();
            bp.open_activate_product(f.app.state.steam_id, ctx.cumulative_frame_nr());
            if open_keyboard { bp.activate_product.defer_gap7_osk(); }
        }),
    }
}

pub(super) fn hidden_manager_row(owner: model::SteamId, available: bool) -> Row {
    if !available || owner == 0 {
        return Row::Info { label: t!("Hidden Games").into(), value: t!("Unavailable").into() };
    }
    Row::Button {
        key: "manage-hidden-games".into(), icon: icons::EYE, label: t!("Hidden Games").into(),
        danger: false, checked: false,
        act: act(move |bp, f, _| {
            if !bp.in_game() && !f.app.demo && crate::offline_ui::matches_session(&f.app.state, Some(owner)) {
                bp.open(Page::HiddenGames(owner), f.now);
            }
        }),
    }
}

pub(super) fn ensure_library_product_row(rows: &mut Vec<Row>) {
    // An installation with the settings bridge may already expose this same modal.
    if !rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "library-activate")) {
        rows.push(library_product_row());
    }
}

/// The same stored ViewScalePreference and confirmed writer serve QAM,
/// Display and Interface. Settings can preview locally before asking to save.
pub(super) fn view_scale_row(bp: &BigPicture, f: &Frame, scope: Option<&egui::Context>) -> Row {
    use crate::bigpicture::system::display_ergonomics::ViewScalePreference;
    let observed = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale);
    let paint = scope.map(|ctx| display::ScaleRowPaint::capture(bp, ctx));
    let shown = paint.and_then(|p| p.preview).and_then(|draft| draft.view())
        .map(|(_, candidate)| candidate).or(observed);
    let bp_scale = shown.map_or(DEFAULT_BP_SCALE, ViewScalePreference::manual_restore_value);
    let is_auto = shown.is_some_and(ViewScalePreference::is_auto);
    if observed.is_none() || f.app.demo || f.app.exiting {
        return Row::Info { label: t!("Interface size").into(), value: t!("Unavailable").into() };
    }
    let accessibility = paint.is_some() && bp.settings.section == ACCESSIBILITY;
    let run = move |bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, change: ChoiceChange| {
        let Some(expected) = observed else { return; };
        let Some(current) = shown else { return; };
        let next = if accessibility {
            accessibility_view_change(current, change)
        } else {
            let manual = match change {
                ChoiceChange::Step(delta) => step_view_scale(bp_scale, is_auto, delta),
                ChoiceChange::Pick(i) => SIZES.get(i).copied(),
            };
            manual.and_then(|v| current.request_manual(v))
        };
        if let Some(next) = next {
            if let Some(paint) = paint {
                display::stage_view_scale(bp, f, ctx, expected, next, paint);
            } else {
                crate::bigpicture::quick_access::apply_view_scale_preference(bp, f, ctx, expected, next);
            }
        }
    };
    // Only this row lets a directed adjustment leave Auto. Display retains
    // its separate Auto switch and disabled manual rail while Auto is on.
    if accessibility {
        return accessibility_view_slider(shown.expect("observed read confirmed"), StepAct { menu: None, run: Box::new(run) });
    }
    if paint.is_some() && bp.settings.section == DISPLAY {
        return display_view_slider(bp_scale, is_auto, StepAct { menu: None, run: Box::new(run) });
    }
    let at_start = step_view_scale(bp_scale, is_auto, -1).is_none();
    let at_end = step_view_scale(bp_scale, is_auto, 1).is_none();
    let note = if is_auto {
        display::auto_view_scale_status(scope.and_then(display::rendered_settings_scale), bp_scale)
    } else {
        t!("Scales the launcher layout without changing the accessibility text size.").to_owned()
    };
    choice(
        "gen-scale", t!("Interface size"), &note,
        if is_auto { t!("Automatic").into() } else { format!("{}%", (bp_scale * 100.0).round() as u32) },
        at_start, at_end,
        menu_step(SIZES.map(|size| format!("{}%", (size * 100.0).round() as u32)),
            (!is_auto).then(|| SIZES.iter().position(|size| *size == bp_scale)).flatten(), run),
    )
}

fn accessibility_view_change(
    view: crate::bigpicture::system::display_ergonomics::ViewScalePreference, change: ChoiceChange,
) -> Option<crate::bigpicture::system::display_ergonomics::ViewScalePreference> {
    let manual = match change {
        ChoiceChange::Step(delta @ (-1 | 1)) => step_view_scale(view.manual_restore_value(), false, delta)?,
        ChoiceChange::Pick(i) => *SIZES.get(i)?,
        _ => return None,
    };
    view.request_manual(manual)
}

pub(super) fn accessibility_view_slider(view: crate::bigpicture::system::display_ergonomics::ViewScalePreference, step: StepAct) -> Row {
    // Even while Auto is active this rail edits the confirmed manual target,
    // not the responsive screen's current multiplier. No edit on paint or A.
    // Keep the native single-header card without a fabricated second note line;
    // Display owns the Auto switch description and Reader speaks the live status.
    let restore = view.manual_restore_value();
    let mut row = display_view_slider(restore, false, step);
    if let Row::Choice { label, note, value, wide_slider: Some(slider), .. } = &mut row {
        *label = display::accessibility_view_label();
        note.clear();
        slider.kind = WideSliderKind::AccessibilityViewScale;
        if view.is_auto() {
            *value = t!("Automatic").into();
        }
    }
    row
}

// Preserve a legacy value between the actual neighbours of the six uneven percentages.
pub(super) fn view_slider_fraction(current: f32) -> f32 {
    let last = SIZES.len() - 1;
    let lower = SIZES.partition_point(|&size| size < current).saturating_sub(1).min(last - 1);
    let along = (current - SIZES[lower]) / (SIZES[lower + 1] - SIZES[lower]);
    (lower as f32 + along) / last as f32
}

fn display_view_slider(current: f32, auto: bool, step: StepAct) -> Row {
    let last = SIZES.len() - 1;
    let fraction = view_slider_fraction(current);
    let row = choice("gen-scale", t!("Interface size"), "", format!("{}%", (current * 100.0).round() as u32),
        current <= SIZES[0], current >= SIZES[last], step);
    use_wide_slider(row, WideSlider { kind: WideSliderKind::ViewScale, steps: SIZES.len(), enabled: !auto }, fraction)
}

#[test]
fn w51_display_view_slider_round_trips_all_manual_detents_and_legacy_values() {
    let field = egui::Rect::from_min_size(egui::pos2(10., 20.), egui::vec2(500., 28.));
    for (i, current) in SIZES.into_iter().enumerate() {
        let Row::Choice { wide_slider: Some(slider), step, value, at_start, at_end,
            slider_fraction: Some(fraction), .. } = display_view_slider(current, false, step_act(|_,_,_,_| {}))
            else { panic!("expected native display slider") };
        assert!(step.menu.is_none() && slider.enabled);
        assert_eq!(slider.kind, WideSliderKind::ViewScale);
        assert_eq!(value, format!("{}%", [85,100,115,125,130,150][i]));
        assert_eq!((at_start, at_end), (i == 0, i == 5));
        assert!((fraction - i as f32 / 5.).abs() < 1e-5);
        assert_eq!(step_view_scale(current, false, 1), SIZES.get(i+1).copied());
        assert_eq!(step_view_scale(current, false, -1), i.checked_sub(1).map(|j| SIZES[j]));
        let travel = primitives::compute_sp_slider_geometry(field, fraction, 1.).track;
        for j in 0..6 {
            let x = travel.left() + travel.width() * j as f32 / 5.;
            assert_eq!(settings_wide_slider_pick(slider, Some(fraction), field, 1., x), (i != j).then_some(j));
        }
    }
    let Row::Choice { slider_fraction: Some(fraction), value, .. } =
        display_view_slider(1.23, false, step_act(|_,_,_,_| {})) else { unreachable!() };
    assert_eq!(value, "123%");
    assert!((0.4..0.6).contains(&fraction));
}

#[test]
fn w52_accessibility_view_manual_detents_default_and_auto_do_not_alias_text() {
    use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
    let field = egui::Rect::from_min_size(egui::pos2(10., 20.), egui::vec2(500., 28.));
    for (i, manual) in SIZES.into_iter().enumerate() {
        let saved = View::Manual(manual);
        let Row::Choice { label, note, value, wide_slider: Some(slider), slider_fraction: Some(fraction),
            at_start, at_end, .. } = accessibility_view_slider(saved, step_act(|_,_,_,_| {}))
            else { panic!("actual Accessibility view slider") };
        assert_eq!(label, display::accessibility_view_label());
        assert!(note.is_empty());
        assert_eq!(value, format!("{}%", (manual * 100.0).round() as u32));
        assert_eq!(slider.kind, WideSliderKind::AccessibilityViewScale);
        assert_eq!(slider.steps, SIZES.len());
        assert!(slider.enabled);
        assert_eq!((at_start, at_end), (i == 0, i + 1 == SIZES.len()));
        assert!((fraction - i as f32 / (SIZES.len() - 1) as f32).abs() < 1e-5);
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let travel = primitives::compute_sp_slider_geometry(field, fraction, scale).track;
            for j in 0..SIZES.len() {
                let x = travel.left() + travel.width() * j as f32 / (SIZES.len() - 1) as f32;
                assert_eq!(settings_wide_slider_pick(slider, Some(fraction), field, scale, x),
                    (i != j).then_some(j));
            }
        }
        let auto = saved.request_auto(true).unwrap();
        let Row::Choice { value, note, wide_slider: Some(editable), slider_fraction, at_start, at_end, .. } =
            accessibility_view_slider(auto, step_act(|_,_,_,_| {})) else { unreachable!() };
        assert_eq!(value, t!("Automatic")); // never label the saved manual target as active
        assert!(note.is_empty()); // no fabricated second line on the official Accessibility scale card
        assert!(editable.enabled);
        assert_eq!(slider_fraction, Some(fraction));
        assert_eq!((at_start, at_end), (i == 0, i + 1 == SIZES.len()));
        for zoom in [1.0, 1.25, 1.5] {
            let travel = primitives::compute_sp_slider_geometry(field, fraction, zoom).track;
            for j in 0..SIZES.len() {
                let x = travel.left() + travel.width() * j as f32 / 5.0;
                let selected = settings_wide_slider_pick(editable, slider_fraction, field, zoom, x);
                assert_eq!(selected.and_then(|j| accessibility_view_change(auto, ChoiceChange::Pick(j))),
                    (j != i).then_some(View::Manual(SIZES[j])));
            }
        }
        assert_eq!(auto.request_auto(false), Some(saved));
    }
    assert!((view_slider_fraction(DEFAULT_BP_SCALE) - 0.2).abs() < 1e-5);
    let Row::Choice { note, value, slider_fraction: Some(fraction), .. } =
        accessibility_view_slider(View::Manual(1.42), step_act(|_,_,_,_| {})) else { unreachable!() };
    assert!(note.is_empty());
    assert_eq!(value, "142%");
    assert!((0.8..1.0).contains(&fraction));
}

#[test]
fn m27e_accessibility_auto_to_manual_preserves_exact_restore_and_neighbors() {
    use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;

    let saved = View::Manual(1.42);
    let auto = saved.request_auto(true).unwrap();
    // D-pad directions use the actual neighbors of a non-detent restore;
    // pointer picks use actual detents. No confirm-only or invalid edit.
    for (change, next) in [(ChoiceChange::Step(-1), 1.3), (ChoiceChange::Step(1), 1.5),
        (ChoiceChange::Pick(1), 1.0), (ChoiceChange::Pick(3), 1.25)] {
        let manual = accessibility_view_change(auto, change).unwrap();
        assert_eq!(manual, View::Manual(next));
        assert_eq!(manual.request_auto(true).unwrap().request_auto(false), Some(manual));
        assert_eq!(auto.request_auto(false), Some(saved)); // cancelling does not consume the restore
    }
    assert_eq!(accessibility_view_change(auto, ChoiceChange::Step(0)), None);
    assert_eq!(accessibility_view_change(auto, ChoiceChange::Step(2)), None);
    assert_eq!(accessibility_view_change(auto, ChoiceChange::Pick(SIZES.len())), None);
}

/// Shared host rows: no new preference names, backend or duplicated mutation.
pub(super) fn local_interface_rows(bp: &BigPicture, f: &Frame, saved_scroll_speed: f32, smooth_scroll: bool) -> [Row; 6] {
    let scroll_speed = clamp_scroll_speed(saved_scroll_speed);
    let scroll_idx = nearest_f32_index(&SCROLL_SPEEDS, scroll_speed);
    [
        view_scale_row(bp, f, None),
        toggle(
            "gen-instant-menus",
            t!("Instant menus"),
            t!("Skip slide animations for the main and quick access menus, including in games."),
            f.app.prefs.bigpicture_instant_menus,
            act(|_, f, _| f.app.prefs.bigpicture_instant_menus = !f.app.prefs.bigpicture_instant_menus),
        ),
        toggle(
            "gen-nav-sounds",
            t!("UI navigation sounds"),
            t!("Play subtle audio cues when moving focus, confirming, going back, or switching tabs."),
            f.app.prefs.ui_nav_sounds,
            act(|_, f, ctx| {
                f.app.prefs.ui_nav_sounds = !f.app.prefs.ui_nav_sounds;
                crate::bigpicture::nav_sound::publish_ui_sounds_preference(ctx, f.app.prefs.ui_nav_sounds);
            }),
        ),
        interface_language_row(false),
        choice(
            "gen-scroll",
            t!("Scroll speed"),
            t!("How far the mouse wheel and touchpad scroll."),
            format!("{:.2}×", scroll_speed),
            scroll_idx == 0,
            scroll_idx + 1 >= SCROLL_SPEEDS.len(),
            menu_step(SCROLL_SPEEDS.map(|speed| format!("{speed:.2}×")), SCROLL_SPEEDS.iter().position(|speed| *speed == scroll_speed), |_, f, _, change| {
                let next = {
                    let flags = f.app.shared_flags();
                    let mut l = flags.lock().unwrap_or_else(|e| e.into_inner());
                    l.scroll_speed = match change {
                        ChoiceChange::Step(delta) => step_scroll_speed(l.scroll_speed, delta),
                        ChoiceChange::Pick(i) => SCROLL_SPEEDS[i],
                    };
                    l.scroll_speed
                };
                f.app.prefs.scroll_speed = next;
            }),
        ),
        toggle(
            "gen-smooth-scroll",
            t!("Smooth scrolling"),
            t!("Glide each mouse wheel step over a few frames. Off: the page jumps the whole step at once."),
            smooth_scroll,
            act(|_, f, _| {
                let next = {
                    let flags = f.app.shared_flags();
                    let mut l = flags.lock().unwrap_or_else(|e| e.into_inner());
                    l.smooth_scroll = !l.smooth_scroll;
                    l.smooth_scroll
                };
                f.app.prefs.smooth_scroll = next;
            }),
        ),
    ]
}

fn library_remote_play_fallback(steam_skin: bool, launcher: bool) -> Option<Row> {
    // The Steam launcher has its own read-only Remote Play settings page.
    // Keep the existing notice only on surfaces without that destination.
    (!super::gap1a::has_semantic_rows(steam_skin, launcher)).then(|| Row::Info {
        label: crate::bigpicture::remote_play::settings_title().into(),
        value: crate::bigpicture::remote_play::settings_short_status().into(),
    })
}

pub(super) fn library_rows(bp: &mut BigPicture, f: &mut Frame, flags: AppFlags) -> Vec<Row> {
    let v = f.app.prefs.bigpicture_library.min(2) as usize;
    let mut out = vec![
        choice(
            "lib-opens-on",
            t!("Library opens on"),
            "",
            library_name(v as u8).to_string(),
            v == 0,
            v == 2,
            menu_step((0u8..3).map(library_name), Some(v), |bp, f, _, change| {
                let cur = f.app.prefs.bigpicture_library.min(2) as usize;
                let next = change.index(3, cur) as u8;
                f.app.prefs.bigpicture_library = next;
                bp.installed_only = None;
            }),
        ),
        toggle(
            "lib-cloud",
            t!("Steam Cloud"),
            t!("Enable Steam Cloud for games that support it. Each game can also be turned off in its Properties."),
            flags.cloud,
            flag(|x| &mut x.cloud),
        ),
        local_home_news_row(flags.show_whats_new, flag(|x| &mut x.show_whats_new), false),
    ];
    out.extend(library_remote_play_fallback(bp.is_steam_skin(), !bp.in_game()));
    out.push(library_product_row());
    let expected = crate::offline_ui::current_pending(&f.app.state).map(|(key, _)| key);
    let rows = crate::offline_ui::pending_save_rows(&f.app.state, &f.app.local);
    if crate::offline_ui::session_owner(&f.app.state).is_some() {
        if let Some(value) = crate::offline_ui::pending_save_summary(f.app.state.cloud_pending_readout()) {
            out.push(Row::Info { label: t!("Pending cloud saves").into(), value });
        }
        if !bp.in_game() && !f.app.demo && !bp.is_surface_pin_restricted(super::family_pin::RestrictedSurface::Settings)
            && let Some(key) = client::failed_cloud_pending_key(&f.app.state)
        {
            let visit = bp.page_focus_epoch;
            out.push(action_row("library-cloud-pending-retry", icons::REFRESH, t!("Cloud"),
                act(move |bp, f, ctx| {
                    if !bp.in_game() && bp.page_focus_epoch == visit && !f.app.demo
                        && !bp.is_surface_pin_restricted(super::family_pin::RestrictedSurface::Settings)
                        && super::security::personal_settings_front(bp, f, ctx, super::LIBRARY)
                        && client::failed_cloud_pending_key(&f.app.state) == Some(key) {
                        bp.open_settings_at(super::CLOUD_READOUT, f.now);
                    }
                })));
        }
    }
    for row in rows {
        let id = row.app;
        if let Some(note) = row.note.or_else(|| bp.in_game().then(|| t!("Available in the launcher"))) {
            out.push(Row::Info { label: row.label, value: note.into() });
        } else {
            out.push(Row::Button {
                key: format!("pending-save-{id}"),
                icon: icons::CLOUD_CHECK,
                label: format!("{} · {}", t!("Manage"), row.label),
                danger: false,
                checked: false,
                act: act(move |bp, f, _| {
                    if !bp.in_game() && expected.is_some_and(|key|
                        crate::offline_ui::owns_pending_save(&f.app.state, key, id))
                        && crate::offline_ui::pending_save_rows(&f.app.state, &f.app.local)
                            .iter().any(|row| row.app == id && row.note.is_none())
                    {
                        bp.open(Page::GameManage(id), f.now);
                    }
                }),
            });
        }
    }
    out.push(hidden_manager_row(f.app.state.steam_id, !bp.in_game() && !f.app.demo));
    ensure_library_product_row(&mut out);
    out
}

fn friends_pref_toggle(
    key: &'static str,
    label: &str,
    note: &str,
    on: bool,
    value: fn(&mut crate::app::Prefs) -> &mut bool,
) -> Row {
    toggle(key, label, note, on, act(move |_, f, ctx| {
        let value = value(&mut f.app.prefs);
        *value = !*value;
        ctx.request_repaint();
    }))
}

pub(super) fn friends_preference_rows(prefs: &crate::app::Prefs) -> Vec<Row> {
    // The example is synthetic and updates from the same preference as both
    // friend lists; it must never substitute an actual account or friend.
    let name = t!("Example friend");
    let preview = if prefs.friends_nickname_parens {
        format!("{name} ({})", t!("Nickname"))
    } else {
        name.into()
    };
    let example = t!("Example: {name}", name = preview);
    vec![
        friends_pref_toggle("friends-nickname-parens", t!("Show nicknames in parentheses"), &example,
            prefs.friends_nickname_parens, |p| &mut p.friends_nickname_parens),
        friends_pref_toggle("friends-group-by-game", t!("Group friends by game"), "",
            prefs.friends_group_by_game, |p| &mut p.friends_group_by_game),
        friends_pref_toggle("friends-sort-status", t!("Sort friends by online status"), "",
            prefs.friends_sort_status, |p| &mut p.friends_sort_status),
        friends_pref_toggle("friends-ignore-away-sort", t!("Ignore away status when sorting friends"), "",
            prefs.friends_ignore_away_sort, |p| &mut p.friends_ignore_away_sort),
        friends_pref_toggle("friends-compact",
            &i18n::steam_loc_or("#FriendSettings_CompactFriendsList","Compact friends list & chat view"), "",
            prefs.friends_compact, |p| &mut p.friends_compact),
        friends_pref_toggle("friends-qam-compact", t!("Compact friends in Quick Access"), "",
            prefs.qam_friends_compact, |p| &mut p.qam_friends_compact),
    ]
}

pub(super) fn apply_chat_font_choice(prefs:&mut crate::app::Prefs,
    before:crate::app::ChatFontSize, next:crate::app::ChatFontSize)->bool
{
    if prefs.chat_font_size!=before || next==before {return false;}
    prefs.chat_font_size=next;
    true
}

fn chat_font_size_row(prefs: &crate::app::Prefs) -> Row {
    use crate::app::ChatFontSize as Size;
    let before = prefs.chat_font_size;
    let options = Size::ALL.map(|size| {
        let (token,fallback) = match size {
            Size::Small => ("#FriendSetting_ChatFontSmall","Small"),
            Size::Default => ("#FriendSetting_ChatFontDefault","Default"),
            Size::Large => ("#FriendSetting_ChatFontLarge","Large"),
        };
        RadioOption { key: size.key(), label: i18n::steam_loc_or(token,fallback), selected: size==before,
            act: act(move |bp,f,ctx| {
                // Selection is a local layout preference only; a stale
                // deferred action cannot override a newer readback.
                if matches!(bp.page(),Page::Settings) && bp.settings.section==FRIENDS_CHAT
                    && !f.app.exiting && !ctx.will_discard()
                    && apply_chat_font_choice(&mut f.app.prefs,before,size) {
                    ctx.request_repaint();
                }
            }) }
    });
    Row::Radio { key:"friends-chat-font-size",
        label:i18n::steam_loc_or("#FriendSettings_ChatFontSize","Chat Font Size"), options }
}

pub(super) fn friends_chat_rows(prefs: &crate::app::Prefs, flags: AppFlags) -> Vec<Row> {
    let mut rows = friends_preference_rows(prefs);
    let before = prefs.chat_inline_policy();
    rows.push(toggle("friends-chat-disable-inline",
        t!("Don't embed images and media inline"),
        "", !before.enabled, act(move |bp, f, ctx| {
            if matches!(bp.page(), Page::Settings) && bp.settings.section == FRIENDS_CHAT
                && !f.app.exiting && !ctx.will_discard()
                && f.app.prefs.set_chat_inline_policy(before, !before.enabled) {
                crate::builtin::chat_render::sync_inline_policy(ctx, f.app.prefs.chat_inline_policy());
                ctx.request_repaint();
            }
        })));
    rows.push(chat_font_size_row(prefs));
    let [mut master, preview] = local_chat_notification_rows(
        flags.toast_messages, flags.hide_chat_previews,
        flag(|x| &mut x.toast_messages), flag(|x| &mut x.hide_chat_previews),
    );
    // The same local flag gates both direct and room notifications, not
    // only the visual cue. Do not infer any category, mute or privacy value.
    if let Row::Toggle { note, .. } = &mut master {
        *note = t!("Allow friend and group chat pop-ups and sounds. Category and mute settings still apply; preview privacy is separate.").into();
    }
    rows.extend([master, preview]);
    rows
}

fn remember_open_chats_row(f: &Frame) -> Row {
    let label = t!("Remember open chats");
    let Some(scope) = f.app.chat_tab_restore_scope() else {
        return Row::Info { label: label.into(), value: t!("Unavailable").into() };
    };
    let before = f.app.prefs.chat_tab_restore.revision();
    let on = f.app.prefs.chat_tab_restore.enabled(scope.owner);
    let can_toggle = f.app.prefs.chat_tab_restore.can_toggle(scope.owner);
    let note = if can_toggle {
        t!("Restore remembered chats from Friends when requested. Chats never open automatically.")
    } else { t!("Remembered chat preference is unavailable for this account.") };
    toggle_enabled("friends-chat-remember-open", label, note,
        on, can_toggle, act(move |bp, f, ctx| {
            if matches!(bp.page(), Page::Settings) && bp.settings.section == FRIENDS_CHAT
                && !f.app.exiting && !ctx.will_discard() && ctx.current_pass_index() == 0
                && super::super::handoff::focused(ctx)
                && f.app.chat_tab_restore_scope() == Some(scope)
                && f.app.prefs.chat_tab_restore.set_enabled(scope.owner, before, !on)
            {
                bp.chat_tab_restore_view = None;
                ctx.request_repaint();
            }
        }))
}

/// The row key contains an opaque hash of its authenticated settings visit,
/// not a displayed account identifier. Stale releases cannot be retargeted.
pub(super) fn friend_category_preference_rows(prefs:&crate::app::Prefs, scope:Option<(u64,u64,u64)>) -> Vec<Row> {
    let before = prefs.friend_category_prefs(scope.map(|(owner,_,_)|owner));
    let suffix = egui::Id::new(("friend-category-settings",scope)).value();
    [
        ("friends-category-offline", t!("Hide offline friends in custom categories"), true, before.hide_offline_in_categories),
        ("friends-category-main", t!("Hide categorized friends in the main list"), false, before.hide_categorized_in_main),
    ].into_iter().map(|(key,label,offline,on)| {
        toggle_enabled(format!("{key}-{suffix:016x}"),label,
            if scope.is_some() { "" } else { t!("Login required") },on,scope.is_some(),
            act(move |bp,f,ctx| {
                let Some((owner,login,visit))=scope else { return; };
                if matches!(bp.page(),Page::Settings) && bp.settings.section==FRIENDS_CHAT
                    && bp.page_focus_epoch==visit && !f.app.demo && !f.app.exiting
                    && !ctx.will_discard() && ctx.current_pass_index()==0
                    && crate::offline_ui::session_owner(&f.app.state)==Some(owner)
                    && f.app.state.launch_epoch==login
                    && f.app.prefs.set_friend_category_pref(owner,offline,on,!on)
                { ctx.request_repaint(); }
            }))
    }).collect()
}

// owner, actor/login generation, UI login generation, settings visit.
// The preference is local presentation only, never a Steam favorites mutation.
type FavoriteCompactScope = (u64,u64,u64,u64);

pub(super) fn favorite_compact_preference_row(
    prefs:&crate::app::Prefs,scope:Option<FavoriteCompactScope>,
) -> Row {
    let scope=scope.filter(|&(owner,launch,login,_)|owner!=0&&launch!=0&&login!=0);
    let on=prefs.favorite_friends_compact(scope.map(|(owner,_,_,_)|owner));
    let suffix=egui::Id::new(("friends-favorites-compact",scope)).value();
    toggle_enabled(format!("friends-favorites-compact-{suffix:016x}"),
        &i18n::steam_loc_or("#FriendSettings_CompactQuickAccess_Client",t!("Compact favorite friends area")),
        if scope.is_some(){""}else{t!("Login required")},on,scope.is_some(),
        act(move |bp,f,ctx| {
            let Some((owner,launch,login,visit))=scope else{return;};
            if matches!(bp.page(),Page::Settings)&&bp.settings.section==FRIENDS_CHAT
                && bp.page_focus_epoch==visit&&!f.app.demo&&!f.app.exiting
                && !ctx.will_discard()&&ctx.current_pass_index()==0&&super::super::handoff::focused(ctx)
                && crate::offline_ui::session_owner(&f.app.state)==Some(owner)
                && f.app.state.launch_epoch==launch&&f.app.qam_identity_epochs().0==login
                && f.app.prefs.set_favorite_friends_compact(owner,on,!on)
            {ctx.request_repaint();}
        }))
}

// Device-wide startup text lives with this native row, like the system-language row below.
fn friends_startup_text(lang: i18n::Lang) -> (&'static str, &'static str) {
    match lang {
        i18n::Lang::English => ("Sign in to Friends when this device starts", "Takes effect the next time the client starts. Your current status is unchanged."),
        i18n::Lang::SimplifiedChinese => ("此设备启动时登录好友列表", "下次启动客户端时生效，不会更改当前好友状态。"),
        i18n::Lang::French => ("Se connecter à la liste d’amis au démarrage de cet appareil", "Prend effet au prochain démarrage du client, sans modifier votre statut actuel."),
        i18n::Lang::Spanish => ("Iniciar sesión en la lista de amigos al arrancar este dispositivo", "Se aplicará la próxima vez que inicies el cliente. Tu estado actual no cambiará."),
        i18n::Lang::Russian => ("Входить в список друзей при запуске этого устройства", "Изменение вступит в силу при следующем запуске клиента. Ваш текущий статус не изменится."),
    }
}

pub(super) fn native_friends_chat_rows(bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context,
    flags:AppFlags,steam_launcher:bool)->Vec<Row>
{
    if steam_launcher {
        if let Some(review)=chat_filter::rows(bp,f,ctx){return review;}
        let mut rows=friends_chat_rows(&f.app.prefs,flags);
        // A device preference, not a request to change this session's persona or link.
        let before = f.app.prefs.sign_in_to_friends_on_startup;
        let origin = (bp.page_focus_epoch, f.app.state.steam_id, f.app.qam_identity_epochs().0);
        let (label, note) = friends_startup_text(i18n::language());
        rows.insert(0, toggle_enabled("friends-chat-sign-in-on-startup", label, note,
            before, !f.app.demo && !f.app.exiting, act(move |bp, f, ctx| {
                if matches!(bp.page(), Page::Settings) && bp.settings.section == FRIENDS_CHAT
                    && !f.app.demo && !f.app.exiting && !ctx.will_discard()
                    && ctx.current_pass_index() == 0 && super::super::handoff::focused(ctx)
                    && origin == (bp.page_focus_epoch, f.app.state.steam_id, f.app.qam_identity_epochs().0)
                    && f.app.prefs.sign_in_to_friends_on_startup == before
                {
                    f.app.prefs.sign_in_to_friends_on_startup = !before;
                    ctx.request_repaint();
                }
            })));
        let scope=(!f.app.demo && !f.app.exiting && f.app.state.launch_epoch!=0)
            .then(||crate::offline_ui::session_owner(&f.app.state)).flatten()
            .filter(|owner|*owner!=0).map(|owner|(owner,f.app.state.launch_epoch,bp.page_focus_epoch));
        let category_index=rows.iter().position(|row| matches!(row,Row::Toggle{key,..} if key=="friends-compact"))
            .unwrap_or(rows.len());
        rows.splice(category_index..category_index,friend_category_preference_rows(&f.app.prefs,scope));
        let (on, pending, failed) = f.app.prefs.friend_avatar_motion();
        // The existing native autosave supplies the verified readback; while
        // this visible row is awaiting it, avoid leaving stale pending chrome
        // on an otherwise idle viewport.
        if pending { ctx.request_repaint_after(std::time::Duration::from_secs(1)); }
        let feedback = if pending { t!("Saving…") }
            else if failed { t!("Could not save the preference. Try again.") } else { "" };
        let motion = toggle_enabled("friends-avatar-motion",
            t!("Enable Animated Avatars & Animated Avatar Frames in your Friends List and Chat"),
            feedback, on, !pending, act(move |bp, f, ctx| {
                if matches!(bp.page(), Page::Settings) && bp.settings.section == FRIENDS_CHAT
                    && !f.app.demo && !f.app.exiting && !ctx.will_discard()
                    && ctx.current_pass_index() == 0
                    && f.app.prefs.queue_friend_avatar_motion(on) {
                    ctx.request_repaint();
                }
            }));
        let index = rows.iter().position(|row| matches!(row,Row::Toggle{key,..} if key=="friends-compact"))
            .unwrap_or(rows.len());
        rows.insert(index,motion);
        let favorite_scope=scope.map(|(owner,launch,visit)|(owner,launch,f.app.qam_identity_epochs().0,visit));
        let favorite_index=rows.iter().position(|row|matches!(row,Row::Toggle{key,..} if key=="friends-compact"))
            .map_or(rows.len(),|index|index+1);
        rows.insert(favorite_index,favorite_compact_preference_row(&f.app.prefs,favorite_scope));
        let remember = rows.iter().position(|row| matches!(row, Row::Toggle{key,..} if key == "friends-chat-disable-inline"))
            .map_or(rows.len(), |index| index + 1);
        rows.insert(remember, remember_open_chats_row(f));
        let manage=chat_filter::manage_row(bp,f,ctx);
        insert_chat_filter_before_font(&mut rows,manage);
        rows
    }else{friends_chat_rows(&f.app.prefs,flags)}
}

pub(super) fn insert_chat_filter_before_font(rows:&mut Vec<Row>,manage:Row){
    let index=rows.iter().position(|r|matches!(r,Row::Radio{key:"friends-chat-font-size",..}))
        .unwrap_or(rows.len());
    rows.insert(index,manage);
}

pub(super) fn home_rows(bp: &mut BigPicture, f: &mut Frame, flags: AppFlags) -> Vec<Row> {
    vec![
        toggle("home-store-recs", t!("Personalized store content on Home"),
            t!("Show store recommendations in Big Picture Home; owned Play Next games are unchanged."),
            f.app.prefs.bp_home_store_recommendations,
            act(|_, f, _| f.app.prefs.bp_home_store_recommendations = !f.app.prefs.bp_home_store_recommendations)),
        local_home_news_row(flags.show_whats_new, flag(|x| &mut x.show_whats_new), true),
        hidden_manager_row(f.app.state.steam_id, !bp.in_game() && !f.app.demo),
    ]
}

pub(super) fn interface_rows(bp: &BigPicture, f: &Frame, ctx: &egui::Context, flags: AppFlags, steam_launcher: bool) -> Vec<Row> {
    let mut rows = local_interface_rows(bp, f, flags.scroll_speed, flags.smooth_scroll);
    if steam_launcher { rows[0] = view_scale_row(bp, f, Some(ctx)); }
    let mut rows = interface_rows_for_surface(rows, steam_launcher, client::STANDALONE_ARM || f.app.demo,
        || startup_big_picture_row(bp, f));
    if let Some(index) = rows.iter().position(|row| matches!(row, Row::Choice {key, ..} if key == "gen-scale")) {
        rows.splice(index + 1..index + 1, display::scale_preview_actions(bp, ctx));
    }
    rows
}

fn interface_rows_for_surface(
    [scale, animations, navigation_sounds, language, scroll_speed, smooth_scrolling]: [Row; 6],
    steam_launcher: bool,
    fixed_handheld: bool,
    desktop_startup: impl FnOnce() -> Row,
) -> Vec<Row> {
    if !steam_launcher {
        return vec![scale, animations, navigation_sounds, language, scroll_speed, smooth_scrolling];
    }
    // Keep the same keyed local controls when the layout reorders them.
    let startup = if fixed_handheld {
        Row::Info {
            label: t!("Start Aurora in Big Picture").into(),
            value: t!("The handheld launcher always starts in Big Picture.").into(),
        }
    } else {
        desktop_startup()
    };
    vec![language, startup, scale, animations, navigation_sounds, scroll_speed, smooth_scrolling]
}

pub(super) fn store_rows(bp: &mut BigPicture, f: &mut Frame, steam_launcher: bool) -> Vec<Row> {
    let restricted = family_pin::RestrictedSurface::Store;
    if bp.is_surface_pin_restricted(restricted) {
        store_discovery::retire();
        return vec![action_row("store-settings-unlock", icons::SHIELD, t!("Restricted by Family View PIN"),
            act(|bp, _, _| { bp.gate_pin_surface(family_pin::RestrictedSurface::Store); }))];
    }
    if steam_launcher {
        if let Some(mut panel)=store_discovery::panel_rows(bp,f) {
            use store_discovery::Pane;
            match panel.pane {
                Pane::Mature|Pane::Platform=>{
                    if !panel.authenticated || f.app.demo {
                        // The local filter extension remains local, but the
                        // disclosed visit must have a current authenticated
                        // owner before its editable rows can be registered.
                        panel.rows.push(Row::Info{label:t!("Store preferences").into(),value:t!("Unavailable").into()});
                        return panel.rows;
                    }
                    // Official Manage opens Steam account/Community preferences.
                    // The Store extension exposes only this installation's
                    // own Aurora Store filters; never present those as a
                    // server preference or claim they cover Community.
                    // Platform already carries the independent account
                    // readback above; Aurora's local rows below remain local.
                    // Mature/Community are not part of the verified read.
                    if panel.pane==Pane::Mature {
                        panel.rows.push(Row::Info{label:format!("{} / {}",t!("Steam account"),t!("Community")),
                            value:t!("Unavailable").into()});
                    }
                    let entries=crate::bigpicture::screens::with_store(f.app,f.actions,|store,_|
                        (store.bp_descriptor_rows(),store.bp_platform_rows(),store.bp_platform_revision()));
                    if let Some((descriptors,platforms,revision))=entries {
                        panel.rows.push(Row::Info{label:format!("Aurora · {}",t!("Store preferences")),value:t!("Local").into()});
                        if panel.pane==Pane::Mature {
                            panel.rows.extend(store_descriptor_rows(descriptors,Some(panel.serial)));
                        }else{
                            panel.rows.extend(store_platform_rows_scoped(platforms,Some((panel.serial,revision))));
                        }
                    }else{
                        panel.rows.push(Row::Info{label:t!("Store preferences").into(),
                            value:t!("Store extension unavailable").into()});
                    }
                }
                _=>(),
            }
            return panel.rows;
        }
        return project_store_rows(Some(store_discovery::root_rows(bp,f)),
            Some(f.app.prefs.bp_home_store_recommendations));
    }
    store_discovery::retire();
    let entries = crate::bigpicture::screens::with_store(f.app, f.actions, |store, _| {
        (store.bp_descriptor_rows(), store.bp_platform_rows())
    });
    let preferences=entries.map(|(descriptors,platforms)|{
        let mut rows=store_descriptor_rows(descriptors,None);
        rows.extend(store_platform_rows(platforms));rows
    });
    project_store_rows(preferences,None)
}

fn store_descriptor_rows(descriptors:Vec<(u32,&'static str,bool)>,panel:Option<u64>)->Vec<Row>{
    let snapshot=std::sync::Arc::new(descriptors.clone());
    descriptors.into_iter().map(|(id,label,on)|{
        let expected=snapshot.clone();
        toggle(
        panel.map_or_else(||format!("store-content-{id}"),|v|format!("store-content-{v}-{id}")),
        &i18n::tr_dyn(label),t!("Allow this kind of content in the Aurora store."),on,
        act(move|bp,f,ctx|{
            if panel.is_some_and(|serial|!store_discovery::panel_local_current(serial,bp,f,ctx)){return;}
            if !bp.gate_pin_surface(family_pin::RestrictedSurface::Store) {
                crate::bigpicture::screens::with_store(f.app,f.actions,|store,_|{
                    let current=store.bp_descriptor_rows();
                    if (panel.is_none() || current.as_slice()==expected.as_slice())
                        && current.iter().any(|&(live,_,shown)|live==id&&shown==on){
                        store.bp_toggle_descriptor(id);ctx.request_repaint();
                    }
                });
            }
        }))}).collect()
}

fn store_platform_rows(platforms: Vec<(u8, &'static str, bool)>) -> Vec<Row> {
    store_platform_rows_scoped(platforms,None)
}
fn platform_receipt_matches(revision:Option<u64>,live_revision:u64,current:&[(u8,&str,bool)],id:u8,on:bool)->bool{
    revision.is_none_or(|expected|expected==live_revision)
        && current.iter().any(|&(live,_,selected)|live==id&&selected==on)
}

fn store_platform_rows_scoped(platforms: Vec<(u8, &'static str, bool)>,panel:Option<(u64,u64)>) -> Vec<Row> {
    if platforms.is_empty() {
        return Vec::new();
    }
    let translated: Vec<_> = platforms.into_iter()
        .map(|(id, label, on)| (id, i18n::tr_dyn(label), on)).collect();
    let selected = translated.iter().filter_map(|(_, label, on)| on.then_some(label.as_str()))
        .collect::<Vec<_>>().join(", ");
    let mut rows = vec![Row::Info {
        label: t!("Operating systems").into(),
        value: if selected.is_empty() { t!("All platforms").into() } else { selected },
    }];
    rows.extend(translated.into_iter().map(|(id, label, on)| toggle(
        panel.map_or_else(||format!("store-platform-{id}"),|(serial,_)|format!("store-platform-{serial}-{id}")),
        &label, t!("No selection shows all platforms."), on,
        act(move |bp, f, ctx| {
            if panel.is_some_and(|(serial,_)|!store_discovery::panel_local_current(serial,bp,f,ctx)){return;}
            // Recheck both the live Store PIN gate and the rendered selection.
            // Do not invert a changed row or substitute another platform.
            if !bp.gate_pin_surface(family_pin::RestrictedSurface::Store)
                && crate::bigpicture::screens::with_store(f.app, f.actions, |store, _| {
                    let current = store.bp_platform_rows();
                    if !platform_receipt_matches(panel.map(|(_,revision)|revision),store.bp_platform_revision(),&current,id,on) {
                        return false;
                    }
                    store.bp_toggle_platform(id);
                    true
                }) == Some(true)
            {
                ctx.request_repaint();
            }
        }),
    )));
    rows
}

fn project_store_rows(preferences: Option<Vec<Row>>, home_readout: Option<bool>) -> Vec<Row> {
    let mut rows = preferences.unwrap_or_else(|| vec![Row::Info {
        label: t!("Store preferences").into(),
        value: t!("Store extension unavailable").into(),
    }]);
    // Provider availability does not change a local Home preference. The PIN
    // gate stays outside this projection, and the editor remains on Home.
    if let Some(enabled) = home_readout {
        rows.push(Row::Info {
            label: t!("Personalized store content on Home").into(),
            value: if enabled { t!("On") } else { t!("Off") }.into(),
        });
    }
    rows
}

fn account_profile_row(
    proposed_name: String,
    owner: Option<model::SteamId>,
    login_name: &str,
    steam_launcher: bool,
) -> Row {
    let name = proposed_name.trim();
    let value = if !steam_launcher {
        proposed_name
    } else if owner.is_none() {
        t!("Unavailable").into()
    } else if name.is_empty() || name.eq_ignore_ascii_case(login_name.trim()) {
        // The legacy fallback and offline Persona may both contain a sign-in
        // account name. Neither is evidence of a distinct profile name.
        t!("Unknown").into()
    } else {
        proposed_name
    };
    Row::Info { label: t!("Profile name").into(), value }
}

fn account_persona(state: &client::State, owner: Option<model::SteamId>) -> Option<&model::Persona> {
    if !crate::offline_ui::matches_session(state, owner) { return None; }
    state.me().filter(|m| Some(m.steam_id) == owner)
}

// The route needs a confirmed login; portrait/name additionally need that login's
// admitted self-persona readback. Neither a retained map entry nor Link::Online
// is evidence for the new session. The target carries (owner, action generation)
// so a press cannot span an unpainted reconnect. The demo fixture stays local.
pub(in crate::bigpicture) fn account_avatar_snapshot(
    state: &client::State, demo: bool, concealed: bool,
) -> Option<((model::SteamId, u64), Option<&model::Persona>)> {
    if concealed || state.phase != client::state::Phase::LoggedIn || state.steam_id == 0
        || matches!(state.link, client::Link::Reconnecting { .. })
    { return None; }
    if demo {
        return (state.account == "demo").then(|| (
            (state.steam_id, 0), state.me().filter(|p| p.steam_id == state.steam_id),
        ));
    }
    let session = AccountSession::capture(state)?;
    let scope = super::security::personal_scope(state)?;
    if (scope.owner, scope.session) != (session.owner, session.epoch) { return None; }
    let persona = current_account_persona(state, Some(session.owner));
    Some(((session.owner, session.generation), persona))
}

fn current_account_persona(state: &client::State, owner: Option<model::SteamId>) -> Option<&model::Persona> {
    if !super::security::personal_persona_current(state) { return None; }
    account_persona(state, owner)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AccountSession {
    owner: model::SteamId,
    epoch: u64,
    generation: u64,
}
impl AccountSession {
    fn capture(state: &client::State) -> Option<Self> {
        let generation=super::security::personal_action_generation();
        let owner=crate::offline_ui::session_owner(state)?;
        (state.launch_epoch!=0 && generation!=u64::MAX && !state.account.is_empty())
            .then_some(Self{owner,epoch:state.launch_epoch,generation})
    }
    fn matches(self,state:&client::State)->bool { Self::capture(state)==Some(self) }
}

pub(super) fn settings_authenticating(phase: &client::state::Phase) -> bool {
    use client::state::Phase::{Connecting, Guard, Qr};
    matches!(phase, Connecting | Qr(_) | Guard(_))
}

fn account_authenticating(f: &Frame) -> bool {
    f.app.login.cancelling || f.app.login.signing_in.is_some()
        || settings_authenticating(&f.app.state.phase)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AccountOrigin { session: AccountSession, visit: u64, in_game: bool }
impl AccountOrigin {
    fn capture(bp:&BigPicture,state:&client::State)->Option<Self> {
        let session = AccountSession::capture(state)?;
        let receipt = super::security::personal_scope(state)?;
        (receipt.owner == session.owner && receipt.session == session.epoch)
            .then_some(Self{session,visit:bp.page_focus_epoch,in_game:bp.in_game()})
    }
    // App can be starting/canceling authentication before Link or State
    // changes. Use this same admission rule for paint and every action.
    fn actionable(bp: &BigPicture, f: &Frame) -> Option<Self> {
        if f.app.demo || account_authenticating(f) { return None; }
        Self::capture(bp, &f.app.state)
    }

    fn current(self,bp:&BigPicture,f:&Frame,ctx:&egui::Context)->bool {
        account_surface_current(bp,f,ctx) && Self::actionable(bp, f) == Some(self)
    }
}

fn account_surface_current(bp:&BigPicture,f:&Frame,ctx:&egui::Context)->bool {
    super::security::personal_settings_front(bp, f, ctx, ACCOUNT)
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
}

fn local_account_flag(
    bp: &BigPicture, f: &Frame, expected: bool, get: fn(&mut AppFlags) -> &mut bool,
) -> Act {
    let visit = bp.page_focus_epoch;
    let entered = bp.entered_at.to_bits();
    let generation = super::security::personal_action_generation();
    let painted = f.now.to_bits();
    act(move |bp, f, ctx| {
        if !account_surface_current(bp, f, ctx) || generation == u64::MAX
            || generation != super::security::personal_action_generation()
            || visit != bp.page_focus_epoch || entered != bp.entered_at.to_bits()
            || painted != f.now.to_bits() {
            return;
        }
        let flags = f.app.shared_flags();
        let mut flags = flags.lock().unwrap_or_else(|e| e.into_inner());
        let value = get(&mut flags);
        if *value == expected { *value = !expected; }
    })
}

fn account_edit_matches(
    state: &client::State, session: Option<AccountSession>, steam_launcher: bool, link: client::Link,
) -> bool {
    session.is_some_and(|scope|scope.matches(state)) && (!steam_launcher || state.link == link)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SignoutReviewWitness {
    origin: Option<AccountOrigin>,
    visit: u64,
    viewport: egui::ViewportId,
    frame: u64,
    demo: bool,
}
impl SignoutReviewWitness {
    // Read and remove under a single data lock. The actual armed ticket
    // is optional; a missing receipt must never manufacture a witness.
    fn take(ctx: &egui::Context, key: Id) -> Option<Self> {
        ctx.data_mut(|data| {
            let witness = data.get_temp::<Self>(key);
            data.remove::<Self>(key);
            witness
        })
    }
    fn same_surface(self, origin: Option<AccountOrigin>, visit: u64, viewport: egui::ViewportId, demo: bool) -> bool {
        self.origin == origin && self.visit == visit && self.viewport == viewport
            && self.demo == demo && (origin.is_some() || demo)
    }

    fn current(self, origin: Option<AccountOrigin>, visit: u64, viewport: egui::ViewportId, frame: u64, demo: bool) -> bool {
        self.same_surface(origin, visit, viewport, demo) && frame > self.frame
    }
}

const SIGNOUT_ENTRY: &str = "acct-signout";
const SIGNOUT_CANCEL: &str = "acct-signout-review-cancel";
const SIGNOUT_CONFIRM: &str = "acct-signout-review-confirm";
const SIGNOUT_REVIEW_SECONDS: f64 = 4.0;

fn signout_row_id(key: &str) -> Id {
    Id::unique(("bp-set-row", ACCOUNT, key))
}

fn signout_review_focus(focus: Option<Id>) -> bool {
    focus == Some(signout_row_id(SIGNOUT_CANCEL)) || focus == Some(signout_row_id(SIGNOUT_CONFIRM))
}

fn signout_review_available(origin: Option<AccountOrigin>, demo: bool, link: client::Link) -> bool {
    demo || (origin.is_some() && !matches!(link, client::Link::Reconnecting { .. }))
}

fn signout_context(state: &client::State) -> ConfirmContext {
    ConfirmContext {
        account: state.steam_id,
        active_download: active_download_id(state),
        playing: state.playing,
        power_availability: None,
    }
}

fn signout_witness_key(ctx: &egui::Context) -> Id {
    Id::new(("account-signout-review", ctx.viewport_id()))
}

fn signout_review_time(now: f64, deadline: f64) -> bool {
    now.is_finite() && deadline.is_finite() && now < deadline
}

fn exit_review_focus(bp: &mut BigPicture, key: &str) {
    let id = signout_row_id(key);
    bp.focus.take_press();
    bp.focus.pause_frame();
    bp.focus.redirect_direction(id);
    bp.settings.last_focus = Some(id);
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    bp.preferred = Some(id);
}

fn begin_signout_review(bp: &mut BigPicture, now: f64, context: ConfirmContext) {
    // Independent scrollers: the confirmation body can be shorter or longer
    // than Account, so never let its clamp overwrite the original position.
    let (pos, target) = {
        let parent = bp.scroller("rows");
        (parent.pos, parent.target)
    };
    let saved = bp.scroller("account-signout-return");
    saved.pos = pos;
    saved.target = target;
    *bp.scroller("rows") = Default::default();
    let mut guard = ConfirmModal::open(DestructiveAction::SignOut);
    let _ = guard.review(context);
    bp.settings.signout_guard = Some(guard);
    bp.settings.confirm_until = now + SIGNOUT_REVIEW_SECONDS;
    exit_review_focus(bp, SIGNOUT_CANCEL);
    // Initial paint shows consequences first; A on a clipped Cancel only reveals it.
    bp.settings.rows_paused = Some(signout_row_id(SIGNOUT_CANCEL));
}

fn close_signout_review(bp: &mut BigPicture, restore: bool) {
    let was_open = bp.settings.signout_guard.take().is_some();
    bp.settings.confirm_until = 0.0;
    if !was_open && !signout_review_focus(bp.focus.current) {
        return;
    }
    if restore {
        let (pos, target) = {
            let saved = bp.scroller("account-signout-return");
            (saved.pos, saved.target)
        };
        let rows = bp.scroller("rows");
        rows.pos = pos;
        rows.target = target;
        exit_review_focus(bp, SIGNOUT_ENTRY);
        bp.settings.rows_paused = Some(signout_row_id(SIGNOUT_ENTRY));
    } else if signout_review_focus(bp.focus.current) {
        bp.focus.take_press();
        super::focus_current_section_rail(bp);
        bp.preferred = bp.focus.current;
    }
}

// Controller B and bridged Escape reach this before the Account root's
// own Back. A covered page must not steal the higher layers' input.
pub(super) fn consume_signout_review_back(bp: &mut BigPicture) -> bool {
    if !bp.active || bp.page() != Page::Settings || bp.settings.section != ACCOUNT
        || bp.pin_modal_open() || bp.osk_open() || bp.menu.is_some() || bp.quick_access.is_some()
        || !signout_review_focus(bp.focus.current)
    {
        return false;
    }
    let live = bp.settings.signout_guard.is_some();
    close_signout_review(bp, live);
    true
}

fn signout_confirmation_allowed(guard: &mut ConfirmModal, shown: ConfirmContext, live: ConfirmContext,
    focused: Option<Id>, admitted: bool) -> bool
{
    if !admitted || shown != live || focused != Some(signout_row_id(SIGNOUT_CONFIRM)) {
        return false;
    }
    guard.set_focus(ConfirmFocus::Confirm);
    guard.try_confirm(live) == Some(DestructiveAction::SignOut)
}

fn signout_display_name(name: &str, owner: Option<model::SteamId>) -> String {
    let name: String = name.chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(64)
        .collect();
    match owner {
        Some(id) if !name.trim().is_empty() => format!("{} · #{}", name.trim(), model::account_id(id)),
        Some(id) => format!("#{}", model::account_id(id)),
        None => t!("Unknown").to_owned(),
    }
}

fn signout_review_rows(who: String, shown: ConfirmContext, cancel: Act, confirm: Act) -> Vec<Row> {
    let mut out = vec![
        Row::Info {
            label: t!("Sign out of account").into(),
            value: t!("To switch accounts, sign out and choose another account on the sign-in screen.").into(),
        },
        Row::Info { label: t!("Account").into(), value: who },
    ];
    if shown.active_download.is_some() {
        out.push(Row::Info {
            label: t!("Downloads").into(),
            value: t!("A download is in progress. It may be interrupted.").into(),
        });
    }
    if shown.playing.is_some() {
        out.push(Row::Info {
            label: t!("Game").into(),
            value: t!("A game is running. Signing out may interrupt it.").into(),
        });
    }
    out.extend([
        Row::Button { key: SIGNOUT_CANCEL.into(), icon: "", label: t!("Cancel").into(),
            danger: false, checked: false, act: cancel },
        Row::Button { key: SIGNOUT_CONFIRM.into(), icon: icons::SIGN_OUT, label: t!("Sign out").into(),
            danger: true, checked: false, act: confirm },
    ]);
    out
}

fn apply_signout_review(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    shown: ConfirmContext, visit: u64, painted: u64, confirm: bool)
{
    // This action comes from the current fully visible Settings row. The
    // host already owns the pointer press/release lease for that exact row.
    if !account_surface_current(bp, f, ctx) || visit != bp.page_focus_epoch
        || painted != f.now.to_bits() || bp.settings.signout_guard.is_none()
    {
        return;
    }
    let origin = AccountOrigin::actionable(bp, f);
    let demo = f.app.demo;
    let key = signout_witness_key(ctx);
    let witness = SignoutReviewWitness::take(ctx, key);
    let frame = ctx.cumulative_frame_nr();
    let same_review = witness.is_some_and(|w| w.current(origin, visit, ctx.viewport_id(), frame, demo));
    // The opening edge and first review paint never authorize Sign out.
    // An explicit action must follow both, without touching the deadline.
    let reviewed_in_between = witness.is_some_and(|w| frame > w.frame.saturating_add(1));
    let still_available = signout_review_available(origin, demo, f.app.state.link);
    let admitted = same_review && reviewed_in_between && still_available
        && signout_review_time(f.now, bp.settings.confirm_until);
    let live = signout_context(&f.app.state);
    let focus = bp.focus.current;
    let accepted = confirm && bp.settings.signout_guard.as_mut()
        .is_some_and(|guard| signout_confirmation_allowed(guard, shown, live, focus, admitted));
    close_signout_review(bp, same_review && still_available && !accepted);
    ctx.request_repaint();
    if accepted {
        super::super::pin_modal::retire_session(bp);
        bp.leave(ctx);
        if !demo {
            f.app.client.send(Command::LogOut);
        }
    }
}

fn account_status_target(change: ChoiceChange, current: PersonaState) -> Option<PersonaState> {
    let target = match change {
        ChoiceChange::Pick(index) => STATUSES.get(index).copied()?,
        ChoiceChange::Step(delta) if delta != 0 => {
            // A read-only/unlisted presence (e.g. Snooze) has no neighbour
            // in the selectable catalogue. It can be changed by an explicit pick.
            STATUSES.iter().position(|status| *status == current)?;
            change.item(&STATUSES, current)
        }
        ChoiceChange::Step(_) => return None,
    };
    (target != current).then_some(target)
}

fn account_status_row(
    steam_launcher: bool, owner: Option<model::SteamId>, link: client::Link, presence: Option<PersonaState>,
    origin: Option<AccountOrigin>,
) -> Row {
    if steam_launcher && (owner.is_none() || origin.map(|o|o.session.owner) != owner
        || link != client::Link::Online || presence.is_none()) {
        // A missing scope or presence receipt is not the user's selected Offline status.
        let value = if owner.is_some() && origin.map(|o|o.session.owner) == owner && link == client::Link::Online {
            t!("Unknown")
        } else {
            t!("Unavailable")
        };
        return Row::Info { label: t!("Status").into(), value: value.into() };
    }
    let me = presence.unwrap_or(PersonaState::Offline);
    let index = STATUSES.iter().position(|s| *s == me);
    choice(
        "acct-status",
        t!("Status"),
        "",
        i18n::tr_dyn(me.label()),
        index.is_none_or(|i| i == 0),
        index.is_none_or(|i| i + 1 >= STATUSES.len()),
        menu_step(STATUSES.iter().map(|state| i18n::tr_dyn(state.label())), index, move |bp, f, ctx, change| {
            if origin.is_some_and(|origin|origin.current(bp,f,ctx))
                && f.app.state.online()
                && super::security::personal_persona_current(&f.app.state)
                && account_edit_matches(&f.app.state, origin.map(|o|o.session), steam_launcher, link)
                && account_persona(&f.app.state,owner).is_some_and(|p|p.state==me)
                && let Some(target) = account_status_target(change, me)
            {
                f.app.client.send(Command::SetPersonaState(target));
            }
        }),
    )
}

fn session_offline_mode_row(key: &str, view: transition::View, action: Act) -> Row {
    let Some(offline) = view.offline else {
        // Neither surface can present a prior account's boolean or manufacture Off.
        return Row::Info {
            label: t!("Offline mode").into(),
            value: if view.note.is_empty() { t!("Unknown") } else { view.note }.into(),
        };
    };
    toggle_enabled(
        key,
        t!("Offline mode"),
        if view.note.is_empty() {
            t!("Disconnect from Steam and play installed games offline.")
        } else {
            view.note
        },
        offline,
        view.available && view.review.is_none(),
        action,
    )
}

fn account_offline_view(
    view: transition::View, confirmed_scope: bool, authenticating: bool, restoring: bool,
) -> transition::View {
    if confirmed_scope { return view; }
    let note = if authenticating {
        t!("Signing in…")
    } else if restoring {
        t!("Loading…")
    } else if view.note.is_empty() {
        t!("Unavailable")
    } else {
        view.note
    };
    // Retire even a previously actionable view of the same account.
    transition::View { note, ..Default::default() }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OfflineRowOrigin {
    page: usize,
    visit: u64,
    entered: u64,
    session: Option<AccountSession>,
    link: client::Link,
    painted: u64,
}

impl OfflineRowOrigin {
    fn capture(bp: &BigPicture, f: &Frame, page: usize) -> Self {
        Self { page, visit: bp.page_focus_epoch, entered: bp.entered_at.to_bits(),
            session: AccountSession::capture(&f.app.state),
            link: f.app.state.link, painted: f.now.to_bits() }
    }

    fn matches(self, current: Self) -> bool {
        self == current && self.session.is_some()
    }

    fn current(self, bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
        self.matches(Self::capture(bp, f, self.page))
            && super::security::personal_settings_front(bp, f, ctx, self.page)
            && !f.app.demo && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
            && (self.page != ACCOUNT || AccountOrigin::actionable(bp, f).is_some())
    }
}

pub(super) fn session_offline_rows(
    bp: &BigPicture, f: &mut Frame, internet: bool,
) -> Vec<Row> {
    let (surface, page, origin, cancel, confirm) = if internet {
        (Surface::Internet, INTERNET, "net-offline-mode", "net-offline-cancel", "net-offline-confirm")
    } else {
        (Surface::Account, ACCOUNT, "acct-offline", "acct-offline-cancel", "acct-offline-confirm")
    };
    let cancel_id = Id::unique(("bp-set-row", page, cancel));
    let confirm_id = Id::unique(("bp-set-row", page, confirm));
    let origin_id = Id::unique(("bp-set-row", page, origin));
    // Rail/subpage Back or a focus change retires the consent draft, even if
    // the surrounding Settings root remains the same Page.
    if !matches!(bp.focus.current, Some(id) if id == cancel_id || id == confirm_id) {
        transition::cancel_surface(surface);
    }
    let confirmed_scope = internet || AccountOrigin::actionable(bp, f).is_some();
    let view = transition::view(bp, f, surface, confirmed_scope);
    let view = if internet {
        view
    } else {
        account_offline_view(view, confirmed_scope, account_authenticating(f),
            f.app.state.online() && crate::offline_ui::session_owner(&f.app.state).is_some())
    };
    let painted = OfflineRowOrigin::capture(bp, f, page);
    let mut rows = vec![session_offline_mode_row(
        origin, view,
        act(move |bp, f, ctx| {
            if view.available && view.review.is_none() && painted.current(bp, f, ctx)
                && transition::begin(bp, f, ctx, surface, view.offline)
            {
                bp.focus.redirect_direction(cancel_id);
                bp.settings.last_focus=Some(cancel_id);
            }
        }),
    )];
    if view.offline.is_none() {
        return rows;
    }
    if let Some(offline) = view.review {
        rows.extend([
            Row::Button {
                key: cancel.into(), icon: icons::X, label: t!("Cancel").into(), danger: false, checked: false,
                act: act(move |bp, f, ctx| {
                    // Cancellation never submits an operation. Restore focus
                    // only if this live painted review actually belonged to us.
                    if painted.current(bp, f, ctx) && transition::cancel_surface(surface) {
                        bp.focus.redirect_direction(origin_id);
                        bp.settings.last_focus=Some(origin_id);
                        ctx.request_repaint();
                    }
                }),
            },
            Row::Button {
                key: confirm.into(), icon: icons::CHECK, label: transition::direction(offline).into(),
                danger: false, checked: false,
                act: act(move |bp, f, ctx| {
                    if painted.current(bp, f, ctx) && transition::finish(bp, f, ctx, surface, true) {
                        bp.focus.redirect_direction(origin_id);
                        bp.settings.last_focus=Some(origin_id);
                    }
                }),
            },
        ]);
    }
    rows
}

pub(super) fn account_rows(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, flags: AppFlags, steam_launcher: bool,
) -> Vec<Row> {
    super::security::retire_personal_focus_on_render(bp);
    let demo = f.app.demo;
    let authenticating = account_authenticating(f);
    let origin = AccountOrigin::actionable(bp, f);
    let owner = origin.map(|origin| origin.session.owner);
    let link = f.app.state.link;
    let visible_owner = owner.filter(|_| !matches!(link, client::Link::Reconnecting { .. }));
    let persona = current_account_persona(&f.app.state, visible_owner);
    let online = origin.is_some() && link == client::Link::Online;
    let signout_available = signout_review_available(origin, demo, link);
    // A retained persona from a previous same-account login cannot display
    // until its new scope receives an owner-specific admitted readback.
    // Steam never substitutes the credential/login alias. Preserve only the
    // existing legacy presentation for a confirmed current owner.
    let name = persona.map(|m| m.name.as_str()).filter(|s| !s.is_empty())
        .or_else(|| (!steam_launcher && visible_owner.is_some()).then_some(f.app.state.account.as_str()))
        .unwrap_or_default().to_owned();
    let signout_ctx = signout_context(&f.app.state);
    let review_focus = signout_review_focus(bp.focus.current);
    let witness_key = signout_witness_key(ctx);
    let same_review = ctx.data(|d| d.get_temp::<SignoutReviewWitness>(witness_key))
        .is_some_and(|w| w.same_surface(origin, bp.page_focus_epoch, ctx.viewport_id(), demo));
    let review_uncovered = bp.active && !f.app.exiting && !account_authenticating(f)
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.osk_open()
        && !bp.pin_modal_open() && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.launch_dialog && !bp.guide_chord_sheet
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        && crate::bigpicture::handoff::focused(ctx);
    let reviewing = review_focus && same_review && signout_available && review_uncovered
        && signout_review_time(f.now, bp.settings.confirm_until)
        && bp.settings.signout_guard.as_mut().is_some_and(|guard| {
            guard.review(signout_ctx)
        });
    if reviewing {
        let visit = bp.page_focus_epoch;
        let painted = f.now.to_bits();
        // The owner was admitted by this Account visit. Never use the raw
        // login alias or a persona retained from another login generation.
        let who = signout_display_name(persona.map(|p| p.name.as_str()).unwrap_or_default(), visible_owner);
        return signout_review_rows(
            who, signout_ctx,
            act(move |bp, f, ctx| apply_signout_review(bp, f, ctx, signout_ctx, visit, painted, false)),
            act(move |bp, f, ctx| apply_signout_review(bp, f, ctx, signout_ctx, visit, painted, true)),
        );
    }
    if bp.settings.signout_guard.is_some() || review_focus {
        let restore = same_review && signout_available && review_uncovered;
        close_signout_review(bp, restore);
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.remove::<SignoutReviewWitness>(witness_key));
    // market_currency is retired on each login until this session receives
    // a new wallet snapshot. A leftover balance alone proves no ownership.
    let balance = f.app.state.wallet
        .filter(|(_, c)| online && super::security::personal_wallet_current(&f.app.state)
            && f.app.state.market_currency() == Some(*c))
        .map(|(b, c)| model::format_money(b, c))
        .unwrap_or_else(|| "—".into());
    let friend_code = visible_owner.map(|id| (id & 0xFFFF_FFFF).to_string()).unwrap_or_else(|| "—".into());
    let mut out = vec![
        account_profile_row(name, visible_owner, &f.app.state.account, steam_launcher),
        Row::Info { label: t!("Wallet balance").to_string(), value: balance },
        Row::Info { label: t!("Your friend code").to_string(), value: friend_code },
        account_status_row(steam_launcher, owner, link, persona.map(|m| m.state), origin),
    ];
    if steam_launcher {
        // Connection status is not persona presence. Nothing personal or stale
        // is inferred from an offline cache without a current authenticated owner.
        out.insert(0, account_connection_row(&f.app.state, owner, authenticating));
    }
    if online && let Some(expected_origin) = origin {
        out.push(Row::Button {
            key: "acct-support".into(),
            icon: icons::SHIELD,
            label: t!("Privacy and security").into(),
            danger: false,
            checked: false,
            act: act(move |bp, f, ctx| {
                if !expected_origin.current(bp,f,ctx) || !f.app.state.online() { return; }
                bp.settings.confirm_until = 0.0;
                bp.settings.signout_guard = None;
                bp.open(Page::Support(f.app.state.steam_id, None), f.now);
            }),
        });
    } else if !demo {
        out.push(account_online_blocked_row(
            t!("Privacy and security"), &f.app.state, owner, authenticating,
        ));
    }
    if online { out.push(Row::Button {
        key: "acct-activate".into(),
        icon: icons::KEY,
        label: t!("Activate a product…").into(),
        danger: false,
        checked: false,
        act: act(move |bp, f, ctx| {
            if !origin.is_some_and(|origin|origin.current(bp,f,ctx)) || !f.app.state.online() { return; }
            bp.settings.confirm_until = 0.0;
            bp.settings.signout_guard = None;
            bp.open_activate_product(f.app.state.steam_id, ctx.cumulative_frame_nr());
        }),
    }); } else {
        out.push(account_online_blocked_row(
            t!("Activate a product…"), &f.app.state, owner, authenticating,
        ));
    }
    if !f.app.demo {
        out.extend(session_offline_rows(bp, f, false));
    }
    out.extend([
        toggle(
            "acct-ask",
            t!("Ask which account to use"),
            t!("Show the account picker at startup instead of signing in automatically."),
            flags.ask_account,
            local_account_flag(bp, f, flags.ask_account, |x| &mut x.ask_account),
        ),
        toggle(
            "acct-tray",
            t!("Close to tray"),
            t!("Keep Aurora running in the system tray when you close the window."),
            flags.close_to_tray,
            local_account_flag(bp, f, flags.close_to_tray, |x| &mut x.close_to_tray),
        ),
    ]);
    // Stage 2: Family View / Lock Screen PIN settings (family_pin.rs + Contract E).
    out.extend(family_pin_rows(bp, "acct-pin"));
    if signout_available {
        let visit = bp.page_focus_epoch;
        let painted = f.now.to_bits();
        out.push(Row::Button {
            key: SIGNOUT_ENTRY.into(),
            icon: icons::SIGN_OUT,
            label: t!("Sign out of account").into(),
            danger: true,
            checked: false,
            act: act(move |bp, f, ctx| {
                if !account_surface_current(bp, f, ctx) || visit != bp.page_focus_epoch
                    || painted != f.now.to_bits() || bp.settings.signout_guard.is_some()
                    || !f.now.is_finite()
                    || AccountOrigin::actionable(bp, f) != origin || f.app.demo != demo
                    || !signout_review_available(origin, demo, f.app.state.link)
                    || signout_context(&f.app.state) != signout_ctx
                {
                    return;
                }
                let witness = SignoutReviewWitness {
                    origin, visit, viewport: ctx.viewport_id(), frame: ctx.cumulative_frame_nr(), demo,
                };
                let key = signout_witness_key(ctx);
                ctx.data_mut(|d| d.insert_temp(key, witness));
                begin_signout_review(bp, f.now, signout_ctx);
                ctx.request_repaint();
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(SIGNOUT_REVIEW_SECONDS));
            }),
        });
    } else {
        out.push(Row::Info { label: t!("Sign out of account").into(), value: t!("Unavailable").into() });
    }
    out
}

// Only the existing admitted action branch creates buttons. These readouts
// distinguish a verified offline owner from a transport that has reconnected
// before the current session receipt; neither can open an account action.
fn account_online_blocked_row(
    label: &str, state: &client::State, confirmed_owner: Option<model::SteamId>, authenticating: bool,
) -> Row {
    let value = if authenticating || settings_authenticating(&state.phase) {
        t!("Signing in…")
    } else if let Some(owner) = crate::offline_ui::session_owner(state) {
        match state.link {
            client::Link::Offline if confirmed_owner == Some(owner) => t!("Go online"),
            client::Link::Reconnecting { .. } => t!("Reconnecting…"),
            client::Link::Online | client::Link::Offline => t!("Not verified for this session"),
        }
    } else {
        t!("Unavailable")
    };
    Row::Info { label: label.into(), value: value.into() }
}

fn account_connection_row(
    state: &client::State, confirmed_owner: Option<model::SteamId>, authenticating: bool,
) -> Row {
    let value = if authenticating || settings_authenticating(&state.phase) {
        t!("Signing in…").into()
    } else if let Some(owner) = crate::offline_ui::session_owner(state) {
        // Link::Online can arrive before the same owner's new LaunchEpoch.
        // It is transport evidence, not permission to use the old account.
        match state.link {
            client::Link::Reconnecting { .. } => t!("Reconnecting…").into(),
            client::Link::Online if confirmed_owner == Some(owner) => t!("Online").into(),
            client::Link::Online => format!("{} · {}", t!("Online"), t!("Loading…")),
            client::Link::Offline if confirmed_owner == Some(owner) => t!("Offline").into(),
            client::Link::Offline => t!("Unavailable").into(),
        }
    } else {
        t!("Unavailable").into()
    };
    Row::Info { label: t!("Account").into(), value }
}

#[cfg(test)]
fn test_account_profile(owner: Option<model::SteamId>, proposed: &str, steam_launcher: bool) -> String {
    let row = account_profile_row(proposed.into(), owner, "login-fixture", steam_launcher);
    let Row::Info { label, value } = row else { panic!("profile projection gained an action") };
    assert_eq!(label, t!("Profile name"));
    value
}

#[cfg(test)]
#[test]
fn launcher_profile_waits_for_a_distinct_owner_profile() {
    assert_eq!(test_account_profile(Some(7), "login-fixture", true), t!("Unknown"));
    assert_eq!(test_account_profile(Some(7), "", true), t!("Unknown"));
    assert_eq!(test_account_profile(Some(7), "Deck pilot", true), "Deck pilot");
    assert_eq!(test_account_profile(None, "Stale profile", true), t!("Unavailable"));
}

#[cfg(test)]
#[test]
fn launcher_profile_ignores_offline_sign_in_alias_without_changing_legacy() {
    for alias in [" LoGiN-fixture ", "   "] {
        assert_eq!(test_account_profile(Some(7), alias, true), t!("Unknown"));
        assert_eq!(test_account_profile(Some(7), alias, false), alias);
    }
    assert_eq!(test_account_profile(Some(7), "Offline pilot", true), "Offline pilot");
    assert_eq!(test_account_profile(Some(7), "login-fixture", false), "login-fixture");
    assert_eq!(test_account_profile(None, "", false), "");
}

#[cfg(test)]
#[test]
fn launcher_account_connection_distinguishes_reconnecting_and_hides_unauthenticated_state() {
    let mut anonymous = client::State::default();
    let mut signed_in = client::State::default();
    signed_in.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    for (link, expected) in [
        (client::Link::Offline, t!("Offline")),
        (client::Link::Online, t!("Online")),
        (client::Link::Reconnecting { attempt: 1, retry_in: 3 }, t!("Reconnecting…")),
    ] {
        signed_in.apply(&client::Event::Link(link));
        anonymous.apply(&client::Event::Link(link));
        assert!(matches!(account_connection_row(&signed_in, Some(7), false),
            Row::Info { value, .. } if value == expected));
        assert!(matches!(account_connection_row(&anonymous, None, false),
            Row::Info { value, .. } if value == t!("Unavailable")));
    }
}

#[cfg(test)]
#[test]
fn m28g_account_online_actions_explain_link_without_reviving_a_session() {
    use client::{Event, Link};
    let mut state = client::State::default();
    let assert_rows = |state: &client::State, owner, authenticating, expected: &str| {
        for label in [t!("Privacy and security"), t!("Activate a product…")] {
            assert!(matches!(account_online_blocked_row(label, state, owner, authenticating),
                Row::Info { label: actual, value } if actual == label && value == expected));
        }
    };
    let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };

    assert_rows(&state, None, false, t!("Unavailable"));
    state.apply(&login);
    state.apply(&Event::LaunchEpoch { owner: 7, epoch: 4 });
    state.apply(&Event::Link(Link::Offline));
    assert_rows(&state, Some(7), false, t!("Go online"));
    assert_rows(&state, Some(8), false, t!("Not verified for this session"));
    assert_rows(&state, Some(7), true, t!("Signing in…"));
    state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }));
    assert_rows(&state, None, false, t!("Reconnecting…"));
    state.apply(&login);
    state.apply(&Event::Link(Link::Online));
    assert_rows(&state, None, false, t!("Not verified for this session"));
    state.apply(&Event::LoggedOut { reason: String::new() });
    assert_rows(&state, Some(7), false, t!("Unavailable"));
}

#[cfg(test)]
#[test]
fn w52_account_recovery_does_not_rearm_offline_review_before_new_account_readback() {
    use client::{Event, Link};
    let mut state = client::State::default();
    let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
    state.apply(&login);
    state.apply(&Event::LaunchEpoch { owner: 7, epoch: 4 });
    state.apply(&Event::Link(Link::Offline));
    let old_view = transition::View {
        offline: Some(true), available: true, note: t!("Sign in again to go online."),
        ..Default::default()
    };
    // The App may be signing in/canceling while State still shows the old
    // Offline account. Even the old sign-in hint is not current at that point.
    let auth = account_offline_view(old_view, false, true, false);
    assert!(matches!(session_offline_mode_row("acct-offline", auth, act(|_, _, _| {})),
        Row::Info { value, .. } if value == t!("Signing in…")));
    assert!(matches!(account_connection_row(&state, None, true),
        Row::Info { value, .. } if value == t!("Signing in…")));

    let old_review = transition::View { review: Some(false), ..old_view };
    state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }));
    assert!(matches!(account_connection_row(&state, None, false),
        Row::Info { value, .. } if value == t!("Reconnecting…")));
    state.apply(&login); // same owner; the previous numeric epoch can still be retained
    state.apply(&Event::Link(Link::Online));
    let restoring = account_offline_view(old_review, false, false, true);
    assert!(restoring.review.is_none() && restoring.offline.is_none() && !restoring.available);
    assert!(matches!(session_offline_mode_row("acct-offline", restoring, act(|_, _, _| {})),
        Row::Info { value, .. } if value == t!("Loading…")));
    let expected = format!("{} · {}", t!("Online"), t!("Loading…"));
    assert!(matches!(account_connection_row(&state, None, false),
        Row::Info { value, .. } if value == expected));

    state.apply(&Event::LaunchEpoch { owner: 7, epoch: 5 });
    assert_eq!(state.launch_epoch, 5);
    let current = account_offline_view(transition::View {
        offline: Some(false), available: true, ..Default::default()
    }, true, false, false);
    assert!(matches!(session_offline_mode_row("acct-offline", current, act(|_, _, _| {})),
        Row::Toggle { on: false, enabled: true, .. }));
}

#[cfg(test)]
#[test]
fn launcher_account_does_not_show_fabricated_status_or_offline_toggle() {
    use client::Link::{Offline, Online, Reconnecting};
    let reconnecting = Reconnecting { attempt: 1, retry_in: 2 };
    for (owner, link, presence, expected) in [
        (None, Online, None, t!("Unavailable")),
        (Some(7), Online, None, t!("Unknown")),
        (Some(7), Offline, Some(PersonaState::Away), t!("Unavailable")),
        (Some(7), reconnecting, Some(PersonaState::Away), t!("Unavailable")),
    ] {
        let origin=owner.map(|owner|AccountOrigin{session:AccountSession{owner,epoch:1,generation:1},visit:1,in_game:false});
        assert!(matches!(account_status_row(true, owner, link, presence, origin), Row::Info { value, .. } if value == expected));
    }
    assert!(matches!(account_status_row(true, Some(7), Online, Some(PersonaState::Away), None),
        Row::Info {value,..} if value==t!("Unavailable")));
    let origin=Some(AccountOrigin{session:AccountSession{owner:7,epoch:1,generation:1},visit:1,in_game:false});
    assert!(matches!(account_status_row(true, Some(7), Online, Some(PersonaState::Away), origin),
        Row::Choice { key, value, .. } if key == "acct-status" && value == i18n::tr_dyn(PersonaState::Away.label())));
    assert!(matches!(account_status_row(false, None, Online, None, None), Row::Choice { .. }));
}

#[cfg(test)]
#[test]
fn w52_account_status_pick_is_an_actual_changed_target_not_a_fallback_write() {
    use PersonaState::*;
    assert_eq!(account_status_target(ChoiceChange::Pick(1), Away), None);
    assert_eq!(account_status_target(ChoiceChange::Pick(99), Away), None);
    assert_eq!(account_status_target(ChoiceChange::Step(0), Away), None);
    assert_eq!(account_status_target(ChoiceChange::Step(-1), Online), None);
    assert_eq!(account_status_target(ChoiceChange::Step(1), Offline), None);
    assert_eq!(account_status_target(ChoiceChange::Step(1), Snooze), None);
    assert_eq!(account_status_target(ChoiceChange::Pick(2), Snooze), Some(Busy));
    assert_eq!(account_status_target(ChoiceChange::Pick(3), Away), Some(Invisible));
    assert_eq!(account_status_target(ChoiceChange::Step(1), Away), Some(Busy));
    let origin=Some(AccountOrigin{session:AccountSession{owner:8,epoch:1,generation:1},
        visit:1,in_game:false});
    assert!(matches!(account_status_row(true, Some(7), client::Link::Online, Some(Away), origin),
        Row::Info{value,..} if value==t!("Unavailable")));
}

#[cfg(test)]
#[test]
fn launcher_account_edit_uses_the_current_owner_and_displayed_link() {
    use client::Link::{Offline, Online, Reconnecting};
    let mut state = client::State::default();
    let login = |steam_id| client::Event::LoggedIn { steam_id, account: format!("account-{steam_id}") };
    state.apply(&login(7));
    state.apply(&client::Event::LaunchEpoch {owner:7,epoch:1});
    state.apply(&client::Event::Link(Online));
    let first=AccountSession::capture(&state);
    assert!(first.is_some());
    assert!(account_edit_matches(&state, first, true, Online));
    state.apply(&client::Event::Link(Reconnecting { attempt: 1, retry_in: 2 }));
    assert!(!account_edit_matches(&state, first, true, Online));
    assert!(!account_edit_matches(&state, first, true, Offline));
    assert!(account_edit_matches(&state, first, false, Online));
    state.apply(&login(7));
    state.apply(&client::Event::LaunchEpoch {owner:7,epoch:2});
    state.apply(&client::Event::Link(Online));
    assert!(!account_edit_matches(&state, first, true, Online));
    let second=AccountSession::capture(&state);
    assert!(account_edit_matches(&state,second,true,Online));
    state.apply(&login(8));
    state.apply(&client::Event::LaunchEpoch {owner:8,epoch:3});
    state.apply(&client::Event::Link(Offline));
    assert!(!account_edit_matches(&state, second, true, Offline));
    let third=AccountSession::capture(&state);
    assert!(account_edit_matches(&state, third, true, Offline));
    state.apply(&client::Event::LoggedOut { reason: String::new() });
    assert!(!account_edit_matches(&state, third, true, Offline));
}

#[cfg(test)]
#[test]
fn w45_signout_review_is_exact_session_visit_and_fresh_frame() {
    let origin=Some(AccountOrigin{session:AccountSession{owner:7,epoch:4,generation:2},visit:12,in_game:false});
    let viewport=egui::ViewportId::ROOT;
    let review=SignoutReviewWitness{origin,visit:12,viewport,frame:20,demo:false};
    assert!(review.current(origin,12,viewport,21,false));
    assert!(!review.current(origin,12,viewport,20,false));
    assert!(!review.current(origin,13,viewport,21,false));
    let mut changed=origin.unwrap();changed.session.epoch+=1;
    assert!(!review.current(Some(changed),12,viewport,21,false));
    changed=origin.unwrap();changed.session.generation+=1;
    assert!(!review.current(Some(changed),12,viewport,21,false));
    assert!(!review.current(None,12,viewport,21,false));
}

#[cfg(test)]
#[test]
fn w52_account_exit_review_b_owns_one_layer_and_restores_both_scroll_values() {
    let ctx = egui::Context::default();
    let mut bp = BigPicture::new(&ctx);
    bp.active = true;
    bp.open_settings_at(ACCOUNT, 1.0);
    bp.focus.current = Some(signout_row_id(SIGNOUT_ENTRY));
    let rows = bp.scroller("rows");
    rows.pos = 75.0;
    rows.target = 83.0;

    begin_signout_review(&mut bp, 2.0, ConfirmContext::default());
    assert_eq!(bp.focus.current, Some(signout_row_id(SIGNOUT_CANCEL)));
    assert_eq!(bp.settings.confirm_until, 6.0);
    let review = bp.scroller("rows");
    assert_eq!((review.pos, review.target), (0.0, 0.0));
    review.pos = 212.0;
    review.target = 218.0;
    bp.focus.current = Some(signout_row_id(SIGNOUT_CONFIRM));

    assert!(super::consume_active_settings_back(&mut bp));
    assert_eq!(bp.page(), Page::Settings);
    assert_eq!(bp.settings.section, ACCOUNT);
    assert_eq!(bp.focus.current, Some(signout_row_id(SIGNOUT_ENTRY)));
    assert_eq!(bp.settings.last_focus, bp.focus.current);
    let restored = bp.scroller("rows");
    assert_eq!((restored.pos, restored.target), (75.0, 83.0));
    assert!(bp.settings.signout_guard.is_none());
    assert_eq!(bp.settings.confirm_until, 0.0);
    assert!(!consume_signout_review_back(&mut bp));
}

#[cfg(test)]
#[test]
fn w52_account_exit_review_requires_exact_context_and_confirm_focus_in_later_window() {
    let base = ConfirmContext { account: 7, active_download: Some(41), playing: Some(32), power_availability: None };
    let cancel = Some(signout_row_id(SIGNOUT_CANCEL));
    let confirm = Some(signout_row_id(SIGNOUT_CONFIRM));
    let origin = Some(AccountOrigin {
        session: AccountSession { owner: 7, epoch: 4, generation: 2 }, visit: 12, in_game: false,
    });
    let witness = SignoutReviewWitness {
        origin, visit: 12, viewport: egui::ViewportId::ROOT, frame: 20, demo: false,
    };
    assert!(!signout_review_available(origin, false, client::Link::Reconnecting { attempt: 1, retry_in: 1 }));
    assert!(signout_review_available(origin, false, client::Link::Offline));
    assert!(!signout_review_available(None, false, client::Link::Online));
    assert!(!witness.current(origin, 12, egui::ViewportId::ROOT, 20, false));
    assert!(witness.current(origin, 12, egui::ViewportId::ROOT, 21, false));
    assert!(!witness.current(origin, 13, egui::ViewportId::ROOT, 22, false));
    assert!(signout_review_time(5.999, 6.0));
    assert!(!signout_review_time(6.0, 6.0));
    assert!(!signout_review_time(f64::NAN, 6.0));

    let mut guard = ConfirmModal::open(DestructiveAction::SignOut);
    assert!(!guard.review(base));
    assert!(!signout_confirmation_allowed(&mut guard, base, base, cancel, true));
    // Same focus isn't enough if the frame is stale, the session is
    // reconnecting, or a PIN/cover owns Settings input.
    assert!(!signout_confirmation_allowed(&mut guard, base, base, confirm, false));
    for live in [
        ConfirmContext {account: 8, ..base},
        ConfirmContext {active_download: None, ..base},
        ConfirmContext {active_download: Some(42), ..base},
        ConfirmContext {playing: None, ..base},
        ConfirmContext {playing: Some(33), ..base},
    ] {
        assert!(!signout_confirmation_allowed(&mut guard, base, live, confirm, true));
        let mut retired = guard;
        assert!(!retired.review(live));
        assert!(retired.is_invalidated());
        assert!(!signout_confirmation_allowed(&mut retired, base, base, confirm, true));
    }
    assert!(signout_confirmation_allowed(&mut guard, base, base, confirm, true));
    assert!(!signout_confirmation_allowed(&mut guard, base, base, confirm, true));
}

#[cfg(test)]
#[test]
fn w52_account_exit_review_has_separate_cancel_and_confirm_without_background_actions() {
    let long = format!("{}\u{202e}\u{0000}", "Synthetic profile ".repeat(9));
    let who = signout_display_name(&long, Some(7));
    assert!(who.ends_with("#7") && !who.contains('\u{202e}') && !who.contains('\u{0000}'));
    assert_eq!(signout_display_name("Unverified alias", None), t!("Unknown"));
    assert_ne!(signout_row_id(SIGNOUT_ENTRY), signout_row_id(SIGNOUT_CANCEL));
    assert_ne!(signout_row_id(SIGNOUT_CANCEL), signout_row_id(SIGNOUT_CONFIRM));
    for download in [None, Some(41)] {
        for game in [None, Some(32)] {
            let context = ConfirmContext { active_download: download, playing: game, ..Default::default() };
            let rows = signout_review_rows(who.clone(), context, act(|_,_,_| {}), act(|_,_,_| {}));
            let warning_count = usize::from(download.is_some()) + usize::from(game.is_some());
            assert_eq!(rows.len(), 4 + warning_count);
            assert!(rows[..(2+warning_count)].iter().all(|r| matches!(r, Row::Info { .. })));
            assert!(matches!(&rows[1], Row::Info { value, .. } if value == &who));
            assert!(matches!(&rows[rows.len()-2], Row::Button {key, danger:false, ..} if key == SIGNOUT_CANCEL));
            assert!(matches!(rows.last(), Some(Row::Button {key, danger:true,..}) if key == SIGNOUT_CONFIRM));
        }
    }
}

#[cfg(test)]
#[test]
fn w52_account_offline_row_requires_exact_painted_visit_session_and_action_frame() {
    let fixture = OfflineRowOrigin {
        page: ACCOUNT, visit: 12, entered: 1.0_f64.to_bits(), painted: 3.0_f64.to_bits(),
        session: Some(AccountSession { owner: 7, epoch: 4, generation: 2 }),
        link: client::Link::Offline,
    };
    assert!(fixture.matches(fixture));
    assert!(!fixture.matches(OfflineRowOrigin { page: INTERNET, ..fixture }));
    assert!(!fixture.matches(OfflineRowOrigin { visit: 13, ..fixture }));
    assert!(!fixture.matches(OfflineRowOrigin { entered: 2.0_f64.to_bits(), ..fixture }));
    assert!(!fixture.matches(OfflineRowOrigin { painted: 3.1_f64.to_bits(), ..fixture }));
    // A cached confirmation painted offline must not target the recovered
    // connection, even for the same owner/epoch/visit.
    assert!(!fixture.matches(OfflineRowOrigin { link: client::Link::Online, ..fixture }));
    assert!(!fixture.matches(OfflineRowOrigin {
        link: client::Link::Reconnecting { attempt: 1, retry_in: 1 }, ..fixture
    }));
    for session in [
        None,
        Some(AccountSession { owner: 8, epoch: 4, generation: 2 }),
        Some(AccountSession { owner: 7, epoch: 5, generation: 2 }),
        Some(AccountSession { owner: 7, epoch: 4, generation: 3 }),
    ] {
        assert!(!fixture.matches(OfflineRowOrigin { session, ..fixture }));
    }
    let missing = OfflineRowOrigin { session: None, ..fixture };
    assert!(!missing.matches(missing));
}

#[cfg(test)]
#[test]
fn w49_signout_review_take_uses_only_the_actual_ticket_and_cannot_replay() {
    let ctx = egui::Context::default();
    let key = Id::new(("account-signout-review", egui::ViewportId::ROOT));
    let other = key.with("unrelated");
    let origin = Some(AccountOrigin {
        session: AccountSession { owner: 7, epoch: 4, generation: 2 },
        visit: 12,
        in_game: false,
    });
    let review = SignoutReviewWitness {
        origin, visit: 12, viewport: egui::ViewportId::ROOT, frame: 20, demo: false,
    };
    assert!(SignoutReviewWitness::take(&ctx, key).is_none());
    ctx.data_mut(|data| {
        data.insert_temp(key, review);
        data.insert_temp(other, review);
    });
    let got = SignoutReviewWitness::take(&ctx, key).unwrap();
    assert_eq!(got, review);
    assert!(!got.current(origin, 12, egui::ViewportId::ROOT, 20, false));
    assert!(got.current(origin, 12, egui::ViewportId::ROOT, 21, false));
    assert!(SignoutReviewWitness::take(&ctx, key).is_none());
    assert_eq!(SignoutReviewWitness::take(&ctx, other), Some(review));
}

#[cfg(test)]
#[test]
fn launcher_interface_reorders_existing_keys_without_building_a_handheld_startup_toggle() {
    let local = || ["gen-scale", "gen-instant-menus", "gen-nav-sounds", "gen-lang", "gen-scroll", "gen-smooth-scroll"]
        .map(|key| toggle(key, "", "", false, act(|_, _, _| {})));
    let keys = |rows: &[Row]| rows.iter().filter_map(|row| match row {
        Row::Toggle { key, .. } => Some(key.clone()),
        _ => None,
    }).collect::<Vec<_>>();
    let forbidden = || -> Row { panic!("only the supported desktop launcher builds the startup toggle") };
    let legacy = interface_rows_for_surface(local(), false, false, forbidden);
    assert_eq!(keys(&legacy), ["gen-scale", "gen-instant-menus", "gen-nav-sounds", "gen-lang", "gen-scroll", "gen-smooth-scroll"]);
    let handheld = interface_rows_for_surface(local(), true, true, forbidden);
    assert!(matches!(&handheld[1], Row::Info { .. }));
    assert_eq!(keys(&handheld), ["gen-lang", "gen-scale", "gen-instant-menus", "gen-nav-sounds", "gen-scroll", "gen-smooth-scroll"]);
    let desktop = interface_rows_for_surface(local(), true, false, || {
        toggle("gen-start-bp", "", "", false, act(|_, _, _| {}))
    });
    assert_eq!(keys(&desktop), ["gen-lang", "gen-start-bp", "gen-scale", "gen-instant-menus", "gen-nav-sounds", "gen-scroll", "gen-smooth-scroll"]);
}

#[cfg(test)]
#[test]
fn w51_store_platform_edit_rejects_replaced_selection_even_after_aba() {
    let rows=[(0,"Windows",false),(1,"macOS",true),(2,"Linux",false)];
    assert!(platform_receipt_matches(Some(3),3,&rows,1,true));
    assert!(!platform_receipt_matches(Some(3),5,&rows,1,true));
    assert!(!platform_receipt_matches(Some(3),3,&rows,1,false));
    assert!(!platform_receipt_matches(Some(3),3,&rows,6,false));
    assert!(platform_receipt_matches(None,5,&rows,1,true),"legacy source still checks exact row");
}

#[cfg(test)]
#[test]
fn w51_account_unknown_offline_is_not_an_off_switch() {
    for key in ["acct-offline", "net-offline-mode"] {
        let row = |view| session_offline_mode_row(key, view, act(|_, _, _| {}));
        for (note, expected) in [
            (t!("Reconnecting…"), t!("Reconnecting…")),
            (t!("Unavailable"), t!("Unavailable")),
            ("", t!("Unknown")),
        ] {
            assert!(matches!(row(transition::View { note, ..Default::default() }),
                Row::Info { value, .. } if value == expected));
        }
        for offline in [false, true] {
            assert!(matches!(row(transition::View {
                offline: Some(offline), available: true, ..Default::default()
            }), Row::Toggle { key: actual, on, enabled: true, .. } if actual == key && on == offline));
        }
        assert!(matches!(row(transition::View {
            offline: Some(false), available: true, review: Some(true), ..Default::default()
        }), Row::Toggle { on: false, enabled: false, .. }));
    }
}

#[cfg(test)]
#[test]
fn w52_library_remote_play_notice_remains_read_only_without_a_dedicated_page() {
    for (steam_skin, launcher) in [(false, false), (false, true), (true, false), (true, true)] {
        match library_remote_play_fallback(steam_skin, launcher) {
            None => assert!(steam_skin && launcher),
            Some(Row::Info { label, value }) => {
                assert!(!(steam_skin && launcher));
                assert_eq!(label, crate::bigpicture::remote_play::settings_title());
                assert_eq!(value, crate::bigpicture::remote_play::settings_short_status());
            }
            _ => panic!("a Remote Play fallback must never carry an action"),
        }
    }
}

#[cfg(test)]
#[test]
fn w49_store_platform_rows_keep_zero_selection_as_all_and_exact_keys() {
    let rows = store_platform_rows(vec![(0, "Windows", false), (1, "macOS", false), (2, "Linux", false)]);
    assert!(matches!(&rows[0], Row::Info { value, .. } if value == t!("All platforms")));
    assert_eq!(rows.len(), 4);
    for (i, row) in rows[1..].iter().enumerate() {
        assert!(matches!(row, Row::Toggle { key, on: false, enabled: true, .. }
            if key == &format!("store-platform-{i}")));
    }
    let rows = store_platform_rows(vec![(0, "Windows", false), (1, "macOS", true), (2, "Linux", false)]);
    assert!(matches!(&rows[0], Row::Info { value, .. } if value == &i18n::tr_dyn("macOS")));
    assert!(matches!(&rows[2], Row::Toggle { key, on: true, .. } if key == "store-platform-1"));
    assert!(store_platform_rows(Vec::new()).is_empty());
}

#[cfg(test)]
#[test]
fn launcher_store_keeps_home_readout_independent_of_descriptor_availability() {
    let unavailable = project_store_rows(None, Some(false));
    assert_eq!(unavailable.len(), 2);
    assert!(matches!(&unavailable[0], Row::Info { value, .. } if value == t!("Store extension unavailable")));
    assert!(matches!(&unavailable[1], Row::Info { value, .. } if value == t!("Off")));
    let ready = project_store_rows(Some(vec![toggle("fixture", "", "", true, act(|_, _, _| {}))]), Some(true));
    assert!(matches!(&ready[0], Row::Toggle { key, on: true, .. } if key == "fixture"));
    assert!(matches!(&ready[1], Row::Info { value, .. } if value == t!("On")));
    assert_eq!(project_store_rows(None, None).len(), 1);
}

#[cfg(test)]
#[test]
fn account_readback_rejects_stale_row_and_mismatched_payload_owner() {
    let mut state = client::State::default();
    let login = |steam_id| client::Event::LoggedIn { steam_id, account: format!("account-{steam_id}") };
    state.apply(&login(7));
    state.personas.insert(7, model::Persona { steam_id: 7, name: "first".into(), ..Default::default() });
    assert_eq!(account_persona(&state, Some(7)).unwrap().name, "first");
    state.apply(&login(8));
    assert!(account_persona(&state, Some(7)).is_none());
    state.personas.insert(8, model::Persona { steam_id: 7, ..Default::default() });
    assert!(account_persona(&state, Some(8)).is_none());
    state.apply(&client::Event::LoggedOut { reason: String::new() });
    assert!(!crate::offline_ui::matches_session(&state, Some(8)));
}

fn startup_big_picture_row(bp: &BigPicture, f: &Frame) -> Row {
    toggle(
        "gen-start-bp",
        t!("Start Aurora in Big Picture"),
        if client::STANDALONE_ARM { t!("The handheld launcher always starts in Big Picture.") } else { "" },
        // The handheld launcher always opens Big Picture, so the
        // switch must not read "off" next to that statement.
        client::STANDALONE_ARM || f.app.prefs.bigpicture_start || (bp.system.is_steam_deck() && !f.app.prefs.bigpicture_start_explicit),
        act(|bp, f, _| {
            let prefs = &mut f.app.prefs;
            let current = prefs.bigpicture_start || (bp.system.is_steam_deck() && !prefs.bigpicture_start_explicit);
            prefs.bigpicture_start = !current;
            prefs.bigpicture_start_explicit = true;
        }),
    )
}

pub(super) fn general_rows(bp: &mut BigPicture, f: &mut Frame, flags: AppFlags) -> Vec<Row> {
    let [scale, animations, navigation_sounds, language, scroll_speed, smooth_scrolling] =
        local_interface_rows(bp, f, flags.scroll_speed, flags.smooth_scroll);
    let mut rows = vec![scale, animations, navigation_sounds];
    if desktop_settings_available(bp, f) {
        rows.push(toggle(
            "gen-fullscreen",
            t!("Fullscreen"),
            t!("Press F11 to switch at any time in Big Picture."),
            !bp.is_windowed(),
            act(|bp, _, ctx| bp.toggle_fullscreen(ctx)),
        ));
        rows.push(startup_big_picture_row(bp, f));
    }
    rows.extend([language, scroll_speed, smooth_scrolling, toggle(
            "gen-auto-offline",
            t!("Start offline when Steam is unreachable"),
            t!("Automatically fall back to cached offline mode if no network is available."),
            f.app.prefs.auto_offline,
            act(|_, f, _| f.app.prefs.auto_offline = !f.app.prefs.auto_offline),
        )]);
    if desktop_settings_available(bp, f) {
        rows.push(Row::Button {
            key: "gen-desktop".into(),
            icon: icons::GEAR,
            label: t!("All settings (leaves Big Picture)").to_string(),
            danger: false,
            checked: false,
            act: act(|bp, f, ctx| {
                if desktop_settings_available(bp, f) {
                    bp.leave(ctx);
                    f.actions.push(Action::Navigate { page: "settings".into(), arg: None });
                }
            }),
        });
    }
    rows
}

pub(super) fn desktop_settings_available(bp: &BigPicture, f: &Frame) -> bool {
    // The host behind a standalone/overlay launcher cannot navigate to desktop
    // settings even when a button with that key exists in an older row supplier.
    !client::STANDALONE_ARM && !bp.in_game() && !f.app.demo && !f.app.exiting
}

#[cfg(test)]
#[test]
fn m55o_scale_restore_and_language_receipt_are_independent_across_quick_changes() {
    use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(1100., 600.));
    let keys = client::game_language::PLATFORM;
    let english = i18n::Lang::English;
    let french = i18n::Lang::French;
    let long_key = "brazilian";
    let english_index = keys.iter().position(|&key| key == "english").unwrap();
    let long_index = keys.iter().position(|&key| key == long_key).unwrap();
    let french_index = keys.iter().position(|&key| key == "french").unwrap();

    for (legacy, before, after) in [(1.23, 2, 3), (1.42, 4, 5)] {
        let manual = View::from_manual(legacy).unwrap();
        let auto = manual.request_auto(true).unwrap();
        assert_eq!(auto.request_auto(false), Some(manual));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for scale in [1.0, 1.42, 1.5] {
                let Row::Choice { wide_slider: Some(disabled), slider_fraction: Some(saved), value, .. } =
                    display_view_slider(legacy, true, step_act(|_,_,_,_| {})) else { panic!("Display rail") };
                assert_eq!(value, format!("{}%", (legacy*100.).round() as u32));
                assert!(!disabled.enabled);
                let field = egui::Rect::from_min_size(egui::pos2(25., 50.), egui::vec2(400., 28.*scale));
                let geom = primitives::compute_sp_slider_geometry(field, saved, scale);
                assert_eq!(settings_wide_slider_pick(disabled, Some(saved), field, scale, geom.track.right()), None);

                let Row::Choice { wide_slider: Some(enabled), slider_fraction: Some(fraction), value, .. } =
                    accessibility_view_slider(auto, step_act(|_,_,_,_| {})) else { panic!("Accessibility rail") };
                assert_eq!(value, t!("Automatic"));
                assert_eq!(fraction, saved);
                assert!(enabled.enabled);
                let geom = primitives::compute_sp_slider_geometry(field, fraction, scale);
                for index in [before, after] {
                    let x = geom.track.left() + geom.track.width() * index as f32 / 5.;
                    let picked = settings_wide_slider_pick(enabled, Some(fraction), field, scale, x);
                    assert_eq!(picked, Some(index));
                    let next = accessibility_view_change(auto, ChoiceChange::Pick(picked.unwrap())).unwrap();
                    assert_eq!(next, View::Manual(SIZES[index]));
                    let Row::Choice { slider_fraction: Some(new_fraction), value, .. } =
                        accessibility_view_slider(next, step_act(|_,_,_,_| {})) else { panic!() };
                    assert!((new_fraction - index as f32 / 5.).abs() < 0.000_01);
                    assert_eq!(value, format!("{}%", (SIZES[index]*100.).round() as u32));
                    assert_eq!(next.request_auto(true).unwrap().request_auto(false), Some(next));
                }

                // 125% legacy text has its own even steps; at the same
                // pointer fractions it must not inherit the uneven View steps.
                let text = WideSlider { kind: WideSliderKind::TextScale,
                    steps: TEXT_SCALE_STEPS.len(), enabled: true };
                let text_track = primitives::compute_sp_slider_geometry(field, 0.5, scale).track;
                for (index, pct) in [(2, 120), (3, 130)] {
                    let x = text_track.left() + text_track.width() * index as f32 / 5.;
                    let picked = settings_wide_slider_pick(text, Some(0.5), field, scale, x);
                    assert_eq!(picked, Some(index));
                    assert_eq!(TEXT_SCALE_STEPS[picked.unwrap()], pct);
                    assert_ne!(pct, (SIZES[index]*100.).round() as u8);
                }
                assert_eq!(auto.request_auto(false), Some(manual));
                // The language source survives rail changes; a runtime-only
                // language keeps the translated UI independent of the saved key.
                let Row::Choice { key, value, step, .. } =
                    system_language_row_for(english, Some(long_key)) else { panic!("language row") };
                assert_eq!(key, "gen-lang");
                assert_eq!(value, "Português (Brasil)");
                let menu = step.menu.unwrap();
                assert_eq!(menu.selected, Some(long_index));
                assert_eq!(menu.entries[long_index].0, long_key);
                let galley = ui.painter().layout_no_wrap(value.clone(), egui::FontId::proportional(18.*scale), egui::Color32::WHITE);
                assert!(galley.size().x < 300.*scale);
                ui.painter().galley(egui::pos2(25., 180.), galley, egui::Color32::WHITE);
                assert_eq!(system_language_choice(long_index, ChoiceChange::Pick(long_index)), None);
                assert_eq!(system_language_choice(english_index, ChoiceChange::Pick(long_index)), Some((long_key, None)));
                assert_eq!(system_language_choice(long_index, ChoiceChange::Pick(french_index)), Some(("french", Some(french))));
                // IPC and local saved values may change independently during
                // quick switches; the painted action cannot be replayed.
                let receipt = |locale, ipc, saved, generation|
                    system_language_receipt_current(english, Some(long_key), 31, locale, ipc, saved, generation);
                assert!(receipt(english, Some(long_key), Some(long_key), 31));
                assert!(!receipt(english, Some(long_key), Some("french"), 31));
                assert!(!receipt(english, Some("french"), Some(long_key), 31));
                assert!(!receipt(french, Some(long_key), Some(long_key), 31));
                assert!(!receipt(english, Some(long_key), Some(long_key), 32));
                // Returning after fully applied translated key starts on the
                // new checked row, not the old unlocalized runtime candidate.
                let Row::Choice { value, step, .. } =
                    system_language_row_for(french, Some("french")) else { panic!() };
                assert_eq!(value, french.native_name());
                assert_eq!(step.menu.unwrap().selected, Some(french_index));
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(auto.manual_restore_value(), legacy);
    }
}
