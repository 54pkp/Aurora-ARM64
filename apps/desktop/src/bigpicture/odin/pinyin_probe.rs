//! Fixed, local library-search exercise. No text or key IDs are accepted
//! from the socket. A press goes through normal controller hit testing.
use super::{BigPicture, Drawer, Page, PictureSurface, Press, Tab};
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
        osk.focus.demo_direction(target).map(Press::Move)
    }
}

impl Trial {
    pub(super) fn start(d: &mut Drawer) {
        if d.closing
            || !d.keys.is_empty()
            || !d.events.is_empty()
            || !d.sheet.queued.is_empty()
            || d.sheet.surface != PictureSurface::Pages
            || d.sheet.menu.is_some()
            || d.sheet.quick_access.is_some()
            || d.sheet.page() != Page::Tab(Tab::Library)
            || d.ime.running
            || d.ime.done >= STEPS.len()
        {
            return;
        }
        if d.ime.done == 0 && (d.sheet.osk_open() || !d.sheet.library_query.is_empty() || d.last_label != Some("library")) {
            return;
        }
        d.ime.budget = 100;
        d.ime.running = true;
        d.dirty = true;
    }

    pub(super) fn before_frame(&mut self, bp: &BigPicture) -> Option<Press> {
        if !self.running
            || bp.page() != Page::Tab(Tab::Library)
            || bp.menu.is_some()
            || bp.quick_access.is_some()
            || bp.launch_dialog
            || self.budget == 0
        {
            return None;
        }
        self.budget -= 1;
        let target = match STEPS[self.done].0 {
            Button(key) => return Some(key),
            SelectSecond => Id::unique(("bp-osk-pinyin", 3usize)),
            Type(text) => return bp.osk_open().then(|| letter(&bp.osk, text)).flatten(),
            Input::Layout => Id::unique(("bp-osk-k", 4usize, 1usize)),
        };
        if !bp.osk_open() {
            return None;
        }
        if bp.osk.focus.current == Some(target) {
            Some(Press::A)
        } else {
            bp.osk.focus.demo_direction(target).map(Press::Move)
        }
    }

    pub(super) fn after_frame(&mut self, bp: &BigPicture) -> &'static str {
        if self.running {
            let (_, label, query, raw, page) = STEPS[self.done];
            let open = !matches!(label, "ime-hide" | "ime-done");
            if bp.osk_open() == open
                && (!open || bp.osk.focus.current.is_some())
                && bp.library_query == query
                && match label {
                    "ime-english" | "ime-cyrillic" => {
                        bp.osk.demo_composition().is_none() && bp.osk.cyrillic == (label == "ime-cyrillic")
                    }
                    _ => bp.osk.demo_composition() == Some((raw, page)),
                }
            {
                self.done += 1;
                self.running = false;
            }
        }
        if self.running {
            "ime-moving"
        } else if self.done > 0 {
            STEPS[self.done - 1].1
        } else {
            "library"
        }
    }

    pub(super) fn running(&self) -> bool {
        self.running && self.budget > 0
    }
}
