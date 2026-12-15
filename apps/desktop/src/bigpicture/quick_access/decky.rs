//! Native Decky browser for the dedicated Odin session.
//! Local installation and Loader state are separate facts.

mod inventory;
mod loader;
mod lsfg;
mod npu;
mod power;
mod turnip;

use super::{DrawerRows, Frame, SectionState, paint, qa_id};
use egui::{Align2, Id, vec2};
use i18n::t;
use inventory::{Inventory, Plugin, Status};
use loader::Failure;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use tokio::task::JoinHandle;
use ui::{icons, widgets as w};

pub(super) fn dedicated_session() -> bool {
    cfg!(target_arch = "aarch64") && std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
}

#[derive(Default)]
pub(super) struct Panel {
    snapshot: Option<Snapshot>,
    pending: Option<(Receiver<Snapshot>, JoinHandle<()>)>,
    detail: Option<(usize, SectionState)>,
    npu: npu::Panel,
    power: Option<power::Panel>,
    lsfg: lsfg::Panel,
    turnip: Option<turnip::Panel>,
}

struct Snapshot {
    local: Inventory,
    runtime: Result<(), Failure>,
}

pub(super) enum Navigation {
    Open(usize),
    Turnip,
    Power,
    Focus(&'static str),
    Back,
}

// Names are used only to route detected manifests. Never fabricate installed
// plugins, even for the nine familiar Odin plugins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    ArmadaControl,
    Emulation,
    Store,
    Clash,
    Wine,
    Lsfg,
    Npu,
    Collections,
    Vela,
    Other,
}

impl Route {
    fn of(name: &str) -> Self {
        match name {
            "Armada Control" => Self::ArmadaControl,
            "Armada Emulation" => Self::Emulation,
            "Armada Store" => Self::Store,
            "Decky Clash ARM64" => Self::Clash,
            "Wine Cellar" => Self::Wine,
            "LSFG-VK + SGSR" => Self::Lsfg,
            npu::NAME => Self::Npu,
            "Tech Collections" => Self::Collections,
            "Vela" => Self::Vela,
            _ => Self::Other,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::ArmadaControl => icons::SLIDERS,
            Self::Emulation => icons::CONTROLLER,
            Self::Store => icons::STORE,
            Self::Clash => icons::GLOBE,
            Self::Wine => icons::PACKAGE,
            Self::Lsfg => icons::CHART_BAR,
            Self::Npu => icons::LIGHTNING,
            Self::Collections => icons::BOOKS,
            Self::Vela => icons::MONITOR,
            Self::Other => icons::PUZZLE,
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::ArmadaControl => t!("Power, cooling, controller calibration and game profiles"),
            Self::Emulation => t!("Emulators, updates and shortcuts"),
            Self::Store => t!("App catalog, Android imports and shortcuts"),
            Self::Clash => t!("Network profiles, subscriptions and dashboards"),
            Self::Wine => t!("Wine and Proton compatibility tools"),
            Self::Lsfg => t!("Frame generation, upscaling and frame pacing"),
            Self::Npu => t!("NPU power profiles and Vela service"),
            Self::Collections => t!("Game library collections"),
            Self::Vela => t!("Upscaling, frame generation and NPU models"),
            Self::Other => t!("Decky plugin"),
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Panel {
    pub(super) fn cancel(&mut self) {
        self.turnip = None;
        self.power = None;
        self.npu.cancel_read();
        self.lsfg.leave();
        if let Some((_, handle)) = self.pending.take() {
            handle.abort();
        }
    }

    fn start(&mut self, f: &Frame<'_>, ctx: egui::Context) {
        if self.pending.is_some() || !dedicated_session() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let mut local = tokio::task::spawn_blocking(Inventory::scan)
                .await
                .unwrap_or_else(|_| Inventory { unavailable: true, ..Default::default() });
            let runtime = loader::list().await.map(|loaded| local.match_loaded(&loaded));
            if tx.send(Snapshot { local, runtime }).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some((rx, task));
    }

    fn collect(&mut self) {
        let Some((rx, _)) = &self.pending else {
            return;
        };
        let snapshot = match rx.try_recv() {
            Ok(snapshot) => snapshot,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Snapshot {
                local: Inventory { unavailable: true, ..Default::default() },
                runtime: Err(Failure::Interrupted),
            },
        };
        self.snapshot = Some(snapshot);
        self.pending = None;
    }

    pub(super) fn show(
        &mut self, rows: &mut DrawerRows<'_>, f: &Frame<'_>, target: crate::bigpicture::Playback,
        detail_game: Option<u32>, step: super::Step,
    ) -> Option<Navigation> {
        self.collect();
        if self.snapshot.is_none() && self.pending.is_none() && rows.active {
            self.start(f, rows.ui.ctx().clone());
        }
        if let Some((index, _)) = &self.detail {
            let snapshot = self.snapshot.as_ref()?;
            let Some(plugin) = snapshot.local.plugins.get(*index) else {
                return Some(Navigation::Back);
            };
            if let Some(page) = self.turnip.as_mut() {
                return page.show(rows, f, turnip::Target::resolve(target, detail_game), &snapshot.local.plugins);
            }
            if let Some(page) = self.power.as_mut() {
                return page.show(rows, f);
            }
            if Route::of(&plugin.name) == Route::Npu {
                return self.npu.show(rows, f, plugin);
            }
            if Route::of(&plugin.name) == Route::Lsfg {
                return self.lsfg.show(rows, f, plugin, target, step);
            }
            return details(rows, plugin, snapshot.runtime);
        }
        if self.pending.is_some() || self.snapshot.is_none() {
            rows.heading(t!("Decky"));
            rows.note(t!("Checking installed plugins and Decky Loader…"));
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        let installed = &snapshot.local;
        if let Some(version) = installed.version.as_deref() {
            rows.heading(&t!("Decky Loader {version}", version = version));
        } else {
            rows.heading("Decky Loader");
        }
        if let Err(reason) = snapshot.runtime {
            rows.note(error_text(reason));
        }
        if installed.unavailable {
            rows.note(t!("Cannot read the local Decky plugins folder."));
        } else if installed.plugins.is_empty() && installed.unreadable == 0 {
            rows.note(t!("No Decky plugins are installed."));
        }
        if installed.unreadable > 0 {
            rows.note(&t!("Skipped unavailable or duplicate plugin entries: {n}", n = installed.unreadable));
        }
        if installed.truncated {
            rows.note(t!("Showing the first 256 plugins."));
        }
        let count = installed.plugins.len();
        let value = if installed.unavailable {
            t!("Unknown").to_owned()
        } else if snapshot.runtime.is_ok() {
            let loaded = installed.plugins.iter().filter(|p| p.status == Status::Loaded).count();
            t!("{n} installed · {loaded} loaded", n = count, loaded = loaded)
        } else {
            t!("{n} installed", n = count)
        };
        if rows.button(qa_id("decky-refresh"), icons::REFRESH, t!("Refresh"), &value, false) {
            self.start(f, rows.ui.ctx().clone());
            rows.ui.ctx().request_repaint();
            return None;
        }
        for (i, plugin) in installed.plugins.iter().enumerate() {
            if plugin_row(rows, plugin) {
                return Some(Navigation::Open(i));
            }
        }
        None
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn open_demo_plugin(&mut self, section: &mut SectionState, name: &str) -> bool {
        if self.detail.is_some() || !self.snapshot.as_ref().is_some_and(|s| {
            matches!(s.local.plugins.as_slice(), [item] if item.name == name && item.status == Status::Unknown)
        }) {
            return false;
        }
        self.navigate(Navigation::Open(0), section);
        true
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn sample_label(&self) -> Option<&'static str> {
        self.detail.as_ref()?;
        if let Some(page) = self.turnip.as_ref() {
            return page.label();
        }
        if let Some(page) = &self.power {
            return page.label();
        }
        if self.detail.as_ref().is_some_and(|(i, _)| {
            self.snapshot.as_ref().and_then(|s| s.local.plugins.get(*i)).is_some_and(|p| p.name == "Armada Control")
        }) {
            return Some("armada");
        }
        self.lsfg.sample_label()
    }

    pub(super) fn navigate(&mut self, action: Navigation, section: &mut SectionState) {
        match action {
            Navigation::Power => {
                self.power = Some(power::Panel::default());
                self.navigate(Navigation::Focus(power::BACK), section);
            }
            Navigation::Turnip => {
                self.turnip = Some(turnip::Panel::default());
                self.navigate(Navigation::Focus(turnip::BACK), section);
            }
            Navigation::Open(i) => {
                self.detail = Some((i, std::mem::take(section)));
                section.focus.current = Some(qa_id("decky-back"));
            }
            Navigation::Focus(key) => {
                *section = SectionState::default();
                section.focus.current = Some(qa_id(key));
            }
            Navigation::Back => {
                self.back(section);
            }
        }
    }

    pub(super) fn back(&mut self, section: &mut SectionState) -> bool {
        if let Some(page) = self.turnip.as_mut() {
            if let Some(key) = page.back() {
                self.navigate(Navigation::Focus(key), section);
            } else {
                self.turnip = None;
                self.navigate(Navigation::Focus(turnip::BUTTON), section);
            }
            return true;
        }
        if let Some(page) = self.power.as_mut() {
            if let Some(key) = page.back() {
                self.navigate(Navigation::Focus(key), section);
            } else {
                self.power = None;
                self.navigate(Navigation::Focus(power::BUTTON), section);
            }
            return true;
        }
        if let Some(key) = self.lsfg.back() {
            self.navigate(Navigation::Focus(key), section);
            return true;
        }
        if let Some((_, list)) = self.detail.take() {
            self.npu.leave();
            self.lsfg.leave();
            *section = list;
            true
        } else {
            false
        }
    }
}

fn error_text(error: Failure) -> &'static str {
    match error {
        Failure::Session => t!("Could not verify the Aurora handheld session. Decky was not contacted."),
        Failure::Steam => t!("Steam is running. Its Decky connection is reserved."),
        Failure::NoLoader => t!("Decky Loader is not running. Showing local installations."),
        Failure::Busy => t!("Another Decky check is in progress. Try again shortly."),
        Failure::Unreachable => t!("Could not connect to Decky Loader. Showing local installations."),
        Failure::Auth => t!("Decky authentication failed. Plugin status is unknown."),
        Failure::Timeout => t!("Decky Loader did not respond in time."),
        Failure::Invalid => t!("Decky returned an invalid plugin list."),
        Failure::Rejected => t!("Decky Loader rejected the plugin list request."),
        Failure::Interrupted => t!("The Decky check was interrupted. Refresh to try again."),
        Failure::Version => t!("The NPU plugin version changed. Refresh the plugin list."),
        Failure::Unavailable => t!("The NPU plugin is disabled or no longer loaded."),
    }
}

fn status_label(status: Status) -> &'static str {
    match status {
        Status::Unknown => t!("Not verified"),
        Status::Loaded => t!("Loaded"),
        Status::Disabled => t!("Disabled by Decky"),
        Status::Missing => t!("Not loaded"),
    }
}

fn plugin_row(rows: &mut DrawerRows<'_>, plugin: &Plugin) -> bool {
    let r = rows.next_rect(70.0);
    let hit = rows.tile(Id::unique(("bp-qa-decky", &plugin.name)), r);
    if r.intersects(rows.clip) {
        let s = rows.s;
        let p = rows.ui.painter();
        let route = Route::of(&plugin.name);
        let label = status_label(plugin.status);
        let color = if plugin.status == Status::Loaded { rows.theme.accent } else { rows.theme.text_dim };
        p.text(r.left_center() + vec2(28.0 * s, 0.0), Align2::CENTER_CENTER, route.icon(), w::font(24.0 * s), rows.theme.text);
        p.text(r.right_center() - vec2(20.0 * s, 0.0), Align2::CENTER_CENTER, icons::CARET_RIGHT, w::font(17.0 * s), rows.theme.text_dim);
        let status = paint::line(p, r.right_center() - vec2(39.0 * s, 0.0), Align2::RIGHT_CENTER, label, w::font_medium(16.0 * s), color, r.width() * 0.32);
        let width = status.left() - r.left() - 68.0 * s;
        paint::line(p, r.left_top() + vec2(55.0 * s, 11.0 * s), Align2::LEFT_TOP, &plugin.name, w::font_semibold(20.0 * s), rows.theme.text, width);
        let version = plugin.version.as_deref().unwrap_or_else(|| t!("Unknown"));
        paint::line(p, r.left_bottom() + vec2(55.0 * s, -10.0 * s), Align2::LEFT_BOTTOM, version, w::font_medium(16.0 * s), rows.theme.text_dim, width);
    }
    hit.activated
}

fn details(rows: &mut DrawerRows<'_>, plugin: &Plugin, runtime: Result<(), Failure>) -> Option<Navigation> {
    if rows.button(qa_id("decky-back"), icons::BACK, t!("Back to plugins"), "", false) {
        return Some(Navigation::Back);
    }
    rows.heading(&plugin.name);
    rows.note(Route::of(&plugin.name).summary());
    let version = plugin.version.as_deref().unwrap_or_else(|| t!("Unknown"));
    rows.note(&t!("Installed version {version}", version = version));
    rows.note(&t!("Decky status: {status}", status = status_label(plugin.status)));
    if let Some(v) = &plugin.loaded_version
        && plugin.version.as_ref() != Some(v)
    {
        rows.note(&t!("Loader reports version {version}", version = v));
    }
    if plugin.root {
        rows.note(t!("This plugin requests root access."));
    }
    if let Err(reason) = runtime {
        rows.note(error_text(reason));
    }
    if Route::of(&plugin.name) == Route::ArmadaControl {
        if power::open(rows) {
            return Some(Navigation::Power);
        }
        if turnip::open(rows) {
            return Some(Navigation::Turnip);
        }
    } else {
        rows.note(t!("This panel shows plugin information only. Settings are not yet available in Aurora."));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_routes_and_unknown_plugins_are_distinct() {
        let known = [
            "Armada Control", "Armada Emulation", "Armada Store", "Decky Clash ARM64",
            "Wine Cellar", "LSFG-VK + SGSR", "Odin3 NPU Power", "Tech Collections", "Vela",
        ];
        for (i, name) in known.iter().enumerate() {
            let route = Route::of(name);
            assert_ne!(route, Route::Other);
            assert!(known[..i].iter().all(|other| Route::of(other) != route));
        }
        assert_eq!(Route::of("Unrecognized"), Route::Other);
    }
}
