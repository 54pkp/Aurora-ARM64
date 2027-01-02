//! An inert contract for M5 Storage library details, not a drive/mount authority.
//! A visible row passes the exact library-root PathBuf from the host's received
//! storage cache. Never parse a localized label, numeric row, drive index or AppId.

use std::path::{Path, PathBuf};
use std::time::Instant;

/// Real identity attested by the same background scan as the capacity/cards.
/// A mountinfo row alone is insufficient: the verified canonical root and
/// inode/device retire a replacement even at the same display spelling.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct MountInstance {
    pub(super) canonical: PathBuf,
    pub(super) dev: u64,
    pub(super) inode: u64,
    pub(super) mount: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct VolumeKey {
    pub(super) root: PathBuf,
    pub(super) mount: MountInstance,
    pub(super) receipt: Instant,
}

impl VolumeKey {
    pub(super) fn same_instance(&self, other: &Self) -> bool {
        self.root == other.root && self.mount == other.mount
    }

    pub(super) fn tab_id(&self) -> Id {
        Id::unique(("bp-storage-volume-tab", self))
    }
}

pub(super) struct VolumeTab {
    pub(super) key: VolumeKey,
    pub(super) title: String,
    pub(super) capacity: String,
    pub(super) preferred: bool,
    pub(super) read_only: bool,
    pub(super) kind: StorageKind,
}

// Anonymous projection over the actual StorageTabs draw. Ids are solely
// in-memory matching evidence; no path/label/capacity/device identifier leaves.
pub(super) struct RootVolumeQa {
    total: usize,
    selected: Option<(usize, bool)>,
    focused: Option<(usize, Id)>,
    ambiguous: bool,
}
impl RootVolumeQa {
    pub(super) fn new(ids: &[Id]) -> Option<Self> {
        if ids.is_empty() || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id)) {
            return None;
        }
        Some(Self { total: ids.len(), selected: None, focused: None, ambiguous: false })
    }

    pub(super) fn observe(&mut self, index: usize, id: Id, selected: bool, focused: bool, visible: bool) {
        if index >= self.total { self.ambiguous = true; return; }
        if selected && self.selected.replace((index, visible)).is_some() { self.ambiguous = true; }
        if focused && visible && self.focused.replace((index, id)).is_some() { self.ambiguous = true; }
    }

    pub(super) fn finish(self) -> Option<(Id, crate::bigpicture::qa_state::NativeVisit)> {
        if self.ambiguous { return None; }
        let (focused_index, id) = self.focused?;
        let (selected, selected_visible) = self.selected?;
        Some((id, crate::bigpicture::qa_state::NativeVisit::StorageVolumes {
            focused_index, selected_index: selected_visible.then_some(selected), total: self.total,
        }))
    }
}

#[cfg(test)]
#[test]
fn w52_json_visit_storage_only_current_visible_unique_ordinals() {
    let a = Id::new("synthetic-private-volume-a");
    let b = Id::new("synthetic-private-volume-b");
    let c = Id::new("synthetic-private-volume-c");
    assert!(RootVolumeQa::new(&[]).is_none());
    assert!(RootVolumeQa::new(&[a, a]).is_none());
    let mut visit = RootVolumeQa::new(&[a, b, c]).unwrap();
    visit.observe(0, a, false, false, true);
    visit.observe(1, b, true, false, true);
    visit.observe(2, c, false, true, true);
    let (focus, report) = visit.finish().unwrap();
    assert_eq!(focus, c);
    assert_eq!(serde_json::to_value(report).unwrap(), serde_json::json!({
        "surface": "storage_volumes", "focused_index": 2, "selected_index": 1, "total": 3
    }));
    let mut visit = RootVolumeQa::new(&[a, b]).unwrap();
    visit.observe(0, a, true, false, false);
    visit.observe(1, b, false, true, true);
    let (_, report) = visit.finish().unwrap();
    assert_eq!(serde_json::to_value(report).unwrap()["selected_index"], serde_json::Value::Null);
    let mut clipped = RootVolumeQa::new(&[a, b]).unwrap();
    clipped.observe(0, a, true, false, true);
    clipped.observe(1, b, false, true, false);
    assert!(clipped.finish().is_none());
    let mut duplicate = RootVolumeQa::new(&[a, b]).unwrap();
    duplicate.observe(0, a, true, true, true);
    duplicate.observe(1, b, true, false, true);
    assert!(duplicate.finish().is_none());
}

impl VolumeTab {
    pub(super) fn subtitle(&self) -> String {
        if self.read_only {
            format!("{} · {}", self.capacity, t!("Read-only"))
        } else {
            self.capacity.clone()
        }
    }

    pub(super) fn accessible_label(&self) -> String {
        let mut label = format!("{} {}", self.title, self.capacity);
        if self.read_only {
            label.push(' ');
            label.push_str(t!("Read-only"));
        }
        if self.preferred {
            label.push(' ');
            label.push_str(t!("Default install drive"));
        }
        label
    }

    pub(super) fn paint_device(&self, p: &Painter, center: Pos2, scale: f32, ink: Color32) {
        let at = |x, y| center + egui::vec2(x, y) * scale;
        match self.kind {
            StorageKind::MicroSd => {
                // Cut corner and three independent contacts.
                p.add(egui::Shape::convex_polygon(vec![at(-8.,-4.), at(-4.,-8.),
                    at(8.,-8.), at(8.,8.), at(-8.,8.)], ink, Stroke::NONE));
                for x in [-3., 0.5, 4.] {
                    p.rect_filled(Rect::from_min_max(at(x,-6.), at(x+2.,-2.)), 0., SpPalette::GREYNEUTRAL_2);
                }
            }
            StorageKind::InternalStorage => {
                p.add(egui::Shape::convex_polygon(vec![at(-8.,0.), at(-6.,-7.),
                    at(6.,-7.), at(8.,0.)], ink, Stroke::NONE));
                p.rect_filled(Rect::from_min_max(at(-8.,2.), at(8.,7.)), 0., ink);
                for x in [2., 5.] { p.circle_filled(at(x,4.5), scale, SpPalette::GREYNEUTRAL_2); }
            }
            StorageKind::ExternalUsb => {
                p.rect_stroke(Rect::from_min_max(at(-4.,-7.), at(4.,-1.)), 0.,
                    Stroke::new(1.5 * scale, ink), StrokeKind::Inside);
                p.rect_filled(Rect::from_min_max(at(-6.,-2.), at(6.,8.)), scale, ink);
            }
        }
    }

    pub(super) fn paint_preference(&self, p: &Painter, title: Rect, scale: f32) {
        if !self.preferred { return; }
        let center = pos2(title.right() + 11.0 * scale, title.center().y);
        let point = |i: usize| {
            let angle = i as f32 * std::f32::consts::PI / 5.;
            let radius = if i % 2 == 0 { 6.5 } else { 3.2 };
            center + egui::vec2(angle.sin(), -angle.cos()) * (radius * scale)
        };
        for i in (0..10).step_by(2) {
            p.add(egui::Shape::convex_polygon(vec![center, point(i+1), point(i+2), point(i+3)],
                Color32::from_rgb(255, 204, 51), Stroke::NONE));
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReadOnlyLibrarySelection {
    receipt: Instant,
    root: PathBuf,
    volume: Option<VolumeKey>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unavailable {
    NoUsableSnapshot,
    SnapshotChanged,
    RootMissing,
    DuplicateRoot,
}

impl ReadOnlyLibrarySelection {
    pub(crate) fn from_visible_row(receipt: Instant, authoritative_root: &Path) -> Self {
        Self {
            receipt,
            root: authoritative_root.to_owned(),
            volume: None,
        }
    }

    pub(super) fn from_volume(volume: &VolumeKey) -> Self {
        Self {
            receipt: volume.receipt,
            root: volume.root.clone(),
            volume: Some(volume.clone()),
        }
    }

    pub(super) fn volume(&self) -> Option<&VolumeKey> {
        self.volume.as_ref()
    }

    pub(super) fn row_key(&self) -> String {
        match &self.volume {
            Some(key) => format!("{}-{:x}", entry_key(&self.root), key.tab_id().value()),
            None => entry_key(&self.root),
        }
    }

    pub(super) fn row_id(&self) -> Id {
        Id::unique(("bp-set-row", STORAGE, self.row_key().as_str()))
    }

    pub(super) fn receipt(&self) -> Instant { self.receipt }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Host supplies Some(receipt) only for the same received and usable
    /// display snapshot. An in-flight/stale/invalidated cache supplies None.
    /// No fall back to the first row, fuzzy labels, paths under the same mount,
    /// a replacement receipt, or a newly inserted device at the same root.
    pub(crate) fn resolve<'a, T>(
        &self,
        usable_receipt: Option<Instant>,
        entries: &'a [T],
        library_root: impl for<'b> Fn(&'b T) -> &'b Path,
    ) -> Result<&'a T, Unavailable> {
        if self.root.as_os_str().is_empty()
            || self.root.components().any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Unavailable::RootMissing);
        }
        let receipt = usable_receipt.ok_or(Unavailable::NoUsableSnapshot)?;
        if receipt != self.receipt {
            return Err(Unavailable::SnapshotChanged);
        }
        let mut matches = entries
            .iter()
            .filter(|entry| library_root(entry) == self.root);
        let entry = matches.next().ok_or(Unavailable::RootMissing)?;
        if matches.next().is_some() {
            return Err(Unavailable::DuplicateRoot);
        }
        Ok(entry)
    }
}

use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{Align2, Color32, FontId, Galley, Id, Painter, Pos2, Rangef, Rect, Stroke, StrokeKind, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place};
use super::super::paint;
use super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::steam_ui::{primitives, settings_paint};
use super::super::system::hardware_info::StorageKind;
use super::{STORAGE, StorageEntry, storage_top_apps};

pub(super) fn entry_key(root: &Path) -> String {
    use std::fmt::Write;
    // Injective platform byte spelling; not display() or a filesystem lookup.
    let mut key = String::from("storage-details-");
    for byte in root.as_os_str().as_encoded_bytes() {
        let _ = write!(&mut key, "{byte:02x}");
    }
    key
}

pub(super) fn entry_id(root: &Path) -> Id {
    Id::unique(("bp-set-row", STORAGE, entry_key(root).as_str()))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StorageCopyRow {
    pub(super) volume: ReadOnlyLibrarySelection,
    pub(super) app_id: model::AppId,
    pub(super) install_dir: PathBuf,
}

impl StorageCopyRow {
    pub(super) fn row_key(&self) -> String {
        format!("{}-game-{}-{:x}", self.volume.row_key(), self.app_id,
            Id::unique(&self.install_dir).value())
    }

    pub(super) fn row_id(&self) -> Id {
        Id::unique(("bp-set-row", STORAGE, self.row_key().as_str()))
    }

    #[cfg(test)]
    pub(super) fn same_card(&self, current: &Self) -> bool {
        self.app_id == current.app_id && self.install_dir == current.install_dir
            && self.volume.volume().zip(current.volume.volume())
                .is_some_and(|(old, new)| old.same_instance(new))
    }
}

// First-scan readout is a separate presentation type, never a copy-action
// ticket. Its key can only identify this frame's pure Info card.
const FIRST_READOUT_PREFIX: &str = "storage-first-readout-";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StorageFirstCard {
    pub(super) volume: VolumeKey,
    pub(super) app_id: model::AppId,
    install_dir: PathBuf,
    pub(super) title: String,
    pub(super) total: String,
    pub(super) facts: Vec<StorageFact>,
}

impl StorageFirstCard {
    pub(super) fn row_key(&self) -> String {
        format!("{FIRST_READOUT_PREFIX}{:x}-{}-{:x}", self.volume.tab_id().value(),
            self.app_id, Id::unique(&self.install_dir).value())
    }

    pub(super) fn row_id(&self) -> Id {
        Id::unique(("bp-set-row", STORAGE, self.row_key().as_str()))
    }

    pub(super) fn observe_played(&mut self, date: Option<u64>) {
        if let Some(date) = date.filter(|date| *date > 0) {
            self.facts.push(StorageFact::Played(ui::date(date)));
        }
    }
}

pub(super) fn first_readout_key(value: &str) -> bool {
    value.starts_with(FIRST_READOUT_PREFIX)
}

// Focus-only projection of the actual root rows. A same-card relation is
// only a navigation hint; the pure preview readout never creates an Act,
// and a mature action ID still has to verify its exact current scan.
#[derive(Clone, Debug, Eq, PartialEq)]
struct StorageFocusCopy {
    row: Id,
    volume: VolumeKey,
    app_id: model::AppId,
    install_dir: PathBuf,
}

impl StorageFocusCopy {
    fn same_card(&self, next: &Self) -> bool {
        self.volume.same_instance(&next.volume) && self.app_id == next.app_id
            && self.install_dir == next.install_dir
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StorageRootFocusRows {
    pub(super) selected: Option<VolumeKey>,
    tabs: Vec<VolumeKey>,
    copies: Vec<StorageFocusCopy>,
    ids: Vec<Id>,
    layout: Vec<Id>,
    has_bar: bool,
    recorded_back: Option<Id>,
    details_row: Option<Id>,
    media_rows: Vec<(StorageMediaAction, Id)>,
}
impl StorageRootFocusRows {
    pub(super) fn from_rows(rows: &[super::Row]) -> Self {
        use super::{Act,Row};
        let mut out=Self::default();
        out.recorded_back = super::downloads::recorded_rank_back_id(rows);
        for row in rows {
            if let Row::StorageTabs{tabs,selected}=row {
                if out.selected.is_some() || !out.tabs.is_empty() {
                    // Multiple tab projections are ambiguous, not an ordinal choice.
                    return Self::default();
                }
                out.tabs=tabs.iter().map(|tab|tab.key.clone()).collect();
                if out.tabs.iter().filter(|k|*k==selected).count()==1 {
                    out.selected=Some(selected.clone());
                }
            }
        }
        let selected_row = out.selected.as_ref().map(ReadOnlyLibrarySelection::from_volume);
        for row in rows {
            // Anonymous geometry witness only; not a storage action identity.
            let geometry = match row {
                Row::StorageTabs { tabs, selected } => Id::unique(("tabs", selected,
                    tabs.iter().map(|t| (t.key.tab_id(), &t.title, &t.capacity,
                        t.preferred, t.read_only, std::mem::discriminant(&t.kind))).collect::<Vec<_>>())),
                Row::StorageBar { label, detail, segments } => Id::unique(("bar", label, detail,
                    segments.iter().map(|(fraction, color)| (fraction.to_bits(), color.to_array()))
                        .collect::<Vec<_>>())),
                Row::Info { label, value } => Id::unique(("info", label, value)),
                Row::Button { key, icon, label, danger, checked, .. } =>
                    Id::unique(("button", key, icon, label, danger, checked)),
                Row::Choice { key, label, note, value, at_start, at_end, slider_fraction, .. } =>
                    Id::unique(("choice", key, label, note, value, at_start, at_end,
                        slider_fraction.map(f32::to_bits))),
                Row::Toggle { key, label, note, on, enabled, .. } =>
                    Id::unique(("toggle", key, label, note, on, enabled)),
                _ => Id::unique("other"),
            };
            out.layout.push(geometry);
            match row {
                Row::StorageTabs{tabs,..} => out.ids.extend(tabs.iter().map(|tab|tab.key.tab_id())),
                Row::StorageBar{..} => out.has_bar = true,
                Row::Button{key,act:Act::InspectStorageCopy(copy),..} => {
                    let id=Id::unique(("bp-set-row",STORAGE,key.as_str()));
                    if copy.row_id()==id && out.selected.is_some() && copy.volume.volume()==out.selected.as_ref() {
                        let volume = copy.volume.volume().expect("matched volume");
                        out.copies.push(StorageFocusCopy { row: id, volume: volume.clone(),
                            app_id: copy.app_id, install_dir: copy.install_dir.clone() });
                        out.ids.push(id);
                    }
                }
                Row::Button{key,..}|Row::Choice{key,..}|Row::Toggle{key,..} => {
                    let id = Id::unique(("bp-set-row", STORAGE, key.as_str()));
                    out.ids.push(id);
                    if let Some(selection) = selected_row.as_ref() {
                        if id == selection.row_id() {
                            out.details_row = Some(id);
                        } else {
                            for action in [
                                StorageMediaAction::Screenshots,
                                StorageMediaAction::Recordings,
                                StorageMediaAction::Background,
                                StorageMediaAction::RecordingSettings,
                            ] {
                                if id == action.root_id(selection) {
                                    out.media_rows.push((action, id));
                                    break;
                                }
                            }
                        }
                    }
                }
                _=>(),
            }
        }
        out
    }

    pub(super) fn with_first_readouts(mut self, rows: &[super::Row],
        cards: &std::collections::BTreeMap<String, StorageFirstCard>) -> Self
    {
        for row in rows {
            let super::Row::Info { label, value } = row else { continue };
            let Some(card) = cards.get(value).filter(|card| card.title == *label
                && card.row_key() == *value && self.selected.as_ref() == Some(&card.volume))
                else { continue };
            let id = card.row_id();
            self.ids.push(id);
            self.layout.push(Id::unique(("first", id, &card.title, &card.total, &card.facts)));
            self.copies.push(StorageFocusCopy { row: id, volume: card.volume.clone(),
                app_id: card.app_id, install_dir: card.install_dir.clone() });
        }
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn with_current_layout(mut self, cards: &std::collections::HashMap<Id, StorageCopyCard>,
        clip: Rect, x: f32, width: f32, rows_top: f32, scale: f32, control_scale: f32,
        text_pct: u8, header_scrolls: bool, ppp: f32) -> Self
    {
        self.layout.push(Id::unique(("view", [clip.left().to_bits(), clip.top().to_bits(),
            clip.right().to_bits(), clip.bottom().to_bits(), x.to_bits(), width.to_bits(),
            rows_top.to_bits(), scale.to_bits(), control_scale.to_bits(), ppp.to_bits()],
            text_pct, header_scrolls)));
        for copy in &self.copies {
            let current = cards.get(&copy.row).filter(|card| card.copy.row_id() == copy.row
                && card.copy.volume.volume() == Some(&copy.volume)
                && card.copy.app_id == copy.app_id && card.copy.install_dir == copy.install_dir);
            self.layout.push(Id::unique(("mature", copy.row,
                current.map(|card| (&card.title, &card.total, &card.facts)))));
        }
        self
    }

    pub(super) fn contains(&self,id:Id)->bool {
        self.ids.iter().filter(|&&seen|seen==id).count()==1
    }
    pub(super) fn selected_tab(&self)->Option<Id> {
        self.selected.as_ref().map(VolumeKey::tab_id).filter(|id|self.contains(*id))
    }
    pub(super) fn same_selected_mount(&self, old:&Self)->bool {
        self.selected.as_ref().zip(old.selected.as_ref()).is_some_and(|(a,b)|a.same_instance(b))
    }
    fn other_info(&self) -> Option<Id> {
        self.has_bar.then(|| self.selected.as_ref().map(root_other_info_id)).flatten()
    }
    fn media_action(&self, id: Id) -> Option<StorageMediaAction> {
        if !self.contains(id) { return None; }
        let mut matches = self.media_rows.iter().filter(|(_, row)| *row == id);
        matches.next().filter(|_| matches.next().is_none()).map(|(action, _)| *action)
    }
    fn media_row(&self, action: StorageMediaAction) -> Option<Id> {
        let mut matches = self.media_rows.iter().filter(|(kind, _)| *kind == action);
        matches.next().filter(|_| matches.next().is_none())
            .map(|(_, id)| *id)
            .filter(|id| self.contains(*id))
    }
    pub(super) fn focus_after_change(&self, old:Option<&Self>, requested:Option<Id>)->Option<Id> {
        // A rank has no selected mount. Only a unique, still-present disclosure
        // from the same adjacent visit may survive a new receipt or reordering.
        if let Some(back) = self.recorded_back.filter(|id| self.contains(*id)) {
            let id = requested?;
            if id == back { return Some(back); }
            let prior = old.filter(|p| p.recorded_back == Some(back) && p.contains(id))?;
            if !prior.contains(back) { return None; }
            return Some(if self.contains(id) { id } else { back });
        }
        // A volume explicitly selected on the preceding frame is already the
        // exact current tab. Preserve it, not the previous volume's copy.
        if requested.is_some() && requested==self.selected_tab() {return requested;}
        if let Some(old)=old {
            if let Some(id)=requested {
                // A preferred volume can become visible only in the full scan.
                // If focus followed the old selected tab, take it to the new
                // selection, not the same now-inactive fallback at a new receipt.
                if old.selected_tab() == Some(id) && !self.same_selected_mount(old) {
                    return self.selected_tab();
                }
                let mut old_tabs=old.tabs.iter().filter(|v|v.tab_id()==id);
                if let Some(volume)=old_tabs.next().filter(|_|old_tabs.next().is_none()) {
                    let mut tabs=self.tabs.iter().filter(|v|v.same_instance(volume));
                    if let Some(tab)=tabs.next().filter(|_|tabs.next().is_none()) {
                        return Some(tab.tab_id()).filter(|id|self.contains(*id)).or_else(||self.selected_tab());
                    }
                }
                if self.same_selected_mount(old) {
                    if old.other_info() == Some(id) {
                        return self.other_info().or_else(|| self.selected_tab());
                    }
                    if old.details_row == Some(id) && old.contains(id) {
                        return self.details_row.filter(|id| self.contains(*id)).or_else(|| self.selected_tab());
                    }
                    if let Some(action) = old.media_action(id) {
                        return self.media_row(action).or_else(|| self.selected_tab());
                    }
                    let mut copies=old.copies.iter().filter(|copy|copy.row==id);
                    if let Some(copy)=copies.next().filter(|_|copies.next().is_none()) {
                        let mut current=self.copies.iter().filter(|next|copy.same_card(next));
                        if let Some(next)=current.next().filter(|_|current.next().is_none()) {
                            return Some(next.row).filter(|id|self.contains(*id)).or_else(||self.selected_tab());
                        }
                        return self.selected_tab();
                    }
                    if old.contains(id)&&self.contains(id) {return Some(id);}
                }
            }
        }
        self.selected_tab()
    }
    // A bookmark is position within the projected game cards, not an
    // action index among capacity, sort, eject, refresh or other controls.
    pub(super) fn copy_rank(&self, id: Id) -> Option<usize> {
        if !self.contains(id) { return None; }
        self.copies.iter().position(|copy| copy.row == id)
    }

    // This only chooses focus from the new projection. In particular, a
    // match by game after a move/remount is not a match for the old copy.
    pub(super) fn copy_return_focus(&self, old: &StorageCopyRow, rank: Option<usize>) -> Option<Id> {
        // Uniqueness is about the *whole* projection (including non-copy
        // controls), not just the candidates in one of the three scans.
        let mut counts = std::collections::HashMap::with_capacity(self.ids.len());
        for &id in &self.ids {
            #[cfg(test)]
            copy_return_work(true);
            let count = counts.entry(id).or_insert(0u8);
            *count = (*count + 1).min(2);
        }
        let unique = |id| {
            #[cfg(test)]
            copy_return_work(false);
            counts.get(&id) == Some(&1)
        };
        let mut exact = self.copies.iter().filter(|copy|
            copy.app_id == old.app_id && copy.install_dir == old.install_dir
                && old.volume.volume().is_some_and(|volume| volume.same_instance(&copy.volume))
                && unique(copy.row));
        if let Some(copy) = exact.next().filter(|_| exact.next().is_none()) {
            return Some(copy.row);
        }

        let mut game = self.copies.iter().filter(|copy| copy.app_id == old.app_id && unique(copy.row));
        if let Some(copy) = game.next().filter(|_| game.next().is_none()) {
            // Only another library root can be the navigation hint for a
            // moved game. At the old root, a different mount or install
            // directory is not the old copy, even if AppID is unique.
            if old.volume.volume().is_some_and(|volume| volume.root != copy.volume.root) {
                return Some(copy.row);
            }
        }

        rank.and_then(|rank| self.copies.iter().enumerate()
            // If the same AppID is ambiguous, do not pick whichever copy
            // happens to sort first. Choose a different visible neighbor.
            .filter(|(_, copy)| copy.app_id != old.app_id && unique(copy.row))
            .min_by_key(|(index, _)| (index.abs_diff(rank), *index < rank))
            .map(|(_, copy)| copy.row))
            .or_else(|| self.selected.as_ref().map(VolumeKey::tab_id).filter(|&id| unique(id)))
    }

    pub(super) fn rendered_focus(&self,current:Option<Id>,rendered:&[Id])->Option<Id> {
        current.filter(|id| (self.contains(*id) || self.other_info() == Some(*id)) && rendered.contains(id))
            .or_else(||self.selected_tab().filter(|id|rendered.contains(id)))
    }
}

#[cfg(test)]
thread_local! {
    static COPY_RETURN_WORK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}
#[cfg(test)]
fn copy_return_work(read: bool) {
    COPY_RETURN_WORK.with(|work| {
        let (reads, lookups) = work.get();
        work.set(if read { (reads + 1, lookups) } else { (reads, lookups + 1) });
    });
}
#[cfg(test)]
pub(super) fn take_copy_return_work() -> (usize, usize) {
    COPY_RETURN_WORK.with(|work| work.replace((0, 0)))
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(super) struct StorageRootFocusScope {
    pub(super) visit:u64, pub(super) opened:u64, pub(super) owner:Option<model::SteamId>,
    pub(super) login:u64, pub(super) connection:Option<u64>, pub(super) viewport:egui::ViewportId,
}
#[derive(Clone,Debug)]
pub(super) struct StorageRootFocusVisit {
    pub(super) frame:u64, pub(super) scope:StorageRootFocusScope, pub(super) rows:StorageRootFocusRows,
    blocked_frame:Option<u64>, held_pointer:bool, scroll_bits:u32,
}
impl StorageRootFocusVisit {
    pub(super) fn key(ctx: &egui::Context) -> Id {
        Id::unique(("w50-storage-root-focus-visit", ctx.viewport_id()))
    }
    #[cfg(test)]
    pub(super) fn advance(prior:Option<&Self>, frame:u64,scope:StorageRootFocusScope,
        rows:StorageRootFocusRows, primary_down:bool, primary_edge:bool)->(Self,bool,bool) {
        Self::advance_at_scroll(prior, frame, scope, rows, 0.0, primary_down, primary_edge)
    }
    pub(super) fn advance_at_scroll(prior:Option<&Self>, frame:u64,scope:StorageRootFocusScope,
        rows:StorageRootFocusRows, scroll:f32, primary_down:bool, primary_edge:bool)->(Self,bool,bool) {
        let adjacent=prior.filter(|p|p.scope==scope && frame>=p.frame && frame<=p.frame.saturating_add(1));
        let changed=adjacent.is_none_or(|p|p.rows!=rows);
        let scroll_bits=scroll.to_bits();
        let pointer_motion = (primary_down || primary_edge)
            && adjacent.is_some_and(|p| p.scroll_bits != scroll_bits);
        let mut held=prior.is_some_and(|p|p.held_pointer)
            ||((changed||pointer_motion)&&(primary_down||primary_edge));
        let blocked=changed||pointer_motion||prior.is_some_and(|p|p.blocked_frame==Some(frame))
            ||(held&&(primary_down||primary_edge));
        if !primary_down&&!primary_edge{held=false;}
        (Self{frame,scope,rows,blocked_frame:blocked.then_some(frame),held_pointer:held,scroll_bits},blocked,changed)
    }
    pub(super) fn prior_rows(&self,scope:StorageRootFocusScope,frame:u64)->Option<&StorageRootFocusRows>{
        (self.scope==scope && scope.owner.is_some() && scope.login!=0
            && frame>=self.frame && frame<=self.frame.saturating_add(1)).then_some(&self.rows)
    }
}

pub(super) fn back_id() -> Id {
    Id::unique(("bp-storage-details", "back"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CachedCopy {
    pub app_id: model::AppId,
    pub name: String,
    pub base_bytes: u64,
    pub install_dir: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum DetailGameKind {
    InstalledGame,
    SteamToolOrRuntime,
}

impl DetailGameKind {
    fn label(self) -> &'static str {
        match self {
            Self::InstalledGame => t!("Installed game"),
            Self::SteamToolOrRuntime => t!("Steam tool/runtime"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(super) struct GameLine {
    pub app_id: model::AppId,
    pub name: String,
    // Presentation only: preserve recorded totals above the legacy u64 formatter.
    pub bytes: u128,
    pub kind: Option<DetailGameKind>,
}

impl GameLine {
    fn detail_value(&self) -> String {
        let size = storage_top_apps::recorded_bytes_label(self.bytes);
        match self.kind {
            Some(kind) => format!("{} · {size}", kind.label()),
            None => size,
        }
    }
}

/// The label compares the final localized title and exact bytes, never rounded
/// capacity or the input order. Only separately identified rows collide.
fn retain_colliding_game_kinds(games: &mut [GameLine]) {
    if !games.iter().any(|game| game.kind.is_some()) {
        return;
    }
    let mut seen = std::collections::HashMap::new();
    for game in games.iter() {
        seen.entry((game.name.as_str(), game.bytes))
            .and_modify(|(id, collision): &mut (model::AppId, bool)| {
                *collision |= *id != game.app_id;
            })
            .or_insert((game.app_id, false));
    }
    let collisions: Vec<_> = games.iter().map(|game|
        seen[&(game.name.as_str(), game.bytes)].1
    ).collect();
    for (game, collision) in games.iter_mut().zip(collisions) {
        if !collision {
            game.kind = None;
        }
    }
}

pub(super) struct DetailView {
    pub library: String,
    pub summary: String,
    pub games: Vec<GameLine>,
}

/// Presentation of one already-received exact copy. It cannot confer a
/// Manage/Move/Uninstall permission; the original StorageCopyRow still does.
#[derive(Clone, Debug)]
pub(super) struct StorageCopyCard {
    pub copy: StorageCopyRow,
    pub title: String,
    pub total: String,
    pub(super) facts: Vec<StorageFact>,
}

// Reuse the measured legend's units and precision for MB+ list amounts.
// The compact list drops insignificant fractional zeros (e.g. 2 GB).
// Keep the existing byte/KB and oversized lower-bound conventions.
fn list_amount(bytes: u128) -> String {
    let Ok(n) = u64::try_from(bytes) else { return storage_top_apps::recorded_bytes_label(bytes); };
    let Some((factor, unit)) = storage_amount_unit(n) else { return ui::bytes(n); };
    if factor == 1024 {
        return format!("{} {unit}", fixed_storage_amount(n, factor, 10));
    }
    let digits = fixed_storage_amount(n, factor, 100);
    format!("{} {unit}", digits.trim_end_matches('0').trim_end_matches(storage_decimal_separator()))
}

/// Share only this projection's exact copy catalog. Never persist an index in egui or
/// carry it into another receipt, mount, account or redraw.
pub(super) struct CopyProjection<'a> {
    pub(super) entry: &'a StorageEntry,
    copies: std::cell::OnceCell<std::collections::BTreeMap<model::AppId, &'a CachedCopy>>,
    #[cfg(test)]
    builds: std::cell::Cell<usize>,
    #[cfg(test)]
    lookups: std::cell::Cell<usize>,
}

impl<'a> CopyProjection<'a> {
    pub(super) fn new(entry: &'a StorageEntry) -> Self {
        Self { entry, copies: Default::default(),
            #[cfg(test)] builds: Default::default(),
            #[cfg(test)] lookups: Default::default() }
    }

    pub(super) fn get(&self, id: model::AppId) -> Option<&'a CachedCopy> {
        #[cfg(test)]
        self.lookups.set(self.lookups.get() + 1);
        self.copies.get_or_init(|| {
            #[cfg(test)]
            self.builds.set(self.builds.get() + 1);
            storage_top_apps::copy_by_app(self.entry)
        }).get(&id).copied()
    }
}

#[cfg(test)]
fn storage_copy_card(entry: &StorageEntry, copy: &StorageCopyRow,
    last_played: Option<u64>) -> Option<StorageCopyCard>
{
    indexed_storage_card(&CopyProjection::new(entry), copy, last_played)
}

pub(super) fn indexed_storage_card(projection: &CopyProjection<'_>, copy: &StorageCopyRow,
    last_played: Option<u64>) -> Option<StorageCopyCard>
{
    let entry = projection.entry;
    if copy.volume.root() != entry.path || copy.volume.volume().is_none() || !entry_is_observed(entry) {
        return None;
    }
    let cached = projection.get(copy.app_id).filter(|c| c.install_dir == copy.install_dir)?;
    let auxiliary = entry.per_game.get(&copy.app_id).filter(|a| a.app_id == copy.app_id);
    let mut facts = Vec::new();
    if let Some(a) = auxiliary {
        if a.shader_cache_bytes > 0 { facts.push(StorageFact::Shader(list_amount(u128::from(a.shader_cache_bytes)))); }
        if a.compatdata_bytes > 0 { facts.push(StorageFact::Compat(list_amount(u128::from(a.compatdata_bytes)))); }
        if a.workshop_bytes > 0 { facts.push(StorageFact::Workshop(list_amount(u128::from(a.workshop_bytes)))); }
    }
    if let Some(date) = last_played.filter(|&date| date > 0) {
        facts.push(StorageFact::Played(ui::date(date)));
    }
    // A missing auxiliary observation cannot certify an exact measured total.
    // Never substitute DLC, game/media or another volume for these categories.
    let bytes = auxiliary.map_or(u128::from(cached.base_bytes), |a|
        u128::from(cached.base_bytes) + u128::from(a.shader_cache_bytes)
            + u128::from(a.compatdata_bytes) + u128::from(a.workshop_bytes));
    let recorded = list_amount(bytes);
    let total = if auxiliary.is_none() { format!("≥ {recorded}") } else { recorded };
    Some(StorageCopyCard { copy: copy.clone(), title: cached.name.clone(),
        total, facts })
}

// No DLC/download amount is supplied by this inventory. Keep each real
// category distinct in both the glyph and the accessible description.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(super) enum StorageFact {
    Status(String),
    Shader(String),
    Compat(String),
    Workshop(String),
    Played(String),
}

impl StorageFact {
    fn parts(&self) -> (&str, &str) {
        match self {
            Self::Status(v) => ("", v),
            Self::Shader(v) => (t!("Shader cache"), v),
            Self::Compat(v) => (t!("Compatdata"), v),
            Self::Workshop(v) => (t!("Workshop"), v),
            Self::Played(v) => (t!("Last played"), v),
        }
    }

    fn icon(&self, p: &Painter, r: Rect, ink: Color32) {
        let at = |x: f32, y: f32| r.min + egui::vec2(x, y) * (r.width() / 16.0);
        let stroke = Stroke::new(r.width() * 0.11, ink);
        let line = |a, b| { p.line_segment([a, b], stroke); };
        match self {
            Self::Status(_) => (),
            Self::Played(_) => {
                p.circle_stroke(r.center(), r.width() * 0.36, stroke);
                line(at(8., 4.), at(8., 8.));
                line(at(8., 8.), at(11., 11.));
            }
            Self::Shader(_) => {
                p.circle_stroke(r.center(), r.width() * 0.36, stroke);
                p.add(egui::Shape::convex_polygon(
                    vec![at(3., 11.), at(12., 3.),
                         at(14., 8.), at(12., 12.), at(8., 14.)], ink, Stroke::NONE));
            }
            Self::Compat(_) => {
                for y in [4., 8., 12.] {
                    line(at(2., y - 2.), at(8., y + 1.));
                    line(at(8., y + 1.), at(14., y - 2.));
                }
            }
            Self::Workshop(_) => {
                line(at(2., 5.), at(8., 2.));
                line(at(8., 2.), at(14., 5.));
                for x in [2., 8., 14.] {
                    let y = if x == 8. { 8. } else { 5. };
                    line(at(x, y), at(x, y + 6.));
                }
                for y in [5., 11.] {
                    line(at(2., y), at(8., y + 3.));
                    line(at(8., y + 3.), at(14., y));
                }
            }
        }
    }
}

pub(super) fn storage_facts_label(facts: &[StorageFact]) -> String {
    facts.iter().map(|fact| {
        let (label, value) = fact.parts();
        if label.is_empty() { value.to_owned() } else { format!("{label} {value}") }
    }).collect::<Vec<_>>().join(" · ")
}

struct FactItem {
    fact: StorageFact,
    text: Arc<Galley>,
    origin: egui::Vec2,
    icon: f32,
    indent: f32,
}

struct FactLine {
    items: Vec<FactItem>,
    size: egui::Vec2,
}

impl FactLine {
    fn size(&self) -> egui::Vec2 { self.size }

    fn measure(p: &Painter, facts: &[StorageFact], font: FontId, width: f32, scale: f32) -> Option<Self> {
        if facts.is_empty() { return None; }
        // Official storage rows: 16px SVG, 4px to value, 16px between groups.
        // Move a whole group to a new line before wrapping its own value.
        let mut items = Vec::with_capacity(facts.len());
        let mut size = egui::Vec2::ZERO;
        let mut cursor = egui::Vec2::ZERO;
        for fact in facts {
            let icon = if matches!(fact, StorageFact::Status(_)) { 0.0 } else { 16.0 * scale };
            let indent = icon * 1.25;
            let text = storage_text_galley(p, fact.parts().1, font.clone(), (width - indent).max(1.0));
            let item_w = indent + text.size().x;
            if cursor.x > 0.0 && cursor.x + item_w > width {
                cursor = egui::vec2(0.0, size.y + 3.0 * scale);
            }
            size.x = size.x.max(cursor.x + item_w);
            size.y = size.y.max(cursor.y + icon.max(text.size().y));
            items.push(FactItem { fact: fact.clone(), text, origin: cursor, icon, indent });
            cursor.x += item_w + 16.0 * scale;
        }
        Some(Self { items, size })
    }

    fn paint(&self, p: &Painter, origin: Pos2, strong: bool) {
        let text = if strong { Color32::WHITE } else { Color32::from_rgb(139, 146, 154) };
        let icon = if strong { Color32::WHITE } else { Color32::from_rgb(184, 188, 191) };
        for item in &self.items {
            let start = origin + item.origin;
            let center = start.y + 0.5 * item.icon.max(item.text.size().y);
            if item.icon > 0.0 {
                item.fact.icon(p, Rect::from_min_size(pos2(start.x, center - item.icon * 0.5),
                    egui::Vec2::splat(item.icon)), icon);
            }
            p.galley(pos2(start.x + item.indent, center - item.text.size().y * 0.5), item.text.clone(), text);
        }
    }
}

/// Measure the real title and metadata before registering the one semantic
/// row. Ordinary layout has the reference landscape header and trailing total;
/// compact/large-text mode lets the total wrap below, never covering the name.
pub(super) struct StorageCopyLayout {
    pub height: f32,
    art_size: egui::Vec2,
    art_pad: f32,
    text_x: f32,
    pad: f32,
    title: Arc<Galley>,
    details: Option<FactLine>,
    total: Arc<Galley>,
    inline: bool,
    gap: f32,
}

impl StorageCopyLayout {
    pub(super) fn new(p: &Painter, width: f32, scale: f32, title: &str,
        facts: &[StorageFact], total: &str, label_font: FontId, value_font: FontId) -> Self
    {
        Self::measure(p, width, scale, title, facts, total, label_font, value_font, true)
    }

    pub(super) fn for_viewport(p: &Painter, width: f32, scale: f32, title: &str,
        facts: &[StorageFact], total: &str, label_font: FontId, value_font: FontId,
        viewport_height: f32,
    ) -> (Self, Option<Self>) {
        let full = Self::new(p, width, scale, title, facts, total, label_font.clone(), value_font.clone());
        let budget = viewport_height.floor();
        if !budget.is_finite() || full.height <= budget {
            return (full, None);
        }

        // The action still requires its whole hit rectangle. The complete,
        // passive text is underneath in the same scroll surface and never
        // registers a control or supplies a copy receipt.
        let budget = budget.max(paint::MIN_HIT_TARGET_PX);
        let reader = Self::measure(p, width, scale, title, facts, total,
            label_font.clone(), value_font, false);
        let mut card = full;
        card.details = None;
        let mut job = card.title.job.as_ref().clone();
        job.wrap.overflow_character = Some('…');
        for rows in [2, 1] {
            job.wrap.max_rows = rows;
            card.title = p.layout_job(job.clone());
            if card.text_height() + 6.0 * scale <= budget {
                break;
            }
        }
        if card.text_height() + 6.0 * scale > budget {
            // The reader still has the amount when it cannot fit alongside
            // the one operable line in an exceptionally short pane.
            card.total = p.layout_no_wrap(String::new(), label_font, Color32::PLACEHOLDER);
            card.inline = true;
            job.wrap.max_width = (width - card.text_x - card.pad).max(1.0);
            card.title = p.layout_job(job);
        }
        let art_limit = (budget - 6.0 * scale).max(0.0);
        if card.art_size.y > art_limit {
            card.art_size *= art_limit / card.art_size.y;
        }
        card.height = card.row_height(scale).min(budget);
        (card, Some(reader))
    }

    fn measure(p: &Painter, width: f32, scale: f32, title: &str,
        facts: &[StorageFact], total: &str, label_font: FontId, value_font: FontId,
        artwork: bool,
    ) -> Self {
        // settings.storage.default #122-132: artwork starts 8 CSS px
        // inside the row, but the right-aligned amount ends 16 px in.
        let art_pad = (8.0 * scale).min(width * 0.06);
        let pad = (16.0 * scale).min(width * 0.06);
        let inner = (width - art_pad - pad).max(1.0);
        let art_w = if artwork { (98.0 * scale).min(inner * 0.28) } else { 0.0 };
        let art_size = egui::vec2(art_w, art_w * 46.0/98.0);
        let gap = if artwork { (16.0 * scale).min(inner * 0.06) } else { 0.0 };
        let text_x = art_pad + art_w + gap;
        let available = (width - text_x - pad).max(1.0);
        // Keep the supplied text scale and fall back to the caller's font
        // in contexts without the Steam weight families.
        let (label_font, value_font) = p.ctx().fonts(|fonts| {
            let family = |font: FontId, fallback| {
                if fonts.definitions().families.get(&font.family).is_some_and(|faces| !faces.is_empty()) {
                    font
                } else { fallback }
            };
            (family(w::font_medium(label_font.size), label_font),
             family(w::font_bold(value_font.size), value_font))
        });
        let natural_total = p.layout_no_wrap(total.to_owned(), value_font.clone(), Color32::PLACEHOLDER);
        // Passive reading has a linear order: the exact amount comes
        // after the whole title and its metadata, not beside its midpoint.
        let inline = artwork && natural_total.size().x + gap + 80.0 * scale <= available;
        let title_width = if inline { (available-natural_total.size().x-gap).max(1.0) } else { available };
        // A localized title or install path can have no ordinary word
        // boundary. Use the same measured full-wrap primitive as the
        // capacity labels, rather than painting through the amount column.
        let title = storage_text_galley(p, title, label_font, title_width);
        let details = FactLine::measure(p, facts, value_font.clone(), title_width, scale);
        let total = if inline { natural_total } else {
            storage_text_galley(p, total, value_font, available)
        };
        let line_gap = 4.0 * scale;
        let mut layout = Self { height: 0.0, art_size, art_pad, text_x, pad, title, details, total,
            inline, gap: line_gap };
        layout.height = layout.row_height(scale);
        layout
    }

    fn text_height(&self) -> f32 {
        let detail_h = self.details.as_ref().map_or(0.0, |g| g.size().y + self.gap);
        let title_block = self.title.size().y + detail_h;
        if self.inline { title_block.max(self.total.size().y) }
        else { title_block + self.gap + self.total.size().y }
    }

    fn row_height(&self, scale: f32) -> f32 {
        (self.text_height().max(self.art_size.y) + 6.0 * scale)
            .max(52.0 * scale).max(paint::MIN_HIT_TARGET_PX)
    }

    pub(super) fn art_rect(&self, row: Rect) -> Rect {
        Rect::from_min_size(pos2(row.left()+self.art_pad, row.center().y-self.art_size.y*0.5), self.art_size)
    }

    fn text_rects(&self, row: Rect) -> (Rect, Option<Rect>, Rect) {
        let detail_h = self.details.as_ref().map_or(0.0, |g| g.size().y + self.gap);
        let text_h = self.title.size().y + detail_h;
        let block_h = if self.inline { text_h } else { text_h + self.gap + self.total.size().y };
        let top = row.center().y - block_h * 0.5;
        let x = row.left()+self.text_x;
        let title = Rect::from_min_size(pos2(x,top), self.title.size());
        let details = self.details.as_ref().map(|g| Rect::from_min_size(
            pos2(x,title.bottom()+self.gap), g.size()));
        let total_y = if self.inline { row.center().y - self.total.size().y * 0.5 }
            else { details.as_ref().map_or(title.bottom(), Rect::bottom) + self.gap };
        let total = Rect::from_min_size(pos2(row.right()-self.pad-self.total.size().x,total_y), self.total.size());
        (title, details, total)
    }

    pub(super) fn paint_text(&self, p: &Painter, row: Rect, focused: bool) {
        let p = p.with_clip_rect(p.clip_rect().intersect(row));
        let ink = SpPalette::HIGH_EMPHASIS;
        let (title, details, total) = self.text_rects(row);
        p.galley(title.min, self.title.clone(), ink);
        if let Some((rect,g)) = details.zip(self.details.as_ref()) {
            g.paint(&p, rect.min, focused);
        }
        p.galley(total.min, self.total.clone(), ink);
        if !self.total.job.text.trim().is_empty() {
            let visible = self.total.mesh_bounds.translate(total.min.to_vec2()).intersect(p.clip_rect());
            crate::shell::protect_visible_storage_capacity(p.ctx(), visible);
        }
    }
}

pub(super) struct BodyResult {
    pub next_y: f32,
    pub back: bool,
    pub manage: bool,
    pub media: Option<StorageMediaAction>,
}

/// Media quantities are independently received, not subtracted from "Other"
/// or added to physical capacity. Unknown and a measured empty directory differ.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum StorageMediaAction {
    Screenshots, Recordings, Background, RecordingSettings,
}

impl StorageMediaAction {
    pub(super) const BROWSE: [Self; 3] = [Self::Screenshots, Self::Recordings, Self::Background];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Screenshots => t!("Screenshots"),
            Self::Recordings => t!("Recordings"),
            Self::Background => t!("Background recording"),
            Self::RecordingSettings => t!("Game Recording"),
        }
    }

    pub(super) fn row_key(self, selected: &ReadOnlyLibrarySelection) -> String {
        let suffix = match self {
            Self::Screenshots => "screenshots",
            Self::Recordings => "recordings",
            Self::Background => "background",
            Self::RecordingSettings => "recording-settings",
        };
        format!("{}-storage-media-{suffix}", selected.row_key())
    }

    pub(super) fn root_id(self, selected: &ReadOnlyLibrarySelection) -> Id {
        Id::unique(("bp-set-row", STORAGE, self.row_key(selected).as_str()))
    }

    pub(super) fn detail_id(self, selected: &ReadOnlyLibrarySelection) -> Id {
        Id::unique(("bp-storage-media-detail", self.row_key(selected)))
    }
}

#[derive(Clone, Debug)]
pub(super) struct StorageMediaRow {
    pub(super) action: StorageMediaAction,
    pub(super) measured: Option<(u64, u64)>,
    pub(super) reason: &'static str,
    pub(super) enabled: bool,
}

impl StorageMediaRow {
    fn rank_bytes(&self) -> Option<u128> {
        // Even a known zero under a disabled/missing directory is a status row.
        if !self.enabled || self.action == StorageMediaAction::RecordingSettings { return None; }
        self.measured.map(|(_, bytes)| u128::from(bytes))
    }

    pub(super) fn value(&self) -> String {
        if !self.enabled { return self.reason.to_owned(); }
        self.measured.map_or_else(|| self.reason.to_owned(), |(count, bytes)| {
            // Choose exactly the same promoted unit as game rows and the legend,
            // but keep the media row's one localized decimal, including zeroes.
            let amount = storage_amount_unit(bytes).map_or_else(|| ui::bytes(bytes), |(factor, unit)| {
                let tenths = rounded_storage_amount(bytes, factor, 10);
                format!("{} {unit}", ui::decimal_one(tenths as f64 / 10.0))
            });
            format!("{count} · {amount}")
        })
    }
}

pub(super) fn storage_media_row(
    action: StorageMediaAction, quantities: &[(StorageMediaAction, u64, u64)],
    available: bool, reason: &'static str,
) -> StorageMediaRow {
    let mut matches = quantities.iter().filter(|(kind, _, _)| *kind == action);
    let measured = available.then(|| matches.next().filter(|_| matches.next().is_none())
        .map(|&(_, count, bytes)| (count, bytes))).flatten();
    StorageMediaRow {
        action,
        measured,
        reason,
        enabled: available && (measured.is_some() || action == StorageMediaAction::RecordingSettings),
    }
}

/// A root-page receipt, not an index into a sorted list or stale cache.
#[derive(Clone, Copy)]
pub(super) enum VolumeSnapshot<'a> {
    Scanning,
    Expired,
    Unavailable,
    RootMissing,
    Duplicate,
    Ready { receipt: Instant, entries: &'a [StorageEntry] },
    Accounted {
        receipt: Instant, entries: &'a [StorageEntry], usage: VolumeStorageUsage,
        app_usage_complete: bool,
        runtimes: &'a [local::StorageRuntimeEntry],
    },
}

use local::storage_breakdown::{VolumeCapacity, VolumeMediaState, VolumeStorageUsage};

fn measured_volume_capacity(usage: VolumeStorageUsage) -> Option<VolumeCapacity> {
    let capacity = usage.capacity?;
    VolumeCapacity::measured(capacity.total, capacity.available)
}

impl<'a> VolumeSnapshot<'a> {
    fn volume_usage(self) -> Option<VolumeStorageUsage> {
        match self { Self::Accounted { usage, .. } => Some(usage), _ => None }
    }

    fn volume_runtimes(self) -> &'a [local::StorageRuntimeEntry] {
        match self { Self::Accounted { runtimes, .. } => runtimes, _ => &[] }
    }

    fn copy_inventory(self) -> Option<bool> {
        // The complete inventory is evidence only with a valid capacity and
        // current categories from the same accounting receipt.
        match self {
            Self::Accounted { usage, app_usage_complete, .. } => Some(
                app_usage_complete && measured_volume_capacity(usage).is_some()
                    && usage.categories.is_some(),
            ),
            _ => None,
        }
    }
}

/// Read-only evidence projection for orphaned `shadercache`/`compatdata`
/// directories belonging to one exact observed root/receipt. Never adds
/// deletion actions or alters capacity totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum ResidueReadout {
    #[default]
    Unverified,
    ConfirmedEmpty,
    Confirmed {
        shader_dirs: usize,
        shader_bytes: u64,
        compat_dirs: usize,
        compat_bytes: u64,
    },
}

impl ResidueReadout {
    pub(super) fn from_entry(entry: &StorageEntry, complete: bool) -> Self {
        use local::storage_breakdown::OrphanedStorageEvidence as Evidence;
        if !complete
            || entry.path.as_os_str().is_empty()
            || entry.path.components().any(|c| matches!(c, std::path::Component::ParentDir))
            || entry.breakdown.library != entry.path
        {
            return Self::Unverified;
        }
        let o = &entry.orphaned;
        match o.evidence {
            Evidence::Unverified => Self::Unverified,
            Evidence::ConfirmedEmpty => {
                if o.total_dirs() == 0 && o.total_bytes() == 0 {
                    Self::ConfirmedEmpty
                } else {
                    Self::Unverified
                }
            }
            Evidence::Confirmed => {
                if o.total_dirs() > 0 {
                    Self::Confirmed {
                        shader_dirs: o.orphaned_shader_apps.len(),
                        shader_bytes: o.orphaned_shader_bytes,
                        compat_dirs: o.orphaned_compat_apps.len(),
                        compat_bytes: o.orphaned_compat_bytes,
                    }
                } else {
                    Self::Unverified
                }
            }
        }
    }

    pub(super) fn root_summary(self) -> String {
        match self {
            Self::Unverified => t!("Unknown").to_owned(),
            Self::ConfirmedEmpty => t!("None found").to_owned(),
            Self::Confirmed { shader_dirs, shader_bytes, compat_dirs, compat_bytes } => {
                let total_bytes = shader_bytes.saturating_add(compat_bytes);
                let total_dirs = shader_dirs.saturating_add(compat_dirs);
                format!(
                    "{} ({total_dirs}) · {}: {} ({shader_dirs}) · {}: {} ({compat_dirs})",
                    ui::bytes(total_bytes),
                    t!("Shader cache"), ui::bytes(shader_bytes),
                    t!("Compatdata"), ui::bytes(compat_bytes),
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct VolumeUsage {
    // Games, shaders, compatdata, Workshop, other on this volume, free.
    observed: [Option<u64>; 6],
    dlc: Option<u64>,
    music: u64,
    media_state: VolumeMediaState,
    volume_sample: bool,
    omitted_copies: usize,
    inventory_unknown: bool,
    read_only: bool,
    residue: Option<ResidueReadout>,
}

impl VolumeUsage {
    fn from_entry(entry: &StorageEntry, omitted_copies: usize) -> Self {
        let b = &entry.breakdown;
        // The breakdown's unavailable fallback is all zero with no free-space
        // observation. Neither it nor the host's separate fallback free value
        // proves an empty folder or a full volume.
        if !entry_is_observed(entry) {
            return Self { omitted_copies, ..Self::default() };
        }
        let occupied = [b.games_bytes, b.shader_cache_bytes, b.compat_prefixes_bytes, b.workshop_bytes];
        let capacity = observed_capacity(entry);
        let free = capacity.map(|(free, _)| free);
        // The legacy host substitutes total_accounted_bytes when fs4 has no
        // total. Only a distinct total can attest the residual "Other".
        let other = capacity.and_then(|(free, total)| {
            total.filter(|&total| total != b.total_accounted_bytes())
                .and_then(|total| total.checked_sub(free))
                .and_then(|used| occupied.into_iter().try_fold(used, u64::checked_sub))
        });
        Self {
            observed: [Some(occupied[0]), Some(occupied[1]), Some(occupied[2]), Some(occupied[3]), other, free],
            dlc: b.dlc_bytes.filter(|&n| n <= b.games_bytes),
            music: b.soundtracks_bytes,
            media_state: VolumeMediaState::MusicOnly,
            volume_sample: false,
            omitted_copies,
            inventory_unknown: false,
            read_only: false,
            residue: None,
        }
    }

    fn from_accounting(usage: VolumeStorageUsage, omitted_copies: usize) -> Self {
        let capacity = measured_volume_capacity(usage);
        let free = capacity.map(|c| c.available);
        // Production accounting can only attest categories against a valid
        // physical capacity. A malformed receipt must not display stale usage.
        let Some(c) = usage.categories.filter(|_| capacity.is_some()) else {
            return Self { observed: [None, None, None, None, None, free], volume_sample: true,
                omitted_copies, ..Self::default() };
        };
        let residual = capacity.and_then(|cap| cap.used())
            .and_then(|used| [c.games, c.shaders, c.compatdata, c.workshop]
                .into_iter().try_fold(used, u64::checked_sub));
        Self {
            observed: [Some(c.games), Some(c.shaders), Some(c.compatdata), Some(c.workshop), residual, free],
            dlc: c.dlc.filter(|&n| n <= c.games),
            music: c.music,
            media_state: c.media_state,
            volume_sample: true,
            omitted_copies,
            inventory_unknown: false,
            read_only: false,
            residue: None,
        }
    }

    // A detail page (including a selected copy with no media actions) needs
    // a live witness before presenting a Verified total. Never add bytes
    // from that independent witness or change the received capacity.
    fn for_live_media(mut self, verified: bool) -> Self {
        if self.volume_sample && self.media_state == VolumeMediaState::Verified && !verified {
            self.media_state = VolumeMediaState::Unverified;
        }
        self
    }

    fn categories(self, media: &[StorageMediaRow], grouped: bool) -> [Option<u64>; 6] {
        let [common, shaders, compat, workshop, residual, free] = self.observed;
        let mut games = common.and_then(|n| n.checked_sub(
            if self.volume_sample { self.dlc? } else { self.dlc.unwrap_or(0) }));
        if self.volume_sample {
            if grouped {
                games = games.and_then(|n| n.checked_add(compat?)?.checked_add(workshop?));
            }
            // Only same-pass, deduplicated volume-ledger media enters this bar
            // (`self.music` already includes same-pass verified owner
            // screenshots/recordings when `media_state == Verified`). Never sum
            // independent media rows or Background state / reserved space here.
            // If media verification failed/unverified, or live indexed media
            // rows on this volume are scanning/unavailable/invalidated, keep
            // Media and Non-Steam Unknown rather than mixing samples or zeroing.
            let live_media_invalid = self.media_state == VolumeMediaState::Unverified
                || (self.media_state == VolumeMediaState::Verified && !media.is_empty() && {
                    [StorageMediaAction::Screenshots, StorageMediaAction::Recordings]
                        .into_iter()
                        .any(|kind| {
                            let mut rows = media.iter().filter(|r| r.action == kind);
                            match (rows.next(), rows.next()) {
                                (Some(row), None) => row.measured.is_none(),
                                (None, None) => false,
                                _ => true,
                            }
                        })
                });
            let amount = if live_media_invalid {
                None
            } else {
                common.map(|_| self.music).filter(|&n| residual.is_none_or(|rest| n <= rest))
            };
            let other = residual.and_then(|n| n.checked_sub(amount?));
            return [games, self.dlc, shaders, amount, other, free];
        }
        // The root groups game support files; the details page itemizes
        // these same bytes separately instead of adding them a second time.
        if grouped {
            games = games.and_then(|n| n.checked_add(compat?)?.checked_add(workshop?));
        }
        // The owner-scoped index already deduplicates files in each tree.
        // Background is a state of the recording store, not another payload.
        let indexed = |kind| {
            let mut rows = media.iter().filter(|r| r.action == kind);
            let bytes = rows.next()?.measured?.1;
            rows.next().is_none().then_some(bytes)
        };
        let amount = indexed(StorageMediaAction::Screenshots)
            .and_then(|n| n.checked_add(indexed(StorageMediaAction::Recordings)?)?.checked_add(self.music))
            .filter(|&n| residual.is_none_or(|remaining| n <= remaining));
        let other = residual.and_then(|n| n.checked_sub(amount?));
        [games, self.dlc, shaders, amount, other, free]
    }
}

#[cfg(test)]
#[test]
fn w52_valid_capacity_with_unknown_categories_is_not_offline_or_zero_filled() {
    let sample = VolumeStorageUsage { capacity: local::storage_breakdown::VolumeCapacity::measured(100, 30), categories: None };
    assert!(accounted_capacity_caption(sample).is_some());
    assert_eq!(VolumeUsage::from_accounting(sample, 0).categories(&[], true),
        [None, None, None, None, None, Some(30)]);
    let unknown = VolumeStorageUsage::default();
    assert!(accounted_capacity_caption(unknown).is_none());
    assert_eq!(VolumeUsage::from_accounting(unknown, 0).categories(&[], true), [None; 6]);
}

#[cfg(test)]
#[test]
fn w52_portable_capacity_rejects_invalid_observations_without_fabricating_totals() {
    use local::storage_breakdown::VolumeCapacity;
    for (total, available) in [(0, 0), (100, 101)] {
        assert!(VolumeCapacity::measured(total, available).is_none());
        // Even a malformed already-carried receipt must be revalidated by
        // both the capacity caption and the category readout.
        let sample = VolumeStorageUsage { capacity: Some(VolumeCapacity { total, available }), categories: None };
        assert!(accounted_capacity_caption(sample).is_none());
        assert_eq!(VolumeUsage::from_accounting(sample, 0).categories(&[], true), [None; 6]);
    }
    let sample = VolumeStorageUsage { capacity: VolumeCapacity::measured(100, 0), categories: None };
    assert!(accounted_capacity_caption(sample).is_some());
    assert_eq!(VolumeUsage::from_accounting(sample, 0).categories(&[], true),
        [None, None, None, None, None, Some(0)]);
}

#[cfg(test)]
#[test]
fn w52_full_volume_and_measured_zero_other_remain_known() {
    let sample = VolumeStorageUsage {
        capacity: local::storage_breakdown::VolumeCapacity::measured(100, 0),
        categories: Some(local::storage_breakdown::VolumeCategoryTotals {
            games: 70, dlc: Some(10), music: 10, shaders: 5, compatdata: 8, workshop: 7,
            ..Default::default()
        }),
    };
    let usage = VolumeUsage::from_accounting(sample, 0);
    let grouped = [Some(75), Some(10), Some(5), Some(10), Some(0), Some(0)];
    assert_eq!(usage.categories(&[], true), grouped);
    assert_eq!(grouped.into_iter().flatten().sum::<u64>(), 100);
    assert!(accounted_capacity_caption(sample).is_some());
    assert!(usage_bytes(0).contains('0'));
    let mut without_classes = sample;
    without_classes.categories = None;
    assert_eq!(VolumeUsage::from_accounting(without_classes, 0).categories(&[], true),
        [None, None, None, None, None, Some(0)]);
}

#[cfg(test)]
#[test]
fn w52_details_do_not_double_count_dlc_or_independent_media_rows() {
    let sample = VolumeStorageUsage {
        capacity: local::storage_breakdown::VolumeCapacity::measured(130, 20),
        categories: Some(local::storage_breakdown::VolumeCategoryTotals {
            games: 70, dlc: Some(10), music: 10, shaders: 5, compatdata: 8, workshop: 7,
            ..Default::default()
        }),
    };
    let usage = VolumeUsage::from_accounting(sample, 0);
    let mut unknown_dlc = sample;
    unknown_dlc.categories.as_mut().unwrap().dlc = None;
    use StorageMediaAction::{Background, Recordings, Screenshots};
    let measurements = [(Screenshots, 1, 2), (Recordings, 1, 3), (Background, 1, 3)];
    let media = [Screenshots, Recordings, Background].map(|kind| storage_media_row(kind, &measurements, true, ""));
    assert!(media.iter().all(|row| row.enabled));
    assert_eq!(usage.categories(&media, false), [Some(60), Some(10), Some(5), Some(10), Some(10), Some(20)]);
    let unknown_dlc = VolumeUsage::from_accounting(unknown_dlc, 0).categories(&[], false);
    assert_eq!(unknown_dlc, [None, None, Some(5), Some(10), Some(10), Some(20)]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum VolumeIssue {
    Scanning,
    Expired,
    Unavailable,
    RootMissing,
    Duplicate,
}

/// One current observed scan row, capacity and copy list; Ready is not per-volume evidence.
fn observed_volume<'a>(
    selected: &ReadOnlyLibrarySelection,
    snapshot: VolumeSnapshot<'a>,
) -> Result<&'a StorageEntry, VolumeIssue> {
    let (receipt, entries) = match snapshot {
        VolumeSnapshot::Scanning => return Err(VolumeIssue::Scanning),
        VolumeSnapshot::Expired => return Err(VolumeIssue::Expired),
        VolumeSnapshot::Unavailable => return Err(VolumeIssue::Unavailable),
        VolumeSnapshot::RootMissing => return Err(VolumeIssue::RootMissing),
        VolumeSnapshot::Duplicate => return Err(VolumeIssue::Duplicate),
        VolumeSnapshot::Ready { receipt, entries } | VolumeSnapshot::Accounted { receipt, entries, .. } =>
            (receipt, entries),
    };
    let entry = selected.resolve(Some(receipt), entries, |e| e.path.as_path()).map_err(|e| match e {
        Unavailable::NoUsableSnapshot => VolumeIssue::Unavailable,
        Unavailable::SnapshotChanged => VolumeIssue::Expired,
        Unavailable::RootMissing => VolumeIssue::RootMissing,
        Unavailable::DuplicateRoot => VolumeIssue::Duplicate,
    })?;
    // An exact root/receipt is necessary but not sufficient: failed or
    // cross-wired capacity observations cannot authorize this inventory.
    if snapshot.volume_usage().is_none() && !entry_is_observed(entry) {
        return Err(VolumeIssue::Unavailable);
    }
    Ok(entry)
}

fn volume_detail(
    entry: &StorageEntry, snapshot: VolumeSnapshot<'_>, titles: storage_top_apps::VolumeTitles<'_>,
    summarize: impl FnOnce(&StorageEntry) -> String,
) -> (DetailView, VolumeUsage) {
    let copies = match snapshot.copy_inventory() {
        Some(complete) => storage_top_apps::accounted_detail_games_with_titles(entry, complete, titles).map(|(mut games, mut omitted)| {
            if let Some((runtimes, rt_omitted)) =
                storage_top_apps::accounted_detail_runtimes(entry, complete, snapshot.volume_runtimes())
            {
                let game_indices: std::collections::HashMap<_, _> = games.iter().enumerate()
                    .map(|(i, game)| (game.app_id, i)).collect();
                for rt in runtimes {
                    if let Some(&i) = game_indices.get(&rt.app_id) {
                        // Contradictory sources on this root: keep the original
                        // size/position once, but do not certify it as a game.
                        games[i].kind = None;
                    } else {
                        games.push(rt);
                    }
                }
                omitted = omitted.saturating_add(rt_omitted);
            }
            (games, omitted)
        }),
        None if entry_is_observed(entry) => Some(storage_top_apps::detail_games(entry)),
        _ => None,
    };
    let inventory_unknown = copies.is_none();
    let (games, omitted) = copies.unwrap_or_default();
    let (summary, mut usage) = match snapshot.volume_usage() {
        Some(usage) => (accounted_capacity_caption(usage).unwrap_or_else(|| t!("Unknown").to_owned()),
            VolumeUsage::from_accounting(usage, omitted)),
        None => (summarize(entry), VolumeUsage::from_entry(entry, omitted)),
    };
    let residue_complete = snapshot.copy_inventory().unwrap_or_else(|| entry_is_observed(entry));
    usage.inventory_unknown = inventory_unknown;
    usage.residue = Some(ResidueReadout::from_entry(entry, residue_complete));
    (DetailView { library: entry.path.display().to_string(), summary, games }, usage)
}

#[cfg(test)]
fn observed_detail(
    selected: &ReadOnlyLibrarySelection,
    snapshot: VolumeSnapshot<'_>,
    summarize: impl FnOnce(&StorageEntry) -> String,
) -> Result<(DetailView, VolumeUsage), VolumeIssue> {
    observed_volume(selected, snapshot).map(|entry| volume_detail(entry, snapshot, Default::default(), summarize))
}

fn observed_detail_copy(
    selected: &ReadOnlyLibrarySelection,
    entry: &StorageEntry,
    copy: &StorageCopyRow,
) -> bool {
    copy_matches_volume(copy, selected)
        && storage_top_apps::unambiguous_copy(entry, copy.app_id)
            .is_some_and(|observed| observed.install_dir == copy.install_dir)
}

pub(super) fn entry_is_observed(entry: &StorageEntry) -> bool {
    !entry.path.as_os_str().is_empty()
        && !entry.path.components().any(|c| matches!(c, std::path::Component::ParentDir))
        && entry.breakdown.library == entry.path
        && entry.breakdown.free_space_bytes.is_some()
}

/// A missing total does not negate an independent free-space observation.
/// A contradictory known total does: no fabricated denominator or progress.
fn observed_capacity(entry: &StorageEntry) -> Option<(u64, Option<u64>)> {
    if !entry_is_observed(entry) { return None; }
    let free = entry.breakdown.free_space_bytes?;
    let total = (entry.mount_summary.total_bytes > 0).then_some(entry.mount_summary.total_bytes);
    if total.is_some_and(|total| free > total) { return None; }
    Some((free, total))
}

pub(super) fn volume_capacity_caption(entry: &StorageEntry) -> Option<String> {
    let (free, total) = observed_capacity(entry)?;
    Some(capacity_caption(free, total))
}

pub(super) fn accounted_capacity_caption(usage: VolumeStorageUsage) -> Option<String> {
    let sample = measured_volume_capacity(usage)?;
    Some(capacity_caption(sample.available, Some(sample.total)))
}

fn capacity_caption(free: u64, total: Option<u64>) -> String {
    let free = capacity_amount(free);
    let free = t!("{free} free", free = free);
    total.map_or_else(|| free.to_string(), |total| format!("{free} / {}", capacity_amount(total)))
}

pub(super) fn volume_caption(label: &str, entry: &StorageEntry) -> String {
    if !entry_is_observed(entry) {
        return format!("{label} · {}", t!("Drive unavailable"));
    }
    format!("{label} · {}", volume_capacity_caption(entry).unwrap_or_else(|| t!("Unknown").to_owned()))
}

const USAGE_COLORS: [egui::Color32; 6] = [
    egui::Color32::from_rgb(0x1a, 0x9f, 0xff),
    egui::Color32::from_rgb(0x53, 0x3e, 0xa5),
    egui::Color32::from_rgb(0xae, 0x6c, 0xc5),
    egui::Color32::from_rgb(0x1c, 0x6d, 0x3b),
    egui::Color32::from_rgb(0xff, 0xc9, 0x2f),
    egui::Color32::from_rgb(0x3e, 0x46, 0x51),
];

fn usage_labels() -> [String; 6] {
    [t!("Games").to_owned(), t!("DLC").to_owned(),
        i18n::steam_loc_or("#ContentManagement_UsedByShaders", t!("Shader cache")),
        i18n::steam_loc_or("#ContentManagement_Media", t!("Media")),
        i18n::steam_loc_or("#ContentManagement_UsedByOther", t!("Non-Steam")),
        i18n::steam_loc_or("#ContentManagement_FreeSpace", t!("Free space"))]
}

fn usage_bytes(n: u64) -> String {
    let Some((factor, unit)) = storage_amount_unit(n) else { return ui::bytes(n); };
    format!("{} {unit}", fixed_storage_amount(n, factor, 100))
}

pub(super) fn capacity_amount(n: u64) -> String {
    let Some((factor, unit)) = storage_amount_unit(n) else { return ui::bytes(n); };
    format!("{} {unit}", fixed_storage_amount(n, factor, 10))
}

fn storage_amount_unit(n: u64) -> Option<(u128, &'static str)> {
    if n < 1024 {
        return None;
    }
    let units = [t!("KB"), t!("MB"), t!("GB"), t!("TB")];
    let mut factor = 1024;
    let mut index = 0;
    // The caption uses tenths. When that would read 1024.0, promote all
    // three surfaces together, including the more precise legend and list.
    while index + 1 < units.len() && rounded_storage_amount(n, factor, 10) >= 10 * 1024 {
        factor *= 1024;
        index += 1;
    }
    Some((factor, units[index]))
}

fn rounded_storage_amount(n: u64, factor: u128, scale: u128) -> u128 {
    let scaled = u128::from(n) * scale;
    let (value, twice_remainder) = (scaled / factor, (scaled % factor) * 2);
    // Keep the formatter's nearest-even ties without losing integer bits.
    value + u128::from(twice_remainder > factor || (twice_remainder == factor && value % 2 != 0))
}

// Use the same decimal punctuation as ui::decimal_one (media quantities).
// Keep integer rounding: converting very large byte counts to f64 loses bits.
fn storage_decimal_separator() -> char {
    match i18n::language() {
        i18n::Lang::French | i18n::Lang::Spanish | i18n::Lang::Russian => ',',
        i18n::Lang::English | i18n::Lang::SimplifiedChinese => '.',
    }
}

fn fixed_storage_amount(n: u64, factor: u128, scale: u128) -> String {
    let rounded = rounded_storage_amount(n, factor, scale);
    let (whole, fraction) = (rounded / scale, rounded % scale);
    let digits = if scale == 10 { 1 } else { 2 };
    let separator = storage_decimal_separator();
    format!("{whole}{separator}{fraction:0digits$}")
}

#[cfg(test)]
#[test]
fn w53_m51o_storage_numeric_locale_transition() {
    use i18n::Lang;
    const CHILD: &str = "AURORA_W53_M51O_DISK_LOCALE_CHILD";
    const DONE: &str = "W53_M51O_DISK_LOCALE_DONE";
    if std::env::var_os(CHILD).is_none() {
        let module = module_path!().split_once("::").unwrap().1;
        let name = format!("{module}::w53_m51o_storage_numeric_locale_transition");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1").output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
        return;
    }
    let mb = 1_u64 << 20;
    // Repeated language edges in one exact formatter path; 2.5 MB is
    // intentionally representable without any rounding ambiguities.
    for lang in [Lang::French, Lang::Russian, Lang::English, Lang::Spanish, Lang::SimplifiedChinese] {
        i18n::set_language(lang);
        let comma = matches!(lang, Lang::French | Lang::Russian | Lang::Spanish);
        let sep = if comma { ',' } else { '.' };
        let sample = 5 * mb / 2;
        assert_eq!(capacity_amount(sample), format!("{} {}", ui::decimal_one(2.5), t!("MB")));
        assert_eq!(usage_bytes(sample), format!("2{sep}50 {}", t!("MB")));
        assert_eq!(list_amount(u128::from(sample)), format!("2{sep}5 {}", t!("MB")));
        assert_eq!(list_amount(u128::from(2 * mb)), format!("2 {}", t!("MB")));
        assert_eq!(capacity_amount(0), ui::bytes(0));
        assert_eq!(usage_bytes(0), ui::bytes(0));
        assert_eq!(list_amount(0), ui::bytes(0));
        assert_eq!(capacity_amount(mb - 40), format!("1{sep}0 {}", t!("MB")));
        assert_eq!(capacity_amount(u64::MAX), format!("16777216{sep}0 {}", t!("TB")));
        assert_eq!(usage_bytes(u64::MAX), format!("16777216{sep}00 {}", t!("TB")));
        assert_eq!(list_amount(u128::MAX), format!("≥ 16777216{sep}0 {}", t!("TB")));
        let line = GameLine { app_id: 42, name: "Synthetic shared title".into(),
            bytes: u128::from(sample), kind: None };
        assert_eq!(line.detail_value(), capacity_amount(sample));
        assert_eq!(storage_top_apps::recorded_bytes_label(u128::from(sample)), capacity_amount(sample));
    }
    // Long names and localized amounts must remain legible at different scales.
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let shared = "SyntheticSharedVolumeLabel".repeat(10);
    for lang in [Lang::French, Lang::English, Lang::Russian] {
        i18n::set_language(lang);
        for (width, scale) in [(180.0_f32, 1.0_f32), (340.0, 1.5)] {
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let font = FontId::proportional(18.0 * scale);
                let label = storage_text_galley(ui.painter(), &shared, font.clone(), width);
                assert_eq!(label.job.text, shared);
                assert!(label.size().x <= width + 0.5);
                assert!(label.rows.len() > 1);
                let labels = [t!("Games"), t!("DLC"), t!("Shader cache"), t!("Media"), t!("Non-Steam"), t!("Free space")].map(str::to_owned);
                let values = [Some(u64::MAX), Some(0), Some(5 * mb / 2), None, Some(0), Some(20)];
                let legend = root_legend_items(ui.painter(), labels, values, font,
                    width, 10.0 * scale, 6.0 * scale, scale);
                for (item, value) in legend.iter().zip(values) {
                    if let Some(bytes) = value {
                        assert_eq!(item.amount.job.text, usage_bytes(bytes));
                    }
                    assert!(item.amount_offset.y + item.amount.size().y <= item.size.y + 0.5);
                    assert!(item.amount_offset.x + item.amount.size().x <= item.size.x + 0.5);
                }
            });
            textures.finish(&mut output);
        }
    }
    println!("{DONE}");
}

fn volume_segments(values: [Option<u64>; 6], total: u64) -> Vec<(f32, egui::Color32)> {
    let sum = values.into_iter().flatten().try_fold(0, u64::checked_add);
    let Some(sum) = sum.filter(|&sum| total > 0 && sum <= total) else {
        // No renormalization to a guessed denominator or arbitrary full bar.
        return Vec::new();
    };
    let fraction = |bytes: u64| (bytes as f64 / total as f64) as f32;
    let mut segments: Vec<_> = values[..5].iter().zip(USAGE_COLORS).filter_map(|(&bytes, tint)| {
        let bytes = bytes.filter(|&n| n > 0)?;
        Some((fraction(bytes), tint))
    }).collect();
    if let Some(free) = values[5].filter(|&n| n > 0) {
        // The fallback painter advances consecutively. Preserve its track
        // across unclassified space instead of attaching free to used data.
        if sum < total {
            segments.push((fraction(total - sum), Color32::TRANSPARENT));
        }
        segments.push((fraction(free), USAGE_COLORS[5]));
    }
    segments
}

// Presentation-only data for the StorageBar generated from this exact volume.
#[derive(Clone)]
pub(super) struct RootCapacity {
    volume: VolumeKey,
    frame: u64,
    pass: u64,
    values: [Option<u64>; 6],
    total: Option<u64>,
}

#[cfg(test)]
impl RootCapacity {
    pub(super) fn values(&self) -> [Option<u64>; 6] {
        self.values
    }

    pub(super) fn total(&self) -> Option<u64> {
        self.total
    }
}

#[cfg(test)]
pub(super) fn set_root_order_for_test(
    ctx: &egui::Context,
    key: &VolumeKey,
    order: storage_top_apps::RootOrder,
) {
    let slot = sort_id(&key.root).with(("root-order", Some(&key.mount)));
    ctx.data_mut(|d| d.insert_temp(slot, order));
}

#[cfg(test)]
pub(super) fn media_and_other_colors() -> (egui::Color32, egui::Color32) {
    (USAGE_COLORS[3], USAGE_COLORS[4])
}

fn root_capacity_id(ctx: &egui::Context) -> Id {
    Id::unique(("w49-storage-capacity", ctx.viewport_id()))
}

// Context::viewport_id, frame and pass are Context accesses themselves.
// Snapshot them before opening the data lock, retaining the exact same scope.
fn store_root_capacity(ctx: &egui::Context, capacity: RootCapacity) {
    let key = root_capacity_id(ctx);
    ctx.data_mut(|data| data.insert_temp(key, capacity));
}

pub(super) fn root_capacity(ctx: &egui::Context, volume: &VolumeKey) -> Option<RootCapacity> {
    // Resolve viewport and paint epochs before holding egui's data lock.
    let id = root_capacity_id(ctx);
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|data| data.get_temp::<RootCapacity>(id))
        .filter(|model| model.volume == *volume && model.frame == frame && model.pass == pass)
}

/// Left-align only known occupied bytes. A distinct, measured free segment
/// belongs at the end; the remaining interval is unclassified, never free.
fn root_capacity_spans(values: [Option<u64>; 6], total: Option<u64>) -> Option<[(f32, f32); 6]> {
    let total = total.filter(|n| *n > 0)?;
    let sum = values.into_iter().flatten().try_fold(0_u64, u64::checked_add)?;
    if sum > total { return None; }
    let unit = |bytes: u64| (bytes as f64 / total as f64) as f32;
    let mut spans = [(0.0, 0.0); 6];
    let mut occupied = 0;
    for (i, size) in values[..5].iter().enumerate() {
        let start = occupied;
        occupied += size.unwrap_or(0);
        spans[i] = (unit(start), unit(occupied));
    }
    spans[5] = (unit(total - values[5].unwrap_or(0)), 1.0);
    Some(spans)
}

fn root_legend_positions(sizes: &[egui::Vec2], width: f32, gap: f32, line_gap: f32)
    -> (Vec<Pos2>, f32)
{
    let mut left = 0.0;
    let mut top = 0.0;
    let mut line_height: f32 = 0.0;
    let mut positions = Vec::with_capacity(sizes.len());
    for size in sizes {
        if left > 0.0 && left + size.x > width {
            left = 0.0;
            top += line_height + line_gap;
            line_height = 0.0;
        }
        positions.push(pos2(left, top));
        left += size.x + gap;
        line_height = line_height.max(size.y);
    }
    (positions, top + line_height)
}

const ROOT_OTHER_USAGE: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct RootOtherInfoVisit {
    pub(super) visit: u64,
    pub(super) opened: u64,
    pub(super) opener: Id,
}

impl RootOtherInfoVisit {
    pub(super) fn can_restore(
        self, visit: u64, opened: u64, volume: Option<&VolumeKey>, rendered_ids: &[Id],
    ) -> bool {
        self.visit == visit && self.opened == opened && rendered_ids.contains(&self.opener)
            && volume.is_some_and(|volume| root_other_info_id(volume) == self.opener)
    }
}

// Mouse-only interest is transient and keeps the reference's short delay.
// It is never authority to open, focus or operate a settings row.
pub(super) fn root_other_hover_ready(
    ctx: &egui::Context, hovered: Option<(RootOtherInfoVisit, Rect, f32)>,
) -> Option<(Rect, f32)> {
    let key = Id::unique(("bp-storage-other-hover", ctx.viewport_id()));
    let Some((owner, rect, scale)) = hovered else {
        ctx.data_mut(|data| data.remove::<(RootOtherInfoVisit, Rect, u64, f64)>(key));
        return None;
    };
    let now = ctx.input(|i| i.time);
    let frame = ctx.cumulative_frame_nr();
    let began = ctx.data_mut(|data| {
        let began = data.get_temp::<(RootOtherInfoVisit, Rect, u64, f64)>(key)
            .filter(|(old, old_rect, old_frame, was)|
                *old == owner && *old_rect == rect && frame.saturating_sub(*old_frame) <= 1 && *was <= now)
            .map_or(now, |(_, _, _, was)| was);
        data.insert_temp(key, (owner, rect, frame, began));
        began
    });
    let remaining = 0.3 - (now - began);
    if remaining > 0.0 {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining));
        None
    } else { Some((rect, scale)) }
}

pub(super) fn root_other_info_id(volume: &VolumeKey) -> Id {
    // Fresh observations of the same mount retain the opener; replacement
    // at the same spelling is a different target.
    Id::unique(("bp-storage-other-info", &volume.root, &volume.mount))
}

pub(super) fn root_other_info_heading() -> String {
    i18n::steam_loc_or("#ContentManagement_OtherToolTip_Header", t!("Non-Steam storage"))
}

fn root_other_info_description() -> String {
    i18n::steam_loc_or("#ContentManagement_OtherToolTip_Description",
        t!("Files on this drive that Steam does not manage, such as the operating system, documents, or other apps."))
}

struct RootLegendItem {
    info_mark: Option<(Pos2, f32)>,
    title: Arc<Galley>,
    amount: Arc<Galley>,
    amount_offset: egui::Vec2,
    size: egui::Vec2,
}

// Use compact, stable value slots for ordinary labels. Exceptional amounts
// and long translations wrap in the same slots, with their height reserved
// up front so a refreshed drive cannot shift the existing Info target.
fn root_legend_items(
    p: &Painter, labels: [String; 6], values: [Option<u64>; 6],
    font: FontId, inner: f32, prefix: f32, dot: f32, scale: f32,
) -> [RootLegendItem; 6] {
    use egui::vec2;
    let text_width = (inner - prefix).max(1.0);
    let unknown = t!("Unknown");
    let measure = |value: &str| p.layout_no_wrap(
        value.to_owned(), font.clone(), Color32::PLACEHOLDER,
    );
    // Use the widest digit in this font so a change from 1 to 8 cannot
    // move the next category even with proportional numerals.
    let digit = ('0'..='9')
        .map(|c| (c, measure(&c.to_string()).size().x))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map_or('8', |(c, _)| c)
        .to_string();
    let fraction = digit.repeat(2);
    let separator = storage_decimal_separator();
    let pad_value = |digits: usize, unit: &str|
        format!("{}{separator}{fraction} {unit}", digit.repeat(digits));
    let byte_unit = t!("B");
    let units = [t!("KB"), t!("MB"), t!("GB"), t!("TB")];
    let compact_width = std::iter::once(format!("{} {byte_unit}", digit.repeat(3)))
        .chain(units.iter().map(|unit| pad_value(3, unit)))
        .map(|sample| measure(&sample).size().x)
        .fold(0.0_f32, f32::max)
        .ceil();
    let probes = [
        format!("{} {byte_unit}", digit.repeat(4)),
        pad_value(4, units[0]),
        pad_value(4, units[1]),
        pad_value(4, units[2]),
        pad_value(8, units[3]), // u64::MAX rounds to 16777216.00 TB.
        unknown.to_owned(),
    ];
    let fit_amount = |value: &str, width: f32| {
        storage_text_galley(p, value, font.clone(), width)
    };
    let height_at = |width| {
        probes.iter().map(|s| fit_amount(s, width).size().y).fold(0.0_f32, f32::max)
    };
    let inline_amount_height = height_at(compact_width);
    let stacked_amount_height = height_at(text_width);
    let inline_gap = (4.0 * scale).min(text_width * 0.12);
    let stack_gap = 2.0 * scale;

    std::array::from_fn(|i| {
        let value = values[i].map(usage_bytes).unwrap_or_else(|| unknown.to_owned());
        let title = measure(&labels[i]);
        // Always reserve the same icon slot for this category, even for an
        // unknown/zero observation. Only an observed positive usage paints
        // and registers the disclosure.
        let badge = (11.0 * scale).min(text_width * 0.25);
        let info_width = if i == ROOT_OTHER_USAGE { badge + inline_gap } else { 0.0 };
        let min_target: f32 = if i == ROOT_OTHER_USAGE { 44.0 } else { 0.0 };
        let marker = |title: &Galley| (i == ROOT_OTHER_USAGE).then(|| (
            pos2(title.size().x.ceil() + inline_gap + badge / 2.0,
                title.size().y.min(font.size * 1.2).max(badge) / 2.0),
            badge / 2.0,
        ));
        let natural = title.size().x.ceil() + info_width + inline_gap + compact_width;
        if natural <= text_width {
            let amount = fit_amount(&value, compact_width);
            let height = title.size().y.max(inline_amount_height).max(amount.size().y).max(dot);
            RootLegendItem {
                info_mark: marker(&title),
                amount_offset: vec2(title.size().x.ceil() + info_width + inline_gap, 0.0),
                size: vec2((prefix + natural).max(min_target.min(inner)), height.max(min_target)),
                title, amount,
            }
        } else {
            let title_width = (text_width - info_width).max(1.0);
            let title = if title.size().x.ceil() <= title_width { title }
                else { storage_text_galley(p, &labels[i], font.clone(), title_width) };
            let amount = fit_amount(&value, text_width);
            let offset = title.size().y.max(dot) + stack_gap;
            RootLegendItem {
                info_mark: marker(&title),
                amount_offset: vec2(0.0, offset),
                size: vec2(inner, (offset + stacked_amount_height.max(amount.size().y)).max(min_target)),
                title, amount,
            }
        }
    })
}

pub(super) fn paint_root_capacity(
    p: &Painter, origin: Pos2, width: f32, scale: f32, text_scale: f32,
    label: &str, model: &RootCapacity, allow_info: bool,
) -> (f32, Option<Rect>) {
    use egui::vec2;
    let s = primitives::sanitize_scale(scale);
    let inset = (8.0 * s).min(width * 0.12);
    let inner = (width - 2.0 * inset).max(1.0);
    let left = origin.x + inset;
    let path = storage_text_galley(p, label,
        settings_paint::with_text_scale(w::font_semibold(12.0 * s), text_scale), inner);
    let path_at = pos2(left, origin.y + 14.0 * s);
    let bar = Rect::from_min_size(pos2(left, path_at.y + path.size().y + 7.0 * s),
        vec2(inner, (8.0 * s).max(3.0)));
    let radius = paint::radius(bar.height() / 2.0);
    let timeline = p.with_clip_rect(bar.intersect(p.clip_rect()));
    p.galley(path_at, path, SpPalette::GREYNEUTRAL_11);
    timeline.rect_filled(bar, radius, SpPalette::GREYNEUTRAL_6);
    if let Some(spans) = root_capacity_spans(model.values, model.total) {
        for (idx, (start, end)) in spans.into_iter().enumerate() {
            let segment = Rect::from_min_max(
                pos2(bar.left() + start * bar.width(), bar.top()),
                pos2(bar.left() + end * bar.width(), bar.bottom()));
            if !segment.is_positive() { continue; }
            let r = egui::CornerRadius {
                nw: if start == 0.0 { radius.nw } else { 0 },
                sw: if start == 0.0 { radius.sw } else { 0 },
                ne: if end == 1.0 { radius.ne } else { 0 },
                se: if end == 1.0 { radius.se } else { 0 },
            };
            timeline.rect_filled(segment, r, USAGE_COLORS[idx]);
            if idx == 5 {
                let pitch = (8.0 * s).max(2.0);
                let slope = bar.height() * 0.55;
                // Keep hatch strokes wholly in the measured free interval.
                let count = (segment.width() / pitch).min(512.0) as usize;
                for i in 1..count {
                    let x = segment.left() + i as f32 * pitch;
                    if x + slope + pitch * 0.5 < segment.right() {
                        timeline.line_segment(
                            [pos2(x, bar.bottom()), pos2(x + slope, bar.top())],
                            Stroke::new((2.0 * s).max(1.0), Color32::from_white_alpha(13)));
                    }
                }
            }
        }
    }

    let font = settings_paint::with_text_scale(w::font_semibold(10.0 * s), text_scale);
    let dot = (8.0 * s).min(inner * 0.18);
    let before_text = dot + (4.0 * s).min(inner * 0.12);
    let items = root_legend_items(p, usage_labels(), model.values, font.clone(),
        inner, before_text, dot, s);
    // Left-pack the measured cells, leaving unused space after the final cell.
    let sizes = items.each_ref().map(|item| item.size);
    let (positions, height) = root_legend_positions(&sizes, inner, 10.0 * s, 4.0 * s);
    let legend = pos2(left, bar.bottom() + 8.0 * s);
    let clip = Rect::from_min_size(legend, vec2(inner, height)).intersect(p.clip_rect());
    let p = p.with_clip_rect(clip);
    let mut other_info = None;
    for (i, (item, pos)) in items.into_iter().zip(positions).enumerate() {
        let top = legend + pos.to_vec2();
        let center = top + vec2(dot / 2.0, (item.title.size().y.min(font.size * 1.2)).max(dot) / 2.0);
        if model.values[i].is_some() {
            p.circle_filled(center, dot / 2.0, USAGE_COLORS[i]);
        } else {
            p.circle_stroke(center, (dot / 2.0 - 0.5).max(0.0),
                Stroke::new(1.0, SpPalette::GREYNEUTRAL_11));
        }
        let text = top + vec2(before_text, 0.0);
        if allow_info && let Some((mark, radius)) = item.info_mark
            && model.values[ROOT_OTHER_USAGE].is_some_and(|n| n > 0)
        {
            let center = text + mark.to_vec2();
            p.circle_filled(center, radius, SpPalette::GREYNEUTRAL_11);
            let ink = SpPalette::GREYNEUTRAL_6;
            p.circle_filled(center - vec2(0.0, radius * 0.43), radius * 0.16, ink);
            p.line_segment([center - vec2(0.0, radius * 0.02), center + vec2(0.0, radius * 0.58)],
                Stroke::new(radius * 0.30, ink));
            // Whole cell is the target, not the 11-point glyph. Geometry
            // remains in the same row and never claims the neighbouring item.
            other_info = Some(Rect::from_min_size(top, item.size));
        }
        p.galley(text, item.title, SpPalette::GREYNEUTRAL_12);
        p.galley(text + item.amount_offset, item.amount, SpPalette::GREYNEUTRAL_11);
    }
    (legend.y + height + 14.0 * s, other_info)
}

// A pointer hover uses the reference-style card above its marker where it
// fits. An explicit pad/touch disclosure is in-flow so short panes can
// scroll to read all localized copy without covering actionable rows.
pub(super) fn paint_root_other_info(
    p: &Painter, pane: Rect, marker: Rect, inline_top: Option<f32>,
    scale: f32, text_scale: f32,
) -> Option<f32> {
    use egui::vec2;
    if !pane.is_positive() || !marker.is_positive() { return None; }
    let s = primitives::sanitize_scale(scale);
    let width = (400.0 * s).min(pane.width());
    let pad = (12.0 * s).min(width * 0.10);
    let room = (width - 2.0 * pad).max(1.0);
    let title = storage_text_galley(p, &root_other_info_heading(),
        settings_paint::with_text_scale(w::font_semibold(14.0 * s), text_scale), room);
    let body = storage_text_galley(p, &root_other_info_description(),
        settings_paint::with_text_scale(w::font(13.0 * s), text_scale), room);
    let gap = 6.0 * s;
    let height = 2.0 * pad + title.size().y + gap + body.size().y;
    let left = (marker.center().x - width / 2.0)
        .clamp(pane.left(), (pane.right() - width).max(pane.left()));
    let top = if let Some(y) = inline_top { y } else {
        let above = marker.top() - gap - height;
        let below = marker.bottom() + gap;
        if above >= pane.top() { above }
        else if below + height <= pane.bottom() { below }
        else { return None; }
    };
    let r = Rect::from_min_size(pos2(left, top), vec2(width, height));
    let p = p.with_clip_rect(p.clip_rect().intersect(pane));
    p.rect_filled(r, paint::radius(6.0 * s), SpPalette::GREYNEUTRAL_6);
    p.rect_stroke(r, paint::radius(6.0 * s), Stroke::new(1.0, SpPalette::GREYNEUTRAL_11), StrokeKind::Inside);
    let at = r.min + vec2(pad, pad);
    let next = at + vec2(0.0, title.size().y + gap);
    p.galley(at, title, SpPalette::GREYNEUTRAL_12);
    p.galley(next, body, SpPalette::GREYNEUTRAL_11);
    Some(r.bottom())
}

pub(super) const ROOT_SORT_PREFIX: &str = "storage-root-sort-";

fn root_sort_row_key(volume: &VolumeKey) -> String {
    format!("{ROOT_SORT_PREFIX}{}-{:x}", entry_key(&volume.root), Id::unique(&volume.mount).value())
}

fn root_sort_option_key(volume: Option<&VolumeKey>, index: usize) -> String {
    volume.map_or_else(|| index.to_string(), |volume| format!("{:x}-{index}", volume.tab_id().value()))
}

fn root_sort_phase_option_key(volume: Option<&VolumeKey>, index: usize, retained: bool) -> String {
    let mut key = root_sort_option_key(volume, index);
    // Same physical mount keeps its navigation row, but a dropdown opened
    // under live authority cannot be replayed against retained presentation.
    if retained { key.push_str("-refresh"); }
    key
}

pub(super) struct RootSortLayout {
    pub(super) control: Rect,
    count: Arc<Galley>,
    count_rect: Rect,
    option: Arc<Galley>,
    option_left: f32,
    icon: f32,
    separator: Option<egui::Rangef>,
}

impl RootSortLayout {
    pub(super) fn new(p: &Painter, at: Pos2, width: f32, s: f32,
        count: &str, value: &str, labels: impl Iterator<Item = impl AsRef<str>>,
        font: &FontId) -> Self
    {
        use egui::vec2;
        let width = width.max(1.0);
        let measure = |caption: &str| p.layout_no_wrap(caption.to_owned(), font.clone(),
            Color32::PLACEHOLDER).size().x;
        let labels: Vec<_> = labels.collect();
        let widest = labels.iter().map(|label| measure(label.as_ref())).fold(measure(value), f32::max);
        let desired = (widest + 48.0 * s).max(165.0 * s);
        let count_inline = measure(count);
        let inline = count_inline + desired + 32.0 * s <= width;
        let control_width = desired.min(width);
        let icon = if control_width >= 72.0 * s { 16.0 * s } else { 0.0 };
        let pad = (7.0 * s).min(control_width * 0.12);
        let option_left = pad + icon;
        let option_room = (control_width - 2.0 * option_left).max(1.0);
        let option = storage_text_galley(p, value, font.clone(), option_room);
        // The selector and following scroll geometry stay still when an order
        // with a longer translation becomes current at this width and scale.
        let option_height = labels.iter().map(|label|
            storage_text_galley(p, label.as_ref(), font.clone(), option_room).size().y)
            .fold(option.size().y, f32::max);
        let count = storage_text_galley(p, count, font.clone(), width);
        let height = (option_height + 8.0 * s).max(28.0 * s).max(paint::MIN_HIT_TARGET_PX);
        let (count_rect, control_top, separator) = if inline {
            let control_top = at.y + (count.size().y - height).max(0.0) / 2.0;
            let count_at = pos2(at.x, at.y + (height - count.size().y).max(0.0) / 2.0);
            (Rect::from_min_size(count_at, count.size()), control_top,
                Some(egui::Rangef::new(at.x + count_inline + 9.0 * s,
                    at.x + width - control_width - 9.0 * s)))
        } else {
            let count_rect = Rect::from_min_size(at, count.size());
            (count_rect, count_rect.bottom() + 4.0 * s, None)
        };
        let control = Rect::from_min_size(pos2(at.x + width - control_width, control_top),
            vec2(control_width, height));
        Self { control, count, count_rect, option, option_left, icon, separator }
    }

    pub(super) fn paint(&self, p: &Painter, s: f32, focused: bool) {
        use egui::vec2;
        let rect = self.control;
        let y = rect.center().y;
        p.galley(self.count_rect.min, Arc::clone(&self.count), SpPalette::GREYNEUTRAL_12);
        if let Some(line) = self.separator {
            p.line_segment([pos2(line.min, y), pos2(line.max, y)],
                Stroke::new((2.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR));
        }
        let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
        if focused {
            p.rect_filled(rect, paint::radius(3.0 * s), SpPalette::FOCUS_BG);
        }
        let ink = if focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
        p.galley(pos2(rect.left() + self.option_left, y - self.option.size().y / 2.0),
            Arc::clone(&self.option), ink);
        if self.icon > 0.0 {
            let left = pos2(rect.left() + self.icon * 0.66, y);
            p.add(egui::Shape::convex_polygon(
                vec![left + vec2(-4.0 * s, -2.0 * s), left + vec2(4.0 * s, -2.0 * s),
                    left + vec2(0.0, 3.0 * s)], ink, Stroke::NONE));
            let right = rect.right() - self.icon * 0.65;
            for (i, w) in [11.0, 8.0, 5.0].into_iter().enumerate() {
                let x = right - 5.5 * s;
                let y = y + (i as f32 - 1.0) * 3.0 * s;
                p.line_segment([pos2(x, y), pos2(x + w * s, y)], Stroke::new(s, ink));
            }
        }
    }
}

pub(super) fn clear_root_capacity(ctx: &egui::Context) {
    let id = root_capacity_id(ctx);
    ctx.data_mut(|data| data.remove::<RootCapacity>(id));
}

// First paint uses only observed capacity and recorded current inventory.
// Missing auxiliary categories remain unknown, not zero. Steam's root
// shares the normal sort and card geometry, but the cards are pure Info
// readouts; no copy-action ticket is produced.
pub(super) fn append_first_observed_rows(out: &mut Vec<super::Row>, ctx: &egui::Context,
    selected: &VolumeKey, entry: &StorageEntry, steam: bool,
    titles: storage_top_apps::VolumeTitles<'_>, played: &storage_top_apps::PlayedDates) -> Vec<StorageFirstCard>
{
    use super::Row;
    clear_root_capacity(ctx);
    if selected.root != entry.path { return Vec::new(); }
    let Some((free, total)) = observed_capacity(entry) else { return Vec::new() };
    let values = [None, None, None, None, None, Some(free)];
    store_root_capacity(ctx, RootCapacity {
        volume: selected.clone(), frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr(),
        values, total,
    });
    let description = usage_labels().into_iter().zip(values).map(|(label, size)| {
        let size = size.map(usage_bytes).unwrap_or_else(|| t!("Unknown").into());
        format!("{label} {size}")
    }).collect::<Vec<_>>().join(" · ");
    out.push(Row::StorageBar { label: entry.path.display().to_string(), detail: description,
        // The Steam root painter anchors measured free at the far end via
        // RootCapacity; legacy fallback must not place an unknown gap as free.
        segments: Vec::new() });
    // The fast pass has no current per-copy observation. An entirely free
    // measured volume contradicts old recorded usage; keep only its capacity.
    let mut games = if total == Some(free) { Vec::new() }
        else { storage_top_apps::first_volume_games(entry) };
    let order = if steam && !games.is_empty() {
        append_root_order(out, ctx, &ReadOnlyLibrarySelection::from_volume(selected),
            games.len(), 0, false, true, !played.is_empty())
    } else {
        out.push(Row::Info { label: t!("Items").into(), value: t!("Scanning…").into() });
        storage_top_apps::RootOrder::Largest
    };
    titles.sort(&mut games, order, played);
    let mut cards = Vec::new();
    let copies = steam.then(|| storage_top_apps::copy_by_app(entry));
    for game in games {
        if steam {
            let Some(copy) = copies.as_ref().and_then(|copies| copies.get(&game.app_id)) else { continue };
            let card = StorageFirstCard { volume: selected.clone(), app_id: game.app_id,
                install_dir: copy.install_dir.clone(), title: game.name,
                total: format!("≥ {}", list_amount(game.bytes)),
                facts: vec![StorageFact::Status(t!("Scanning…").into())] };
            out.push(Row::Info { label: card.title.clone(), value: card.row_key() });
            cards.push(card);
        } else {
            out.push(Row::Info { label: game.name,
                value: format!("{} · {}", t!("Size on disk"), storage_top_apps::recorded_bytes_label(game.bytes)) });
        }
    }
    cards
}

#[test]
fn w50_first_volume_paints_measured_free_and_passive_base_list_only() {
    use super::Row;
    let now = Instant::now();
    let root = PathBuf::from("/fixture/volume");
    let key = VolumeKey { root: root.clone(), receipt: now, mount: MountInstance {
        canonical: root.clone(), dev: 1, inode: 2, mount: "fixture".into(),
    }};
    let copy = CachedCopy { app_id: 9, name: "Fixture app".into(), base_bytes: 10,
        install_dir: root.join("steamapps/common/fixture") };
    let entry = StorageEntry {
        path: root.clone(), free_bytes: Some(40), summary: Default::default(),
        breakdown: local::storage_breakdown::LibraryStorageBreakdown {
            library: root, free_space_bytes: Some(40), ..Default::default()
        },
        per_game: std::collections::BTreeMap::from([(9, local::storage_breakdown::PerGameStorageBreakdown {
            app_id: 9, shader_cache_bytes: 1000, ..Default::default()
        })]),
        cached_copies: vec![copy.clone(), copy], orphaned: Default::default(),
        mount_summary: crate::bigpicture::system::hardware_info::StorageMountSummary { total_bytes: 100,
            available_bytes: 40, ..Default::default() },
        verified_removable_mount: None,
    };
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let mut rows = Vec::new();
        let cards = append_first_observed_rows(&mut rows, ui.ctx(), &key, &entry, true, Default::default(), &Default::default());
        let capacity = root_capacity(ui.ctx(), &key).expect("first measured capacity");
        assert_eq!(capacity.values, [None, None, None, None, None, Some(40)]);
        assert_eq!(capacity.total, Some(100));
        assert!(matches!(rows.first(), Some(Row::StorageBar { segments, .. }) if segments.is_empty()));
        assert_eq!(rows.len(), 3, "one bar, shared sort/count and one deduplicated passive copy");
        assert!(matches!(&rows[1], Row::Choice { key: row_key, note, .. }
            if row_key == &root_sort_row_key(&key) && note.contains(t!("Scanning…"))));
        assert_eq!(cards.len(), 1);
        assert!(matches!(&rows[2], Row::Info { label, value } if label == "Fixture app"
            && value == &cards[0].row_key()));
        assert!(cards[0].total.contains(ui::bytes(10).as_str()));
        assert!(!cards[0].total.contains(ui::bytes(1010).as_str()));
        assert_eq!(cards[0].facts, vec![StorageFact::Status(t!("Scanning…").into())]);
        assert!(rows.iter().all(|r| !matches!(r, Row::Button{..})));
        let mut wrong = key.clone();
        wrong.root = PathBuf::from("/fixture/replacement");
        assert!(append_first_observed_rows(&mut Vec::new(), ui.ctx(), &wrong, &entry, true, Default::default(), &Default::default()).is_empty());
        assert!(root_capacity(ui.ctx(), &key).is_none(), "wrong selected root retires same-pass paint");
    });
    crate::test_textures::finish_frame(&ctx, &mut output);
}

#[cfg(test)]
pub(super) fn append_observed_rows(
    out: &mut Vec<super::Row>, ctx: &egui::Context, selected: &ReadOnlyLibrarySelection,
    snapshot: VolumeSnapshot<'_>,
    copy_row: fn(&StorageCopyRow) -> super::Act,
) -> bool {
    append_measured_rows(out, ctx, selected, snapshot, &[], copy_row, Default::default(), &Default::default())
}

#[cfg(test)]
pub(super) fn append_measured_rows(
    out: &mut Vec<super::Row>, ctx: &egui::Context, selected: &ReadOnlyLibrarySelection,
    snapshot: VolumeSnapshot<'_>, media: &[StorageMediaRow], copy_row: fn(&StorageCopyRow) -> super::Act,
    titles: storage_top_apps::VolumeTitles<'_>, played: &storage_top_apps::PlayedDates,
) -> bool {
    append_observed_rows_phase(out, ctx, selected, snapshot, copy_row, titles, false, media, played,
        None, |row| super::Row::Info { label: row.action.label().into(), value: row.value() })
}

#[cfg(test)]
pub(super) fn append_retained_rows(
    out: &mut Vec<super::Row>, ctx: &egui::Context, selected: &ReadOnlyLibrarySelection,
    snapshot: VolumeSnapshot<'_>, copy_row: fn(&StorageCopyRow) -> super::Act,
    titles: storage_top_apps::VolumeTitles<'_>, played: &storage_top_apps::PlayedDates,
) -> bool {
    append_observed_rows_phase(out, ctx, selected, snapshot, copy_row, titles, true, &[], played,
        None, |_| unreachable!("retained projection has no media actions"))
}

pub(super) fn append_observed_rows_phase(
    out: &mut Vec<super::Row>, ctx: &egui::Context, selected: &ReadOnlyLibrarySelection,
    snapshot: VolumeSnapshot<'_>, copy_row: fn(&StorageCopyRow) -> super::Act,
    titles: storage_top_apps::VolumeTitles<'_>, retained: bool,
    media: &[StorageMediaRow], played: &storage_top_apps::PlayedDates,
    projection: Option<&CopyProjection<'_>>, mut media_row: impl FnMut(&StorageMediaRow) -> super::Row,
) -> bool {
    use super::Row;

    // A new projection replaces the preceding capacity witness even when
    // the selected volume is unavailable or lacks an attested mount. Do not
    // leave a same-pass bar for the previous view behind.
    clear_root_capacity(ctx);
    let entry = match observed_volume(selected, snapshot) {
        Ok(entry) => entry,
        Err(issue) => {
            out.push(Row::Info {
                label: t!("Storage volume").into(),
                value: storage_issue_label(issue).into(),
            });
            return false;
        }
    };
    let account = snapshot.volume_usage();
    let (view, usage) = volume_detail(entry, snapshot, Default::default(), |_| String::new());
    let values = usage.categories(media, true);
    let total = match account {
        Some(volume) => measured_volume_capacity(volume).map(|c| c.total),
        None => observed_capacity(entry).and_then(|(_, total)| total),
    };
    if let Some(volume) = selected.volume() {
        let capacity = RootCapacity {
            volume: volume.clone(), frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr(),
            values, total,
        };
        store_root_capacity(ctx, capacity);
    }
    let description = usage_labels().into_iter().zip(values).map(|(label, size)| {
        let size = size.map(usage_bytes).unwrap_or_else(|| t!("Unknown").into());
        format!("{label} {size}")
    }).collect::<Vec<_>>().join(" · ");
    out.push(Row::StorageBar {
        label: view.library, detail: description,
        segments: total.map_or_else(Vec::new, |total| volume_segments(values, total)),
    });

    if usage.inventory_unknown {
        out.push(Row::Info { label: t!("Installed games").into(), value: t!("Unknown").into() });
        out.extend(media.iter().map(&mut media_row));
        return true;
    }
    let media_count = media.iter().filter(|r| r.rank_bytes().is_some()).count();
    let order = append_root_order(out, ctx, selected, view.games.len() + media_count,
        usage.omitted_copies, retained, false, !played.is_empty());
    let mut games = view.games;
    titles.sort(&mut games, order, played);
    let shared = projection.filter(|p| std::ptr::eq(p.entry, entry));
    let local = shared.is_none().then(|| CopyProjection::new(entry));
    append_ranked_volume_items(out, games, media, order, |game| {
        let copy = match shared {
            Some(index) => index.get(game.app_id),
            None => local.as_ref().and_then(|index| index.get(game.app_id)),
        };
        let Some(copy) = copy else {
            // An exact accounted secondary root can display its copies but
            // cannot grant the legacy Inspect/Manage action or publish cards.
            return Row::Info { label: game.name, value: list_amount(game.bytes) };
        };
        let target = StorageCopyRow {
            volume: selected.clone(), app_id: copy.app_id, install_dir: copy.install_dir.clone(),
        };
        Row::Button {
            key: target.row_key(), icon: icons::DRIVES,
            label: format!("{} · {}", game.name, list_amount(game.bytes)),
            danger: false, checked: false,
            act: copy_row(&target),
        }
    }, media_row);
    true
}

/// Input games are already sorted by the selected, localized game order.
/// Only independently measured occupied bytes enter a size comparison.
fn append_ranked_volume_items<R>(out: &mut Vec<R>, games: Vec<GameLine>,
    media: &[StorageMediaRow], order: storage_top_apps::RootOrder,
    mut game_row: impl FnMut(GameLine) -> R, mut media_row: impl FnMut(&StorageMediaRow) -> R)
{
    use storage_top_apps::RootOrder;
    if !matches!(order, RootOrder::Largest | RootOrder::Smallest) {
        out.extend(games.into_iter().map(game_row));
        out.extend(media.iter().map(media_row));
        return;
    }
    let largest = order == RootOrder::Largest;
    // Stable sort of the small list of measured media; existing game order wins
    // cross-kind ties. No new ordering or actions attach to disabled/unknown rows.
    let mut measured: Vec<_> = media.iter().filter_map(|r| r.rank_bytes().map(|size| (size, r))).collect();
    measured.sort_by(|a,b| if largest { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) });
    let mut measured = measured.into_iter().peekable();
    for game in games {
        while let Some((_, row)) = measured.next_if(|(size,_)| {
            if largest { *size > game.bytes } else { *size < game.bytes }
        }) {
            out.push(media_row(row));
        }
        out.push(game_row(game));
    }
    out.extend(measured.map(|(_, row)| media_row(row)));
    out.extend(media.iter().filter(|r| r.rank_bytes().is_none()).map(media_row));
}

fn root_order_caption(order: storage_top_apps::RootOrder, has_played: bool) -> String {
    if order == storage_top_apps::RootOrder::LastPlayed && !has_played {
        // Selecting the preference still works. Do not falsely imply that
        // unknown dates form a measured recent-play order.
        format!("{} · {}", order.label(), t!("Unknown"))
    } else {
        order.label().to_owned()
    }
}

fn append_root_order(out: &mut Vec<super::Row>, ctx: &egui::Context, selected: &ReadOnlyLibrarySelection,
    count: usize, omitted_copies: usize, retained: bool, first: bool, has_played: bool) -> storage_top_apps::RootOrder
{
    use super::{Row, choice, keyed_menu_step};
    use storage_top_apps::RootOrder;
    let path = selected.root();
    let key = sort_id(path).with(("root-order", selected.volume().map(|k| &k.mount)));
    // The legacy root has no attested selected volume for played dates.
    // Preserve its prior modes; the Steam root is the new production surface.
    let order_count = if selected.volume().is_some() { RootOrder::ALL.len() } else { 3 };
    let order = ctx.data(|d| d.get_temp::<RootOrder>(key))
        .filter(|order| order.index() < order_count).unwrap_or_default();
    let title = if retained || first {
        format!("{} {count} · {}", t!("Items"), t!("Scanning…"))
    } else {
        format!("{} {count}", t!("Items"))
    };
    // A single verified item still has a useful sort preference for the
    // same physical root; avoid swapping the header geometry mid-scan.
    if count > 1 || (count == 1 && selected.volume().is_some()) {
        let volume = selected.volume().cloned();
        let row_key = volume.as_ref().map_or_else(|| entry_key(path) + "-sort", root_sort_row_key);
        let options = RootOrder::ALL.into_iter().take(order_count).map(|option| {
            let mut option_key = root_sort_phase_option_key(volume.as_ref(), option.index(), retained);
            if first { option_key.push_str("-first"); }
            (option_key, root_order_caption(option, has_played))
        }).collect::<Vec<_>>();
        out.push(choice(row_key, t!("Sort"), &title, root_order_caption(order, has_played),
            order.index() == 0, order.index() + 1 == order_count,
            keyed_menu_step(options, Some(order.index()), move |bp, f, ctx, change| {
                if volume.as_ref().is_some_and(|v| {
                    if first { !super::downloads::storage_first_sort_current(bp, f, ctx, v) }
                    else { !super::downloads::storage_root_sort_current(bp, f, ctx, v, retained) }
                }) { return; }
                let index = change.index(order_count, order.index());
                ctx.data_mut(|d| d.insert_temp(key, RootOrder::ALL[index]));
                ctx.request_repaint();
            })));
    } else {
        let value = if count > 0 { String::new() }
            else if omitted_copies > 0 { t!("Duplicate or unknown entries").into() }
            else { t!("None found").into() };
        out.push(Row::Info { label: title, value });
    }
    order
}

fn storage_issue_label(issue: VolumeIssue) -> &'static str {
    match issue {
        VolumeIssue::Scanning => t!("Scanning…"),
        VolumeIssue::Expired => t!("Storage changed"),
        VolumeIssue::Unavailable => t!("Unavailable"),
        VolumeIssue::RootMissing => t!("Drive unavailable"),
        VolumeIssue::Duplicate => t!("Duplicate library entries"),
    }
}

#[cfg(test)]
pub(super) fn observed_view_for_test(
    selected: &ReadOnlyLibrarySelection, snapshot: VolumeSnapshot<'_>,
    summarize: impl FnOnce(&StorageEntry) -> String,
) -> Option<DetailView> {
    let (mut view, _) = observed_detail(selected, snapshot, summarize).ok()?;
    view.games.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.app_id.cmp(&b.app_id)));
    Some(view)
}

/// A copy ticket reviewed on another mount must not become valid just
/// because that mount exposes the same app and installation spelling.
fn copy_matches_volume(copy: &StorageCopyRow, selected: &ReadOnlyLibrarySelection) -> bool {
    match (copy.volume.volume(), selected.volume()) {
        (Some(previous), Some(current)) => previous.same_instance(current)
            && previous.receipt <= current.receipt,
        (None, None) => copy.volume == *selected, // legacy exact-receipt inspection only
        _ => false,
    }
}

fn admitted_detail_copy(
    selected: &ReadOnlyLibrarySelection, entry: &StorageEntry, snapshot: VolumeSnapshot<'_>,
    copy: &StorageCopyRow,
) -> bool {
    entry_is_observed(entry)
        && snapshot.copy_inventory().is_none_or(|complete| complete && entry.breakdown.games_bytes > 0)
        && observed_detail_copy(selected, entry, copy)
}

/// Frame-local display inputs only. Neither the localized catalog nor the
/// cached media witness can admit an action or change storage identity.
#[derive(Clone, Copy, Default)]
pub(super) struct DetailPresentation<'a> {
    titles: storage_top_apps::VolumeTitles<'a>,
    title_generation: (Option<u64>, u64, u64, bool, Option<(u64, u64)>),
    copy_media_verified: bool,
    accounted_media_mismatch: bool,
}

impl<'a> DetailPresentation<'a> {
    pub(super) fn current(state: &'a client::State, apps_rev: u64, steam: bool,
        copy_media_verified: bool) -> Self
    {
        let titles = storage_top_apps::VolumeTitles::current(state, steam);
        Self {
            titles,
            title_generation: (crate::offline_ui::session_owner(state), state.launch_epoch, apps_rev,
                steam, titles.kind_receipt),
            copy_media_verified,
            accounted_media_mismatch: false,
        }
    }

    pub(super) fn with_media_agreement(mut self, aligned: bool) -> Self {
        self.accounted_media_mismatch = !aligned;
        self
    }

    fn usage(self, usage: VolumeUsage, copy: Option<&StorageCopyRow>) -> VolumeUsage {
        usage.for_live_media(!self.accounted_media_mismatch && (copy.is_none() || self.copy_media_verified))
    }
}

fn presented_volume_detail(
    selected: &ReadOnlyLibrarySelection, entry: &StorageEntry, snapshot: VolumeSnapshot<'_>,
    copy: Option<&StorageCopyRow>, titles: storage_top_apps::VolumeTitles<'_>,
    summarize: impl FnOnce(&StorageEntry) -> String,
) -> (DetailView, VolumeUsage) {
    // Reuse the exact volume accounting and duplicate/unknown semantics on a
    // cold build, then retain only the admitted copy. No full inventory,
    // residual, or runtime projection is rebuilt on a stable selected frame.
    let (mut view, mut usage) = volume_detail(entry, snapshot, titles, summarize);
    usage.read_only = selected.volume()
        .is_some_and(|key| super::downloads::mountinfo_line_is_read_only(&key.mount.mount));
    if let Some(copy) = copy {
        view.games.retain(|game| game.app_id == copy.app_id);
        usage.residue = None;
    }
    for game in &mut view.games { titles.apply(game.app_id, &mut game.name); }
    retain_colliding_game_kinds(&mut view.games);
    (view, usage)
}

#[derive(Clone)]
struct DetailVisitProjection {
    selected: ReadOnlyLibrarySelection,
    copy: Option<StorageCopyRow>,
    title_generation: (Option<u64>, u64, u64, bool, Option<(u64, u64)>),
    visit: Id,
    frame: u64,
    entry: usize,
    accounting: VolumeStorageUsage,
    complete: bool,
    runtimes_key: Id,
    language: &'static str,
    content: Arc<(DetailView, VolumeUsage, Id)>,
}

fn detail_projection_key(ctx: &egui::Context) -> Id {
    Id::unique(("storage-detail-observed-projection", ctx.viewport_id()))
}

fn retire_detail_projection(ctx: &egui::Context) {
    let key = detail_projection_key(ctx);
    let geometry_key = detail_geometry_key(ctx);
    ctx.data_mut(|data| {
        if let Some(last) = data.get_temp::<DetailVisitProjection>(key) {
            let sort = sort_id(last.selected.root()).with(last.selected.row_id());
            data.remove::<(u64, DetailOrder)>(sort.with(last.visit).with("order"));
        }
        data.remove::<DetailVisitProjection>(key);
        data.remove::<(Id, Arc<MeasuredStorageGames>)>(geometry_key);
    });
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw_observed_fixture(
    ui: &Ui, focus: &mut Focus, clip: Rect, origin: f32, s: f32, text: f32, active: bool,
    selected: &ReadOnlyLibrarySelection, snapshot: VolumeSnapshot<'_>,
    copy: Option<&StorageCopyRow>, can_manage: bool, media: &[StorageMediaRow],
    summarize: impl FnOnce(&StorageEntry) -> String,
) -> BodyResult {
    draw_observed(ui, focus, clip, origin, s, text, active, selected, snapshot, copy,
        can_manage, media, summarize, None, DetailPresentation::default())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_observed(
    ui: &Ui, focus: &mut Focus, clip: Rect, origin: f32, s: f32, text: f32, active: bool,
    selected: &ReadOnlyLibrarySelection, snapshot: VolumeSnapshot<'_>,
    copy: Option<&StorageCopyRow>, can_manage: bool, media: &[StorageMediaRow],
    summarize: impl FnOnce(&StorageEntry) -> String, visit: Option<Id>, presentation: DetailPresentation<'_>,
) -> BodyResult {
    let observed = observed_volume(selected, snapshot).and_then(|entry| {
        if copy.is_none_or(|copy| admitted_detail_copy(selected, entry, snapshot, copy)) {
            Ok(entry)
        } else {
            Err(VolumeIssue::Unavailable)
        }
    });
    if let (Ok(entry), Some(visit), VolumeSnapshot::Accounted { usage: accounting, app_usage_complete, runtimes, .. })
        = (observed, visit, snapshot)
        && selected.volume().is_some() && active && ui.is_enabled()
    {
        // The host only issues Accounted after validating the live probe and
        // exact mount. Its receipt changes on every immutable cache publication.
        // Recheck authorization above even on a hit; this is only paint data.
        let ctx = ui.ctx();
        let key = detail_projection_key(ctx);
        let frame = ctx.cumulative_frame_nr();
        let entry_address = std::ptr::from_ref(entry) as usize;
        let runtimes_key = Id::new(runtimes);
        let language = i18n::language().code();
        let current = ctx.data(|data| data.get_temp::<DetailVisitProjection>(key));
        if let Some(cache) = current.as_ref().filter(|cache| cache.visit != visit
            || cache.selected != *selected || cache.copy.as_ref() != copy)
        {
            let sort = sort_id(cache.selected.root()).with(cache.selected.row_id());
            ctx.data_mut(|data| {
                data.remove::<(u64, DetailOrder)>(sort.with(cache.visit).with("order"));
            });
        }
        let stored = current.filter(|cache| frame >= cache.frame && frame - cache.frame <= 1
            && cache.visit == visit && cache.selected == *selected && cache.copy.as_ref() == copy
            && cache.entry == entry_address && cache.accounting == accounting
            && cache.complete == app_usage_complete && cache.runtimes_key == runtimes_key
            && cache.title_generation == presentation.title_generation && cache.language == language);
        let stored = if let Some(mut cache) = stored {
            cache.frame = frame;
            cache
        } else {
            // A same-visit accounting/locale change rebuilds geometry but
            // does not reset the user's order. Recovery or Back retires it.
            let geometry_key = detail_geometry_key(ctx);
            ctx.data_mut(|data| {
                data.remove::<(Id, Arc<MeasuredStorageGames>)>(geometry_key);
            });
            #[cfg(test)]
            record_detail_work(0);
            let (view, usage) = presented_volume_detail(selected, entry, snapshot, copy, presentation.titles, summarize);
            // A visually identical row after an owner/login/locale edge is
            // still a new presentation; retire any contact from the old scope.
            let contents = Id::unique((&view.library, &view.summary, &view.games,
                presentation.title_generation, language, copy.map(StorageCopyRow::row_id)));
            DetailVisitProjection {
                selected: selected.clone(), copy: copy.cloned(), title_generation: presentation.title_generation,
                visit, frame, entry: entry_address, accounting, complete: app_usage_complete,
                runtimes_key, language, content: Arc::new((view, usage, contents)),
            }
        };
        let content = Arc::clone(&stored.content);
        ctx.data_mut(|data| data.insert_temp(key, stored));
        let result = draw_detail(ui, focus, clip, origin, s, text, active, selected.root(),
            Some(&content.0), Some(presentation.usage(content.1, copy)), None,
            copy.filter(|_| can_manage && selected.volume().is_some()),
            copy.is_none().then_some((selected, media)),
            Some(selected.row_id()), Some((visit, content.2)));
        if result.back { retire_detail_projection(ctx); }
        return result;
    }
    retire_detail_projection(ui.ctx());
    match observed {
        Ok(entry) => {
            let (view, usage) = presented_volume_detail(selected, entry, snapshot, copy, presentation.titles, summarize);
            draw_detail(ui, focus, clip, origin, s, text, active, selected.root(), Some(&view),
                Some(presentation.usage(usage, copy)), None, copy.filter(|_| can_manage && selected.volume().is_some()),
                if copy.is_none() { Some((selected, media)) } else { None }, Some(selected.row_id()), None)
        }
        Err(issue) => draw_detail(ui, focus, clip, origin, s, text, active, selected.root(),
            None, None, Some(issue), None, None, Some(selected.row_id()), None),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DetailOrder {
    #[default]
    Largest,
    Smallest,
}

impl DetailOrder {
    fn next(self) -> Self {
        match self { Self::Largest => Self::Smallest, Self::Smallest => Self::Largest }
    }

    fn label(self) -> &'static str {
        match self { Self::Largest => t!("Largest first"), Self::Smallest => t!("Smallest first") }
    }
}

/// Sort only the rendered index projection. Do not alter the received cache,
/// conflate multiple libraries, or use the mutable display ordinal as focus ID.
fn ordered_games(games: &[GameLine], order: DetailOrder) -> Vec<usize> {
    let mut indices = (0..games.len()).collect::<Vec<_>>();
    indices.sort_by(|&a, &b| {
        let size = match order {
            DetailOrder::Largest => games[b].bytes.cmp(&games[a].bytes),
            DetailOrder::Smallest => games[a].bytes.cmp(&games[b].bytes),
        };
        size.then(games[a].app_id.cmp(&games[b].app_id)).then(a.cmp(&b))
    });
    indices
}

fn sort_id(root: &Path) -> Id {
    Id::unique(("bp-storage-details-sort", entry_key(root)))
}

fn game_focus_id(root: &Path, game: &GameLine, _source_index: usize) -> Id {
    // The index is a paint locator, never the identity of a read-only copy.
    Id::unique(("bp-storage-details-game", entry_key(root), game.app_id))
}

fn remembered_order(ui: &Ui, id: Id, frame: u64) -> DetailOrder {
    ui.ctx().data(|data| data.get_temp::<(u64, DetailOrder)>(id))
        .filter(|&(last, _)| last == frame || last.checked_add(1) == Some(frame))
        .map_or(DetailOrder::Largest, |(_, order)| order)
}

/// Presentation only; never use this label as a selection key.
fn compact_library_label(path: &Path, full: &str, fits: bool) -> String {
    if fits { return full.to_owned(); }
    let volume = path.strip_prefix("/run/media").ok()
        .and_then(|rest| rest.iter().nth(1))
        .or_else(|| path.file_name())
        .and_then(|part| part.to_str())
        .filter(|name| !name.is_empty() && *name != full);
    volume.map_or_else(|| full.to_owned(), |name| format!("{name} ({full})"))
}


pub(super) fn storage_text_galley(p: &Painter, label: &str, font: FontId, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple(label.to_owned(), font, Color32::PLACEHOLDER, width.max(1.0));
    // A device label, path or translated value may be one unbroken token.
    let galley = p.layout_job(job.clone());
    if galley.size().x <= width.max(1.0) {
        return galley;
    }
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

/// Measured read-only fallback for storage surfaces without a native
/// selected-volume painter. Both the mount name and complete legend scroll
/// with the card instead of being truncated to one line.
pub(super) struct StorageFallbackLayout {
    pub(super) height: f32,
    inset: f32,
    gap: f32,
    bar_height: f32,
    title: Arc<Galley>,
    legend: Arc<Galley>,
}

impl StorageFallbackLayout {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        p: &Painter, width: f32, floor: f32, inset: f32, gap: f32,
        bar_height: f32, label: &str, detail: &str, title_font: FontId, detail_font: FontId,
    ) -> Self {
        let inset = inset.clamp(0.0, width.max(0.0) * 0.2);
        let inner = (width - 2.0 * inset).max(1.0);
        let title = storage_text_galley(p, label, title_font, inner);
        let legend = storage_text_galley(p, detail, detail_font, inner);
        let height = floor.max(title.size().y.ceil() + legend.size().y.ceil() + bar_height + 4.0 * gap);
        Self { height, inset, gap, bar_height, title, legend }
    }

    pub(super) fn bar_rect(&self, card: Rect) -> Rect {
        let height = self.title.size().y.ceil() + self.legend.size().y.ceil() + self.bar_height + 2.0 * self.gap;
        let x = card.left() + self.inset;
        let y = card.center().y - height / 2.0 + self.title.size().y.ceil() + self.gap;
        Rect::from_min_size(pos2(x, y), egui::vec2((card.width() - 2.0 * self.inset).max(1.0), self.bar_height))
    }

    pub(super) fn paint_text(&self, p: &Painter, card: Rect, label: Color32, detail: Color32) {
        let bar = self.bar_rect(card);
        let p = p.with_clip_rect(card.intersect(p.clip_rect()));
        p.galley(pos2(bar.left(), bar.top() - self.gap - self.title.size().y.ceil()),
            Arc::clone(&self.title), label);
        p.galley(pos2(bar.left(), bar.bottom() + self.gap), Arc::clone(&self.legend), detail);
    }
}

/// At the normal width keep the classic label/value alignment. On a narrow
/// body the same row stacks the complete strings instead of truncating them.
/// V owns the insets, floors and icon; only the measured text uses T.
struct StorageRowLayout {
    label: Arc<Galley>,
    value: Option<Arc<Galley>>,
    icon: Option<Arc<Galley>>,
    inset: f32,
    gap: f32,
    stacked: bool,
}

impl StorageRowLayout {
    fn new(
        p: &Painter, span: Rangef, s: f32, text: f32,
        label: &str, value: &str, icon: Option<&str>,
    ) -> Self {
        let width = (span.max - span.min).max(0.0);
        let inset = (14.0 * s).min(width * 0.18);
        let gap = 8.0 * s;
        let inner = (width - inset * 2.0).max(1.0);
        let icon = icon.map(|glyph| p.layout_no_wrap(
            glyph.to_owned(), w::font(SpTypography::ACTIVITY_META * s), Color32::PLACEHOLDER,
        ));
        let content = (inner - icon.as_ref().map_or(0.0, |g| g.size().x + gap)).max(1.0);
        let label_font = settings_paint::with_text_scale(w::font(SpTypography::FIELD_LABEL * s), text);
        let value_font = settings_paint::with_text_scale(w::font(SpTypography::ACTIVITY_META * s), text);
        let unwrapped_label = p.layout_no_wrap(label.to_owned(), label_font.clone(), Color32::PLACEHOLDER);
        let unwrapped_value = (!value.is_empty()).then(||
            p.layout_no_wrap(value.to_owned(), value_font.clone(), Color32::PLACEHOLDER));
        let stacked = unwrapped_value.as_ref()
            .is_some_and(|g| unwrapped_label.size().x + gap + g.size().x > content);
        let label = if unwrapped_label.size().x <= content { unwrapped_label }
            else { storage_text_galley(p, label, label_font, content) };
        let value = unwrapped_value.map(|g| if g.size().x <= content { g }
            else { storage_text_galley(p, value, value_font, content) });
        Self { label, value, icon, inset, gap, stacked }
    }

    fn height(&self, floor: f32, s: f32) -> f32 {
        let label = self.label.size().y.ceil();
        let value = self.value.as_ref().map_or(0.0, |g| g.size().y.ceil());
        let text = if self.stacked { label + value + 4.0 * s } else { label.max(value) };
        let icon = self.icon.as_ref().map_or(0.0, |g| g.size().y.ceil());
        floor.max(text.max(icon) / s + 12.0)
    }

    fn paint(&self, painter: &Painter, rect: Rect, focused: bool, action: bool, s: f32) {
        let visible = rect.intersect(painter.clip_rect());
        if !visible.is_positive() { return; }
        let p = painter.with_clip_rect(visible);
        let label_color = if focused && action { SpPalette::HIGH_EMPHASIS }
            else if action { SpPalette::FIELD_LABEL } else { SpPalette::GREYNEUTRAL_12 };
        let value_color = if action && !focused { SpPalette::GREYNEUTRAL_11 } else { SpPalette::HIGH_EMPHASIS };
        let left = rect.left() + self.inset;
        let right = rect.right() - self.inset;
        let center = rect.center().y;
        let paint = |galley: &Arc<Galley>, anchor: Align2, at: Pos2, color| {
            p.galley(anchor.anchor_size(at, galley.size()).min, Arc::clone(galley), color);
        };
        let reserved = self.icon.as_ref().map_or(0.0, |g| {
            paint(g, Align2::RIGHT_CENTER, pos2(right, center), value_color);
            g.size().x + self.gap
        });
        if self.stacked && let Some(value) = &self.value {
            let label_h = self.label.size().y.ceil();
            let gap = 4.0 * s;
            let top = center - (label_h + gap + value.size().y.ceil()) * 0.5;
            paint(&self.label, Align2::LEFT_TOP, pos2(left, top), label_color);
            paint(value, Align2::LEFT_TOP, pos2(left, top + label_h + gap), value_color);
        } else {
            paint(&self.label, Align2::LEFT_CENTER, pos2(left, center), label_color);
            if let Some(value) = &self.value {
                paint(value, Align2::RIGHT_CENTER, pos2(right - reserved, center), value_color);
            }
        }
        p.line_segment(
            [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
            Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn action(
        &self, ui: &Ui, focus: &mut Focus, p: &Painter,
        id: Id, rect: Rect, hit_clip: Rect, s: f32,
    ) -> bool {
        let hit = focus.item(ui, id, rect, hit_clip, Place::Page);
        if let Some(response) = hit.response {
            let _ = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let radius = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
        if hit.focused {
            focus.hide_ring();
            p.rect_filled(rect, radius, SpPalette::GREYNEUTRAL_8);
            let high_contrast = ui.ctx().data(|data| data
                .get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
            if high_contrast {
                p.rect_stroke(rect, radius, Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
                    StrokeKind::Inside);
            }
        } else if hit.glow.is_finite() && hit.glow > 0.01 {
            p.rect_filled(rect, radius, SpPalette::GREYNEUTRAL_8.gamma_multiply(hit.glow.clamp(0.0, 1.0) * 0.45));
        }
        self.paint(p, rect, hit.focused, true, s);
        hit.activated
    }
}

/// Rows expose the existing received inventory only. The sorting action is
/// presentation-local and never dispatches a storage, mount or app mutation.
/// The only host transition returned by this read-only child remains Back.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw(
    ui: &Ui, focus: &mut Focus, clip: Rect, origin: f32, s: f32,
    active: bool, requested_root: &Path, view: Option<&DetailView>,
) -> BodyResult {
    let text = settings_paint::text_scale_factor(settings_paint::native_text_scale_pct(ui.ctx()));
    draw_detail(ui, focus, clip, origin, s, text, active, requested_root, view, None, None, None, None, None, None)
}

// One viewer-local paint stamp: only layout continuity, never ownership or
// evidence that a volume is usable. Do not carry it across receipt or view gaps.
#[derive(Clone, Copy)]
struct StorageDetailPaint {
    frame: u64,
    scope: Id,
    recovery: bool,
    clip: Rect,
    scale: f32,
    text: f32,
    resumed: bool,
    reflowed: bool,
    layout: Id,
    origin: f32,
    blocked: bool,
    held_pointer: bool,
}

#[allow(clippy::too_many_arguments)]
fn storage_detail_paint(
    ctx: &egui::Context, scope: Id, recovery: bool, clip: Rect, scale: f32, text: f32,
    layout: Id, origin: f32, down: bool, edge: bool,
) -> (bool, bool, bool) {
    let frame = ctx.cumulative_frame_nr();
    let id = Id::unique(("storage-details-paint", ctx.viewport_id()));
    ctx.data_mut(|data| {
        let last = data.get_temp::<StorageDetailPaint>(id);
        let adjacent = last.filter(|p| frame >= p.frame && frame.saturating_sub(p.frame) <= 1);
        let previous = adjacent.filter(|p| p.scope == scope);
        // A covered or absent pass does not keep old contact evidence alive.
        let replaced = last.is_some() && previous.is_none();
        let resumed = replaced || (!recovery && previous.is_some_and(|p|
            p.recovery || (p.frame == frame && p.resumed)));
        let changed = replaced || previous.is_some_and(|p| p.recovery != recovery
            || p.clip != clip || p.scale != scale || p.text != text || p.layout != layout);
        let reflowed = !recovery && previous.is_some_and(|p| !p.recovery &&
            (changed || (p.frame == frame && p.reflowed)));
        let pointer_motion = (down || edge) && adjacent.is_some_and(|p| p.origin != origin);
        let mut held_pointer = last.is_some_and(|p| p.held_pointer)
            || ((changed || pointer_motion) && (down || edge));
        let blocked = changed || pointer_motion || (held_pointer && (down || edge))
            || adjacent.is_some_and(|p| p.frame == frame && p.blocked);
        if !down && !edge { held_pointer = false; }
        data.insert_temp(id, StorageDetailPaint { frame, scope, recovery, clip, scale, text,
            resumed, reflowed, layout, origin, blocked, held_pointer });
        (resumed, reflowed, blocked)
    })
}

struct MeasuredStorageGame {
    before: f32,
    after: f32,
    source: usize,
    focus: Option<Id>,
}

struct MeasuredStorageGames {
    rows: Vec<MeasuredStorageGame>,
    // Only unambiguous IDs get stops. Adjacent focusable rows need not be
    // adjacent array entries when several duplicate IDs are in the view.
    stops: Vec<usize>,
    by_id: std::collections::HashMap<Id, usize>,
    end: f32,
}

fn detail_geometry_key(ctx: &egui::Context) -> Id {
    Id::unique(("storage-detail-measured-games", ctx.viewport_id()))
}

#[cfg(test)]
thread_local! {
    static DETAIL_WORK: std::cell::Cell<[usize; 4]> = const { std::cell::Cell::new([0; 4]) };
}
#[cfg(test)]
fn record_detail_work(kind: usize) {
    DETAIL_WORK.with(|work| {
        let mut counts = work.get();
        counts[kind] += 1;
        work.set(counts);
    });
}
/// Content builds, game-row measurements/layouts, focus registrations, painted rows.
#[cfg(test)]
pub(super) fn take_detail_work() -> [usize; 4] {
    DETAIL_WORK.with(|work| work.replace([0; 4]))
}

#[cfg(test)]
pub(super) fn test_detail_geometry(ctx: &egui::Context) -> Option<(usize, f32, Option<Id>)> {
    ctx.data(|data| data.get_temp::<(Id, Arc<MeasuredStorageGames>)>(detail_geometry_key(ctx)))
        .map(|(_, measured)| (measured.rows.len(), measured.end,
            measured.stops.last().and_then(|&last| measured.rows[last].focus)))
}

#[cfg(test)]
pub(super) fn test_detail_full_extent(ui: &Ui) -> Option<bool> {
    let ctx = ui.ctx();
    let (projection, paint) = ctx.data(|data| Some((
        data.get_temp::<DetailVisitProjection>(detail_projection_key(ctx))?,
        data.get_temp::<StorageDetailPaint>(Id::unique(("storage-details-paint", ctx.viewport_id())))?,
    )))?;
    let mut focus = Focus::default();
    // Run the previous full-list draw with the very same pane and measured
    // text settings; do not use the new prefix to derive the expected extent.
    let baseline = draw_detail(ui, &mut focus, paint.clip, paint.origin, paint.scale, paint.text,
        false, projection.selected.root(), Some(&projection.content.0), Some(projection.content.1),
        None, None, Some((&projection.selected, &[])), None, None);
    let (_, end, _) = test_detail_geometry(ctx)?;
    Some(baseline.next_y == paint.origin + end)
}

impl MeasuredStorageGames {
    #[allow(clippy::too_many_arguments)]
    fn measure(games: &[GameLine], order: DetailOrder, root: &Path, scope: impl Fn(Id) -> Id,
        layout: impl Fn(&str, &str, Option<&str>) -> StorageRowLayout, span: Rangef,
        mut y: f32, s: f32) -> Self
    {
        let mut counts = std::collections::HashMap::new();
        for game in games { *counts.entry(game.app_id).or_insert(0usize) += 1; }
        let mut rows = Vec::with_capacity(games.len());
        let mut stops = Vec::with_capacity(games.len());
        let mut by_id = std::collections::HashMap::with_capacity(games.len());
        for source in ordered_games(games, order) {
            let game = &games[source];
            #[cfg(test)]
            record_detail_work(1);
            let field = layout(&game.name, &game.detail_value(), None);
            let after = super::settings_detail_row(span, y, field.height(58.0, s), s).bottom();
            let focus = (game.app_id != 0 && counts.get(&game.app_id) == Some(&1))
                .then(|| scope(game_focus_id(root, game, source)));
            if let Some(id) = focus {
                by_id.insert(id, stops.len());
                stops.push(rows.len());
            }
            rows.push(MeasuredStorageGame { before: y, after, source, focus });
            y = after;
        }
        Self { rows, stops, by_id, end: y }
    }

    fn visible_and_neighbors(&self, clip: Rect, origin: f32, current: Option<Id>) -> Vec<usize> {
        // Test the translated bounds directly to use the same rounding as paint.
        let first = self.rows.partition_point(|row| row.after + origin <= clip.top());
        let last = self.rows.partition_point(|row| row.before + origin < clip.bottom());
        let mut indices: Vec<_> = (first..last).collect();
        let before = self.stops.partition_point(|&i| i < first);
        let after = self.stops.partition_point(|&i| i < last);
        indices.extend_from_slice(&self.stops[before.saturating_sub(1)..before]);
        indices.extend_from_slice(&self.stops[after..(after + 1).min(self.stops.len())]);
        if let Some(&at) = current.as_ref().and_then(|id| self.by_id.get(id)) {
            // A wheel scroll can leave logical controller focus far away.
            // Preserve its exact geometry and each actual directional neighbor.
            indices.extend_from_slice(&self.stops[at.saturating_sub(1)..(at + 2).min(self.stops.len())]);
        } else {
            // The header/sort's next list target is always the first stop.
            indices.extend(self.stops.first().copied());
        }
        indices.sort_unstable();
        indices.dedup();
        indices
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_detail(
    ui: &Ui, focus: &mut Focus, clip: Rect, origin: f32, s: f32, text: f32,
    active: bool, requested_root: &Path, view: Option<&DetailView>,
    usage: Option<VolumeUsage>, issue: Option<VolumeIssue>, management: Option<&StorageCopyRow>,
    media: Option<(&ReadOnlyLibrarySelection, &[StorageMediaRow])>,
    receipt_scope: Option<Id>,
    projected_visit: Option<(Id, Id)>,
) -> BodyResult {
    let clip = clip.intersect(ui.clip_rect());
    if !clip.is_positive() {
        return BodyResult { next_y: origin, back: false, manage: false, media: None };
    }
    let span = clip.x_range();
    let painter = ui.painter().with_clip_rect(clip);
    let active = active && ui.is_enabled();
    let (resumed, reflowed, blocked) = if active {
        receipt_scope.map_or((false, false, false), |scope| {
            let projection = projected_visit.map(|(_, contents)| contents).or_else(||
                view.map(|v| Id::unique((&v.library, &v.summary, &v.games))));
            let contents = Id::unique((projection,
                usage, issue, management.map(StorageCopyRow::row_id),
                media.map(|(selected, rows)| (selected.row_id(), rows.iter().map(|r|
                    (r.action, r.measured, r.reason, r.enabled)).collect::<Vec<_>>()))));
            let (down, edge) = ui.input(|i| (i.pointer.primary_down(),
                i.pointer.primary_pressed() || i.pointer.primary_released()));
            let scope = projected_visit.map_or(scope, |(visit, _)| scope.with(visit));
            storage_detail_paint(ui.ctx(), scope, view.is_none(), clip, s, text,
                contents, origin, down, edge)
        })
    } else { (false, false, false) };
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    if resumed {
        // Recovery pinned Back while retaining a valid scroll offset for its
        // hint. On the first normal paint, register Back at its real content
        // position and make the host reveal it, without reusing old A/touch.
        focus.take_press();
        focus.redirect_direction(back_id());
    }
    if blocked {
        focus.take_press();
        focus.suppress_drawer_pointer();
    }
    let input_active = active && !resumed && !blocked;
    let hit_clip = if input_active { clip } else { Rect::NOTHING };
    // Row measurements live in content coordinates. Project a completed row
    // only once: summing heights from an already scrolled origin can round a
    // different final edge than the one the scroller measured.
    let mut y = 0.0;
    let project = |rect: Rect| rect.translate(egui::vec2(0.0, origin));
    let scope = |id: Id| receipt_scope.map_or(id, |key| id.with(key));
    let mut manage = false;
    let mut media_action = None;
    let row = |top, height| super::settings_detail_row(span, top, height, s);
    let info = |layout: &StorageRowLayout, rect| layout.paint(&painter, rect, false, false, s);
    let layout = |label: &str, value: &str, icon| StorageRowLayout::new(&painter, span, s, text, label, value, icon);
    let crumb_layout = layout(t!("Storage"), "", Some(icons::CARET_LEFT));
    let crumb_height = crumb_layout.height(52.0, s);
    if view.is_none() {
        // Keep the safe Back action anchored while the disabled details are
        // replaced. The recovery text still needs to respond to host scrolling.
        if active {
            ui.ctx().data_mut(|d| {
                d.remove::<(u64, DetailOrder)>(scope(sort_id(requested_root)).with("order"));
            });
            if focus.current != Some(back_id()) {
                focus.take_press();
                focus.redirect_direction(back_id());
            }
        }
        let crumb = row(0.0, crumb_height);
        let painted_crumb = crumb.translate(egui::vec2(0.0, clip.top()));
        let whole = input_active && clip.contains_rect(painted_crumb);
        let back = crumb_layout.action(ui, focus, &painter, back_id(), painted_crumb,
            if whole { hit_clip } else { Rect::NOTHING }, s);
        let reason = issue.map_or(t!("Unavailable"), storage_issue_label);
        // The breadcrumb already names Storage. Full-width copy avoids
        // stacking redundant labels over the reason and remedy at large
        // text sizes, without shrinking or ellipsizing either message.
        let status = layout(reason, "", None);
        let status_rect = row(crumb.bottom(), status.height(44.0, s));
        // Back returns to the real Storage screen, whose Refresh owns rescan.
        let retry = (!matches!(issue, Some(VolumeIssue::Scanning))).then(||
            layout(t!("Refresh storage info"), "", None));
        let retry_rect = retry.as_ref().map(|field| row(status_rect.bottom(), field.height(44.0, s)));
        let next_y = retry_rect.map_or(status_rect.bottom(), |rect| rect.bottom());
        // Restore the original pane on expiration even if the prior game
        // list had a huge offset. If translated copy still overflows, scroll
        // the measured body under a fixed, fully visible Back target.
        let max_scroll = (next_y - clip.height()).max(0.0);
        let inherited_scroll = clip.top() - origin;
        let scroll = if (0.0..=max_scroll).contains(&inherited_scroll) { inherited_scroll } else { 0.0 };
        let recover_body = |rect: Rect| rect.translate(egui::vec2(0.0, clip.top() - scroll));
        let recovery_clip = Rect::from_min_max(pos2(clip.left(), painted_crumb.bottom()), clip.max);
        if recovery_clip.is_positive() {
            let recovery_painter = painter.with_clip_rect(recovery_clip);
            status.paint(&recovery_painter, recover_body(status_rect), false, false, s);
            if let Some((field, rect)) = retry.as_ref().zip(retry_rect) {
                field.paint(&recovery_painter, recover_body(rect), false, false, s);
            }
        }
        return BodyResult {
            next_y: origin + next_y, back: whole && back, manage: false, media: None,
        };
    }
    let crumb = row(y, crumb_height);
    let painted_crumb = project(crumb);
    let whole = input_active && clip.contains_rect(painted_crumb);
    let back = crumb_layout.action(ui, focus, &painter, back_id(), painted_crumb,
        if whole { hit_clip } else { Rect::NOTHING }, s) && whole;
    y = crumb.bottom();

    let header_inset = (14.0 * s).min((span.max - span.min) * 0.18);
    let width = (span.max - span.min - header_inset * 2.0).max(1.0);
    let path = view.map_or_else(|| requested_root.display().to_string(), |v| v.library.clone());
    let font = settings_paint::with_text_scale(w::font_bold(SpTypography::FIELD_LABEL * s), text);
    let path = compact_library_label(requested_root, &path,
        paint::text_width(&painter, &path, font.clone()) <= width);
    let path = storage_text_galley(&painter, &path, font, width);
    let meta_font = settings_paint::with_text_scale(w::font(SpTypography::ACTIVITY_META * s), text);
    let meta = view.map(|v| storage_text_galley(&painter, &v.summary, meta_font, width));
    let path_height = path.size().y.ceil();
    let meta_h = meta.as_ref().map_or(0.0, |g| g.size().y.ceil());
    let header = row(y, 70.0_f32.max((path_height + meta_h) / s + 26.0));
    y = header.bottom();
    let header = project(header);
    let left = header.left() + header_inset;
    let header_p = painter.with_clip_rect(header.intersect(clip));
    if header_p.clip_rect().is_positive() {
        header_p.galley(pos2(left, header.top() + 10.0 * s), path, SpPalette::HIGH_EMPHASIS);
        if let Some(meta) = meta {
            header_p.galley(pos2(left, header.top() + 16.0 * s + path_height), meta, SpPalette::FIELD_LABEL);
        }
    }
    if let Some(view) = view {
        if let Some(usage) = usage {
            if usage.read_only {
                let field = layout(t!("Storage volume"), t!("This drive is read-only"), None);
                let rect = row(y, field.height(43.0, s));
                info(&field, project(rect));
                y = rect.bottom();
            }
            let categories = usage.categories(media.map_or(&[][..], |(_, rows)| rows), false);
            let mut fields = usage_labels().into_iter().zip(categories).collect::<Vec<_>>();
            fields.insert(3, (t!("Compatdata").to_owned(), usage.observed[2]));
            fields.insert(4, (t!("Workshop").to_owned(), usage.observed[3]));
            for (label, bytes) in fields {
                let value = bytes.map(usage_bytes)
                    .unwrap_or_else(|| t!("Unknown").to_owned());
                let field = layout(&label, &value, None);
                let rect = row(y, field.height(43.0, s));
                info(&field, project(rect));
                y = rect.bottom();
            }
            if usage.omitted_copies > 0 {
                let field = layout(t!("Duplicate or unknown entries"), &usage.omitted_copies.to_string(), None);
                let rect = row(y, field.height(43.0, s));
                info(&field, project(rect));
                y = rect.bottom();
            }
            if let Some(residue) = usage.residue {
                let heading = format!("{} · {}", t!("Orphaned shader & compatdata"), t!("Read-only"));
                match residue {
                    ResidueReadout::Unverified => {
                        let field = layout(&heading, t!("Unknown"), None);
                        let rect = row(y, field.height(43.0, s));
                        info(&field, project(rect));
                        y = rect.bottom();
                    }
                    ResidueReadout::ConfirmedEmpty => {
                        let field = layout(&heading, t!("None found"), None);
                        let rect = row(y, field.height(43.0, s));
                        info(&field, project(rect));
                        y = rect.bottom();
                    }
                    ResidueReadout::Confirmed { shader_dirs, shader_bytes, compat_dirs, compat_bytes } => {
                        let total_bytes = shader_bytes.saturating_add(compat_bytes);
                        let total_dirs = shader_dirs.saturating_add(compat_dirs);
                        let summary = format!("{} ({total_dirs})", usage_bytes(total_bytes));
                        let field = layout(&heading, &summary, None);
                        let rect = row(y, field.height(43.0, s));
                        info(&field, project(rect));
                        y = rect.bottom();

                        let shader_label = format!("{} · {}", t!("Orphaned shader & compatdata"), t!("Shader cache"));
                        let shader_value = if shader_dirs == 0 {
                            t!("None found").to_owned()
                        } else {
                            format!("{} ({shader_dirs})", usage_bytes(shader_bytes))
                        };
                        let field = layout(&shader_label, &shader_value, None);
                        let rect = row(y, field.height(43.0, s));
                        info(&field, project(rect));
                        y = rect.bottom();

                        let compat_label = format!("{} · {}", t!("Orphaned shader & compatdata"), t!("Compatdata"));
                        let compat_value = if compat_dirs == 0 {
                            t!("None found").to_owned()
                        } else {
                            format!("{} ({compat_dirs})", usage_bytes(compat_bytes))
                        };
                        let field = layout(&compat_label, &compat_value, None);
                        let rect = row(y, field.height(43.0, s));
                        info(&field, project(rect));
                        y = rect.bottom();
                    }
                }
            }
        }
        if let Some((selected, rows)) = media {
            for item in rows {
                let value = item.value();
                let field = layout(item.action.label(), &value, item.enabled.then_some(icons::CARET_RIGHT));
                let rect = row(y, field.height(48.0, s));
                y = rect.bottom();
                let rect = project(rect);
                if item.enabled {
                    let complete = input_active && clip.contains_rect(rect);
                    let activated = field.action(ui, focus, &painter, item.action.detail_id(selected),
                        rect, if complete { clip } else { Rect::NOTHING }, s);
                    if complete && activated && !back && media_action.is_none() {
                        media_action = Some(item.action);
                    }
                } else {
                    info(&field, rect);
                }
            }
        }
        if let Some(copy) = management {
            let field = layout(t!("Manage"), "", Some(icons::CARET_RIGHT));
            let rect = row(y, field.height(52.0, s));
            y = rect.bottom();
            let rect = project(rect);
            let complete = input_active && clip.contains_rect(rect);
            let activated = field.action(ui, focus, &painter, copy.row_id().with("review"),
                rect, if complete { clip } else { Rect::NOTHING }, s);
            manage = complete && activated && !back;
        }
        let sort = scope(sort_id(requested_root));
        let state = projected_visit.map_or(sort, |(visit, _)| sort.with(visit)).with("order");
        let frame = ui.ctx().cumulative_frame_nr();
        let mut order = remembered_order(ui, state, frame);
        let count = format!("{} {} · {}", t!("Items"), view.games.len(), t!("Read-only"));
        if view.games.len() > 1 {
            let split = span.min + (span.max - span.min) * 0.54;
            let count_span = Rangef::new(span.min, split);
            let order_span = Rangef::new(split, span.max);
            let count_side = StorageRowLayout::new(&painter, count_span, s, text, &count, "", None);
            let order_side = StorageRowLayout::new(&painter, order_span, s, text,
                t!("Sort by size"), order.label(), None);
            let (count_field, count_rect, order_field, order_rect) = if !order_side.stacked
                && count_side.label.rows.len() == 1 && order_side.label.rows.len() == 1
            {
                let height = count_side.height(48.0, s).max(order_side.height(48.0, s));
                (count_side, super::settings_detail_row(count_span, y, height, s),
                    order_side, super::settings_detail_row(order_span, y, height, s))
            } else {
                let count_field = layout(&count, "", None);
                let count_rect = row(y, count_field.height(48.0, s));
                let order_field = layout(t!("Sort by size"), order.label(), None);
                let order_rect = row(count_rect.bottom(), order_field.height(48.0, s));
                (count_field, count_rect, order_field, order_rect)
            };
            info(&count_field, project(count_rect));
            let painted_order = project(order_rect);
            let whole = input_active && clip.contains_rect(painted_order);
            let activated = order_field.action(ui, focus, &painter, sort, painted_order,
                if whole { hit_clip } else { Rect::NOTHING }, s);
            if whole && !back && activated {
                order = order.next();
                ui.ctx().request_repaint();
            }
            y = order_rect.bottom();
        } else {
            let field = layout(&count, "", None);
            let rect = row(y, field.height(48.0, s));
            info(&field, project(rect));
            y = rect.bottom();
        }
        if active && back {
            ui.ctx().data_mut(|data| { data.remove::<(u64, DetailOrder)>(state); });
        } else {
            ui.ctx().data_mut(|data| data.insert_temp(state, (frame, order)));
        }
        if view.games.is_empty() {
            let reason = if usage.is_some_and(|usage| usage.inventory_unknown) {
                t!("Unknown")
            } else if usage.is_some_and(|usage| usage.omitted_copies != 0) {
                t!("Duplicate or unknown entries")
            } else {
                t!("None found")
            };
            let field = layout(t!("Installed games"), reason, None);
            let rect = row(y, field.height(56.0, s));
            info(&field, project(rect));
            y = rect.bottom();
        }
        if let Some((visit, contents)) = projected_visit {
            let key = Id::unique((visit, contents, order as u8, y.to_bits(),
                (span.max - span.min).to_bits(), s.to_bits(), text.to_bits(),
                ui.ctx().pixels_per_point().to_bits(), i18n::language().code()));
            let slot = detail_geometry_key(ui.ctx());
            let cached = ui.ctx().data(|data| data.get_temp::<(Id, Arc<MeasuredStorageGames>)>(slot));
            let measured = if let Some((_, rows)) = cached.filter(|(known, _)| *known == key) {
                rows
            } else {
                let rows = Arc::new(MeasuredStorageGames::measure(&view.games, order,
                    requested_root, scope, |label, value, icon|
                        StorageRowLayout::new(&painter, span, s, text, label, value, icon),
                    span, y, s));
                ui.ctx().data_mut(|data| data.insert_temp(slot, (key, Arc::clone(&rows))));
                rows
            };
            for index in measured.visible_and_neighbors(clip, origin, focus.current) {
                let game_row = &measured.rows[index];
                let rect = project(Rect::from_min_max(pos2(span.min, game_row.before),
                    pos2(span.max, game_row.after)));
                let visible = rect.intersect(clip).is_positive();
                if let Some(id) = game_row.focus {
                    #[cfg(test)]
                    record_detail_work(2);
                    let item = focus.item(ui, id, rect, Rect::NOTHING, Place::Page);
                    if item.focused {
                        focus.hide_ring();
                        if visible {
                            painter.rect_filled(rect, primitives::corner_radius(4.0 * s), SpPalette::GREYNEUTRAL_8);
                        }
                    }
                }
                if visible {
                    let game = &view.games[game_row.source];
                    #[cfg(test)]
                    {
                        record_detail_work(1);
                        record_detail_work(3);
                    }
                    let field = layout(&game.name, &game.detail_value(), None);
                    info(&field, rect);
                }
            }
            y = measured.end;
        } else {
            let mut game_counts = std::collections::BTreeMap::new();
            for game in &view.games { *game_counts.entry(game.app_id).or_insert(0usize) += 1; }
            for source_index in ordered_games(&view.games, order) {
                let game = &view.games[source_index];
                let field = layout(&game.name, &game.detail_value(), None);
                let rect = row(y, field.height(58.0, s));
                y = rect.bottom();
                let rect = project(rect);
                // Read-only keyboard/DPAD inspection stops for scrolling, not
                // clickable pseudo-buttons; the parent retains Manage actions.
                if game.app_id != 0 && game_counts.get(&game.app_id) == Some(&1) {
                    let id = scope(game_focus_id(requested_root, game, source_index));
                    let item = focus.item(ui, id, rect, Rect::NOTHING, Place::Page);
                    if item.focused {
                        focus.hide_ring();
                        painter.rect_filled(rect, primitives::corner_radius(4.0 * s), SpPalette::GREYNEUTRAL_8);
                    }
                }
                info(&field, rect);
            }
        }
    }
    // Resize or text scale can move the same controller focus out of view
    // without generating a direction edge. Reuse the host's truthful extent
    // and reveal once; ordinary wheel scrolling does not mark a layout change.
    if reflowed && !focus.by_pointer && ui.input(|i| i.smooth_scroll_delta.y == 0.0)
        && focus.focused().is_some_and(|(rect, place)| place == Place::Page && !clip.contains_rect(rect))
    {
        focus.moved = true;
    }
    BodyResult { next_y: origin + y, back, manage, media: media_action }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn root_focus_volume(path: &str, inode: u64, receipt: Instant) -> VolumeKey {
        let root=PathBuf::from(path);
        VolumeKey { mount: MountInstance { canonical: root.clone(), dev: 1, inode,
            mount: format!("fixture-{inode}") }, root, receipt }
    }

    fn root_focus_copy(volume: &VolumeKey, app_id: u32, name: &str) -> StorageCopyRow {
        StorageCopyRow { volume: ReadOnlyLibrarySelection::from_volume(volume),
            app_id, install_dir: volume.root.join(name) }
    }

    fn root_focus_rows(selected: &VolumeKey, tabs: &[VolumeKey], copies: &[StorageCopyRow])
        -> StorageRootFocusRows {
        let mut rows=vec![super::super::Row::StorageTabs {
            tabs: tabs.iter().map(|key|VolumeTab { key:key.clone(), title:"Fixture".into(),
                capacity:"Known".into(), preferred:false, read_only:false, kind: StorageKind::InternalStorage }).collect(), selected:selected.clone() }];
        rows.extend(copies.iter().map(|copy|super::super::Row::Button {
            key:copy.row_key(), icon:icons::DRIVES, label:"Fixture".into(), danger:false,
            checked:false, act:super::super::Act::InspectStorageCopy(copy.clone()) }));
        StorageRootFocusRows::from_rows(&rows)
    }

    #[test]
    fn m53z_storage_duplicate_copy_receipt_reversal_and_offline_remount() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(2);
        let t2 = t1 + Duration::from_millis(2);
        let a = root_focus_volume("/fixture/a/Steam", 30, t0);
        let b = root_focus_volume("/fixture/b/Steam", 40, t0);
        let a_copy = root_focus_copy(&a, 42, "steamapps/common/42");
        let b_copy = root_focus_copy(&b, 42, "steamapps/common/42");
        let fresh_b = VolumeKey { receipt: t1, ..b.clone() };
        let b_new = root_focus_copy(&fresh_b, 42, "steamapps/common/42");
        let replacement = root_focus_volume("/fixture/b/Steam", 41, t2);
        let replacement_copy = root_focus_copy(&replacement, 42, "steamapps/common/42");
        let mut a_entry = w37_observed_entry("/fixture/a/Steam", 300, 42);
        let mut b_entry = w37_observed_entry("/fixture/b/Steam", 700, 42);
        for (entry, bytes, total) in [(&mut a_entry, 100, 1000), (&mut b_entry, 200, 2000)] {
            entry.cached_copies[0].base_bytes = bytes;
            entry.breakdown.games_bytes = bytes;
            entry.mount_summary.total_bytes = total;
        }
        a_entry.cached_copies.push(CachedCopy {
            app_id: 77, name: "Independent fixture".into(), base_bytes: 400,
            install_dir: a.root.join("steamapps/common/77"),
        });
        a_entry.breakdown.games_bytes += 400;
        let mut fresh = b_entry.clone();
        fresh.breakdown.free_space_bytes = Some(600);
        fresh.cached_copies[0].base_bytes = 500;
        fresh.breakdown.games_bytes = 500;
        let old_selection = ReadOnlyLibrarySelection::from_volume(&b);
        let selection = ReadOnlyLibrarySelection::from_volume(&fresh_b);
        let repl_selection = ReadOnlyLibrarySelection::from_volume(&replacement);
        for rows in [vec![a_entry.clone(), b_entry.clone()], vec![b_entry.clone(), a_entry.clone()]] {
            let rank = storage_top_apps::project(&rows);
            assert_eq!((rank[0].app_id, rank[1].app_id, rank[1].copy_count, rank[1].measured_rank()), (77, 42, 2, 300));
            let snap = VolumeSnapshot::Ready { receipt: t0, entries: &rows };
            let exact = observed_volume(&old_selection, snap).unwrap();
            assert_eq!(observed_capacity(exact), Some((700, Some(2000))));
            assert!(admitted_detail_copy(&old_selection, exact, snap, &b_copy));
            assert!(!admitted_detail_copy(&old_selection, exact, snap, &a_copy));
            assert!(matches!(observed_volume(&selection, snap), Err(VolumeIssue::Expired)));
        }
        // A later capacity and inventory observation may reverse the rank;
        // neither the old arrival nor the sibling copy is this detail.
        let rows = [fresh.clone(), a_entry.clone()];
        let snap = VolumeSnapshot::Ready { receipt: t1, entries: &rows };
        let exact = observed_volume(&selection, snap).unwrap();
        assert_eq!(observed_capacity(exact), Some((600, Some(2000))));
        assert_eq!(storage_top_apps::detail_games(exact).0[0].bytes, 500);
        assert_eq!(storage_top_apps::project(&rows)[0].measured_rank(), 600);
        assert!(admitted_detail_copy(&selection, exact, snap, &b_copy));
        assert!(admitted_detail_copy(&selection, exact, snap, &b_new));
        assert!(!admitted_detail_copy(&old_selection, &b_entry,
            VolumeSnapshot::Ready { receipt: t0, entries: std::slice::from_ref(&b_entry) }, &b_new));
        assert!(matches!(observed_volume(&old_selection, snap), Err(VolumeIssue::Expired)));
        let prior = root_focus_rows(&b, &[a.clone(), b.clone()], &[b_copy.clone()]);
        let next = root_focus_rows(&fresh_b, &[fresh_b.clone(), a.clone()], &[b_new.clone()]);
        assert_eq!(next.focus_after_change(Some(&prior), Some(b_copy.row_id())), Some(b_new.row_id()));
        assert_ne!(a_copy.row_id(), b_new.row_id());
        let mut offline = fresh.clone();
        offline.breakdown.free_space_bytes = None;
        let offline_rows = [offline.clone(), a_entry.clone()];
        let rank = storage_top_apps::project(&offline_rows);
        assert_eq!((rank[0].app_id, rank[1].app_id, rank[1].copy_count, rank[1].measured_rank()), (77, 42, 1, 100));
        assert!(matches!(observed_volume(&selection, VolumeSnapshot::Ready {
            receipt: t1, entries: &offline_rows,
        }), Err(VolumeIssue::Unavailable)));
        let only_a = root_focus_rows(&a, std::slice::from_ref(&a), &[a_copy]);
        assert_eq!(only_a.focus_after_change(Some(&next), Some(b_new.row_id())), Some(a.tab_id()));
        // Replug at identical root, same AppId and directory: new physical
        // instance and readout, not the former copy or its actionable focus.
        let mut replaced = fresh;
        replaced.breakdown.free_space_bytes = Some(900);
        replaced.mount_summary.total_bytes = 1200;
        replaced.cached_copies[0].base_bytes = 80;
        replaced.breakdown.games_bytes = 80;
        let rows = [a_entry, replaced];
        let snap = VolumeSnapshot::Ready { receipt: t2, entries: &rows };
        let exact = observed_volume(&repl_selection, snap).unwrap();
        assert_eq!(observed_capacity(exact), Some((900, Some(1200))));
        assert_eq!(storage_top_apps::detail_games(exact).0[0].bytes, 80);
        assert_eq!(storage_top_apps::project(&rows)[1].measured_rank(), 180);
        assert!(!admitted_detail_copy(&repl_selection, exact, snap, &b_copy));
        assert!(!admitted_detail_copy(&repl_selection, exact, snap, &b_new));
        assert!(admitted_detail_copy(&repl_selection, exact, snap, &replacement_copy));
        let current = root_focus_rows(&replacement, &[a, replacement.clone()], &[replacement_copy.clone()]);
        assert_ne!(replacement_copy.row_id(), b_new.row_id());
        assert_eq!(current.focus_after_change(Some(&next), Some(b_new.row_id())), Some(replacement.tab_id()));
        assert_eq!(current.copy_return_focus(&b_new, Some(0)), Some(replacement.tab_id()));
    }

    #[test]
    fn m53z_storage_capacity_and_copy_inventory_require_same_valid_receipt() {
        let receipt = Instant::now();
        let key = root_focus_volume("/fixture/portable/Steam", 61, receipt);
        let selected = ReadOnlyLibrarySelection::from_volume(&key);
        let copy = root_focus_copy(&key, 42, "steamapps/common/42");
        let mut entry = w37_observed_entry("/fixture/portable/Steam", 100, 42);
        entry.cached_copies[0].base_bytes = 50;
        entry.breakdown.games_bytes = 50;
        entry.mount_summary.total_bytes = 200;
        for (total, free, complete, categories, accepted) in [
            (200, 100, true, true, true), (0, 0, true, true, false),
            (200, 201, true, true, false), (200, 100, false, true, false),
            (200, 100, true, false, false), (200, 0, true, true, true),
        ] {
            let usage = VolumeStorageUsage {
                capacity: Some(VolumeCapacity { total, available: free }),
                categories: categories.then_some(local::storage_breakdown::VolumeCategoryTotals {
                    games: 50, ..Default::default()
                }),
            };
            let snap = VolumeSnapshot::Accounted { receipt, entries: std::slice::from_ref(&entry),
                usage, app_usage_complete: complete, runtimes: &[] };
            let exact = observed_volume(&selected, snap).unwrap();
            assert_eq!(admitted_detail_copy(&selected, exact, snap, &copy), accepted);
            assert_eq!(measured_volume_capacity(usage).map(|c| c.available),
                VolumeCapacity::measured(total, free).map(|c| c.available));
            assert!(matches!(observed_volume(&selected, VolumeSnapshot::Accounted {
                receipt: receipt + Duration::from_millis(1), entries: std::slice::from_ref(&entry),
                usage, app_usage_complete: complete, runtimes: &[],
            }), Err(VolumeIssue::Expired)));
        }
    }

    #[test]
    fn m46a_storage_tail_shrinks_without_reusing_focus_on_same_named_volume() {
        use crate::bigpicture::focus::{Dir, Scroller};

        let receipt = Instant::now();
        let a = root_focus_volume("/fixture/a/SteamLibrary", 1, receipt);
        let b = root_focus_volume("/fixture/b/SteamLibrary", 2, receipt);
        let select = ReadOnlyLibrarySelection::from_volume;
        let a = select(&a);
        let b = select(&b);
        let game = |id, bytes| GameLine { app_id: id, name: "Same title".into(), bytes, kind: None };
        let view = |games| DetailView {
            library: "SteamLibrary".into(), summary: "Recorded snapshot".into(), games,
        };
        let full = view(vec![game(10, 4096), game(11, 1024), game(12, 2), game(13, 1)]);
        let shrunk = view(vec![game(10, 4096), game(11, 1024), game(12, 2)]);
        // Same title and AppID on the other mount are not the old focus ID.
        let other = view(vec![game(13, 1)]);
        let id = |sel: &ReadOnlyLibrarySelection, n| game_focus_id(sel.root(), &game(n, 0), 0).with(sel.row_id());
        let old_tail = id(&a, 13);
        assert_ne!(old_tail, id(&b, 13));
        for (width, text) in [(360.0, 1.0), (260.0, 1.5)] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(930.0, 700.0));
            let pane = Rect::from_min_size(pos2(180.0, 24.0), egui::vec2(width, 210.0));
            let mut focus = Focus::default();
            focus.current = Some(id(&a, 12));
            let mut scroll = Scroller::default();
            let mut frame = |sel: &ReadOnlyLibrarySelection, detail: &DetailView, dir, press, visit| {
                let origin = pane.top() - scroll.target;
                let mut observed = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, dir, press);
                    let content = Id::unique((&detail.library, &detail.summary, &detail.games));
                    let body = draw_detail(ui, &mut focus, pane, origin, 1.0, text, true,
                        sel.root(), Some(detail), None, None, None, None, Some(sel.row_id()),
                        Some((Id::unique(("m46a-storage-tail", visit)), content)));
                    let focused_during_paint = focus.current;
                    let changed = focus.end(&[back_id()], back_id());
                    let geometry = focus.focused().map(|(rect, place)| {
                        assert_eq!(place, Place::Page);
                        if focus.moved || changed {
                            scroll.reveal(rect.top() - origin, rect.bottom() - origin, pane.height(), 16.0);
                        }
                        rect
                    });
                    let extent = body.next_y - origin;
                    scroll.clamp(extent, pane.height());
                    assert!((0.0..=(extent - pane.height()).max(0.0)).contains(&scroll.target));
                    assert!(!body.manage && body.media.is_none());
                    observed = Some((focus.current, geometry, body.back, focused_during_paint));
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                (observed.expect("detail was painted"), output.shapes)
            };

            assert_eq!(frame(&a, &full, None, false, 1).0.0, Some(id(&a, 12)));
            assert_eq!(frame(&a, &full, Some(Dir::Down), false, 1).0.0, Some(old_tail));
            let ((_, old_rect, _, _), shapes) = frame(&a, &full, None, false, 1);
            let old_rect = old_rect.expect("terminal row focus is registered");
            assert!(pane.contains_rect(old_rect));
            let tail_amount = full.games.last().unwrap().detail_value();
            assert!(shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(label)
                if label.galley.job.text == tail_amount.as_str() && shape.clip_rect == old_rect)));

            let ((after, _, accepted, _), _) = frame(&a, &shrunk, None, true, 1);
            assert!(!accepted && after != Some(old_tail), "old A cannot activate a replacement");
            let ((after, rect, _, _), _) = frame(&a, &shrunk, None, false, 1);
            assert!(after.is_some());
            assert!(pane.contains_rect(rect.expect("shrunken list has a visible current focus")));

            let ((switched, _, accepted, switched_during_paint), _) = frame(&b, &other, None, true, 2);
            assert_eq!(switched_during_paint, Some(back_id()), "new volume paints only its Back focus");
            assert_eq!(switched, Some(back_id()), "volume change retires the prior row focus");
            assert!(!accepted, "old A cannot return from the new volume");
            let ((_, back_rect, _, _), _) = frame(&b, &other, None, false, 2);
            assert!(pane.contains_rect(back_rect.expect("new volume Back is shown")));
            assert!(frame(&b, &other, None, true, 2).0.2, "a fresh A reaches visible Back");
        }
    }

    #[test]
    fn w53_recorded_rank_keeps_only_live_unique_focus_in_an_adjacent_visit() {
        use super::super::{act, action_row};
        let back = "storage-recorded-across-libraries";
        let app = "storage-recorded-rank-app-42";
        let other = "storage-recorded-rank-app-7";
        let id = |key: &str| Id::unique(("bp-set-row", STORAGE, key));
        let project = |keys: &[&str]| {
            let mut rows = vec![action_row(back, icons::ARROW_LEFT, "Back", act(|_, _, _| {}))];
            rows.extend(keys.iter().map(|key| action_row(key, icons::INFO, "Same", act(|_, _, _| {}))));
            StorageRootFocusRows::from_rows(&rows)
        };
        let before = project(&[app, other]);
        let after = project(&[other, app]);
        let duplicate = project(&[app, app]);
        let scope = StorageRootFocusScope { visit: 1, opened: 2, owner: Some(9), login: 3,
            connection: Some(4), viewport: egui::ViewportId::ROOT };
        let (visit, _, _) = StorageRootFocusVisit::advance(None, 12, scope, before, false, false);
        let prior = visit.prior_rows(scope, 13);
        let request = Some(id(app));
        assert_eq!(after.focus_after_change(prior, request), request);
        assert_eq!(project(&[other]).focus_after_change(prior, request), Some(id(back)));
        assert_eq!(duplicate.focus_after_change(prior, request), Some(id(back)));
        assert_eq!(after.focus_after_change(Some(&duplicate), request), None);
        assert_eq!(after.focus_after_change(visit.prior_rows(scope, 14), request), None);
        assert_eq!(after.focus_after_change(visit.prior_rows(StorageRootFocusScope {
            login: 4, ..scope
        }, 13), request), None);
        assert_eq!(project(&[app, "other-control"]).focus_after_change(prior, request), None);
        assert_eq!(after.focus_after_change(None, Some(id(back))), Some(id(back)));
    }

    #[test]
    fn m24g_storage_manage_return_tracks_game_after_resort_and_mount_loss() {
        let at = Instant::now();
        let original = root_focus_volume("/fixture/original", 7, at);
        let old = root_focus_copy(&original, 42, "Edited game");
        let before = root_focus_rows(&original, &[original.clone()], &[
            root_focus_copy(&original, 40, "First"),
            old.clone(),
            root_focus_copy(&original, 45, "Next"),
        ]);
        let rank = before.copy_rank(old.row_id());
        assert_eq!(rank, Some(1));

        let now = at + Duration::from_millis(1);
        let current = VolumeKey { receipt: now, ..original.clone() };
        let same = root_focus_copy(&current, 42, "Edited game");
        let second_copy = root_focus_copy(&current, 42, "Other copy");
        let sorted = root_focus_rows(&current, &[current.clone()], &[
            root_focus_copy(&current, 45, "Next"), second_copy, same.clone(),
        ]);
        assert_ne!(old.row_id(), same.row_id());
        assert_eq!(sorted.copy_return_focus(&old, rank), Some(same.row_id()));

        let available = root_focus_volume("/fixture/available", 8, now);
        let moved = root_focus_copy(&available, 42, "Edited game");
        let neighbor = root_focus_copy(&available, 45, "Neighbor");
        let another = root_focus_copy(&available, 46, "Another");
        let after = root_focus_rows(&available, &[available.clone()], &[
            neighbor.clone(), another.clone(), moved.clone(),
        ]);
        assert_eq!(after.copy_return_focus(&old, rank), Some(moved.row_id()));
        assert!(!old.same_card(&moved), "focus doesn't transfer operation provenance");

        let replacement = root_focus_volume("/fixture/original", 9, now);
        let replaced_copy = root_focus_copy(&replacement, 42, "Edited game");
        let second_replaced = root_focus_copy(&replacement, 42, "Other copy");
        let nearest = root_focus_copy(&replacement, 45, "Next");
        let replaced = root_focus_rows(&replacement, &[replacement.clone()], &[
            replaced_copy.clone(), second_replaced, nearest.clone(),
        ]);
        assert!(!old.same_card(&replaced_copy));
        assert_eq!(replaced.copy_return_focus(&old, rank), Some(nearest.row_id()));
        assert_eq!(replaced.copy_return_focus(&old, None), Some(replacement.tab_id()));

        let neighbors = root_focus_rows(&available, &[available.clone()], &[neighbor, another.clone()]);
        assert_eq!(neighbors.copy_return_focus(&old, rank), Some(another.row_id()));
        assert_eq!(StorageRootFocusRows::default().copy_return_focus(&old, rank), None);
    }

    #[test]
    fn w52_m28j_storage_return_does_not_adopt_sole_same_app_at_original_root() {
        let at = Instant::now();
        let original = root_focus_volume("/fixture/original/Steam", 7, at);
        let old = root_focus_copy(&original, 42, "Original copy");
        let before = root_focus_rows(&original, &[original.clone()], &[old.clone()]);
        let rank = before.copy_rank(old.row_id());
        assert_eq!(rank, Some(0));

        let now = at + Duration::from_millis(1);
        let refreshed = VolumeKey { receipt: now, ..original.clone() };
        let still_original = root_focus_copy(&refreshed, 42, "Original copy");
        let ready = root_focus_rows(&refreshed, &[refreshed.clone()], &[still_original.clone()]);
        assert_eq!(ready.copy_return_focus(&old, rank), Some(still_original.row_id()));

        let another_install = root_focus_copy(&refreshed, 42, "Other install");
        let rescanned = root_focus_rows(&refreshed, &[refreshed.clone()], &[another_install]);
        assert_eq!(rescanned.copy_return_focus(&old, rank), Some(refreshed.tab_id()));

        let remounted = root_focus_volume("/fixture/original/Steam", 9, now);
        let unrelated = root_focus_copy(&remounted, 42, "Original copy");
        let neighbor = root_focus_copy(&remounted, 45, "Neighbor");
        let replaced = root_focus_rows(&remounted, &[remounted.clone()], &[unrelated, neighbor.clone()]);
        assert_eq!(replaced.copy_return_focus(&old, rank), Some(neighbor.row_id()));
        assert_eq!(replaced.copy_return_focus(&old, None), Some(remounted.tab_id()));

        let destination = root_focus_volume("/fixture/destination/Steam", 10, now);
        let moved = root_focus_copy(&destination, 42, "Original copy");
        let after_move = root_focus_rows(&destination, &[destination.clone()], &[moved.clone()]);
        assert_eq!(after_move.copy_return_focus(&old, rank), Some(moved.row_id()));
        assert!(!old.same_card(&moved), "navigation must not transfer action identity");
    }

    #[test]
    fn m24g_storage_return_quarantines_old_contact_at_both_text_scales() {
        let now = Instant::now();
        let original = root_focus_volume("/fixture/gone", 9, now);
        let current = root_focus_volume("/fixture/available", 10, now);
        let old = root_focus_copy(&original, 42, "Original");
        let moved = root_focus_copy(&current, 42, "Moved");
        let scope = StorageRootFocusScope { visit: 2, opened: 3, owner: Some(11),
            login: 15, connection: Some(18), viewport: egui::ViewportId::ROOT };
        let clip = Rect::from_min_size(Pos2::ZERO, egui::vec2(700.0, 360.0));
        for scale in [1.0f32, 1.5] {
            let cards = std::collections::HashMap::from([(moved.row_id(), StorageCopyCard {
                copy: moved.clone(), title: "Long Volume Label ".repeat(12),
                total: "0 free: full drive".into(), facts: vec![],
            })]);
            let projected = root_focus_rows(&current, &[current.clone()], &[moved.clone()])
                .with_current_layout(&cards, clip, 0.0, 700.0, 0.0, scale, scale,
                    (scale * 100.0) as u8, false, 1.0);
            assert_eq!(projected.copy_return_focus(&old, Some(0)), Some(moved.row_id()));
            let (visit, blocked, changed) = StorageRootFocusVisit::advance(
                None, 1, scope, projected.clone(), true, true);
            assert!(blocked && changed);
            let (visit, blocked, _) = StorageRootFocusVisit::advance(
                Some(&visit), 2, scope, projected.clone(), false, true);
            assert!(blocked, "old contact release remains fenced");
            let (visit, blocked, _) = StorageRootFocusVisit::advance(
                Some(&visit), 3, scope, projected.clone(), false, false);
            assert!(!blocked);
            let (_, blocked, _) = StorageRootFocusVisit::advance(
                Some(&visit), 4, scope, projected, true, true);
            assert!(!blocked, "fresh input after neutral is available");
        }
    }

    #[test]
    fn w52_storage_same_receipt_expansion_and_scroll_retire_old_contact() {
        let at=Instant::now();
        let a=root_focus_volume("/fixture/a/Games",1,at);
        let b=root_focus_volume("/fixture/b/Games",2,at);
        let copy=root_focus_copy(&a,42,"same");
        let id=copy.row_id();
        let scope=StorageRootFocusScope {visit:1,opened:2,owner:Some(76561198000000001),
            login:3,connection:Some(4),viewport:egui::ViewportId::ROOT};
        let clip=Rect::from_min_size(Pos2::ZERO,egui::vec2(800.0,440.0));
        let mut cards=std::collections::HashMap::new();
        cards.insert(id,StorageCopyCard {copy:copy.clone(),title:"Fixture".into(),
            total:"2 GB".into(),facts:vec![]});
        let project=|cards:&std::collections::HashMap<Id,StorageCopyCard>,scale|
            root_focus_rows(&a,&[a.clone(),b.clone()],&[copy.clone()])
                .with_current_layout(cards,clip,0.0,800.0,0.0,scale,scale,100,false,1.0);
        let before=project(&cards,1.0);
        cards.get_mut(&id).unwrap().facts.push(StorageFact::Shader("long synthetic amount".repeat(20)));
        let after=project(&cards,1.0);
        assert_ne!(before,after);
        assert_eq!(after.focus_after_change(Some(&before),Some(id)),Some(id));
        let (old,_,_)=StorageRootFocusVisit::advance_at_scroll(None,1,scope,before,0.0,false,false);
        let (old,blocked,changed)=StorageRootFocusVisit::advance_at_scroll(Some(&old),2,scope,after.clone(),0.0,true,true);
        assert!(blocked&&changed);
        let (old,blocked,_)=StorageRootFocusVisit::advance_at_scroll(Some(&old),3,scope,after.clone(),60.0,false,true);
        assert!(blocked);
        let (old,blocked,_)=StorageRootFocusVisit::advance_at_scroll(Some(&old),4,scope,after.clone(),60.0,false,false);
        assert!(!blocked);
        let (old,blocked,changed)=StorageRootFocusVisit::advance_at_scroll(Some(&old),5,scope,after.clone(),90.0,true,true);
        assert!(blocked&&!changed);
        let (old,blocked,_)=StorageRootFocusVisit::advance_at_scroll(Some(&old),6,scope,after.clone(),90.0,false,true);
        assert!(blocked);
        let (old,blocked,_)=StorageRootFocusVisit::advance_at_scroll(Some(&old),7,scope,after.clone(),90.0,false,false);
        assert!(!blocked);
        let (_,blocked,_)=StorageRootFocusVisit::advance_at_scroll(Some(&old),8,scope,after,90.0,true,true);
        assert!(!blocked);
        for scale in [0.85,1.15,1.25,1.30,1.42,1.50] {
            assert_ne!(project(&cards,scale),project(&cards,1.0));
        }
    }

    #[test]
    fn w52_storage_detail_reflow_or_replacement_needs_fresh_contact() {
        let ctx=egui::Context::default();
        let clip=Rect::from_min_size(Pos2::ZERO,egui::vec2(800.0,440.0));
        let first=Id::unique("receipt-one");
        let next=Id::unique("receipt-two");
        let a=Id::unique("initial");
        let b=Id::unique("expanded");
        let sample=|scope,layout,origin,down,edge| {
            let mut observed=None;
            let mut output=ctx.run_ui(egui::RawInput::default(), |ui| {
                observed=Some(storage_detail_paint(ui.ctx(),scope,false,clip,1.0,1.0,
                    layout,origin,down,edge));
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            observed.expect("actual frame")
        };
        assert_eq!(sample(first,a,0.0,false,false),(false,false,false));
        assert_eq!(sample(first,b,0.0,true,true),(false,true,true));
        assert!(sample(first,b,-20.0,false,true).2);
        assert!(!sample(first,b,-20.0,false,false).2);
        assert!(!sample(first,b,-20.0,true,true).2);
        assert_eq!(sample(next,b,-20.0,true,false),(true,false,true));
        assert!(sample(next,b,-20.0,false,true).2);
        assert!(!sample(next,b,-20.0,false,false).2);
        assert!(!sample(next,b,-20.0,true,true).2);
    }


    #[test]
    fn w53_storage_ready_media_interleaves_exact_bytes_and_keeps_receipt_focus() {
        use super::super::{Act, Row, downloads::storage_media_display_row};
        use StorageMediaAction::{Screenshots, Recordings, Background, RecordingSettings};
        use storage_top_apps::RootOrder;
        let ctx = egui::Context::default();
        let at = Instant::now();
        let mut entry = w37_observed_entry("/fixture/ranked", 40, 0);
        for (id, bytes) in [(11, 24_420_001), (22, 10_980_000)] {
            entry.cached_copies.push(CachedCopy { app_id: id, base_bytes: bytes,
                name: format!("Game {id}"), install_dir: entry.path.join(id.to_string()) });
        }
        let key = root_focus_volume("/fixture/ranked", 7, at);
        let ready = |action, bytes| storage_media_row(action, &[(action, 1, bytes)], true, "");
        let mut disabled = storage_media_row(Recordings, &[], false, "unavailable");
        disabled.measured = Some((0, 0));
        for scale in [1.0_f32, 1.5] {
            ctx.set_pixels_per_point(scale);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                let build = |current: &VolumeKey, order: RootOrder, shot_size: u64, receipt| {
                    let selected = ReadOnlyLibrarySelection::from_volume(current);
                    ctx.data_mut(|d| d.insert_temp(sort_id(&entry.path).with(("root-order", Some(&current.mount))), order));
                    let media = [ready(Screenshots, shot_size), disabled.clone(),
                        ready(Background, 10_180_000), storage_media_row(RecordingSettings, &[], true, "")];
                    let mut rows = vec![Row::StorageTabs { tabs: vec![VolumeTab { key: current.clone(),
                        title: "Same".into(), capacity: String::new(), preferred: true,
                        read_only: false, kind: StorageKind::InternalStorage }], selected: current.clone() }];
                    let ok = append_observed_rows_phase(&mut rows, ctx, &selected,
                        VolumeSnapshot::Ready { receipt, entries: std::slice::from_ref(&entry) },
                        |c| Act::InspectStorageCopy(c.clone()), Default::default(), false, &media,
                        &Default::default(), None, |r| storage_media_display_row(r, &selected, None));
                    (ok, rows)
                };
                let labels = |rows: &[Row], selection: &ReadOnlyLibrarySelection| rows.iter().filter_map(|row| match row {
                    Row::Button { act: Act::InspectStorageCopy(copy), .. } => Some(copy.app_id),
                    Row::Button { key, .. } if *key == Screenshots.row_key(selection) => Some(1),
                    Row::Button { key, .. } if *key == Background.row_key(selection) => Some(2),
                    Row::Button { key, .. } if *key == RecordingSettings.row_key(selection) => Some(4),
                    Row::Info { value, .. } if value == "unavailable" => Some(3),
                    _ => None,
                }).collect::<Vec<_>>();
                let sel = ReadOnlyLibrarySelection::from_volume(&key);
                let (ok, rows) = build(&key, RootOrder::Largest, 23_380_000, at);
                assert!(ok);
                assert_eq!(labels(&rows, &sel), [11,1,22,2,3,4]);
                assert!(rows.iter().any(|r| matches!(r, Row::Choice { note, .. } if note == &format!("{} 4", t!("Items")))));
                let original = StorageRootFocusRows::from_rows(&rows);
                let focused = Screenshots.root_id(&sel);
                assert!(original.contains(focused));
                for (size, expected) in [(24_420_001,[11,1,22,2,3,4]), (24_420_002,[1,11,22,2,3,4])] {
                    let (_, tied) = build(&key, RootOrder::Largest, size, at);
                    assert_eq!(labels(&tied,&sel), expected, "ties and one-byte differences are not rounded");
                }
                let (_, asc) = build(&key, RootOrder::Smallest, 23_380_000, at);
                assert_eq!(labels(&asc,&sel), [2,22,1,11,3,4]);
                let newer = VolumeKey { receipt: at + Duration::from_millis(2), ..key.clone() };
                let (_, refreshed) = build(&newer, RootOrder::Largest, 24_420_002, newer.receipt);
                let refreshed_focus = StorageRootFocusRows::from_rows(&refreshed);
                let fresh_id = Screenshots.root_id(&ReadOnlyLibrarySelection::from_volume(&newer));
                assert_eq!(refreshed_focus.focus_after_change(Some(&original), Some(focused)), Some(fresh_id));
                let scope = StorageRootFocusScope { visit: 1, opened: 2, owner: Some(7),
                    login: 3, connection: Some(4), viewport: ctx.viewport_id() };
                let (prior, _, _) = StorageRootFocusVisit::advance(None, 10, scope, original.clone(), false, false);
                let (held, blocked, changed) = StorageRootFocusVisit::advance(Some(&prior), 11, scope,
                    refreshed_focus.clone(), true, true);
                assert!(blocked && changed, "no held touch/controller action may follow a reordered row");
                let (released, blocked, _) = StorageRootFocusVisit::advance(Some(&held), 12, scope,
                    refreshed_focus.clone(), false, true);
                assert!(blocked, "the old contact's release stays inert");
                let (_, blocked, _) = StorageRootFocusVisit::advance(Some(&released), 13, scope,
                    refreshed_focus, false, false);
                assert!(!blocked);
                let (valid, late) = build(&newer, RootOrder::Largest, 23_380_000, at);
                assert!(!valid);
                assert!(labels(&late,&sel).is_empty());
                let replacement = VolumeKey { mount: MountInstance { inode: 99, ..newer.mount.clone() }, ..newer };
                let (_, replaced) = build(&replacement, RootOrder::Largest, 23_380_000, replacement.receipt);
                assert_eq!(StorageRootFocusRows::from_rows(&replaced).focus_after_change(Some(&original), Some(focused)),
                    Some(replacement.tab_id()), "never map a held/focused row onto a replacement volume");
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }

    #[test]
    fn w53_storage_root_card_and_played_projection_build_one_index_for_100_and_2000() {
        use super::super::{Act, downloads::{project_copy_dates, project_storage_copy_cards}};
        for n in [100_u32, 2_000] {
            let mut entry = w37_observed_entry("/fixture/indexed", 123, 0);
            for id in 1..=n {
                entry.cached_copies.push(CachedCopy { app_id: id, name: format!("G{id}"),
                    base_bytes: u64::from(id), install_dir: entry.path.join(id.to_string()) });
            }
            let at = Instant::now();
            for pass in 0..3 {
                if pass == 1 { entry.cached_copies.reverse(); }
                if pass == 2 {
                    let mut conflict = entry.cached_copies[0].clone();
                    conflict.install_dir = entry.path.join("different");
                    entry.cached_copies.push(conflict);
                }
                let key = root_focus_volume("/fixture/indexed", 7, at + Duration::from_millis(pass));
                let selection = ReadOnlyLibrarySelection::from_volume(&key);
                let projection = CopyProjection::new(&entry);
                let games: Vec<_> = entry.cached_copies.iter().map(|c| model::InstalledGame {
                    app_id: c.app_id, library: entry.path.clone(), name: c.name.clone(), install_dir: c.install_dir.clone(),
                    size_on_disk: c.base_bytes, last_played: Some(22), last_updated: None, last_update_bytes: None,
                    playtime_minutes: None, state: model::InstallState::Installed,
                }).collect();
                let mut by_app = std::collections::BTreeMap::<_,Vec<_>>::new();
                for g in &games { by_app.entry(g.app_id).or_default().push(g); }
                let dates = project_copy_dates(&projection, by_app, true, Some(42));
                let expected = n as usize - usize::from(pass == 2);
                assert_eq!(dates.len(), expected);
                assert_eq!(projection.lookups.get(), n as usize);
                let ctx = egui::Context::default();
                let mut result = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    let before = projection.lookups.get();
                    let mut rows = Vec::new();
                    assert!(append_observed_rows_phase(&mut rows, ctx, &selection,
                        VolumeSnapshot::Ready { receipt: key.receipt, entries: std::slice::from_ref(&entry) },
                        |c| Act::InspectStorageCopy(c.clone()), Default::default(), false, &[],
                        &dates, Some(&projection), |_| unreachable!()));
                    let cards = project_storage_copy_cards(&projection, &selection, &rows, Default::default(), &dates);
                    assert_eq!(cards.len(), expected);
                    assert!(cards.values().all(|c| c.copy.volume == selection &&
                        c.copy.install_dir == entry.path.join(c.copy.app_id.to_string()) &&
                        c.facts.iter().any(|f| matches!(f, StorageFact::Played(_)))));
                    assert!(pass != 2 || !cards.values().any(|c| c.copy.app_id == n));
                    // Directly counts real date, row, and card projection lookups; never per-card scans.
                    assert_eq!(projection.lookups.get() - before, 2 * expected);
                    assert_eq!(projection.builds.get(), 1);
                    let different = root_focus_volume("/fixture/indexed", 8, key.receipt);
                    assert!(project_storage_copy_cards(&projection, &ReadOnlyLibrarySelection::from_volume(&different),
                        &rows, Default::default(), &dates).is_empty());
                });
                crate::test_textures::finish_frame(&ctx, &mut result);
            }
        }
    }

    #[test]
    fn w52_storage_large_projection_stays_exact_and_does_not_bind_duplicate_app() {
        let mut entry=w37_observed_entry("/fixture/a/Games",100,0);
        assert!(storage_top_apps::copy_by_app(&entry).is_empty());
        for app_id in 1..=1000 {
            entry.cached_copies.push(CachedCopy {app_id,name:format!("Fixture {app_id}"),
                base_bytes:u64::from(app_id),install_dir:entry.path.join(format!("{app_id}"))});
        }
        let first=storage_top_apps::first_volume_games(&entry);
        let indexed=storage_top_apps::copy_by_app(&entry);
        assert_eq!(first.len(),1000);
        assert_eq!(indexed.len(),1000);
        for game in &first { assert_eq!(indexed.get(&game.app_id).copied(),
            storage_top_apps::unambiguous_copy(&entry,game.app_id)); }
        let keep=game_focus_id(&entry.path,&first[500],500);
        let previous: Vec<_>=indexed.keys().copied().collect();
        drop(indexed);
        entry.cached_copies.reverse();
        assert_eq!(storage_top_apps::copy_by_app(&entry).keys().copied().collect::<Vec<_>>(),previous);
        assert_eq!(game_focus_id(&entry.path,&first[500],20),keep);
        assert_ne!(game_focus_id(Path::new("/fixture/b/Games"),&first[500],20),keep);
        let mut ambiguous=entry.cached_copies[0].clone(); ambiguous.install_dir=entry.path.join("other");
        let ambiguous_id=ambiguous.app_id;
        entry.cached_copies.push(ambiguous);
        assert_eq!(storage_top_apps::copy_by_app(&entry).len(),999);
        assert!(storage_top_apps::unambiguous_copy(&entry,ambiguous_id).is_none());
    }

    #[test]
    fn w51_storage_first_readout_focus_remaps_exact_mature_copy_without_action() {
        use super::super::Row;
        let now = Instant::now();
        let a = root_focus_volume("/fixture/a/Games", 12, now);
        let b = root_focus_volume("/fixture/b/Games", 13, now);
        let card = StorageFirstCard { volume: a.clone(), app_id: 42,
            install_dir: a.root.join("fixture"), title: "Same title".into(),
            total: ">= 10".into(), facts: vec![StorageFact::Status(t!("Scanning…").into())] };
        let rows = vec![
            Row::StorageTabs { tabs: [a.clone(), b.clone()].into_iter().map(|key| VolumeTab {
                key, title: "Same label".into(), capacity: "Known".into(), preferred: false, read_only: false, kind: StorageKind::InternalStorage,
            }).collect(), selected: a.clone() },
            Row::Info { label: card.title.clone(), value: card.row_key() },
        ];
        let cards = std::collections::BTreeMap::from([(card.row_key(), card.clone())]);
        let before = StorageRootFocusRows::from_rows(&rows).with_first_readouts(&rows, &cards);
        assert!(before.contains(card.row_id()));
        assert!(!rows.iter().any(|r| matches!(r, Row::Button { .. } | Row::Toggle { .. })));
        let stale = StorageRootFocusRows::from_rows(&rows).with_first_readouts(&rows, &Default::default());
        assert!(!stale.contains(card.row_id()));

        let fresh = VolumeKey { receipt: now + Duration::from_millis(1), ..a.clone() };
        let mature = root_focus_copy(&fresh, 42, "fixture");
        let other = root_focus_copy(&fresh, 43, "another");
        let after = root_focus_rows(&fresh, &[b, fresh.clone()], &[other, mature.clone()]);
        assert_ne!(card.row_id(), mature.row_id());
        assert_eq!(after.focus_after_change(Some(&before), Some(card.row_id())), Some(mature.row_id()));
        let replaced = VolumeKey { mount: MountInstance { inode: 99, ..fresh.mount.clone() }, ..fresh.clone() };
        let remounted = root_focus_rows(&replaced, &[replaced.clone()],
            &[root_focus_copy(&replaced, 42, "fixture")]);
        assert_eq!(remounted.focus_after_change(Some(&before), Some(card.row_id())), Some(replaced.tab_id()));

        let scope = StorageRootFocusScope { visit: 1, opened: 2, owner: Some(7), login: 3,
            connection: Some(4), viewport: egui::ViewportId::ROOT };
        let (prior, _, _) = StorageRootFocusVisit::advance(None, 10, scope, before, false, false);
        let (_, blocked, changed) = StorageRootFocusVisit::advance(Some(&prior), 11, scope, after, true, true);
        assert!(blocked && changed, "first-readout press cannot become a mature copy action");
    }

    #[test]
    fn w52_storage_preferred_tab_handoff_does_not_restore_old_volume_focus() {
        let at = Instant::now();
        let fallback = root_focus_volume("/fixture/internal", 12, at);
        let unrelated = root_focus_volume("/fixture/other", 14, at);
        let old = root_focus_rows(&fallback, &[fallback.clone(), unrelated.clone()], &[]);
        let ready = at + Duration::from_millis(1);
        let refreshed = VolumeKey { receipt: ready, ..fallback.clone() };
        let other = VolumeKey { receipt: ready, ..unrelated.clone() };
        let preferred = root_focus_volume("/fixture/preferred", 17, ready);
        let next = root_focus_rows(&preferred, &[refreshed, other.clone(), preferred.clone()], &[]);

        assert_eq!(next.focus_after_change(Some(&old), Some(fallback.tab_id())), Some(preferred.tab_id()));
        assert_eq!(next.focus_after_change(Some(&old), Some(unrelated.tab_id())), Some(other.tab_id()));
        assert_eq!(next.focus_after_change(Some(&old), None), Some(preferred.tab_id()));
        assert_eq!(next.rendered_focus(Some(fallback.tab_id()), &[other.tab_id(), preferred.tab_id()]),
            Some(preferred.tab_id()));
    }

    #[test]
    fn w50_storage_root_focus_rebinds_only_exact_same_card_not_ordinal_or_remount() {
        let at=Instant::now();
        let a=root_focus_volume("/synth/a",12,at);
        let b=root_focus_volume("/synth/b",13,at);
        let old_copy=root_focus_copy(&a,42,"same");
        let other=root_focus_copy(&a,43,"other");
        let old=root_focus_rows(&a,&[a.clone(),b.clone()],&[old_copy.clone(),other.clone()]);
        let refreshed=VolumeKey { receipt:at+Duration::from_millis(1),..a.clone() };
        let rebound=root_focus_copy(&refreshed,42,"same");
        let different=root_focus_copy(&refreshed,43,"other");
        let next=root_focus_rows(&refreshed,&[b.clone(),refreshed.clone()],&[different.clone(),rebound.clone()]);
        assert_ne!(old_copy.row_id(),rebound.row_id());
        assert_eq!(next.focus_after_change(Some(&old),Some(old_copy.row_id())),Some(rebound.row_id()));
        assert_eq!(next.rendered_focus(Some(old_copy.row_id()),&[different.row_id(),refreshed.tab_id()]),
            Some(refreshed.tab_id()));
        let missing=root_focus_rows(&refreshed,&[refreshed.clone(),b.clone()],&[different]);
        assert_eq!(missing.focus_after_change(Some(&old),Some(old_copy.row_id())),Some(refreshed.tab_id()));
        let replacement=root_focus_volume("/synth/a",99,refreshed.receipt);
        let same_name=root_focus_copy(&replacement,42,"same");
        let remounted=root_focus_rows(&replacement,&[replacement.clone(),b.clone()],&[same_name]);
        assert_eq!(remounted.focus_after_change(Some(&old),Some(old_copy.row_id())),Some(replacement.tab_id()));
        let removed=root_focus_rows(&b,&[b.clone()],&[root_focus_copy(&b,42,"same")]);
        assert_eq!(removed.focus_after_change(Some(&old),Some(old_copy.row_id())),Some(b.tab_id()));
        assert_eq!(StorageRootFocusRows::default().focus_after_change(Some(&old),Some(old_copy.row_id())),None);
        assert_eq!(next.focus_after_change(None,Some(old_copy.row_id())),Some(refreshed.tab_id()));
    }

    #[test]
    fn w50_storage_root_focus_retires_old_held_touch_and_confirm_through_release() {
        let at=Instant::now();
        let a=root_focus_volume("/synth/a",12,at);
        let rows=root_focus_rows(&a,&[a.clone()],&[root_focus_copy(&a,42,"same")]);
        let scope=StorageRootFocusScope { visit:1, opened:2, owner:Some(76561198000000042),
            login:3, connection:Some(4), viewport:egui::ViewportId::ROOT };
        let (v,blocked,changed)=StorageRootFocusVisit::advance(None,10,scope,rows.clone(),false,false);
        assert!(blocked&&changed);
        let (v,blocked,changed)=StorageRootFocusVisit::advance(Some(&v),11,scope,rows,true,true);
        assert!(!blocked&&!changed);
        let refreshed=VolumeKey{receipt:at+Duration::from_millis(1),..a};
        let fresh=root_focus_rows(&refreshed,&[refreshed.clone()],&[root_focus_copy(&refreshed,42,"same")]);
        let (v,blocked,changed)=StorageRootFocusVisit::advance(Some(&v),12,scope,fresh.clone(),true,false);
        assert!(blocked&&changed);
        let (v,blocked,changed)=StorageRootFocusVisit::advance(Some(&v),12,scope,fresh.clone(),true,false);
        assert!(blocked&&!changed);
        let (v,blocked,_)=StorageRootFocusVisit::advance(Some(&v),13,scope,fresh.clone(),false,true);
        assert!(blocked);
        let (v,blocked,_)=StorageRootFocusVisit::advance(Some(&v),14,scope,fresh.clone(),false,false);
        assert!(!blocked);
        let (v,blocked,_)=StorageRootFocusVisit::advance(Some(&v),15,scope,fresh.clone(),true,true);
        assert!(!blocked);
        assert!(v.prior_rows(scope,16).is_some());
        let replaced=StorageRootFocusScope{login:scope.login+1,..scope};
        assert!(v.prior_rows(replaced,16).is_none());
        let (_,blocked,changed)=StorageRootFocusVisit::advance(Some(&v),16,replaced,fresh,false,true);
        assert!(blocked&&changed);
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct GameCopy {
        app_id: u32,
        host_library: PathBuf,
        bytes: u64,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Library {
        display: &'static str,
        path: PathBuf,
        copies: Vec<GameCopy>,
    }

    fn root(lib: &Library) -> &Path {
        lib.path.as_path()
    }

    #[test]
    fn w52_storage_root_and_details_partition_the_same_volume_once() {
        use StorageMediaAction::*;
        assert_eq!(usage_bytes(1536), format!("1.50 {}", t!("KB")));
        let mut entry = w37_observed_entry("/fixture/library", 50, 0);
        entry.mount_summary.total_bytes = 200;
        entry.breakdown.games_bytes = 100;
        entry.breakdown.dlc_bytes = Some(25);
        entry.breakdown.shader_cache_bytes = 10;
        entry.breakdown.compat_prefixes_bytes = 5;
        entry.breakdown.workshop_bytes = 4;
        entry.breakdown.soundtracks_bytes = 2;
        let quantities = [(Screenshots, 1, 3), (Recordings, 1, 5), (Background, 1, 5)];
        let rows = StorageMediaAction::BROWSE.map(|kind| storage_media_row(kind, &quantities, true, ""));
        let usage = VolumeUsage::from_entry(&entry, 0);
        let root = usage.categories(&rows, true);
        assert_eq!(root, [84, 25, 10, 10, 21, 50].map(Some));
        assert_eq!(root.into_iter().flatten().sum::<u64>(), 200);
        let detail = usage.categories(&rows, false);
        assert_eq!(detail[0], Some(75));
        assert_eq!(detail.into_iter().flatten().sum::<u64>() + 5 + 4, 200);
        for invalid in [&rows[..1], &[rows[0].clone(), rows[1].clone(), rows[0].clone()][..]] {
            assert_eq!(usage.categories(invalid, true)[3..5], [None, None]);
        }
        let mut overflow = rows.clone();
        overflow[0].measured = Some((1, u64::MAX));
        assert_eq!(usage.categories(&overflow, true)[3..5], [None, None]);
        entry.breakdown.dlc_bytes = Some(101);
        entry.mount_summary.total_bytes = 175;
        let stale = VolumeUsage::from_entry(&entry, 0).categories(&rows, true);
        assert_eq!(stale, [Some(109), None, Some(10), None, None, Some(50)]);
    }

    #[test]
    fn w34_storage_media_unknown_duplicate_and_empty_are_distinct() {
        use StorageMediaAction::*;
        let quantities = [(Screenshots, 0, 0), (Recordings, 2, 42),
            (Background, 1, 3), (Background, 1, 3)];
        let empty = storage_media_row(Screenshots, &quantities, true, "Unknown");
        assert!(empty.enabled);
        assert_eq!(empty.measured, Some((0, 0)));
        assert_eq!(storage_media_row(Recordings, &quantities, true, "Unknown").measured, Some((2, 42)));
        let duplicate = storage_media_row(Background, &quantities, true, "Unknown");
        assert!(!duplicate.enabled);
        assert_eq!(duplicate.measured, None);
        assert_eq!(duplicate.value(), "Unknown");
        let stale = storage_media_row(Screenshots, &quantities, false, "Unknown");
        assert!(!stale.enabled);
        assert_eq!(stale.measured, None);
        assert!(storage_media_row(RecordingSettings, &[], true, "").enabled);
        assert_ne!(Screenshots.root_id(&ReadOnlyLibrarySelection::from_visible_row(Instant::now(), Path::new("/a"))),
            Recordings.root_id(&ReadOnlyLibrarySelection::from_visible_row(Instant::now(), Path::new("/a"))));
    }

    #[test]
    fn w53_storage_equal_rows_keep_verified_kind_through_real_detail_render() {
        use crate::bigpicture::{picture_scale, system::display_ergonomics::ViewScalePreference as V};
        use i18n::Lang;

        // Language is process-global; keep the real localized canvas isolated.
        const CHILD: &str = "AURORA_W53_STORAGE_KINDS_CHILD";
        const DONE: &str = "W53_STORAGE_KINDS_DONE";
        if std::env::var_os(CHILD).is_none() {
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::w53_storage_equal_rows_keep_verified_kind_through_real_detail_render");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }

        let at = Instant::now();
        let key = root_focus_volume("/fixture/kinds/Steam", 70, at);
        let selected = ReadOnlyLibrarySelection::from_volume(&key);
        let title = "A long shared fixture title 同名合成条目 ".repeat(3);
        let mut entry = w37_observed_entry(key.root.to_str().unwrap(), 100_000, 21);
        entry.breakdown.games_bytes = 31;
        entry.cached_copies[0].name = title.clone();
        entry.cached_copies.push(CachedCopy {
            app_id: 30, name: "Distinct smaller fixture".into(), base_bytes: 5,
            install_dir: key.root.join("smaller"),
        });
        let runtime = local::StorageRuntimeEntry {
            app_id: 5, name: title, library: key.root.clone(),
            install_dir: key.root.join("runtime"), size_on_disk: 13,
        };
        let other = local::StorageRuntimeEntry {
            library: PathBuf::from("/fixture/other"), ..runtime.clone()
        };
        let reversed_entries = {
            let mut reversed = entry.clone();
            reversed.cached_copies.reverse();
            [reversed]
        };
        let entries = [entry];
        let runtimes = [runtime.clone(), other.clone()];
        let reversed_runtimes = [other.clone(), runtime];
        let wrong_runtimes = [other];
        let usage = m33k_storage_usage(31, 100_000);
        fn snapshot<'a>(
            receipt: Instant, usage: VolumeStorageUsage, entries: &'a [StorageEntry],
            runtimes: &'a [local::StorageRuntimeEntry], complete: bool,
        ) -> VolumeSnapshot<'a> {
            VolumeSnapshot::Accounted { receipt, entries, usage, app_usage_complete: complete, runtimes }
        }
        let normal = snapshot(at, usage, &entries, &runtimes, true);
        let reversed = snapshot(at, usage, &reversed_entries, &reversed_runtimes, true);
        let incomplete = snapshot(at, usage, &entries, &runtimes, false);
        let wrong_root = snapshot(at, usage, &entries, &wrong_runtimes, true);

        // This existing positive fixture must carry the same current, typed
        // catalog receipt as production. Its manifest still supplies the long title.
        let mut state = m36m_card_login(1);
        state.apply(&m36m_card_turn(1, 1, false));
        state.apply(&client::Event::Apps(vec![model::OwnedApp {
            app_id: 21, kind: "game".into(), ..Default::default()
        }]));
        state.apply(&m36m_card_turn(1, 1, true));
        let presentation = DetailPresentation::current(&state, 1, true, false);
        let paint_projection = |snap| {
            let exact = observed_volume(&selected, snap).unwrap();
            presented_volume_detail(&selected, exact, snap, None, presentation.titles, |_| String::new()).0
        };
        let view = paint_projection(normal);
        assert_eq!(view.games, paint_projection(reversed).games);
        for (order, expected) in [
            (DetailOrder::Largest, [5, 21, 30]),
            (DetailOrder::Smallest, [30, 5, 21]),
        ] {
            let ids: Vec<_> = ordered_games(&view.games, order).into_iter()
                .map(|i| (view.games[i].app_id, view.games[i].kind))
                .collect();
            assert_eq!(ids, expected.map(|id| (id, match id {
                5 => Some(DetailGameKind::SteamToolOrRuntime),
                21 => Some(DetailGameKind::InstalledGame),
                _ => None,
            })));
        }
        assert!(paint_projection(incomplete).games.is_empty());
        assert!(paint_projection(wrong_root).games.iter().all(|row| row.kind.is_none()));
        let first = view.games.iter().find(|row| row.app_id == 21).unwrap();
        let mut uncertain_pair = [first.clone(), GameLine { app_id: 40, kind: None, ..first.clone() }];
        retain_colliding_game_kinds(&mut uncertain_pair);
        assert!(uncertain_pair[0].kind.is_some() && uncertain_pair[1].kind.is_none());
        let mut different_exact_bytes = [first.clone(), GameLine {
            app_id: 40, bytes: first.bytes + 1, ..first.clone()
        }];
        retain_colliding_game_kinds(&mut different_exact_bytes);
        assert!(different_exact_bytes.iter().all(|row| row.kind.is_none()));

        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(960.0, 2000.0));
        let pane = Rect::from_min_size(pos2(80.0, 20.0), egui::vec2(320.0, 1850.0));
        let visit = Id::unique("m36b-storage-kind-readout");
        for (lang, installed, tool) in [
            (Lang::English, "Installed game", "Steam tool/runtime"),
            (Lang::SimplifiedChinese, "已安装游戏", "Steam 工具/运行时"),
        ] {
            i18n::set_language(lang);
            for scale in [V::Auto { restore: 1.5 }, V::Manual(1.5)] {
                let s = picture_scale(screen, 1.0, 1.0, None, scale.effective_multiplier(), false);
                for via_cache in [false, true] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut focus = Focus::default();
                    let mut paint = |snapshot, order| {
                        let mut result = None;
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), focused: true, ..Default::default()
                        }, |ui| {
                            focus.begin(ui, None, false);
                            let sort = sort_id(selected.root()).with(selected.row_id());
                            let state = (if via_cache { sort.with(visit) } else { sort }).with("order");
                            let frame = ui.ctx().cumulative_frame_nr();
                            ui.ctx().data_mut(|data| data.insert_temp(state, (frame, order)));
                            result = Some(draw_observed(ui, &mut focus, pane, pane.top(), s, 1.5, true,
                                &selected, snapshot, None, false, &[], |_| String::new(),
                                via_cache.then_some(visit), presentation));
                        });
                        textures.finish(&mut out);
                        let result = result.unwrap();
                        assert!(!result.back && !result.manage && result.media.is_none());
                        out.shapes
                    };
                    for (snapshot, order) in [(normal, DetailOrder::Largest), (reversed, DetailOrder::Smallest)] {
                        let shapes = paint(snapshot, order);
                        let value = |label| format!("{label} · {}", storage_top_apps::recorded_bytes_label(13));
                        let bounds = |label| {
                            let expected = value(label);
                            let (text, clip) = shapes.iter().find_map(|shape| match &shape.shape {
                                egui::Shape::Text(text) if text.galley.job.text == expected =>
                                    Some((text, shape.clip_rect)),
                                _ => None,
                            }).expect("both exact source labels are painted");
                            assert!(!text.galley.elided);
                            let ink = text.galley.rect.translate(text.pos.to_vec2());
                            assert!(clip.expand(0.5).contains_rect(ink));
                            assert!(pane.expand(0.5).contains_rect(ink));
                            ink
                        };
                        let installed_bounds = bounds(installed);
                        let tool_bounds = bounds(tool);
                        assert!(tool_bounds.bottom() < installed_bounds.top(), "exact AppID breaks the tie");
                        let smaller = shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.job.text == "Distinct smaller fixture" =>
                                Some(text.pos.y),
                            _ => None,
                        }).expect("the non-tied item is still painted");
                        match order {
                            DetailOrder::Largest => assert!(smaller > installed_bounds.bottom()),
                            DetailOrder::Smallest => assert!(smaller < tool_bounds.top()),
                        }
                    }
                    for snapshot in [incomplete, VolumeSnapshot::Expired, wrong_root] {
                        let shapes = paint(snapshot, DetailOrder::Smallest);
                        assert!(!shapes.iter().any(|shape| match &shape.shape {
                            egui::Shape::Text(text) => [installed, tool].iter()
                                .any(|label| text.galley.job.text.starts_with(&format!("{label} · "))),
                            _ => false,
                        }), "old or unverified source labels cannot survive an evidence change");
                    }
                }
            }
        }
        println!("{DONE}");
    }

    fn m36m_card_login(epoch: u64) -> client::State {
        let mut s = client::State::default();
        s.apply(&client::Event::LoggedIn { steam_id: 7, account: "synthetic".into() });
        s.apply(&client::Event::LaunchEpoch { owner: 7, epoch });
        s.apply(&client::Event::Link(client::Link::Online));
        s
    }

    fn m36m_card_turn(epoch: u64, turn: u64, accepted: bool) -> client::Event {
        client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner: 7, epoch, turn, apps: accepted.then(Default::default),
        })
    }

    #[test]
    fn w53_m36f_storage_game_evidence_from_manifest_through_detail_frames() {
        use i18n::Lang;

        // Catalog revisions and locale changes must exercise the same Context.
        // Isolate process-global language from the rest of the test suite.
        const CHILD: &str = "AURORA_M36F_STORAGE_GAME_EVIDENCE_CHILD";
        const DONE: &str = "M36F_STORAGE_GAME_EVIDENCE_DONE";
        if std::env::var_os(CHILD).is_none() {
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::w53_m36f_storage_game_evidence_from_manifest_through_detail_frames");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }

        const APP: model::AppId = 2000;
        const TOOL: model::AppId = 228980;
        const SIZE: u64 = 13;
        fn scan(root: &Path, app_parent: &str, tool_bytes: u64) -> (StorageEntry, Vec<local::StorageRuntimeEntry>) {
            let steamapps = root.join("steamapps");
            // Distinct folders: a same-name shadow directory must not steer parse_manifest.
            for (id, parent, folder, bytes) in [
                (APP, app_parent, "AlbumOrGame", SIZE), (TOOL, "common", "VerifiedTool", tool_bytes),
            ] {
                std::fs::create_dir_all(steamapps.join(parent).join(folder)).unwrap();
                let manifest = format!(r#""AppState" {{ "appid" "{id}" "name" "Shared" "installdir" "{folder}" "StateFlags" "4" "SizeOnDisk" "{bytes}" }}"#);
                std::fs::write(steamapps.join(format!("appmanifest_{id}.acf")), manifest).unwrap();
            }
            let (games, runtimes, complete) = local::scan_library_with_runtimes(root);
            assert!(complete);
            assert_eq!((games.len(), runtimes.len()), (1, 1));
            assert_eq!((games[0].app_id, games[0].size_on_disk), (APP, SIZE));
            assert_eq!(games[0].install_dir, steamapps.join(app_parent).join("AlbumOrGame"));
            assert_eq!(local::is_soundtrack(&games[0]), app_parent == "music");
            assert_eq!((runtimes[0].app_id, runtimes[0].size_on_disk), (TOOL, tool_bytes));
            assert_eq!(runtimes[0].install_dir, steamapps.join("common/VerifiedTool"));
            let mut entry = w37_observed_entry(root.to_str().unwrap(), 100_000, 0);
            // Same four recorded fields as start_storage_probe. Do not inject
            // verdicts into either the untyped manifest rows or runtime receipt.
            entry.cached_copies = games.into_iter().map(|g| CachedCopy {
                app_id: g.app_id, name: g.name, base_bytes: g.size_on_disk, install_dir: g.install_dir,
            }).collect();
            entry.breakdown.games_bytes = SIZE + tool_bytes;
            (entry, runtimes)
        }

        let tmp = tempfile::tempdir().unwrap();
        let (album, mut runtimes) = scan(&tmp.path().join("DiskA"), "music", SIZE);
        let (game, game_rt) = scan(&tmp.path().join("DiskB"), "common", SIZE);
        let (unequal, unequal_rt) = scan(&tmp.path().join("DiskC"), "common", SIZE + 1);
        // Same AppIDs and manifests on all three roots. Only the selected
        // root's folder and measurements may be candidates for its badges.
        runtimes.extend(game_rt);
        runtimes.extend(unequal_rt);
        let entries = [album, game, unequal];
        let top = storage_top_apps::project(&entries);
        assert_eq!(top.len(), 1, "verified runtimes are not actionable global top apps");
        assert_eq!((top[0].app_id, top[0].base_bytes, top[0].copy_count), (APP, 3 * SIZE, 3));
        let receipt = Instant::now();
        let keys = std::array::from_fn::<_, 3, _>(|i|
            root_focus_volume(entries[i].path.to_str().unwrap(), i as u64 + 90, receipt));
        let selections = keys.each_ref().map(ReadOnlyLibrarySelection::from_volume);
        let state_for = |record: Option<(model::AppId, &str)>| {
            let mut state = m36m_card_login(1);
            state.apply(&m36m_card_turn(1, 1, false));
            state.apps = record.map(|(id, kind)| std::collections::BTreeMap::from([(APP, model::OwnedApp {
                app_id: id, name: "Shared".into(), kind: kind.into(), ..Default::default()
            })]));
            state.apply(&m36m_card_turn(1, 1, true));
            state
        };
        let absent = state_for(None);
        let music = state_for(Some((APP, "music")));
        let unknown = state_for(Some((APP, "")));
        let other_id = state_for(Some((APP + 1, "game")));
        let positive = state_for(Some((APP, "game")));

        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(960.0, 2000.0));
        let pane = Rect::from_min_size(pos2(80.0, 20.0), egui::vec2(600.0, 1850.0));
        let visit = Id::unique("m36f-storage-game-evidence");
        let mut verify = |disk: usize, state: &client::State, rev: u64, cached: bool,
            builds: usize, game_badge: bool, tool_badge: bool| {
            let entry = &entries[disk];
            let selected = &selections[disk];
            let snap = VolumeSnapshot::Accounted { receipt, entries: &entries,
                usage: m33k_storage_usage(entry.breakdown.games_bytes, 100_000),
                app_usage_complete: true, runtimes: &runtimes };
            let pres = DetailPresentation::current(state, rev, true, false);
            let _ = take_detail_work();
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                result = Some(draw_observed(ui, &mut focus, pane, pane.top(), 1.0, 1.0, true,
                    selected, snap, None, true, &[], |_| String::new(), cached.then_some(visit), pres));
            });
            textures.finish(&mut out);
            let body = result.unwrap();
            assert!(!body.manage && body.media.is_none() && !body.back);
            assert_eq!(take_detail_work()[0], builds);
            let key = detail_projection_key(&ctx);
            let stored = ctx.data(|data| data.get_temp::<DetailVisitProjection>(key));
            assert_eq!(stored.is_some(), cached);
            let rows = if let Some(stored) = stored {
                stored.content.0.games.clone()
            } else {
                presented_volume_detail(selected, observed_volume(selected, snap).unwrap(), snap,
                    None, pres.titles, |_| String::new()).0.games
            };
            let tool_bytes = if disk == 2 { SIZE + 1 } else { SIZE };
            assert_eq!(rows.len(), 2, "uncertain type must never lose measured capacity");
            for (id, bytes, kind) in [
                (APP, SIZE, game_badge.then_some(DetailGameKind::InstalledGame)),
                (TOOL, tool_bytes, tool_badge.then_some(DetailGameKind::SteamToolOrRuntime)),
            ] {
                let row = rows.iter().find(|g| g.app_id == id).unwrap();
                assert_eq!((row.name.as_str(), row.bytes, row.kind), ("Shared", u128::from(bytes), kind));
                let value = row.detail_value();
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.job.text == value)), "missing rendered value: {value}");
            }
            for (kind, expected) in [(DetailGameKind::InstalledGame, game_badge),
                (DetailGameKind::SteamToolOrRuntime, tool_badge)] {
                let prefix = format!("{} · ", kind.label());
                let painted = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.job.text.starts_with(&prefix))).count();
                assert_eq!(painted, if expected { 1 } else { 0 }, "stale or missing {prefix:?}");
            }
            let ids = |order| ordered_games(&rows, order).into_iter().map(|i| rows[i].app_id).collect::<Vec<_>>();
            assert_eq!(ids(DetailOrder::Largest), if disk == 2 { [TOOL, APP] } else { [APP, TOOL] });
            assert_eq!(ids(DetailOrder::Smallest), [APP, TOOL]);
            let app = rows.iter().find(|g| g.app_id == APP).unwrap();
            // Focus follows the same root/AppID, not visible rank or another disk.
            let focus_id = game_focus_id(&entry.path, app, 0);
            assert_eq!(focus_id, game_focus_id(&entry.path, app, 1));
            assert_ne!(focus_id, game_focus_id(&entries[(disk + 1) % entries.len()].path, app, 0));
            // Neither a matching caption nor the runtime badge grants an Inspect/Manage ticket.
            assert!(CopyProjection::new(entry).get(TOOL).is_none());
            let rt = runtimes.iter().find(|r| r.library == entry.path && r.app_id == TOOL).unwrap();
            let ticket = StorageCopyRow { volume: selected.clone(), app_id: TOOL, install_dir: rt.install_dir.clone() };
            assert!(!admitted_detail_copy(selected, entry, snap, &ticket));
            focus_id
        };

        i18n::set_language(Lang::English);
        let album_focus = verify(0, &absent, 1, false, 0, false, true);
        verify(0, &absent, 1, true, 1, false, true); // cold build
        assert_eq!(album_focus, verify(0, &absent, 1, true, 0, false, true)); // actual cache hit
        verify(0, &music, 2, true, 1, false, true);
        verify(0, &unknown, 3, true, 1, false, true);
        verify(0, &positive, 4, true, 1, false, true); // conflicting music path
        let game_focus = verify(1, &positive, 4, false, 0, true, true);
        assert_ne!(album_focus, game_focus);
        verify(1, &positive, 4, true, 1, true, true);
        assert_eq!(game_focus, verify(1, &positive, 4, true, 0, true, true));
        i18n::set_language(Lang::SimplifiedChinese);
        verify(1, &positive, 4, true, 1, true, true); // same visit/revision, new locale
        verify(1, &music, 5, true, 1, false, true); // current catalog retracts game
        verify(1, &unknown, 6, true, 1, false, true);
        verify(1, &other_id, 7, true, 1, false, true);
        verify(1, &absent, 8, true, 1, false, true); // common alone is not proof
        verify(1, &positive, 9, true, 1, true, true);
        verify(2, &positive, 9, true, 1, false, false); // different exact bytes

        // Same physical card, same visit, same account. Run the actual login /
        // saved preview / accepted directory event order through State::apply.
        let apps = |kind: &str| client::Event::Apps(vec![model::OwnedApp {
            app_id: APP, name: "Shared".into(), kind: kind.into(), ..Default::default()
        }]);
        let mut relog = m36m_card_login(10);
        relog.apply(&m36m_card_turn(10, 1, false));
        relog.apply(&apps("game"));
        relog.apply(&m36m_card_turn(10, 1, true));
        verify(1, &relog, 20, true, 1, true, true);
        relog.apply(&client::Event::LoggedIn { steam_id: 7, account: "synthetic".into() });
        relog.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
        relog.apply(&client::Event::Link(client::Link::Online));
        relog.apply(&apps("game")); // prior sign-in; still a measured 13 B copy
        verify(1, &relog, 21, true, 1, false, true);
        relog.apply(&m36m_card_turn(11, 1, false));
        relog.apply(&client::Event::StoreOsCoverage(client::StoreOsCoveragePublication {
            owner: 7, epoch: 11, generation: 0, turn: 1,
            status: client::StoreOsCoverage::Incomplete, resume: None,
        }));
        relog.apply(&m36m_card_turn(10, 1, true)); // late old completion
        verify(1, &relog, 21, true, 0, false, true);
        for (index, kind) in ["music", "tool", "dlc", "", "game"].into_iter().enumerate() {
            let turn = index as u64 + 2;
            let rev = 20 + turn;
            relog.apply(&m36m_card_turn(11, turn, false));
            relog.apply(&apps(kind));
            verify(1, &relog, rev, true, 1, false, true);
            relog.apply(&m36m_card_turn(11, turn, true));
            // Same row revision: the independent receipt invalidates cached
            // geometry/content. Its empty ownership set does NOT imply type.
            assert_eq!(game_focus, verify(1, &relog, rev, true, 1, kind == "game", true));
            verify(1, &relog, rev, true, 0, kind == "game", true);
        }
        relog.apply(&m36m_card_turn(11, 6, false)); // matching revocation
        verify(1, &relog, 26, true, 1, false, true);
        relog.apply(&m36m_card_turn(11, 6, true)); // same-turn late reply
        verify(1, &relog, 26, true, 0, false, true);

        // A completed scoped coverage publication follows the fresh PICS
        // rows even when there is no personal licence completion. Pending,
        // cross-generation and retired publications cannot certify them.
        let coverage = |generation, status| client::Event::StoreOsCoverage(client::StoreOsCoveragePublication {
            owner: 7, epoch: 11, generation, turn: 7, status, resume: None,
        });
        relog.apply(&m36m_card_turn(11, 7, false));
        relog.apply(&apps("game"));
        relog.apply(&coverage(3, client::StoreOsCoverage::Loading));
        verify(1, &relog, 27, true, 1, false, true);
        relog.apply(&coverage(4, client::StoreOsCoverage::Complete));
        verify(1, &relog, 27, true, 0, false, true);
        relog.apply(&coverage(3, client::StoreOsCoverage::Complete));
        verify(1, &relog, 27, true, 1, true, true);
        relog.apply(&client::Event::Link(client::Link::Offline));
        verify(1, &relog, 27, true, 1, false, true);

        // A same-root runtime receipt that contradicts the ordinary AppID
        // cannot certify a game. Preserve its original one-copy accounting.
        let mut conflicting = runtimes.clone();
        let witness = conflicting.iter().find(|rt| rt.library == entries[1].path).unwrap().clone();
        conflicting.push(local::StorageRuntimeEntry { app_id: APP, ..witness });
        let snap = VolumeSnapshot::Accounted { receipt, entries: &entries, app_usage_complete: true,
            usage: m33k_storage_usage(2 * SIZE, 100_000), runtimes: &conflicting };
        let (view, _) = presented_volume_detail(&selections[1], &entries[1], snap, None,
            DetailPresentation::current(&positive, 9, true, false).titles, |_| String::new());
        assert_eq!(view.games.len(), 2);
        assert_eq!(view.games.iter().find(|g| g.app_id == APP).map(|g| (g.kind, g.bytes)), Some((None, 13)));
        assert_eq!(view.games.iter().find(|g| g.app_id == TOOL).unwrap().kind, Some(DetailGameKind::SteamToolOrRuntime));
        println!("{DONE}");
    }

    #[test]
    fn ui_w06_c06_order_keeps_cache_and_focus_identity_with_equal_sizes() {
        let games = vec![
            GameLine { app_id: 7, name: "long".into(), bytes: 20, kind: None },
            GameLine { app_id: 4, name: "same size".into(), bytes: 20, kind: None },
            GameLine { app_id: 9, name: "small".into(), bytes: 5, kind: None },
        ];
        let baseline = games.clone();
        assert_eq!(ordered_games(&games, DetailOrder::Largest), vec![1, 0, 2]);
        assert_eq!(ordered_games(&games, DetailOrder::Smallest), vec![2, 1, 0]);
        assert_eq!(games, baseline);
        let root = Path::new("/fixture/library");
        let id = game_focus_id(root, &games[0], 0);
        assert_eq!(id, game_focus_id(root, &games[0], ordered_games(&games, DetailOrder::Smallest)[2]));
        assert_ne!(id, game_focus_id(Path::new("/fixture/other"), &games[0], 0));
    }

    #[test]
    fn ui_w06_c06_sort_activation_and_passive_render_are_read_only() {
        let ctx = egui::Context::default();
        let root = Path::new("/fixture/library");
        let view = DetailView {
            library: root.display().to_string(),
            summary: "fixture bytes".to_owned(),
            games: vec![
                GameLine { app_id: 2, name: "big".into(), bytes: 20, kind: None },
                GameLine { app_id: 3, name: "smaller".into(), bytes: 5, kind: None },
            ],
        };
        let baseline = view.games.clone();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let mut last_frame = None;
        for (index, (enabled, expected)) in [
            (true, DetailOrder::Smallest),
            (false, DetailOrder::Smallest),
            (true, DetailOrder::Largest),
        ].into_iter().enumerate() {
            let mut press = true;
            let mut frame = 0;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                time: Some(index as f64 / 60.0),
                focused: true,
                ..Default::default()
            }, |root_ui| {
                let ui = &*root_ui;
                focus.current = Some(sort_id(root));
                focus.begin(ui, None, std::mem::take(&mut press));
                let clip = ui.max_rect();
                let result = draw(ui, &mut focus, clip, clip.top(), 1.0, enabled, root, Some(&view));
                assert!(!result.back);
                frame = ui.ctx().cumulative_frame_nr();
                assert_eq!(remembered_order(ui, sort_id(root).with("order"), frame), expected);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(!press, "the root UI ran this frame");
            if let Some(last) = last_frame {
                assert_eq!(frame, last + 1, "each sort observation is a fresh frame");
            }
            last_frame = Some(frame);
        }
        assert_eq!(view.games, baseline);
    }

    #[test]
    fn w35_storage_details_native_text_matrix_keeps_measured_content_and_hits() {
        use crate::bigpicture::{focus::Scroller, picture_scale,
            system::display_ergonomics::ViewScalePreference as V};
        let root = Path::new("/synthetic/second/SteamLibrary");
        let selected = ReadOnlyLibrarySelection::from_visible_row(Instant::now(), root);
        let view = DetailView {
            library: format!("{} · Second", "External storage with an extra long readable label ".repeat(5)),
            summary: format!("{} · 900 GiB", "Measured capacity is available ".repeat(4)),
            games: vec![GameLine { app_id: 17, name: "Long synthetic installed title".repeat(4), bytes: 300, kind: None }],
        };
        let media = [
            StorageMediaRow { action: StorageMediaAction::Screenshots,
                measured: Some((123456, 78901234)), reason: "", enabled: true },
            StorageMediaRow { action: StorageMediaAction::Recordings,
                measured: None, reason: "Unknown recording inventory for this storage volume", enabled: false },
        ];
        let usage = VolumeUsage { observed: [Some(300), None, None, Some(0), None, Some(10)],
            omitted_copies: 1, ..Default::default() };
        let media_id = media[0].action.detail_id(&selected);
        let count = media[0].value();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(950.0, 720.0));
        let pane = Rect::from_min_size(pos2(180.0, 20.0), egui::vec2(300.0, 250.0));
        for v in [V::Manual(1.0), V::Manual(1.25), V::Manual(1.5), V::Auto { restore: 1.5 }] {
            let ctx = egui::Context::default();
            let s = picture_scale(screen, 1.0, 1.0, None, v.effective_multiplier(), false);
            let mut baseline = 0.0;
            for pct in [100_u8, 125, 150] {
                settings_paint::publish_native_text_scale(&ctx, pct);
                let mut focus = Focus::default();
                focus.current = Some(media_id);
                let mut sample = |pos: f32, press: bool, events: Vec<egui::Event>| {
                    let origin = pane.top() - pos;
                    let mut bounds = Rect::NOTHING;
                    let mut extent = 0.0;
                    let mut accepted = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, events, ..Default::default()
                    }, |ui| {
                        focus.begin(ui, None, press);
                        let text = settings_paint::text_scale_factor(settings_paint::native_text_scale_pct(ui.ctx()));
                        let result = draw_detail(ui, &mut focus, pane, origin, s, text, true, root,
                            Some(&view), Some(usage), None, None, Some((&selected, &media)), None, None);
                        extent = result.next_y - origin;
                        accepted = result.media;
                        assert_eq!(focus.current, Some(media_id));
                        let (rect, place) = focus.focused().expect("the production media row kept its id");
                        assert_eq!(place, Place::Page);
                        bounds = rect;
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    (bounds, extent, accepted, out.shapes)
                };
                let (initial, extent, denied, first) = sample(0.0, true, Vec::new());
                assert_eq!(denied, None, "clipped media row must not open");
                assert_eq!(initial.x_range(), pane.x_range());
                assert!(extent > pane.height());
                if pct == 100 { baseline = extent; }
                if pct == 150 { assert!(extent > baseline, "T must grow the real wrapped content"); }
                let header = first.iter().find_map(|entry| match &entry.shape {
                    egui::Shape::Text(text) if text.galley.job.text.contains(&view.library) => Some(text),
                    _ => None,
                }).expect("the actual long title was drawn");
                assert!(!header.galley.elided);
                let expected = SpTypography::FIELD_LABEL * s * f32::from(pct) / 100.0;
                assert!((header.galley.job.sections[0].format.font_id.size - expected).abs() < 0.01);
                let mut scroll = Scroller::default();
                scroll.reveal(initial.top() - pane.top(), initial.bottom() - pane.top(), pane.height(), 16.0 * s);
                scroll.clamp(extent, pane.height());
                assert!(scroll.target > 0.0);
                let (visible, extent, opened, shown) = sample(scroll.target, true, Vec::new());
                assert!(pane.contains_rect(visible));
                assert!(extent >= pane.height());
                assert_eq!(opened, Some(StorageMediaAction::Screenshots));
                let (text, text_clip) = shown.iter().find_map(|entry| match &entry.shape {
                    egui::Shape::Text(text) if text.galley.job.text == count => Some((text, entry.clip_rect)),
                    _ => None,
                }).expect("the measured media count was drawn");
                assert_eq!(text_clip, visible);
                assert!(!text.galley.elided);
                assert!(visible.expand(0.5).contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
                let pos = visible.center();
                let click = |pressed| vec![egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                        pressed, modifiers: egui::Modifiers::NONE }];
                assert_eq!(sample(scroll.target, false, click(true)).2, None);
                assert_eq!(sample(scroll.target, false, click(false)).2, Some(StorageMediaAction::Screenshots));
            }
        }
    }

    #[test]
    fn w34_storage_wrapped_header_keeps_painted_height_and_focused_row_aligned() {
        use crate::bigpicture::focus::Scroller;

        let root = Path::new("/fixture/library");
        let view = DetailView {
            library: "Synthetic storage library with a long label ".repeat(8),
            summary: "Synthetic capacity and available space summary ".repeat(8),
            games: vec![GameLine { app_id: 2, name: "fixture game".into(), bytes: 20, kind: None }],
        };
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 1000.0));
        let game_id = game_focus_id(root, &view.games[0], 0);
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            for pct in [100_u8, 125, 150] {
                settings_paint::publish_native_text_scale(&ctx, pct);
                // Preserve the native-sized pane and also force a genuine
                // overflow on the short pane, regardless of font fallback.
                for (height, must_scroll) in [(600.0, false), (220.0, true)] {
                    let pane = Rect::from_min_size(Pos2::ZERO,
                        egui::vec2(260.0 * s, (height * s).round()));
                    let mut focus = Focus::default();
                    focus.current = Some(game_id);
                    let mut sample = |position: f32| {
                        let origin = pane.top() - position;
                        let mut observed = None;
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), focused: true, ..Default::default()
                        }, |ui| {
                            let painter = ui.painter().with_clip_rect(pane.intersect(ui.clip_rect()));
                            let span = pane.x_range();
                            let text = settings_paint::text_scale_factor(
                                settings_paint::native_text_scale_pct(ui.ctx()));
                            let crumb = StorageRowLayout::new(&painter, span, s, text,
                                t!("Storage"), "", Some(icons::CARET_LEFT));
                            let count = format!("{} {} · {}", t!("Items"), view.games.len(), t!("Read-only"));
                            let count_row = StorageRowLayout::new(&painter, span, s, text, &count, "", None);
                            let crumb_bottom = super::super::settings_detail_row(span, 0.0,
                                crumb.height(52.0, s), s).bottom();

                            focus.begin(ui, None, false);
                            let result = draw(ui, &mut focus, pane, origin, s, true, root, Some(&view));
                            let (bounds, place) = focus.focused().expect("actual game inspection row");
                            assert_eq!(focus.current, Some(game_id));
                            assert_eq!(place, Place::Page);
                            assert_eq!(bounds.x_range(), pane.x_range());
                            assert!(focus.exists(back_id()));
                            assert!(!result.back && !result.manage && result.media.is_none());
                            observed = Some((bounds, result.next_y, crumb_bottom, count_row.height(48.0, s)));
                        });
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        (observed.unwrap(), out.shapes)
                    };

                    // The full-size focused rectangle is registered before
                    // scrolling. Inspect the actual painted galleys in that pass.
                    let ((initial, body_bottom, crumb_bottom, count_height), first) = sample(0.0);
                    let title = first.iter().find_map(|entry| match &entry.shape {
                        egui::Shape::Text(text) if text.galley.job.text.contains(view.library.as_str()) => Some(text),
                        _ => None,
                    }).expect("actual storage title");
                    let meta = first.iter().find_map(|entry| match &entry.shape {
                        egui::Shape::Text(text) if text.galley.job.text == view.summary => Some(text),
                        _ => None,
                    }).expect("actual storage summary");
                    for painted in [title, meta] {
                        assert!(!painted.galley.elided);
                        assert!(painted.galley.rows.len() > 2);
                    }
                    let title_h = title.galley.size().y.ceil();
                    let meta_h = meta.galley.size().y.ceil();
                    assert!((meta.pos.y - title.pos.y - 6.0 * s - title_h).abs() < 0.01);
                    let header_h = 70.0_f32.max((title_h + meta_h) / s + 26.0);
                    let header_bottom = super::super::settings_detail_row(
                        pane.x_range(), crumb_bottom, header_h, s).bottom();
                    let expected_top = super::super::settings_detail_row(
                        pane.x_range(), header_bottom, count_height, s).bottom();
                    assert!((initial.top() - pane.top() - expected_top).abs() < 0.01);
                    assert_eq!(body_bottom, initial.bottom());

                    // Match the production Storage details scroll boundary:
                    // reveal the actual focus geometry, clamp to content, then
                    // paint at the settled target. Do not crop the focus rectangle.
                    let extent = body_bottom - pane.top();
                    let mut scroll = Scroller::default();
                    scroll.reveal(initial.top() - pane.top(), initial.bottom() - pane.top(),
                        pane.height(), 16.0 * s);
                    scroll.clamp(extent, pane.height());
                    assert_eq!(scroll.target, (extent - pane.height()).max(0.0));
                    if must_scroll {
                        assert!(scroll.target > 0.0);
                    }

                    let ((visible, settled_bottom, _, _), settled) = sample(scroll.target);
                    assert!(pane.contains_rect(visible), "revealed row at scale {s}, text {pct}, pane {height}: {visible:?}");
                    assert_eq!(settled_bottom, visible.bottom());
                    assert!((visible.top() + scroll.target - initial.top()).abs() < 0.01);
                    assert!((visible.height() - initial.height()).abs() < 0.01);
                    let (label, paint_clip) = settled.iter().find_map(|entry| match &entry.shape {
                        egui::Shape::Text(text) if text.galley.job.text == view.games[0].name =>
                            Some((text, entry.clip_rect)),
                        _ => None,
                    }).expect("revealed game label");
                    assert_eq!(paint_clip, visible);
                    assert!(!label.galley.elided);
                    assert!(visible.contains_rect(label.galley.rect.translate(label.pos.to_vec2())));
                }
            }
        }
    }

    #[test]
    fn w27b_compact_volume_keeps_mount_identity_before_any_ellipsis() {
        let path = Path::new("/run/media/armada/EG8Y7/SteamLibrary");
        let full = path.to_str().unwrap();
        assert_eq!(compact_library_label(path, full, true), full);
        assert_eq!(compact_library_label(path, full, false), format!("EG8Y7 ({full})"));
        assert_eq!(compact_library_label(Path::new("/"), "/", false), "/");
        assert!(compact_library_label(Path::new("/home/本地库"), "/home/本地库", false).starts_with("本地库 ("));
    }

    fn fixture() -> [Library; 2] {
        let library = |path: &str, unique_id: u32, copy_bytes: u64| {
            let path = PathBuf::from(path);
            Library {
                display: "Steam Library", // deliberately identical translated text
                copies: vec![
                    GameCopy {
                        app_id: 42,
                        host_library: path.clone(),
                        bytes: copy_bytes,
                    },
                    GameCopy {
                        app_id: unique_id,
                        host_library: path.clone(),
                        bytes: 5,
                    },
                ],
                path,
            }
        };
        [
            library("/synthetic/internal/Steam", 100, 10),
            library("/synthetic/sd/Steam", 200, 30),
        ]
    }

    #[test]
    fn m5_storage_details_selects_the_second_library_by_identity_before_and_after_visual_reorder() {
        let receipt = Instant::now();
        let [internal, removable] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&removable));
        for rows in [
            [internal.clone(), removable.clone()],
            [removable.clone(), internal.clone()],
        ] {
            let resolve = selected.resolve(Some(receipt), &rows, root).unwrap();
            assert_eq!(resolve, &removable);
            assert_eq!(
                resolve
                    .copies
                    .iter()
                    .map(|g| (g.app_id, g.bytes))
                    .collect::<Vec<_>>(),
                [(42, 30), (200, 5)]
            );
            assert!(
                resolve
                    .copies
                    .iter()
                    .all(|g| g.host_library == removable.path)
            );
        }
    }

    #[test]
    fn m5_storage_details_never_retargets_removed_replaced_pending_or_ambiguous_roots() {
        let receipt = Instant::now();
        let [internal, removable] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&removable));
        assert_eq!(
            selected.resolve(Some(receipt), std::slice::from_ref(&internal), root),
            Err(Unavailable::RootMissing)
        );
        assert_eq!(
            selected.resolve(None, std::slice::from_ref(&removable), root),
            Err(Unavailable::NoUsableSnapshot)
        );
        assert_eq!(
            selected.resolve(
                Some(receipt + Duration::from_secs(1)),
                std::slice::from_ref(&removable),
                root
            ),
            Err(Unavailable::SnapshotChanged)
        );
        assert_eq!(
            selected.resolve(Some(receipt), &[removable.clone(), removable.clone()], root),
            Err(Unavailable::DuplicateRoot)
        );
    }

    #[test]
    fn w45_capacity_caption_does_not_show_contradictory_total_or_borrow_other_root() {
        let root = PathBuf::from("/fixture/a/Steam");
        let mut entry = StorageEntry {
            path: root.clone(), free_bytes: Some(80), summary: Default::default(),
            breakdown: local::storage_breakdown::LibraryStorageBreakdown {
                library: root.clone(), games_bytes: 10, free_space_bytes: Some(80),
                ..Default::default()
            },
            per_game: Default::default(), cached_copies: vec![], orphaned: Default::default(),
            mount_summary: Default::default(), verified_removable_mount: None,
        };
        assert_eq!(observed_capacity(&entry), Some((80, None)));
        assert_eq!(volume_capacity_caption(&entry), Some(t!("{free} free", free = ui::bytes(80)).to_string()));
        entry.mount_summary.total_bytes = 79;
        assert!(volume_capacity_caption(&entry).is_none());
        assert_eq!(volume_caption("Steam", &entry), format!("Steam · {}", t!("Unknown")));
        let observed = VolumeUsage::from_entry(&entry, 0);
        assert_eq!(observed.observed[0], Some(10)); // independent measured item survives
        assert_eq!((observed.observed[4], observed.observed[5]), (None, None));
        entry.mount_summary.total_bytes = 80;
        assert_eq!(observed_capacity(&entry), Some((80, Some(80))));
        entry.breakdown.library = PathBuf::from("/fixture/b/Steam");
        assert!(volume_capacity_caption(&entry).is_none());
        assert_eq!(volume_caption("Steam", &entry), format!("Steam · {}", t!("Drive unavailable")));
        entry.breakdown.library = root;
        entry.breakdown.free_space_bytes = Some(0);
        entry.free_bytes = Some(0);
        assert_eq!(observed_capacity(&entry), Some((0, Some(80))));
        assert!(volume_capacity_caption(&entry).unwrap().contains(&ui::bytes(0)));
    }

    #[test]
    fn w49_root_capacity_anchors_measured_free_and_leaves_unknown_gap() {
        let values = [Some(10), Some(4), None, Some(1), None, Some(20)];
        let spans = root_capacity_spans(values, Some(100)).unwrap();
        assert_eq!(spans, [(0.0, 0.1), (0.1, 0.14), (0.14, 0.14),
            (0.14, 0.15), (0.15, 0.15), (0.8, 1.0)]);
        assert_eq!(root_capacity_spans([Some(5), None, None, None, None, None], Some(10))
            .unwrap()[5], (1.0, 1.0));
        assert_eq!(root_capacity_spans([None, None, None, None, None, Some(0)], Some(50))
            .unwrap()[5], (1.0, 1.0));
        assert_eq!(root_capacity_spans([None, None, None, None, None, Some(50)], Some(50))
            .unwrap()[5], (0.0, 1.0));
        assert!(root_capacity_spans(values, None).is_none());
        assert!(root_capacity_spans(values, Some(20)).is_none());
        assert!(root_capacity_spans([Some(u64::MAX), Some(1), None, None, None, None],
            Some(u64::MAX)).is_none());
    }

    #[test]
    fn w49_root_capacity_legend_wrap_reserves_all_passive_labels() {
        for text_scale in [1.0, 1.25, 1.5] {
            for width in [180.0, 290.0, 960.0] {
                let sizes = [68.0, 78.0, 102.0, 76.0, 89.0, 164.0].map(|x: f32|
                    egui::vec2((x * text_scale).min(width), 14.0 * text_scale));
                let (positions, height) = root_legend_positions(&sizes, width, 9.0, 4.0);
                let boxes: Vec<_> = positions.into_iter().zip(sizes)
                    .map(|(p, size)| Rect::from_min_size(p, size)).collect();
                assert_eq!(boxes.len(), 6);
                for (i, chip) in boxes.iter().enumerate() {
                    assert!(chip.right() <= width && chip.bottom() <= height);
                    assert!(boxes[..i].iter().all(|old| !old.intersects(*chip)));
                }
                if width == 180.0 { assert!(height > sizes[0].y); }
            }
        }
    }

    #[test]
    fn w52_storage_capacity_legend_keeps_six_category_anchors_across_volumes() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let small = [Some(1), Some(2), Some(3), None, Some(4), Some(0)];
        let huge = [Some(1 << 50), Some(1 << 43), Some(1 << 34),
            Some(1 << 25), None, Some(1 << 54)];
        let titles = usage_labels();
        let path = "/fixture/DistinctVolumeWithUnbrokenName/SteamLibrary";
        for text_scale in [1.0, 1.42, 1.5] {
            for width in [98.0, 280.0, 984.0] {
                let origin = pos2(20.0, 20.0);
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let p = ui.painter();
                    let scale: f32 = 1.0;
                    let inner = width - 2.0 * (8.0 * scale).min(width * 0.12);
                    let dot = (8.0 * scale).min(inner * 0.18);
                    let prefix = dot + (4.0 * scale).min(inner * 0.12);
                    let font = settings_paint::with_text_scale(w::font_semibold(10.0), text_scale);
                    let make = |values| root_legend_items(p, titles.clone(), values, font.clone(),
                        inner, prefix, dot, scale);
                    let tiny = make(small);
                    let large = make(huge);
                    let sizes = tiny.each_ref().map(|item| item.size);
                    let (positions, height) = root_legend_positions(&sizes, inner, 10.0, 4.0);
                    let sizes_large = large.each_ref().map(|item| item.size);
                    assert_eq!(root_legend_positions(&sizes_large, inner, 10.0, 4.0),
                        (positions.clone(), height));
                    for (i, chip) in large.iter().enumerate() {
                        let position = positions[i];
                        let text_origin = position + egui::vec2(prefix, 0.0);
                        let title = Rect::from_min_size(text_origin, chip.title.size());
                        let amount = Rect::from_min_size(text_origin + chip.amount_offset, chip.amount.size());
                        let cell = Rect::from_min_size(position, chip.size);
                        assert!(cell.contains_rect(title) && cell.contains_rect(amount));
                        assert!(!title.intersect(amount).is_positive());
                        assert!(!chip.title.elided && !chip.amount.elided);
                        assert_eq!(chip.title.job.text, titles[i]);
                        assert_eq!(chip.amount.job.text, huge[i].map(usage_bytes)
                            .unwrap_or_else(|| t!("Unknown").to_owned()));
                    }
                    // Same position/reserved height for the next scroll row;
                    // independent data, not cached labels from the old volume.
                    let capacity = |path, inode, values, total| RootCapacity {
                        volume: root_focus_volume(path, inode, Instant::now()),
                        frame: 0, pass: 0, values, total: Some(total),
                    };
                    let small_model = capacity("/fixture/small", 1, small, 16);
                    let huge_model = capacity("/fixture/large", 2, huge, 1 << 55);
                    assert_eq!(
                        paint_root_capacity(p, origin, width, scale, text_scale, path, &small_model, true).0,
                        paint_root_capacity(p, origin, width, scale, text_scale, path, &huge_model, true).0,
                    );
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == path)));
                for i in [1, 3] {
                    let amount = usage_bytes(huge[i].unwrap());
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(text) if text.galley.job.text == amount)));
                }
            }
        }
    }

    #[test]
    fn m24s_storage_fallback_measures_full_mount_and_legend() {
        let ctx = egui::Context::default();
        let path = "/fixture/ArchivesBibliothequeLocaleAvecNomTresLong/SteamLibrary";
        let legend = "Bibliothèque de jeux installés 1.25 GB · Contenido descargable Unknown · Stockage hors de Steam 128 B · Espace disponible sur ce lecteur 12.45 GB";
        for (width, floor) in [(162.0, 82.0), (280.0, 110.0)] {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter();
                let model = StorageFallbackLayout::new(p, width, floor, 18.0, 5.0,
                    8.0, path, legend, FontId::proportional(20.25), FontId::proportional(18.75));
                assert!(model.height > floor);
                assert!(model.title.rows.len() > 1 && model.legend.rows.len() > 1);
                assert_eq!(model.title.job.text, path);
                assert_eq!(model.legend.job.text, legend);
                assert!(!model.title.elided && !model.legend.elided);
                let card = Rect::from_min_size(pos2(40.0, 20.0), egui::vec2(width, model.height));
                let bar = model.bar_rect(card);
                let title = Rect::from_min_size(
                    pos2(bar.left(), bar.top() - model.gap - model.title.size().y.ceil()), model.title.size());
                let legend_box = Rect::from_min_size(pos2(bar.left(), bar.bottom() + model.gap), model.legend.size());
                assert!(card.contains_rect(bar) && card.contains_rect(title) && card.contains_rect(legend_box));
                assert!(title.bottom() < bar.top() && legend_box.top() > bar.bottom());
                model.paint_text(p, card, Color32::WHITE, Color32::GRAY);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            for expected in [path, legend] {
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(glyphs) if glyphs.galley.job.text == expected)));
            }
        }
    }

    #[test]
    fn w52_storage_root_legend_packs_normal_figures_and_wraps_long_translations() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let gib = 1_u64 << 30;
        let values = [Some(147 * gib), Some(2 * gib), Some(24 * gib), Some(33 << 20),
            Some(92 * gib), Some(39 * gib)];
        for (width, text_scale, wide) in [(1008.0, 1.0, true), (190.0, 1.5, false)] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter();
                let labels = if wide {
                    ["\u{6e38}\u{620f}", "DLC", "\u{7740}\u{8272}\u{5668}",
                        "\u{5a92}\u{4f53}", "\u{975e} Steam", "\u{53ef}\u{7528}\u{7a7a}\u{95f4}"]
                } else {
                    ["Biblioth\u{e8}que de jeux install\u{e9}s", "Contenido descargable",
                        "ShadingCacheWithAnUnbrokenLocalizedLabel", "Fichiers multim\u{e9}dias",
                        "Stockage hors de Steam", "Espace disponible sur ce lecteur"]
                }.map(str::to_owned);
                let inner = width - 16.0_f32;
                let prefix = 12.0;
                let font = settings_paint::with_text_scale(w::font_semibold(10.0), text_scale);
                let items = root_legend_items(p, labels.clone(), values, font.clone(),
                    inner, prefix, 8.0, 1.0);
                let sizes = items.each_ref().map(|item| item.size);
                let (positions, height) = root_legend_positions(&sizes, inner, 10.0, 4.0);
                let long_tb = usage_bytes(u64::MAX);
                let long_tb_width = p.layout_no_wrap(long_tb, font, Color32::PLACEHOLDER).size().x;
                let mut cells = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    let position = positions[i];
                    let cell = Rect::from_min_size(position, item.size);
                    let text = position + egui::vec2(prefix, 0.0);
                    let title = Rect::from_min_size(text, item.title.size());
                    let amount = Rect::from_min_size(text + item.amount_offset, item.amount.size());
                    assert!(cells.iter().all(|previous: &Rect| !previous.intersect(cell).is_positive()));
                    assert!(cell.contains_rect(title) && cell.contains_rect(amount));
                    assert!(!title.intersect(amount).is_positive());
                    assert!(cell.right() <= inner && cell.bottom() <= height);
                    assert!(!item.title.elided && !item.amount.elided);
                    assert_eq!(item.title.job.text, labels[i]);
                    assert_eq!(item.amount.job.text, usage_bytes(values[i].unwrap()));
                    if wide {
                        assert_eq!(position.y, 0.0);
                        assert_eq!(item.amount_offset.y, 0.0);
                        assert!(cell.right() - amount.left() < long_tb_width,
                            "each inline value slot must not reserve the largest TB string");
                    }
                    cells.push(cell);
                }
                if wide {
                    assert!(cells[5].right() < inner * 0.78, "leave the trailing strip unoccupied");
                } else {
                    assert!(positions[5].y > 0.0);
                    assert!(items.iter().any(|item| item.title.rows.len() > 1));
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn w52_storage_other_info_uses_only_positive_measured_usage_and_a_stable_slot() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut volume = root_focus_volume("/fixture/storage-other", 1, Instant::now());
        let marker_id = root_other_info_id(&volume);
        volume.receipt += std::time::Duration::from_secs(1);
        assert_eq!(root_other_info_id(&volume), marker_id);
        let replacement = root_focus_volume("/fixture/storage-other", 2, volume.receipt);
        assert_ne!(root_other_info_id(&replacement), marker_id);
        let visit = RootOtherInfoVisit { visit: 7, opened: 9, opener: marker_id };
        assert!(visit.can_restore(7, 9, Some(&volume), &[marker_id]));
        assert!(!visit.can_restore(8, 9, Some(&volume), &[marker_id]));
        assert!(!visit.can_restore(7, 9, Some(&replacement), &[marker_id]));
        assert!(!visit.can_restore(7, 9, Some(&volume), &[]));
        let origin = pos2(20.0, 30.0);
        for (width, text_scale) in [(98.0, 1.5), (280.0, 1.42), (984.0, 1.0)] {
            let mut seen = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter();
                let draw = |other, allowed| {
                    let capacity = RootCapacity {
                        volume: volume.clone(), frame: 0, pass: 0,
                        values: [Some(1), None, Some(1), Some(1), other, Some(3)], total: Some(20),
                    };
                    paint_root_capacity(p, origin, width, 1.0, text_scale, "/fixture/storage-other",
                        &capacity, allowed)
                };
                let known = draw(Some(5), true);
                let pane = Rect::from_min_max(origin, pos2(origin.x + width, origin.y + 180.0));
                let bottom = known.1.and_then(|r| paint_root_other_info(p, pane, r, Some(known.0), 1.0, text_scale));
                seen = Some((known, draw(Some(0), true), draw(None, true), draw(Some(5), false), bottom));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let (known, zero, unknown, elsewhere, bottom) = seen.unwrap();
            let marker = known.1.expect("a positive same-volume measurement exposes real information");
            assert!(marker.height() >= 44.0 && marker.right() <= origin.x + width);
            assert_eq!(zero, (known.0, None));
            assert_eq!(unknown, (known.0, None));
            assert_eq!(elsewhere, (known.0, None));
            assert!(bottom.is_some_and(|y| y > known.0), "wrapped copy contributes scroll extent");
        }
    }

    #[test]
    fn w52_storage_other_tooltip_hover_retires_on_pointer_and_geometry_changes() {
        let ctx = egui::Context::default();
        let volume = root_focus_volume("/fixture/other-hover", 1, Instant::now());
        let owner = RootOtherInfoVisit { visit: 1, opened: 2, opener: root_other_info_id(&volume) };
        let rect = Rect::from_min_size(pos2(20.0, 20.0), egui::vec2(80.0, 44.0));
        let moved = rect.translate(egui::vec2(1.0, 0.0));
        for (time, interest, expected) in [
            (1.0, Some(rect), None), (1.1, Some(rect), None),
            (1.4, Some(rect), Some(rect)), (1.41, Some(moved), None),
            (1.8, None, None), (1.81, Some(rect), None),
        ] {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| {
                result = root_other_hover_ready(ui.ctx(), interest.map(|r| (owner, r, 1.0)));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(result.map(|(r, _)| r), expected);
        }
    }

    #[test]
    fn w49_root_sort_uses_disjoint_stable_control_at_narrow_and_wide_scales() {
        let ctx = egui::Context::default();
        let captions = ["By size on disk", "Smallest first", "By name",
            "Additional words to exercise measured narrow wrapping"];
        let mut result = ctx.run_ui(egui::RawInput::default(), |ui| {
            let at = pos2(2.0, 8.0);
            for text_scale in [1.0, 1.25, 1.5] {
                let font = FontId::proportional(16.0 * text_scale);
                for width in [114.0, 285.0, 1024.0] {
                    let base = RootSortLayout::new(ui.painter(), at, width, 1.42, "Items 9",
                        captions[0], captions.into_iter(), &font);
                    assert!(base.control.is_positive() && base.control.right() <= at.x + width + 0.001);
                    assert!(!base.control.intersects(base.count_rect));
                    assert!(!base.control.contains(base.count_rect.center()));
                    for caption in captions {
                        let next = RootSortLayout::new(ui.painter(), at, width, 1.42, "Items 9",
                            caption, captions.into_iter(), &font);
                        assert_eq!(next.control, base.control);
                        assert!(next.option.size().y <= next.control.height());
                    }
                    assert_eq!(base.separator.is_some(), width == 1024.0);
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut result);
    }

    #[test]
    fn w49_root_sort_retires_new_receipts_and_replaced_mount_without_losing_same_mount_focus() {
        let volume = VolumeKey {
            root: PathBuf::from("/fixture/storage/Steam"), receipt: Instant::now(),
            mount: MountInstance { canonical: PathBuf::from("/fixture/storage/Steam"),
                dev: 1, inode: 1, mount: "/fixture/storage".to_owned() },
        };
        let fresh = VolumeKey { receipt: volume.receipt + std::time::Duration::from_millis(1),
            ..volume.clone() };
        let replacement = VolumeKey { mount: MountInstance { inode: 2, ..volume.mount.clone() },
            ..fresh.clone() };
        assert_eq!(root_sort_row_key(&volume), root_sort_row_key(&fresh));
        assert_ne!(root_sort_row_key(&volume), root_sort_row_key(&replacement));
        assert_ne!(root_sort_option_key(Some(&volume), 0), root_sort_option_key(Some(&fresh), 0));
        assert_ne!(root_sort_option_key(Some(&fresh), 0), root_sort_option_key(Some(&replacement), 0));
        assert_ne!(root_sort_option_key(Some(&fresh), 0), root_sort_option_key(Some(&fresh), 1));
        assert_ne!(root_sort_phase_option_key(Some(&volume), 0, false),
            root_sort_phase_option_key(Some(&volume), 0, true));
        assert_ne!(root_sort_phase_option_key(Some(&volume), 0, true),
            root_sort_phase_option_key(Some(&fresh), 0, true));

        let ctx = egui::Context::default();
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let viewport = ui.ctx();
            let model = RootCapacity {
                volume: volume.clone(), frame: viewport.cumulative_frame_nr(),
                pass: viewport.cumulative_pass_nr(), total: Some(40), values: [Some(3); 6],
            };
            assert!(root_capacity(viewport, &volume).is_none());
            store_root_capacity(viewport, model);
            let actual = root_capacity(viewport, &volume).expect("same volume/frame/pass");
            assert_eq!(actual.values, [Some(3); 6]);
            assert_eq!(actual.total, Some(40));
            assert!(root_capacity(viewport, &fresh).is_none());
            assert!(root_capacity(viewport, &replacement).is_none());
        }));
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(root_capacity(ui.ctx(), &volume).is_none());
        }));
    }

    #[test]
    fn w13_segments_respect_actual_denominator_and_do_not_guess_unknown_space() {
        let v = [Some(10), Some(4), None, Some(1), None, Some(20)];
        let segments = volume_segments(v, 100);
        assert_eq!(segments, vec![
            (0.1, USAGE_COLORS[0]), (0.04, USAGE_COLORS[1]), (0.01, USAGE_COLORS[3]),
            (0.65, Color32::TRANSPARENT), (0.2, USAGE_COLORS[5]),
        ]);
        // Unknown and measured zero free never obtain a coloured segment.
        for free in [None, Some(0)] {
            assert_eq!(volume_segments([Some(10), None, None, None, None, free], 100),
                vec![(0.1, USAGE_COLORS[0])]);
        }
        assert_eq!(volume_segments([Some(10), None, None, None, None, Some(90)], 100),
            vec![(0.1, USAGE_COLORS[0]), (0.9, USAGE_COLORS[5])]);
        assert!(volume_segments(v, 20).is_empty());
        assert!(volume_segments(v, 0).is_empty());
    }

    #[test]
    fn w11_volume_receipt_binds_all_six_observations_to_the_selected_root() {
        let root = PathBuf::from("/fixture/library/a");
        let mut entry = StorageEntry {
            path: root.clone(),
            free_bytes: Some(50),
            summary: Default::default(),
            breakdown: local::storage_breakdown::LibraryStorageBreakdown {
                library: root.clone(), games_bytes: 10, soundtracks_bytes: 2, shader_cache_bytes: 3,
                dlc_bytes: None,
                compat_prefixes_bytes: 4, workshop_bytes: 1, free_space_bytes: Some(50),
            },
            per_game: Default::default(), cached_copies: vec![], orphaned: Default::default(),
            mount_summary: Default::default(),
            verified_removable_mount: None,
        };
        entry.mount_summary.total_bytes = 90;
        let receipt = Instant::now();
        let selection = ReadOnlyLibrarySelection::from_visible_row(receipt, &root);
        let render = |snapshot: VolumeSnapshot<'_>| observed_detail(&selection, snapshot, |_| "fixture".into())
            .map(|(view, usage)| (view.library, usage.observed));
        let mut wrong = entry.clone();
        wrong.path = PathBuf::from("/fixture/library/wrong");
        let entries = [wrong, entry.clone()];
        assert_eq!(render(VolumeSnapshot::Ready { receipt, entries: &entries }),
            Ok((root.display().to_string(), [Some(10), Some(3), Some(4), Some(1), Some(22), Some(50)])));
        assert_eq!(render(VolumeSnapshot::Scanning), Err(VolumeIssue::Scanning));
        assert_eq!(render(VolumeSnapshot::Ready { receipt: receipt + Duration::from_secs(1), entries: &entries }),
            Err(VolumeIssue::Expired));
        let duplicate = [entry.clone(), entry.clone()];
        assert_eq!(render(VolumeSnapshot::Ready { receipt, entries: &duplicate }), Err(VolumeIssue::Duplicate));
        let mut fallback = entry;
        fallback.mount_summary.total_bytes = fallback.breakdown.total_accounted_bytes();
        assert_eq!(VolumeUsage::from_entry(&fallback, 0).observed[4], None);
        fallback.breakdown.free_space_bytes = None; // host free fallback must not act as evidence
        assert_eq!(VolumeUsage::from_entry(&fallback, 0).observed, [None; 6]);
        fallback.cached_copies.push(CachedCopy {
            app_id: 42, name: "Former copy".into(), base_bytes: 900,
            install_dir: root.join("steamapps/common/fixture"),
        });
        assert_eq!(render(VolumeSnapshot::Ready { receipt, entries: std::slice::from_ref(&fallback) }),
            Err(VolumeIssue::Unavailable));
        fallback.breakdown.free_space_bytes = Some(0);
        fallback.breakdown.library = PathBuf::from("/fixture/former-address");
        assert_eq!(render(VolumeSnapshot::Ready { receipt, entries: std::slice::from_ref(&fallback) }),
            Err(VolumeIssue::Unavailable));
        fallback.breakdown.library = root.clone();
        let recovered = observed_detail(&selection, VolumeSnapshot::Ready {
            receipt, entries: std::slice::from_ref(&fallback),
        }, |_| "fixture".into()).unwrap();
        assert_eq!(recovered.1.observed[5], Some(0));
        assert_eq!(recovered.0.games.len(), 1);
    }

    #[test]
    fn w41_copy_review_never_matches_another_volume_with_same_root_or_app() {
        let receipt = Instant::now();
        let root = PathBuf::from("/fixture/shared-name");
        let key = VolumeKey {
            root: root.clone(),
            mount: MountInstance { canonical: root.clone(), dev: 1, inode: 2, mount: "first".into() },
            receipt,
        };
        let selection = ReadOnlyLibrarySelection::from_volume(&key);
        let copy = StorageCopyRow { volume: selection.clone(), app_id: 42,
            install_dir: root.join("steamapps/common/fixture") };
        assert!(copy_matches_volume(&copy, &selection));
        let mut next = key.clone();
        next.receipt += Duration::from_secs(1);
        assert!(copy_matches_volume(&copy, &ReadOnlyLibrarySelection::from_volume(&next)));
        // Same path and app, but a new mount or inode must not inherit the ticket.
        next.mount.inode = 3;
        assert!(!copy_matches_volume(&copy, &ReadOnlyLibrarySelection::from_volume(&next)));
        next.mount = key.mount.clone();
        next.mount.mount = "replacement".into();
        assert!(!copy_matches_volume(&copy, &ReadOnlyLibrarySelection::from_volume(&next)));
        assert!(!copy_matches_volume(&copy, &ReadOnlyLibrarySelection::from_visible_row(receipt, &root)));
        // A late older receipt cannot adopt a newer review even on the same mount.
        next.mount = key.mount.clone();
        let newer = StorageCopyRow { volume: ReadOnlyLibrarySelection::from_volume(&next), ..copy };
        assert!(!copy_matches_volume(&newer, &selection));
    }

    #[test]
    fn wave32_detail_rejects_ambiguous_parent_segments_even_with_matching_receipt() {
        let receipt = Instant::now();
        let mut rows = fixture();
        rows[0].path = PathBuf::from("card/../other");
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&rows[0]));
        assert_eq!(selected.resolve(Some(receipt), &rows, root), Err(Unavailable::RootMissing));
    }

    #[test]
    fn m5_storage_details_no_special_case_needed_for_one_real_library() {
        let receipt = Instant::now();
        let [internal, _] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&internal));
        assert_eq!(
            selected.resolve(Some(receipt), std::slice::from_ref(&internal), root),
            Ok(&internal)
        );
    }


    #[test]
    fn accounted_secondary_root_paints_only_its_own_copies_without_copy_actions() {
        use super::super::Row;
        let ctx = egui::Context::default();
        let receipt = Instant::now();
        let mut other = w37_observed_entry("/fixture/a/Games", 40, 17);
        let mut secondary = w37_observed_entry("/fixture/b/Games", 40, 23);
        other.cached_copies[0].name = "Former tab".to_owned();
        secondary.cached_copies[0].name = "Current tab".to_owned();
        secondary.free_bytes = None;
        secondary.breakdown.free_space_bytes = None;
        secondary.breakdown.games_bytes = 50;
        let entries = [other, secondary];
        let key = root_focus_volume("/fixture/b/Games", 2, receipt);
        let selection = ReadOnlyLibrarySelection::from_volume(&key);
        let usage = VolumeStorageUsage {
            capacity: local::storage_breakdown::VolumeCapacity::measured(100, 40),
            categories: Some(Default::default()),
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            for complete in [true, false] {
                let mut rows = Vec::new();
                assert!(append_observed_rows(&mut rows, ctx, &selection,
                    VolumeSnapshot::Accounted { receipt, entries: &entries, usage, app_usage_complete: complete, runtimes: &[] },
                    |_| panic!("secondary root never mints a copy action")));
                assert_eq!(root_capacity(ctx, &key).unwrap().values[5], Some(40));
                assert_eq!(rows.iter().any(|row| matches!(row, Row::Info { label, .. }
                    if label == "Current tab")), complete);
                assert!(!rows.iter().any(|row| matches!(row, Row::Info { label, .. }
                    if label == "Former tab")));
                assert_eq!(rows.iter().any(|row| matches!(row, Row::Info { label, value }
                    if label == t!("Installed games") && value == t!("Unknown"))), !complete);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    fn w37_observed_entry(path: &str, free: u64, app: u32) -> StorageEntry {
        let path = PathBuf::from(path);
        StorageEntry {
            path: path.clone(),
            free_bytes: Some(free),
            summary: Default::default(),
            breakdown: local::storage_breakdown::LibraryStorageBreakdown {
                library: path.clone(),
                free_space_bytes: Some(free),
                ..Default::default()
            },
            per_game: Default::default(),
            cached_copies: if app == 0 { vec![] } else { vec![CachedCopy {
                app_id: app,
                name: format!("Fixture application {app}"),
                base_bytes: 13,
                install_dir: path.join(format!("steamapps/common/{app}")),
            }] },
            orphaned: Default::default(),
            mount_summary: Default::default(),
            verified_removable_mount: None,
        }
    }

    #[test]
    fn w48_storage_copy_card_uses_only_same_receipt_root_and_real_recorded_fields() {
        let receipt = Instant::now();
        let mut chosen = w37_observed_entry("/fixture/drive-a", 0, 42);
        let other = w37_observed_entry("/fixture/drive-b", 500, 42);
        let key = VolumeKey { root: chosen.path.clone(), receipt, mount: MountInstance {
            canonical: chosen.path.clone(), dev: 1, inode: 2, mount: "fixture-a".into(),
        }};
        let copy = StorageCopyRow { volume: ReadOnlyLibrarySelection::from_volume(&key),
            app_id: 42, install_dir: chosen.cached_copies[0].install_dir.clone() };
        assert!(storage_copy_card(&other,&copy,None).is_none());
        let bare = storage_copy_card(&chosen,&copy,None).unwrap();
        assert_eq!(bare.title, chosen.cached_copies[0].name);
        assert!(bare.facts.is_empty());
        assert_eq!(bare.total, format!("≥ {}", ui::bytes(13)));
        chosen.per_game.insert(42, local::storage_breakdown::PerGameStorageBreakdown {
            app_id: 42, shader_cache_bytes: 2048, compatdata_bytes: 0, workshop_bytes: 1024,
        });
        let card = storage_copy_card(&chosen,&copy,Some(1_582_934_400)).unwrap();
        assert_eq!(card.copy,copy);
        assert_eq!(card.total, ui::bytes(3085));
        assert_eq!(card.facts, vec![StorageFact::Shader(ui::bytes(2048)),
            StorageFact::Workshop(ui::bytes(1024)), StorageFact::Played(ui::date(1_582_934_400))]);
        let label = storage_facts_label(&card.facts);
        assert!(label.contains(&ui::bytes(2048)) && label.contains(&ui::bytes(1024)));
        assert!(label.contains(&ui::date(1_582_934_400)));
        assert!(!label.contains(t!("Compatdata")));
        let mut ambiguous = chosen.cached_copies[0].clone();
        ambiguous.install_dir = chosen.path.join("steamapps/common/other");
        chosen.cached_copies.push(ambiguous);
        assert!(storage_copy_card(&chosen,&copy,None).is_none());
        chosen.cached_copies.pop();
        chosen.breakdown.free_space_bytes = None;
        assert!(storage_copy_card(&chosen,&copy,None).is_none());
    }

    #[test]
    fn w52_storage_fact_groups_wrap_without_entering_title_or_total() {
        let ctx = egui::Context::default();
        let facts = [
            StorageFact::Shader("253.8 MB".into()), StorageFact::Compat("521.7 MB".into()),
            StorageFact::Workshop("4.01 GB".into()), StorageFact::Played("2026-12-06".into()),
        ];
        let label = storage_facts_label(&facts);
        for fact in &facts {
            assert!(label.contains(fact.parts().0) && label.contains(fact.parts().1));
        }
        for scale in [1.0, 1.25, 1.5] {
            for width in [240.0, 320.0, 1007.0] {
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let layout = StorageCopyLayout::new(ui.painter(), width, scale, "Fixture", &facts,
                        "99.1 GB", FontId::proportional(16.0 * scale), FontId::proportional(12.0 * scale));
                    let row = Rect::from_min_size(pos2(4.3, 5.7), egui::vec2(width, layout.height));
                    let (title, meta, total) = layout.text_rects(row);
                    let meta = meta.unwrap();
                    let line = layout.details.as_ref().unwrap();
                    assert_eq!(line.items.len(), facts.len());
                    assert!(meta.top() > title.bottom() && !meta.intersect(total).is_positive());
                    assert!(row.expand(0.01).contains_rect(meta));
                    let mut boxes: Vec<Rect> = Vec::new();
                    for (item, fact) in line.items.iter().zip(&facts) {
                        assert_eq!(&item.fact, fact);
                        assert_eq!(item.text.job.text, fact.parts().1);
                        assert_eq!((item.icon, item.indent), (16.0 * scale, 20.0 * scale));
                        let rect = Rect::from_min_size(meta.min + item.origin, egui::vec2(
                            item.indent + item.text.size().x, item.icon.max(item.text.size().y)));
                        assert!(meta.expand(0.01).contains_rect(rect));
                        assert!(!boxes.iter().any(|b| b.intersect(rect).is_positive()));
                        boxes.push(rect);
                    }
                    if width <= 320.0 { assert!(boxes[3].top() > boxes[0].top()); }
                    if width == 1007.0 && scale == 1.0 { assert_eq!(boxes[3].top(), boxes[0].top()); }
                    layout.paint_text(ui.painter(), row, false);
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                for value in ["Fixture", "99.1 GB"].into_iter().chain(facts.iter().map(|fact| fact.parts().1)) {
                    assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(text) if text.galley.job.text == value)),
                        "the headless frame must paint {value}");
                }
            }
        }
    }

    #[test]
    fn w52_storage_star_requires_known_preference_even_for_internal_drive() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for preferred in [false, true] {
            for read_only in [false, true] {
                for kind in [StorageKind::InternalStorage, StorageKind::MicroSd, StorageKind::ExternalUsb] {
                    let tab = VolumeTab { key: root_focus_volume("/fixture", 1, Instant::now()),
                        title: "Fixture".into(), capacity: "8 GB".into(), preferred, read_only, kind };
                    assert_eq!(tab.accessible_label().contains(t!("Default install drive")), preferred);
                    assert_eq!(tab.accessible_label().contains(t!("Read-only")), read_only);
                    assert_eq!(tab.subtitle().contains(t!("Read-only")), read_only);
                    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                        tab.paint_device(ui.painter(), pos2(30., 30.), 1., Color32::WHITE);
                        tab.paint_preference(ui.painter(), Rect::from_min_max(pos2(50.,20.), pos2(100.,40.)), 1.);
                    });
                    textures.finish(&mut output);
                    let stars = output.shapes.iter().filter(|s| matches!(&s.shape,
                        egui::Shape::Path(path) if path.fill == Color32::from_rgb(255, 204, 51))).count();
                    assert_eq!(stars, if preferred { 5 } else { 0 });
                }
            }
        }
    }

    #[test]
    fn w52_storage_list_precision_keeps_small_units_and_overflow_witnesses() {
        let mb = 1024_u128 * 1024;
        assert_eq!(list_amount(3085), ui::bytes(3085));
        assert_eq!(list_amount(mb * 510 + mb * 9 / 100), format!("510.09 {}", t!("MB")));
        assert_eq!(list_amount(mb * 374 + mb * 4 / 10), format!("374.4 {}", t!("MB")));
        assert_eq!(list_amount(mb * 2048), format!("2 {}", t!("GB")));
        assert_eq!(list_amount(u128::MAX), storage_top_apps::recorded_bytes_label(u128::MAX));
    }

    #[test]
    fn m34d_ranked_media_amount_promotes_with_legend_but_keeps_local_tenths_and_exact_ranks() {
        use StorageMediaAction::{Recordings, Screenshots};
        let mib = 1_u64 << 20;
        let row = |kind, count, bytes| storage_media_row(kind, &[(kind, count, bytes)], true, "");
        for kind in [Screenshots, Recordings] {
            let high = row(kind, 1, mib - 40);
            let low = row(kind, 2, mib - 102);
            assert_eq!(high.value(), format!("1 · {} {}", ui::decimal_one(1.0), t!("MB")));
            assert_eq!(list_amount(u128::from(mib-40)), format!("1 {}", t!("MB")));
            assert_eq!(usage_bytes(mib-40), format!("1.00 {}", t!("MB")));
            assert_eq!(low.value(), format!("2 · {} {}", ui::decimal_one(1023.9), t!("KB")));
            assert_eq!(high.value(), row(kind, 1, mib-39).value());
            assert!(high.rank_bytes() < row(kind, 1, mib-39).rank_bytes());
            let zero = row(kind, 0, 0);
            assert_eq!(zero.value(), format!("0 · {}", ui::bytes(0)));
            assert_eq!(zero.rank_bytes(), Some(0));
            for disabled in [storage_media_row(kind, &[], false, "unavailable"),
                storage_media_row(kind, &[(kind, 1, 1), (kind, 1, 1)], true, "failed")] {
                assert!(!disabled.enabled && disabled.rank_bytes().is_none());
                assert!(["unavailable","failed"].contains(&disabled.value().as_str()));
            }
        }
    }

    #[test]
    fn w52_storage_surfaces_share_units_at_rounding_boundaries_without_rounding_the_rail() {
        for (factor, lower, higher) in [
            (1_u64 << 10, t!("KB"), t!("MB")),
            (1_u64 << 20, t!("MB"), t!("GB")),
            (1_u64 << 30, t!("GB"), t!("TB")),
        ] {
            let total = factor * 1024;
            let free = total - factor / 25;
            assert_eq!(usage_bytes(free), format!("1.00 {higher}"));
            assert_eq!(list_amount(u128::from(free)), format!("1 {higher}"));
            assert_eq!(storage_top_apps::recorded_bytes_label(u128::from(free)), format!("1.0 {higher}"));
            let caption = capacity_caption(free, Some(total));
            assert_eq!(caption.matches(higher).count(), 2);
            assert!(!caption.contains(lower));
            let below = total - factor / 10;
            assert!(usage_bytes(below).ends_with(lower));
            assert!(list_amount(u128::from(below)).ends_with(lower));
            let spans = root_capacity_spans([None, None, None, None, None, Some(free)], Some(total))
                .expect("measured free uses the actual denominator");
            assert!(spans[5].0 > 0.0);
            assert_eq!(spans[5].1, 1.0);
        }
        assert_eq!(capacity_amount(0), ui::bytes(0));
        assert_eq!(usage_bytes(u64::MAX), format!("16777216.00 {}", t!("TB")));
    }

    #[test]
    fn w52_storage_list_columns_and_last_wrapped_copy_reveal_use_the_same_bounds() {
        use crate::bigpicture::focus::Scroller;
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [0.85, 1.0, 1.15, 1.25, 1.30, 1.42, 1.5] {
                let facts = [StorageFact::Shader("510.09 MB".into()), StorageFact::Played("2026-11-29".into())];
                let layout = |name: &str| StorageCopyLayout::new(ui.painter(), 1007.0 * scale, scale,
                    name, &facts, "43.65 GB", FontId::proportional(16.0 * scale), FontId::proportional(12.0 * scale));
                let first = layout("Fixture");
                let row = Rect::from_min_size(Pos2::ZERO, egui::vec2(1007.0 * scale, first.height));
                let (name, details, amount) = first.text_rects(row);
                let art = first.art_rect(row);
                assert!((art.left() - 8.0 * scale).abs() < 0.01);
                assert!((art.width() - 98.0 * scale).abs() < 0.01);
                assert!((name.left() - 122.0 * scale).abs() < 0.01);
                assert_eq!(details.unwrap().left(), name.left());
                assert!((row.right() - amount.right() - 16.0 * scale).abs() < 0.01);
                let last = layout(&"Long title ".repeat(30));
                assert!(last.height > first.height);
                let top = (first.height + 6.0 * scale) * 108.0;
                let bottom = top + last.height;
                let view = (412.0 * scale).floor();
                let mut scroll = Scroller::default();
                scroll.reveal(top, bottom, view, 20.0 * scale);
                scroll.clamp(bottom, view);
                let shown = Rect::from_min_max(pos2(0., top - scroll.target), pos2(row.right(), bottom - scroll.target));
                let clip = Rect::from_min_size(Pos2::ZERO, egui::vec2(row.width(), view));
                assert!(clip.contains_rect(shown));
                let (title, meta, total) = last.text_rects(shown);
                assert!(clip.contains_rect(title) && clip.contains_rect(meta.unwrap()) && clip.contains_rect(total));
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w52_storage_oversize_title_keeps_a_whole_action_and_scrollable_exact_readout() {
        use crate::bigpicture::focus::Scroller;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let name = "Localized synthetic title 長標題 UnbrokenFixtureWord123 ".repeat(100);
        let facts = [StorageFact::Shader("510.09 MB".into()), StorageFact::Workshop("41.6 GB".into())];
        let amount = "184.39 GB";
        for (scale, width, view) in [(1.0, 340.0, 300.0), (1.42, 290.0, 210.0), (1.5, 240.0, 115.0)] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter();
                let label = FontId::proportional(16.0 * scale);
                let value = FontId::proportional(12.0 * scale);
                let unbounded = StorageCopyLayout::new(p, width, scale, &name, &facts, amount,
                    label.clone(), value.clone());
                assert!(unbounded.height > view * 2.0, "fixture must reproduce an impossible whole row");
                let (card, readout) = StorageCopyLayout::for_viewport(p, width, scale, &name, &facts, amount,
                    label.clone(), value.clone(), view);
                let readout = readout.expect("oversize rows supply the complete passive text");
                assert!(card.height >= paint::MIN_HIT_TARGET_PX && card.height <= view);
                assert!(card.title.elided && card.title.rows.len() <= 2);
                assert_eq!(readout.title.job.text, name);
                assert!(!readout.title.elided);
                assert_eq!(readout.total.job.text, amount);
                assert_eq!(readout.details.as_ref().unwrap().items.len(), facts.len());
                assert_eq!(readout.art_size, egui::Vec2::ZERO);

                let gap = 6.0 * scale;
                let top = 1600.0;
                let bottom = top + card.height;
                let reader_start = bottom + gap;
                let end = reader_start + readout.height;
                let mut scroll = Scroller::default();
                let origin = pos2(23.0, 45.0);
                let clip = Rect::from_min_size(origin, egui::vec2(width, view));
                scroll.reveal(top, bottom, view, 20.0 * scale);
                scroll.clamp(end, view);
                let action = Rect::from_min_size(origin + egui::vec2(0.0, top - scroll.target),
                    egui::vec2(width, card.height));
                assert!(clip.contains_rect(action));
                let (preview, _, total) = card.text_rects(action);
                assert!(action.contains_rect(preview) && action.contains_rect(total));

                // Reaching the end includes all of the stand-alone storage
                // metadata; the reader cannot stand in for the action row.
                scroll.target = end;
                scroll.clamp(end, view);
                let reader = Rect::from_min_size(origin + egui::vec2(0.0, reader_start - scroll.target),
                    egui::vec2(width, readout.height));
                let (full_title, full_facts, full_amount) = readout.text_rects(reader);
                assert!(full_title.top() < clip.top() && clip.contains_rect(full_facts.unwrap()));
                // Continuous scrolling can also expose the last line of the
                // full title, independently of the page's last metadata.
                let last_title = Rect::from_min_size(pos2(full_title.left(),
                    full_title.bottom() - label.size), egui::vec2(full_title.width(), label.size));
                assert!(reader.contains_rect(last_title));
                let last_start = last_title.top() - origin.y + scroll.target;
                let mut read_scroll = Scroller::default();
                read_scroll.reveal(last_start, last_start + last_title.height(), view, 8.0);
                read_scroll.clamp(end, view);
                let last_visible = last_title.translate(egui::vec2(0.0, scroll.target - read_scroll.target));
                assert!(clip.contains_rect(last_visible));
                let (_, adjacent) = StorageCopyLayout::for_viewport(p, width, scale, "Ordinary title",
                    &[], amount, label.clone(), value, view);
                assert!(adjacent.is_none(), "ordinary rows retain their existing layout");
                assert!(clip.contains_rect(full_amount));
                readout.paint_text(&p.with_clip_rect(clip), reader, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == name && !text.galley.elided)));
        }
    }

    #[test]
    fn m56i_storage_tail_repaints_measured_zero_and_overflow_without_stale_ink() {
        use crate::bigpicture::focus::Scroller;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.set_pixels_per_point(1.42);
        let title = "Synthetic unbroken local title StorageInventoryFixture123 ".repeat(48);
        let facts = [StorageFact::Shader("512 B".into()), StorageFact::Workshop("8 MB".into())];
        let zero = list_amount(0);
        let exact_limit = list_amount(u128::from(u64::MAX));
        let overflow = list_amount(u128::from(u64::MAX) + 1);
        assert_eq!(zero, ui::bytes(0));
        assert!(!exact_limit.starts_with('\u{2265}'));
        assert!(overflow.starts_with("\u{2265} "));
        assert_ne!(zero, overflow);

        let scale = 1.5;
        let origin = pos2(18.0, 31.0);
        let view = 92.0;
        let width = 210.0;
        let clip = Rect::from_min_size(origin, egui::vec2(width, view));
        let mut scroll = Scroller::default();
        let mut old_amount = None;
        for amount in [&zero, &overflow, &zero] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(300.0, 190.0))),
                ..Default::default()
            }, |ui| {
                let painter = ui.painter();
                let (card, reader) = StorageCopyLayout::for_viewport(
                    painter, width, scale, &title, &facts, amount,
                    FontId::proportional(16.0 * scale), FontId::proportional(12.0 * scale), view,
                );
                let reader = reader.expect("long title needs a full, passive readout");
                assert_eq!(reader.title.job.text, title);
                assert!(!reader.title.elided && !reader.total.elided);
                assert_eq!(reader.total.job.text, *amount);
                let start = 790.0;
                let reader_start = start + card.height + 6.0 * scale;
                let end = reader_start + reader.height;
                let margin = 9.0;
                scroll.reveal(start, start + card.height, view, margin);
                scroll.clamp(end, view);
                let action = Rect::from_min_size(
                    origin + egui::vec2(0.0, start - scroll.target),
                    egui::vec2(width, card.height),
                );
                assert!(clip.contains_rect(action));
                assert!(action.height() >= paint::MIN_HIT_TARGET_PX);

                scroll.target = end;
                scroll.clamp(end, view);
                let reader_rect = Rect::from_min_size(
                    origin + egui::vec2(0.0, reader_start - scroll.target),
                    egui::vec2(width, reader.height),
                );
                let (name, meta, total) = reader.text_rects(reader_rect);
                assert!(name.top() < clip.top(), "fixture must scroll");
                assert!(meta.unwrap().bottom() < total.top());
                assert!(clip.contains_rect(total));
                let ink = reader.total.mesh_bounds.translate(total.min.to_vec2());
                assert!(ink.is_positive() && clip.contains_rect(ink));
                reader.paint_text(&painter.with_clip_rect(clip), reader_rect, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let amounts = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if &text.galley.job.text == amount
                    || old_amount.is_some_and(|old| &text.galley.job.text == old) => Some(text),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(amounts.len(), 1, "only the latest amount may be drawn");
            assert_eq!(amounts[0].galley.job.text, *amount);
            old_amount = Some(amount);
        }
    }


    #[test]
    fn w48_storage_copy_layout_keeps_cover_title_details_and_total_disjoint() {
        let ctx = egui::Context::default();
        let title = "A synthetic storage title with many words ".repeat(10);
        let details = "Shader cache 2 GiB · Workshop 1 GiB · Date 20 March 2026";
        for scale in [1.0,1.25,1.5] {
            for width in [984.0,320.0] {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let layout = StorageCopyLayout::new(ui.painter(),width,scale,&title,
                        &[StorageFact::Status(details.into())],"184.39 GiB",FontId::proportional(16.0*scale),FontId::proportional(12.0*scale));
                    let row = Rect::from_min_size(pos2(0.0,0.0),egui::vec2(width,layout.height));
                    let art = layout.art_rect(row);
                    let (name, meta, total) = layout.text_rects(row);
                    let meta = meta.unwrap();
                    assert!(row.contains_rect(art) && row.contains_rect(name) && row.contains_rect(meta)
                        && row.contains_rect(total));
                    assert!(art.right() < name.left() && name.bottom() < meta.top());
                    assert!(!name.intersect(total).is_positive() && !meta.intersect(total).is_positive());
                    assert!((total.right()-(row.right()-layout.pad)).abs()<0.01);
                    assert!(!layout.title.elided && !layout.details.as_ref().unwrap().items[0].text.elided);
                    layout.paint_text(ui.painter(), row, false);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!(out.shapes.iter().any(|s| matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text == "184.39 GiB")));
            }
        }
    }

    #[test]
    fn w52_storage_amount_publishes_only_actual_clipped_nonempty_paint() {
        let ctx = egui::Context::default();
        for scale in [1.0, 1.42, 1.5] {
            for width in [984.0, 240.0] {
                for amount in ["184.39 GiB", ""] {
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1100.0, 900.0))),
                        ..Default::default()
                    }, |ui| {
                        assert!(crate::shell::painted_storage_capacity_rects(ui.ctx()).is_empty());
                        let layout = StorageCopyLayout::new(ui.painter(), width, scale, "Fixture", &[],
                            amount, FontId::proportional(16.0 * scale), FontId::proportional(12.0 * scale));
                        let row = Rect::from_min_size(pos2(20.0, 50.0), egui::vec2(width, layout.height));
                        let (_, _, total) = layout.text_rects(row);
                        let ink = layout.total.mesh_bounds.translate(total.min.to_vec2());
                        let hidden = ui.painter().with_clip_rect(Rect::from_min_max(
                            row.min, pos2(row.right(), row.top() + 0.1)));
                        layout.paint_text(&hidden, row, false);
                        assert!(crate::shell::painted_storage_capacity_rects(ui.ctx()).is_empty());
                        if !amount.is_empty() {
                            let clip = Rect::from_min_max(pos2(ink.center().x, row.top()), row.max);
                            let partial = ui.painter().with_clip_rect(clip);
                            layout.paint_text(&partial, row, true);
                            let expected = ink.intersect(partial.clip_rect()).intersect(row)
                                .intersect(ui.ctx().content_rect());
                            assert!(expected.is_positive() && expected.width() < ink.width());
                            assert_eq!(crate::shell::painted_storage_capacity_rects(ui.ctx()), vec![expected]);
                        } else {
                            layout.paint_text(ui.painter(), row, false);
                            assert!(crate::shell::painted_storage_capacity_rects(ui.ctx()).is_empty());
                        }
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                }
            }
        }
    }

    #[test]
    fn w50_storage_copy_unbroken_titles_and_paths_keep_all_ink_inside_measured_row() {
        let ctx = egui::Context::default();
        // An unbroken Latin mount component combined with CJK text exercises
        // both missing ordinary separators and full Unicode glyph wrapping.
        let title = format!("{}{}", "合成长名".repeat(18), "NoWordBoundary".repeat(24));
        let path = format!("/fixture/{}{}", "相同名称".repeat(18), "LongPathSegment".repeat(24));
        let amount = "184.39 GiB";
        for scale in [1.0, 1.5] {
            for width in [240.0, 320.0, 984.0] {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let layout = StorageCopyLayout::new(ui.painter(), width, scale, &title, &[StorageFact::Status(path.clone())],
                        amount, FontId::proportional(16.0*scale), FontId::proportional(12.0*scale));
                    let row = Rect::from_min_size(pos2(0.0,0.0),egui::vec2(width,layout.height));
                    let (name, meta, total) = layout.text_rects(row);
                    let meta=meta.unwrap();
                    assert!(row.contains_rect(name) && row.contains_rect(meta) && row.contains_rect(total));
                    assert!(!name.intersect(total).is_positive() && !meta.intersect(total).is_positive());
                    assert!(layout.art_rect(row).right() < name.left() && name.bottom() < meta.top());
                    assert!(!layout.title.elided && !layout.details.as_ref().unwrap().items[0].text.elided);
                    assert_eq!(layout.title.job.text, title);
                    assert_eq!(layout.details.as_ref().unwrap().items[0].text.job.text, path);
                    layout.paint_text(ui.painter(), row, true);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!(out.shapes.iter().any(|s| matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text == amount)));
            }
        }
    }

    #[test]
    fn w37_h54_selected_volume_never_borrows_late_capacity_or_copy() {
        let old = Instant::now();
        let receipt = old + Duration::from_millis(1);
        let a = w37_observed_entry("/fixture/card-a", 40, 17);
        let b = w37_observed_entry("/fixture/card-b", 0, 23);
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, &b.path);
        let old_app = StorageCopyRow {
            volume: ReadOnlyLibrarySelection::from_visible_row(old, &a.path),
            app_id: 23, // deliberately the same app ID and path as card B's copy
            install_dir: b.cached_copies[0].install_dir.clone(),
        };
        let mut current = old_app.clone();
        current.volume = selected.clone();
        let entries = [a, b.clone()];
        let fresh = observed_volume(&selected, VolumeSnapshot::Ready { receipt, entries: &entries }).unwrap();
        assert!(observed_detail_copy(&selected, fresh, &current));
        assert!(!observed_detail_copy(&selected, fresh, &old_app));
        current.volume = ReadOnlyLibrarySelection::from_visible_row(old, &b.path);
        assert!(!observed_detail_copy(&selected, fresh, &current));
        let (view, sizes) = volume_detail(fresh, VolumeSnapshot::Ready { receipt, entries: &entries }, Default::default(), |_| String::new());
        assert_eq!(sizes.observed[5], Some(0)); // full drive, not unknown
        assert_eq!(view.games.iter().map(|g| g.app_id).collect::<Vec<_>>(), [23]);

        assert!(matches!(
            observed_volume(&selected, VolumeSnapshot::Ready { receipt: old, entries: &entries }),
            Err(VolumeIssue::Expired),
        ));
        assert!(matches!(
            observed_volume(&selected, VolumeSnapshot::Scanning), Err(VolumeIssue::Scanning),
        ));
        assert!(matches!(
            observed_volume(&selected, VolumeSnapshot::Ready { receipt, entries: &entries[..1] }),
            Err(VolumeIssue::RootMissing),
        ));
        let mut unverified = b;
        unverified.breakdown.library = entries[0].path.clone();
        let mut rows = Vec::new();
        assert!(!append_observed_rows(
            &mut rows, &egui::Context::default(), &selected,
            VolumeSnapshot::Ready { receipt, entries: std::slice::from_ref(&unverified) },
            |_| panic!("unverified volume cannot create a copy action"),
        ));
        assert!(matches!(rows.as_slice(), [super::super::Row::Info { .. }]));
    }

    #[test]
    fn w52_recent_order_same_preference_in_first_ready_retained_and_focus_by_copy() {
        use super::super::{Act, Row};
        use storage_top_apps::{PlayedDates, RootOrder};
        let ctx = egui::Context::default();
        let receipt = Instant::now();
        let mut entry = w37_observed_entry("/fixture/recent/Games", 40, 7);
        entry.mount_summary.total_bytes = 100;
        entry.mount_summary.available_bytes = 40;
        for (app_id, base_bytes) in [(2, 90), (5, 15)] {
            entry.cached_copies.push(CachedCopy { app_id, name: format!("Fixture {app_id}"),
                base_bytes, install_dir: entry.path.join(format!("steamapps/common/{app_id}")) });
        }
        let key = root_focus_volume("/fixture/recent/Games", 4, receipt);
        let selected = ReadOnlyLibrarySelection::from_volume(&key);
        let snapshot = || VolumeSnapshot::Ready { receipt, entries: std::slice::from_ref(&entry) };
        let copy_act = |copy: &StorageCopyRow| Act::InspectStorageCopy(copy.clone());
        let dates = PlayedDates::from([(5, 300), (7, 200)]);
        let preference = sort_id(&key.root).with(("root-order", Some(&key.mount)));
        let tabs = || Row::StorageTabs { tabs: vec![VolumeTab { key: key.clone(),
            kind: StorageKind::InternalStorage, title: "Fixture".into(),
            preferred: true, read_only: false, capacity: "Known".into() }], selected: key.clone() };
        let app_ids = |rows: &[Row]| rows.iter().filter_map(|row| match row {
            Row::Button { act: Act::InspectStorageCopy(copy), .. } => Some(copy.app_id),
            _ => None,
        }).collect::<Vec<_>>();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let mut rows = vec![tabs()];
            assert!(append_measured_rows(&mut rows, ctx, &selected, snapshot(), &[],
                copy_act, Default::default(), &dates));
            assert_eq!(app_ids(&rows), [2, 5, 7]);
            let focus = rows.iter().find_map(|r| match r {
                Row::Button { act: Act::InspectStorageCopy(copy), .. } if copy.app_id == 2 => Some(copy.row_id()),
                _ => None,
            }).expect("current physical copy");
            let before = StorageRootFocusRows::from_rows(&rows);
            ctx.data_mut(|d| d.insert_temp(preference, RootOrder::LastPlayed));
            rows = vec![tabs()];
            let first = append_first_observed_rows(&mut rows, ctx, &key, &entry, true,
                Default::default(), &dates);
            assert_eq!(first.iter().map(|card| card.app_id).collect::<Vec<_>>(), [5, 7, 2]);
            assert!(app_ids(&rows).is_empty(), "first paint stays presentation-only");
            assert!(rows.iter().any(|row| matches!(row, Row::Choice { key: row_key, value, step, .. }
                if row_key == &root_sort_row_key(&key)
                    && value == RootOrder::LastPlayed.label()
                    && step.menu.as_ref().is_some_and(|menu| menu.entries.len() == 4 && menu.selected == Some(3)
                        && menu.entries[3].1 == RootOrder::LastPlayed.label()))));
            rows = vec![tabs()];
            assert!(append_measured_rows(&mut rows, ctx, &selected, snapshot(), &[],
                copy_act, Default::default(), &dates));
            assert_eq!(app_ids(&rows), [5, 7, 2]);
            let after = StorageRootFocusRows::from_rows(&rows);
            assert_ne!(before, after);
            assert_eq!(after.focus_after_change(Some(&before), Some(focus)), Some(focus));
            rows = vec![tabs()];
            assert!(append_retained_rows(&mut rows, ctx, &selected, snapshot(), copy_act,
                Default::default(), &dates));
            assert_eq!(app_ids(&rows), [5, 7, 2]);
            rows = vec![tabs()];
            assert!(append_retained_rows(&mut rows, ctx, &selected, snapshot(), copy_act,
                Default::default(), &PlayedDates::new()));
            assert_eq!(app_ids(&rows), [2, 5, 7]);
            assert!(rows.iter().any(|row| matches!(row, Row::Choice { key: row_key, value, .. }
                if row_key == &root_sort_row_key(&key) && value.contains(t!("Unknown")))));
            assert_eq!(StorageRootFocusRows::from_rows(&rows).focus_after_change(Some(&after), Some(focus)), Some(focus));
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w50_root_capacity_retires_old_same_pass_on_switch_failure_and_replacement() {
        let ctx = egui::Context::default();
        let receipt = Instant::now();
        let a = w37_observed_entry("/fixture/one/Games", 40, 17);
        let b = w37_observed_entry("/fixture/two/Games", 20, 23);
        let key = |entry: &StorageEntry, inode| VolumeKey {
            root: entry.path.clone(), receipt,
            mount: MountInstance { canonical: entry.path.clone(), dev: 1, inode, mount: "fixture same label".into() },
        };
        let key_a = key(&a, 1);
        let key_b = key(&b, 2);
        let selected_a = ReadOnlyLibrarySelection::from_volume(&key_a);
        let selected_b = ReadOnlyLibrarySelection::from_volume(&key_b);
        let selected_legacy = ReadOnlyLibrarySelection::from_visible_row(receipt, &key_b.root);
        let replacement = VolumeKey { receipt: receipt + std::time::Duration::from_millis(1),
            mount: MountInstance { inode: 3, ..key_b.mount.clone() }, ..key_b.clone() };
        let entries = [a, b];
        let ready = || VolumeSnapshot::Ready { receipt, entries: &entries };
        let copy_act = |copy: &StorageCopyRow| super::super::Act::InspectStorageCopy(copy.clone());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let mut rows = Vec::new();
            assert!(append_observed_rows(&mut rows, ctx, &selected_a, ready(), copy_act));
            assert_eq!(root_capacity(ctx, &key_a).unwrap().values[5], Some(40));
            assert!(root_capacity(ctx, &key_b).is_none());
            assert!(rows.iter().any(|row| matches!(row, super::super::Row::Button {
                act: super::super::Act::InspectStorageCopy(copy), ..
            } if copy.volume == selected_a && copy.app_id == 17)));

            rows.clear();
            assert!(append_observed_rows(&mut rows, ctx, &selected_b, ready(), copy_act));
            assert!(root_capacity(ctx, &key_a).is_none());
            assert_eq!(root_capacity(ctx, &key_b).unwrap().values[5], Some(20));
            assert!(rows.iter().any(|row| matches!(row, super::super::Row::Button {
                act: super::super::Act::InspectStorageCopy(copy), ..
            } if copy.volume == selected_b && copy.app_id == 23)));
            assert!(!rows.iter().any(|row| matches!(row, super::super::Row::Button {
                act: super::super::Act::InspectStorageCopy(copy), ..
            } if copy.app_id == 17)));

            rows.clear();
            assert!(append_retained_rows(&mut rows, ctx, &selected_b, ready(), copy_act, Default::default(), &Default::default()));
            assert!(rows.iter().any(|row| match row {
                super::super::Row::Info { label, .. } => label.contains(t!("Scanning…")),
                super::super::Row::Choice { key, note, .. } =>
                    key.starts_with(ROOT_SORT_PREFIX) && note.contains(t!("Scanning…")),
                _ => false,
            }), "refresh status near item count, not below a long list");
            assert_eq!(root_capacity(ctx, &key_b).unwrap().values[5], Some(20));

            rows.clear();
            assert!(!append_observed_rows(&mut rows, ctx, &selected_b, VolumeSnapshot::Scanning, copy_act));
            assert!(root_capacity(ctx, &key_b).is_none());
            assert!(matches!(rows.as_slice(), [super::super::Row::Info { .. }]));
            rows.clear();
            assert!(append_observed_rows(&mut rows, ctx, &selected_b, ready(), copy_act));
            rows.clear();
            assert!(append_observed_rows(&mut rows, ctx, &selected_legacy, ready(), copy_act));
            assert!(root_capacity(ctx, &key_b).is_none());

            // A newly observed replacement at the same path has its own
            // receipt/mount and cannot resurrect the old row or bar.
            let selection = ReadOnlyLibrarySelection::from_volume(&replacement);
            let replaced = w37_observed_entry("/fixture/two/Games", 5, 99);
            rows.clear();
            assert!(append_observed_rows(&mut rows, ctx, &selection,
                VolumeSnapshot::Ready { receipt: replacement.receipt, entries: std::slice::from_ref(&replaced) }, copy_act));
            assert!(root_capacity(ctx, &key_b).is_none());
            assert_eq!(root_capacity(ctx, &replacement).unwrap().values[5], Some(5));
            assert!(!rows.iter().any(|row| matches!(row, super::super::Row::Button {
                act: super::super::Act::InspectStorageCopy(copy), ..
            } if copy.app_id == 23)));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(root_capacity(ui.ctx(), &key_b).is_none());
            assert!(root_capacity(ui.ctx(), &replacement).is_none(), "prior frame capacity cannot leak");
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }


    #[test]
    fn m26s_storage_tab_switch_with_empty_remount_retires_old_cards_and_focus() {
        use super::super::{Act, Row};
        let ctx = egui::Context::default();
        let at = Instant::now();
        let root = format!("/fixture/{}/Games", "Same long label ".repeat(16));
        let previous = root_focus_volume(&root, 1, at);
        let next = at + Duration::from_millis(1);
        let replacement = root_focus_volume(&root, 2, next);
        let sibling = root_focus_volume("/fixture/sibling/Games", 3, next);
        let mut occupied = w37_observed_entry(&root, 0, 42);
        occupied.breakdown.games_bytes = 13;
        occupied.mount_summary.total_bytes = 100;
        let mut empty = w37_observed_entry(&root, 80, 42);
        // Same path and stale manifest AppID, but no game payload on this root.
        empty.mount_summary.total_bytes = 100;
        let former = ReadOnlyLibrarySelection::from_volume(&previous);
        let current = ReadOnlyLibrarySelection::from_volume(&replacement);
        let pick = |copy: &StorageCopyRow| Act::InspectStorageCopy(copy.clone());
        let usage = |free| VolumeStorageUsage {
            capacity: VolumeCapacity::measured(100, free),
            categories: Some(local::storage_breakdown::VolumeCategoryTotals {
                games: 13, dlc: Some(0), ..Default::default()
            }),
        };
        let source = VolumeSnapshot::Accounted {
            receipt: at, entries: std::slice::from_ref(&occupied),
            usage: usage(0), app_usage_complete: true, runtimes: &[],
        };
        let measure = |usage| VolumeSnapshot::Accounted {
            receipt: next, entries: std::slice::from_ref(&empty), usage, app_usage_complete: true, runtimes: &[],
        };
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let tabs = |key: &VolumeKey, keys: &[VolumeKey], caption: String| vec![Row::StorageTabs {
                tabs: keys.iter().map(|tab| VolumeTab {
                    key: tab.clone(), title: "Games".into(), capacity: caption.clone(),
                    preferred: false, read_only: false, kind: StorageKind::ExternalUsb,
                }).collect(),
                selected: key.clone(),
            }];
            let mut rows = tabs(&previous, std::slice::from_ref(&previous),
                accounted_capacity_caption(usage(0)).unwrap());
            assert!(append_observed_rows(&mut rows, ctx, &former, source, pick));
            let old = root_focus_copy(&previous, 42, "steamapps/common/42");
            let saved = StorageRootFocusRows::from_rows(&rows);
            assert!(saved.contains(old.row_id()), "valid full disk retains its card");
            assert_eq!(root_capacity(ctx, &previous).unwrap().values[5], Some(0));

            // Switching/remounting the same display label keeps the selected
            // header and measured free space, but cannot mint a stale game.
            let snapshot = measure(usage(80));
            let mut rows = tabs(&replacement, &[replacement.clone(), sibling.clone()],
                accounted_capacity_caption(usage(80)).unwrap());
            assert!(append_observed_rows(&mut rows, ctx, &current, snapshot, pick));
            assert!(matches!(&rows[0], Row::StorageTabs { selected, tabs }
                if selected == &replacement && tabs[0].capacity == accounted_capacity_caption(usage(80)).unwrap()));
            assert!(matches!(&rows[1], Row::StorageBar { label, .. }
                if label == &empty.path.display().to_string()));
            assert_eq!(root_capacity(ctx, &replacement).unwrap().values[5], Some(80));
            assert!(root_capacity(ctx, &previous).is_none());
            assert!(rows.iter().all(|row| !matches!(row, Row::Button { .. })));
            assert!(rows.iter().any(|row| matches!(row, Row::Info { value, .. } if value == t!("None found"))));
            let stale = root_focus_copy(&replacement, 42, "steamapps/common/42");
            assert!(!admitted_detail_copy(&current, &empty, snapshot, &stale));
            let projected = StorageRootFocusRows::from_rows(&rows);
            assert_eq!(projected.focus_after_change(Some(&saved), Some(old.row_id())), Some(replacement.tab_id()));

            // Same current view enters/exits refresh and then loses the root.
            rows.truncate(1);
            assert!(append_retained_rows(&mut rows, ctx, &current, snapshot, pick,
                Default::default(), &Default::default()));
            assert!(!StorageRootFocusRows::from_rows(&rows).contains(stale.row_id()));
            rows = tabs(&sibling, std::slice::from_ref(&sibling), t!("Unknown").into());
            assert!(!append_observed_rows(&mut rows, ctx,
                &ReadOnlyLibrarySelection::from_volume(&sibling), VolumeSnapshot::RootMissing, pick));
            assert!(root_capacity(ctx, &replacement).is_none());
            assert_eq!(StorageRootFocusRows::from_rows(&rows)
                .focus_after_change(Some(&projected), Some(replacement.tab_id())), Some(sibling.tab_id()));

            // An explicitly invalid zero-capacity receipt cannot reattach
            // either the last game rows or numerical occupation.
            let mut invalid = usage(0);
            invalid.capacity = Some(VolumeCapacity { total: 0, available: 0 });
            rows.clear();
            assert!(append_observed_rows(&mut rows, ctx, &current, measure(invalid), pick));
            let cap = root_capacity(ctx, &replacement).unwrap();
            assert_eq!((cap.total, cap.values), (None, [None; 6]));
            assert!(rows.iter().any(|row| matches!(row, Row::Info { label, value }
                if label == t!("Installed games") && value == t!("Unknown"))));

            let mut first = empty.clone();
            first.free_bytes = Some(100);
            first.breakdown.free_space_bytes = Some(100);
            rows.clear();
            assert!(append_first_observed_rows(&mut rows, ctx, &replacement, &first, true,
                Default::default(), &Default::default()).is_empty());
            assert_eq!(root_capacity(ctx, &replacement).unwrap().values[5], Some(100));
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
    }


    #[test]
    fn m42d_storage_detail_same_label_replug_retires_projection_and_old_focus() {
        let at = Instant::now();
        let root = "/fixture/same-display-label/SteamLibrary";
        let old_key = root_focus_volume(root, 41, at);
        let current_key = VolumeKey {
            mount: MountInstance { dev: old_key.mount.dev + 1, ..old_key.mount.clone() },
            receipt: at + Duration::from_millis(1),
            ..old_key.clone()
        };
        let settled_key = VolumeKey {
            receipt: at + Duration::from_millis(2),
            ..current_key.clone()
        };
        let old = ReadOnlyLibrarySelection::from_volume(&old_key);
        let incomplete = ReadOnlyLibrarySelection::from_volume(&current_key);
        let settled = ReadOnlyLibrarySelection::from_volume(&settled_key);
        assert!(!old_key.same_instance(&current_key));
        assert!(current_key.same_instance(&settled_key));

        let old_name = "Former synthetic game";
        let new_name = "Current synthetic game";
        let fixture = |name: &str, bytes, free| {
            let mut entry = w37_observed_entry(root, free, 42);
            entry.cached_copies[0].name = name.into();
            entry.cached_copies[0].base_bytes = bytes;
            entry.breakdown.games_bytes = bytes;
            entry
        };
        let former = fixture(old_name, 300_000, 100_000);
        let unfinished = fixture(new_name, 40_000, 910_000);
        let present = fixture(new_name, 40_000, 810_000);
        let usage = |total, free, games: Option<u64>| VolumeStorageUsage {
            capacity: VolumeCapacity::measured(total, free),
            categories: games.map(|games| local::storage_breakdown::VolumeCategoryTotals {
                games, dlc: Some(0), ..Default::default()
            }),
        };
        let old_usage = usage(550_000, 100_000, Some(300_000));
        let incomplete_usage = usage(1_250_000, 910_000, None);
        let settled_usage = usage(1_250_000, 810_000, Some(40_000));
        let old_caption = accounted_capacity_caption(old_usage).unwrap();
        let incomplete_caption = accounted_capacity_caption(incomplete_usage).unwrap();
        let settled_caption = accounted_capacity_caption(settled_usage).unwrap();
        assert_ne!(old_caption, incomplete_caption);
        assert_ne!(old_caption, settled_caption);
        assert_ne!(incomplete_caption, settled_caption);
        let old_snapshot = VolumeSnapshot::Accounted {
            receipt: old_key.receipt, entries: std::slice::from_ref(&former),
            usage: old_usage, app_usage_complete: true, runtimes: &[],
        };
        let partial_snapshot = VolumeSnapshot::Accounted {
            receipt: current_key.receipt, entries: std::slice::from_ref(&unfinished),
            usage: incomplete_usage, app_usage_complete: false, runtimes: &[],
        };
        let fresh_snapshot = VolumeSnapshot::Accounted {
            receipt: settled_key.receipt, entries: std::slice::from_ref(&present),
            usage: settled_usage, app_usage_complete: true, runtimes: &[],
        };
        let old_visit = Id::unique("m42d-former-visit");
        let incomplete_visit = Id::unique("m42d-incomplete-visit");
        let fresh_visit = Id::unique("m42d-fresh-visit");
        let old_game = GameLine { app_id: 42, name: old_name.into(), bytes: 300_000, kind: None };
        let new_game = GameLine { app_id: 42, name: new_name.into(), bytes: 40_000, kind: None };
        let old_game_focus = game_focus_id(old.root(), &old_game, 0).with(old.row_id());
        let new_game_focus = game_focus_id(settled.root(), &new_game, 0).with(settled.row_id());
        assert_ne!(old_game_focus, new_game_focus);

        for (width, text) in [(710.0, 1.0), (340.0, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(width + 40.0, 1450.0));
            let pane = Rect::from_min_max(pos2(20.0, 10.0), screen.max - egui::vec2(20.0, 20.0));
            let mut draw = |selected: &ReadOnlyLibrarySelection, current, visit,
                requested: Option<Id>, press, all_data_hidden| {
                if let Some(id) = requested { focus.current = Some(id); }
                let mut frame = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, press);
                    let result = draw_observed(ui, &mut focus, pane, pane.top(), 1.0, text, true,
                        selected, current, None, false, &[],
                        |_| "Synthetic legacy caption must not be used".into(),
                        Some(visit), DetailPresentation::default());
                    let selected_focus = focus.current;
                    let registered = focus.focused().is_some_and(|(rect, place)| place == Place::Page && pane.contains_rect(rect));
                    let projection_key = detail_projection_key(ui.ctx());
                    let geometry_key = detail_geometry_key(ui.ctx());
                    let (projection, measured) = ui.ctx().data(|d| (
                        d.get_temp::<DetailVisitProjection>(projection_key),
                        d.get_temp::<(Id, Arc<MeasuredStorageGames>)>(geometry_key),
                    ));
                    frame = Some((result, selected_focus, registered, projection, measured));
                });
                textures.finish(&mut out);
                let (result, selected_focus, registered, projection, measured) = frame.unwrap();
                assert!(!result.manage && result.media.is_none());
                if all_data_hidden {
                    assert!(projection.is_none() && measured.is_none(),
                        "unavailable or replug gap must drop the previous view and measured list");
                }
                let painted: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if shape.clip_rect.is_positive()
                        && shape.clip_rect.intersects(text.galley.rect.translate(text.pos.to_vec2())) =>
                            Some(text.galley.job.text.clone()),
                    _ => None,
                }).collect();
                (result.back, selected_focus, registered, painted, projection)
            };

            let (_, id, shown, painted, former_projection) =
                draw(&old, old_snapshot, old_visit, Some(old_game_focus), false, false);
            assert!(shown);
            assert_eq!(id, Some(old_game_focus));
            assert!(painted.iter().any(|s| s == old_name) && painted.contains(&old_caption));
            let former_projection = former_projection.unwrap();
            assert_eq!(former_projection.content.1.categories(&[], false)[5], Some(100_000));

            // An adjacent publish at the same display spelling is not a refresh
            // of the old opened receipt. Keep Back but retire all old readouts.
            let (back, id, _, painted, _) =
                draw(&old, partial_snapshot, old_visit, None, true, true);
            assert!(!back, "the old game press cannot activate Back across the replacement");
            assert_eq!(id, Some(back_id()));
            assert!(painted.contains(&t!("Storage changed").to_owned()));
            assert!(!painted.contains(&old_caption) && !painted.contains(&incomplete_caption));
            assert!(!painted.iter().any(|s| s == old_name) && !painted.iter().any(|s| s == new_name));

            let (_, id, _, painted, _) =
                draw(&old, VolumeSnapshot::RootMissing, old_visit, None, false, true);
            assert_eq!(id, Some(back_id()));
            assert!(painted.contains(&t!("Drive unavailable").to_owned()));
            assert!(!painted.contains(&old_caption) && !painted.iter().any(|s| s == old_name));
            let (back, id, visible, _, _) =
                draw(&old, VolumeSnapshot::RootMissing, old_visit, None, true, true);
            assert!(back && visible, "the stable recovery breadcrumb accepts a fresh Back");
            assert_eq!(id, Some(back_id()));

            // The host must open a new ticket; fresh capacity does not prove a
            // complete game inventory. Re-entry may not inherit the old focus.
            let (_, id, _, painted, new_projection) =
                draw(&incomplete, partial_snapshot, incomplete_visit, None, false, false);
            assert_eq!(id, Some(back_id()));
            assert!(painted.contains(&incomplete_caption) && !painted.contains(&old_caption));
            assert!(!painted.iter().any(|s| s == old_name) && !painted.iter().any(|s| s == new_name));
            let new_projection = new_projection.unwrap();
            assert!(new_projection.content.0.games.is_empty());
            assert!(new_projection.content.1.inventory_unknown);
            assert_eq!(new_projection.content.1.categories(&[], false), [None, None, None, None, None, Some(910_000)]);

            let (_, _, _, painted, _) =
                draw(&incomplete, fresh_snapshot, incomplete_visit, None, false, true);
            assert!(!painted.contains(&incomplete_caption) && !painted.contains(&settled_caption));
            let (_, _, _, painted, _) =
                draw(&settled, fresh_snapshot, fresh_visit, None, false, false);
            assert!(painted.contains(&settled_caption) && painted.iter().any(|s| s == new_name));
            assert!(!painted.contains(&old_caption) && !painted.iter().any(|s| s == old_name));
            let (_, id, visible, _, _) =
                draw(&settled, fresh_snapshot, fresh_visit, Some(new_game_focus), false, false);
            assert_eq!(id, Some(new_game_focus));
            assert!(visible, "fresh full receipt registers the current game navigation stop");
        }
    }

    #[test]
    fn w37_h54_empty_result_is_not_a_failed_scan() {
        let root = w37_observed_entry("/fixture/empty", 1024, 0);
        let receipt = Instant::now();
        let selection = ReadOnlyLibrarySelection::from_visible_row(receipt, &root.path);
        let mut failed = root.clone();
        failed.breakdown.free_space_bytes = None;
        let (_, sizes) = observed_detail(&selection, VolumeSnapshot::Ready {
            receipt, entries: std::slice::from_ref(&root),
        }, |_| String::new()).unwrap();
        assert_eq!(sizes.observed[5], Some(1024));
        assert_eq!(sizes.omitted_copies, 0);
        assert!(matches!(
            observed_detail(&selection, VolumeSnapshot::Ready {
                receipt, entries: std::slice::from_ref(&failed),
            }, |_| panic!("must not summarize an unread volume")),
            Err(VolumeIssue::Unavailable),
        ));
    }

    #[test]
    fn w37_h54_recovery_is_visible_at_old_scroll_without_forwarding_old_confirm() {
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(950.0, 720.0));
        let pane = Rect::from_min_size(pos2(180.0, 18.0), egui::vec2(300.0, 298.0));
        let earlier = w37_observed_entry("/fixture/card-a", 100, 17);
        let selected = ReadOnlyLibrarySelection::from_visible_row(Instant::now(), &earlier.path);
        for factor in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            focus.current = Some(sort_id(selected.root()).with(selected.row_id()));
            let scrolled = pane.top() - 720.0;
            for already_on_back in [false, true] {
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, true);
                    let result = draw_observed_fixture(ui, &mut focus, pane, scrolled, factor, factor, true,
                        &selected, VolumeSnapshot::Expired, None, false, &[],
                        |_| panic!("no stale title/capacity on recovery"));
                    assert_eq!(result.back, already_on_back);
                    assert_eq!(focus.current, Some(back_id()));
                    assert!(pane.contains_rect(focus.focused().unwrap().0));
                    assert!(result.next_y - scrolled <= pane.height());
                    assert!(!result.manage && result.media.is_none());
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                for copy in [t!("Storage changed"), t!("Refresh storage info")] {
                    let (painted, clip) = output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == copy => Some((text, shape.clip_rect)),
                        _ => None,
                    }).expect("real recovery copy is painted");
                    let bounds = Rect::from_min_size(painted.pos, painted.galley.size());
                    assert!(!painted.galley.elided && pane.intersect(clip).contains_rect(bounds));
                }
            }
        }
    }

    #[test]
    fn w43_storage_recovery_scrolls_guidance_without_moving_back() {
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(950.0, 720.0));
        let old = w37_observed_entry("/fixture/internal", 900, 17);
        let fresh = w37_observed_entry("/fixture/card", 0, 23);
        let receipt = Instant::now();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, &fresh.path);
        let old_focus = sort_id(&old.path);
        let mut failed = fresh.clone();
        failed.breakdown.free_space_bytes = None;
        let failed = [old.clone(), failed];
        let ready = [old, fresh];
        let (model, usage) = observed_detail(&selected, VolumeSnapshot::Ready {
            receipt, entries: &ready,
        }, |_| String::new()).expect("a successful exact receipt shows only the selected drive");
        assert_eq!(model.games.iter().map(|g| g.app_id).collect::<Vec<_>>(), [23]);
        assert_eq!(usage.observed[5], Some(0));
        for (s, text) in [(1.0, 1.0), (1.25, 1.25), (1.42, 1.5), (1.5, 1.5)] {
            let pane = Rect::from_min_size(pos2(180.0, 18.0), egui::vec2(300.0 * s, 123.0 * s));
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            focus.current = Some(old_focus);
            let mut draw_recovery = |offset: f32, press: bool, scanning: bool| {
                let mut measurement = (0.0, Rect::NOTHING);
                let origin = pane.top() - offset;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, press);
                    let snapshot = if scanning { VolumeSnapshot::Scanning }
                        else { VolumeSnapshot::Ready { receipt, entries: &failed } };
                    let result = draw_observed_fixture(ui, &mut focus, pane, origin, s, text, true,
                        &selected, snapshot, None, false, &[],
                        |_| panic!("failed or in-flight readout must withhold cached data"));
                    assert!(!result.back && !result.manage && result.media.is_none());
                    assert_eq!(focus.current, Some(back_id()));
                    measurement = (result.next_y - origin,
                        focus.focused().expect("pinned Back").0);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (measurement, out.shapes)
            };
            let ((extent, back), top) = draw_recovery(0.0, true, false);
            let limit = extent - pane.height();
            assert!(limit > 0.0);
            assert!(pane.contains_rect(back));
            let ((_, after_back), bottom) = draw_recovery(limit, false, false);
            assert_eq!(back, after_back);
            let carries_hint = |shape: &egui::epaint::ClippedShape, require_visible: bool| {
                let egui::Shape::Text(t) = &shape.shape else { return false; };
                t.galley.job.text == t!("Refresh storage info")
                    && (!require_visible || shape.clip_rect.expand(0.5)
                        .contains_rect(t.galley.rect.translate(t.pos.to_vec2())))
            };
            assert!(!top.iter().any(|shape| carries_hint(shape, true)));
            assert!(bottom.iter().any(|shape| carries_hint(shape, true)));
            let (_, scanning) = draw_recovery(limit, false, true);
            assert!(!scanning.iter().any(|shape| carries_hint(shape, false)));
        }
    }

    #[test]
    fn w44_recovered_back_uses_normal_content_coordinates_without_replaying_confirm() {
        use crate::bigpicture::focus::Scroller;

        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(950.0, 720.0));
        let fixture = w37_observed_entry("/fixture/card", 0, 23);
        let entries = [fixture];
        let receipt = Instant::now();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, &entries[0].path);
        for (s, text) in [(1.0, 1.0), (1.25, 1.25), (1.42, 1.5), (1.5, 1.5)] {
            let pane = Rect::from_min_size(pos2(180.0, 18.0), egui::vec2(300.0 * s, 123.0 * s));
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            focus.current = Some(sort_id(selected.root()));
            let mut sample = |ready, position, press| {
                let origin = pane.top() - position;
                let mut result = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, press);
                    let snapshot = if ready { VolumeSnapshot::Ready { receipt, entries: &entries } }
                        else { VolumeSnapshot::Unavailable };
                    let body = draw_observed_fixture(ui, &mut focus, pane, origin, s, text, true,
                        &selected, snapshot, None, false, &[], |_| "0 B".into());
                    assert_eq!(focus.current, Some(back_id()));
                    assert!(!body.manage && body.media.is_none());
                    result = Some((focus.focused().expect("real Back bounds").0,
                        focus.moved, body.next_y - origin, body.back));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                result.expect("frame rendered")
            };
            let (pinned, _, recovery_extent, back) = sample(false, 0.0, true);
            assert!(pane.contains_rect(pinned));
            assert!(!back, "stale previous-row confirm only redirects");
            let old_scroll = recovery_extent - pane.height();
            assert!(old_scroll > 0.0);
            assert_eq!(sample(false, old_scroll, false).0, pinned);
            let (normal, moved, extent, back) = sample(true, old_scroll, true);
            assert!(!back && moved, "first ready paint requests a reveal, not an action");
            assert!((normal.top() + old_scroll - pinned.top()).abs() < 0.01);
            assert!(!pane.contains_rect(normal), "fixture retains the real recovery offset");
            let mut scroll = Scroller::default();
            scroll.target = old_scroll;
            let origin = pane.top() - old_scroll;
            scroll.reveal(normal.top() - origin, normal.bottom() - origin, pane.height(), 16.0 * s);
            scroll.clamp(extent, pane.height());
            assert_eq!(scroll.target, 0.0);
            let (visible, _, _, back) = sample(true, scroll.target, false);
            assert!(pane.contains_rect(visible) && !back);
            assert!(sample(true, scroll.target, true).3, "fresh confirm reaches restored Back");
        }
    }

    #[test]
    fn w44_reflow_reveals_same_bottom_action_and_keeps_full_capacity_value() {
        use crate::bigpicture::focus::Scroller;

        let root = Path::new("/run/media/fixture/LongSyntheticDeviceLabel/SteamLibrary");
        let selected = ReadOnlyLibrarySelection::from_visible_row(Instant::now(), root);
        let view = DetailView {
            library: format!("{}/{}", root.display(), "LongUnbrokenPathComponent".repeat(5)),
            summary: format!("{} · 999.5 GiB", "Verified synthetic capacity ".repeat(5)),
            games: vec![],
        };
        let media = [StorageMediaRow { action: StorageMediaAction::Screenshots,
            measured: Some((1000, 1_610_612_736)), enabled: true, reason: "" }];
        let media_id = media[0].action.detail_id(&selected);
        let capacity = media[0].value();
        let scope = Some(selected.row_id());
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(950.0, 720.0));
        let pane = Rect::from_min_size(pos2(180.0, 18.0), egui::vec2(300.0, 250.0));
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        focus.current = Some(media_id);
        let mut sample = |text, position, press| {
            let origin = pane.top() - position;
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, press);
                let body = draw_detail(ui, &mut focus, pane, origin, 1.0, text, true, root,
                    Some(&view), None, None, None, Some((&selected, &media)), scope, None);
                assert_eq!(focus.current, Some(media_id));
                assert!(!body.back && !body.manage);
                result = Some((focus.focused().expect("same media action").0,
                    focus.moved, body.next_y - origin, body.media));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (result.expect("frame rendered"), out.shapes)
        };
        let ((initial, _, _, _), shapes) = sample(1.0, 0.0, false);
        let label = shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text.contains(&view.library) => Some(text),
            _ => None,
        }).expect("full long path is painted");
        assert!(!label.galley.elided);
        let old_scroll = (initial.bottom() - pane.bottom() + 4.0).max(0.0);
        assert!(pane.contains_rect(sample(1.0, old_scroll, false).0.0));
        let ((changed, moved, extent, opened), _) = sample(1.5, old_scroll, false);
        assert!(moved && !pane.contains_rect(changed));
        assert_eq!(opened, None);
        let mut scroll = Scroller::default();
        scroll.target = old_scroll;
        let origin = pane.top() - old_scroll;
        scroll.reveal(changed.top() - origin, changed.bottom() - origin, pane.height(), 16.0);
        scroll.clamp(extent, pane.height());
        let ((visible, _, _, opened), shapes) = sample(1.5, scroll.target, true);
        assert!(pane.contains_rect(visible));
        assert_eq!(opened, Some(StorageMediaAction::Screenshots));
        let (label, text_clip) = shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == capacity => Some((text, shape.clip_rect)),
            _ => None,
        }).expect("full formatted capacity is painted");
        assert!(!label.galley.elided);
        assert!(text_clip.expand(0.5).contains_rect(label.galley.rect.translate(label.pos.to_vec2())));
        assert!(!sample(1.5, 0.0, false).0.1, "unchanged layout does not fight manual scroll");
    }

    #[test]
    fn m27u_storage_root_focus_keeps_other_info_details_and_media_across_same_mount_refresh() {
        use super::super::{Act, Row};
        let at = Instant::now();
        let a = root_focus_volume("/fixture/dup-label/a", 11, at);
        let b = root_focus_volume("/fixture/dup-label/b", 12, at);
        let build = |selected: &VolumeKey, tabs: &[VolumeKey], with_media: bool| {
            let selection = ReadOnlyLibrarySelection::from_volume(selected);
            let mut rows = vec![
                Row::StorageTabs {
                    tabs: tabs.iter().map(|key| VolumeTab {
                        key: key.clone(), title: "Steam Library".into(),
                        capacity: "64.0 GB free / 128.0 GB".into(), preferred: false, read_only: false,
                        kind: StorageKind::ExternalUsb,
                    }).collect(),
                    selected: selected.clone(),
                },
                Row::StorageBar {
                    label: selected.root.display().to_string(),
                    detail: "Non-Steam 4.00 GB".into(),
                    segments: vec![],
                },
                Row::Button {
                    key: selection.row_key(), icon: icons::DRIVES,
                    label: "Storage details".into(), danger: false, checked: false,
                    act: Act::EnterStorageDetails(selection.clone()),
                },
            ];
            if with_media {
                rows.push(Row::Button {
                    key: StorageMediaAction::Screenshots.row_key(&selection),
                    icon: icons::DRIVES, label: "Screenshots".into(),
                    danger: false, checked: false, act: Act::Effect(Box::new(|_, _, _| ())),
                });
            }
            (selection, StorageRootFocusRows::from_rows(&rows))
        };

        let (sel_old, old) = build(&a, &[a.clone(), b.clone()], true);
        let other_id = root_other_info_id(&a);
        let old_details = sel_old.row_id();
        let old_media = StorageMediaAction::Screenshots.root_id(&sel_old);

        // Same physical mount with a fresh receipt preserves current focus
        // across Non-Steam info, Storage details, and Media rows.
        let refreshed = VolumeKey { receipt: at + Duration::from_secs(1), ..a.clone() };
        let b_refreshed = VolumeKey { receipt: refreshed.receipt, ..b.clone() };
        let (sel_new, next) = build(&refreshed, &[refreshed.clone(), b_refreshed.clone()], true);
        let new_details = sel_new.row_id();
        let new_media = StorageMediaAction::Screenshots.root_id(&sel_new);
        assert_ne!(old_details, new_details);
        assert_ne!(old_media, new_media);
        assert_eq!(next.focus_after_change(Some(&old), Some(other_id)), Some(other_id));
        assert_eq!(next.rendered_focus(Some(other_id), &[refreshed.tab_id(), other_id]), Some(other_id));
        assert_eq!(next.rendered_focus(Some(other_id), &[refreshed.tab_id()]), Some(refreshed.tab_id()));
        assert_eq!(next.focus_after_change(Some(&old), Some(old_details)), Some(new_details));
        assert_eq!(next.focus_after_change(Some(&old), Some(old_media)), Some(new_media));

        // If a media row becomes unavailable on refresh, fall back to the active tab.
        let (_, no_media) = build(&refreshed, &[refreshed.clone(), b_refreshed.clone()], false);
        assert_eq!(no_media.focus_after_change(Some(&old), Some(old_media)), Some(refreshed.tab_id()));

        // A replacement mount at the exact same path and display label must NOT
        // inherit focus onto the new mount's details/media/info rows.
        let replaced = root_focus_volume("/fixture/dup-label/a", 99, refreshed.receipt);
        let (_, remounted) = build(&replaced, &[replaced.clone(), b_refreshed], true);
        assert_eq!(remounted.focus_after_change(Some(&old), Some(other_id)), Some(replaced.tab_id()));
        assert_eq!(remounted.focus_after_change(Some(&old), Some(old_details)), Some(replaced.tab_id()));
        assert_eq!(remounted.focus_after_change(Some(&old), Some(old_media)), Some(replaced.tab_id()));
    }

    #[test]
    fn m27u_long_game_zero_usage_refresh_units_and_last_item_back_scale_matrix() {
        use crate::bigpicture::{focus::Scroller, picture_scale,
            system::display_ergonomics::ViewScalePreference as V};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let receipt = Instant::now();
        let root_a = PathBuf::from("/run/media/fixture/SteamLibraryA/SteamLibrary");
        let root_b = PathBuf::from("/run/media/fixture/SteamLibraryB/SteamLibrary");
        let mut entry_a = w37_observed_entry(root_a.to_str().unwrap(), 0, 0);
        entry_a.mount_summary.total_bytes = u64::MAX;
        entry_a.breakdown.games_bytes = 500;
        let long_zero_name = format!("{}ZeroUsageUnbrokenTitle", "超长本地化游戏标题".repeat(12));
        entry_a.cached_copies = vec![
            CachedCopy { app_id: 101, name: "Standard Game".into(), base_bytes: 500,
                install_dir: root_a.join("steamapps/common/std") },
            CachedCopy { app_id: 202, name: long_zero_name.clone(), base_bytes: 0,
                install_dir: root_a.join("steamapps/common/zero") },
        ];
        let entry_b = w37_observed_entry(root_b.to_str().unwrap(), 1024, 303);
        let key_a = root_focus_volume(root_a.to_str().unwrap(), 21, receipt);
        let key_b = root_focus_volume(root_b.to_str().unwrap(), 22, receipt);
        assert_ne!(key_a.tab_id(), key_b.tab_id());

        // Verify zero-usage copy card attribution and formatting.
        let copy_zero = StorageCopyRow {
            volume: ReadOnlyLibrarySelection::from_volume(&key_a),
            app_id: 202, install_dir: root_a.join("steamapps/common/zero"),
        };
        let zero_card = storage_copy_card(&entry_a, &copy_zero, None).expect("zero-usage copy card");
        assert_eq!(zero_card.title, long_zero_name);
        assert_eq!(zero_card.total, format!("≥ {}", ui::bytes(0)));
        assert!(storage_copy_card(&entry_b, &copy_zero, None).is_none());

        // Verify large-disk and zero-denominator guards.
        assert_eq!(capacity_amount(0), ui::bytes(0));
        assert_eq!(capacity_amount(u64::MAX), format!("16777216.0 {}", t!("TB")));
        assert_eq!(list_amount(u128::MAX), format!("≥ 16777216.0 {}", t!("TB")));
        assert!(volume_segments([Some(10), None, None, None, None, Some(0)], 0).is_empty());
        assert!(root_capacity_spans([Some(10), None, None, None, None, Some(0)], Some(0)).is_none());

        // Matrix across Auto + 100%/125%/150% UI and text scales:
        // verify refresh sort header + capacity legend have no overlap,
        // long zero-usage last item is scrollable and readable, and Back returns cleanly.
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 800.0));
        let pane = Rect::from_min_size(pos2(120.0, 20.0), egui::vec2(340.0, 260.0));
        let selected = ReadOnlyLibrarySelection::from_volume(&key_a);
        let entries = [entry_a, entry_b];
        let snapshot = VolumeSnapshot::Ready { receipt, entries: &entries };
        let last_game_id = game_focus_id(&root_a, &GameLine {
            app_id: 202, name: long_zero_name.clone(), bytes: 0, kind: None,
        }, 1);
        for v in [V::Auto { restore: 1.0 }, V::Manual(1.0), V::Manual(1.25), V::Manual(1.5)] {
            let s = picture_scale(screen, 1.0, 1.0, None, v.effective_multiplier(), false);
            for pct in [100_u8, 125, 150] {
                let text = settings_paint::text_scale_factor(pct);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    let p = ui.painter();
                    let label_font = settings_paint::with_text_scale(w::font(16.0 * s), text);
                    let value_font = settings_paint::with_text_scale(w::font(12.0 * s), text);
                    // Refreshing sort header ("Items 2 · Scanning…") never overlaps sort control.
                    let sort_captions = storage_top_apps::RootOrder::ALL.map(|o| o.label());
                    let sort = RootSortLayout::new(p, pos2(12.0, 12.0), pane.width() - 24.0, s,
                        &format!("{} 2 · {}", t!("Items"), t!("Scanning…")),
                        sort_captions[0], sort_captions.into_iter(), &label_font);
                    assert!(!sort.control.intersects(sort.count_rect));

                    // Capacity legend height stays identical between scanning (unknown) and measured.
                    let scanning = RootCapacity {
                        volume: key_a.clone(), frame: 0, pass: 0,
                        values: [None, None, None, None, None, Some(0)], total: Some(u64::MAX),
                    };
                    let measured = RootCapacity {
                        values: [Some(500), Some(0), Some(0), Some(0), Some(1024), Some(0)], ..scanning.clone()
                    };
                    assert_eq!(
                        paint_root_capacity(p, pane.min, pane.width(), s, text, root_a.to_str().unwrap(), &scanning, true).0,
                        paint_root_capacity(p, pane.min, pane.width(), s, text, root_a.to_str().unwrap(), &measured, true).0,
                    );

                    // Long zero-usage game card fits viewport without overlapping total.
                    let (card, _) = StorageCopyLayout::for_viewport(p, pane.width(), s,
                        &zero_card.title, &zero_card.facts, &zero_card.total,
                        label_font, value_font, pane.height());
                    let row = Rect::from_min_size(pane.min, egui::vec2(pane.width(), card.height));
                    let (title_r, _, total_r) = card.text_rects(row);
                    assert!(card.height <= pane.height());
                    assert!(!title_r.intersect(total_r).is_positive());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);

                // Scroll to last (zero-usage long-name) item in details view, then activate Back.
                let mut focus = Focus::default();
                focus.current = Some(last_game_id.with(selected.row_id()));
                let mut initial_bounds = Rect::NOTHING;
                let mut extent = 0.0;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, false);
                    let res = draw_observed_fixture(ui, &mut focus, pane, pane.top(), s, text, true,
                        &selected, snapshot, None, false, &[], |_| "0 B free / 16777216.0 TB".into());
                    assert!(!res.back);
                    extent = res.next_y - pane.top();
                    initial_bounds = focus.focused().expect("last zero-usage game focused").0;
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let mut scroll = Scroller::default();
                scroll.reveal(initial_bounds.top() - pane.top(), initial_bounds.bottom() - pane.top(),
                    pane.height(), 16.0 * s);
                scroll.clamp(extent, pane.height());
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, false);
                    let res = draw_observed_fixture(ui, &mut focus, pane, pane.top() - scroll.target, s, text, true,
                        &selected, snapshot, None, false, &[], |_| "0 B free / 16777216.0 TB".into());
                    assert!(!res.back);
                    let visible = focus.focused().expect("revealed last item").0;
                    assert!(visible.bottom() <= pane.bottom() + 0.5);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);

                // Activating Back at scroll 0 returns cleanly (read-only, no manage/media).
                focus.current = Some(back_id());
                let mut back_triggered = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, true);
                    let res = draw_observed_fixture(ui, &mut focus, pane, pane.top(), s, text, true,
                        &selected, snapshot, None, false, &[], |_| "0 B free / 16777216.0 TB".into());
                    back_triggered = res.back && !res.manage && res.media.is_none();
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!(back_triggered);
            }
        }
    }

    #[test]
    fn m29k_storage_details_read_only_residue_distinguishes_unverified_empty_and_zero_byte_sources() {
        use local::storage_breakdown::{OrphanedStorageEvidence as Evidence, VolumeCategoryTotals};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let receipt = Instant::now();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(960.0, 1080.0));
        let pane = Rect::from_min_size(pos2(40.0, 20.0), egui::vec2(640.0, 1020.0));
        let ro_mount = "42 1 8:1 / /run/media/fixture/ro-card ro,nosuid,nodev - ext4 /dev/sda1 rw,relatime";
        let rw_mount = "43 1 8:2 / /run/media/fixture/rw-card rw,nosuid,nodev - ext4 /dev/sdb1 rw,relatime";

        let mut drive_a = w37_observed_entry("/run/media/fixture/rw-card/Steam", 400, 10);
        drive_a.breakdown.games_bytes = 100;
        drive_a.orphaned.orphaned_shader_apps = vec![999];
        drive_a.orphaned.orphaned_shader_bytes = 317;
        drive_a.orphaned.orphaned_compat_apps = vec![999];
        drive_a.orphaned.orphaned_compat_bytes = 613;
        drive_a.orphaned.evidence = Evidence::Confirmed;

        let mut drive_b = w37_observed_entry("/run/media/fixture/ro-card/Steam", 500, 20);
        drive_b.breakdown.games_bytes = 100;
        drive_b.orphaned.evidence = Evidence::ConfirmedEmpty;

        let key_a = VolumeKey {
            root: drive_a.path.clone(),
            receipt,
            mount: MountInstance {
                canonical: drive_a.path.clone(), dev: 8, inode: 101, mount: rw_mount.into(),
            },
        };
        let key_b = VolumeKey {
            root: drive_b.path.clone(),
            receipt,
            mount: MountInstance {
                canonical: drive_b.path.clone(), dev: 8, inode: 202, mount: ro_mount.into(),
            },
        };
        let usage = VolumeStorageUsage {
            capacity: VolumeCapacity::measured(1000, 500),
            categories: Some(VolumeCategoryTotals {
                games: 100, dlc: Some(0), music: 0, shaders: 0, compatdata: 0, workshop: 0,
                ..Default::default()
            }),
        };

        let mut render_texts = |selected: &ReadOnlyLibrarySelection, entries: &[StorageEntry], complete: bool| {
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    let res = draw_observed_fixture(
                        ui, &mut focus, pane, pane.top(), 1.0, 1.0, true, selected,
                        VolumeSnapshot::Accounted {
                            receipt, entries, usage, app_usage_complete: complete, runtimes: &[],
                        },
                        None, false, &[], |_| "500 B free / 1000 B".into(),
                    );
                    assert!(!res.manage && res.media.is_none());
                },
            );
            let texts: Vec<String> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            }).collect();
            textures.finish(&mut out);
            texts
        };

        // 1. Confirmed empty on read-only Drive B: never borrows Drive A's residue,
        //    shows ConfirmedEmpty ("None found") and verified read-only notice.
        let sel_b = ReadOnlyLibrarySelection::from_volume(&key_b);
        let texts_b_empty = render_texts(&sel_b, &[drive_a.clone(), drive_b.clone()], true);
        let residue_heading = format!("{} · {}", t!("Orphaned shader & compatdata"), t!("Read-only"));
        let shader_heading = format!("{} · {}", t!("Orphaned shader & compatdata"), t!("Shader cache"));
        let compat_heading = format!("{} · {}", t!("Orphaned shader & compatdata"), t!("Compatdata"));
        assert!(texts_b_empty.contains(&t!("This drive is read-only").to_owned()));
        assert!(texts_b_empty.contains(&residue_heading));
        assert!(texts_b_empty.contains(&t!("None found").to_owned()));
        assert!(!texts_b_empty.contains(&shader_heading));
        assert!(!texts_b_empty.contains(&compat_heading));
        assert!(!texts_b_empty.iter().any(|s| s.contains("930 B") || s.contains("317 B") || s.contains("613 B")));

        // 2. Incomplete scan on Drive B: residue becomes Unverified ("Unknown"),
        //    never falsely reported as ConfirmedEmpty or confirmed bytes.
        let texts_b_incomplete = render_texts(&sel_b, &[drive_a.clone(), drive_b.clone()], false);
        assert!(texts_b_incomplete.contains(&residue_heading));
        assert!(texts_b_incomplete.contains(&t!("Unknown").to_owned()));
        assert!(!texts_b_incomplete.contains(&t!("None found").to_owned()));
        assert!(!texts_b_incomplete.contains(&shader_heading));

        // 3. Zero-byte orphaned directories on Drive B: shows Confirmed "0 B (3)",
        //    shader source "0 B (2)", compat source "0 B (1)" (read-only only).
        let mut drive_b_zero = drive_b.clone();
        drive_b_zero.orphaned.orphaned_shader_apps = vec![501, 502];
        drive_b_zero.orphaned.orphaned_shader_bytes = 0;
        drive_b_zero.orphaned.orphaned_compat_apps = vec![601];
        drive_b_zero.orphaned.orphaned_compat_bytes = 0;
        drive_b_zero.orphaned.evidence = Evidence::Confirmed;
        let texts_b_zero = render_texts(&sel_b, &[drive_a.clone(), drive_b_zero.clone()], true);
        assert!(texts_b_zero.contains(&residue_heading));
        assert!(texts_b_zero.contains(&shader_heading));
        assert!(texts_b_zero.contains(&compat_heading));
        assert!(texts_b_zero.contains(&format!("{} (3)", usage_bytes(0))));
        assert!(texts_b_zero.contains(&format!("{} (2)", usage_bytes(0))));
        assert!(texts_b_zero.contains(&format!("{} (1)", usage_bytes(0))));
        assert_eq!(
            ResidueReadout::from_entry(&drive_b_zero, true).root_summary(),
            format!(
                "{} (3) · {}: {} (2) · {}: {} (1)",
                ui::bytes(0), t!("Shader cache"), ui::bytes(0), t!("Compatdata"), ui::bytes(0),
            ),
        );

        // 4. Drive A (rw mount, classified shader + compat residue): NOT marked read-only,
        //    shows per-source shader (300 B (1)) and compat (700 B (1)) read-only breakdown.
        let sel_a = ReadOnlyLibrarySelection::from_volume(&key_a);
        let texts_a = render_texts(&sel_a, &[drive_a, drive_b], true);
        assert!(!texts_a.contains(&t!("This drive is read-only").to_owned()));
        assert!(texts_a.contains(&shader_heading));
        assert!(texts_a.contains(&compat_heading));
        assert!(texts_a.contains(&format!("{} (2)", usage_bytes(930))));
        assert!(texts_a.contains(&format!("{} (1)", usage_bytes(317))));
        assert!(texts_a.contains(&format!("{} (1)", usage_bytes(613))));
    }

    // Real root projection supplies exact Inspect tickets, and the same
    // detail painter used by the host consumes those tickets.
    fn m33k_storage_usage(games: u64, free: u64) -> VolumeStorageUsage {
        VolumeStorageUsage {
            capacity: VolumeCapacity::measured(2_000_000, free),
            categories: Some(local::storage_breakdown::VolumeCategoryTotals {
                games, dlc: Some(0), music: 1300, shaders: 700, compatdata: 500, workshop: 600,
                media_state: VolumeMediaState::Verified,
                ..Default::default()
            }),
        }
    }

    fn m33k_storage_scope() -> client::State {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 1;
        state
    }

    #[allow(clippy::too_many_arguments)]
    fn m33k_copy_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, focus: &mut Focus,
        selected: &ReadOnlyLibrarySelection, snapshot: VolumeSnapshot<'_>, copy: &StorageCopyRow,
        visit: Id, presentation: DetailPresentation<'_>, media: &[StorageMediaRow],
        can_manage: bool, confirm: bool,
    ) -> (BodyResult, [usize; 4], Option<DetailVisitProjection>, Vec<String>) {
        let _ = take_detail_work();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 1400.0));
        let pane = Rect::from_min_size(pos2(20.0, 20.0), egui::vec2(1120.0, 1320.0));
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, confirm);
            result = Some(draw_observed(ui, focus, pane, pane.top(), 1.0, 1.0, true,
                selected, snapshot, Some(copy), can_manage, media, |_| "old fallback".into(), Some(visit), presentation));
        });
        textures.finish(&mut out);
        let text = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
            _ => None,
        }).collect();
        let key = detail_projection_key(ctx);
        let stored = ctx.data(|data| data.get_temp::<DetailVisitProjection>(key));
        (result.unwrap(), take_detail_work(), stored, text)
    }

    #[test]
    fn storage_copy_projection_is_stable_and_invalidates_on_owner_volume_receipt_generation() {
        use super::super::{Act, Row};
        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let receipt = Instant::now();
        let key_a = root_focus_volume("/fixture/first/Steam", 101, receipt);
        let key_b = root_focus_volume("/fixture/second/Steam", 102, receipt);
        let make = |key: &VolumeKey, own: u64, name: &str| {
            let mut entry = w37_observed_entry(key.root.to_str().unwrap(), 100_000, 42);
            entry.cached_copies[0].base_bytes = own;
            entry.cached_copies[0].name = name.into();
            entry.breakdown.games_bytes = 500_000;
            entry.cached_copies.extend((1000..1512).map(|id| CachedCopy {
                app_id: id, name: format!("Unselected fixture {id}"), base_bytes: 40,
                install_dir: entry.path.join(format!("game-{id}")),
            }));
            entry
        };
        let entries = [make(&key_a, 300, "First exact copy"), make(&key_b, 900, "Second exact copy")];
        let usage_a = m33k_storage_usage(500_000, 100_000);
        let usage_b = m33k_storage_usage(600_000, 200_000);
        let snapshot = |receipt, usage| VolumeSnapshot::Accounted {
            receipt, entries: &entries, usage, app_usage_complete: true, runtimes: &[],
        };
        let a = ReadOnlyLibrarySelection::from_volume(&key_a);
        let b = ReadOnlyLibrarySelection::from_volume(&key_b);
        let copy_from_root = |textures: &mut crate::test_textures::FrameTextures,
            selected: &ReadOnlyLibrarySelection, key: &VolumeKey, usage: VolumeStorageUsage| {
            let mut rows = vec![Row::StorageTabs {
                tabs: [&key_a, &key_b].into_iter().map(|key| VolumeTab {
                    key: key.clone(), title: "Synthetic".into(), capacity: "Known".into(),
                    preferred: false, read_only: false, kind: StorageKind::InternalStorage,
                }).collect(), selected: key.clone(),
            }];
            let mut published = false;
            let mut capacity = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                published = append_observed_rows(&mut rows, ui.ctx(), selected,
                    snapshot(receipt, usage), |copy| Act::InspectStorageCopy(copy.clone()));
                capacity = root_capacity(ui.ctx(), key);
            });
            textures.finish(&mut out);
            assert!(published);
            let capacity = capacity.unwrap();
            assert_eq!(capacity.total, Some(2_000_000));
            assert_eq!(capacity.values[5], usage.capacity.map(|cap| cap.available));
            let focus_rows = StorageRootFocusRows::from_rows(&rows);
            let ticket = rows.into_iter().find_map(|row| match row {
                Row::Button { act: Act::InspectStorageCopy(copy), .. } if copy.app_id == 42 => Some(copy),
                _ => None,
            }).unwrap();
            (ticket, focus_rows)
        };
        let (copy_a, root_a) = copy_from_root(&mut textures, &a, &key_a, usage_a);
        let (copy_b, root_b) = copy_from_root(&mut textures, &b, &key_b, usage_b);
        assert_ne!(copy_a.row_id(), copy_b.row_id());
        assert_ne!(copy_a.install_dir, copy_b.install_dir);

        let mut state = m33k_storage_scope();
        let mut focus = Focus::default();
        focus.current = Some(back_id());
        let va = Id::unique("m33k-exact-first");
        let vb = Id::unique("m33k-exact-second");
        let (_, cold, first, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &a,
            snapshot(receipt, usage_a), &copy_a, va, DetailPresentation::current(&state, 1, true, true),
            &[], false, false);
        let first = first.unwrap();
        assert_eq!(cold[0], 1);
        assert_eq!(first.content.0.games, [GameLine { app_id: 42, name: "First exact copy".into(), bytes: 300, kind: None }]);
        assert_eq!(first.content.1.categories(&[], false)[5], Some(100_000));
        assert_eq!(test_detail_geometry(&ctx).map(|(count, _, _)| count), Some(1));
        assert!(focus.focused().is_some());
        for _ in 0..4 {
            let (result, stable, projected, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &a,
                snapshot(receipt, usage_a), &copy_a, va, DetailPresentation::current(&state, 1, true, true),
                &[], false, false);
            assert!(Arc::ptr_eq(&projected.unwrap().content, &first.content));
            assert_eq!(stable[0], 0);
            assert!(!result.manage && !result.back && result.media.is_none());
        }
        // After an owner/login edge, even a same-receipt fixture cannot reuse
        // an earlier owner's presented title/content. Production also rechecks
        // host admission before providing an Accounted snapshot.
        state.steam_id = 8;
        state.launch_epoch = 2;
        let (_, changed, owner_projection, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &a,
            snapshot(receipt, usage_a), &copy_a, va, DetailPresentation::current(&state, 1, true, true),
            &[], false, false);
        assert_eq!(changed[0], 1);
        let owner_projection = owner_projection.unwrap();
        assert!(!Arc::ptr_eq(&owner_projection.content, &first.content));
        assert_ne!(owner_projection.content.2, first.content.2,
            "a visually identical title/capacity cannot replay an old-owner contact");

        // A filtering/volume switch starts a distinct root action and visit,
        // even though the two rows share AppId and a display format.
        focus.current = Some(back_id());
        let (back, _, retired, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &a,
            snapshot(receipt, usage_a), &copy_a, va, DetailPresentation::current(&state, 1, true, true),
            &[], false, true);
        assert!(back.back && retired.is_none());
        set_root_order_for_test(&ctx, &key_a, storage_top_apps::RootOrder::Smallest);
        let (returned_a, reordered_a) = copy_from_root(&mut textures, &a, &key_a, usage_a);
        assert_eq!(returned_a, copy_a);
        assert_ne!(root_a.copy_rank(copy_a.row_id()), reordered_a.copy_rank(copy_a.row_id()));
        assert_eq!(reordered_a.focus_after_change(Some(&root_a), Some(copy_a.row_id())), Some(copy_a.row_id()));
        set_root_order_for_test(&ctx, &key_b, storage_top_apps::RootOrder::Smallest);
        let (reordered_b, after_b) = copy_from_root(&mut textures, &b, &key_b, usage_b);
        assert_eq!(reordered_b, copy_b);
        assert_eq!(after_b.focus_after_change(Some(&root_b), Some(copy_b.row_id())), Some(copy_b.row_id()));
        let (_, cold, second, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &b,
            snapshot(receipt, usage_b), &copy_b, vb, DetailPresentation::current(&state, 1, true, true),
            &[], false, false);
        let second = second.unwrap();
        assert_eq!(cold[0], 1);
        assert_eq!(second.content.0.games, [GameLine { app_id: 42, name: "Second exact copy".into(), bytes: 900, kind: None }]);
        assert_eq!(second.content.1.categories(&[], false)[5], Some(200_000));
        let mut renewed = key_b.clone();
        renewed.receipt = receipt + Duration::from_millis(1);
        let renewed_selection = ReadOnlyLibrarySelection::from_volume(&renewed);
        let (_, work, fresh, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &renewed_selection,
            snapshot(renewed.receipt, usage_b), &copy_b, vb, DetailPresentation::current(&state, 1, true, true),
            &[], false, false);
        assert_eq!(work[0], 1);
        assert!(!Arc::ptr_eq(&second.content, &fresh.unwrap().content));

        // Stale installation or a same-appid sibling is not an admissible
        // action, regardless of prior cache contents.
        let (blocked, work, absent, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &renewed_selection,
            snapshot(renewed.receipt, usage_b), &copy_a, vb, DetailPresentation::current(&state, 1, true, true),
            &[], true, true);
        assert!(absent.is_none() && !blocked.manage && blocked.media.is_none());
        assert_eq!(work[0], 0);
        assert_eq!(focus.current, Some(back_id()));
    }

    #[test]
    fn storage_copy_title_uses_current_catalog_and_locale() {
        // i18n is process-global. Keep the real locale transition isolated
        // from unrelated parallel tests, without opening any real app/profile.
        const CHILD: &str = "AURORA_M33K_TITLE_FIXTURE";
        const DONE: &str = "M33K_TITLE_FIXTURE_DONE";
        if std::env::var_os(CHILD).is_none() {
            let exe = std::env::current_exe().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let out = std::process::Command::new(exe)
                .args(["--exact", &format!("{module}::storage_copy_title_uses_current_catalog_and_locale"),
                    "--nocapture", "--test-threads=1"]).env(CHILD, "1").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }
        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let receipt = Instant::now();
        let key = root_focus_volume("/fixture/title/Steam", 105, receipt);
        let selection = ReadOnlyLibrarySelection::from_volume(&key);
        let mut entry = w37_observed_entry(key.root.to_str().unwrap(), 100_000, 42);
        entry.cached_copies[0].name = "Manifest fixture".into();
        entry.breakdown.games_bytes = 500_000;
        let copy = StorageCopyRow { volume: selection.clone(), app_id: 42, install_dir: entry.cached_copies[0].install_dir.clone() };
        let entries = [entry];
        let usage = m33k_storage_usage(500_000, 100_000);
        let snapshot = VolumeSnapshot::Accounted { receipt, entries: &entries, usage,
            app_usage_complete: true, runtimes: &[] };
        let mut state = m33k_storage_scope();
        let named = |name: &str| model::OwnedApp { app_id: 42, kind: "game".into(), name: name.into(), ..Default::default() };
        state.apps = Some(std::collections::BTreeMap::from([(42, named("Catalog first"))]));
        let visit = Id::unique("m33k-title");
        let mut focus = Focus::default();
        focus.current = Some(back_id());
        i18n::set_language(i18n::Lang::French);
        let (_, work, projection, text) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &selection, snapshot,
            &copy, visit, DetailPresentation::current(&state, 4, true, true), &[], false, false);
        assert_eq!(work[0], 1);
        assert_eq!(projection.unwrap().content.0.games[0].name, "Catalog first");
        assert!(text.iter().any(|t| t.contains("Catalog first")));
        state.apps.as_mut().unwrap().insert(42, named("Catalog next"));
        let (_, work, projection, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &selection, snapshot,
            &copy, visit, DetailPresentation::current(&state, 5, true, true), &[], false, false);
        assert_eq!(work[0], 1);
        assert_eq!(projection.unwrap().content.0.games[0].name, "Catalog next");
        i18n::set_language(i18n::Lang::SimplifiedChinese);
        let (_, work, projection, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &selection, snapshot,
            &copy, visit, DetailPresentation::current(&state, 5, true, true), &[], false, false);
        let projection = projection.unwrap();
        assert_eq!(work[0], 1);
        assert_eq!(projection.language, i18n::language().code());
        assert_eq!(projection.content.0.games[0].name, "Catalog next");
        // Missing, wrong-account, or inadmissible catalog title falls back to
        // the exact manifest without changing the size or any copy ticket.
        state.apps.as_mut().unwrap().clear();
        let (_, work, fallback, _) = m33k_copy_frame(&ctx, &mut textures, &mut focus, &selection, snapshot,
            &copy, visit, DetailPresentation::current(&state, 6, true, true), &[], false, false);
        let fallback = fallback.unwrap();
        assert_eq!(work[0], 1);
        assert_eq!(fallback.content.0.games[0].name, "Manifest fixture");
        assert_eq!(fallback.copy.as_ref(), Some(&copy));
        assert_eq!(fallback.content.0.games[0].bytes, 13);
        assert_eq!(entries[0].cached_copies[0].name, "Manifest fixture");
        println!("{DONE}");
    }

    #[test]
    fn storage_copy_media_category_revokes_without_media_actions() {
        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let receipt = Instant::now();
        let key = root_focus_volume("/fixture/media/Steam", 106, receipt);
        let selected = ReadOnlyLibrarySelection::from_volume(&key);
        let mut entry = w37_observed_entry(key.root.to_str().unwrap(), 100_000, 42);
        entry.breakdown.games_bytes = 500_000;
        let copy = StorageCopyRow { volume: selected.clone(), app_id: 42, install_dir: entry.cached_copies[0].install_dir.clone() };
        let entries = [entry];
        let usage = m33k_storage_usage(500_000, 100_000);
        let snapshot = VolumeSnapshot::Accounted { receipt, entries: &entries, usage,
            app_usage_complete: true, runtimes: &[] };
        let state = m33k_storage_scope();
        let media = [
            storage_media_row(StorageMediaAction::Screenshots, &[(StorageMediaAction::Screenshots, 2, 900)], true, ""),
            storage_media_row(StorageMediaAction::Recordings, &[(StorageMediaAction::Recordings, 1, 80)], true, ""),
        ];
        assert!(media.iter().all(|row| row.enabled));
        let mut focus = Focus::default();
        focus.current = Some(back_id());
        let visit = Id::unique("m33k-media");
        let render = |textures: &mut crate::test_textures::FrameTextures, focus: &mut Focus, valid, aligned, press| {
            let presentation = DetailPresentation::current(&state, 1, true, valid).with_media_agreement(aligned);
            let (result, work, cached, texts) = m33k_copy_frame(&ctx, textures, focus, &selected, snapshot,
                &copy, visit, presentation, &media, false, press);
            assert!(result.media.is_none() && !result.manage);
            let cached = cached.unwrap();
            let categories = presentation.usage(cached.content.1, Some(&copy)).categories(&[], false);
            (work, cached, categories, texts)
        };
        let (_, first, known, _) = render(&mut textures, &mut focus, true, true, false);
        assert_eq!(known[3], Some(1300)); // existing accounting, not independently sampled 980
        assert!(known[4].is_some());
        focus.current = Some(StorageMediaAction::Screenshots.detail_id(&selected));
        let (work, revoked, unknown, texts) = render(&mut textures, &mut focus, false, true, true);
        assert_eq!(work[0], 0);
        assert!(Arc::ptr_eq(&first.content, &revoked.content), "validity is live, not part of cached authority");
        assert_eq!(unknown[3..5], [None, None]);
        assert_eq!(unknown[..3], known[..3]);
        assert_eq!(unknown[5], known[5]);
        assert!(texts.iter().filter(|t| t.as_str() == t!("Unknown")).count() >= 2);
        for action in [StorageMediaAction::Screenshots, StorageMediaAction::Recordings, StorageMediaAction::RecordingSettings] {
            assert!(!texts.iter().any(|t| t.as_str() == action.label()), "copy gained a media row");
        }
        let (work, _, restored, _) = render(&mut textures, &mut focus, true, true, false);
        assert_eq!(work[0], 0);
        assert_eq!(known, restored);
        let (work, drifted, unknown, _) = render(&mut textures, &mut focus, true, false, false);
        assert_eq!(work[0], 0);
        assert!(Arc::ptr_eq(&first.content, &drifted.content));
        assert_eq!(unknown[3..5], [None, None]);
        assert_eq!(unknown[5], known[5]);
    }

    #[test]
    fn m30zg_detail_projection_refresh_switch_and_back_do_not_reenter_ctx_lock() {
        use local::storage_breakdown::VolumeCategoryTotals;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let receipt = Instant::now();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(960.0, 1080.0));
        let pane = Rect::from_min_size(pos2(40.0, 20.0), egui::vec2(640.0, 1020.0));

        let mut drive_a = w37_observed_entry("/run/media/fixture/disk-a/Steam", 400, 10);
        drive_a.cached_copies[0].name = "Volume A Big".into();
        drive_a.cached_copies[0].base_bytes = 500;
        drive_a.cached_copies.push(CachedCopy {
            app_id: 11,
            name: "Volume A Small".into(),
            base_bytes: 100,
            install_dir: drive_a.path.join("steamapps/common/11"),
        });
        drive_a.breakdown.games_bytes = 600;

        let mut drive_b = w37_observed_entry("/run/media/fixture/disk-b/Steam", 500, 20);
        drive_b.cached_copies[0].name = "Volume B Big".into();
        drive_b.cached_copies[0].base_bytes = 800;
        drive_b.cached_copies.push(CachedCopy {
            app_id: 21,
            name: "Volume B Small".into(),
            base_bytes: 200,
            install_dir: drive_b.path.join("steamapps/common/21"),
        });
        drive_b.breakdown.games_bytes = 1000;

        let key_a = VolumeKey {
            root: drive_a.path.clone(),
            receipt,
            mount: MountInstance {
                canonical: drive_a.path.clone(), dev: 8, inode: 301,
                mount: "51 1 8:1 / /run/media/fixture/disk-a rw,nosuid,nodev - ext4 /dev/sda1 rw,relatime".into(),
            },
        };
        let key_b = VolumeKey {
            root: drive_b.path.clone(),
            receipt,
            mount: MountInstance {
                canonical: drive_b.path.clone(), dev: 8, inode: 302,
                mount: "52 1 8:2 / /run/media/fixture/disk-b rw,nosuid,nodev - ext4 /dev/sdb1 rw,relatime".into(),
            },
        };
        let sel_a = ReadOnlyLibrarySelection::from_volume(&key_a);
        let sel_b = ReadOnlyLibrarySelection::from_volume(&key_b);
        let entries = [drive_a, drive_b];
        let visit_a = Id::unique("m30zg-visit-a");
        let visit_b = Id::unique("m30zg-visit-b");
        let sort_a = sort_id(sel_a.root()).with(sel_a.row_id());
        let sort_b = sort_id(sel_b.root()).with(sel_b.row_id());
        let order_key_a = sort_a.with(visit_a).with("order");
        let order_key_b = sort_b.with(visit_b).with("order");

        let make_usage = |games| VolumeStorageUsage {
            capacity: VolumeCapacity::measured(2000, 500),
            categories: Some(VolumeCategoryTotals {
                games, dlc: Some(0), music: 0, shaders: 0, compatdata: 0, workshop: 0,
                ..Default::default()
            }),
        };

        let mut focus = Focus::default();
        let mut step = |selected: &ReadOnlyLibrarySelection, visit: Option<Id>, games_bytes: u64,
                        target_focus: Option<Id>, confirm: bool| -> (BodyResult, [usize; 4], Vec<String>) {
            let _ = take_detail_work();
            if let Some(id) = target_focus {
                focus.current = Some(id);
            }
            let snapshot = VolumeSnapshot::Accounted {
                receipt, entries: &entries, usage: make_usage(games_bytes),
                app_usage_complete: true, runtimes: &[],
            };
            let mut result = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                |ui| {
                    focus.begin(ui, None, confirm);
                    result = Some(draw_observed(
                        ui, &mut focus, pane, pane.top(), 1.0, 1.0, true, selected,
                        snapshot, None, false, &[], |_| "500 B free / 2000 B".into(), visit,
                        DetailPresentation::default(),
                    ));
                },
            );
            let texts: Vec<String> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            }).collect();
            textures.finish(&mut out);
            (result.unwrap(), take_detail_work(), texts)
        };

        // 1. Cold enter on Volume A populates projection & measured geometry without deadlocking.
        let (res, work, texts_a) = step(&sel_a, Some(visit_a), 600, None, false);
        assert!(!res.back);
        assert_eq!(work[0], 1);
        assert_eq!(test_detail_geometry(&ctx).map(|(n, _, _)| n), Some(2));
        assert!(texts_a.iter().any(|s| s.contains("Volume A Big")));
        assert!(!texts_a.iter().any(|s| s.contains("Volume B")));

        // 2. Next steady frame hits projection cache and toggles Volume A sort order.
        let (res, work, _) = step(&sel_a, Some(visit_a), 600, Some(sort_a), true);
        assert!(!res.back);
        assert_eq!(work[0], 0);
        assert_eq!(
            ctx.data(|d| d.get_temp::<(u64, DetailOrder)>(order_key_a).map(|(_, o)| o)),
            Some(DetailOrder::Smallest),
        );

        // 3. Same-visit accounting refresh rebuilds projection & geometry while keeping user order.
        let (res, work, _) = step(&sel_a, Some(visit_a), 650, None, false);
        assert!(!res.back);
        assert_eq!(work[0], 1);
        assert_eq!(test_detail_geometry(&ctx).map(|(n, _, _)| n), Some(2));
        assert_eq!(
            ctx.data(|d| d.get_temp::<(u64, DetailOrder)>(order_key_a).map(|(_, o)| o)),
            Some(DetailOrder::Smallest),
        );

        // 4. Switching to Volume B isolates content & order and retires Volume A's order key.
        let (res, work, texts_b) = step(&sel_b, Some(visit_b), 1000, None, false);
        assert!(!res.back);
        assert_eq!(work[0], 1);
        assert!(texts_b.iter().any(|s| s.contains("Volume B Big")));
        assert!(!texts_b.iter().any(|s| s.contains("Volume A")));
        assert!(ctx.data(|d| d.get_temp::<(u64, DetailOrder)>(order_key_a)).is_none());
        assert_eq!(
            ctx.data(|d| d.get_temp::<(u64, DetailOrder)>(order_key_b).map(|(_, o)| o)),
            Some(DetailOrder::Largest),
        );

        // 5. Steady frame then Back on Volume B retires projection, geometry and visit order cleanly.
        let (res, work, _) = step(&sel_b, Some(visit_b), 1000, Some(back_id()), false);
        assert!(!res.back);
        assert_eq!(work[0], 0);
        let (res, _, _) = step(&sel_b, Some(visit_b), 1000, Some(back_id()), true);
        assert!(res.back);
        assert!(test_detail_geometry(&ctx).is_none());
        let projection_key = detail_projection_key(&ctx);
        assert!(ctx.data(|d| d.get_temp::<DetailVisitProjection>(projection_key)).is_none());
        assert!(ctx.data(|d| d.get_temp::<(u64, DetailOrder)>(order_key_b)).is_none());

        // 6. Non-projected draw path also retires cleanly without re-entering ctx write lock.
        let (res, _, _) = step(&sel_a, None, 600, None, false);
        assert!(!res.back);
        assert!(test_detail_geometry(&ctx).is_none());
    }

    #[test]
    fn historical_fixed_zero_does_not_select_the_requested_second_library() {
        let receipt = Instant::now();
        // Same library basename and the same installed app on distinct
        // synthetic volumes: neither the display text nor AppId selects it.
        let mut entries = [
            w37_observed_entry("/synthetic/internal/Steam", 100, 42),
            w37_observed_entry("/synthetic/sd/Steam", 200, 42),
        ];
        for (entry, bytes) in entries.iter_mut().zip([10, 30]) {
            entry.breakdown.games_bytes = bytes;
            entry.cached_copies[0].base_bytes = bytes;
        }
        let key = |entry: &StorageEntry, dev| VolumeKey {
            root: entry.path.clone(),
            mount: MountInstance {
                canonical: entry.path.clone(),
                dev,
                inode: 1,
                mount: format!("synthetic-mount-{dev}"),
            },
            receipt,
        };
        let tabs = [key(&entries[0], 1), key(&entries[1], 2)];
        assert_ne!(tabs[0].tab_id(), tabs[1].tab_id());

        // The production Storage Details row carries the clicked volume's
        // identity; the same observed-volume projection serves the detail UI.
        let requested = ReadOnlyLibrarySelection::from_volume(&tabs[1]);
        let open = |selection: &ReadOnlyLibrarySelection, entries: &[StorageEntry]| {
            observed_detail(selection, VolumeSnapshot::Ready { receipt, entries }, |entry| {
                volume_capacity_caption(entry).expect("observed synthetic capacity")
            })
        };
        let reordered = [entries[1].clone(), entries[0].clone()];
        for snapshot in [&entries[..], &reordered[..]] {
            let (view, usage) = open(&requested, snapshot).expect("second volume is observed");
            assert_eq!(view.library, "/synthetic/sd/Steam");
            assert_eq!(usage.observed[5], Some(200));
            assert_eq!(view.games.len(), 1);
            assert_eq!((view.games[0].app_id, view.games[0].bytes), (42, 30));
        }

        // The historical route ignored the clicked row and forwarded index 0.
        // Resolve that exact mistake on the SAME snapshot using the same code.
        let fixed_zero = ReadOnlyLibrarySelection::from_volume(&tabs[0]);
        let (wrong, usage) = open(&fixed_zero, &entries).expect("first volume is also observed");
        assert_eq!(wrong.library, "/synthetic/internal/Steam");
        assert_ne!(wrong.library, requested.root().display().to_string());
        assert_eq!(usage.observed[5], Some(100));
        assert_eq!(wrong.games.len(), 1);
        assert_eq!((wrong.games[0].app_id, wrong.games[0].bytes), (42, 10));
        assert!(matches!(open(&requested, &entries[..1]), Err(VolumeIssue::RootMissing)));
    }
}
