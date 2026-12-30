//! Fixed, local library-search exercise. No text or key IDs are accepted
//! from the socket. A press goes through normal controller hit testing.
use super::{BigPicture, Drawer, Page, PictureSurface, Press, Tab};
use crate::bigpicture::osk_prefs::{OskInputLanguage, OskPreferences};
use egui::Id;

#[derive(Clone, Copy)]
enum Input {
    Type(&'static str),
    SelectSecond,
    Layout,
    Button(Press),
}

use Input::{Button, SelectSecond, Type};
use Press::{B, Lb, Rb, Rt, ToggleOsk, X, Y};

// Expected results stay in memory. The report contains only stage names.
const STEPS: &[(Input, &str, &str, &str, usize)] = &[
    (Button(ToggleOsk), "ime-open", "", "", 0),
    (Type("nihao"), "ime-word", "", "nihao", 1),
    (Button(Y), "ime-commit", "你好", "", 0),
    (Type("shi"), "ime-first", "你好", "shi", 1),
    (Button(Rb), "ime-next", "你好", "shi", 2),
    (Button(Lb), "ime-prev", "你好", "shi", 1),
    (Button(Rb), "ime-return", "你好", "shi", 2),
    (SelectSecond, "ime-choice", "你好实", "", 0),
    (Button(X), "ime-erase", "你好", "", 0),
    (Type("shi"), "ime-edit", "你好", "shi", 1),
    (Button(X), "ime-short", "你好", "sh", 1),
    (Button(B), "ime-cancel", "你好", "", 0),
    (Type("youxiku"), "ime-phrase", "你好", "youxiku", 1),
    (Button(Rt), "ime-enter", "你好游戏库", "", 0),
    (Button(B), "ime-hide", "你好游戏库", "", 0),
    (Button(ToggleOsk), "ime-reopen", "你好游戏库", "", 0),
    (Type("shi"), "ime-switching", "你好游戏库", "shi", 1),
    (Input::Layout, "ime-english", "你好游戏库", "", 0),
    (Input::Layout, "ime-cyrillic", "你好游戏库", "", 0),
    (Input::Layout, "ime-chinese", "你好游戏库", "", 0),
    (Button(ToggleOsk), "ime-done", "你好游戏库", "", 0),
];

#[derive(Default)]
pub(super) struct Trial {
    done: usize,
    running: bool,
    budget: u8,
    // The probe emits discrete D-pad edges, not an indefinitely held pad.
    // Let each move release on a real neutral frame before the next edge,
    // including the first reveal of a freshly restored keyboard.
    navigation_release_pending: bool,
    // One pending Down across Launch options. This drawer already owns the per-frame probe hook.
    pub(super) launch_step: Option<f64>,
}

pub(super) fn letter(osk: &super::super::osk::OskState, text: &str) -> Option<Press> {
    let (raw, _) = osk.demo_composition()?;
    let ch = text.strip_prefix(raw)?.chars().next()?;
    let target = ["qwertyuiop", "asdfghjkl", "zxcvbnm"]
        .iter()
        .enumerate()
        .find_map(|(r, keys)| keys.find(ch).map(|c| Id::unique(("bp-osk-k", r + 1, c + 1))))?;
    if osk.focus.current == Some(target) {
        Some(Press::A)
    } else {
        osk.demo_direction(target).map(Press::Move)
    }
}

fn enable_probe_layouts(osk: &mut super::super::osk::OskState) {
    let mut prefs = OskPreferences::default();
    prefs.enable_language(OskInputLanguage::RuRu);
    osk.apply_preferences(prefs);
}

impl Trial {
    const LIMIT: u8 = 100;

    pub(super) fn start(d: &mut Drawer) {
        if !d.closing && d.keys.is_empty() && d.events.is_empty() && d.ime.begin(&d.sheet, d.last_label) {
            if d.ime.done == 0 {
                enable_probe_layouts(&mut d.sheet.osk);
            }
            d.dirty = true;
        }
    }

    fn library(bp: &BigPicture) -> bool {
        bp.active && bp.surface == PictureSurface::Pages && bp.page() == Page::Tab(Tab::Library)
            && bp.queued.is_empty() && bp.menu.is_none() && bp.quick_access.is_none() && !bp.launch_dialog
    }

    fn reached(bp: &BigPicture, index: usize) -> bool {
        let (_, label, query, raw, page) = STEPS[index];
        let open = !matches!(label, "ime-hide" | "ime-done");
        bp.osk_open() == open
            && (!open || bp.osk.focus.current.is_some())
            && bp.library_query == query
            && match label {
                "ime-english" | "ime-cyrillic" => {
                    bp.osk.demo_composition().is_none() && bp.osk.cyrillic == (label == "ime-cyrillic")
                }
                _ => bp.osk.demo_composition() == Some((raw, page)),
            }
    }

    fn begin(&mut self, bp: &BigPicture, last: Option<&str>) -> bool {
        if !Self::library(bp) || self.running || self.launch_step.is_some() || self.done >= STEPS.len() {
            return false;
        }
        if let Some(previous) = self.done.checked_sub(1) {
            if last != Some(STEPS[previous].1) || !Self::reached(bp, previous) {
                return false;
            }
        } else if bp.osk_open() || !bp.library_query.is_empty() || last != Some("library") {
            return false;
        }
        self.budget = Self::LIMIT;
        self.navigation_release_pending = false;
        self.running = true;
        true
    }

    pub(super) fn before_frame(&mut self, bp: &BigPicture) -> Option<Press> {
        // This frame hook runs only in the isolated drawer and with an empty
        // input queue. Consume the continuation even if navigation interrupted it.
        if let Some(visit) = self.launch_step.take() {
            return super::language_probe::after_overlay(bp, visit);
        }
        if !self.running || self.budget == 0 {
            return None;
        }
        if !Self::library(bp) {
            self.running = false;
            return None;
        }
        self.budget -= 1;
        if std::mem::take(&mut self.navigation_release_pending) {
            return None;
        }
        let toward = |target| {
            if !bp.osk_open() {
                None
            } else if bp.osk.focus.current == Some(target) {
                Some(Press::A)
            } else {
                bp.osk.demo_direction(target).map(Press::Move)
            }
        };
        let next = match STEPS[self.done].0 {
            // A single edge opens the OSK. Spend the remaining budget on real
            // rendering while waiting for a focusable key, never another toggle.
            Button(ToggleOsk) if self.budget + 1 != Self::LIMIT => None,
            Button(key) => Some(key),
            SelectSecond => toward(Id::unique(("bp-osk-pinyin", 3usize))),
            Type(text) => bp.osk_open().then(|| letter(&bp.osk, text)).flatten(),
            Input::Layout => toward(Id::unique(("bp-osk-k", 4usize, 1usize))),
        };
        self.navigation_release_pending = matches!(next, Some(Press::Move(_)));
        next
    }

    pub(super) fn after_frame(&mut self, bp: &BigPicture) -> &'static str {
        if self.running && self.budget < Self::LIMIT && Self::library(bp) && Self::reached(bp, self.done) {
            self.done += 1;
            self.running = false;
        }
        if self.running {
            if self.budget == 0 { "ime-failed" } else { "ime-moving" }
        } else if self.done > 0 {
            let last = self.done - 1;
            if Self::library(bp) && Self::reached(bp, last) { STEPS[last].1 } else { "page" }
        } else {
            "library"
        }
    }

    pub(super) fn running(&self) -> bool {
        self.launch_step.is_some() || (self.running && self.budget > 0)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;
    use crate::bigpicture::{osk, split_osk_field, typing_target_id};

    #[test]
    fn pinyin_probe_replays_all_stages_through_the_keyboard_without_submitting() {
        let screen = egui::Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(1280., 720.));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let theme = ui::Theme::default();
        let mut bp = BigPicture::game_drawer();
        bp.switch_tab(Tab::Library, 0., true);
        bp.osk.allow_pinyin(true);
        enable_probe_layouts(&mut bp.osk);
        let mut trial = Trial::default();
        let mut last = "library";
        let mut now = 0.;
        for &(_, expected, ..) in STEPS {
            assert!(trial.begin(&bp, Some(last)), "{expected}");
            let mut toggles = 0;
            let mut previous_move = false;
            for _ in 0..Trial::LIMIT {
                let mut input = osk::OskInput::default();
                let edge = trial.before_frame(&bp);
                if previous_move {
                    assert!(edge.is_none(), "a new D-pad edge needs a real neutral frame");
                }
                previous_move = matches!(edge, Some(Press::Move(_)));
                if let Some(key) = edge {
                    if matches!(key, Press::ToggleOsk) { toggles += 1; }
                    if bp.osk_open() {
                        input.handle_press(key, false);
                    } else {
                        assert_eq!(key, Press::ToggleOsk);
                        assert!(bp.toggle_osk());
                    }
                }
                let page = bp.page();
                let target = typing_target_id(&bp, &page).unwrap();
                let (keyboard, text) = split_osk_field(&mut bp, &page).unwrap();
                keyboard.sync_target(target, text);
                let mut pending = Some(input);
                let mut actions = Vec::new();
                now += 0.2;
                let raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() };
                let mut output = ctx.run_ui(raw, |ui| {
                    if let Some(input) = pending.take() {
                        actions = osk::draw_overlay(keyboard, ui, &theme, 0.72, screen, now, "Done", input);
                    }
                });
                textures.finish(&mut output);
                for action in actions {
                    let (state, text) = split_osk_field(&mut bp, &page).unwrap();
                    let result = osk::apply_overlay_action(state, text, action, None, false);
                    assert!(!result.submitted && !result.copy && !result.cut && !result.request_paste);
                    if result.hide {
                        assert!(bp.close_osk());
                    }
                }
                last = trial.after_frame(&bp);
                if !trial.running() {
                    break;
                }
            }
            assert_eq!(toggles, usize::from(matches!(expected, "ime-open" | "ime-reopen" | "ime-done")));
            assert_eq!(last, expected);
            assert!(!trial.begin(&bp, Some("stale")));
        }
        assert_eq!(trial.done, 21);
        assert!(!bp.osk_open());
        assert!(!trial.begin(&bp, Some(last)));
    }

    #[test]
    fn pinyin_probe_rejects_another_field_stale_text_and_interrupted_navigation() {
        let mut bp = BigPicture::game_drawer();
        let mut trial = Trial::default();
        bp.switch_tab(Tab::Home, 0., true);
        assert!(!trial.begin(&bp, Some("library")));
        bp.switch_tab(Tab::Library, 1., true);
        assert!(!trial.begin(&bp, Some("home")));
        bp.library_query.push('x');
        assert!(!trial.begin(&bp, Some("library")));
        bp.library_query.clear();
        assert!(trial.begin(&bp, Some("library")));
        assert!(!trial.begin(&bp, Some("library")));
        bp.open(Page::Search, 2.);
        assert_eq!(trial.before_frame(&bp), None);
        bp.back(3.);
        assert!(!trial.running());
        assert_eq!(trial.before_frame(&bp), None);
        assert_eq!(trial.after_frame(&bp), "library");
        assert!(bp.library_query.is_empty() && !bp.osk_open());
    }
}
