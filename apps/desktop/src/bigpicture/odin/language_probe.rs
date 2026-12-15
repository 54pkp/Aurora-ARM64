//! One closed controller path through a fictional title. A probe can request
//! only the next transition; the selected row and page must both agree.
use super::super::{Dir, PictureSurface, screens::with_library};
use super::{Action, BigPicture, Drawer, Page, Press, SteamApp, Tab};
use egui::Id;
use std::path::Path;

pub(crate) const APP: u32 = 999_908;
pub(crate) const LANGUAGES: &[&str] = &[
    "english",
    "japanese",
    "schinese",
    "tchinese",
    "koreana",
    "french",
    "russian",
    "latam",
    "german",
    "dutch",
    "spanish",
    "polish",
    "turkish",
    "brazilian",
    "italian",
    "portuguese",
    "arabic",
    "ukrainian",
    "welsh",
    "irish",
    "persian",
    "catalan",
];

pub(crate) fn enabled() -> bool {
    std::env::var("AURORA_LANGUAGE_FIXTURE").as_deref() == Ok("1")
        && std::env::var("HOME").as_deref() == Ok("/tmp/home")
        && std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1")
        && !Path::new("/dev/dri/card1").exists()
        && !Path::new("/dev/input").exists()
        && std::env::args().any(|v| v == "--no-local")
}

fn link() -> Id {
    Id::unique(("bp-manage-language", APP))
}
fn row(code: &str) -> Id {
    Id::unique(("game-language", APP, code))
}

pub(super) fn label(bp: &BigPicture, app: &mut SteamApp, actions: &mut Vec<Action>) -> &'static str {
    let current = bp.focus.current;
    let selected = with_library(app, actions, |lib, _| lib.game_manage_snapshot(APP).language).unwrap_or_default();
    match bp.page() {
        Page::GameManage(APP) => {
            for (key, name) in [
                ("bp-manage-fav", "lang-fav"),
                ("bp-manage-hidden", "lang-hidden"),
                ("bp-manage-overlay", "lang-overlay"),
            ] {
                if current == Some(Id::unique((key, APP))) {
                    return name;
                }
            }
            if current == Some(link()) {
                return if selected == "schinese" { "lang-saved" } else { "lang-open" };
            }
        }
        Page::GameLanguage(APP) => {
            if current == Some(Id::unique(("game-language-info", APP))) {
                return "lang-info";
            }
            if current == Some(row("schinese")) && selected == "schinese" {
                return "lang-selected";
            }
            if current == Some(row("")) {
                return if selected.is_empty() { "lang-default" } else { "lang-clear" };
            }
            for (code, name) in LANGUAGES.iter().zip([
                "lang-en", "lang-ja", "lang-zh", "lang-tw", "lang-ko", "lang-fr", "lang-ru", "lang-es", "lang-de", "lang-nl",
                "lang-sp", "lang-pl", "lang-tr", "lang-br", "lang-it", "lang-pt", "lang-ar", "lang-uk",
            ]) {
                if current == Some(row(code)) {
                    return name;
                }
            }
        }
        _ => {}
    }
    "page"
}

pub(super) fn advance(d: &mut Drawer) {
    let bp = &mut d.sheet;
    if d.closing
        || !d.keys.is_empty()
        || !d.events.is_empty()
        || !bp.queued.is_empty()
        || bp.surface != PictureSurface::Pages
        || bp.menu.is_some()
        || bp.quick_access.is_some()
    {
        return;
    }
    let key = match (bp.page(), d.last_label, bp.focus.current) {
        (Page::Tab(Tab::Home), Some("home"), _) => {
            bp.open(Page::GameManage(APP), d.started.elapsed().as_secs_f64());
            d.dirty = true;
            return;
        }
        (Page::GameManage(APP), Some("lang-fav" | "lang-hidden" | "lang-overlay"), _) => Press::Move(Dir::Down),
        (Page::GameManage(APP), Some("lang-open" | "lang-saved"), Some(id)) if id == link() => Press::A,
        (Page::GameLanguage(APP), Some("lang-zh"), Some(id)) if id == row("schinese") => Press::A,
        (Page::GameLanguage(APP), Some("lang-clear"), Some(id)) if id == row("") => Press::A,
        (
            Page::GameLanguage(APP),
            Some(
                "lang-default" | "lang-en" | "lang-ja" | "lang-selected" | "lang-tw" | "lang-ko" | "lang-fr" | "lang-ru"
                | "lang-es" | "lang-de" | "lang-nl" | "lang-sp" | "lang-pl" | "lang-tr" | "lang-br" | "lang-it" | "lang-pt"
                | "lang-ar" | "lang-uk",
            ),
            _,
        ) => Press::Move(Dir::Down),
        _ => return,
    };
    d.keys.push(key);
    d.dirty = true;
}

pub(super) fn previous(d: &mut Drawer) {
    if matches!(d.sheet.page(), Page::GameLanguage(APP))
        && matches!(d.last_label, Some("lang-selected" | "lang-ja" | "lang-en"))
        && d.keys.is_empty()
        && !d.closing
    {
        d.keys.push(Press::Move(Dir::Up));
        d.dirty = true;
    }
}
