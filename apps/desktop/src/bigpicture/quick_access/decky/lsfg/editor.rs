//! Controller editor. Snapshots and draft values live only for the selected
//! game and scope. Neither navigation nor leaving this page publishes a draft.
use super::{
    DrawerRows,
    model::{MODELS, Profile, Revision},
    qa_id, toggle_value,
};
use crate::bigpicture::quick_access::{Step, choice, stepped};
use i18n::t;
use serde_json::{Map, Value, json};
use ui::icons;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Section {
    Frames,
    Upscale,
}

impl Section {
    fn key(self) -> &'static str {
        match self {
            Self::Frames => "lsfg",
            Self::Upscale => "sgsr",
        }
    }

    pub(super) fn button(self) -> &'static str {
        match self {
            Self::Frames => "lsfg-edit",
            Self::Upscale => "sgsr-edit",
        }
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Frames => t!("Edit frame generation"),
            Self::Upscale => t!("Edit SGSR"),
        }
    }
}

pub(super) enum Action {
    Back,
    Focus(&'static str),
    Submit(Vec<u8>),
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum Mode {
    Editing,
    Review,
    Inherit,
}

pub(super) struct Editor {
    pub section: Section,
    id: u32,
    overridden: bool,
    revision: Revision,
    saved: Value,
    global: Value,
    draft: Value,
    mode: Mode,
}

#[derive(Clone, Copy)]
enum Control {
    Toggle,
    Text(&'static [&'static str]),
    Multiplier,
    Hundredths { min: i32, max: i32, step: i32 },
}

struct Field {
    key: &'static str,
    label: &'static str,
    control: Control,
}

fn fields(group: Section) -> Vec<Field> {
    use Control::*;
    let spec = |key, label, control| Field { key, label, control };
    match group {
        Section::Frames => vec![
            spec("passthrough_only", t!("Pass-through only"), Toggle),
            spec("fg_enabled", t!("Frame generation"), Toggle),
            spec("fg_backend", t!("Backend"), Text(&["lsfg", "odin"])),
            spec("odin_model", t!("Model"), Text(MODELS)),
            spec("multiplier", t!("Multiplier"), Multiplier),
            spec("fp16_enabled", "FP16", Toggle),
            spec("performance_mode", t!("Performance mode"), Toggle),
            spec(
                "flow_scale",
                t!("Flow scale"),
                Hundredths {
                    min: 25,
                    max: 100,
                    step: 5,
                },
            ),
            spec("uncapped_present", t!("Uncapped presentation"), Toggle),
            spec("smooth_divisor_pacing", t!("Smooth divisor pacing"), Toggle),
            spec("low_latency_pacing", t!("Low latency pacing"), Toggle),
            spec("phase_fifo_pacing", t!("Phase FIFO pacing"), Toggle),
        ],
        Section::Upscale => vec![
            spec("sgsr_enabled", "SGSR", Toggle),
            spec(
                "scale_mode",
                t!("Render resolution"),
                Text(&["auto", "540p", "720p", "810p", "900p", "off"]),
            ),
            spec(
                "sgsr_sharpness",
                t!("Sharpness"),
                Hundredths {
                    min: 0,
                    max: 200,
                    step: 5,
                },
            ),
            spec("sgsr_edge_dir", t!("Directional edge detection"), Toggle),
            spec("pipeline_order", t!("Processing order"), Text(&["pre_fg", "post_fg"])),
        ],
    }
}

impl Field {
    fn enabled(&self, profile: &Value) -> bool {
        if self.key == "passthrough_only" {
            return true;
        }
        if profile["passthrough_only"] == true {
            return false;
        }
        let fg = profile["fg_enabled"] == true;
        let odin = profile["fg_backend"] == "odin";
        let paced = fg && profile["uncapped_present"] == false;
        match self.key {
            "odin_model" => odin,
            "flow_scale" => fg && !odin,
            "performance_mode" => !odin,
            "multiplier" | "uncapped_present" => fg,
            "smooth_divisor_pacing" => paced,
            "low_latency_pacing" => paced && profile["multiplier"] == 2,
            "phase_fifo_pacing" => {
                paced
                    && odin
                    && matches!(
                        profile["odin_model"].as_str(),
                        Some(
                            "thin_center"
                                | "phase_line_fast"
                                | "phase_line_quality"
                                | "phase_line_balanced"
                                | "r20_narrow"
                                | "r22_hinge"
                        )
                    )
            }
            "scale_mode" | "sgsr_edge_dir" | "sgsr_sharpness" => profile["sgsr_enabled"] == true,
            _ => true,
        }
    }

    fn display(&self, p: &Value) -> String {
        let v = &p[self.key];
        match self.control {
            Control::Toggle => toggle_value(v == true).to_owned(),
            Control::Text(_) => match v.as_str().unwrap_or("—") {
                "auto" => t!("Automatic"),
                "off" => t!("Off"),
                "pre_fg" => "SGSR → FG",
                "post_fg" => "FG → SGSR",
                "lsfg" => "LSFG",
                "odin" => "Odin",
                other => other,
            }
            .to_owned(),
            Control::Multiplier => format!("{v}×"),
            Control::Hundredths { .. } if self.key == "flow_scale" => format!("{:.0}%", v.as_f64().unwrap_or_default() * 100.0),
            Control::Hundredths { .. } => format!("{:.2}", v.as_f64().unwrap_or_default()),
        }
    }

    fn change(&self, p: &mut Value, delta: i32) {
        if delta == 0 || !self.enabled(p) {
            return;
        }
        let current = &p[self.key];
        p[self.key] = match self.control {
            Control::Toggle => json!(stepped(&[false, true], current == true, delta)),
            Control::Multiplier => json!(stepped(&[2u64, 3, 4], current.as_u64().unwrap_or(2), delta)),
            Control::Text(names) => json!(stepped(names, current.as_str().unwrap_or(names[0]), delta)),
            Control::Hundredths { min, max, step } => {
                let prev = (current.as_f64().unwrap_or_default() * 100.).round() as i32;
                let next = if delta > 1 && prev >= max {
                    min
                } else {
                    (prev + step * delta.signum()).clamp(min, max)
                };
                json!(next as f64 / 100.)
            }
        }
    }
}
impl Editor {
    pub(super) fn new(
        section: Section,
        id: u32,
        overridden: bool,
        revision: &Revision,
        global: &Profile,
        selected: &Profile,
    ) -> Option<Self> {
        let saved = serde_json::to_value(selected).ok()?;
        let global = serde_json::to_value(global).ok()?;
        Some(Self {
            section,
            id,
            overridden: overridden && id != 0,
            revision: revision.clone(),
            draft: saved.clone(),
            saved,
            global,
            mode: Mode::Editing,
        })
    }

    fn patch(&self) -> Map<String, Value> {
        fields(self.section)
            .into_iter()
            .filter(|f| self.saved[f.key] != self.draft[f.key])
            .map(|f| (f.key.to_owned(), self.draft[f.key].clone()))
            .collect()
    }

    fn request(&self) -> Option<Vec<u8>> {
        let inherit = self.mode == Mode::Inherit;
        let patch = match self.mode {
            Mode::Editing => return None,
            Mode::Inherit if self.id == 0 || !self.overridden || !self.patch().is_empty() => return None,
            Mode::Inherit => Map::new(),
            Mode::Review if self.patch().is_empty() => return None,
            Mode::Review => self.patch(),
        };
        let game = if self.id != 0 { self.revision.game.as_deref() } else { None };
        serde_json::to_vec(
            &json!({"id":self.id, "section":self.section.key(), "inherit":inherit, "patch":patch,
           "base":self.revision.base, "game":game}),
        )
        .ok()
    }

    // Review is a separate page. Returning there never discards a draft.
    pub(super) fn back(&mut self) -> Option<&'static str> {
        let key = match self.mode {
            Mode::Editing => return None,
            Mode::Review => "lsfg-review",
            Mode::Inherit => "lsfg-inherit",
        };
        self.mode = Mode::Editing;
        Some(key)
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn label(&self) -> &'static str {
        match self.mode {
            Mode::Editing if self.patch().is_empty() => "edit",
            Mode::Editing => "modified",
            Mode::Review => "review",
            Mode::Inherit => "inherit",
        }
    }

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, step: Step, preview: bool) -> Option<Action> {
        if rows.button(
            qa_id("lsfg-cancel"),
            icons::BACK,
            if self.mode == Mode::Editing {
                t!("Cancel")
            } else {
                t!("Back")
            },
            "",
            false,
        ) {
            return Some(Action::Back);
        }
        rows.heading(self.section.title());
        let scope = if self.id == 0 {
            t!("Global settings").to_owned()
        } else {
            t!("Game settings · {id}", id = self.id)
        };
        rows.caption(&scope);
        if self.mode != Mode::Editing {
            rows.note(if self.mode == Mode::Inherit {
                t!("Use global values for this whole section. Other sections stay as they are.")
            } else if self.id == 0 {
                t!("This changes all games that inherit these settings.")
            } else if self.overridden {
                t!("These changes apply only to this game.")
            } else {
                t!("This game will use its own copy of this section.")
            });
            let next = if self.mode == Mode::Inherit {
                &self.global
            } else {
                &self.draft
            };
            for f in fields(self.section) {
                if next[f.key] != self.saved[f.key] {
                    rows.note(&format!("{}    {} → {}", f.label, f.display(&self.saved), f.display(next)));
                }
            }
            if preview {
                rows.note(t!("Preview only. No settings will be written."));
            } else if rows.button(qa_id("lsfg-commit"), icons::CHECK, t!("Confirm and save"), "", false) {
                return self.request().map(Action::Submit);
            }
            return None;
        }
        if preview {
            rows.note(t!("Preview only. No settings will be written."));
        }
        if self.draft["passthrough_only"] == true {
            rows.note(t!("Pass-through is active."));
        }
        if self.section == Section::Upscale && self.draft["vela_override_sgsr"] == false {
            rows.note(t!("Vela can take priority over SGSR."));
        }
        for field in fields(self.section) {
            let value = field.display(&self.draft);
            if !field.enabled(&self.draft) {
                continue;
            }
            let delta = choice(rows, step, qa_id(field.key), icons::SLIDERS, field.label, &value);
            if delta != 0 {
                field.change(&mut self.draft, delta);
                rows.ui.ctx().request_repaint();
            }
        }
        rows.gap(8.);
        if !self.patch().is_empty() {
            if rows.button(qa_id("lsfg-review"), icons::CHECK, t!("Review changes"), "", false) {
                self.mode = Mode::Review;
                return Some(Action::Focus("lsfg-cancel"));
            }
        } else if self.overridden
            && rows.button(
                qa_id("lsfg-inherit"),
                icons::REFRESH,
                t!("Use global settings for this section"),
                "",
                false,
            )
        {
            self.mode = Mode::Inherit;
            return Some(Action::Focus("lsfg-cancel"));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: u32, section: Section) -> Editor {
        let saved = json!({"sgsr_enabled":true,"scale_mode":"720p","sgsr_edge_dir":false,
            "sgsr_sharpness":1.95, "pipeline_order":"post_fg","passthrough_only":false,
            "fg_enabled":true,"fg_backend":"lsfg","multiplier":3,"flow_scale":0.75,"uncapped_present":false,
            "low_latency_pacing":false,"thermal_target_c":95});
        Editor {
            id,
            section,
            overridden: id != 0,
            mode: Mode::Editing,
            revision: Revision {
                base: "a".repeat(64),
                game: Some("b".repeat(64)),
            },
            saved: saved.clone(),
            global: saved.clone(),
            draft: saved,
        }
    }

    fn step(edit: &mut Editor, key: &str, delta: i32) {
        fields(edit.section)
            .into_iter()
            .find(|f| f.key == key)
            .unwrap()
            .change(&mut edit.draft, delta);
    }

    #[test]
    fn unreviewed_changes_never_form_a_save_request() {
        let mut edit = sample(3000000001, Section::Upscale);
        assert!(edit.patch().is_empty());
        step(&mut edit, "scale_mode", 1);
        assert!(edit.request().is_none());
        edit.mode = Mode::Review;
        let message: Value = serde_json::from_slice(&edit.request().unwrap()).unwrap();
        assert_eq!(
            message,
            json!({"id":3000000001u32,"section":"sgsr","inherit":false,"patch":{"scale_mode":"810p"},
            "base":"a".repeat(64),"game":"b".repeat(64)})
        );
        assert_eq!(edit.back(), Some("lsfg-review"));
        assert!(edit.request().is_none());
        assert_eq!(edit.draft["scale_mode"], "810p");
        step(&mut edit, "scale_mode", -1);
        assert_eq!(edit.draft, edit.saved);
        assert_eq!(edit.back(), None);
        edit.mode = Mode::Review;
        assert!(edit.request().is_none());
    }

    #[test]
    fn inheritance_cannot_reset_global_or_mix_with_edits() {
        let mut edit = sample(0, Section::Frames);
        edit.mode = Mode::Inherit;
        assert!(edit.request().is_none());
        edit.mode = Mode::Review;
        step(&mut edit, "multiplier", 1);
        let message: Value = serde_json::from_slice(&edit.request().unwrap()).unwrap();
        assert_eq!(message["game"], Value::Null);
        assert_eq!(message["patch"], json!({"multiplier":4}));
        let mut edit = sample(42, Section::Frames);
        edit.mode = Mode::Inherit;
        let req: Value = serde_json::from_slice(&edit.request().unwrap()).unwrap();
        assert_eq!(req["patch"], json!({}));
        assert_eq!(req["inherit"], true);
        step(&mut edit, "fg_enabled", 2);
        assert!(edit.request().is_none());
        assert_eq!(edit.back(), Some("lsfg-inherit"));
    }

    #[test]
    fn controller_bounds_and_backend_constraints() {
        let mut e = sample(1, Section::Frames);
        step(&mut e, "low_latency_pacing", 1);
        assert!(e.patch().is_empty());
        step(&mut e, "multiplier", -1);
        step(&mut e, "low_latency_pacing", 1);
        assert_eq!(e.draft["low_latency_pacing"], true);
        step(&mut e, "fg_backend", 2);
        step(&mut e, "flow_scale", 1);
        assert_eq!(e.draft["flow_scale"], 0.75);
        step(&mut e, "passthrough_only", 1);
        step(&mut e, "multiplier", 2);
        assert_eq!(e.draft["multiplier"], 2);
        let mut e = sample(1, Section::Upscale);
        for _ in 0..10 {
            step(&mut e, "sgsr_sharpness", 1);
        }
        assert_eq!(e.draft["sgsr_sharpness"], 2.0);
        step(&mut e, "sgsr_sharpness", 2);
        assert_eq!(e.draft["sgsr_sharpness"], 0.0);
        step(&mut e, "sgsr_sharpness", -1);
        assert_eq!(e.draft["sgsr_sharpness"], 0.0);
    }
}
