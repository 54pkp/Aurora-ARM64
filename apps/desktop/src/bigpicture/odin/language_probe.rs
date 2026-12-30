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

fn launch_options() -> Id {
    Id::unique(("bp-launch-options", APP))
}

fn general(id: Id) -> Option<&'static str> {
    [
        ("bp-manage-fav", "lang-fav"),
        ("bp-manage-hidden", "lang-hidden"),
        ("bp-manage-overlay", "lang-overlay"),
    ].into_iter().find_map(|(key, name)| (id == Id::unique((key, APP))).then_some(name))
}

fn choice(id: Id) -> Option<&'static str> {
    LANGUAGES.iter().zip([
        "lang-en", "lang-ja", "lang-zh", "lang-tw", "lang-ko", "lang-fr", "lang-ru", "lang-es", "lang-de", "lang-nl",
        "lang-sp", "lang-pl", "lang-tr", "lang-br", "lang-it", "lang-pt", "lang-ar", "lang-uk",
    ]).find_map(|(code, name)| (id == row(code)).then_some(name))
}

// An unavailable snapshot must not count as restoring the default.
fn stage(page: Page, id: Id, selected: Option<&str>) -> &'static str {
    let saved = match selected {
        Some("schinese") => true,
        Some("") => false,
        _ => return "page",
    };
    match page {
        Page::GameManage(APP) if id == link() => if saved { "lang-saved" } else { "lang-open" },
        Page::GameManage(APP) if id == launch_options() => "lang-options",
        Page::GameManage(APP) => general(id).unwrap_or("page"),
        Page::GameLanguage(APP) if id == super::super::game_language::preference_review_row(APP, false) => "lang-review-cancel",
        Page::GameLanguage(APP) if id == super::super::game_language::preference_review_row(APP, true) => "lang-review-apply",
        Page::GameLanguage(APP) if id == row("") => if saved { "lang-clear" } else { "lang-default" },
        Page::GameLanguage(APP) if saved && id == row("schinese") => "lang-selected",
        Page::GameLanguage(APP) if saved && id == Id::unique(("game-language-info", APP)) => "lang-info",
        Page::GameLanguage(APP) => choice(id).unwrap_or("page"),
        _ => "page",
    }
}

fn ready(bp: &BigPicture) -> bool {
    bp.active && bp.surface == PictureSurface::Pages && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.launch_dialog && !bp.osk_open() && bp.queued.is_empty() && !bp.slot.active(APP)
}

pub(super) fn label(bp: &BigPicture, app: &mut SteamApp, actions: &mut Vec<Action>) -> &'static str {
    if !app.demo || app.state.phase != client::state::Phase::LoggedIn || app.state.account != "demo"
        || !app.local.games.is_empty() || !app.local.installations.is_empty() || !ready(bp)
    {
        return "page";
    }
    let Some(id) = bp.focus.current.filter(|id| bp.focus.exists(*id)) else { return "page" };
    let selected = with_library(app, actions, |lib, _| lib.game_manage_snapshot(APP).language);
    stage(bp.page(), id, selected.as_deref())
}

// The new Launch options row is a real stop between Overlay and Language.
// Never press A there. A second Down must be on another frame (two moves
// in the same frame collapse into one), and only on the original visit.
pub(super) fn after_overlay(bp: &BigPicture, visit: f64) -> Option<Press> {
    (ready(bp) && bp.page() == Page::GameManage(APP) && bp.page_since == visit
        && bp.focus.current == Some(launch_options()) && bp.focus.exists(launch_options())
        && bp.focus.exists(link()) && !bp.focus.by_pointer)
        .then_some(Press::Move(Dir::Down))
}

fn button(bp: &BigPicture, last: Option<&str>, up: bool, trial: &mut super::pinyin_probe::Trial) -> Option<Press> {
    if !ready(bp) || trial.running() { return None; }
    let id = bp.focus.current.filter(|id| bp.focus.exists(*id))?;
    let name = last?;
    match (bp.page(), name, up) {
        (Page::GameManage(APP), "lang-open" | "lang-saved", false) if id == link() => Some(Press::A),
        (Page::GameManage(APP), _, false) if general(id) == Some(name) => {
            if name == "lang-overlay" {
                trial.launch_step = Some(bp.page_since);
            }
            Some(Press::Move(Dir::Down))
        }
        (Page::GameLanguage(APP), "lang-zh", false) if id == row("schinese") => Some(Press::A),
        (Page::GameLanguage(APP), "lang-clear", false) if id == row("") => Some(Press::A),
        (Page::GameLanguage(APP), "lang-review-cancel", false)
            if id == super::super::game_language::preference_review_row(APP, false) => Some(Press::Move(Dir::Down)),
        (Page::GameLanguage(APP), "lang-review-apply", false)
            if id == super::super::game_language::preference_review_row(APP, true) => Some(Press::A),
        (Page::GameLanguage(APP), "lang-default", false) if id == row("") => Some(Press::Move(Dir::Down)),
        (Page::GameLanguage(APP), "lang-selected", _) if id == row("schinese") => {
            Some(Press::Move(if up { Dir::Up } else { Dir::Down }))
        }
        (Page::GameLanguage(APP), "lang-en" | "lang-ja", true) if choice(id) == Some(name) => Some(Press::Move(Dir::Up)),
        (Page::GameLanguage(APP), _, false) if choice(id) == Some(name) => Some(Press::Move(Dir::Down)),
        _ => None,
    }
}

fn drive(d: &mut Drawer, up: bool) {
    if d.closing || !d.keys.is_empty() || !d.events.is_empty() || d.ime.running() || !ready(&d.sheet) {
        return;
    }
    if !up && d.sheet.page() == Page::Tab(Tab::Home) && d.last_label == Some("home") {
        d.sheet.open(Page::GameManage(APP), d.started.elapsed().as_secs_f64());
    } else if let Some(key) = button(&d.sheet, d.last_label, up, &mut d.ime) {
        d.keys.push(key);
    } else {
        return;
    }
    d.dirty = true;
}

pub(super) fn advance(d: &mut Drawer) {
    drive(d, false);
}

pub(super) fn previous(d: &mut Drawer) {
    drive(d, true);
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;
    use super::super::pinyin_probe::Trial;
    use crate::bigpicture::focus::Place;
    use crate::builtin::library::Library;
    use egui::{Context, Rect, Vec2, pos2, vec2};

    // Register rows with the real Focus implementation. Each navigation
    // sequence has one actual egui context (owner) and advancing physical
    // frame numbers. A brand-new context on every step is a handoff: the
    // real Focus fence must suppress those unpainted moves/confirm edges.
    // The next highlighted ID still comes from a move, never an assignment.
    fn frame(ctx: &Context, textures: &mut FrameTextures, bp: &mut BigPicture, rows: &[Id], key: Option<Press>, size: Vec2) -> Option<Id> {
        let screen = Rect::from_min_size(pos2(0., 0.), size);
        let offset = bp.scroller("page").target;
        let mut hit = None;
        let mut input = key;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let key = input.take();
            let dir = if let Some(Press::Move(dir)) = key { Some(dir) } else { None };
            bp.focus.begin(ui, dir, key == Some(Press::A));
            for (i, id) in rows.iter().enumerate() {
                let top = 100. + i as f32 * 62. - offset;
                let rect = Rect::from_min_size(pos2(40., top), vec2(size.x - 80., 54.));
                if bp.focus.item(ui, *id, rect, screen, Place::Page).activated {
                    assert!(hit.replace(*id).is_none());
                }
            }
            bp.focus.end(&rows[..1], Id::NULL);
        });
        // This headless fixture owns no renderer. Consume its real output
        // before the next frame on the same context.
        textures.finish(&mut output);
        hit
    }

    /// Opening/returning a page retires the old input geometry. If end()
    /// chose the first row during the restore pass, that row must own a
    /// subsequent real visible registration before the first fresh move.
    fn open_visible(ctx: &Context, textures: &mut FrameTextures, bp: &mut BigPicture, rows: &[Id], size: Vec2) {
        assert!(frame(ctx, textures, bp, rows, None, size).is_none());
        assert_eq!(bp.focus.current, Some(rows[0]));
        assert!(frame(ctx, textures, bp, rows, None, size).is_none());
        assert_eq!(bp.focus.current, Some(rows[0]));
        let (rect, _) = bp.focus.focused().expect("restored row must be registered");
        assert!(Rect::from_min_size(pos2(0., 0.), size).contains_rect(rect));
    }

    fn manage() -> [Id; 5] {
        ["bp-manage-fav", "bp-manage-hidden", "bp-manage-overlay", "bp-launch-options", "bp-manage-language"]
            .map(|k| Id::unique((k, APP)))
    }

    fn at_options(ctx: &Context, textures: &mut FrameTextures) -> (BigPicture, Trial) {
        let mut bp = BigPicture::game_drawer();
        bp.bind_chat_account(7);
        bp.switch_tab(Tab::Home, 0., true);
        bp.open(Page::GameManage(APP), 1.);
        let mut trial = Trial::default();
        let size = vec2(1280., 720.);
        open_visible(ctx, textures, &mut bp, &manage(), size);
        for label in ["lang-fav", "lang-hidden", "lang-overlay"] {
            assert_eq!(stage(bp.page(), bp.focus.current.unwrap(), Some("")), label);
            let key = button(&bp, Some(label), false, &mut trial);
            assert_eq!(key, Some(Press::Move(Dir::Down)));
            assert_eq!(frame(ctx, textures, &mut bp, &manage(), key, size), None);
        }
        assert_eq!(bp.focus.current, Some(launch_options()));
        assert!(trial.running());
        (bp, trial)
    }

    #[test]
    fn w50_language_probe_context_handoff_consumes_old_move_before_fresh_input() {
        let first = Context::default();
        let mut first_textures = FrameTextures::default();
        let next = Context::default();
        let mut next_textures = FrameTextures::default();
        let mut bp = BigPicture::game_drawer();
        bp.open(Page::GameManage(APP), 1.);
        let rows = manage();
        let size = vec2(1280., 720.);
        let mut trial = Trial::default();
        assert!(frame(&first, &mut first_textures, &mut bp, &rows, None, size).is_none());
        assert_eq!(bp.focus.current, Some(rows[0]));
        let move_down = button(&bp, Some("lang-fav"), false, &mut trial);
        assert_eq!(move_down, Some(Press::Move(Dir::Down)));

        // A new input-context owner cannot inherit yesterday's movement.
        assert!(frame(&next, &mut next_textures, &mut bp, &rows, move_down, size).is_none());
        assert_eq!(bp.focus.current, Some(rows[0]));
        // Neutral registration alone must not replay that old edge.
        assert!(frame(&next, &mut next_textures, &mut bp, &rows, None, size).is_none());
        assert_eq!(bp.focus.current, Some(rows[0]));
        let fresh = button(&bp, Some("lang-fav"), false, &mut trial);
        assert_eq!(fresh, Some(Press::Move(Dir::Down)));
        assert!(frame(&next, &mut next_textures, &mut bp, &rows, fresh, size).is_none());
        assert_eq!(bp.focus.current, Some(rows[1]));
        assert_eq!(stage(bp.page(), rows[1], Some("")), "lang-hidden");
    }

    #[test]
    fn language_probe_crosses_launch_options_then_returns_through_the_same_link() {
        let ctx = &Context::default();
        let mut textures = FrameTextures::default();
        let (mut bp, mut trial) = at_options(ctx, &mut textures);
        let size = vec2(1280., 720.);
        assert_eq!(stage(bp.page(), bp.focus.current.unwrap(), Some("")), "lang-options");
        let second = trial.before_frame(&bp);
        assert_eq!(second, Some(Press::Move(Dir::Down)));
        assert_eq!(trial.before_frame(&bp), None);
        assert_eq!(button(&bp, Some("lang-open"), false, &mut trial), None);
        assert_eq!(frame(ctx, &mut textures, &mut bp, &manage(), second, size), None);
        assert_eq!(bp.focus.current, Some(link()));
        let key = button(&bp, Some("lang-open"), false, &mut trial);
        assert_eq!(frame(ctx, &mut textures, &mut bp, &manage(), key, size), Some(link()));
        bp.open(Page::GameLanguage(APP), 2.);
        bp.back(3.);
        assert_eq!(bp.page(), Page::GameManage(APP));
        assert_eq!(bp.focus.current, Some(link()));
        bp.back(4.);
        assert_eq!(bp.page(), Page::Tab(Tab::Home));
        bp.back(5.);
        assert!(!bp.active && !bp.osk_open());
    }

    #[test]
    fn language_probe_interrupted_move_is_consumed_without_replay() {
        for change in 0..4 {
            let ctx = &Context::default();
            let mut textures = FrameTextures::default();
            let (mut bp, mut trial) = at_options(ctx, &mut textures);
            match change {
                0 => bp.launch_dialog = true,
                1 => bp.queued.push(Press::B),
                2 => { let _ = bp.bind_chat_account(8); }
                _ => {
                    bp.open(Page::Settings, 2.);
                    bp.back(3.);
                    assert_eq!(bp.focus.current, Some(launch_options()));
                }
            }
            assert_eq!(trial.before_frame(&bp), None);
            assert!(!trial.running());
            bp.queued.clear();
            bp.launch_dialog = false;
            assert_eq!(trial.before_frame(&bp), None);
        }
    }

    #[test]
    fn language_probe_saved_choice_requires_the_right_row_before_clear() {
        let ctx = &Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::game_drawer();
        bp.open(Page::GameLanguage(APP), 1.);
        let mut trial = Trial::default();
        let mut lib = Library::default();
        let size = vec2(1280., 720.);
        let rows = ["", "english", "japanese", "schinese"].map(row);
        open_visible(ctx, &mut textures, &mut bp, &rows, size);
        assert_eq!(stage(bp.page(), rows[0], None), "page");
        assert_eq!(stage(Page::GameManage(APP), link(), Some("japanese")), "page");
        assert_eq!(stage(Page::GameManage(APP + 1), link(), Some("")), "page");
        for name in ["lang-default", "lang-en", "lang-ja", "lang-zh"] {
            let id = bp.focus.current.unwrap();
            assert_eq!(stage(bp.page(), id, Some("")), name);
            let key = button(&bp, Some(name), false, &mut trial);
            let activated = frame(ctx, &mut textures, &mut bp, &rows, key, size);
            if name == "lang-zh" {
                assert_eq!(activated, Some(row("schinese")));
                lib.set_game_language(APP, "schinese");
            } else {
                assert!(activated.is_none());
            }
        }
        let saved = lib.game_manage_snapshot(APP).language;
        assert_eq!(stage(Page::GameManage(APP), link(), Some(&saved)), "lang-saved");
        assert_eq!(button(&bp, Some("lang-clear"), false, &mut trial), None);
        for name in ["lang-selected", "lang-ja", "lang-en"] {
            assert_eq!(stage(bp.page(), bp.focus.current.unwrap(), Some(&saved)), name);
            let key = button(&bp, Some(name), true, &mut trial);
            assert_eq!(key, Some(Press::Move(Dir::Up)));
            assert!(frame(ctx, &mut textures, &mut bp, &rows, key, size).is_none());
        }
        assert_eq!(stage(bp.page(), bp.focus.current.unwrap(), Some(&saved)), "lang-clear");
        assert_eq!(lib.game_manage_snapshot(APP).language, "schinese");
        let key = button(&bp, Some("lang-clear"), false, &mut trial);
        assert_eq!(frame(ctx, &mut textures, &mut bp, &rows, key, size), Some(row("")));
        lib.set_game_language(APP, "");
        assert_eq!(stage(bp.page(), rows[0], Some(&lib.game_manage_snapshot(APP).language)), "lang-default");
    }

    #[test]
    fn language_probe_reaches_store_only_notes_with_scrolled_rows() {
        let app = model::OwnedApp {
            app_id: APP, supported_languages: LANGUAGES.iter().map(|s| s.to_string()).collect(), ..Default::default()
        };
        let choices = client::game_language::choices(&app);
        assert_eq!((choices.len(), client::game_language::in_game_only(&app).len()), (18, 4));
        let mut rows = vec![row("")];
        rows.extend(choices.iter().map(|s| row(s)));
        rows.push(Id::unique(("game-language-info", APP)));
        for size in [vec2(1280., 720.), vec2(1920., 1080.)] {
            let ctx = &Context::default();
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::game_drawer();
            bp.open(Page::GameLanguage(APP), 1.);
            let mut trial = Trial::default();
            open_visible(ctx, &mut textures, &mut bp, &rows, size);
            let mut lib = Library::default();
            for expected in rows.iter().skip(1) {
                let id = bp.focus.current.unwrap();
                let saved = lib.game_manage_snapshot(APP).language;
                if id == row("schinese") {
                    let name = stage(bp.page(), id, Some(&saved));
                    assert_eq!(name, "lang-zh");
                    let key = button(&bp, Some(name), false, &mut trial);
                    assert_eq!(frame(ctx, &mut textures, &mut bp, &rows, key, size), Some(id));
                    lib.set_game_language(APP, "schinese");
                }
                let saved = lib.game_manage_snapshot(APP).language;
                let label = stage(bp.page(), id, Some(&saved));
                let key = button(&bp, Some(label), false, &mut trial);
                assert_eq!(key, Some(Press::Move(Dir::Down)));
                assert!(frame(ctx, &mut textures, &mut bp, &rows, key, size).is_none());
                assert_eq!(bp.focus.current, Some(*expected));
                let (rect, _) = bp.focus.focused().unwrap();
                let scroll = bp.scroller("page");
                let top = rect.top() + scroll.target;
                scroll.reveal(top, top + rect.height(), size.y, 0.2 * size.y);
                scroll.clamp(100. + 62. * rows.len() as f32, size.y);
            }
            assert!(bp.scroller("page").target > 0.);
            frame(ctx, &mut textures, &mut bp, &rows, None, size);
            let (rect, _) = bp.focus.focused().unwrap();
            assert!(rect.top() >= 0. && rect.bottom() <= size.y);
            let saved = lib.game_manage_snapshot(APP).language;
            assert_eq!(stage(bp.page(), bp.focus.current.unwrap(), Some(&saved)), "lang-info");
            assert_eq!(button(&bp, Some("lang-info"), false, &mut trial), None);
        }
    }

    #[test]
    fn m28u_language_probe_review_cancel_and_apply_preserve_explicit_preference() {
        let ctx = &Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::game_drawer();
        bp.open(Page::GameLanguage(APP), 1.);
        let mut trial = Trial::default();
        let mut lib = Library::default();
        let size = vec2(1280., 720.);
        let list_rows = ["", "english", "japanese", "schinese"].map(row);
        let review_rows = [
            crate::bigpicture::game_language::preference_review_row(APP, false),
            crate::bigpicture::game_language::preference_review_row(APP, true),
        ];

        lib.set_game_language(APP + 1, "japanese");

        // Every review starts from a fresh activation in the list. Repainting
        // the same review IDs after Apply retains Apply focus; the intervening
        // list registration is what actually retires that focus.
        for (saved, choose, cancel) in [
            ("", "schinese", true),
            ("", "schinese", false),
            ("schinese", "", true),
            ("schinese", "", false),
        ] {
            assert_eq!(lib.game_manage_snapshot(APP).language, saved);
            open_visible(ctx, &mut textures, &mut bp, &list_rows, size);
            assert_eq!(button(&bp, Some("lang-review-apply"), false, &mut trial), None,
                "a stale review label cannot activate a row after returning to the list");
            if choose == "schinese" {
                for name in ["lang-default", "lang-en", "lang-ja"] {
                    assert_eq!(stage(bp.page(), bp.focus.current.unwrap(), Some(saved)), name);
                    let key = button(&bp, Some(name), false, &mut trial);
                    assert_eq!(key, Some(Press::Move(Dir::Down)));
                    assert!(frame(ctx, &mut textures, &mut bp, &list_rows, key, size).is_none());
                }
            }
            let name = if choose.is_empty() { "lang-clear" } else { "lang-zh" };
            assert_eq!(stage(bp.page(), bp.focus.current.unwrap(), Some(saved)), name);
            let key = button(&bp, Some(name), false, &mut trial);
            assert_eq!(key, Some(Press::A));
            assert_eq!(frame(ctx, &mut textures, &mut bp, &list_rows, key, size), Some(row(choose)));
            assert_eq!(lib.game_manage_snapshot(APP).language, saved);

            open_visible(ctx, &mut textures, &mut bp, &review_rows, size);
            assert_eq!(stage(bp.page(), review_rows[0], Some(saved)), "lang-review-cancel");
            assert_eq!(button(&bp, Some("lang-review-cancel"), true, &mut trial), None);
            if cancel {
                assert_eq!(frame(ctx, &mut textures, &mut bp, &review_rows, Some(Press::A), size), Some(review_rows[0]));
                assert_eq!(lib.game_manage_snapshot(APP).language, saved);
            } else {
                let move_apply = button(&bp, Some("lang-review-cancel"), false, &mut trial);
                assert_eq!(move_apply, Some(Press::Move(Dir::Down)));
                assert_eq!(frame(ctx, &mut textures, &mut bp, &review_rows, move_apply, size), None);
                assert_eq!(bp.focus.current, Some(review_rows[1]));
                assert_eq!(stage(bp.page(), review_rows[1], Some(saved)), "lang-review-apply");
                assert_eq!(button(&bp, Some("lang-review-apply"), true, &mut trial), None);
                let confirm = button(&bp, Some("lang-review-apply"), false, &mut trial);
                assert_eq!(confirm, Some(Press::A));
                assert_eq!(frame(ctx, &mut textures, &mut bp, &review_rows, confirm, size), Some(review_rows[1]));
                lib.set_game_language(APP, choose);
                assert_eq!(lib.game_manage_snapshot(APP).language, choose);
            }
            assert_eq!(lib.game_manage_snapshot(APP + 1).language, "japanese");
        }

        open_visible(ctx, &mut textures, &mut bp, &list_rows, size);
        assert_eq!(stage(bp.page(), bp.focus.current.unwrap(), Some(&lib.game_manage_snapshot(APP).language)), "lang-default");
    }
}
