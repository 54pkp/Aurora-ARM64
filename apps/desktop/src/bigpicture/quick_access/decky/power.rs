//! Native Armada Control page. A selection opens a review, never a live slider.
//! Only the final explicit action submits a service request. A closed page
//! drops reads and never retries an in-flight change.
use super::{DrawerRows, Frame, Navigation, qa_id};
use crate::odin_power::{self, Domain, Issue, Profile, Snapshot};
use i18n::t;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use tokio::task::JoinHandle;
use ui::icons;

pub(super) const BUTTON: &str = "armada-power";
pub(super) const BACK: &str = "armada-power-back";
const CANCEL: &str = "armada-power-cancel";

pub(super) fn open(rows: &mut DrawerRows<'_>) -> bool {
    rows.button(qa_id(BUTTON), icons::SLIDERS, t!("Power and cooling"), "Armada", false)
}

fn name(p: Profile) -> &'static str {
    match p {
        Profile::Eco => t!("Power saver"),
        Profile::Balanced => t!("Balanced"),
        Profile::Performance => t!("Performance"),
    }
}
fn button(p: Profile) -> &'static str {
    match p {
        Profile::Eco => "armada-eco",
        Profile::Balanced => "armada-balanced",
        Profile::Performance => "armada-performance",
    }
}
fn domain(scope: Domain) -> &'static str {
    match scope {
        Domain::Game => t!("Game mode profile"),
        Domain::Desktop => t!("Desktop profile"),
    }
}
fn issue(e: Issue) -> &'static str {
    match e {
        Issue::Offline => t!("Armada power service unavailable. Refresh to try again."),
        Issue::Changed => t!("The active profile, session or power request changed. Refresh before switching."),
        Issue::Invalid => t!("Unexpected power data. No changes were requested."),
        Issue::Denied => t!("Armada rejected the profile change. Refresh to check the current profile."),
        Issue::Unconfirmed => t!("The change could not be confirmed. Refresh before trying again."),
    }
}
type Reply = Result<Snapshot, Issue>;
struct Pending {
    rx: Receiver<Reply>,
    task: JoinHandle<()>,
    saving: bool,
}
#[derive(Default)]
pub(super) struct Panel {
    pending: Option<Pending>,
    result: Option<Reply>,
    review: Option<Profile>,
    saved: bool,
}
impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take()
            && !pending.saving
        {
            pending.task.abort()
        }
    }
}
impl Panel {
    pub(super) fn back(&mut self) -> Option<&'static str> {
        self.review.take().map(button)
    }
    fn request(&mut self, f: &Frame<'_>, ctx: egui::Context, change: Option<(Snapshot, Profile)>) {
        if self.pending.is_some() {
            return;
        }
        self.saved = false;
        self.review = None;
        self.result = None;
        let saving = change.is_some();
        let demo = f.app.demo;
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let reply = if demo {
                if saving { Err(Issue::Denied) } else { odin_power::demo() }
            } else if !super::dedicated_session() {
                Err(Issue::Offline)
            } else if let Some((expected, p)) = change {
                odin_power::apply(expected, p).await
            } else {
                odin_power::read().await
            };
            if tx.send(reply).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some(Pending { rx, task, saving });
    }
    fn collect(&mut self) {
        let Some(pending) = self.pending.as_ref() else { return };
        let reply = match pending.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(if pending.saving { Issue::Unconfirmed } else { Issue::Offline }),
        };
        self.saved = pending.saving && reply.is_ok();
        self.result = Some(reply);
        self.pending = None;
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn label(&self) -> Option<&'static str> {
        if self.review.is_some() {
            Some("power-review")
        } else if matches!(self.result, Some(Ok(_))) {
            Some("power")
        } else {
            None
        }
    }
    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, f: &Frame<'_>) -> Option<Navigation> {
        self.collect();
        if let (Some(p), Some(Ok(state))) = (self.review, self.result.as_ref()) {
            if rows.button(qa_id(CANCEL), icons::BACK, t!("Cancel"), "", false) {
                return Some(Navigation::Back);
            }
            rows.heading(t!("Switch power profile"));
            let scope = state.domain?;
            rows.note(&t!(
                "{scope} · {current} → {next}",
                scope = domain(scope),
                current = name(state.active),
                next = name(p)
            ));
            rows.note(t!(
                "Applies immediately and stays in effect after you exit a game. Other games in this mode will use it too."
            ));
            if scope == Domain::Desktop {
                rows.note(t!(
                    "Armada treats this session as a desktop. This will change your desktop profile."
                ));
            }
            if rows.button(qa_id("armada-apply"), icons::CHECK, t!("Save & Apply"), name(p), false) {
                self.request(f, rows.ui.ctx().clone(), Some((state.clone(), p)));
                return Some(Navigation::Focus(BACK));
            }
            return None;
        }
        if rows.button(qa_id(BACK), icons::BACK, "Armada Control", "", false) {
            return Some(Navigation::Back);
        }
        rows.heading(t!("Power and cooling"));
        if self.result.is_none() && self.pending.is_none() && rows.active {
            self.request(f, rows.ui.ctx().clone(), None);
        }
        if let Some(pending) = &self.pending {
            rows.note(if pending.saving {
                t!("Saving settings…")
            } else {
                t!("Reading power settings…")
            });
            return None;
        }
        if rows.button(qa_id("armada-refresh"), icons::REFRESH, t!("Refresh"), "armada-powerd", false) {
            self.request(f, rows.ui.ctx().clone(), None);
            rows.ui.ctx().request_repaint();
            return None;
        }
        let state = match self.result.as_ref()? {
            Ok(s) => s,
            Err(e) => {
                rows.note(issue(*e));
                return None;
            }
        };
        if self.saved {
            rows.note(t!("Armada confirmed the new profile."));
        }
        rows.caption(state.domain.map(domain).unwrap_or_else(|| t!("Unknown")));
        rows.heading(name(state.active));
        rows.note(&t!("Default profile · {name}", name = name(state.default)));
        if state.editable() {
            for next in Profile::ALL {
                if next != state.active && rows.button(qa_id(button(next)), icons::SLIDERS, name(next), icons::CARET_RIGHT, false)
                {
                    self.review = Some(next);
                    return Some(Navigation::Focus(CANCEL));
                }
            }
        } else {
            rows.note(if state.suspended {
                t!("Power management is suspended.")
            } else if state.held {
                t!("An application is holding a power profile. Switching is unavailable.")
            } else {
                t!("Armada or the active session could not be verified. Read only.")
            });
        }
        rows.separator();
        metrics(rows, state);
        None
    }
}

fn mhz(khz: u32) -> String {
    let mut s = format!("{:.3}", f64::from(khz) / 1000.0);
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}
fn metrics(rows: &mut DrawerRows<'_>, s: &Snapshot) {
    rows.caption(t!("Frequency limits · MHz"));
    rows.note(&t!(
        "CPU 0–5 · {first}     CPU 6–7 · {second}",
        first = mhz(s.cpu_khz[0]),
        second = mhz(s.cpu_khz[1])
    ));
    rows.note(&t!("CPU governor · {governor}", governor = &s.governor));
    rows.note(&if s.manual {
        t!("GPU · Manual {clock}", clock = s.gpu_mhz[0])
    } else {
        t!("GPU · Auto {min}–{max}", min = s.gpu_mhz[0], max = s.gpu_mhz[1])
    });
    rows.caption(t!("Cooling"));
    if s.temperature != 0 {
        rows.note(&t!("Sensor average · {value} °C", value = s.temperature))
    } else {
        rows.note(t!("Temperature unavailable."))
    }
    if let Some((rpm, pwm)) = s.fan {
        rows.note(&t!("Fan · {rpm} RPM    PWM {pwm}/255", rpm = rpm, pwm = pwm));
    } else {
        rows.note(t!("Fan data unavailable."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancel_discards_only_the_review() {
        let mut p = Panel::default();
        p.review = Some(Profile::Performance);
        assert_eq!(p.back(), Some("armada-performance"));
        assert!(p.review.is_none() && p.pending.is_none());
        assert_eq!(p.back(), None);
        assert_eq!(mhz(2745600), "2745.6");
        assert_eq!(mhz(3072000), "3072");
    }
}
