//! Odin3 NPU Power 0.1.1. Read status once when opened and on explicit refresh.
//! The profile list is a reference only, with no settings or service controls.

mod model;

use super::inventory::{Plugin, Status};
use super::loader::{self, Failure};
use super::{DrawerRows, Frame, Navigation, error_text, qa_id};
use egui::Id;
use i18n::t;
use model::Preset;
pub(super) use model::Snapshot;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use tokio::task::JoinHandle;
use ui::icons;

pub(super) const NAME: &str = "Odin3 NPU Power";
pub(super) const VERSION: &str = "0.1.1";

#[derive(Default)]
pub(super) struct Panel {
    pending: Option<(Receiver<Result<Snapshot, Failure>>, JoinHandle<()>)>,
    result: Option<Result<Snapshot, Failure>>,
    expanded: Option<Preset>,
}

impl Panel {
    pub(super) fn cancel_read(&mut self) {
        if let Some((_, task)) = self.pending.take() {
            task.abort();
        }
    }

    pub(super) fn leave(&mut self) {
        self.cancel_read();
        self.result = None;
        self.expanded = None;
    }

    fn refresh(&mut self, f: &Frame<'_>, ctx: egui::Context) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            if tx.send(loader::npu_status().await).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some((rx, task));
    }

    fn collect(&mut self) {
        let Some((rx, _)) = &self.pending else { return };
        self.result = Some(match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Failure::Interrupted),
            Ok(done) => done,
        });
        self.pending = None;
    }

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, f: &Frame<'_>, plugin: &Plugin) -> Option<Navigation> {
        self.collect();
        if rows.button(qa_id("decky-back"), icons::BACK, t!("Back to plugins"), "", false) {
            return Some(Navigation::Back);
        }
        rows.heading(NAME);
        rows.note(t!("Read-only until the backend is fixed. Max behaves differently from its original description, and the TURBO+ bus limit cannot be restored."));
        if plugin.version.as_deref() != Some(VERSION) || plugin.api_version != Some(1)
            || plugin.loaded_version.as_deref().is_some_and(|v| v != VERSION)
        {
            rows.note(&t!("Requires Odin3 NPU Power {version} with API 1. Installed version {installed}.",
                version = VERSION, installed = plugin.version.as_deref().unwrap_or_else(|| t!("Unknown"))));
            if let Some(version) = plugin.loaded_version.as_ref() {
                rows.note(&t!("Loader reports version {version}", version = version));
            }
        } else if plugin.status != Status::Loaded || plugin.loaded_version.is_none() {
            rows.note(t!("Decky has not confirmed this plugin is loaded. Refresh the plugin list."));
        } else {
            if self.result.is_none() && self.pending.is_none() && rows.active {
                self.refresh(f, rows.ui.ctx().clone());
            }
            if self.pending.is_some() {
                rows.note(t!("Reading NPU status…"));
            } else if rows.button(qa_id("npu-refresh"), icons::REFRESH, t!("Refresh NPU status"), VERSION, false) {
                self.refresh(f, rows.ui.ctx().clone());
                rows.ui.ctx().request_repaint();
            } else if let Some(result) = &self.result {
                match result {
                    Ok(data) => status(rows, data),
                    Err(error) => rows.note(match *error {
                        Failure::Invalid => t!("Unexpected NPU status data. Refresh to try again."),
                        Failure::Rejected => t!("Decky rejected the NPU request."),
                        _ => error_text(*error),
                    }),
                }
            }
        }
        // Expanding an explanation only updates this drawer. It never selects a profile.
        rows.caption(t!("Profile guide · read only"));
        for preset in Preset::PROFILES {
            let visible = self.expanded == Some(preset);
            let toggle = if visible { icons::CARET_UP } else { icons::CARET_DOWN };
            if rows.button(Id::unique(("npu-description", preset.id())), icons::INFO, preset.title(), toggle, false) {
                self.expanded = (!visible).then_some(preset);
                rows.ui.ctx().request_repaint();
            }
            if self.expanded == Some(preset) {
                rows.note(preset.description());
                if preset == Preset::Max {
                    rows.note(t!("The original panel says Max locks voltage and prevents sleep. Version 0.1.1 actually permits sleep."));
                }
            }
        }
        None
    }
}

impl Preset {
    fn title(self) -> &'static str {
        match self {
            Self::Auto => t!("Auto (recommended)"),
            Self::Eco => t!("Eco · Quiet"),
            Self::Saver => t!("Saver · Efficiency"),
            Self::Balanced => t!("Balanced"),
            Self::High => t!("High performance"),
            Self::Max => t!("Max"),
            Self::Passthrough => t!("Bypass governor"),
            Self::Custom => t!("Custom"),
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Auto => t!("Adjusts to load up to your limits. Sleeps between frames."),
            Self::Eco => t!("SVS and fast HMX power-off for light loads at 720p/60 Hz."),
            Self::Saver => t!("NOM+ core and NOM bus for lower power use."),
            Self::Balanced => t!("TURBO core and NOM+ bus limit for 1080p."),
            Self::High => t!("Up to MAX with sleep and HMX power-off between frames."),
            Self::Max => t!("TURBO+ target, MAX limit. Sleep remains allowed."),
            Self::Passthrough => t!("Leaves the original NPU voltage requests untouched."),
            Self::Custom => t!("Uses your core, bus and sleep settings."),
        }
    }
}

fn corner(v: u8) -> &'static str {
    match v {
        0x40 => "SVS",
        0x60 => "NOM",
        0x80 => "TURBO",
        0x90 => "TURBO+",
        0xa0 => "MAX",
        _ => t!("Unknown"),
    }
}

fn on_off(enabled: bool) -> &'static str {
    if enabled { t!("On") } else { t!("Off") }
}

fn status(rows: &mut DrawerRows<'_>, data: &Snapshot) {
    rows.caption(t!("NPU snapshot · refresh manually"));
    let settings = data.settings;
    rows.heading(settings.preset.title());
    rows.note(settings.preset.description());
    if matches!(settings.preset, Preset::Auto | Preset::Custom) {
        rows.note(&t!("Core limit {core} · Bus limit {bus}", core = corner(settings.core_max), bus = corner(settings.bus_max)));
        let sleep = settings.preset == Preset::Auto || settings.sleep_enable;
        rows.note(&t!("Sleep between frames: {sleep}", sleep = on_off(sleep)));
    }
    let first = data.clients.iter().find(|c| !c.client_idle).or_else(|| data.clients.first());
    if let Some(client) = first {
        if client.client_idle {
            rows.note(t!("Deep sleep. NPU voltage requests have been released."));
        } else {
            rows.note(&t!("Core {core} · Bus {bus}", core = &client.core_corner, bus = &client.bus_corner));
        }
    } else {
        rows.note(t!("NPU idle. No inference tasks."));
    }
    for c in &data.clients {
        let rate = format!("{:.0}", c.infer_fps);
        let ms = format!("{:.1}", c.avg_exec_ms);
        let duty = format!("{:.0}", c.duty_cycle_pct);
        let sleep = if c.sleep_disabled { t!("Sleep disabled") } else { t!("Sleep allowed") };
        rows.note(&t!("{name} · {rate}/s · {ms} ms · {duty}% duty · {sleep}", name = &c.name, rate = rate, ms = ms, duty = duty, sleep = sleep));
    }
    let value = |v: Option<f32>, unit: &str| v.map_or_else(|| "—".to_owned(), |x| format!("{x}{unit}"));
    let s = &data.sensors;
    rows.note(&format!("HMX {} · HVX {} · DDR {}", value(s.hmx_temp_c, "°C"), value(s.hvx_temp_c, "°C"), value(s.ddr_temp_c, "°C")));
    let source = if s.power_source == "Battery" { t!("Battery") } else { s.power_source.as_str() };
    rows.note(&t!("System power {power} · {source} · Battery {battery}", power = value(s.sys_power_w, " W"), source = source, battery = value(s.battery_pct, "%")));
    let services = &data.services;
    let fg = if !services.fg_installed { t!("Not installed") } else if services.fg_hooked { t!("Managed") } else { t!("Unmanaged") };
    let vela = if !services.vela_npu_active { t!("Stopped") } else if services.vela_hooked { t!("Managed") } else { t!("Running without governor") };
    rows.note(&t!("Frame generation {fg} · Vela NPU {vela}", fg = fg, vela = vela));
    if !services.shim_installed {
        rows.note(t!("The NPU governor is not installed."));
    }
}
