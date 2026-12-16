use super::super::{
    error_text,
    inventory::{Plugin, displayable},
    paint,
};
use super::{
    CANCEL, Catalog, DrawerRows, Failure, GRANTS_BTN, GrantItem, GrantNotice, GrantReview, Notice,
    Plan, Review, manage, qa_id,
};
use egui::{Align2, Id, pos2};
use i18n::t;
use manage::{Action, Entry};
use sha2::{Digest, Sha256};
use std::time::Instant;
use ui::{icons, widgets as w};

#[derive(Clone, Copy)]
pub(super) enum Choice {
    Sort(bool),
    Plugin(Action),
}

pub(super) enum Intent {
    Select(Selection),
    Refresh,
    Grants,
    Review(Choice),
}

pub(super) enum GrantIntent {
    Refresh,
    Review(usize),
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

pub(super) fn grant_id(id: &str) -> Id {
    qa_id("decky-manage-grant").with(id)
}

const LOCAL_BRIDGE_READ: &str = "local_bridge_read";

pub(super) fn grant_method_label(method: &str) -> &str {
    if method == LOCAL_BRIDGE_READ {
        t!("Local read-only connection")
    } else if displayable(method) {
        method
    } else {
        t!("Unknown")
    }
}

pub(super) fn grant_scope_detail(method: &str, id: &str) -> String {
    let label = grant_method_label(method);
    let hash = short_hash(id);
    if method == LOCAL_BRIDGE_READ {
        format!("{label} · #{hash}")
    } else {
        t!("Method {method} · #{hash}", method = label, hash = hash)
    }
}

pub(super) fn short_hash(id: &str) -> String {
    if id.len() >= 8 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return id[..8].to_ascii_lowercase();
    }
    let digest = Sha256::digest(id.as_bytes());
    format!("{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Selection {
    Loader(usize),
    Local(usize),
}

impl Selection {
    pub(super) fn runtime(self) -> Option<usize> {
        match self {
            Self::Loader(i) => Some(i),
            Self::Local(_) => None,
        }
    }

    pub(super) fn id(self, catalog: &Catalog) -> Option<Id> {
        match self {
            Self::Loader(i) => catalog.state.plugins().get(i).map(selected_id),
            Self::Local(i) => catalog.local.plugins.get(i).map(local_id),
        }
    }
}

fn local_id(p: &Plugin) -> Id {
    qa_id("decky-manage-local").with((&p.name, &p.version))
}

fn status(entry: &Entry) -> &'static str {
    match (entry.disabled, entry.hidden) {
        (true, true) => t!("Disabled and hidden"),
        (true, false) => t!("Disabled by Decky"),
        (false, true) => t!("Enabled and hidden"),
        (false, false) => t!("Enabled"),
    }
}

fn loader_supported(state: &manage::Snapshot) -> bool {
    matches!(state.loader_version(), "v3.3.1" | "3.3.1")
}

fn message(notice: Notice) -> Option<&'static str> {
    Some(match notice {
        Notice::Expired => t!("Refresh to check the plugin list again."),
        Notice::Verified => t!("Decky Loader confirmed the change."),
        Notice::Queued => t!("Reload queued. Refresh manually to check the result."),
        Notice::Unknown => t!("The change may have taken effect. Refresh before trying again."),
        Notice::Failed(Failure::Rejected | Failure::Unavailable | Failure::Invalid | Failure::Version) => {
            t!("The plugin or its settings could not be verified. Refresh the list.")
        }
        // The management page discards local entries on a failed read.
        Notice::Failed(Failure::NoLoader | Failure::Unreachable) => t!("Decky Loader is unavailable. Refresh to reconnect."),
        Notice::Failed(error) => error_text(error),
        _ => return None,
    })
}

pub(super) fn list(
    rows: &mut DrawerRows<'_>,
    notice: Notice,
    refresh_error: Option<Failure>,
    catalog: Option<&Catalog>,
    show_grants: bool,
) -> Option<Intent> {
    rows.heading(t!("Manage plugins"));
    if let Some(text) = message(notice) {
        rows.note(text);
    }
    if let Some(text) = refresh_error.and_then(|error| message(Notice::Failed(error))) {
        rows.note(text);
    }
    let version = catalog
        .map(|c| {
            let reported = c.state.loader_version();
            let version = if displayable(reported) { reported } else { t!("Unknown") };
            t!("Decky Loader {version}", version = version)
        })
        .unwrap_or_default();
    if rows.button(qa_id("decky-manage-refresh"), icons::REFRESH, t!("Refresh"), &version, false) {
        return Some(Intent::Refresh);
    }
    if show_grants && rows.button(qa_id(GRANTS_BTN), icons::GEAR, t!("Saved permissions"), "", false) {
        return Some(Intent::Grants);
    }
    let catalog = catalog?;
    if let Some(record) = catalog.local.version.as_deref().filter(|v| displayable(v)) {
        rows.note(&t!("Local Loader record {version}", version = record));
    }
    rows.note(t!("Details reflect the last refresh. Refresh to check for changes."));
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
        let data = catalog.facts(entry);
        if summary(rows, selected_id(entry), icon, &entry.name, status(entry), &data.summary()) {
            return Some(Intent::Select(Selection::Loader(index)));
        }
    }
    for (i, plugin) in catalog.local.plugins.iter().enumerate() {
        if state.plugins().iter().any(|entry| entry.name == plugin.name) {
            continue;
        }
        let data = catalog.local_facts(plugin);
        if summary(
            rows,
            local_id(plugin),
            icons::PUZZLE,
            &plugin.name,
            t!("Not listed by Loader"),
            &data.summary(),
        ) {
            return Some(Intent::Select(Selection::Local(i)));
        }
    }
    None
}

fn summary(rows: &mut DrawerRows<'_>, id: Id, icon: &str, name: &str, state: &str, text: &str) -> bool {
    let rect = rows.next_rect(82.);
    let hit = rows.tile(id, rect);
    let mut top = rect;
    top.max.y = rect.top() + 44. * rows.s;
    let label = if displayable(name) { name } else { t!("Unknown") };
    rows.button_text(top, icon, label, state, rows.theme.text);
    paint::line(
        rows.ui.painter(),
        pos2(rect.left() + 54. * rows.s, rect.top() + 59. * rows.s),
        Align2::LEFT_CENTER,
        text,
        w::font_medium(16. * rows.s),
        rows.theme.text_dim,
        (rect.width() - 70. * rows.s).max(0.),
    );
    hit.activated
}

// The tile may elide long strings. Preserve all bounded manifest text in details.
fn detail_text(rows: &mut DrawerRows<'_>, text: &str) {
    let label = paint::wrapped(
        rows.ui.painter(),
        pos2(rows.span.min + 4. * rows.s, rows.y),
        text,
        w::font_medium(18. * rows.s),
        rows.theme.text,
        (rows.span.span() - 8. * rows.s).max(40.),
        usize::MAX,
    );
    rows.y = label.bottom() + 10. * rows.s;
}

struct Facts<'a> {
    local: Option<&'a str>,
    author: Option<&'a str>,
    problem: Option<&'static str>,
}

impl Facts<'_> {
    fn summary(&self) -> String {
        if let Some(problem) = self.problem {
            return problem.to_owned();
        }
        let version = self.local.unwrap_or_else(|| t!("Unknown"));
        let author = self.author.unwrap_or_else(|| t!("Unknown"));
        t!("{version} · Author {author}", version = version, author = author)
    }

    fn show(&self, rows: &mut DrawerRows<'_>) {
        let version = self.local.unwrap_or_else(|| t!("Unknown"));
        let author = self.author.unwrap_or_else(|| t!("Unknown"));
        detail_text(rows, &t!("Installed version {version}", version = version));
        detail_text(rows, &t!("Manifest author · {author}", author = author));
        rows.note(t!("Installation source unverified. Update availability unknown."));
        if let Some(problem) = self.problem {
            rows.note(problem);
        }
    }
}

impl Catalog {
    fn complete(&self) -> bool {
        !self.local.unavailable && !self.local.truncated && self.local.unreadable == 0
    }

    fn local_facts<'a>(&'a self, plugin: &'a Plugin) -> Facts<'a> {
        let local = plugin.version.as_deref().filter(|v| displayable(v));
        if !self.complete() || !displayable(&plugin.name) {
            return Facts {
                local: None,
                author: None,
                problem: Some(t!("Local metadata could not be verified.")),
            };
        }
        if local.is_none() {
            return Facts {
                local: None,
                author: None,
                problem: Some(t!("Installed version unknown.")),
            };
        }
        Facts {
            local,
            author: self.local.authors.get(&plugin.name).map(String::as_str),
            problem: None,
        }
    }

    fn facts(&self, entry: &Entry) -> Facts<'_> {
        let mut matches = self.local.plugins.iter().filter(|p| p.name == entry.name);
        let Some(p) = matches.next() else {
            let problem = if self.complete() {
                t!("No matching local installation.")
            } else {
                t!("Local metadata could not be verified.")
            };
            return Facts {
                local: None,
                author: None,
                problem: Some(problem),
            };
        };
        if matches.next().is_some() {
            return Facts {
                local: None,
                author: None,
                problem: Some(t!("Local metadata could not be verified.")),
            };
        }
        let mut facts = self.local_facts(p);
        if facts.problem.is_none() {
            facts.problem = match entry.version.as_deref().filter(|v| displayable(v)) {
                None => Some(t!("Loader did not report a usable version.")),
                Some(v) if Some(v) != facts.local => Some(t!("Installed and Loader versions differ.")),
                _ => None,
            };
        }
        if facts.problem.is_some() {
            facts.author = None;
        }
        facts
    }

    fn plugin(&self, index: usize) -> Result<(&Entry, &Plugin), Failure> {
        let entry = self.state.plugins().get(index).ok_or(Failure::Unavailable)?;
        if self.facts(entry).problem.is_some() {
            return Err(Failure::Unavailable);
        }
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

    pub(super) fn details(&self, rows: &mut DrawerRows<'_>, selected: Selection) -> Option<Intent> {
        rows.note(t!("Details reflect the last refresh. Refresh to check for changes."));
        if rows.button(
            qa_id("decky-manage-detail-refresh"),
            icons::REFRESH,
            t!("Refresh plugin list"),
            "",
            false,
        ) {
            return Some(Intent::Refresh);
        }
        let index = match selected {
            Selection::Loader(index) => index,
            Selection::Local(index) => {
                let p = self.local.plugins.get(index)?;
                detail_text(rows, if displayable(&p.name) { &p.name } else { t!("Unknown") });
                rows.note(t!("Not listed by Loader"));
                self.local_facts(p).show(rows);
                return None;
            }
        };
        let entry = self.state.plugins().get(index)?;
        detail_text(
            rows,
            if displayable(&entry.name) {
                &entry.name
            } else {
                t!("Unknown")
            },
        );
        detail_text(
            rows,
            &t!(
                "Loader reports version {version}",
                version = entry
                    .version
                    .as_deref()
                    .filter(|v| displayable(v))
                    .unwrap_or_else(|| t!("Unknown"))
            ),
        );
        rows.note(&t!("Decky status: {status}", status = status(entry)));
        rows.note(t!("Running state unknown."));
        let data = self.facts(entry);
        data.show(rows);
        if data.problem.is_some() {
            return None;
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
        let frozen = super::staging::is_npu_locked(&entry.name);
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
                    Action::Hide | Action::Show => rows.note(t!("This changes list visibility only.")),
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

fn grant_message(notice: GrantNotice) -> Option<&'static str> {
    Some(match notice {
        GrantNotice::Expired => t!("Refresh to check saved permissions again."),
        GrantNotice::Revoked => t!("Saved permission revoked."),
        GrantNotice::RevokedUnverified => t!("Saved permission revoked. Refresh to check the list."),
        GrantNotice::RevokeFailed => t!("Could not revoke the saved permission. Refresh and try again."),
        GrantNotice::ReadFailed => t!("Could not load saved permissions. Refresh to try again."),
        GrantNotice::Unknown => t!("The permission change may have taken effect. Refresh before trying again."),
        GrantNotice::Start | GrantNotice::Ready => return None,
    })
}

pub(super) fn grants_list(
    rows: &mut DrawerRows<'_>,
    notice: GrantNotice,
    refresh_error: bool,
    entries: Option<&[GrantItem]>,
) -> Option<GrantIntent> {
    rows.heading(t!("Saved permissions"));
    if let Some(text) = grant_message(notice) {
        rows.note(text);
    }
    if refresh_error {
        rows.note(t!("Could not load saved permissions. Refresh to try again."));
    }
    let count = entries
        .map(|list| t!("{n} saved", n = list.len()))
        .unwrap_or_default();
    if rows.button(
        qa_id("decky-manage-grants-refresh"),
        icons::REFRESH,
        t!("Refresh"),
        &count,
        false,
    ) {
        return Some(GrantIntent::Refresh);
    }
    let entries = entries?;
    rows.note(t!(
        "Revoking removes a saved permission only. Plugin files are not deleted."
    ));
    if entries.is_empty() {
        rows.note(t!("No saved permissions for this account."));
        return None;
    }
    for (index, entry) in entries.iter().enumerate() {
        let icon = if entry.root { icons::POWER } else { icons::CHECK };
        let version = if displayable(&entry.version) {
            entry.version.as_str()
        } else {
            t!("Unknown")
        };
        let method = grant_method_label(&entry.method);
        let hash = short_hash(&entry.id);
        let scope = if entry.root { t!("Root access") } else { t!("Standard") };
        let detail = t!(
            "{version} · {method} · #{hash}",
            version = version,
            method = method,
            hash = hash
        );
        if summary(rows, grant_id(&entry.id), icon, &entry.name, scope, &detail) {
            return Some(GrantIntent::Review(index));
        }
    }
    None
}

impl GrantReview {
    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, catalog: Option<&Catalog>) -> Decision {
        let now = Instant::now();
        let cancel = qa_id(CANCEL);
        let current = rows.focus.current;
        if now >= self.until || (current != Some(cancel) && current != Some(self.confirm_id)) {
            return Decision::Cancel;
        }
        rows.heading(t!("Revoke saved permission"));
        let name = if displayable(&self.entry.name) {
            self.entry.name.as_str()
        } else {
            t!("Unknown")
        };
        let version = if displayable(&self.entry.version) {
            self.entry.version.as_str()
        } else {
            t!("Unknown")
        };
        let identity = t!("{name} · {version}", name = name, version = version);
        detail_text(rows, &identity);
        let scope = grant_scope_detail(&self.entry.method, &self.entry.id);
        detail_text(rows, &scope);
        if self.entry.root {
            rows.note(t!("This plugin requests root access."));
        }
        if catalog.is_some_and(|c| c.complete() && !c.local.plugins.iter().any(|p| p.name == self.entry.name)) {
            rows.note(t!("This plugin is not currently installed."));
        }
        rows.note(t!(
            "Revoking removes a saved permission only. Plugin files are not deleted."
        ));
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let first = *self.shown_at.get_or_insert(frame);
        let declined = rows.button(cancel, icons::BACK, t!("Cancel"), "", false);
        let confirmed = rows.button(self.confirm_id, icons::STOP, t!("Revoke permission"), "", true);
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
