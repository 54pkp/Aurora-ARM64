use super::super::{error_text, inventory::Plugin, paint};
use super::{CANCEL, Catalog, DrawerRows, Failure, Notice, Plan, Review, manage, qa_id};
use egui::{Id, pos2};
use i18n::t;
use manage::{Action, Entry};
use std::time::Instant;
use ui::{icons, widgets as w};

#[derive(Clone, Copy)]
pub(super) enum Choice {
    Sort(bool),
    Plugin(Action),
}

pub(super) enum Intent {
    Select(usize),
    Refresh,
    Review(Choice),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Wait,
    Cancel,
    Confirm,
}

pub(super) fn selected_id(entry: &Entry) -> Id {
    qa_id("decky-manage-item").with((&entry.name, &entry.version))
}

fn status(entry: &Entry) -> &'static str {
    match (entry.disabled, entry.hidden) {
        (true, true) => t!("Disabled and hidden"),
        (true, false) => t!("Disabled by Decky"),
        (false, true) => t!("Hidden"),
        (false, false) => t!("Enabled"),
    }
}

fn loader_supported(state: &manage::Snapshot) -> bool {
    matches!(state.loader_version(), "v3.3.1" | "3.3.1")
}

fn message(notice: Notice) -> Option<&'static str> {
    Some(match notice {
        Notice::Verified => t!("Decky Loader confirmed the change."),
        Notice::Queued => t!("Reload queued. Refresh manually to check the result."),
        Notice::Unknown => t!("The change may have taken effect. Refresh before trying again."),
        Notice::Failed(Failure::Rejected | Failure::Unavailable | Failure::Invalid | Failure::Version) => {
            t!("The plugin or its settings could not be verified. Refresh the list.")
        }
        Notice::Failed(error) => error_text(error),
        _ => return None,
    })
}

pub(super) fn list(rows: &mut DrawerRows<'_>, notice: Notice, catalog: Option<&Catalog>) -> Option<Intent> {
    rows.heading(t!("Manage plugins"));
    if let Some(text) = message(notice) {
        rows.note(text);
    }
    let version = catalog
        .map(|c| t!("Decky Loader {version}", version = c.state.loader_version()))
        .unwrap_or_default();
    if rows.button(qa_id("decky-manage-refresh"), icons::REFRESH, t!("Refresh"), &version, false) {
        return Some(Intent::Refresh);
    }
    let catalog = catalog?;
    let state = &catalog.state;
    if !loader_supported(state) {
        rows.note(t!("This Loader version supports viewing only."));
    } else {
        let value = if state.alphabetical() {
            t!("Alphabetical")
        } else {
            t!("Manual order")
        };
        if rows.button(qa_id("decky-manage-sort"), icons::SORT, t!("Plugin order"), value, false) {
            return Some(Intent::Review(Choice::Sort(!state.alphabetical())));
        }
    }
    if state.plugins().is_empty() {
        rows.note(t!("Decky Loader lists no plugins."));
    }
    if catalog.local.unavailable || catalog.local.truncated || catalog.local.unreadable > 0 {
        rows.note(t!("The local plugin list is incomplete. Some actions are unavailable."));
    }
    for (index, entry) in state.plugins().iter().enumerate() {
        let icon = if entry.disabled {
            icons::STOP
        } else if entry.hidden {
            icons::EYE_SLASH
        } else {
            icons::PUZZLE
        };
        if rows.button(selected_id(entry), icon, &entry.name, status(entry), false) {
            return Some(Intent::Select(index));
        }
    }
    None
}

impl Catalog {
    fn plugin(&self, index: usize) -> Result<(&Entry, &Plugin), Failure> {
        let entry = self.state.plugins().get(index).ok_or(Failure::Unavailable)?;
        let plugin = self
            .local
            .plugins
            .iter()
            .find(|p| p.name == entry.name)
            .ok_or(Failure::Unavailable)?;
        if plugin.version.is_none() || plugin.version != entry.version {
            return Err(Failure::Version);
        }
        Ok((entry, plugin))
    }

    pub(super) fn prepare(&self, choice: Choice, selected: Option<usize>) -> Result<Plan, Failure> {
        match (choice, selected) {
            (Choice::Sort(value), None) => self.state.set_alphabetical(value),
            (Choice::Plugin(action), Some(index)) => {
                let (_, plugin) = self.plugin(index)?;
                self.state.prepare(plugin, action)
            }
            _ => Err(Failure::Invalid),
        }
    }

    pub(super) fn details(&self, rows: &mut DrawerRows<'_>, index: usize) -> Option<Intent> {
        let entry = self.state.plugins().get(index)?;
        rows.heading(&entry.name);
        rows.note(&t!(
            "Loader reports version {version}",
            version = entry.version.as_deref().unwrap_or_else(|| t!("Unknown"))
        ));
        rows.note(&t!("Decky status: {status}", status = status(entry)));
        if let Some(version) = self
            .local
            .plugins
            .iter()
            .find(|p| p.name == entry.name)
            .and_then(|p| p.version.as_deref())
        {
            rows.note(&t!("Installed version {version}", version = version));
        }
        if !loader_supported(&self.state) {
            rows.note(t!("This Loader version supports viewing only."));
            return None;
        }
        let Ok((_, plugin)) = self.plugin(index) else {
            rows.note(t!("The plugin or its settings could not be verified. Refresh the list."));
            return None;
        };
        if plugin.root {
            rows.note(t!("This plugin requests root access."));
        }
        if self.state.alphabetical() {
            rows.note(t!("Select manual order to move plugins."));
        }
        let frozen = entry.name == "Odin3 NPU Power";
        if frozen {
            rows.note(t!("NPU controls are read-only. Only list preferences can change."));
        }
        for (action, icon, key, show) in [
            (
                Action::MoveUp,
                icons::CARET_UP,
                "move-up",
                !self.state.alphabetical() && index > 0,
            ),
            (
                Action::MoveDown,
                icons::CARET_DOWN,
                "move-down",
                !self.state.alphabetical() && index + 1 < self.state.plugins().len(),
            ),
            (Action::Hide, icons::EYE_SLASH, "hide", !entry.disabled && !entry.hidden),
            (Action::Show, icons::EYE, "show", !entry.disabled && entry.hidden),
            (Action::Enable, icons::POWER, "enable", entry.disabled),
            (Action::Disable, icons::STOP, "disable", !entry.disabled),
            (Action::Reload, icons::REFRESH, "reload", !entry.disabled),
        ] {
            let choice = Choice::Plugin(action);
            if !show
                || (choice.lifecycle() && (frozen || self.local.unreadable > 0 || self.local.truncated || self.local.unavailable))
            {
                continue;
            }
            if rows.button(selected_id(entry).with(key), icon, choice.label(), "", false) {
                return Some(Intent::Review(choice));
            }
        }
        None
    }
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Sort(true) => t!("Sort alphabetically"),
            Self::Sort(false) => t!("Use manual order"),
            Self::Plugin(action) => match action {
                Action::MoveUp => t!("Move up"),
                Action::MoveDown => t!("Move down"),
                Action::Show => t!("Show in plugin list"),
                Action::Hide => t!("Hide from plugin list"),
                Action::Enable => t!("Enable plugin"),
                Action::Disable => t!("Disable plugin"),
                Action::Reload => t!("Reload plugin"),
            },
        }
    }

    fn lifecycle(self) -> bool {
        matches!(self, Self::Plugin(Action::Enable | Action::Disable | Action::Reload))
    }
}

impl Review {
    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, catalog: Option<&Catalog>, selected: Option<usize>) -> Decision {
        let now = Instant::now();
        let cancel = qa_id(CANCEL);
        let current = rows.focus.current;
        if now >= self.until || (current != Some(cancel) && current != Some(self.confirm_id)) {
            return Decision::Cancel;
        }
        let Some(catalog) = catalog else { return Decision::Cancel };
        rows.heading(t!("Confirm change"));
        match (self.choice, selected) {
            (Choice::Plugin(action), Some(index)) => {
                let Ok((entry, plugin)) = catalog.plugin(index) else {
                    return Decision::Cancel;
                };
                // Show the full approved identity even if the list tile was clipped.
                let text = t!(
                    "{name} · {version}",
                    name = &entry.name,
                    version = entry.version.as_deref().unwrap_or("")
                );
                let label = paint::wrapped(
                    rows.ui.painter(),
                    pos2(rows.span.min + 4.0 * rows.s, rows.y),
                    &text,
                    w::font_medium(19.0 * rows.s),
                    rows.theme.text,
                    (rows.span.span() - 8.0 * rows.s).max(40.0),
                    usize::MAX,
                );
                rows.y = label.bottom() + 12.0 * rows.s;
                if self.choice.lifecycle() && plugin.root {
                    rows.note(t!("This plugin requests root access."));
                }
                match action {
                    Action::Reload | Action::Enable => rows.note(t!(
                        "Starting the plugin can run its setup code, change system settings or access the network."
                    )),
                    Action::Disable => rows.note(t!("Stopping the plugin may interrupt its active tasks.")),
                    Action::Hide | Action::Show => rows.note(t!("This changes list visibility only. The plugin keeps running.")),
                    Action::MoveUp | Action::MoveDown => {
                        let position = if action == Action::MoveUp { index } else { index + 2 };
                        rows.note(&t!(
                            "Move to position {position} of {total}",
                            position = position,
                            total = catalog.state.plugins().len()
                        ));
                    }
                }
            }
            (Choice::Sort(_), None) => {
                rows.note(&t!("Decky Loader {version}", version = catalog.state.loader_version()));
                rows.note(t!("The saved manual order is preserved."));
            }
            _ => return Decision::Cancel,
        }
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let first = *self.shown_at.get_or_insert(frame);
        let declined = rows.button(cancel, icons::BACK, t!("Cancel"), "", false);
        let confirmed = rows.button(
            self.confirm_id,
            icons::CHECK,
            self.choice.label(),
            "",
            self.choice.lifecycle(),
        );
        if declined {
            return Decision::Cancel;
        }
        if confirmed
            && first < frame
            && ctx.current_pass_index() == 0
            && !rows.focus.moved
            && !rows.focus.by_pointer
            && rows.focus.current == Some(self.confirm_id)
            && Instant::now() < self.until
        {
            return Decision::Confirm;
        }
        ctx.request_repaint_after(self.until.saturating_duration_since(now));
        Decision::Wait
    }
}
