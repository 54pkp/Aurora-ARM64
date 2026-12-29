use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use egui::{Align, Id, Key, Layout, Ui, vec2};
use i18n::t;
use ui::{Theme, icons, widgets as w};

pub(super) const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

#[derive(Clone, Default)]
pub(super) struct ImagePicker {
    directory: PathBuf,
    address: String,
    entries: Vec<(bool, PathBuf)>,
    error: Option<String>,
}

enum PickerIntent {
    Address(PathBuf),
    Row { is_file: bool, path: PathBuf },
}

enum PickerTarget {
    Image(PathBuf),
    Folder(PathBuf),
    StaleFile,
}

impl PickerIntent {
    fn resolve(self, is_file: impl Fn(&Path) -> bool) -> PickerTarget {
        match self {
            Self::Address(path) if is_image(&path) && is_file(&path) => PickerTarget::Image(path),
            Self::Row { is_file: true, path } if is_image(&path) && is_file(&path) => {
                PickerTarget::Image(path)
            }
            Self::Row { is_file: true, .. } => PickerTarget::StaleFile,
            Self::Address(path) | Self::Row { path, .. } => PickerTarget::Folder(path),
        }
    }
}

fn picker_path_key(path: &Path, is_file: bool) -> Id {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;

    // Hash the exact path and kind before egui can record the salt's Debug form.
    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    Id::new(HASHER.hash_one((path, is_file)))
}

fn picker_row(ui: &mut Ui, t: &Theme, picker: Id, path: &Path, is_file: bool) -> egui::Response {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let icon = if is_file { icons::IMAGE } else { icons::FOLDER };
    let label = w::text(format!("{icon}  {name}"), 13.0, t.text);
    let id = picker.with(("row", picker_path_key(path, is_file)));
    // An explicit child ID keeps the Button's actual interaction ID independent
    // of show_rows' auto-ID position, including after a directory refresh.
    ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
        ui.add(egui::Button::new(label).frame(false).truncate().min_size(vec2(0.0, 28.0)))
            .on_hover_text(name.as_ref())
    }).inner
}

pub(super) enum PickerOutcome {
    Pending(ImagePicker),
    Picked(PathBuf),
    Canceled,
}

fn picker_intent(cancel: bool, dismissed: bool, intent: Option<PickerIntent>) -> Result<Option<PickerIntent>, ()> {
    if cancel || dismissed { Err(()) } else { Ok(intent) }
}

impl ImagePicker {
    pub(super) fn new() -> Self {
        let directory = directories::UserDirs::new()
            .map(|dirs| {
                dirs.picture_dir()
                    .filter(|path| path.is_dir())
                    .unwrap_or_else(|| dirs.home_dir())
                    .to_path_buf()
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let mut picker = Self::default();
        picker.address = directory.to_string_lossy().into_owned();
        picker.open(directory);
        picker
    }

    fn open(&mut self, directory: PathBuf) {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        self.address = directory.to_string_lossy().into_owned();
        self.directory = directory;
        self.error = None;
        self.entries.clear();
        self.entries.extend(entries.flatten().filter_map(|entry| {
            let path = entry.path();
            let file_type = entry.file_type().ok()?;
            let is_dir = file_type.is_dir() || (file_type.is_symlink() && path.is_dir());
            (is_dir || (is_image(&path) && (file_type.is_file() || path.is_file())))
                .then_some((!is_dir, path))
        }));
        self.entries.sort_unstable();
    }

    pub(super) fn show(self, ui: &mut Ui, t: &Theme, id: Id) -> Option<PathBuf> {
        match self.draw(ui, t, id) {
            PickerOutcome::Pending(picker) => {
                ui.ctx().data_mut(|data| data.insert_temp(id, picker));
                None
            }
            PickerOutcome::Picked(path) => Some(path),
            PickerOutcome::Canceled => None,
        }
    }

    /// This variant lets a conversation own a picker directly. No temp-state
    /// key can outlive that conversation's visit or be borrowed by another.
    pub(super) fn draw(mut self, ui: &mut Ui, t: &Theme, id: Id) -> PickerOutcome {
        let ctx = ui.ctx();
        let size = ctx.content_rect().size();
        let mut cancel = false;
        let modal = w::modal(ctx, id).show(ctx, |ui| {
            ui.set_width((size.x - 72.0).clamp(160.0, 460.0));
            ui.label(w::text_bold(t!("Upload an image"), 18.0, t.text));
            let destination = ui
                .horizontal(|ui| {
                    let parent = self
                        .directory
                        .parent()
                        .filter(|path| !path.as_os_str().is_empty());
                    let up = ui
                        .add_enabled_ui(parent.is_some(), |ui| {
                            w::icon_button(ui, t, icons::CARET_UP, t!("Parent folder"), false, 0)
                                .clicked()
                        })
                        .inner;
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let open = w::button(ui, t, None, t!("Open"), w::Kind::Ghost, w::Size::Sm)
                            .clicked();
                        let address = ui.add(
                            egui::TextEdit::singleline(&mut self.address)
                                .hint_text(t!("Folder or image path"))
                                .desired_width(ui.available_width()),
                        );
                        if up {
                            parent.map(Path::to_path_buf)
                        } else if open
                            || (address.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                        {
                            Some(self.directory.join(self.address.trim()))
                        } else {
                            None
                        }
                    })
                    .inner
                })
                .inner;
            if let Some(error) = &self.error {
                ui.label(w::text(error, 13.0, t.text_dim));
            } else if self.entries.is_empty() {
                ui.label(w::text(t!("No images or folders"), 13.0, t.text_dim));
            }

            let selected = egui::ScrollArea::vertical()
                .id_salt(picker_path_key(&self.directory, false))
                .max_height((size.y - 180.0).clamp(60.0, 280.0))
                .show_rows(ui, 28.0, self.entries.len(), |ui, rows| {
                    let mut selected = None;
                    for (is_file, path) in &self.entries[rows] {
                        if picker_row(ui, t, id, path, *is_file).clicked() {
                            selected = Some((*is_file, path.clone()));
                        }
                    }
                    selected
                })
                .inner;
            cancel = w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked();
            if cancel { ui.close(); }
            destination.map(PickerIntent::Address)
                .or_else(|| selected.map(|(is_file, path)| PickerIntent::Row { is_file, path }))
        });
        // Always observe dismissal, even with a candidate from the address
        // field or a row. A cancel never returns a file or opens a directory.
        let dismissed = modal.should_close();
        let target = match picker_intent(cancel, dismissed, modal.inner) {
            Err(()) => return PickerOutcome::Canceled,
            Ok(None) => return PickerOutcome::Pending(self),
            Ok(Some(intent)) => intent.resolve(Path::is_file),
        };
        match target {
            PickerTarget::Image(path) => PickerOutcome::Picked(path),
            PickerTarget::Folder(path) => {
                self.open(path);
                ctx.request_repaint();
                PickerOutcome::Pending(self)
            }
            PickerTarget::StaleFile => {
                // The directory snapshot is not a current claim that a file
                // still exists. Refresh the rows without staging an attachment.
                self.open(self.directory.clone());
                if self.error.is_none() {
                    self.error = Some(t!("Image is no longer available").to_string());
                }
                ctx.request_repaint();
                PickerOutcome::Pending(self)
            }
        }
    }
}

fn is_image(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        IMAGE_EXTENSIONS
            .iter()
            .any(|supported| supported.eq_ignore_ascii_case(ext))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_beats_both_address_and_row_selection_without_filesystem_io() {
        let path = || PathBuf::from("synthetic.png");
        assert!(picker_intent(true, false, Some(PickerIntent::Address(path()))).is_err());
        assert!(picker_intent(false, true, Some(PickerIntent::Row {
            is_file: true, path: path(),
        })).is_err());
        assert!(picker_intent(true, true, Some(PickerIntent::Row {
            is_file: false, path: path(),
        })).is_err());
        assert!(matches!(
            picker_intent(false, false, Some(PickerIntent::Address(path()))),
            Ok(Some(PickerIntent::Address(_)))
        ));
    }

    #[test]
    fn listed_image_must_still_be_a_file_before_it_can_open_the_review() {
        let path = PathBuf::from("synthetic fixture/image.WEBP");
        let row = || PickerIntent::Row { is_file: true, path: path.clone() };
        let address = || PickerIntent::Address(path.clone());

        assert!(matches!(row().resolve(|_| false), PickerTarget::StaleFile));
        assert!(matches!(row().resolve(|candidate| candidate == path.as_path()),
            PickerTarget::Image(selected) if selected == path));
        assert!(matches!(address().resolve(|_| true),
            PickerTarget::Image(selected) if selected == path));
        assert!(matches!(address().resolve(|_| false),
            PickerTarget::Folder(selected) if selected == path));
        assert!(matches!(PickerIntent::Row {
            is_file: false, path: path.clone(),
        }.resolve(|_| panic!("folder rows must not be promoted to images")),
            PickerTarget::Folder(selected) if selected == path));
        assert!(matches!(PickerIntent::Row {
            is_file: true, path: PathBuf::from("synthetic.txt"),
        }.resolve(|_| true), PickerTarget::StaleFile));
    }

    #[test]
    fn picker_row_identity_does_not_follow_a_reused_list_position() {
        let left = Path::new("left/synthetic.png");
        let right = Path::new("right/synthetic.png");
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let picker = Id::new("synthetic-picker");
        let mut previous = None;
        let mut reordered = None;
        let mut other_kind = None;
        let mut other_picker = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            previous = Some([left, right].map(|path| picker_row(ui, &theme, picker, path, true).id));
        });
        out.textures_delta.clear();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            reordered = Some([right, left].map(|path| picker_row(ui, &theme, picker, path, true).id));
            other_kind = Some(picker_row(ui, &theme, picker, left, false).id);
            other_picker = Some(picker_row(ui, &theme, picker.with("other"), left, true).id);
        });
        out.textures_delta.clear();
        let previous = previous.unwrap();
        let reordered = reordered.unwrap();

        assert_eq!(previous[1], reordered[0]);
        assert_eq!(previous[0], reordered[1]);
        assert_ne!(previous[0], reordered[0]);
        assert_ne!(Some(previous[0]), other_kind);
        assert_ne!(Some(previous[0]), other_picker);
    }

    #[test]
    fn escape_closes_the_picker_and_is_consumed() {
        let ctx = egui::Context::default();
        let t = Theme::default();
        let id = Id::unique("test-chat-image-picker");
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(ImagePicker::default().show(ui, &t, id).is_none());
        });
        output.textures_delta.clear();
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let picker = ui
                .data_mut(|data| data.remove_temp::<ImagePicker>(id))
                .unwrap();
            assert!(picker.show(ui, &t, id).is_none());
            assert!(!ui.input(|input| input.key_pressed(Key::Escape)));
            assert!(ui.data(|data| data.get_temp::<ImagePicker>(id)).is_none());
        });
        output.textures_delta.clear();
    }
}
