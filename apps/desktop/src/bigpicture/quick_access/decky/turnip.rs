//! Per-title Turnip controls shared by Armada Control and LSFG.
use super::{
    DrawerRows, Frame, Navigation,
    inventory::{self, Plugin, Status},
    loader::turnip::{self, Outcome},
    qa_id,
};
use crate::bigpicture::Playback;
use client::odin_turnip::{self, Mode, Settings};
use i18n::t;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use ui::icons;

pub(super) const BUTTON: &str = "turnip-page";
pub(super) const BACK: &str = "turnip-back";

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Target {
    playback: Playback,
    id: Option<u32>,
}

impl Target {
    pub fn resolve(playback: Playback, detail: Option<u32>) -> Self {
        let id = match playback {
            Playback::Idle => detail,
            _ => playback.profile(),
        }
        .filter(|id| *id != 0);
        Self { playback, id }
    }
}

pub(super) fn open(rows: &mut DrawerRows<'_>) -> bool {
    rows.button(qa_id(BUTTON), icons::SLIDERS, t!("Turnip render path"), t!("Per-game"), false)
}

fn name(mode: Option<Mode>) -> &'static str {
    match mode {
        Some(Mode::Auto) => t!("Dynamic (default)"),
        Some(Mode::Sysmem) => "sysmem",
        Some(Mode::Gmem) => "GMEM",
        None => t!("Conflicting flags"),
    }
}

fn button(mode: Mode) -> &'static str {
    match mode {
        Mode::Auto => "turnip-auto",
        Mode::Sysmem => "turnip-sysmem",
        Mode::Gmem => "turnip-gmem",
    }
}

fn ready(plugins: &[Plugin]) -> bool {
    let mut matches = plugins.iter().filter(|p| p.name == turnip::NAME);
    matches!(matches.next(),Some(p) if p.status == Status::Loaded && p.api_version==Some(1)
        && p.version.as_deref()==Some(turnip::VERSION) && p.loaded_version.as_deref()==Some(turnip::VERSION))
        && matches.next().is_none()
}

type Snapshot = Result<(Settings, bool), odin_turnip::Error>;

#[derive(Default)]
pub(super) struct Panel {
    target: Target,
    read: Option<Receiver<Snapshot>>,
    result: Option<Snapshot>,
    review: Option<Mode>,
    save: Option<Receiver<Outcome>>,
    notice: Option<Outcome>,
}

impl Panel {
    pub fn back(&mut self) -> Option<&'static str> {
        self.review.take().map(button)
    }

    #[cfg(target_arch = "aarch64")]
    pub fn label(&self) -> Option<&'static str> {
        self.result.as_ref()?.as_ref().ok()?;
        Some(if self.review.is_some() { "turnip-review" } else { "turnip" })
    }

    fn read(&mut self, id: u32, f: &Frame<'_>, ctx: egui::Context, preview: bool) {
        if self.read.is_some() {
            return;
        }
        let (send, recv) = mpsc::channel();
        let demo = f.app.demo;
        f.app._rt.spawn_blocking(move || {
            let result = if preview {
                Settings::from_tweaks(id, &serde_json::json!({"global":{"env":{"TU_DEBUG":"perf"}},"games":{}}))
                    .map(|s| (s, false))
            } else if demo {
                Err(odin_turnip::Error::Unavailable)
            } else {
                odin_turnip::load(id).map(|s| (s, inventory::armada_backend_verified()))
            };
            if send.send(result).is_ok() {
                ctx.request_repaint()
            }
        });
        self.read = Some(recv);
    }

    fn collect(&mut self) {
        if let Some(rx) = self.read.as_ref() {
            self.result = Some(match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err(odin_turnip::Error::Unavailable),
                Err(TryRecvError::Empty) => return,
            });
            self.read = None;
        }
        if let Some(rx) = self.save.as_ref() {
            self.notice = Some(match rx.try_recv() {
                Ok(outcome) => outcome,
                Err(TryRecvError::Disconnected) => Outcome::Unknown,
                Err(TryRecvError::Empty) => return,
            });
            self.save = None;
            self.result = None;
        }
    }

    pub fn show(&mut self, rows: &mut DrawerRows<'_>, f: &Frame<'_>, target: Target, plugins: &[Plugin]) -> Option<Navigation> {
        if target != self.target {
            *self = Self {
                target,
                ..Self::default()
            };
        }
        self.collect();
        if rows.button(
            qa_id(BACK),
            icons::BACK,
            if self.review.is_some() { t!("Cancel") } else { t!("Back") },
            "",
            false,
        ) {
            return Some(Navigation::Back);
        }
        rows.heading(t!("Turnip render path"));
        let Some(id) = self.target.id else {
            rows.note(if target.playback == Playback::Multiple {
                t!("More than one game is running. Choose a single game before editing Turnip.")
            } else {
                t!("Open a game in your library or start one to adjust Turnip.")
            });
            return None;
        };
        let preview = f.app.demo
            && target.playback == Playback::Steam(999901)
            && std::env::var("AURORA_LSFG_FIXTURE").as_deref() == Ok("1")
            && std::env::var("HOME").as_deref() == Ok("/tmp/home");
        rows.note(&t!("Game settings · {id}", id = id));
        if self.save.is_some() {
            rows.note(t!("Saving settings…"));
            return None;
        }
        if let Some(outcome) = self.notice {
            rows.note(match outcome {
                Outcome::Saved => t!("Saved. The new path takes effect on the next launch."),
                Outcome::Changed => t!("The game settings changed. Review the new values before saving."),
                Outcome::Unverified => t!("Could not verify Armada Control. Nothing was saved."),
                Outcome::Unknown => t!("Could not confirm the write. Check the saved value before trying again."),
            });
        }
        if self.result.is_none() && rows.active {
            self.read(id, f, rows.ui.ctx().clone(), preview);
        }
        if self.read.is_some() {
            rows.note(t!("Reading local settings…"));
            return None;
        }

        if let Some(Ok((saved, verified))) = self.result.as_ref() {
            let writable = !f.app.demo && super::dedicated_session() && *verified && ready(plugins) && !saved.disabled();
            let editable = writable || preview;
            rows.note(&t!(
                "Saved · {mode} · {source}",
                mode = name(saved.mode()),
                source = if saved.overridden() { t!("Per-game") } else { t!("Global") }
            ));
            rows.note(t!(
                "Turnip Vulkan only. Applies on next launch. Explicit launch options take priority."
            ));
            if preview {
                rows.note(t!("Preview only. Changes will not be saved."));
            } else if saved.disabled() {
                rows.note(t!("Armada Control has disabled this game's overrides."));
            } else if !writable {
                rows.note(t!("Read only. Check the version and status of Armada Control."));
            }
            if editable {
                if let Some(next) = self.review {
                    rows.heading(t!("Review changes"));
                    rows.note(&format!("{} → {}", name(saved.mode()), name(Some(next))));
                    rows.note(t!(
                        "Only this game's render path will change. Other Turnip flags are preserved."
                    ));
                    if writable
                        && rows.button(qa_id("turnip-confirm"), icons::CHECK, t!("Confirm and save"), "", false)
                        && rows.active
                    {
                        let captured = saved.clone();
                        let ctx = rows.ui.ctx().clone();
                        let (tx, rx) = mpsc::channel();
                        // The confirmed single write can finish if the page
                        // closes. A different target never consumes its reply.
                        f.app._rt.spawn(async move {
                            let outcome = turnip::save(captured, next).await;
                            if tx.send(outcome).is_ok() {
                                ctx.request_repaint()
                            }
                        });
                        self.save = Some(rx);
                        self.review = None;
                        self.notice = None;
                        return Some(Navigation::Focus(BACK));
                    }
                    return None;
                }
                for mode in [Mode::Auto, Mode::Sysmem, Mode::Gmem] {
                    let selected = saved.mode() == Some(mode);
                    if rows.button(
                        qa_id(button(mode)),
                        if selected { icons::CHECK } else { icons::SLIDERS },
                        name(Some(mode)),
                        if selected { t!("Selected") } else { "" },
                        false,
                    ) && rows.active
                        && saved.change(mode).is_some()
                    {
                        self.review = Some(mode);
                        self.notice = None;
                        return Some(Navigation::Focus(BACK));
                    }
                }
                rows.note(t!(
                    "Dynamic lets Turnip choose for each render pass. Forced modes can reduce performance."
                ));
            }
        } else {
            rows.note(t!("Could not read the Armada game settings."));
        }
        if rows.button(qa_id("turnip-refresh"), icons::REFRESH, t!("Refresh"), "", false) && rows.active {
            self.result = None;
            self.notice = None;
            self.review = None;
            return Some(Navigation::Focus(BACK));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_identified_game_takes_priority_over_a_library_page() {
        let resolve = |state| Target::resolve(state, Some(7)).id;
        assert_eq!(resolve(Playback::Idle), Some(7));
        assert_eq!(resolve(Playback::Steam(1)), Some(1));
        assert_eq!(
            resolve(Playback::Shortcut {
                serial: 5,
                profile: Some(9)
            }),
            Some(9)
        );
        assert_eq!(
            resolve(Playback::Shortcut {
                serial: 5,
                profile: None
            }),
            None
        );
        assert_eq!(resolve(Playback::Multiple), None);
        assert!(Target::resolve(Playback::Idle, Some(0)).id.is_none());
    }

    #[test]
    fn writing_needs_one_matching_frontend_and_backend() {
        let make = || Plugin {
            name: turnip::NAME.into(),
            status: Status::Loaded,
            api_version: Some(1),
            root: true,
            version: Some(turnip::VERSION.into()),
            loaded_version: Some(turnip::VERSION.into()),
        };
        assert!(ready(&[make()]));
        assert!(!ready(&[make(), make()]));
        assert!(!ready(&[Plugin {
            status: Status::Disabled,
            ..make()
        }]));
        assert!(!ready(&[Plugin {
            api_version: Some(2),
            ..make()
        }]));
        assert!(!ready(&[Plugin {
            loaded_version: None,
            ..make()
        }]));
        assert!(!ready(&[Plugin {
            version: Some("0.1.1".into()),
            ..make()
        }]));
    }
}
