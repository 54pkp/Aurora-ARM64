//! Isolated M5 View Layout candidate. Host wiring is deliberately separate.
//! The sheet borrows UI focus and immutable display data only; no editor is reachable.

#[path = "view_device.rs"]
mod view_device;

use super::{ViewConfig, ViewMenu, ViewVisit, paint, w};
use super::{EffectiveRearView,SavedGyroView};
use client::pads::ScopedGyroMode;
use super::activation_label;
use crate::bigpicture::{
    focus::{Focus, Place},
    steam_skin::SpPalette,
    steam_ui::{
        controller_overview_paint::configurator as cfg_paint,
        glyphs::{self, GlyphStyle, SteamGlyph},
    },
};
use crate::odin_resume::InputStamp;
use client::pads::templates::{BindingMode, GameControllerLayout};
use client::{BindingChoice, Control, LayoutDocument, Output};
use cfg_paint::{ConfiguratorIcon, SummaryCalloutGroup, SummaryCalloutRow, SummaryDeviceKind};
use egui::{Color32, Id, Rect, Ui, pos2, vec2};
use i18n::t;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReadOnlyVisit {
    pub(super) visit: ViewVisit,
    pub(super) wake: Option<InputStamp>,
    /// Host-owned generation. Increment on opening, revocation or account/link
    /// transitions, including away-and-back changes within the same frame.
    pub(super) generation: u64,
}

impl ReadOnlyVisit {
    pub(super) fn back_id(self) -> Id {
        self.key(0)
    }

    pub(super) fn surface_id(self, surface: ViewSurface) -> Id {
        self.key(10_000 + usize::from(surface == ViewSurface::Desktop))
    }

    pub(super) fn browse_id(self) -> Id { self.key(10_004) }

    pub(super) fn group_button(self, next: bool) -> Id {
        self.key(10_002 + usize::from(next))
    }

    fn key(self, row: usize) -> Id {
        Id::unique(("bp-view-layout-only", self.visit.owner, self.visit.game, self.visit.opened, self.generation, row))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    text: String,
    section: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct LocalView {
    pub(super) buttons: client::pads::LocalButtonObservation,
    pub(super) handheld: Option<client::pads::SdlOdinSourceObservation>,
    pub(super) transport: Option<client::pads::transport_origin::Observation>,
}
impl LocalView {
    // Recheck the source at paint: a vanished physical lease never falls
    // through to a virtual, unknown or same-name chassis.
    fn physical_diagram(&self) -> Option<client::pads::LocalButtonOrigin> {
        client::pads::local_button_origin(self.handheld.as_ref(), self.transport)
    }
}
// Both observation equalities compare only the monotonic sample and token identity.
impl Eq for LocalView {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ViewLayoutSnapshot {
    key: Id,
    wake: Option<InputStamp>,
    choice: BindingChoice,
    rows: Vec<Row>,
    // Only real saved preview/template/menu content, separate from internal
    // status diagnostics. Never shown for an unresolved Desktop surface.
    details: Vec<Row>,
    document: Option<DocumentView>,
    // Display provenance only for the authenticated resolved document; a
    // preview cache or a selected option alone cannot attest its source name.
    resolved_identity: Option<String>,
    // Only authenticated document digest; never a cache/preview digest.
    resolved_digest: Option<String>,
    saved_gyro: Option<SavedGyroView>,
    saved_commands: Option<super::SavedNativeCommands>,
    saved_rear: Option<EffectiveRearView>,
    rear_status: super::RearViewReadback,
    source_read: Option<super::ReadState>,
    rear_device: Option<String>,
    rear_retired: bool,
    pad_input: bool,
    browse_available: bool,
    local_buttons: Option<LocalView>,
    // Passive name from the current device observation, never a layout witness.
    observed_device: Option<String>,
    // Actual parsed saved explicit source only. Never a resolved/runtime
    // receipt, and never a Desktop or Auto/Workshop substitution.
    preview_document: Option<DocumentView>,
    preview_identity: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ViewSurface {
    #[default]
    Gamepad,
    Desktop,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ViewSelection {
    pub(super) surface: ViewSurface,
    pub(super) group: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentBinding {
    // Only a raw, authored VDF input can attest a physical trackpad gesture.
    // Mode, action and unknown rows may still carry useful display text.
    pad_icon: Option<ConfiguratorIcon>,
    // Parsed machine provenance, not a localized/truncated label or row index.
    focus_key: Option<Id>,
    source: String,
    input: String,
    label: String,
    control: Option<Control>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentGroup {
    title: String,
    // None for a non-preset mapping/unknown group, not an invented action set.
    is_layer: Option<bool>,
    mapping_uncertain: bool,
    bindings: Vec<DocumentBinding>,
}

impl DocumentGroup {
    fn caption(&self) -> String {
        match self.is_layer {
            Some(true) => format!("{}: {}", t!("Action layer"), self.title),
            Some(false) => format!("{}: {}", t!("Action set"), self.title),
            None => self.title.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthoredDevice {
    Deck,
    Xbox,
    PlayStation,
    Nintendo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentView {
    focus_key: Id,
    kind: Option<AuthoredDevice>,
    controller_type: String,
    groups: Vec<DocumentGroup>,
    // Machine preset names and positions, not localized titles. Synthetic
    // override/mapping groups have no corresponding preset identity.
    preset_keys: Vec<Option<(usize,String)>>,
    gamepad_groups: Vec<usize>,
    desktop_group: Option<usize>,
}

fn binding_caption(value: &str) -> String {
    super::super::summary_caption(value).trim().to_owned()
}

fn binding_label(command: &str) -> String {
    let Some(output) = Output::parse(command) else {
        let raw = binding_caption(command);
        if raw.is_empty() { return raw; }
        // Never render unsupported syntax as a known binding merely because
        // its authored text happens to match a typed output's display label.
        return format!("{}: {raw}", t!("Unknown"));
    };
    // Localize only the typed empty output; raw identity and other machine captions stay intact.
    if matches!(output, Output::Unassigned) {
        return t!("Unassigned").to_owned();
    }
    let machine = binding_caption(&output.display_label());
    if matches!(output, Output::Native(..))
        && let Some(caption) = command.split(',').nth(1).and_then(metadata_caption)
    {
        // A VDF can supply a human display label after its native command.
        // Keep the exact command visible too; a bare token is not a label.
        return format!("{caption} · {machine}");
    }
    machine
}

fn activator_caption(kind: &str, multiple: bool) -> Option<String> {
    let label = match kind.to_ascii_lowercase().as_str() {
        "press" | "regular_press" | "full_press" if !multiple => return None,
        "press" | "regular_press" | "full_press" => t!("Regular press"),
        "long_press" => t!("Button Hold"),
        "double_press" => t!("Double press"),
        "start_press" => t!("Start press"),
        "release_press" => t!("Release press"),
        _ => return metadata_caption(kind),
    };
    Some(label.to_owned())
}

impl DocumentView {
    fn from_document(doc: &LayoutDocument) -> Self {
        let mappings = doc.mappings();
        let controller_type = binding_caption(mappings.str("controller_type").unwrap_or_default());
        // Obj::str returns the first matching key. A second declaration,
        // including a differently cased key or a non-string, is ambiguous.
        // Do not classify using the sanitized display caption or a live pad.
        let mut types = mappings.iter().filter(|(key, _)| key.eq_ignore_ascii_case("controller_type"));
        let kind = match (types.next().and_then(|(_, value)| value.as_str()), types.next()) {
            (Some("controller_neptune" | "controller_steamdeck"), None) => Some(AuthoredDevice::Deck),
            (Some("controller_xboxone" | "controller_xbox360"), None) => Some(AuthoredDevice::Xbox),
            (Some("controller_ps4" | "controller_ps5"), None) => Some(AuthoredDevice::PlayStation),
            (Some("controller_switch_pro"), None) => Some(AuthoredDevice::Nintendo),
            _ => None,
        };
        let mut definitions = std::collections::HashMap::new();
        let mut duplicate_ids = std::collections::HashSet::new();
        for (_, value) in mappings.iter().filter(|(key, _)| key.eq_ignore_ascii_case("group")) {
            if let Some(group) = value.as_obj() {
                if let Some(id) = group.str("id") {
                    if definitions.insert(id, group).is_some() { duplicate_ids.insert(id); }
                }
            }
        }
        // The strict existing validator verifies base preset machine keys,
        // duplicate IDs/names/definitions and excludes layers. We never use a
        // localized caption or title to infer Desktop.
        let verified = doc.editable_action_sets().ok();
        let mut desktop_candidates = Vec::new();
        let mut gamepad_groups = Vec::new();
        let raw = doc.write();
        let focus_key = Id::new(("view-layout-document", &raw));
        let (_, summaries) = client::parse_vdf_summary(&raw);
        let mut groups = Vec::new();
        let mut preset_keys = Vec::new();
        for (index, preset) in mappings.iter().filter(|(key, _)| key.eq_ignore_ascii_case("preset"))
            .filter_map(|(_, value)| value.as_obj()).enumerate()
        {
            let name = preset.str("name").unwrap_or_default();
            let summary = summaries.get(index).filter(|set| set.name == name);
            let title = summary
                .and_then(|set| metadata_caption(&set.title)).or_else(|| metadata_caption(name))
                .unwrap_or_else(|| format!("{} {}", t!("Game actions"), index + 1));
            let mut bindings = Vec::new();
            let source_maps = preset.iter().filter(|(key, _)|
                key.eq_ignore_ascii_case("group_source_bindings")).count();
            let sources = preset.obj("group_source_bindings").filter(|_| source_maps == 1);
            let mut source_counts = std::collections::HashMap::new();
            for (id, _) in sources.into_iter().flat_map(|o| o.iter()) {
                *source_counts.entry(id).or_insert(0usize) += 1;
            }
            // Distinct group ids can both claim the same physical pad. Neither
            // is evidence for its active mode or buttons. Inactive refs do not conflict.
            let mut pad_sources = std::collections::HashMap::new();
            for (_, raw) in sources.into_iter().flat_map(|o| o.iter()) {
                let mut words = raw.as_str().unwrap_or_default().split_whitespace();
                if let Some(pad @ ("left_trackpad" | "right_trackpad")) = words.next()
                    && words.next() == Some("active")
                {
                    *pad_sources.entry(pad).or_insert(0usize) += 1;
                }
            }
            let mut mapping_uncertain = source_maps > 1 || source_counts.values().any(|&count| count > 1);
            for (id, raw) in sources.into_iter().flat_map(|o| o.iter()) {
                let mut words = raw.as_str().unwrap_or_default().split_whitespace();
                let Some(source) = words.next() else { mapping_uncertain = true; continue };
                if words.next() != Some("active") { continue; }
                // A duplicate definition/reference cannot attest where this
                // command belongs. Do not project either candidate.
                if source_counts.get(id) != Some(&1) || duplicate_ids.contains(id) || words.next().is_some()
                    || pad_sources.get(source).is_some_and(|&count| count > 1) {
                    mapping_uncertain = true;
                    continue;
                }
                let Some(group) = definitions.get(id) else { mapping_uncertain = true; continue; };
                if let Some(actions) = group.obj("gameactions") {
                    for (set, action) in actions.iter().filter_map(|(set, v)| Some((set, v.as_str()?))) {
                        bindings.push(DocumentBinding { pad_icon: None, focus_key: Some(Id::new(("action", id, source, set, action))),
                            source: binding_caption(source),
                            input: binding_caption(group.str("mode").unwrap_or_default()),
                            label: format!("{} · {}", binding_caption(set), binding_caption(action)),
                            control: Control::from_steam(source, "") });
                    }
                } else if let Some(mode) = group.str("mode").filter(|mode| !mode.trim().is_empty()) {
                    if matches!(source, "left_joystick" | "right_joystick" | "gyro" | "left_trackpad" | "right_trackpad") {
                        bindings.push(DocumentBinding { pad_icon: None, focus_key: Some(Id::new(("mode", id, source, mode))),
                            source: binding_caption(source), input: String::new(),
                            label: match (source, mode) {
                                ("left_trackpad" | "right_trackpad", "relative_mouse") => format!("{} · {mode}", t!("As Mouse")),
                                ("left_trackpad" | "right_trackpad", "absolute_mouse") => format!("{} · {mode}", t!("Mouse")),
                                ("left_trackpad" | "right_trackpad", "scrollwheel") => format!("{} · {mode}", t!("Scroll wheel")),
                                _ => binding_caption(mode),
                            }, control: Control::from_steam(source, "") });
                    }
                }
                for (input, value) in group.obj("inputs").into_iter().flat_map(|o| o.iter()) {
                    let Some(activators) = value.as_obj().and_then(|o| o.obj("activators")) else { continue; };
                    let commands: Vec<_> = activators.iter().filter_map(|(kind, act)| {
                        let outputs: Vec<_> = act.as_obj()?.obj("bindings")?.iter()
                            .filter_map(|(key, value)| value.as_str().filter(|_| key.eq_ignore_ascii_case("binding")))
                            .filter_map(|raw| {
                                let label = binding_label(raw);
                                (!label.is_empty()).then_some((raw, label))
                            }).collect();
                        (!outputs.is_empty()).then(|| {
                            let raw: Vec<_> = outputs.iter().map(|(raw, _)| *raw).collect();
                            let key = Id::new(("binding", id, source, input, kind, raw));
                            // Display each equivalent output once within this activator.
                            // Keep the complete authored sequence in its focus identity;
                            // repeated binding keys in the actual document are untouched.
                            // Different timing/activator rows and native display captions
                            // remain separate; unsupported raw text is never a typed key.
                            let mut known = std::collections::BTreeSet::new();
                            let mut unknown = std::collections::BTreeSet::new();
                            let captions: Vec<_> = outputs.iter().filter_map(|(raw, label)| {
                                let fresh = match Output::parse(raw) {
                                    Some(output) => known.insert((output, label.as_str())),
                                    None => unknown.insert(*raw),
                                };
                                fresh.then_some(label.as_str())
                            }).collect();
                            (kind, captions.join(" + "), key)
                        })
                    }).collect();
                    let multiple = commands.len() > 1;
                    for (kind, chord, key) in commands {
                        // Do not turn distinct press timings into a single chord.
                        let label = if let Some(kind) = activator_caption(kind, multiple) {
                            format!("{kind} · {chord}")
                        } else { chord };
                        bindings.push(DocumentBinding { pad_icon: trackpad_input_icon(source, input), focus_key: Some(key),
                            source: binding_caption(source), input: binding_caption(input),
                            label, control: Control::from_steam(source, input) });
                    }
                }
            }
            let group_index = groups.len();
            if name.eq_ignore_ascii_case("Desktop") {
                let unique_base = verified.as_ref().is_some_and(|keys| keys.iter().any(|(key,_)| key == name));
                let defined = mappings.obj("actions").is_some_and(|actions|
                    actions.iter().any(|(key,value)| key == name && value.as_obj().is_some()));
                desktop_candidates.push((group_index, unique_base && defined && source_maps == 1 && !mapping_uncertain && !bindings.is_empty()));
            } else {
                gamepad_groups.push(group_index);
            }
            preset_keys.push(summary.filter(|set|!set.is_layer && !name.is_empty()
                && summaries.iter().filter(|other|other.name==name).count()==1)
                .map(|_|(index,name.to_owned())));
            groups.push(DocumentGroup { title, is_layer: summary.map(|set| set.is_layer), mapping_uncertain, bindings });
        }
        // Overrides have their own stored scope, not an invented binding in
        // each native preset. Keep separate so set changes never mix inputs.
        let overrides: Vec<_> = doc.overrides().map(|(control, output)| {
            let (source, input) = control.steam();
            DocumentBinding { pad_icon: None, focus_key: Some(Id::new(("override", source, input, output.display_label()))),
                source: source.into(), input: input.into(), label: if matches!(output, Output::Unassigned) { t!("Unassigned").to_owned() } else { output.display_label() }, control: Some(control) }
        }).collect();
        if !overrides.is_empty() {
            gamepad_groups.push(groups.len());
            preset_keys.push(None);
            groups.push(DocumentGroup { title: t!("Mappings").into(), is_layer: None, mapping_uncertain: false, bindings: overrides });
        }
        // An empty document (e.g. the built-in Gamepad file has no explicit
        // overrides) does not attest any preset or effective base binding.
        // Keep a real explicitly declared empty preset, but do not synthesize
        // an empty Mappings group that would suppress Browse and imply a layout.
        let desktop_group = match desktop_candidates.as_slice() {
            [(index, true)] => Some(*index),
            _ => None,
        };
        Self { focus_key, kind, controller_type, groups, preset_keys, gamepad_groups, desktop_group }
    }

    fn group_index(&self, selection:ViewSelection)->Option<usize>{
        match selection.surface {
            ViewSurface::Desktop if selection.group == 0 => self.desktop_group,
            ViewSurface::Desktop => None,
            ViewSurface::Gamepad => self.gamepad_groups.get(selection.group).copied(),
        }
    }

    fn group(&self, selection: ViewSelection) -> Option<&DocumentGroup> {
        self.groups.get(self.group_index(selection)?)
    }

    fn preset_key(&self,selection:ViewSelection)->Option<&(usize,String)>{
        self.preset_keys.get(self.group_index(selection)?)?.as_ref()
    }

    fn group_count(&self, surface: ViewSurface) -> usize {
        match surface {
            ViewSurface::Desktop => usize::from(self.desktop_group.is_some()),
            ViewSurface::Gamepad => self.gamepad_groups.len(),
        }
    }
}

/// Same exact file-backed choices whose saved editor preview is eligible.
pub(super) fn explicit_preview_choice(choice: &BindingChoice) -> bool {
    use client::{BindingChoice::*, TemplateChoice};
    matches!(choice, Custom(_) | Community(_) | LocalFile(_) | Template(TemplateChoice::Installed(_)))
}

// A supplied built-in preview must equal the actual compiled-in document.
// Never accept an editor cache, invented default, or same-title VDF as that
// source. This uses the existing enum-only read (no root/account/file lookup).
pub(super) fn exact_preview_document(choice: &BindingChoice, doc: &LayoutDocument, game: model::AppId) -> bool {
    explicit_preview_choice(choice) || matches!(choice, BindingChoice::Template(client::TemplateChoice::BuiltIn(_)))
        && client::binding_document(choice, std::path::Path::new(""), 0, game)
            .is_some_and(|builtin| builtin.write() == doc.write())
}

fn gyro_mode_caption(mode:ScopedGyroMode)->&'static str{
    match mode {
        ScopedGyroMode::Inherit=>t!("Inherit"),
        ScopedGyroMode::Off=>t!("Off"),
        ScopedGyroMode::AsMouse=>t!("As Mouse"),
        ScopedGyroMode::AsRightStick=>t!("As Right Stick"),
    }
}

impl ViewLayoutSnapshot {
    /// Capture the game's existing Aurora template, Steam Input choice and
    /// game-controller settings separately. A saved/locally readable layout
    /// is not an acknowledgment from the game bridge.
    #[cfg(test)]
    pub(super) fn from_snapshot(
        scope: ReadOnlyVisit,
        game_title: &str,
        saved_choice: &BindingChoice,
        local_doc: Option<&LayoutDocument>,
        stored_template: Option<&GameControllerLayout>,
        cfg: Option<&ViewConfig>,
        locale: &str,
    ) -> Option<Self> {
        Self::from_resolved_snapshot(scope, game_title, saved_choice, None, local_doc, stored_template, cfg, locale)
    }

    pub(super) fn from_resolved_snapshot(
        scope: ReadOnlyVisit,
        game_title: &str,
        saved_choice: &BindingChoice,
        resolved_document: Option<&LayoutDocument>,
        preview_document: Option<&LayoutDocument>,
        stored_template: Option<&GameControllerLayout>,
        cfg: Option<&ViewConfig>,
        locale: &str,
    ) -> Option<Self> {
        let id = scope.visit.game;
        if scope.visit.owner == 0 || id == 0 {
            return None;
        }
        let game_title = game_title.trim();
        let selected_source = match saved_choice {
            BindingChoice::Auto => t!("Automatic"),
            BindingChoice::Workshop(_) => t!("Workshop"),
            BindingChoice::Community(_) => t!("Community"),
            BindingChoice::Custom(_) | BindingChoice::LocalFile(_) => t!("Local layouts"),
            BindingChoice::Template(_) => t!("Template"),
        };
        let resolved_identity = resolved_document.map(|doc| {
            // The first label is the saved selection's type, not a claim about
            // the origin of an automatic resolution or a runtime receipt.
            doc.title().and_then(metadata_caption)
                .map_or_else(|| selected_source.to_owned(),
                    |name| format!("{selected_source} · {name}"))
        });
        let preview_source = preview_document.filter(|doc| resolved_document.is_none()
            && exact_preview_document(saved_choice, doc, id));
        let preview_projection = preview_source.map(DocumentView::from_document).filter(|preview|
            preview.gamepad_groups.iter().any(|&idx| preview.groups.get(idx)
                .is_some_and(|group| group.mapping_uncertain || !group.bindings.is_empty())));
        // Exact parsed provenance does not depend on having renderable bindings.
        // A mapping-free preview can still have a real title and named sets.
        let preview_identity = preview_source
            .map(|doc| doc.title().and_then(metadata_caption).map_or_else(
                || selected_source.to_owned(), |name| format!("{selected_source} · {name}")));
        let resolved_digest=resolved_document.map(|doc|{
            use sha2::{Digest,Sha256};
            format!("{:x}",Sha256::digest(doc.write().as_bytes()))
        });
        let mut out = Self { key: scope.back_id(), wake: scope.wake, choice: saved_choice.clone(), rows: Vec::new(),
            details: Vec::new(), document: resolved_document.map(DocumentView::from_document), resolved_identity,
            resolved_digest, saved_gyro:None, saved_commands:None, saved_rear:None, rear_status:super::RearViewReadback::Unknown, source_read:None,
            rear_device:None, rear_retired:false, pad_input:false, browse_available:false, local_buttons:None,
            observed_device:None,
            preview_document: preview_projection, preview_identity };
        out.section(format!("{} · {}", t!("Local layouts"), t!("Read-only")));
        out.row(if game_title.is_empty() { format!("#{id}") } else { format!("#{id} · {game_title}") });

        out.section(t!("Steam Input"));
        out.row(t!("Saved layout. Runtime bindings not verified."));
        out.row(selected_source);
        let local_doc = resolved_document.or_else(|| {
            // Only the authenticated cold resolver may associate a document
            // with Auto or Workshop; editor preview caches never do that.
            if matches!(saved_choice, BindingChoice::Auto | BindingChoice::Workshop(_)) {
                None
            } else {
                preview_document
            }
        });
        if resolved_document.is_none() && local_doc.is_some() {
            out.row(super::layout_unresolved());
            out.section(t!("Preview"));
        }
        let mut detail_start = out.rows.len();
        match local_doc {
            None => out.row(super::layout_unresolved()),
            Some(doc) => {
                if let Some(name) = doc.title().and_then(metadata_caption) {
                    out.row(name);
                    if out.preview_identity.is_some() {
                        // The Gamepad preview header already paints this identity.
                        detail_start = out.rows.len();
                    }
                }
                if let Some(author) = doc.mappings().str("author_name")
                    .or_else(|| doc.mappings().str("author"))
                    .or_else(|| doc.mappings().str("creator_name"))
                    .and_then(metadata_caption)
                    .filter(|name| !name.chars().all(|c| c.is_ascii_digit()))
                {
                    out.row(format!("{} · {author}", t!("Author")));
                }
                let native_count = doc.native_actions().len();
                if native_count > 0 {
                    out.row(format!("{} · {native_count}", t!("Game actions")));
                }
                if resolved_document.is_none() && (preview_source.is_some() || native_count > 0) {
                    // A named preset is real even if it contributes no bindings.
                    // Only show parsed sets/layers, not guessed default contexts.
                    let (_, sets) = client::parse_vdf_summary(&doc.write());
                    for set in sets {
                        if let Some(title) = metadata_caption(&set.title).or_else(|| metadata_caption(&set.name)) {
                            let kind = if set.is_layer { t!("Action layer") } else { t!("Action set") };
                            out.section(format!("{kind}: {title}"));
                        }
                        for (group, control, actions) in set.bindings {
                            if !actions.is_empty() {
                                let source = metadata_caption(&control).or_else(|| metadata_caption(&group));
                                let values = actions.iter().filter_map(|s| metadata_caption(s))
                                    .collect::<Vec<_>>().join(" + ");
                                if let Some(source) = source.filter(|_| !values.is_empty()) {
                                    out.row(format!("{source}  →  {values}"));
                                }
                            }
                        }
                    }
                }
                let legacy = doc.legacy_map();
                if resolved_document.is_none() && !legacy.0.is_empty() {
                    out.section(t!("Mappings"));
                    for (control, outputs) in legacy.0 {
                        for (slot, part) in outputs.chunks(4).enumerate() {
                            let values = part.iter().map(client::Output::display_label).collect::<Vec<_>>().join(" + ");
                            let name = control.name();
                            let ordinal = if outputs.len() > 4 { format!(" · {}", slot + 1) } else { String::new() };
                            out.row(format!("{name}{ordinal}  →  {values}"));
                        }
                    }
                } else if resolved_document.is_none() && native_count == 0 {
                    out.row(format!("{} · 0", t!("Mappings")));
                }
            }
        }

        if resolved_document.is_none() && preview_source.is_some() && out.preview_document.is_none() {
            // Unprojectable/legacy preview stays an explicitly labeled text
            // fallback. A real selectable group uses its own command rows
            // instead of flattening every other action set beneath it.
            if out.preview_identity.is_none() {
                out.details.push(Row { section: true, text: t!("Preview").into() });
            }
            out.details.extend(out.rows[detail_start..].iter().cloned());
        }
        let template_start = out.rows.len();
        out.section(t!("Template"));
        // A saved per-game template and its overrides are different from
        // client::BindingChoice::Template and from a runtime applied VDF.
        if let Some(template) = stored_template.filter(|tpl| tpl.app_id == id) {
            out.row(template.template_id.name(locale));
            if let Some(name) = &template.custom_name {
                out.row(name.as_str());
            }
            for binding in template.effective_bindings() {
                let source = binding.source.label(locale);
                let mut value = mode_label(binding.mode).to_owned();
                if let Some(action) = binding.click_action {
                    value.push_str(&format!(" · {action}"));
                }
                if let Some(percent) = binding.sensitivity_percent {
                    value.push_str(&format!(" · {percent}%"));
                }
                out.row(format!("{source}  →  {value}"));
            }
        } else {
            // get(id), not layout_for(id): a synthesized default must not be
            // described as selected or data from a different game displayed.
            out.row(t!("Unavailable"));
        }
        if stored_template.is_some_and(|tpl| tpl.app_id == id) {
            out.details.push(Row { section:false,text:t!("Saved layout. Runtime bindings not verified.").into() });
            out.details.extend(out.rows[template_start..].iter().cloned());
        }
        let radial_start = out.rows.len();
        out.section(t!("Radial menu"));
        if let Some(cfg) = cfg { out.virtual_menu(&cfg.radial_menu); } else { out.row(t!("Unknown")); }
        if cfg.is_some_and(|c| c.radial_menu.enabled && !c.radial_menu.slots.is_empty()) {
            out.details.extend(out.rows[radial_start..].iter().cloned());
        }
        let touch_start = out.rows.len();
        out.section(t!("Touch menu"));
        if let Some(cfg) = cfg { out.virtual_menu(&cfg.touch_menu); } else { out.row(t!("Unknown")); }
        if cfg.is_some_and(|c| c.touch_menu.enabled && !c.touch_menu.slots.is_empty()) {
            out.details.extend(out.rows[touch_start..].iter().cloned());
        }
        Some(out)
    }

    pub(super) fn matches(&self, current: ReadOnlyVisit, choice: &BindingChoice) -> bool {
        self.key == current.back_id() && self.wake == current.wake && &self.choice == choice
    }

    fn displayed_document(&self, selection: ViewSelection) -> Option<&DocumentView> {
        self.document.as_ref().or_else(|| {
            (selection.surface == ViewSurface::Gamepad).then_some(self.preview_document.as_ref()).flatten()
        })
    }

    pub(super) fn group_count(&self, selection: ViewSelection) -> usize {
        self.displayed_document(selection).map_or(0, |doc| doc.group_count(selection.surface))
    }

    pub(super) fn same_selected_group(&self, other: &Self, selection: ViewSelection) -> bool {
        // Equality of the actual title/bindings/layer, not just a reused
        // index. An asynchronous read may replace the preset list.
        if self.choice != other.choice || self.resolved_identity != other.resolved_identity
            || self.resolved_digest != other.resolved_digest || self.preview_identity != other.preview_identity
            || self.source_read != other.source_read {
            return false;
        }
        match (self.displayed_document(selection),other.displayed_document(selection)) {
            (Some(left),Some(right)) => left.kind == right.kind
                && left.controller_type == right.controller_type
                && left.preset_key(selection) == right.preset_key(selection)
                && left.group(selection) == right.group(selection),
            (None,None) => self.local_buttons.as_ref().and_then(LocalView::physical_diagram)
                == other.local_buttons.as_ref().and_then(LocalView::physical_diagram)
                && self.local_buttons.as_ref().and_then(|local|local.buttons.buttons())
                == other.local_buttons.as_ref().and_then(|local|local.buttons.buttons()),
            _ => false,
        }
    }

    pub(super) fn shoulder_target(&self, selection: ViewSelection, delta: isize) -> ViewSelection {
        let count = self.group_count(selection);
        if count <= 1 { return selection; }
        ViewSelection { group: (selection.group as isize + delta).rem_euclid(count as isize) as usize, ..selection }
    }

    pub(super) fn set_gyro_readback(&mut self, readback:Option<SavedGyroView>){
        self.saved_gyro=readback.filter(|_|self.resolved_digest.is_some());
    }

    pub(super) fn set_saved_commands(&mut self, commands: Option<super::SavedNativeCommands>) {
        // ReadUnavailable retires the original authoritative receipt until a
        // fresh visit/read. Do not resurrect it on an otherwise identical frame.
        self.saved_commands = commands.filter(|saved| !self.rear_retired
            && self.source_read == Some(super::ReadState::Ready)
            && self.resolved_digest.as_ref() == Some(&saved.digest) && self.choice == saved.choice);
    }

    fn command_group(&self, scope: ReadOnlyVisit, selection: ViewSelection,
        group: Option<&DocumentGroup>) -> Option<DocumentGroup> {
        let bank = self.saved_commands.as_ref()?;
        if selection.surface != ViewSurface::Gamepad || self.source_read != Some(super::ReadState::Ready)
            || !self.matches(scope, &bank.choice) || (scope.visit.owner, scope.visit.game) != (bank.owner, bank.game)
            || self.resolved_digest.as_ref() != Some(&bank.digest)
            || self.document.as_ref()?.preset_key(selection) != Some(&bank.preset) { return None; }
        let mut result = group?.clone();
        for (&source, program) in &bank.programs {
            let (control, machine, gesture, physical) = native_location(source);
            for cmd in &program.commands {
                let trigger = super::native_activator_label(cmd.activator);
                let timing = super::native_activator_timing(cmd.activator)
                    .map_or_else(String::new, |ms| format!(" ({ms} ms)"));
                let outputs = std::iter::once(cmd.target).chain(cmd.subcommands.iter().copied())
                    .map(|target| target.label()).collect::<Vec<_>>().join(" + ");
                let label = format!("{} · {physical} · {trigger}{timing} → {outputs}", t!("Local override (saved)"));
                result.bindings.push(DocumentBinding {
                    pad_icon: trackpad_input_icon(machine, gesture),
                    focus_key: Some(Id::new(("native-saved-command", bank.key, source as u8, cmd.id, &label))),
                    source: machine.into(), input: String::new(), label, control,
                });
            }
        }
        Some(result)
    }

    pub(super) fn set_rear_readback(&mut self, readback: Option<EffectiveRearView>) {
        self.saved_rear = None;
        let Some(view) = readback.filter(|view| view.device_key.as_ref().is_none_or(|key|!key.is_empty())
            && match (view.digest.as_ref(), view.preset.as_ref()) {
                (Some(digest), Some(_)) => view.device_key.is_some() && self.resolved_digest.as_ref() == Some(digest),
                (None, None) => self.choice == BindingChoice::Auto && self.resolved_digest.is_none()
                    && self.preview_identity.is_none(),
                _ => false,
            }) else { return; };
        if self.rear_device.as_ref().zip(view.device_key.as_ref()).is_some_and(|(before,current)| before != current) {
            // A real device replacement requires a new same-source visit/read,
            // not a carry-over of the old bank even in an A→B→A sequence.
            self.rear_retired = true;
        }
        if self.rear_retired { return; }
        if view.device_key.is_some() { self.rear_device=view.device_key.clone(); }
        self.saved_rear = Some(view);
    }

    pub(super) fn set_rear_status(&mut self, source:Option<super::ReadState>, status:super::RearViewReadback) {
        self.source_read=source;
        if status==super::RearViewReadback::ReadUnavailable {
            // An unavailable authoritative read cannot resurrect a former
            // same-valued bank on this visit. A fresh reopen/read is required.
            self.saved_rear=None;
            self.rear_retired=true;
        }
        self.rear_status=if status==super::RearViewReadback::SavedUnverified && self.saved_rear.is_none() {
            super::RearViewReadback::ScopeUnavailable
        } else { status };
    }

    pub(super) fn set_source_read(&mut self, source:Option<super::ReadState>) {
        self.source_read=source;
    }

    fn unresolved_caption(&self, surface:ViewSurface) -> &'static str {
        match (self.source_read,surface) {
            (Some(super::ReadState::Failed),_) => t!("Source layout unavailable"),
            (Some(super::ReadState::Checking),_) => t!("Checking layout"),
            (Some(super::ReadState::Missing | super::ReadState::Ready),ViewSurface::Desktop) => t!("No desktop mapping"),
            (Some(super::ReadState::Missing),ViewSurface::Gamepad) => t!("No source layout"),
            (Some(super::ReadState::Ready),ViewSurface::Gamepad) if self.document.is_some() => t!("No binding"),
            _ => super::layout_unresolved(),
        }
    }

    fn rear_status_caption(&self,surface:ViewSurface)->Option<&'static str>{
        if surface!=ViewSurface::Gamepad{return None;}
        match self.rear_status {
            super::RearViewReadback::Unknown=>None,
            super::RearViewReadback::NotSaved=>Some(t!("Not saved")),
            super::RearViewReadback::ReadUnavailable=>Some(t!("Readback unavailable")),
            super::RearViewReadback::SavedUnverified=>Some(t!("Saved layout. Runtime bindings not verified.")),
            super::RearViewReadback::ScopeUnavailable=>Some(t!("Source layout unavailable")),
        }
    }

    pub(super) fn set_local_buttons(&mut self, value: Option<LocalView>) { self.local_buttons = value; }

    pub(super) fn set_observed_device(&mut self, value: Option<&str>) {
        // This is metadata only, never part of current source/owner proof.
        // Bound the displayed name and remove control/directional markers.
        self.observed_device = value.and_then(metadata_caption).map(|label|
            label.chars().take(96).collect::<String>());
    }

    fn may_show_local_buttons(&self, selection: ViewSelection) -> bool {
        selection.surface == ViewSurface::Gamepad && self.choice == BindingChoice::Auto
            && self.source_read == Some(super::ReadState::Missing)
            && self.document.is_none() && self.preview_document.is_none() && self.preview_identity.is_none()
    }

    pub(super) fn set_pad_input(&mut self, pad: bool) { self.pad_input = pad; }
    pub(super) fn set_browse_available(&mut self, available:bool) {self.browse_available=available;}

    // A short gap in the device proof may preserve *only* a genuinely empty
    // read-only sheet. No saved template/config, preview, or prior device
    // projection may come across that gap.
    pub(super) fn device_neutral_empty(&self) -> bool {
        self.document.is_none() && self.preview_document.is_none()
            && self.resolved_identity.is_none() && self.resolved_digest.is_none()
            && self.preview_identity.is_none() && self.details.is_empty()
            && self.saved_gyro.is_none() && self.saved_rear.is_none() && self.rear_device.is_none() && self.local_buttons.is_none()
    }

    // Only a genuine parsed source and its selected group can own the
    // diagram. An explicitly empty group still belongs to that source;
    // a partial rear bank or a missing/failed source does not.
    pub(super) fn has_source_mapping(&self,selection:ViewSelection)->bool {
        self.displayed_document(selection).and_then(|doc|doc.group(selection)).is_some()
    }
    pub(super) fn can_browse(&self,selection:ViewSelection)->bool {
        self.browse_available && self.source_read!=Some(super::ReadState::Checking)
            && !self.has_source_mapping(selection)
    }

    pub(super) fn empty_presentation(&self, selection: ViewSelection) -> Option<(&'static str, bool)> {
        (!self.has_source_mapping(selection))
            .then(|| (self.unresolved_caption(selection.surface), self.can_browse(selection)))
    }

    // Never overwrite an actual parsed VDF command with Aurora's stored
    // mapping. A saved bank is independently identified and labeled.
    fn rear_group(&self, selection: ViewSelection, group: Option<&DocumentGroup>) -> Option<DocumentGroup> {
        if selection.surface != ViewSurface::Gamepad { return None; }
        let view = self.saved_rear.as_ref()?;
        let exact = match (&view.digest, &view.preset) {
            (Some(digest), Some(preset)) => self.resolved_digest.as_ref() == Some(digest)
                && self.document.as_ref().and_then(|doc| doc.preset_key(selection)) == Some(preset)
                && group.is_some(),
            (None, None) => self.choice == BindingChoice::Auto && self.resolved_digest.is_none()
                && self.preview_identity.is_none() && group.is_none() && selection.group == 0,
            _ => false,
        };
        if !exact { return None; }
        let mut merged = group.cloned().unwrap_or_else(|| DocumentGroup {
            title: t!("Saved").into(), is_layer: None, mapping_uncertain: true, bindings: Vec::new(),
        });
        // A partially witnessed overlay must not turn an unobserved key into
        // an apparent effective Unassigned binding. Preserve explicit VDF rows.
        merged.mapping_uncertain |= view.labels.iter().any(|label| label.as_ref().is_none_or(|v| v.trim().is_empty()));
        for (index,(control,label)) in [Control::L4, Control::R4, Control::L5, Control::R5].into_iter().zip(&view.labels).enumerate() {
            if let Some(label) = label.as_deref().filter(|label| !label.trim().is_empty())
                .or_else(||view.unsupported[index].then(||t!("Unsupported"))) {
                merged.bindings.push(DocumentBinding {
                    pad_icon: None,
                    focus_key: Some(Id::new(("saved-rear", view.device_key.as_deref(),
                        control.name(), label, view.unsupported[index]))),
                    source: control.name().into(), input: String::new(),
                    label: format!("{}: {label}", t!("Saved")), control: Some(control),
                });
            }
        }
        Some(merged)
    }

    /// Keep the actual source binding and Aurora's saved overlay distinct:
    /// never alter the diagram's source commands, and never show another
    /// preset's override merely because a caption or ordinal looks alike.
    fn gyro_readback_rows(&self,scope:ReadOnlyVisit,selection:ViewSelection)->Vec<Row>{
        if !client::STANDALONE_ARM && self.saved_gyro.is_none(){return vec![];}
        let Some(digest)=self.resolved_digest.as_deref()else{return vec![]};
        let Some(doc)=self.document.as_ref()else{return vec![]};
        let Some((index,name))=doc.preset_key(selection)else{return vec![]};
        let projection=self.saved_gyro.as_ref().filter(|projection|
            projection.matches_preset(scope.visit.owner,scope.visit.game,&self.choice,digest,*index,name));
        let Some(group)=doc.group(selection)else{return vec![]};
        let mut labels:Vec<_>=group.bindings.iter().filter(|binding|binding.control==Some(Control::Gyro))
            .map(|binding|if binding.input.is_empty(){binding.label.clone()}else{format!("{} · {}",binding.input,binding.label)}).collect();
        if group.mapping_uncertain {labels.push(t!("Unknown").into());}
        if labels.is_empty(){labels.push(t!("No binding").into());}
        let mut rows=vec![
            Row{text:format!("{} · {}",t!("Gyro"),t!("Source layout")),section:true},
            Row{text:labels.join(" / "),section:false},
            Row{text:format!("{} · {}",t!("Gyro"),t!("Local override (saved)")),section:true},
        ];
        let Some(projection)=projection else{
            rows.push(Row{text:t!("Unavailable").into(),section:false});
            return rows;
        };
        let direct=projection.direct;
        let stored_mode=direct.map_or(ScopedGyroMode::Inherit,|t|t.gyro_mode);
        if direct.is_none() && projection.inherited_device.is_none(){
            rows.push(Row{text:t!("No saved override").into(),section:false});
        }else{
            let mode=if stored_mode==ScopedGyroMode::Inherit{
                let inherited=projection.inherited_device.map(gyro_mode_caption).unwrap_or(t!("Follow global"));
                format!("{} · {}",t!("Inherit"),inherited)
            }else{gyro_mode_caption(stored_mode).into()};
            rows.push(Row{text:format!("{}: {}",t!("Gyro behavior"),mode),section:false});
            rows.push(Row{text:format!("{}: {}",t!("Activation"),activation_label(direct.and_then(|t|t.gyro_gate))),section:false});
        }
        rows
    }

    fn row(&mut self, text: impl Into<String>) {
        self.rows.push(Row { text: text.into(), section: false });
    }

    fn section(&mut self, text: impl Into<String>) {
        self.rows.push(Row { text: text.into(), section: true });
    }

    fn virtual_menu(&mut self, menu: &ViewMenu) {
        if !menu.enabled {
            self.row(t!("Off"));
            return;
        }
        if menu.slots.is_empty() {
            self.row(t!("Unavailable"));
            return;
        }
        for (index, label) in menu.slots.iter().take(8).enumerate() {
            self.row(format!("{}  ·  {label}", index + 1));
        }
    }
}

fn metadata_caption(value: &str) -> Option<String> {
    let text = super::super::summary_caption(value);
    let trimmed = text.trim();
    (!trimmed.is_empty() && !trimmed.starts_with('#')).then(|| trimmed.to_owned())
}

fn mode_label(mode: BindingMode) -> &'static str {
    match mode {
        BindingMode::JoystickMove => t!("Movement"),
        BindingMode::JoystickCamera => t!("Camera"),
        BindingMode::AsMouse => t!("Mouse"),
        BindingMode::DirectionalPad => t!("D-Pad"),
        BindingMode::WasdKeys => "WASD",
        BindingMode::ArrowKeys => t!("Arrow keys"),
        BindingMode::StandardFaceButtons => "Xbox (ABXY)",
        BindingMode::NintendoSwappedFaceButtons => "Nintendo (BAYX)",
        BindingMode::KeyboardActions => t!("Keyboard"),
        BindingMode::BrowserShortcuts => t!("Browser shortcuts"),
        BindingMode::BrowserNavigation => t!("Browser navigation"),
        BindingMode::MouseClicks => t!("Mouse buttons"),
        BindingMode::ScrollWheel => t!("Scroll wheel"),
        BindingMode::AnalogTriggers => t!("Triggers"),
        BindingMode::ShoulderButtons => t!("Bumpers"),
        BindingMode::GripModifiers => t!("Grip modifiers"),
        BindingMode::GyroAsMouse => t!("Gyro as mouse"),
        BindingMode::GyroAsJoystick => t!("Gyro as joystick"),
        BindingMode::SystemMenu => t!("System menu"),
        BindingMode::GameNativeDefault => t!("Game actions"),
        BindingMode::Disabled => t!("Disabled"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ViewLayoutIntent {
    Back,
    Browse,
    SelectSurface(ViewSurface),
    SelectGroup(usize, bool),
}

fn trackpad_input_icon(source: &str, input: &str) -> Option<ConfiguratorIcon> {
    use ConfiguratorIcon as I;
    let left = match source {
        "left_trackpad" => true, "right_trackpad" => false, _ => return None,
    };
    Some(match input {
        "click" => if left { I::TrackpadClickLeft } else { I::TrackpadClickRight },
        "touch" => if left { I::TrackpadTouchLeft } else { I::TrackpadTouchRight },
        "dpad_north" => I::TrackpadUp(left), "dpad_south" => I::TrackpadDown(left),
        "dpad_west" => I::TrackpadLeft(left), "dpad_east" => I::TrackpadRight(left),
        _ => return None,
    })
}

// Placement and localized physical identity are one mapping. A generic
// single-surface pad never borrows a side-specific diagram position.
fn native_location(source: client::pads::NativeSource) -> (Option<Control>, &'static str, &'static str, String) {
    use client::pads::NativeSource::*;
    match source {
        LtFull => (Some(Control::LT), "left_trigger", "", t!("Left Trigger Full Pull").to_owned()),
        LtSoft => (Some(Control::LT), "left_trigger", "", t!("Left Trigger Soft Pull").to_owned()),
        RtFull => (Some(Control::RT), "right_trigger", "", t!("Right Trigger Full Pull").to_owned()),
        RtSoft => (Some(Control::RT), "right_trigger", "", t!("Right Trigger Soft Pull").to_owned()),
        LeftStickClick => (Some(Control::L3), "left_joystick", "", t!("Left Stick Click").to_owned()),
        LeftStickTouch => (Some(Control::LeftStick), "left_joystick", "", t!("Left Stick Touch").to_owned()),
        RightStickClick => (Some(Control::R3), "right_joystick", "", t!("Right Stick Click").to_owned()),
        RightStickTouch => (Some(Control::RightStick), "right_joystick", "", t!("Right Stick Touch").to_owned()),
        LeftStickRing => (Some(Control::LeftStick), "left_joystick", "", format!("{} · {}", t!("Left Stick"), t!("Outer Ring Command"))),
        RightStickRing => (Some(Control::RightStick), "right_joystick", "", format!("{} · {}", t!("Right Stick"), t!("Outer Ring Command"))),
        LeftPadClick => (None, "left_trackpad", "click", t!("Left Trackpad Click").to_owned()),
        LeftPadTouch => (None, "left_trackpad", "touch", t!("Left Trackpad Touch").to_owned()),
        LeftPadUp => (None, "left_trackpad", "dpad_north", t!("Left Trackpad Up").to_owned()),
        LeftPadDown => (None, "left_trackpad", "dpad_south", t!("Left Trackpad Down").to_owned()),
        LeftPadLeft => (None, "left_trackpad", "dpad_west", t!("Left Trackpad Left").to_owned()),
        LeftPadRight => (None, "left_trackpad", "dpad_east", t!("Left Trackpad Right").to_owned()),
        RightPadClick => (None, "right_trackpad", "click", t!("Right Trackpad Click").to_owned()),
        RightPadTouch => (None, "right_trackpad", "touch", t!("Right Trackpad Touch").to_owned()),
        RightPadUp => (None, "right_trackpad", "dpad_north", t!("Right Trackpad Up").to_owned()),
        RightPadDown => (None, "right_trackpad", "dpad_south", t!("Right Trackpad Down").to_owned()),
        RightPadLeft => (None, "right_trackpad", "dpad_west", t!("Right Trackpad Left").to_owned()),
        RightPadRight => (None, "right_trackpad", "dpad_east", t!("Right Trackpad Right").to_owned()),
        SinglePadClick => (None, "trackpad", "click", t!("Trackpad Click").to_owned()),
        SinglePadTouch => (None, "trackpad", "touch", t!("Trackpad Touch").to_owned()),
        SinglePadUp => (None, "trackpad", "dpad_north", t!("Trackpad Up").to_owned()),
        SinglePadDown => (None, "trackpad", "dpad_south", t!("Trackpad Down").to_owned()),
        SinglePadLeft => (None, "trackpad", "dpad_west", t!("Trackpad Left").to_owned()),
        SinglePadRight => (None, "trackpad", "dpad_east", t!("Trackpad Right").to_owned()),
    }
}

fn diagram_icon(binding: &DocumentBinding, device: SummaryDeviceKind) -> Option<(usize, ConfiguratorIcon)> {
    use ConfiguratorIcon as I;
    use SteamGlyph as G;
    use Control::*;
    let side = match binding.control {
        Some(LB) => (0, I::Glyph(G::Lb)),
        Some(LT) => (0, I::Glyph(G::Lt)),
        Some(Back) => (0, I::Glyph(G::View)),
        Some(RB) => (1, I::Glyph(G::Rb)),
        Some(RT) => (1, I::Glyph(G::Rt)),
        Some(Start) => (1, I::Glyph(G::Menu)),
        Some(L4 | L5) if device == SummaryDeviceKind::SteamDeck => (0, I::BackPaddle(if binding.control == Some(L4) { "L4" } else { "L5" })),
        Some(R4 | R5) if device == SummaryDeviceKind::SteamDeck => (1, I::BackPaddle(if binding.control == Some(R4) { "R4" } else { "R5" })),
        Some(Up) => (2, I::DpadUp),
        Some(Down) => (2, I::DpadDown),
        Some(Left) => (2, I::DpadLeft),
        Some(Right) => (2, I::DpadRight),
        Some(L3) => (3, I::Glyph(G::L3)),
        Some(LeftStick | LeftStickUp | LeftStickDown | LeftStickLeft | LeftStickRight) => (3, I::Glyph(G::LStick)),
        Some(R3) => (4, I::Glyph(G::R3)),
        Some(RightStick | RightStickUp | RightStickDown | RightStickLeft | RightStickRight) => (4, I::Glyph(G::RStick)),
        Some(A) => (5, I::Glyph(G::FaceConfirm)),
        Some(B) => (5, I::Glyph(G::FaceBack)),
        Some(X) => (5, I::Glyph(G::FaceX)),
        Some(Y) => (5, I::Glyph(G::FaceY)),
        None if device == SummaryDeviceKind::SteamDeck =>
            (usize::from(binding.source == "right_trackpad"), binding.pad_icon?),
        _ => return None,
    };
    Some(side)
}

fn document_callouts(group: &DocumentGroup, device: SummaryDeviceKind) -> [Vec<(ConfiguratorIcon, String)>; 6] {
    let mut labels: [Vec<_>; 6] = std::array::from_fn(|_| Vec::new());
    for binding in &group.bindings {
        if let Some((bucket, glyph)) = diagram_icon(binding, device) {
            // The raw input may borrow the document; only canonical names are static.
            let source = match binding.control {
                Some(control) => control.name(),
                None => binding.input.as_str(),
            };
            labels[bucket].push((glyph, format!("{source} · {}", binding.label)));
        }
    }
    labels
}

#[derive(Clone, Copy)]
enum DeckKey {
    Trackpad(ConfiguratorIcon),
    Cap(&'static str),
    Glyph(SteamGlyph),
    Direction(i8, i8),
}

struct DeckLine {
    key: Option<DeckKey>,
    text: String,
    heading: bool,
    // A verified empty group heading is a read-only focus target; a guessed
    // or unavailable individual command is not.
    focusable: bool,
}

struct DiagramFocus<'a> {
    focus: &'a mut Focus,
    scope: ReadOnlyVisit,
    selection: ViewSelection,
}

impl DiagramFocus<'_> {
    fn id(scope: ReadOnlyVisit, selection: ViewSelection, lane: usize, row: usize, text: &str) -> Id {
        scope.back_id().with(("diagram-read-only", selection.surface == ViewSurface::Desktop,
            selection.group, lane, row, text))
    }

    fn xbox(
        &mut self, ui: &Ui, target: cfg_paint::SummaryReadOnlyTarget, rect: Rect, s: f32,
        labels: &[Vec<(ConfiguratorIcon, String)>; 6],
    ) -> bool {
        use cfg_paint::SummaryReadOnlyTarget::{BottomGroup, SideRow};
        let (lane, row, label) = match target {
            SideRow { left, index } => {
                let lane = usize::from(!left);
                let Some((_, label)) = labels[lane].get(index) else { return false };
                (lane, index, label.as_str())
            }
            BottomGroup { index } => {
                let Some(&lane) = [3, 2, 4, 5].get(index) else { return false };
                if labels[lane].is_empty() { return false; }
                (lane, 0, "xbox-read-only-group")
            }
        };
        self.summary_row(ui, lane, row, label, rect, s)
    }

    fn summary_row(&mut self, ui: &Ui, lane: usize, row: usize, label: &str, rect: Rect, s: f32) -> bool {
        if !rect.is_finite() || !rect.is_positive() { return false; }
        let id = Self::id(self.scope, self.selection, lane, row, label);
        let hit = self.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
        // Ignore activation just as in the handheld read-only diagram.
        if !hit.focused { return false; }
        if paint::is_steam_skin_ctx(ui.ctx()) {
            self.focus.hide_ring();
            true
        } else {
            self.focus.ring_around_clipped(rect, 2.0 * s, ui.clip_rect());
            false
        }
    }

    fn line(&mut self, ui: &Ui, lane: usize, row: usize, line: &DeckLine, rect: Rect, s: f32) -> bool {
        if !line.focusable { return false; }
        let id = Self::id(self.scope, self.selection, lane, row, &line.text);
        // Register in content coordinates even when scrolled offscreen, like
        // the complete list below. Pointer hits remain confined to the visible row.
        let hit = self.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
        // Deliberately ignore activation: this page cannot edit bindings.
        if hit.focused {
            if paint::is_steam_skin_ctx(ui.ctx()) {
                ui.painter().with_clip_rect(ui.clip_rect().intersect(rect))
                    .rect_filled(rect, paint::radius(2.0 * s), SpPalette::GREYNEUTRAL_8);
                self.focus.hide_ring();
                return true;
            }
            self.focus.ring_around_clipped(rect, 2.0 * s, ui.clip_rect());
        }
        false
    }
}

fn empty_callout(group: Option<&DocumentGroup>) -> &'static str {
    if group.is_some_and(|group| !group.mapping_uncertain) { t!("Unassigned") } else { t!("Unknown") }
}

fn deck_control_rows(group: Option<&DocumentGroup>, controls: &[(Control, DeckKey)]) -> Vec<DeckLine> {
    let mut rows = Vec::new();
    for &(control, key) in controls {
        let matched: Vec<_> = group.into_iter().flat_map(|g| &g.bindings)
            .filter(|b| b.control == Some(control)).collect();
        if matched.is_empty() {
            rows.push(DeckLine { key: Some(key), text: empty_callout(group).into(), heading: false, focusable: false });
        } else {
            for binding in matched {
                rows.push(DeckLine { key: Some(key),
                    text: format!("{} · {}", control.name(), binding.label), heading: false,
                    focusable: !binding.label.trim().is_empty() });
            }
        }
    }
    rows
}

fn optional_deck_control(group: Option<&DocumentGroup>, control: Control, key: DeckKey, rows: &mut Vec<DeckLine>) {
    if group.is_some_and(|g| g.bindings.iter().any(|b| b.control == Some(control))) {
        rows.extend(deck_control_rows(group, &[(control, key)]));
    }
}

fn trackpad_rows(group: Option<&DocumentGroup>, left: bool) -> Vec<DeckLine> {
    let mut rows = vec![DeckLine { key: None, text: if left { t!("Left Trackpad") } else { t!("Right Trackpad") }.into(), heading: true,
        focusable: group.is_some() }];
    let source = if left { "left_trackpad" } else { "right_trackpad" };
    for binding in group.into_iter().flat_map(|g| &g.bindings).filter(|b| b.source == source) {
        rows.push(DeckLine { key: binding.pad_icon.map(DeckKey::Trackpad), heading: false,
            focusable: !binding.label.trim().is_empty(),
            text: if binding.input.is_empty() { binding.label.clone() } else { format!("{} · {}", binding.input, binding.label) } });
    }
    if rows.len() == 1 {
        rows.push(DeckLine { key: None, text: empty_callout(group).into(), heading: false, focusable: false });
    }
    rows
}

fn deck_key(p: &egui::Painter, rect: Rect, key: DeckKey, s: f32) {
    if !rect.is_positive() || !rect.is_finite() { return; }
    match key {
        DeckKey::Trackpad(icon) => cfg_paint::paint_read_only_deck_icon(p, rect, icon, s),
        DeckKey::Glyph(glyph) => glyphs::paint_glyph(p, rect, glyph, paint::GlyphFamily::SteamDeck, GlyphStyle::FooterLight, s),
        DeckKey::Cap(label) => {
            p.rect_filled(rect, paint::radius((2.0 * s).max(1.0)), SpPalette::HIGH_EMPHASIS);
            paint::line(p, rect.center(), egui::Align2::CENTER_CENTER, label,
                w::font_bold((rect.height() * 0.53).max(1.0)), SpPalette::FOCUS_INK, rect.width());
        }
        DeckKey::Direction(dx, dy) => {
            let c = rect.center();
            let side = rect.width().min(rect.height());
            p.rect_filled(Rect::from_center_size(c, vec2(side * 0.90, side * 0.32)), paint::radius(1.0), SpPalette::HIGH_EMPHASIS);
            p.rect_filled(Rect::from_center_size(c, vec2(side * 0.32, side * 0.90)), paint::radius(1.0), SpPalette::HIGH_EMPHASIS);
            let direction = vec2(dx as f32, dy as f32);
            let across = vec2(-direction.y, direction.x) * side * 0.10;
            let tip = c + direction * side * 0.39;
            let base = c + direction * side * 0.18;
            p.add(egui::Shape::convex_polygon(vec![tip, base + across, base - across],
                SpPalette::FOCUS_INK, egui::Stroke::NONE));
        }
    }
}

#[cfg(test)]
pub(super) fn lower_navigation_fixture_ids(scope: ReadOnlyVisit, selection: ViewSelection) -> (Id, Id) {
    (
        DiagramFocus::id(scope, selection, 3, 0, t!("Left Stick")),
        DiagramFocus::id(scope, selection, 4, 0, t!("Gyro")),
    )
}

/// Publish only the visible paint of this read-only view. The shell has one
/// same-pass controller footprint, so every measured callout contributes:
/// shifting the notice away from A/B must not land it on the next card.
fn protect_view_binding_paint(ui: &Ui, bounds: impl IntoIterator<Item = Rect>, clip: Rect) {
    if !ui.is_visible() || ui.opacity() <= 0.0 || !paint::is_steam_skin_ctx(ui.ctx()) {
        return;
    }
    for bounds in bounds {
        let visible = bounds.intersect(clip).intersect(ui.clip_rect());
        if visible.is_finite() && visible.is_positive() {
            crate::shell::protect_visible_controller_row(ui.ctx(), visible);
        }
    }
}

/// Column height follows actual wrapped galleys; nothing can enter a
/// neighbour lane. The complete focusable binding list below remains intact.
fn paint_deck_lines(ui: &Ui, p: &egui::Painter, x: f32, top: f32, width: f32, s: f32,
    rows: &[DeckLine], align_right: bool, lane: usize, first_row: usize,
    wide:bool, diagram_focus: &mut Option<DiagramFocus<'_>>) -> f32
{
    let mut y = top;
    let width = width.max(1.0);
    let gap = (8.0 * s).min(width * 0.07).max(1.0);
    let cap = (24.0 * s).min(width * 0.26).max(1.0);
    let font_size = (16.0 * s).max(1.0);
    for (index, row) in rows.iter().enumerate() {
        // Keep the side column's measured gutter even for a text-only
        // mode. A reserved column isn't evidence that a key was pressed.
        let budget = if row.key.is_some() || (lane < 2 && !row.heading) || (align_right && row.heading) {
            cap + gap
        } else {
            0.0
        };
        let label_w = (width - budget).max(1.0);
        let ink = if row.heading { SpPalette::GREYNEUTRAL_11 } else { SpPalette::FIELD_LABEL };
        let text = cfg_paint::summary_text(p, &row.text, label_w, font_size, ink);
        // The official wide side keycaps have a measured ~57px pitch
        // at Auto on a 1920×1080 reference. Increase real row/hit height,
        // not font clipping or empty hit padding detached from paint.
        // Narrow columns retain the original intrinsic wrapped flow.
        let min_row=if wide&&!row.heading&&row.key.is_some() {
            (if lane<2 {30.0}else{27.0})*s
        }else{0.0};
        let height = text.size().y.max(if row.key.is_some() { cap } else { 0.0 }).max(min_row);
        let row_rect = Rect::from_min_size(pos2(x, y), vec2(width, height));
        let focused = diagram_focus.as_mut().is_some_and(|f|
            f.line(ui, lane, first_row + index, row, row_rect, s));
        let ink = if focused { Color32::WHITE } else { ink };
        let text = if focused {
            cfg_paint::summary_text(p, &row.text, label_w, font_size, ink)
        } else { text };
        let clipped = p.with_clip_rect(p.clip_rect().intersect(row_rect));
        let (label_x, align) = match (align_right, row.heading) {
            (true, true) => {
                // Start the heading at its own group's left edge, not at the
                // outer column edge. Measure the laid-out labels so short or
                // wrapped bindings and translated headings stay together.
                let group_w = rows[index + 1..].iter()
                    .take_while(|next| !next.heading)
                    .map(|next| cfg_paint::summary_text(
                        p, &next.text, label_w, font_size, SpPalette::FIELD_LABEL,
                    ).size().x)
                    .fold(text.size().x, f32::max);
                (x + (label_w - group_w).max(0.0), egui::Align2::LEFT_CENTER)
            }
            (true, false) => (x + label_w, egui::Align2::RIGHT_CENTER),
            _ => (x + budget, egui::Align2::LEFT_CENTER),
        };
        let label_rect = paint::line_galley(
            &clipped, pos2(label_x, y + height * 0.5), align, &row.text, text, ink,
        );
        let key_rect = row.key.map(|key| {
            let cap_x = if align_right { x + width - cap } else { x };
            let key_rect = Rect::from_min_size(pos2(cap_x, y + (height - cap) * 0.5), vec2(cap, cap));
            deck_key(&clipped, key_rect, key, s);
            key_rect
        });
        if focused {
            // DiagramFocus painted the entire background with the UI clip.
            protect_view_binding_paint(ui, [row_rect], ui.clip_rect());
        } else {
            // A keyless heading and every visible wrapped label have real
            // geometry, even when their source is unresolved or unassigned.
            protect_view_binding_paint(ui, std::iter::once(label_rect).chain(key_rect),
                clipped.clip_rect());
        }
        let row_gap=if wide {if lane<2{11.0}else{8.0}}else{5.0};
        y += height + (row_gap * s).max(2.0);
    }
    y
}

// Official wide lower lanes begin around 508px below the side-callout
// origin in the 1920px reference; scale with the actual usable column.
const VIEW_HANDHELD_LOWER_START_RATIO:f32=0.285;


fn deck_side_rows(group: Option<&DocumentGroup>) -> [Vec<DeckLine>; 2] {
    use Control::*;
    use DeckKey as K;
    let mut left = deck_control_rows(group, &[(LB,K::Cap("L1")),(LT,K::Cap("L2")),
        (L4,K::Cap("L4")),(L5,K::Cap("L5")),(Back,K::Glyph(SteamGlyph::View))]);
    left.extend(trackpad_rows(group, true));
    let mut right = deck_control_rows(group, &[(RB,K::Cap("R1")),(RT,K::Cap("R2")),
        (R4,K::Cap("R4")),(R5,K::Cap("R5")),(Start,K::Glyph(SteamGlyph::Menu))]);
    right.extend(trackpad_rows(group, false));
    [left, right]
}

/// The lower binding list does not own the Deck side callouts. Retire an
/// input that was aimed at a side row whose current evidence disappeared.
fn reconcile_deck_side_focus(ui: &Ui, focus: &mut Focus, scope: ReadOnlyVisit,
    selection: ViewSelection, group: Option<&DocumentGroup>) -> bool {
    if !ui.is_visible() || !ui.is_enabled() || ui.ctx().will_discard() { return false; }
    let key = Id::new(("view-layout-deck-side-roster", ui.ctx().viewport_id()));
    let visit = scope.back_id();
    let side = group.map(|group| deck_side_rows(Some(group)));
    let rows = side.iter().flatten().enumerate().flat_map(|(lane, lines)| {
        lines.iter().enumerate().filter(|(_, line)| line.focusable)
            .map(move |(index, line)| DiagramFocus::id(scope, selection, lane, index, &line.text))
    }).collect::<Vec<_>>();
    let previous = ui.ctx().data(|d| d.get_temp::<(Id, Vec<Id>)>(key));
    let displaced = focus.current.is_some_and(|current| !rows.contains(&current)
        && previous.as_ref().is_some_and(|(old_visit, old)| *old_visit == visit && old.contains(&current)));
    if displaced {
        focus.take_press();
        focus.retire_drawer_pointer_for_repaint();
        focus.redirect_direction(scope.surface_id(selection.surface));
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, (visit, rows)));
    displaced
}

fn paint_handheld_diagram(ui: &Ui, rect: Rect, s: f32, group: Option<&DocumentGroup>) -> f32 {
    paint_handheld_diagram_focused(ui, rect, s, group, None)
}

fn paint_handheld_diagram_focused(ui: &Ui, rect: Rect, s: f32, group: Option<&DocumentGroup>,
    mut diagram_focus: Option<DiagramFocus<'_>>) -> f32 {
    use Control::*;
    use DeckKey as K;
    let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(Rect::from_min_max(
        pos2(rect.left(), ui.clip_rect().top()), pos2(rect.right(), ui.clip_rect().bottom()))));
    let [left, right] = deck_side_rows(group);
    let dpad = deck_control_rows(group,&[(Up,K::Direction(0,-1)),(Down,K::Direction(0,1)),
        (Left,K::Direction(-1,0)),(Right,K::Direction(1,0))]);
    let mut ls = Vec::new();
    optional_deck_control(group, LeftStick,K::Glyph(SteamGlyph::LStick),&mut ls);
    ls.extend(deck_control_rows(group,&[(LeftStickUp,K::Cap("L↑")),(LeftStickDown,K::Cap("L↓")),
        (LeftStickLeft,K::Cap("L←")),(LeftStickRight,K::Cap("L→")),(L3,K::Glyph(SteamGlyph::L3))]));
    let mut rs = Vec::new();
    optional_deck_control(group, RightStick,K::Glyph(SteamGlyph::RStick),&mut rs);
    rs.extend(deck_control_rows(group,&[(RightStickUp,K::Cap("R↑")),(RightStickDown,K::Cap("R↓")),
        (RightStickLeft,K::Cap("R←")),(RightStickRight,K::Cap("R→")),(R3,K::Glyph(SteamGlyph::R3))]));
    let gyro = deck_control_rows(group,&[(Gyro,K::Cap("G"))]);
    let face = deck_control_rows(group,&[(A,K::Glyph(SteamGlyph::FaceConfirm)),(B,K::Glyph(SteamGlyph::FaceBack)),
        (X,K::Glyph(SteamGlyph::FaceX)),(Y,K::Glyph(SteamGlyph::FaceY))]);
    let width = rect.width();
    let gap = (16.0 * s).min(width * 0.04).max(1.0);
    let wide = width >= 760.0 * s;
    let device_w = if wide { width * 0.475 } else { width * 0.88 };
    let device_top = rect.top() + if wide { 32.0 * s } else { gap };
    let device = Rect::from_min_size(pos2(rect.center().x-device_w*0.5,device_top),
        vec2(device_w, device_w * 342.0 / 850.0));
    view_device::paint_handheld(&p,device);
    let side_bottom = if wide {
        let side_w = ((width-device_w)*0.5-gap).max(1.0);
        paint_deck_lines(ui,&p,rect.left(),rect.top(),side_w,s,&left,true,0,0,wide,&mut diagram_focus)
            .max(paint_deck_lines(ui,&p,device.right()+gap,rect.top()+8.0*s,side_w,s,&right,false,1,0,wide,&mut diagram_focus))
            .max(device.bottom())
    } else if width >= 260.0 * s {
        let lane = ((width-gap)*0.5).max(1.0);
        let top = device.bottom()+gap;
        paint_deck_lines(ui,&p,rect.left(),top,lane,s,&left,false,0,0,wide,&mut diagram_focus)
            .max(paint_deck_lines(ui,&p,rect.left()+lane+gap,top,lane,s,&right,false,1,0,wide,&mut diagram_focus))
    } else {
        let top = paint_deck_lines(ui,&p,rect.left(),device.bottom()+gap,width,s,&left,false,0,0,wide,&mut diagram_focus);
        paint_deck_lines(ui,&p,rect.left(),top+gap,width,s,&right,false,1,0,wide,&mut diagram_focus)
    };
    let mut bottom = side_bottom + gap * 2.0;
    if wide { bottom = bottom.max(rect.top()+width*VIEW_HANDHELD_LOWER_START_RATIO); }
    // Official five lower positions; only narrow layouts reflow into rows,
    // never compressing the text into overlapping columns.
    let groups = [(t!("D-Pad"), dpad),(t!("Left Stick"),ls),(t!("Gyro"),gyro),
        (t!("Right Stick"),rs),(t!("Face Buttons"),face)];
    let cols = if wide { 5 } else if width >= 390.0*s { 3 } else if width >= 260.0*s { 2 } else { 1 };
    let inset = if wide { width * 0.075 } else { 0.0 };
    let usable = width-inset;
    let col_w = ((usable-gap*(cols-1) as f32)/cols as f32).max(1.0);
    for (chunk_index, chunk) in groups.chunks(cols).enumerate() {
        let mut end = bottom;
        for (index,(heading,rows)) in chunk.iter().enumerate() {
            let x = rect.left()+inset+index as f32*(col_w+gap);
            let head = DeckLine { key: None, text: (*heading).into(), heading: true, focusable: group.is_some() };
            let lane = 2 + chunk_index * cols + index;
            let next = paint_deck_lines(ui,&p,x,bottom,col_w,s,std::slice::from_ref(&head),false,lane,0,wide,&mut diagram_focus);
            end = end.max(paint_deck_lines(ui,&p,x,next,col_w,s,rows,false,lane,1,wide,&mut diagram_focus));
        }
        bottom = end + gap;
    }
    bottom.max(rect.bottom())
}


fn local_button_control(key: &str) -> Option<Control> {
    use Control::*;
    Some(match key {
        "a" => A, "b" => B, "x" => X, "y" => Y, "leftshoulder" => LB, "rightshoulder" => RB,
        "back" => Back, "start" => Start, "leftstick" => L3, "rightstick" => R3,
        "dpup" => Up, "dpdown" => Down, "dpleft" => Left, "dpright" => Right, _ => return None,
    })
}

fn local_button_group(rows: &[(&'static str, String)]) -> DocumentGroup {
    DocumentGroup {title: String::new(), is_layer: None, mapping_uncertain: true,
        bindings: rows.iter().map(|(key, token)| DocumentBinding {
            pad_icon: None,
            focus_key: None,
            source: (*key).to_owned(), input: (*key).to_owned(), label: format!("SDL {token}"),
            control: local_button_control(key),
        }).collect()}
}

fn neutral_controller_outline(p: &egui::Painter, rect: Rect, s: f32) {
    let outline = [(0.03, 0.78), (0.09, 0.33), (0.18, 0.12), (0.31, 0.10), (0.39, 0.16),
        (0.61, 0.16), (0.69, 0.10), (0.82, 0.12), (0.91, 0.33), (0.97, 0.78), (0.95, 0.92),
        (0.88, 0.94), (0.74, 0.72), (0.67, 0.68), (0.33, 0.68), (0.26, 0.72), (0.12, 0.94), (0.05, 0.92)];
    let points = outline.into_iter().map(|(x, y)| {
        rect.min + vec2(x * rect.width(), y * rect.height())
    }).collect();
    let stroke = egui::Stroke::new((1.5 * s).max(1.0), SpPalette::GREYNEUTRAL_12);
    p.add(egui::Shape::closed_line(points, stroke));
}

// Unknown chassis: a neutral logical controller schematic, not an Xbox/Deck skin.
// Text at every position is measured at the actual viewport/scale. Only observed
// buttons have a joystick token. This painter creates no focus or write target.
fn paint_local_schematic(ui: &Ui, left: f32, top: f32, width: f32, s: f32, group: &DocumentGroup) -> f32 {
    let p=ui.painter();
    let gap=(8.0*s).min(width*0.04);
    let mid=width>=280.0*s;
    let col=if mid {(width-3.0*gap)*0.5} else {width-2.0*gap};
    let zones: [&[&str];2] = [
        &["leftshoulder","leftstick","dpup","dpleft","dpdown","dpright","back"],
        &["rightshoulder","rightstick","y","x","a","b","start","guide"],
    ];

    // This is a logical schematic, not an inferred model or physical legend.
    // Mark only positions present in the opened handle's binding readback.
    let chart_w=(width-2.0*gap).min(340.0*s).max(1.0);
    let chart_h=chart_w*0.42;
    let chart=Rect::from_min_size(pos2(left+(width-chart_w)*0.5,top+gap),vec2(chart_w,chart_h));
    let point=|x:f32,y:f32|pos2(chart.left()+x*chart.width(),chart.top()+y*chart.height());
    neutral_controller_outline(p, chart, s);
    let r=(chart_h*0.052).max(1.0);
    for (key,x,y) in [("leftshoulder",0.23,0.12),("rightshoulder",0.77,0.12),
        ("dpup",0.24,0.29),("dpdown",0.24,0.57),("dpleft",0.18,0.43),("dpright",0.30,0.43),
        ("y",0.76,0.29),("a",0.76,0.57),("x",0.70,0.43),("b",0.82,0.43),
        ("back",0.42,0.39),("guide",0.50,0.32),("start",0.58,0.39),
        ("leftstick",0.39,0.59),("rightstick",0.61,0.59)] {
        if group.bindings.iter().any(|b|b.source==key) {
            let at=point(x,y);
            p.circle_filled(at,r,SpPalette::HIGH_EMPHASIS);
        }
    }
    let rows_top=chart.bottom()+gap;

    let mut bottoms = [rows_top+gap;2];
    let mut labels=Vec::new();
    for (i,keys) in zones.iter().enumerate() {
        if !mid && i==1 {bottoms[i]=bottoms[0]+gap;}
        let x=left+gap+if mid{i as f32*(col+gap)}else{0.0};
        for &key in *keys {
            let name=local_button_control(key).map_or("Guide", |control| control.name());
            let value=group.bindings.iter().find(|b|b.source==key)
                .map_or(t!("Unknown"),|b|b.label.as_str());
            let text=format!("{name}  ←  {value}");
            let galley=cfg_paint::summary_text(p,&text,(col-2.0*gap).max(1.0),15.0*s,SpPalette::HIGH_EMPHASIS);
            let h=(27.0*s).max(galley.size().y+gap);
            let rect=Rect::from_min_size(pos2(x,bottoms[i]),vec2(col.max(1.0),h));
            labels.push((rect,text,galley));
            bottoms[i]+=h+gap*0.5;
        }
    }
    let bottom=bottoms[0].max(bottoms[1])+gap;
    let body=Rect::from_min_max(pos2(left,rows_top),pos2(left+width,bottom));
    p.rect_filled(body,paint::radius(20.0*s),SpPalette::GREYNEUTRAL_4);
    for (rect,text,galley) in labels {
        let clipped=p.with_clip_rect(p.clip_rect().intersect(rect));
        clipped.rect_filled(rect,paint::radius(10.0*s),SpPalette::GREYNEUTRAL_6);
        let ink=paint::line_galley(&clipped,rect.center(),egui::Align2::CENTER_CENTER,&text,galley,SpPalette::HIGH_EMPHASIS);
        protect_view_binding_paint(ui,[ink],clipped.clip_rect());
    }
    bottom
}

// Missing source has a non-actionable overview, not a simulated mapping.
// It follows the actual compact Back/Browse controls so their hit positions,
// witness/retirement behavior and shoulder navigation remain unchanged.
fn paint_unmapped_overview(ui: &Ui, left: f32, top: f32, width: f32, s: f32,
    selection: ViewSelection, observed: Option<&str>) -> f32 {
    if width < 2.0 { return top; }
    let gap = (12.0*s).min(width*0.05).max(1.0);
    let card_w = (536.0*s).min(width).max(1.0);
    let x = left + (width-card_w)*0.5;
    let p = ui.painter();
    let title = t!("Controller");
    let name = observed.unwrap_or(t!("Unavailable"));
    let inner_w = (card_w-2.0*gap).max(1.0);
    let title_g = cfg_paint::summary_text(p,title,inner_w,18.0*s,SpPalette::HIGH_EMPHASIS);
    let name_g = cfg_paint::summary_text(p,name,inner_w,15.0*s,SpPalette::GREYNEUTRAL_12);
    let head_h = title_g.size().y + name_g.size().y + 3.0*gap;
    let diagram_w = (card_w*0.78).min(400.0*s).max(1.0);
    let diagram = Rect::from_min_size(pos2(x+(card_w-diagram_w)*0.5,top+head_h),
        vec2(diagram_w,diagram_w*0.47));
    let card = Rect::from_min_max(pos2(x,top),pos2(x+card_w,diagram.bottom()+gap));
    let clipped = p.with_clip_rect(ui.clip_rect().intersect(card));
    clipped.rect_filled(card,paint::radius(4.0*s),SpPalette::GREYNEUTRAL_3);
    let title_ink = paint::line_galley(&clipped,pos2(card.center().x,top+gap+title_g.size().y*0.5),
        egui::Align2::CENTER_CENTER,title,title_g.clone(),SpPalette::HIGH_EMPHASIS);
    let name_ink = paint::line_galley(&clipped,pos2(card.center().x,top+2.0*gap+title_g.size().y+name_g.size().y*0.5),
        egui::Align2::CENTER_CENTER,name,name_g,SpPalette::GREYNEUTRAL_12);
    view_device::paint_unmapped(&clipped,diagram,selection.surface==ViewSurface::Desktop);
    // The illustration is passive, so only actual readable text can
    // obstruct the notice. Do not consume right-side toast space with a
    // fictitious control footprint.
    protect_view_binding_paint(ui,[title_ink,name_ink],clipped.clip_rect());
    card.bottom()
}

fn paint_document_diagram(ui: &Ui, rect: Rect, scale: f32, device: SummaryDeviceKind, group: &DocumentGroup) -> f32 {
    paint_document_diagram_focused(ui, rect, scale, device, group, None)
}

fn paint_document_diagram_focused(
    ui: &Ui, rect: Rect, scale: f32, device: SummaryDeviceKind, group: &DocumentGroup,
    mut focus: Option<DiagramFocus<'_>>,
) -> f32 {
    if device == SummaryDeviceKind::SteamDeck {
        return paint_handheld_diagram_focused(ui, rect, scale, Some(group), focus);
    }
    let labels = document_callouts(group, device);
    let rows: [Vec<SummaryCalloutRow<'_>>; 6] = std::array::from_fn(|bucket| {
        labels[bucket].iter().map(|(glyph, label)| SummaryCalloutRow {
                label: label.as_str(), glyph: *glyph, secondary_glyph: None, focused: false, tall: false,
            }).collect()
    });
    let [left, right, dpad, ls, rs, face] = &rows;
    let dpad = SummaryCalloutGroup { heading: t!("D-Pad"), mode_label: None, rows: dpad };
    let ls = SummaryCalloutGroup { heading: t!("Left Stick"), mode_label: None, rows: ls };
    let rs = SummaryCalloutGroup { heading: t!("Right Stick"), mode_label: None, rows: rs };
    let face = SummaryCalloutGroup { heading: t!("Buttons"), mode_label: None, rows: face };
    let gyro_commands = group.bindings.iter().filter(|b| b.control == Some(Control::Gyro))
        .map(|b| if b.input.is_empty() { b.label.clone() } else { format!("{} · {}", b.input, b.label) })
        .collect::<Vec<_>>().join(" / ");
    let gyro = SummaryCalloutGroup {
        heading: t!("Gyro"),
        mode_label: (!gyro_commands.is_empty()).then_some(gyro_commands.as_str()),
        rows: &[],
    };
    let bottom = match device {
        SummaryDeviceKind::SteamDeck => vec![dpad, ls, gyro, rs, face],
        SummaryDeviceKind::Xbox => vec![ls, dpad, rs, face],
    };
    let family = match device {
        SummaryDeviceKind::SteamDeck => paint::GlyphFamily::SteamDeck,
        SummaryDeviceKind::Xbox => paint::GlyphFamily::Xbox,
    };
    // Flow the measured diagram before the complete mapping list, including
    // bindings without a diagram icon. Neither presentation hides the tail.
    let layout = cfg_paint::SummaryFlow { clip: ui.clip_rect(), right_header_space: 0.0, trackpads: None };
    let has_focus = focus.is_some();
    let mut on_focus = |target, rect| focus.as_mut().is_some_and(|f| f.xbox(ui, target, rect, scale, &labels));
    cfg_paint::paint_summary_flow_with_read_only_focus(
        ui.painter(), rect, scale, device, None, family, left, right, &bottom, Some(layout),
        has_focus.then_some(&mut on_focus as &mut dyn FnMut(cfg_paint::SummaryReadOnlyTarget, Rect) -> bool),
    ).content_bottom.max(rect.bottom())
}

// Only the keycaps describe a controller family. The shared Xbox
// wireframe depicts specific hardware, so use a neutral outline without
// physical-position claims for these authored families.
fn paint_approximate_document_diagram(
    ui: &Ui, rect: Rect, s: f32, family: paint::GlyphFamily, group: &DocumentGroup,
    mut focus: DiagramFocus<'_>,
) -> f32 {
    let p = ui.painter();
    let gap = (8.0 * s).min(rect.width() * 0.05);
    let label = t!("Generic controller outline");
    let label_width = (rect.width() - 2.0 * gap).max(1.0);
    let caption = cfg_paint::summary_text(p, label, label_width, 14.0 * s, SpPalette::GREYNEUTRAL_12);
    let caption_y = rect.top() + caption.size().y * 0.5;
    let caption_ink = paint::line_galley(p, pos2(rect.center().x, caption_y), egui::Align2::CENTER_CENTER,
        label, caption, SpPalette::GREYNEUTRAL_12);
    protect_view_binding_paint(ui, [caption_ink], p.clip_rect());
    let chart_width = (rect.width() * 0.72).min(300.0 * s);
    let chart = Rect::from_min_size(pos2(rect.center().x - chart_width * 0.5, caption_ink.bottom() + gap),
        vec2(chart_width, chart_width * 0.42));
    neutral_controller_outline(p, chart, s);

    let two_cols = rect.width() >= 360.0 * s;
    let col_width = if two_cols { (rect.width() - gap) * 0.5 } else { rect.width() };
    let row_scale = s.min(col_width / 80.0);
    let mut bottoms = [chart.bottom() + gap; 2];
    let mut next_index = [0; 6];
    for binding in &group.bindings {
        // Xbox here denotes the shared standard controls, not the glyph
        // family or chassis. Unsupported sources remain in the text list.
        let Some((lane, glyph)) = diagram_icon(binding, SummaryDeviceKind::Xbox) else { continue };
        let col = usize::from(two_cols && matches!(lane, 1 | 4 | 5));
        let index = next_index[lane];
        next_index[lane] += 1;
        // Do not put canonical Xbox-position letters next to Nintendo caps.
        let label = binding.label.as_str();
        let text = cfg_paint::summary_text(p, label, (col_width - 48.0 * row_scale).max(1.0),
            10.0 * row_scale, SpPalette::FIELD_LABEL);
        let row = Rect::from_min_size(pos2(rect.left() + (col_width + gap) * col as f32, bottoms[col]),
            vec2(col_width, (44.0 * row_scale).max(text.size().y + 12.0 * row_scale)));
        let focused = focus.summary_row(ui, lane, index, label, row, s);
        let clipped = p.with_clip_rect(p.clip_rect().intersect(row));
        cfg_paint::paint_summary_callout_row(&clipped, row, SummaryCalloutRow {
            glyph, label, secondary_glyph: None, focused, tall: false,
        }, false, family, row_scale);
        protect_view_binding_paint(ui, [row], clipped.clip_rect());
        bottoms[col] = row.bottom() + gap;
    }
    bottoms[0].max(bottoms[1])
}

fn pill(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, label: &str,
    active: bool, armed: bool, scale: f32,
) -> bool {
    let hit = focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
    let ink = if hit.focused || active { Color32::BLACK } else { SpPalette::HIGH_EMPHASIS };
    if hit.focused || active {
        ui.painter().rect_filled(rect, paint::radius(rect.height()*0.5), SpPalette::FOCUS_BG);
    }
    let text = cfg_paint::summary_text(ui.painter(), label, (rect.width() - 8.0 * scale).max(1.0), 15.0 * scale, ink);
    paint::line_galley(ui.painter(), rect.center(), egui::Align2::CENTER_CENTER, label, text, ink);
    if hit.focused { focus.hide_ring(); }
    armed && ui.is_enabled() && ui.ctx().current_pass_index() == 0
        && ui.clip_rect().contains_rect(rect) && !focus.moved && hit.activated
}

// The actual UIW81 pill was 207×58 px vs the reference 209×78.
// Keep its proven width and apply the height/ink/top correction only to
// these two surface tabs, not the other compact action/group pills.
fn surface_tab_text(p:&egui::Painter,label:&str,width:f32,s:f32,ink:Color32)->std::sync::Arc<egui::Galley> {
    let bold=w::font_bold(20.0*s);
    let font=if p.fonts_mut(|f|f.families().contains(&bold.family)){bold}else{w::font(20.0*s)};
    let mut job=egui::text::LayoutJob::default();
    job.wrap.max_width=width.max(1.0);
    job.wrap.overflow_character=None;
    job.append(label,0.0,egui::TextFormat{font_id:font,color:ink,extra_letter_spacing:0.4*s,..Default::default()});
    let galley=p.layout_job(job.clone());
    if galley.size().x>job.wrap.max_width {
        job.wrap.break_anywhere=true;
        p.layout_job(job)
    }else{galley}
}

fn surface_tab_top(top:f32,layout_top:f32,s:f32)->f32 {
    let natural=top-4.0*s;
    // Use the layout origin, not a temporary paint clip, so a scroll
    // fragment cannot change the geometry recorded by the preceding pass.
    // A scrolled page is not a sticky overlay. The host separately keeps
    // an unscrolled tab above its genuine header boundary.
    if top>=layout_top{natural.max(layout_top)}else{natural}
}

fn surface_tab(ui:&Ui,focus:&mut Focus,id:Id,rect:Rect,label:&str,active:bool,armed:bool,s:f32)->bool {
    let hit=focus.item(ui,id,rect,ui.clip_rect(),Place::Page);
    let p=ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let radius=paint::radius(rect.height()*0.5);
    let ink=if active{SpPalette::FOCUS_INK}else{SpPalette::HIGH_EMPHASIS};
    if active {
        p.rect_filled(rect,radius,SpPalette::FOCUS_BG);
    }else if hit.focused {
        // Focus on the other tab is not a selected layout receipt.
        p.rect_stroke(rect,radius,egui::Stroke::new((2.0*s).max(1.0),SpPalette::FOCUS_BG),egui::StrokeKind::Inside);
    }
    let text=surface_tab_text(&p,label,(rect.width()-12.0*s).max(1.0),s,ink);
    paint::line_galley(&p,rect.center(),egui::Align2::CENTER_CENTER,label,text,ink);
    if hit.focused{focus.hide_ring();}
    armed&&ui.is_enabled()&&ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard()
        &&ui.clip_rect().contains_rect(rect)&&!focus.moved&&hit.activated
}

// Keep the full actual provenance text and a touchable Back. On the
// mapped page it follows the real diagram so names/status changes never
// push the controller/callouts down. Back is never as tall as a long title.
fn mapped_source_footer(ui:&Ui,focus:&mut Focus,left:f32,top:f32,width:f32,s:f32,gap:f32,
    scope:ReadOnlyVisit,status:&str,armed:bool)->(f32,bool) {
    let p=ui.painter();
    let back_w=(96.0*s).min(width*0.38).max(1.0);
    let back_label=t!("Back");
    let back_h=(38.0*s).max(44.0).max(cfg_paint::summary_text(p,back_label,
        (back_w-8.0*s).max(1.0),15.0*s,SpPalette::HIGH_EMPHASIS).size().y+8.0*s);
    let stacked=width<260.0*s;
    let info_w=if stacked{width}else{(width-back_w-gap).max(1.0)};
    let info=cfg_paint::summary_text(p,status,info_w,14.0*s,SpPalette::GREYNEUTRAL_12);
    let row_h=if stacked{info.size().y+gap+back_h}else{info.size().y.max(back_h)};
    let back_pos=if stacked{pos2(left+(width-back_w)*0.5,top+info.size().y+gap)}
        else{pos2(left,top+(row_h-back_h)*0.5)};
    let back=Rect::from_min_size(back_pos,vec2(back_w,back_h));
    let info_center=if stacked{pos2(left+width*0.5,top+info.size().y*0.5)}
        else{pos2(left+back_w+gap+info_w*0.5,top+row_h*0.5)};
    let source_rect=paint::line_galley(p,info_center,egui::Align2::CENTER_CENTER,status,info,SpPalette::GREYNEUTRAL_12);
    p.rect_filled(back,paint::radius(4.0*s),SpPalette::GREYNEUTRAL_6);
    let back_hit=pill(ui,focus,scope.back_id(),back,back_label,false,armed,s);
    protect_view_binding_paint(ui,[source_rect,back],ui.clip_rect());
    (top+row_h+gap,back_hit)
}

/// Shared by the production surface pills and the isolated shortcut fixture.
fn surface_hint(pad: bool, groups: usize, next: bool) -> Option<&'static str> {
    if !pad { Some(if next { "F7" } else { "F6" }) }
    else if groups <= 1 { Some(if next { "RB" } else { "LB" }) }
    else { None }
}

pub(super) fn draw(
    ui: &Ui, focus: &mut Focus, left: f32, top: f32, width: f32, scale: f32,
    scope: ReadOnlyVisit, snapshot: &ViewLayoutSnapshot, current_choice: &BindingChoice,
    back_requested: bool, armed: bool,
) -> (f32, Option<ViewLayoutIntent>) {
    draw_selected(ui, focus, left, top, width, scale, scope, snapshot, current_choice,
        ViewSelection::default(), back_requested, armed)
}

fn protect_empty_view_control(
    ui: &Ui, clip: Rect, steam_skin: bool, control: crate::shell::ControllerViewEmpty, rect: Rect,
) {
    // Both the Gamepad and Desktop sheets paint these controls. Register the
    // actual visible portion, not the selected tab, so a notice cannot cover
    // the readable status legend or hit targets after a surface switch.
    let visible = rect.intersect(clip);
    if steam_skin && ui.is_visible() && ui.opacity() > 0.0
        && visible.is_finite() && visible.is_positive()
    {
        crate::shell::protect_visible_controller_view_empty(ui.ctx(), control, visible);
    }
}

fn lower_rows(
    snapshot: &ViewLayoutSnapshot,
    scope: ReadOnlyVisit,
    selection: ViewSelection,
    doc: Option<&DocumentView>,
    group: Option<&DocumentGroup>,
) -> (Id, Vec<(Row, Option<Id>)>) {
    let namespace = scope.back_id().with(("lower-read-only", selection.surface == ViewSurface::Desktop,
        selection.group, doc.map(|doc| (doc.focus_key, doc.group_index(selection))),
        snapshot.document.is_some()));
    let mut rows = Vec::new();
    let mut occurrences = std::collections::HashMap::<Id, usize>::new();
    let mut add = |row: Row, key: Id| {
        let id = (!row.section).then(|| {
            let occurrence = occurrences.entry(key).or_default();
            let id = namespace.with((key, *occurrence));
            *occurrence += 1;
            id
        });
        rows.push((row, id));
    };
    if let Some(group) = group {
        add(Row { text: group.caption(), section: true }, Id::new("group-heading"));
        if doc.is_some_and(|doc| doc.group(selection).is_some())
            && (group.mapping_uncertain || group.bindings.is_empty()) {
            let text = empty_callout(Some(group));
            add(Row { text: text.into(), section: false }, Id::new(("binding-status", text)));
        }
        for binding in &group.bindings {
            let source = binding.control.map_or_else(|| {
                if binding.input.is_empty() { binding.source.clone() }
                else { format!("{} · {}", binding.source, binding.input) }
            }, |control| control.name().into());
            let key = binding.focus_key.unwrap_or_else(|| Id::new(("fixture-or-local",
                &binding.source, &binding.input, &binding.label, binding.control.map(|c| c.name()))));
            add(Row { text: format!("{source}  →  {}", binding.label), section: false }, key);
        }
    }
    if selection.surface == ViewSurface::Gamepad {
        let mut section = "";
        for row in &snapshot.details {
            if row.section { section = row.text.as_str(); }
            add(row.clone(), Id::new(("saved-detail", section, &row.text)));
        }
    }
    let mut section = String::new();
    for row in snapshot.gyro_readback_rows(scope, selection) {
        if row.section { section.clone_from(&row.text); }
        let key = Id::new(("gyro-readback", &section, &row.text));
        add(row, key);
    }
    (namespace, rows)
}

#[derive(Clone)]
struct LowerFocusRoster {
    visit: Id,
    group: Id,
    rows: Vec<Id>,
}

/// Retire a displaced input before drawing any actionable control. Exact
/// rows can keep their focus and host scroll; a removed row never occupies a
/// reused ordinal, and can only fall back to a surviving same-group row.
fn reconcile_lower_focus(
    ui: &Ui,
    focus: &mut Focus,
    scope: ReadOnlyVisit,
    selection: ViewSelection,
    group: Id,
    rows: Vec<Id>,
) -> bool {
    if !ui.is_visible() || !ui.is_enabled() || ui.ctx().will_discard() { return false; }
    let state_id = Id::new(("view-layout-lower-roster", ui.ctx().viewport_id()));
    let visit = scope.back_id();
    let old = ui.ctx().data(|d| d.get_temp::<LowerFocusRoster>(state_id));
    let changed = old.as_ref().is_some_and(|old| old.visit == visit && old.rows != rows);
    if let Some(old) = old.filter(|old| old.visit == visit && changed) {
        focus.take_press();
        focus.retire_drawer_pointer_for_repaint();
        if let Some(current) = focus.current
            && !rows.contains(&current)
            && let Some(index) = old.rows.iter().position(|id| *id == current)
        {
            let same_group = (old.group == group).then(|| old.rows.iter().enumerate()
                .filter(|(_, id)| rows.contains(id))
                .min_by_key(|(candidate, _)| candidate.abs_diff(index))
                .map(|(_, id)| *id)).flatten();
            focus.redirect_direction(same_group.unwrap_or_else(|| scope.surface_id(selection.surface)));
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(state_id, LowerFocusRoster { visit, group, rows }));
    changed
}

/// Only page-local surface/group selection, read-only Browse navigation and Back can leave the renderer.
pub(super) fn draw_selected(
    ui: &Ui,
    focus: &mut Focus,
    left: f32,
    top: f32,
    width: f32,
    scale: f32,
    scope: ReadOnlyVisit,
    snapshot: &ViewLayoutSnapshot,
    current_choice: &BindingChoice,
    selection: ViewSelection,
    back_requested: bool,
    armed: bool,
) -> (f32, Option<ViewLayoutIntent>) {
    if !snapshot.matches(scope, current_choice) {
        return (0.0, None);
    }
    if back_requested {
        return (0.0, Some(ViewLayoutIntent::Back));
    }
    if width <= 0.0 || !width.is_finite() || !left.is_finite() || !top.is_finite() {
        return (0.0, None);
    }
    let s = crate::bigpicture::steam_ui::primitives::sanitize_scale(scale);
    let clip = ui.clip_rect();
    // Match the real visible column: at high text scale or a cropped host
    // viewport, painting an offscreen-sized pill makes its full-hit guard fail.
    let right = (left + width).min(clip.right());
    let left = left.max(clip.left());
    let width = right - left;
    if !clip.is_finite() || !clip.is_positive() || !width.is_finite() || width <= 0.0 {
        return (0.0, None);
    }
    let doc = snapshot.displayed_document(selection);
    let source_group = doc.and_then(|doc| doc.group(selection));
    let rear = snapshot.rear_group(selection, source_group);
    let original = rear.as_ref().or(source_group);
    let native = snapshot.command_group(scope, selection, original);
    let group = native.as_ref().or(original);
    let (lower_group, selected_rows) = lower_rows(snapshot, scope, selection, doc, group);
    let lower_changed = reconcile_lower_focus(ui, focus, scope, selection, lower_group,
        selected_rows.iter().filter_map(|(_, id)| *id).collect());
    let show_diagram = snapshot.has_source_mapping(selection);
    let deck_group = group.filter(|_| show_diagram && doc.and_then(|doc| doc.kind) == Some(AuthoredDevice::Deck));
    let side_displaced = reconcile_deck_side_focus(ui, focus, scope, selection, deck_group);

    let column = Rect::from_min_max(pos2(left, clip.top()), pos2(right, clip.bottom()));
    let drag_id = scope.back_id().with(("diagram-body", selection.group, selection.surface == ViewSurface::Desktop));
    let armed = armed && !lower_changed && !side_displaced && ui.is_enabled() && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard();
    // A drag-only background can own the contact immediately, reporting a
    // drag stop even for a stationary tab tap. Give egui the same click/drag
    // threshold used by the foreground controls; real swipes still scroll
    // this column and suppress activation through their release.
    let drag = (armed && column.is_positive()).then(|| ui.interact(column, drag_id, egui::Sense::click_and_drag()));
    let dragging = drag.as_ref().is_some_and(|hit| hit.dragged_by(egui::PointerButton::Primary));
    let drag_owned = dragging || drag.as_ref().is_some_and(|hit| hit.drag_stopped());
    let dy = if dragging { ui.input(|input| input.pointer.delta().y) } else { 0.0 };
    if dy.is_finite() && dy != 0.0 {
        // Same host scrolling as the wheel, including below the diagram in
        // the full mapping list; no second offset to lose on group changes.
        ui.input_mut(|input| input.smooth_scroll_delta.y += dy);
        ui.ctx().request_repaint();
    }
    let mut y = surface_tab_top(top,ui.ctx().content_rect().top(),s);
    let p = ui.painter();
    let steam_skin = paint::is_steam_skin_ctx(ui.ctx());
    let backdrop = Rect::from_min_max(pos2(clip.left(), y.min(top).max(clip.top())), clip.max);
    // The host owns the chrome. Fill only this actually clipped view body;
    // preserve any real save-failure notice painted immediately above top.
    if steam_skin && backdrop.is_positive() {
        p.rect_filled(backdrop, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    }
    let gap = (8.0*s).min(width*0.04).max(1.0);
    let cap_w = (46.0*s).min(width*0.15).max(1.0);
    let pill_w = (150.0*s).min(((width-2.0*cap_w-4.0*gap)*0.5).max(1.0));
    let labels=[t!("Desktop").to_uppercase(),t!("Gamepad").to_uppercase()];
    let pill_h=labels.iter().map(|label|surface_tab_text(p,label,(pill_w-12.0*s).max(1.0),
        s,SpPalette::HIGH_EMPHASIS).size().y+12.0*s).fold((56.0*s).max(44.0),f32::max);
    // Follow real input mode. With multiple groups the host's shoulders
    // navigate groups instead of surfaces; don't advertise a false shortcut
    // on the surface pills in that mode. The pills retain normal A/touch.
    let center_left = left+(width-2.0*pill_w-gap)*0.5;
    let group_count = snapshot.group_count(selection);
    for (next,x) in [(false,left),(true,left+width-cap_w)] {
        let cap = surface_hint(snapshot.pad_input, group_count, next).map(|key|
            match key {
                "LB" => DeckKey::Glyph(SteamGlyph::Lb),
                "RB" => DeckKey::Glyph(SteamGlyph::Rb),
                _ => DeckKey::Cap(key),
            });
        if let Some(cap) = cap {
            let cap_h = (28.0*s).min(pill_h).max(1.0);
            let cap_rect = Rect::from_min_size(pos2(x,y+(pill_h-cap_h)*0.5),vec2(cap_w,cap_h));
            deck_key(p,cap_rect,cap,s);
            let control = if next { crate::shell::ControllerNoticeTop::RightShoulder }
                else { crate::shell::ControllerNoticeTop::LeftShoulder };
            crate::shell::protect_visible_controller_top(ui.ctx(), control, cap_rect.intersect(clip));
        }
    }
    let armed = armed && !drag_owned;
    let mut surface_intent=None;
    for (i,surface) in [ViewSurface::Desktop,ViewSurface::Gamepad].into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(center_left+i as f32*(pill_w+gap),y),vec2(pill_w,pill_h));
        let hit=surface_tab(ui,focus,scope.surface_id(surface),r,&labels[i],selection.surface==surface,
            armed&&surface_intent.is_none(),s);
        // Both actual adaptive tab rectangles are painted controls even if
        // inactive/unarmed. Reserve only the current clipped selector band.
        if steam_skin&&ui.is_visible()&&ui.opacity()>0.0 {
            crate::shell::protect_visible_controller_view_tabs(ui.ctx(),r.intersect(clip));
        }
        if hit&&selection.surface!=surface&&surface_intent.is_none() {
            surface_intent=Some(ViewLayoutIntent::SelectSurface(surface));
        }
    }
    // Finish the real two-tab paint before returning any selection. A
    // left-tab click must not erase the other receipt on its retiring pass.
    if let Some(intent)=surface_intent {return (y+pill_h-top,Some(intent));}
    y += pill_h+gap;
    let preview_identity = snapshot.preview_identity.as_ref().filter(|_| selection.surface == ViewSurface::Gamepad);
    let mut status = if let Some(identity) = preview_identity {
        let preview = format!("{}\n{identity}", t!("Preview only. No settings will be written."));
        if source_group.is_none() { format!("{preview}\n{}",t!("No mappings to preview.")) } else { preview }
    } else if source_group.is_some() {
        let status = format!("{} · {}",t!("Read-only"),t!("Saved layout. Runtime bindings not verified."));
        if let Some(identity)=snapshot.resolved_identity.as_ref() {
            format!("{status}\n{identity}")
        } else { status }
    } else if selection.surface == ViewSurface::Gamepad && let Some(identity)=snapshot.resolved_identity.as_ref() {
        // Parsed, exact source with no group is known metadata, not a proven
        // mapped controller. Keep provenance and explicitly missing bindings.
        format!("{}  {}\n{}\n{}",t!("Read-only"),snapshot.unresolved_caption(selection.surface),
            t!("Saved layout. Runtime bindings not verified."),identity)
    } else if rear.is_some() {
        format!("{} · {}\n{}",t!("Read-only"),snapshot.unresolved_caption(selection.surface),
            t!("Saved layout. Runtime bindings not verified."))
    } else {
        format!("{} · {}",t!("Read-only"),snapshot.unresolved_caption(selection.surface))
    };
    let local = snapshot.local_buttons.as_ref().filter(|map|
        snapshot.may_show_local_buttons(selection) && map.physical_diagram().is_some() && map.buttons.buttons().is_some());
    if local.is_some() {
        status.push('\n');
        status.push_str(t!("Local SDL input mapping. Not a Steam layout, desktop mapping or in-game action."));
    }
    if preview_identity.is_none() && let Some(caption)=snapshot.rear_status_caption(selection.surface)
        && !status.contains(caption) && (show_diagram || rear.is_some() || caption!=t!("Not saved")) {
        status.push('\n');
        status.push_str(caption);
    }
    if !show_diagram {
        // One honest source caption and compact, actually actionable
        // navigation. A screenful of invented Unknown controls is not a
        // layout; actual saved details, if any, remain ordered below.
        use crate::shell::ControllerViewEmpty;
        let desktop = selection.surface == ViewSurface::Desktop;
        let paint_witness = |control, rect| protect_empty_view_control(ui, clip, steam_skin, control, rect);
        // The reference places Desktop Configuration over the selector and
        // only draws bindings backed by its source. Keep that identity
        // readable in a compact panel instead of fabricating its diagram.
        let status: std::borrow::Cow<'_, str> = if desktop { format!("{}\n{status}", t!("Desktop Configuration")).into() } else { status.as_str().into() };
        let panel_w = if desktop { (440.0*s).min(width) } else { width };
        let center_x = left+width*0.5;
        let info=cfg_paint::summary_text(p,&status,(panel_w-2.0*gap).max(1.0),16.0*s,SpPalette::GREYNEUTRAL_12);
        let info_rect=Rect::from_center_size(pos2(center_x,y+info.size().y*0.5+gap),info.size());
        let buttons_y=y+info.size().y+2.0*gap;
        let browse=snapshot.can_browse(selection);
        let actions_w=if desktop {(panel_w-2.0*gap).max(1.0)}else{width};
        let back_w=(96.0*s).min(actions_w*0.38).max(1.0);
        let browse_w=(220.0*s).min((actions_w-back_w-gap).max(1.0));
        let back_h=cfg_paint::summary_text(p,t!("Back"),(back_w-8.0*s).max(1.0),15.0*s,SpPalette::HIGH_EMPHASIS).size().y+8.0*s;
        let browse_h=if browse {cfg_paint::summary_text(p,t!("Browse Layouts"),(browse_w-8.0*s).max(1.0),15.0*s,SpPalette::HIGH_EMPHASIS).size().y+8.0*s}else{0.0};
        let h=(38.0*s).max(44.0).max(back_h).max(browse_h);
        let action_bottom=buttons_y+h;
        if desktop {
            let panel=Rect::from_min_size(pos2(center_x-panel_w*0.5,y),vec2(panel_w,action_bottom+gap-y));
            p.rect_filled(panel,paint::radius(4.0*s),SpPalette::GREYNEUTRAL_3);
        }
        let info_ink=info.mesh_bounds.translate(info_rect.min-info.rect.min);
        paint::line_galley(p,info_rect.center(),egui::Align2::CENTER_CENTER,&status,info,SpPalette::GREYNEUTRAL_12);
        paint_witness(ControllerViewEmpty::Status,info_ink);
        let occupied=back_w+if browse{gap+browse_w}else{0.0};
        let back=Rect::from_min_size(pos2(center_x-occupied*0.5,buttons_y),vec2(back_w,h));
        p.rect_filled(back,paint::radius(4.0*s),SpPalette::GREYNEUTRAL_6);
        let back_hit=pill(ui,focus,scope.back_id(),back,t!("Back"),false,armed,s);
        paint_witness(ControllerViewEmpty::Back,back);
        let browse_hit=if browse {
            let button=Rect::from_min_size(pos2(back.right()+gap,buttons_y),vec2(browse_w,h));
            p.rect_filled(button,paint::radius(4.0*s),SpPalette::GREYNEUTRAL_6);
            let hit=pill(ui,focus,scope.browse_id(),button,t!("Browse Layouts"),false,armed&&!back_hit,s);
            paint_witness(ControllerViewEmpty::Browse,button);
            hit
        }else{false};
        // Preserve all actually painted hit bounds in the retiring frame,
        // but never allow the same confirmation to activate both actions.
        if back_hit {return (action_bottom-top,Some(ViewLayoutIntent::Back));}
        if browse_hit {return (action_bottom-top,Some(ViewLayoutIntent::Browse));}
        y=action_bottom+gap;
        if let Some(local) = local && let Some(rows) = local.buttons.buttons() && let Some(kind)=local.physical_diagram() {
            let local_group=local_button_group(rows);
            if kind == client::pads::LocalButtonOrigin::OdinHandheld {
                let rect=Rect::from_min_size(pos2(left,y),vec2(width,(width*VIEW_HANDHELD_LOWER_START_RATIO).max(1.0)));
                y=paint_handheld_diagram_focused(ui,rect,s,Some(&local_group),None)+gap;
                // Guide has no position in the official handheld outline.
                if let Some(binding)=local_group.bindings.iter().find(|b|b.source=="guide") {
                    let text=format!("Guide  ←  {}",binding.label);
                    let ink=paint::wrapped(p,pos2(left,y),&text,w::font(15.0*s),
                        SpPalette::GREYNEUTRAL_12,width,usize::MAX);
                    protect_view_binding_paint(ui,[ink],p.clip_rect());
                    y=ink.bottom()+gap;
                }
            } else {
                y=paint_local_schematic(ui,left,y,width,s,&local_group)+gap;
            }
        } else {
            // Even when the SDL mapping proof is absent, both surfaces have a
            // real, explanatory body. Only the current passive device name is
            // eligible here, with a neutral outline carrying no key/action.
            y=paint_unmapped_overview(ui,left,y,width,s,selection,
                snapshot.observed_device.as_deref())+gap;
        }
    } else {
        // One short source-kind cue above actual mapping, no duplicate
        // variable-height title/Back block. The complete verified/preview
        // source explanation remains below the diagram at every scale.
        let cue=if preview_identity.is_some(){t!("Preview")}else{t!("Read-only")};
        let info=cfg_paint::summary_text(p,cue,(width-2.0*gap).max(1.0),14.0*s,SpPalette::GREYNEUTRAL_12);
        let lead=(if group_count<=1&&width>=760.0*s{48.0*s}else{24.0*s}).max(info.size().y+8.0*s);
        paint::line_galley(p,pos2(left+width*0.5,y+lead*0.5),egui::Align2::CENTER_CENTER,
            cue,info,SpPalette::GREYNEUTRAL_12);
        y+=lead;
    }
    if let Some(group) = group.filter(|_| group_count>1) {
        let progress=format!("{} / {} · {}",selection.group+1,group_count,group.caption());
        let side=(76.0*s).min(width*0.20).max(1.0);
        let title_w=(width-2.0*side-2.0*gap).max(1.0);
        let title=cfg_paint::summary_text(p,&progress,title_w,15.0*s,SpPalette::HIGH_EMPHASIS);
        // Source identity strings can vary between already-parsed sets.
        // Reserve their widest actual wrapped band once for this document
        // so switching between its long and short group names is stable.
        let max_title_h=(0..group_count).filter_map(|index|doc.and_then(|d|d.group(
            ViewSelection{group:index,..selection})).map(|g|format!("{} / {} · {}",index+1,group_count,g.caption())))
            .map(|label|cfg_paint::summary_text(p,&label,title_w,15.0*s,SpPalette::HIGH_EMPHASIS).size().y)
            .fold(title.size().y,f32::max);
        let h=(38.0*s).max(44.0).max(max_title_h+4.0*s);
        let mut group_intent=None;
        for (next,x) in [(false,left),(true,left+width-side)] {
            let label = if snapshot.pad_input { if next { "RB" } else { "LB" } }
                else if next { "›" } else { "‹" };
            let r=Rect::from_min_size(pos2(x,y),vec2(side,h));
            let target=snapshot.shoulder_target(selection,if next {1}else{-1});
            let hit=pill(ui,focus,scope.group_button(next),r,label,false,armed&&group_intent.is_none(),s);
            // In pad group mode the actual LB/RB controls are these two
            // buttons instead of the hidden top hints. Keep each separate.
            if snapshot.pad_input&&steam_skin&&ui.is_visible()&&ui.opacity()>0.0 {
                let control=if next{crate::shell::ControllerNoticeTop::RightShoulder}else{crate::shell::ControllerNoticeTop::LeftShoulder};
                crate::shell::protect_visible_controller_top(ui.ctx(),control,r.intersect(clip));
            }
            if hit&&selection!=target&&group_intent.is_none() {
                group_intent=Some(ViewLayoutIntent::SelectGroup(target.group,next));
            }
        }
        let title_clip = p.with_clip_rect(p.clip_rect().intersect(
            Rect::from_min_size(pos2(left + side + gap, y), vec2(title_w, h)),
        ));
        paint::line_galley(&title_clip,pos2(left+width*0.5,y+h*0.5),egui::Align2::CENTER_CENTER,
            &progress,title,SpPalette::HIGH_EMPHASIS);
        if let Some(intent)=group_intent{return (y+h-top,Some(intent));}
        y += h+gap;
    }
    let diagram_ratio=if doc.and_then(|d|d.kind)==Some(AuthoredDevice::Deck){VIEW_HANDHELD_LOWER_START_RATIO}else{0.30};
    let diagram=Rect::from_min_size(pos2(left,y+gap),vec2(width,(width*diagram_ratio).max(1.0)));
    if show_diagram {
        let diagram_focus = DiagramFocus { focus, scope, selection };
        y = match (doc.and_then(|doc|doc.kind),group,source_group) {
            (Some(AuthoredDevice::Deck),Some(group),_) => paint_document_diagram_focused(
                ui,diagram,s,SummaryDeviceKind::SteamDeck,group,Some(diagram_focus)),
            (Some(AuthoredDevice::Xbox),Some(group),_) => paint_document_diagram_focused(
                ui,diagram,s,SummaryDeviceKind::Xbox,group,Some(diagram_focus)),
            (Some(AuthoredDevice::PlayStation),Some(source),Some(_)) => paint_approximate_document_diagram(
                ui,diagram,s,paint::GlyphFamily::PlayStation,source,diagram_focus),
            (Some(AuthoredDevice::Nintendo),Some(source),Some(_)) => paint_approximate_document_diagram(
                ui,diagram,s,paint::GlyphFamily::Nintendo,source,diagram_focus),
            // Valid source commands, but no recognized physical family:
            // list the actual commands, never guess a device silhouette.
            _ => paint::wrapped(p,pos2(left,y),t!("Controller"),w::font(16.0*s),
                SpPalette::GREYNEUTRAL_12,width,usize::MAX).bottom(),
        } + gap;
        let (footer_bottom,back)=mapped_source_footer(ui,focus,left,y,width,s,gap,scope,&status,armed);
        y=footer_bottom;
        if back{return (y-top,Some(ViewLayoutIntent::Back));}
    }
    for (row, id) in &selected_rows {
        let size = (if row.section { 22.0 } else { 18.0 }) * s;
        let max_w = (width - 16.0 * s).max(1.0);
        let text_pos = pos2(left + 8.0 * s, y + 6.0 * s);
        let galley = cfg_paint::summary_text(p, &row.text, max_w, size, Color32::WHITE);
        let rect = Rect::from_min_max(
            pos2(left, y),
            pos2(left + width, (text_pos.y + galley.size().y + 6.0 * s).max(y + 44.0)),
        );
        let mut focused_steam = false;
        if let Some(id) = *id {
            // Register even if clipped, so the page's existing Focus scroll
            // can reveal every genuine binding without an edit affordance.
            let hit = focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
            if hit.focused {
                // Keep a still-visible source at the existing offset. If the
                // roster shifted its ink out of view, reveal that same ID
                // through the host's existing scroll rather than its old index.
                if lower_changed && rect.intersect(ui.clip_rect()).height()
                    < rect.height().min(ui.clip_rect().height()) {
                    focus.moved = true;
                }
                if steam_skin {
                    p.rect_filled(rect, egui::CornerRadius::ZERO, SpPalette::FOCUS_BG);
                    focus.hide_ring();
                    focused_steam = true;
                } else {
                    focus.ring_around(rect, 4.0 * s);
                }
            }
        }
        let color = if focused_steam {
            Color32::BLACK
        } else if row.section {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_12
        };
        let galley = cfg_paint::summary_text(p, &row.text, max_w, size, color);
        let label_rect = paint::line_galley(p, text_pos, egui::Align2::LEFT_TOP, &row.text, galley, color);
        // The full binding list can be scrolled into the same corner. Do not
        // trade the diagram collision for another visible description.
        protect_view_binding_paint(ui, [if focused_steam { rect } else { label_rect }], p.clip_rect());
        y = rect.bottom() + 4.0 * s;
    }
    (y - top, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::finish_frame;
    use client::{
        Control, Output, TemplateChoice, BuiltInTemplate,
        pads::templates::{ControllerTemplateId, InputBinding, InputSource},
    };

    const W26_LAYOUT: &str = r#""controller_mappings" {
        "controller_type" "controller_neptune"
        "actions" { "one" { "title" "First group" } "two" { "title" "Second group" } }
        "group" { "id" "1" "mode" "four_buttons" "inputs" {
            "button_a" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
        } }
        "group" { "id" "2" "mode" "four_buttons" "inputs" {
            "button_b" { "activators" { "press" { "bindings" { "binding" "game_action two different_action" } } } }
        } }
        "preset" { "id" "0" "name" "one" "group_source_bindings" { "1" "button_diamond active" "2" "button_diamond inactive" } }
        "preset" { "id" "1" "name" "two" "group_source_bindings" { "2" "button_diamond active" } }
    }"#;

    #[test]
    fn m56d_template_source_flip_reopen_never_promotes_preview_or_old_scope() {
        let initial = visit();
        let returned = ReadOnlyVisit { generation: initial.generation + 1, ..initial };
        let gamepad = ViewSelection::default();
        let desktop = ViewSelection { surface: ViewSurface::Desktop, group: 0 };
        let official = BindingChoice::Template(TemplateChoice::Installed(
            "synthetic-official.vdf".to_owned().try_into().unwrap(),
        ));
        let community = BindingChoice::Community(56);
        let mut exact = LayoutDocument::parse(W26_LAYOUT).unwrap();
        exact.set_title("Same visible layout");
        let mut sparse = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "actions" {
                "inspect" { "title" "Inspect only" }
                "orphan" { "title" "Not a selectable set" }
            }
            "preset" { "name" "inspect" "group_source_bindings" {} }
        }"#).unwrap();
        sparse.set_title("Same visible layout");
        let before = (exact.write(), sparse.write());

        let mut saved = ViewLayoutSnapshot::from_resolved_snapshot(
            initial, "Synthetic game", &official, Some(&exact), Some(&sparse), None, None, "en",
        ).unwrap();
        saved.set_source_read(Some(super::super::ReadState::Ready));
        assert!(saved.resolved_identity.as_deref().unwrap().contains("Same visible layout"));
        assert!(saved.resolved_digest.is_some());
        assert!(saved.preview_identity.is_none() && saved.preview_document.is_none());
        let second = saved.shoulder_target(gamepad, 1);
        assert_ne!(second, gamepad);
        assert_eq!(saved.group_count(second), 2);
        assert_eq!(saved.displayed_document(second).unwrap().group(second).unwrap().bindings[0].control, Some(Control::B));

        let mut preview = ViewLayoutSnapshot::from_snapshot(
            initial, "Synthetic game", &community, Some(&sparse), None, None, "en",
        ).unwrap();
        preview.set_source_read(Some(super::super::ReadState::Preview));
        assert!(preview.preview_identity.as_deref().unwrap().starts_with(t!("Community")));
        assert!(preview.resolved_identity.is_none() && preview.resolved_digest.is_none());
        assert_eq!(preview.group_count(second), 0);
        assert!(!preview.has_source_mapping(desktop));
        assert!(preview.details.iter().any(|row| row.section && row.text.ends_with("Inspect only")));
        assert!(!preview.details.iter().any(|row| row.text.contains("Not a selectable set")));
        assert!(!saved.same_selected_group(&preview, second));

        let mut failed = ViewLayoutSnapshot::from_snapshot(
            initial, "Synthetic game", &community, None, None, None, "en",
        ).unwrap();
        failed.set_source_read(Some(super::super::ReadState::Failed));
        assert_eq!(failed.unresolved_caption(gamepad.surface), t!("Source layout unavailable"));
        assert!(failed.preview_identity.is_none() && failed.details.is_empty());
        assert!(!failed.same_selected_group(&preview, gamepad));

        let mut fresh = ViewLayoutSnapshot::from_resolved_snapshot(
            returned, "Synthetic game", &official, Some(&exact), None, None, None, "en",
        ).unwrap();
        fresh.set_source_read(Some(super::super::ReadState::Ready));
        assert!(!saved.matches(returned, &official));
        assert!(!preview.matches(initial, &official));
        assert!(fresh.matches(returned, &official));
        assert!(fresh.same_selected_group(&saved, second));
        assert_eq!((exact.write(), sparse.write()), before);
    }

    #[test]
    fn m27i_exact_builtin_overrides_but_no_invented_default_or_desktop() {
        let scope=visit();
        let gamepad=ViewSelection::default();
        let desktop=ViewSelection{surface:ViewSurface::Desktop,group:0};
        let empty_choice=BindingChoice::Template(TemplateChoice::BuiltIn(BuiltInTemplate::Gamepad));
        let empty=client::binding_document(&empty_choice,std::path::Path::new(""),0,scope.visit.game).unwrap();
        let mut sheet=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&empty_choice,
            Some(&empty),None,None,None,"en").unwrap();
        sheet.set_source_read(Some(super::super::ReadState::Ready));
        sheet.set_browse_available(true);
        assert!(sheet.resolved_identity.is_some());
        assert_eq!(sheet.unresolved_caption(gamepad.surface),t!("No binding"));
        assert!(!sheet.has_source_mapping(gamepad) && !sheet.has_source_mapping(desktop));
        assert!(sheet.can_browse(gamepad) && sheet.can_browse(desktop));
        assert_eq!(sheet.group_count(gamepad),0);
        let choice=BindingChoice::Template(TemplateChoice::BuiltIn(BuiltInTemplate::Keyboard));
        let doc=client::binding_document(&choice,std::path::Path::new(""),0,scope.visit.game).unwrap();
        let preview=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&choice,None,
            Some(&doc),None,None,"en").unwrap();
        assert!(preview.resolved_identity.is_none() && preview.resolved_digest.is_none());
        assert!(preview.preview_identity.is_some() && preview.has_source_mapping(gamepad));
        assert!(!preview.has_source_mapping(desktop));
        let group=preview.displayed_document(gamepad).unwrap().group(gamepad).unwrap();
        assert!(group.bindings.iter().any(|b|b.control==Some(Control::A)&&
            b.label==Output::parse("key_press SPACE").unwrap().display_label()));
        let forged=LayoutDocument::parse(W26_LAYOUT).unwrap();
        let rejected=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&choice,None,
            Some(&forged),None,None,"en").unwrap();
        assert!(rejected.preview_identity.is_none() && rejected.preview_document.is_none());
        assert!(rejected.details.is_empty());
        let auto=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&BindingChoice::Auto,
            None,Some(&doc),None,None,"en").unwrap();
        assert!(!auto.has_source_mapping(gamepad) && auto.preview_identity.is_none());
    }

    #[test]
    fn m27i_missing_body_is_passive_and_current_name_retires_across_surfaces() {
        let scope=visit();
        let choice=BindingChoice::Auto;
        let mut sheet=ViewLayoutSnapshot::from_snapshot(scope,"Fixture",&choice,None,None,None,"en").unwrap();
        sheet.set_browse_available(true);
        for (width,scale) in [(1788.0,1.38),(620.0,1.5),(304.0,2.07)] {
            let ctx=egui::Context::default();
            ui::install_fonts(&ctx);
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(width+20.0,1600.0));
            for (state, name) in [(super::super::ReadState::Checking,None),
                (super::super::ReadState::Missing,Some("Current observed controller")),
                (super::super::ReadState::Failed,None)] {
                sheet.set_source_read(Some(state));
                sheet.set_observed_device(name);
                for surface in [ViewSurface::Gamepad,ViewSurface::Desktop] {
                    let selection=ViewSelection{surface,group:0};
                    let mut focus=Focus::default();
                    focus.current=Some(scope.surface_id(surface));
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                        focus.begin(ui,None,false);
                        let (height,intent)=draw_selected(ui,&mut focus,10.0,40.0,width,scale,scope,
                            &sheet,&choice,selection,false,true);
                        assert_eq!(intent,None);
                        assert!(height>150.0,"the unavailable body must be real, not only the tiny tabs");
                        assert!(focus.exists(scope.back_id()));
                        assert_eq!(focus.exists(scope.browse_id()),state!=super::super::ReadState::Checking);
                        assert!(!focus.exists(scope.key(1)),"empty overview never fabricates an actionable binding");
                    });
                    finish_frame(&ctx, &mut out);
                    let has=|wanted:&str|out.shapes.iter().any(|shape|matches!(&shape.shape,
                        egui::Shape::Text(t) if t.galley.text().contains(wanted)));
                    assert!(has(t!("Controller")));
                    assert_eq!(has("Current observed controller"),name.is_some());
                    assert!(has(sheet.unresolved_caption(surface)));
                    assert!(!has(t!("Face Buttons")) && !has(t!("Unassigned")));
                }
            }
        }
        sheet.set_observed_device(Some("Old device"));
        sheet.set_observed_device(None);
        assert!(sheet.observed_device.is_none());
    }

    #[test]
    fn w52_native_layout_only_after_auto_missing_never_desktop_saved_or_preview() {
        let selection=ViewSelection::default();
        let mut snapshot=ViewLayoutSnapshot::from_resolved_snapshot(visit(),"Fixture",
            &BindingChoice::Auto,None,None,None,None,"en").unwrap();
        snapshot.browse_available=true;
        for state in [None,Some(super::super::ReadState::Checking),Some(super::super::ReadState::Ready),
            Some(super::super::ReadState::Failed),Some(super::super::ReadState::Preview)] {
            snapshot.source_read=state;
            assert!(!snapshot.may_show_local_buttons(selection));
        }
        snapshot.source_read=Some(super::super::ReadState::Missing);
        assert!(snapshot.may_show_local_buttons(selection));
        assert!(snapshot.can_browse(selection) && !snapshot.has_source_mapping(selection));
        assert!(!snapshot.may_show_local_buttons(ViewSelection{surface:ViewSurface::Desktop,group:0}));
        let doc=LayoutDocument::parse(W26_LAYOUT).unwrap();
        snapshot.document=Some(DocumentView::from_document(&doc));
        assert!(!snapshot.may_show_local_buttons(selection));
        snapshot.preview_document=snapshot.document.take();
        assert!(!snapshot.may_show_local_buttons(selection));
        snapshot.preview_document=None;
        snapshot.preview_identity=Some("Synthetic".into());
        assert!(!snapshot.may_show_local_buttons(selection));
        snapshot.preview_identity=None;
        snapshot.choice=BindingChoice::LocalFile("synthetic-unused.vdf".into());
        assert!(!snapshot.may_show_local_buttons(selection));
    }

    #[test]
    fn w52_native_layout_schematic_draws_actual_swapped_buttons_and_unknowns_at_150_percent() {
        let group=local_button_group(&[("a","b8".into()),("b","b0".into()),("dpleft","h0.8".into())]);
        assert_eq!(group.bindings.iter().filter(|b|b.control==Some(Control::A)).count(),1);
        assert!(group.mapping_uncertain);
        for (width,s) in [(840.0,1.0),(610.0,1.25),(510.0,1.5),(275.0,1.5)] {
            let ctx=egui::Context::default();
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(900.0,2400.0));
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                let bottom=paint_local_schematic(ui,12.0,16.0,width,s,&group);
                assert!(bottom>16.0 && bottom<screen.bottom());
            });
            finish_frame(&ctx, &mut out);
            for wanted in ["SDL b8","SDL b0","SDL h0.8",t!("Unknown")] {
                let row=out.shapes.iter().find(|v|matches!(&v.shape,egui::Shape::Text(text)
                    if text.galley.text().contains(wanted))).unwrap_or_else(||panic!("missing {wanted} at {width}/{s}"));
                let gap=(8.0*s).min(width*0.04);
                let col=if width>=280.0*s {(width-3.0*gap)*0.5} else {width-2.0*gap};
                assert!(row.clip_rect.width()<=col+0.01 && row.clip_rect.left()>=12.0+gap-0.01
                    && row.clip_rect.right()<=12.0+width-gap+0.01 && row.clip_rect.is_positive(),
                    "row clip reaches a neighboring lane at {width}/{s}: {:?}",row.clip_rect);
            }
        }
    }

    #[test]
    fn w43_view_only_reuses_shared_caption_sanitizer() {
        let caption = " \u{202e}e\u{301}\n\u{6d4b}\u{8bd5}\u{0000}\u{2069} ";
        let expected = "e\u{301}\n\u{6d4b}\u{8bd5}";
        assert_eq!(binding_caption(caption), expected);
        assert_eq!(metadata_caption(caption).as_deref(), Some(expected));
        assert_eq!(metadata_caption(" \u{2066}#raw_token\u{2069}"), None);
        assert_eq!(metadata_caption(" \u{0000}\u{202e} "), None);
        let long = format!("{}e\u{301}\nlast 👩‍💻", "界".repeat(200));
        let marked = format!("\u{202a}\u{2067}{long}\u{2068}\u{0000}\u{202c}");
        assert_eq!(super::super::super::summary_caption(&marked), long);
        assert_eq!(binding_caption(&marked), long);
        assert_eq!(metadata_caption(&marked).as_deref(), Some(long.as_str()));
        assert_eq!(super::super::super::summary_caption("\r\t\n"), "\n");
    }

    #[test]
    fn w33_view_only_uses_shared_configurator_for_saved_binding() {
        let group = DocumentGroup {
            title: "Fixture".into(),
            is_layer: Some(false),
            mapping_uncertain: false,
            bindings: vec![
                DocumentBinding {
                    pad_icon: None,
                    focus_key: None,
                    source: "switch".into(),
                    input: "left_bumper".into(),
                    label: "Fixture binding".into(),
                    control: Some(Control::LB),
                },
                DocumentBinding {
                    pad_icon: Some(ConfiguratorIcon::TrackpadTouchRight),
                    focus_key: None,
                    source: "right_trackpad".into(),
                    input: "touch".into(),
                    label: "Pad".into(),
                    control: None,
                },
            ],
        };
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 520.0));
        let diagram = Rect::from_min_size(pos2(10.0, 10.0), vec2(833.0, 468.5));
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| { paint_document_diagram(ui, diagram, 1.0, SummaryDeviceKind::SteamDeck, &group); },
        );
        finish_frame(&ctx, &mut output);
        // The production diagram must prefer the canonical name when known and
        // retain the document-owned input for the unmapped trackpad binding.
        for caption in ["LB · Fixture binding", "touch · Pad"] {
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::Text(text) if text.galley.text().contains(caption)
            )), "missing diagram caption {caption}");
        }
    }

    #[test]
    fn w40_summary_read_only_diagram_keeps_all_same_group_commands_in_order() {
        let group = DocumentGroup {
            title: "Selected only".into(),
            is_layer: Some(false),
            mapping_uncertain: false,
            bindings: (0..7).map(|index| DocumentBinding {
                pad_icon: None,
                focus_key: None,
                source: "button_diamond".into(),
                input: "button_a".into(),
                label: format!("command {index} {} END{index}", "e\u{301} ".repeat(160)),
                control: Some(Control::A),
            }).collect(),
        };
        let other = DocumentGroup { title: "Other".into(), is_layer: Some(false), mapping_uncertain: false, bindings: Vec::new() };
        let buckets = document_callouts(&group, SummaryDeviceKind::Xbox);
        assert_eq!(buckets[5].len(), 7);
        for (index, (glyph, label)) in buckets[5].iter().enumerate() {
            assert_eq!(*glyph, ConfiguratorIcon::Glyph(SteamGlyph::FaceConfirm));
            assert!(label.starts_with(&format!("A · command {index} ")));
            assert!(label.ends_with(&format!("END{index}")));
            assert_eq!(label.matches("e\u{301}").count(), 160);
        }
        assert!(document_callouts(&other, SummaryDeviceKind::Xbox)[5].is_empty());

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 520.0));
        let nominal = Rect::from_min_size(pos2(10.0, 10.0), vec2(833.0, 468.5));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let bottom = paint_document_diagram(ui, nominal, 1.5, SummaryDeviceKind::Xbox, &group);
            assert!(bottom > nominal.bottom());
            let scroll_at_end = bottom - screen.bottom();
            assert!(scroll_at_end > 0.0);
            assert!((bottom - scroll_at_end - screen.bottom()).abs() < 0.01);
        });
        finish_frame(&ctx, &mut out);
    }

    fn m43g_command_fixture() -> (serde_json::Value, Vec<client::pads::NativeBindingGroup>, ReadOnlyVisit,
        LayoutDocument, ViewLayoutSnapshot) {
        use client::pads::{NativeActivator as A, NativeCommand, NativeCommandProgram, NativeSource, NativeTarget as T};
        let scope = ReadOnlyVisit { visit: ViewVisit { owner: 76561197960265729, ..visit().visit }, ..visit() };
        let doc = LayoutDocument::parse(&W26_LAYOUT.replace("controller_neptune", "controller_xboxone")
            .replace("Second group", "First group")).unwrap();
        let mut sheet = ViewLayoutSnapshot::from_resolved_snapshot(scope, "Fixture", &BindingChoice::Auto,
            Some(&doc), None, None, None, "en").unwrap();
        sheet.set_source_read(Some(super::super::ReadState::Ready));
        let exact = serde_json::json!({"scope_version":2, "owner":scope.visit.owner, "account":1, "game":42,
            "login_epoch":9, "choice":BindingChoice::Auto, "layout_sha256":sheet.resolved_digest.as_ref().unwrap(),
            "copy_sha256":"b".repeat(64), "set":"one", "index":0,
            "device":{"backend":"SDL3","id":"fixture-one","vendor":0x28de,"product":0x1205,"generation":8,"epoch":"fixture"}});
        let bank = client::pads::NativeBindingGroup { scope: exact.clone(), entries: Default::default(),
            commands: [(NativeSource::RtFull, NativeCommandProgram { commands: vec![
                NativeCommand { id:4, target:T::X, activator:A::Press, subcommands:vec![T::Lb] },
                NativeCommand { id:9, target:T::Y, activator:A::LongPress { hold_ms:500 }, subcommands:vec![] },
            ] })].into(), menus:Default::default() };
        (exact, vec![bank], scope, doc, sheet)
    }

    #[test]
    fn m43g_saved_commands_require_the_exact_bank_and_current_read() {
        use super::super::{ReadState, RearViewReadback, SavedNativeCommands};
        let (exact, groups, scope, _, mut sheet) = m43g_command_fixture();
        let saved = SavedNativeCommands::from_groups(&exact, &groups).unwrap();
        for (key,value) in [
            ("owner",serde_json::json!(76561197960265730u64)), ("game",serde_json::json!(43)),
            ("login_epoch",serde_json::json!(10)), ("copy_sha256",serde_json::json!("e".repeat(64))),
            ("choice",serde_json::json!(BindingChoice::Community(73))), ("layout_sha256",serde_json::json!("f".repeat(64))),
            ("set",serde_json::json!("two")), ("index",serde_json::json!(1)),
        ] {
            let mut changed = exact.clone(); changed[key] = value;
            assert!(SavedNativeCommands::from_groups(&changed, &groups).is_none(), "{key}");
        }
        for (key,value) in [("id",serde_json::json!("fixture-two")),("generation",serde_json::json!(9)),("epoch",serde_json::json!("new"))] {
            let mut changed = exact.clone(); changed["device"][key] = value;
            assert!(SavedNativeCommands::from_groups(&changed, &groups).is_none(), "same-model endpoint {key}");
        }
        assert!(SavedNativeCommands::from_groups(&exact, &[groups[0].clone(),groups[0].clone()]).is_none());
        let selection = ViewSelection::default();
        sheet.set_saved_commands(Some(saved.clone()));
        let rows = |sheet:&ViewLayoutSnapshot, scope, selection| {
            let group = sheet.displayed_document(selection).and_then(|d|d.group(selection));
            sheet.command_group(scope, selection, group)
        };
        assert!(rows(&sheet, scope, selection).is_some());
        assert!(rows(&sheet, ReadOnlyVisit{ generation:scope.generation+1, ..scope }, selection).is_none());
        assert!(rows(&sheet, scope, ViewSelection{group:1,..selection}).is_none());
        assert!(rows(&sheet, scope, ViewSelection{surface:ViewSurface::Desktop,group:0}).is_none());
        for state in [ReadState::Checking, ReadState::Preview, ReadState::Missing, ReadState::Failed] {
            let mut bad = sheet.clone(); bad.set_source_read(Some(state)); bad.set_saved_commands(Some(saved.clone()));
            assert!(rows(&bad, scope, selection).is_none());
        }
        sheet.set_rear_status(Some(ReadState::Ready), RearViewReadback::ReadUnavailable);
        sheet.set_saved_commands(Some(saved));
        assert!(rows(&sheet, scope, selection).is_none());
    }

    #[test]
    fn m43g_view_layout_draws_saved_triggers_separately_without_replacing_vdf() {
        let (exact, groups, scope, doc, mut sheet) = m43g_command_fixture();
        let original = doc.write();
        let before = groups[0].clone();
        let saved = super::super::SavedNativeCommands::from_groups(&exact, &groups).unwrap();
        sheet.set_saved_commands(Some(saved));
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let gamepad = ViewSelection::default();
        for (selection, present) in [(gamepad,true),(ViewSelection{group:1,..gamepad},false),
            (ViewSelection{surface:ViewSurface::Desktop,group:0},false),(gamepad,true)] {
            let raw = egui::RawInput { screen_rect:Some(Rect::from_min_size(pos2(0.0,0.0),vec2(520.0,5400.0))), ..Default::default() };
            let mut answer = None;
            let mut out = ctx.run_ui(raw, |ui| {
                focus.begin(ui, None, false);
                answer = Some(draw_selected(ui, &mut focus, 10.0, 0.0, 490.0, 1.5, scope,
                    &sheet, &BindingChoice::Auto, selection, false, true));
            });
            textures.finish(&mut out);
            let (height,intent) = answer.unwrap();
            assert!(height > 0.0); assert_eq!(intent,None);
            let has = |needle:&str| out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if !text.galley.elided && text.galley.text().contains(needle)));
            assert_eq!(has(&format!("{} → X + LB", t!("Regular press"))), present);
            assert_eq!(has(&format!("{} (500 ms) → Y", t!("Long press"))), present);
            if present {
                assert!(has(t!("Right Trigger Full Pull")) && has(t!("Local override (saved)")));
                assert!(has("Space"), "original VDF command remains independently readable");
            }
        }
        assert_eq!(doc.write(), original);
        assert_eq!(groups[0], before);
    }

    #[test]
    fn w52_readonly_vdf_keeps_press_groups_and_measured_xbox_focus() {
        let caption = format!("{} 完整后缀", "Synthetic українська 操作 ".repeat(9));
        let fixture = r#""controller_mappings" {
            "controller_type" "FIXTURE_DEVICE"
            "actions" { "one" { "title" "First" } "two" { "title" "Second" } }
            "group" { "id" "1" "mode" "switches" "inputs" {
                "left_bumper" { "activators" {
                    "Full_Press" { "bindings" {
                        "binding" "game_action one examine, FIXTURE_CAPTION, "
                        "binding" "key_press VK_11"
                        "binding" "key_press VK_4B"
                    } }
                    "Long_Press" { "bindings" { "binding" "game_action one held, #MISSING_TOKEN, " } }
                    "Release_Press" { "bindings" { "binding" "key_press VK_1B" } }
                } }
            } }
            "group" { "id" "2" "mode" "four_buttons" "inputs" {
                "button_b" { "activators" { "press" { "bindings" { "binding" "game_action two other_group" } } } }
            } }
            "preset" { "id" "0" "name" "one" "group_source_bindings" { "1" "switch active" } }
            "preset" { "id" "1" "name" "two" "group_source_bindings" { "2" "button_diamond active" } }
        }"#;
        let scope = visit();
        let selection = ViewSelection::default();
        let regular = format!("{} · {caption} · one · examine + Key: Ctrl + Key: K", t!("Regular press"));
        let hold = format!("{} · one · held", t!("Button Hold"));
        let release = format!("{} · Key: Esc", t!("Release press"));
        let installed = "grouped-preview.vdf"
            .to_owned()
            .try_into()
            .expect("valid installed template filename");
        for (device, choice) in [
            ("controller_neptune", BindingChoice::Template(TemplateChoice::Installed(installed))),
            ("controller_xboxone", BindingChoice::Community(73)),
        ] {
            let doc = LayoutDocument::parse(&fixture.replace("FIXTURE_DEVICE", device).replace("FIXTURE_CAPTION", &caption)).unwrap();
            let original = doc.write();
            let snapshot = ViewLayoutSnapshot::from_snapshot(scope, "Fixture", &choice, Some(&doc), None, None, "en").unwrap();
            let mapping = snapshot.displayed_document(selection).unwrap();
            let group = mapping.group(selection).unwrap();
            assert_eq!(group.bindings.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(), [regular.as_str(), hold.as_str(), release.as_str()]);
            assert!(group.bindings.iter().all(|b| b.control == Some(Control::LB)));
            let other = snapshot.shoulder_target(selection, 1);
            assert_eq!(mapping.group(other).unwrap().bindings[0].label, "two · other_group");
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1050.0, 3600.0));
            let raw = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            for scale in [1.0, 1.25, 1.5] {
                let mut focus = Focus::default();
                let left = document_callouts(group, SummaryDeviceKind::Xbox);
                let first = DiagramFocus::id(scope, selection, 0, 0, &left[0][0].1);
                let second = DiagramFocus::id(scope, selection, 0, 1, &left[0][1].1);
                let mut original_plate = None;
                for (is_other, target) in [(false, first), (false, second), (
                    true, DiagramFocus::id(scope, other, 5, 0, "xbox-read-only-group"),
                )] {
                    let active = if is_other { other } else { selection };
                    let mut output = ctx.run_ui(raw(), |ui| {
                        focus.current = Some(target);
                        focus.begin(ui, None, true);
                        let (_, intent) = draw_selected(ui, &mut focus, 30.0, 0.0, 990.0, scale,
                            scope, &snapshot, &choice, active, false, true);
                        assert_eq!(intent, None, "an A on a diagram row is not an edit");
                        if device == "controller_xboxone" {
                            assert!(!is_other || !focus.exists(first), "old group target must retire");
                            let (rect, _) = focus.focused().expect("actual diagram focus geometry");
                            assert!(rect.is_finite() && rect.is_positive() && ui.clip_rect().contains_rect(rect));
                            if target == first { original_plate = Some(rect); }
                            if target == second {
                                let original = original_plate.expect("first measured plate");
                                assert!(original.bottom() <= rect.top() + 0.01);
                                assert!(original.height() > rect.height(), "long command must grow its own focus plate");
                            }
                        }
                    });
                    finish_frame(&ctx, &mut output);
                    let has = |label: &str| output.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(text) if !text.galley.elided && text.galley.text().contains(label)));
                    assert_eq!(has(caption.as_str()), !is_other);
                    assert_eq!(has("other_group"), is_other);
                    assert!(!has("#MISSING_TOKEN"));
                }
                let mut out = ctx.run_ui(raw(), |ui| {
                    focus.begin(ui, None, false);
                    assert_eq!(draw_selected(ui, &mut focus, 30.0, 0.0, 990.0, scale, scope,
                        &snapshot, &choice, other, true, true).1, Some(ViewLayoutIntent::Back));
                });
                finish_frame(&ctx, &mut out);
            }
            assert_eq!(doc.write(), original);
        }
    }

    #[test]
    fn w52_readonly_vdf_does_not_guess_a_duplicate_group_definition() {
        let fixture = r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "game_action one candidate_first" } } } }
            } }
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "game_action one candidate_second" } } } }
            } }
            "preset" { "name" "one" "group_source_bindings" { "1" "button_diamond active" } }
        }"#;
        let doc = LayoutDocument::parse(fixture).unwrap();
        let original = doc.write();
        let choice = BindingChoice::Community(71);
        let scope = visit();
        let selection = ViewSelection::default();
        let snapshot = ViewLayoutSnapshot::from_snapshot(scope, "Fixture", &choice, Some(&doc), None, None, "en").unwrap();
        let group = snapshot.displayed_document(selection).unwrap().group(selection).unwrap();
        assert!(group.mapping_uncertain && group.bindings.is_empty());
        assert!(snapshot.details.iter().all(|row| !row.text.contains("candidate_")));
        assert_eq!(empty_callout(Some(group)), t!("Unknown"));
        assert_eq!(doc.write(), original);
    }

    #[test]
    fn w26_view_layout_uses_exact_group_and_device_without_desktop_substitution() {
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let before = doc.write();
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let mapping = snapshot.document.as_ref().unwrap();
        assert_eq!(mapping.kind, Some(AuthoredDevice::Deck));
        assert_eq!(mapping.groups.len(), 2);
        assert_eq!(mapping.groups[0].title, "First group");
        assert_eq!(mapping.groups[0].bindings.len(), 1);
        assert_eq!(mapping.groups[0].bindings[0].control, Some(Control::A));
        assert_eq!(mapping.groups[1].title, "Second group");
        assert_eq!(mapping.groups[1].bindings.len(), 1);
        assert_eq!(mapping.groups[1].bindings[0].control, Some(Control::B));
        assert_eq!(mapping.groups[1].bindings[0].label, "two · different_action");
        let default = ViewSelection::default();
        assert_eq!(snapshot.shoulder_target(default, -1).group, 1);
        assert_eq!(snapshot.shoulder_target(snapshot.shoulder_target(default, 1), 1), default);
        let desktop = ViewSelection { surface: ViewSurface::Desktop, group: 0 };
        assert_eq!(snapshot.group_count(desktop), 0);
        assert_eq!(snapshot.shoulder_target(desktop, 1), desktop);
        assert_eq!(doc.write(), before);
        let unknown = LayoutDocument::parse(&W26_LAYOUT.replace("controller_neptune", "fixture_unknown_family")).unwrap();
        let unknown_view = DocumentView::from_document(&unknown);
        assert_eq!(unknown_view.kind, None);
        assert_eq!(unknown_view.groups, mapping.groups);
    }

    #[test]
    fn w50_explicit_parsed_preview_shows_only_actual_selected_gamepad_group() {
        let mut doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        doc.set_title("Actual local preview fixture");
        let original = doc.write();
        let choice = BindingChoice::LocalFile(std::path::PathBuf::from("synthetic-not-read.vdf"));
        let sheet = ViewLayoutSnapshot::from_snapshot(visit(),"Fixture",&choice,Some(&doc),None,None,"en").unwrap();
        let first = ViewSelection::default();
        let second = sheet.shoulder_target(first,1);
        let desktop = ViewSelection { surface:ViewSurface::Desktop,group:0 };
        assert!(sheet.document.is_none() && sheet.resolved_identity.is_none());
        assert!(sheet.preview_identity.as_ref().unwrap().contains("Actual local preview fixture"));
        assert_eq!(sheet.group_count(first),2);
        assert_eq!(sheet.group_count(desktop),0);
        assert_eq!(sheet.shoulder_target(second,-1),first);
        let mut changed=sheet.clone();
        assert!(sheet.same_selected_group(&changed,first));
        changed.preview_document.as_mut().unwrap().controller_type="different device".into();
        assert!(!sheet.same_selected_group(&changed,first));
        let mut changed=sheet.clone();
        changed.preview_identity=Some("different source".into());
        assert!(!sheet.same_selected_group(&changed,first));
        assert_eq!(sheet.displayed_document(first).unwrap().group(first).unwrap().bindings[0].control,Some(Control::A));
        assert_eq!(sheet.displayed_document(second).unwrap().group(second).unwrap().bindings[0].control,Some(Control::B));
        assert!(!sheet.same_selected_group(&ViewLayoutSnapshot::from_snapshot(visit(),"Fixture",&choice,
            Some(&LayoutDocument::automatic()),None,None,"en").unwrap(),second));

        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1000.0,720.0));
        let ctx=egui::Context::default();
        let mut focus=Focus::default();
        for (selection,want,not_want) in [
            (first,"First group","different_action"),
            (second,"different_action","First group"),
            (desktop,super::super::layout_unresolved(),"different_action"),
        ] {
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                focus.begin(ui,None,false);
                let (_,intent)=draw_selected(ui,&mut focus,16.0,0.0,960.0,1.25,visit(),&sheet,&choice,selection,false,true);
                assert_eq!(intent,None);
            });
            finish_frame(&ctx, &mut output);
            let painted=|label:&str|output.shapes.iter().any(|shape|matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.text().contains(label)));
            assert!(painted(want));
            assert!(!painted(not_want));
            assert!(!painted(t!("Saved layout. Runtime bindings not verified.")));
            assert_eq!(painted("Actual local preview fixture"),selection.surface==ViewSurface::Gamepad);
            assert_eq!(painted(t!("Preview")),selection.surface==ViewSurface::Gamepad);
        }
        for disallowed in [BindingChoice::Auto,BindingChoice::Workshop(77)] {
            let unknown=ViewLayoutSnapshot::from_snapshot(visit(),"Fixture",&disallowed,Some(&doc),None,None,"en").unwrap();
            assert_eq!(unknown.group_count(first),0);
            assert!(unknown.preview_document.is_none() && unknown.preview_identity.is_none());
        }
        assert_eq!(doc.write(),original);
    }

    #[test]
    fn w52_metadata_only_template_preview_paints_exact_source_and_sets() {
        let mut doc = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "actions" {
                "rescue" { "title" "Rescue operations" }
                "orphan" { "title" "Not a preset" }
            }
            "action_layers" { "inspection" { "title" "Inspection layer" } }
            "preset" { "name" "rescue" "group_source_bindings" {} }
            "preset" { "name" "inspection" "group_source_bindings" {} }
        }"#).unwrap();
        doc.set_title("Document-owned layout title");
        let original = doc.write();
        assert!(doc.native_actions().is_empty() && doc.legacy_map().0.is_empty());
        let installed = BindingChoice::Template(TemplateChoice::Installed(
            "metadata-only.vdf".to_owned().try_into().unwrap(),
        ));
        let expected_sets = [
            format!("{}: Rescue operations", t!("Action set")),
            format!("{}: Inspection layer", t!("Action layer")),
        ];
        let scope = visit();
        for (choice, source) in [(installed, t!("Template")), (BindingChoice::Community(71), t!("Community"))] {
            let sheet = ViewLayoutSnapshot::from_snapshot(scope, "Fixture", &choice, Some(&doc), None, None, "en").unwrap();
            let identity = format!("{source} · Document-owned layout title");
            assert_eq!(sheet.preview_identity.as_deref(), Some(identity.as_str()));
            assert!(sheet.preview_document.is_none() && sheet.resolved_identity.is_none());
            assert_eq!(sheet.details.iter().filter(|row| row.section).map(|row| row.text.as_str()).collect::<Vec<_>>(),
                vec![expected_sets[0].as_str(), expected_sets[1].as_str()]);

            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(660.0, 1400.0));
            let mut focus = Focus::default();
            for surface in [ViewSurface::Gamepad, ViewSurface::Desktop] {
                let selection = ViewSelection { surface, group: 0 };
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    let (_, intent) = draw_selected(ui, &mut focus, 12.0, 0.0, 880.0, 1.5, scope,
                        &sheet, &choice, selection, false, true);
                    assert_eq!(intent, None);
                });
                finish_frame(&ctx, &mut output);
                let painted = |label: &str| output.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.text().contains(label)));
                let gamepad = surface == ViewSurface::Gamepad;
                assert_eq!(painted(&identity), gamepad);
                assert_eq!(painted(t!("Preview only. No settings will be written.")), gamepad);
                for caption in &expected_sets {
                    assert_eq!(painted(caption), gamepad);
                }
                assert!(!painted("Not a preset") && !painted(t!("Apply Layout")));
                assert!(!painted(t!("Saved layout. Runtime bindings not verified.")));
            }

            let retired = ReadOnlyVisit { visit: ViewVisit { game: scope.visit.game + 1, ..scope.visit }, ..scope };
            let newer = ReadOnlyVisit { generation: scope.generation + 1, ..scope };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, true);
                for (current, expected) in [(scope, Some(ViewLayoutIntent::Back)), (retired, None), (newer, None)] {
                    let (_, intent) = draw_selected(ui, &mut focus, 12.0, 0.0, 620.0, 1.5, current,
                        &sheet, &choice, ViewSelection::default(), true, true);
                    assert_eq!(intent, expected);
                }
            });
            finish_frame(&ctx, &mut out);
        }
        assert_eq!(doc.write(), original);
    }

    #[test]
    fn w50_resolved_layout_paints_source_name_and_distinct_layer_without_preview_leak() {
        let requested_title = format!("Fixture {} end", "Long layout name 界 ".repeat(8));
        // LayoutDocument::set_title persists at most 128 Unicode scalar values.
        // This fixture must exercise the display of the *stored* title, not
        // invent a longer identity or relax that storage boundary.
        let layout_title = requested_title.chars().take(128).collect::<String>().trim().to_owned();
        assert_eq!(layout_title.chars().count(), 128);
        assert!(layout_title.len() > 128 && !layout_title.ends_with(" end"));
        let raw = W26_LAYOUT.replace(
            r#""actions" { "one" { "title" "First group" } "two" { "title" "Second group" } }"#,
            r#""actions" { "one" { "title" "First group" } }
                "action_layers" { "two" { "title" "Second group" } }"#,
        );
        let mut doc = LayoutDocument::parse(&raw).unwrap();
        doc.set_title(&requested_title);
        assert_eq!(doc.title(), Some(layout_title.as_str()));
        let before = doc.write();
        assert_eq!(LayoutDocument::parse(&before).unwrap().title(), Some(layout_title.as_str()));
        let sheet = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let choice = BindingChoice::Auto;
        let first = ViewSelection::default();
        let layer = sheet.shoulder_target(first, 1);
        assert_eq!(sheet.shoulder_target(layer, -1), first);
        assert_eq!(sheet.document.as_ref().unwrap().group(first).unwrap().is_layer, Some(false));
        assert_eq!(sheet.document.as_ref().unwrap().group(layer).unwrap().is_layer, Some(true));
        assert_eq!(sheet.document.as_ref().unwrap().group(layer).unwrap().bindings[0].control, Some(Control::B));
        assert_eq!(sheet.resolved_identity.as_deref(),
            Some(format!("{} · {layout_title}", t!("Automatic")).as_str()));
        assert!(sheet.preview_identity.is_none() && sheet.preview_document.is_none());
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 900.0));
        let mut focus = Focus::default();
        // The host gives a nominal wider column; the actual clip is the
        // input/paint boundary at 150%. Text wraps and Back stays reachable.
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let (_, intent) = draw_selected(ui, &mut focus, 12.0, 0.0, 900.0, 1.5,
                visit(), &sheet, &choice, layer, false, true);
            assert_eq!(intent, None);
        });
        finish_frame(&ctx, &mut rendered);
        let title = rendered.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text().contains(&layout_title) => Some(text),
            _ => None,
        }).expect("actual resolved layout title painted");
        assert!(title.galley.rows.len() > 1);
        assert!(!title.galley.text().contains(&requested_title));
        assert!(title.pos.x >= 0.0 && title.pos.x + title.galley.size().x <= screen.right()+0.5);
        assert!(rendered.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text().contains(&format!("{}: Second group",t!("Action layer"))))));
        let unknown = ViewLayoutSnapshot::from_snapshot(
            visit(), "Fixture", &choice, Some(&doc), None, None, "en",
        ).unwrap();
        assert!(unknown.resolved_identity.is_none());
        let mut unknown_view = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui,None,false);
            let (_,intent) = draw_selected(ui,&mut focus,12.0,0.0,620.0,1.5,
                visit(),&sheet,&choice,ViewSelection{surface:ViewSurface::Desktop,group:0},false,true);
            assert_eq!(intent,None);
        });
        finish_frame(&ctx, &mut unknown_view);
        assert!(!unknown_view.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text().contains(&layout_title) || text.galley.text().contains("different_action"))));

        // A nominally wider content pane used to place the second pill
        // wholly outside the real clip. Register its actual narrowed hit,
        // then a fresh confirm on that real row must switch the view only.
        let desktop = ViewSelection { surface: ViewSurface::Desktop, group: 0 };
        let gamepad_pill = visit().surface_id(ViewSurface::Gamepad);
        let mut focus = Focus::default();
        focus.current = Some(gamepad_pill);
        let mut neutral = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
            focus.begin(ui,None,false);
            let (_,intent)=draw_selected(ui,&mut focus,12.0,0.0,1400.0,1.5,
                visit(),&sheet,&choice,desktop,false,true);
            assert_eq!(intent,None);
            assert!(focus.exists(gamepad_pill));
            assert!(focus.focused().is_some_and(|(r,_)|ui.clip_rect().contains_rect(r)));
        });
        finish_frame(&ctx, &mut neutral);
        let mut picked=None;
        let mut selected=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
            focus.begin(ui,None,true);
            let (_,intent)=draw_selected(ui,&mut focus,12.0,0.0,1400.0,1.5,
                visit(),&sheet,&choice,desktop,false,true);
            picked=picked.or(intent);
        });
        finish_frame(&ctx, &mut selected);
        assert_eq!(picked,Some(ViewLayoutIntent::SelectSurface(ViewSurface::Gamepad)));
        assert_eq!(doc.write(), before);
    }

    #[test]
    fn w51_resolved_title_preserves_multibyte_128th_scalar_but_not_unsaved_tail() {
        // Deliberately put a three-byte character on the exact character limit.
        // A byte slice or the original editor entry would both fail this test.
        let stored = format!("{}界", "a".repeat(127));
        let requested = format!("{stored}UNSAVED_SUFFIX");
        let mut doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        doc.set_title(&requested);
        let before = doc.write();
        let parsed = LayoutDocument::parse(&before).unwrap();
        assert_eq!(stored.chars().count(), 128);
        assert_eq!(stored.len(), 130);
        assert_eq!(parsed.title(), Some(stored.as_str()));
        let sheet = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&parsed), Some(&doc), None, None, "en",
        ).unwrap();
        assert_eq!(sheet.resolved_identity.as_deref(),
            Some(format!("{} · {stored}", t!("Automatic")).as_str()));
        assert!(sheet.preview_identity.is_none() && sheet.preview_document.is_none());
        let unknown = ViewLayoutSnapshot::from_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, "en",
        ).unwrap();
        assert!(unknown.resolved_identity.is_none() && unknown.preview_identity.is_none());
        assert_eq!(doc.write(), before);
    }

    #[test]
    fn w50_desktop_requires_unique_same_document_machine_key_and_active_bindings() {
        let source = r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "actions" { "Desktop" { "title" "Renamed machine set" } "Gamepad" { "title" "Desktop" } }
            "group" { "id" "11" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
            } }
            "group" { "id" "12" "mode" "four_buttons" "inputs" {
                "button_b" { "activators" { "press" { "bindings" { "binding" "game_action Gamepad GAME_ONLY" } } } }
            } }
            "preset" { "id" "0" "name" "Desktop" "group_source_bindings" { "11" "button_diamond active" } }
            "preset" { "id" "1" "name" "Gamepad" "group_source_bindings" { "12" "button_diamond active" } }
        }"#;
        let doc = LayoutDocument::parse(source).unwrap();
        let desktop = ViewSelection { surface: ViewSurface::Desktop, group: 0 };
        let gamepad = ViewSelection::default();
        let read = DocumentView::from_document(&doc);
        assert_eq!(read.group_count(ViewSurface::Desktop), 1);
        assert_eq!(read.group(desktop).unwrap().bindings[0].control, Some(Control::A));
        assert_eq!(read.group(gamepad).unwrap().bindings[0].control, Some(Control::B));
        assert!(!read.group(desktop).unwrap().bindings.iter().any(|b| b.label.contains("GAME_ONLY")));
        let only_display_caption = source.replace(r#""Desktop" { "title" "Renamed machine set" }"#,
            r#""Other" { "title" "Desktop" }"#).replace(r#""name" "Desktop""#, r#""name" "Other""#);
        let unknown = DocumentView::from_document(&LayoutDocument::parse(&only_display_caption).unwrap());
        assert!(unknown.group(desktop).is_none());
        let duplicate = source.replace(r#""name" "Gamepad""#, r#""name" "Desktop""#);
        let ambiguous = DocumentView::from_document(&LayoutDocument::parse(&duplicate).unwrap());
        assert!(ambiguous.group(desktop).is_none());
        assert!(ambiguous.group(gamepad).is_none());
        let inactive = source.replace(r#""11" "button_diamond active""#, r#""11" "button_diamond inactive""#);
        let unresolved = DocumentView::from_document(&LayoutDocument::parse(&inactive).unwrap());
        assert!(unresolved.group(desktop).is_none());
        assert_eq!(DocumentView::from_document(&doc), read);
    }

    #[test]
    fn w50_unknown_and_long_handheld_layouts_keep_five_real_lanes_and_complete_scroll() {
        let snapshot = ViewLayoutSnapshot::from_snapshot(visit(),"Diagnostic identity",&BindingChoice::Auto,
            None,None,None,"en").unwrap();
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1080.0));
        let mut focus=Focus::default();
        let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
            focus.begin(ui,None,false);
            let (_,intent)=draw_selected(ui,&mut focus,66.0,90.0,1788.0,1.42,visit(),&snapshot,
                &BindingChoice::Auto,ViewSelection::default(),false,true);
            assert_eq!(intent,None);
        });
        finish_frame(&ctx, &mut out);
        let text_shapes=out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(t)=>Some(t), _=>None
        }).collect::<Vec<_>>();
        assert!(text_shapes.iter().any(|t|t.galley.text().contains(super::super::layout_unresolved())));
        assert!(!text_shapes.iter().any(|t|t.galley.text()==i18n::t!("Unknown")));
        assert!(!text_shapes.iter().any(|t|t.galley.text()==i18n::t!("Face Buttons")));
        assert!(!text_shapes.iter().any(|t|t.galley.text().contains("Diagnostic identity")));
        // Retain the original lower-level diagnostic geometry assertions:
        // they now explicitly exercise the diagram painter, not an absent
        // source pretending to be an actual controller layout.
        let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
            paint_handheld_diagram(ui,Rect::from_min_size(pos2(66.0,90.0),vec2(1788.0,536.4)),1.42,None);
        });
        finish_frame(&ctx, &mut out);
        let text_shapes=out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(t)=>Some(t), _=>None
        }).collect::<Vec<_>>();
        let heading_pos = |heading:&str| text_shapes.iter().find(|shape|shape.galley.text()==heading).map(|shape|shape.pos);
        let positions=[t!("D-Pad"),t!("Left Stick"),t!("Gyro"),t!("Right Stick"),t!("Face Buttons")]
            .map(|h| heading_pos(h).expect("actual five headings"));
        assert!(positions.windows(2).all(|pair|pair[0].x<pair[1].x && (pair[0].y-pair[1].y).abs()<0.1));
        assert!(text_shapes.iter().any(|t|t.galley.text()==i18n::t!("Unknown")));
        assert!(!text_shapes.iter().any(|t|t.galley.text().contains("Diagnostic identity")));
        for scale in [1.0,1.5] {
            let ctx=egui::Context::default();
            ui::install_fonts(&ctx);
            let narrow=Rect::from_min_size(pos2(0.0,0.0),vec2(360.0,8000.0));
            let group=DocumentGroup {title:"Actual group".into(),is_layer:Some(false),mapping_uncertain: false,bindings:vec![
                DocumentBinding {pad_icon: None,focus_key: None,source:"button_diamond".into(),input:"button_a".into(),
                    control:Some(Control::A),label:format!("{} END-OF-REAL-BINDING", "long command ".repeat(80))},
                DocumentBinding {pad_icon: Some(ConfiguratorIcon::TrackpadTouchLeft),focus_key: None,source:"left_trackpad".into(),input:"touch".into(),control:None,label:"Genuine pad".into()}
            ]};
            let mut end=0.0;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(narrow),..Default::default()},|ui| {
                end=paint_handheld_diagram(ui,Rect::from_min_size(pos2(10.0,0.0),vec2(340.0,200.0)),scale,Some(&group));
            });
            finish_frame(&ctx, &mut out);
            assert!(end>600.0);
            assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text().contains("END-OF-REAL-BINDING"))));
            for shape in &out.shapes {
                if let egui::Shape::Text(t)=&shape.shape {
                    assert!(shape.clip_rect.left()>=9.9 && shape.clip_rect.right()<=350.1);
                    assert!(t.pos.x>=shape.clip_rect.left()-1.0);
                    assert!(t.pos.x+t.galley.size().x<=shape.clip_rect.right()+1.0);
                }
            }
        }
    }

    #[test]
    fn w52_view_tabs_and_source_footer_use_stable_actual_geometry() {
        let scope=visit();
        let choice=BindingChoice::Auto;
        let selection=ViewSelection::default();
        let mut short_doc=LayoutDocument::parse(W26_LAYOUT).unwrap();
        short_doc.set_title("Fixture short layout");
        let mut long_doc=short_doc.clone();
        let long_request=format!("{} REAL-SOURCE-END","Very long synthetic title 界 ".repeat(4));
        long_doc.set_title(&long_request);
        let long_name=long_doc.title().unwrap().to_owned();
        assert!(long_name.len()>60);
        let short=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&choice,Some(&short_doc),None,None,None,"en").unwrap();
        let long=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&choice,Some(&long_doc),None,None,None,"en").unwrap();
        let mut empty=ViewLayoutSnapshot::from_snapshot(scope,"Fixture",&choice,None,None,None,"en").unwrap();
        empty.set_source_read(Some(super::super::ReadState::Missing));
        empty.set_browse_available(true);
        for (width,scale) in [(1788.0,1.38),(620.0,1.5),(340.0,1.5)] {
            let ctx=egui::Context::default();
            ui::install_fonts(&ctx);
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(width+20.0,8000.0));
            let top=91.0;
            let tab=scope.surface_id(ViewSurface::Gamepad);
            let render=|snapshot:&ViewLayoutSnapshot,focused:Id|{
                let mut focus=Focus::default();
                focus.current=Some(focused);
                let mut measured=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    focus.begin(ui,None,false);
                    let (h,intent)=draw_selected(ui,&mut focus,10.0,top,width,scale,scope,snapshot,&choice,
                        selection,false,true);
                    assert_eq!(intent,None);
                    assert!(h>56.0*scale);
                    measured=focus.focused().map(|(r,_)|r);
                });
                finish_frame(&ctx, &mut out);
                (measured.expect("actual retained focus slot"),out.shapes)
            };
            let (tab_short,short_shapes)=render(&short,tab);
            let(tab_long,long_shapes)=render(&long,tab);
            let(tab_empty,empty_shapes)=render(&empty,tab);
            assert_eq!(tab_short,tab_long);
            assert_eq!(tab_short,tab_empty,"mapping status cannot move surface selector");
            assert!(tab_short.height()>=56.0*scale&&tab_short.width()<=150.0*scale+0.01);
            assert!(screen.contains_rect(tab_short));
            assert!((tab_short.top()-surface_tab_top(top,0.0,scale)).abs()<0.02);
            let face=t!("Face Buttons");
            let named_y=|shapes:&[egui::epaint::ClippedShape],label:&str|shapes.iter().find_map(|shape|match &shape.shape{
                egui::Shape::Text(t) if t.galley.text().contains(label)=>Some(t.pos.y),_=>None
            });
            let face_short=named_y(&short_shapes,face).expect("real diagram callouts");
            assert_eq!(Some(face_short),named_y(&long_shapes,face));
            assert!(named_y(&empty_shapes,face).is_none(),"no invented diagram in empty");
            assert!(named_y(&empty_shapes,t!("No source layout")).is_some());
            assert!(named_y(&empty_shapes,t!("Browse Layouts")).is_some());
            // Full actual source name still paints, after the diagram rather than
            // stretching its top anchor. Back uses its own compact measured hit.
            assert!(named_y(&long_shapes,&long_name).expect("complete long source")>face_short);
            let (back_short,_)=render(&short,scope.back_id());
            let (back_long,_)=render(&long,scope.back_id());
            assert!((back_short.height()-back_long.height()).abs()<0.02);
            assert!(back_short.top()>face_short&&back_long.top()>face_short);
            assert!(back_long.height()<=56.0*scale+1.0);
            let selected_label=t!("Gamepad").to_uppercase();
            let text=long_shapes.iter().find_map(|shape|match &shape.shape{
                egui::Shape::Text(t) if t.galley.text()==selected_label=>Some((shape.clip_rect,t)),
                _=>None,
            }).expect("actual tab ink");
            assert!(tab_long.contains_rect(text.0));
            assert_eq!(text.1.galley.text(),selected_label);
            assert!(text.1.galley.job.wrap.max_width<=tab_long.width());
        }
        // Unscrolled geometry cannot paint through a safe layout top, and
        // cropped/scrolled content never silently becomes a sticky selector.
        assert_eq!(surface_tab_top(90.0,90.0,1.5),90.0);
        assert_eq!(surface_tab_top(20.0,90.0,1.5),14.0);
        assert_eq!(short_doc.title(),Some("Fixture short layout"));
        assert_eq!(long_doc.title(),Some(long_name.as_str()));
    }

    #[test]
    fn w52_view_surface_tab_touch_uses_real_taller_hit_and_distinct_selection() {
        use egui::{Event,Modifiers,PointerButton};
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        let scope=visit();
        let choice=BindingChoice::Auto;
        let selection=ViewSelection::default();
        let mut snapshot=ViewLayoutSnapshot::from_snapshot(scope,"Fixture",&choice,None,None,None,"en").unwrap();
        snapshot.set_source_read(Some(super::super::ReadState::Missing));
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(620.0,900.0));
        let left=scope.surface_id(ViewSurface::Desktop);
        let mut focus=Focus::default();
        focus.current=Some(left);
        let mut tick=0;
        let mut render=|focus:&mut Focus,events:Vec<Event>,armed|{
            tick+=1;
            let mut result=None;
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,
                time:Some(f64::from(tick)/60.0),focused:true,..Default::default()},|ui|{
                focus.begin(ui,None,false);
                let (_,intent)=draw_selected(ui,focus,10.0,30.0,600.0,1.5,scope,&snapshot,&choice,
                    selection,false,armed);
                if let Some(intent)=intent {
                    assert_eq!(ui.ctx().current_pass_index(),0,"a replay cannot issue a tab action");
                    assert!(result.replace(intent).is_none(),"one tab action per physical release");
                }
            });
            finish_frame(&ctx, &mut output);
            (result,output.shapes)
        };
        let (none,shapes)=render(&mut focus,vec![],true);
        assert_eq!(none,None);
        let rect=focus.focused().expect("actual desktop tab focus").0;
        assert!(rect.height()>=84.0&&screen.contains_rect(rect));
        // Focus alone has a bordered, unfilled tab; only the actual
        // selected pill has the white receipt background.
        assert!(!shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Rect(r)
            if r.rect==rect&&r.fill==SpPalette::FOCUS_BG)));
        assert!(shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Rect(r)
            if r.fill==SpPalette::FOCUS_BG&&r.rect.left()>rect.right())));
        let pos=rect.center();
        let edge=|pressed|Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        assert_eq!(render(&mut focus,vec![Event::PointerMoved(pos)],true).0,None);
        assert_eq!(render(&mut focus,vec![edge(true)],true).0,None);
        assert_eq!(render(&mut focus,vec![edge(false)],true).0,Some(ViewLayoutIntent::SelectSurface(ViewSurface::Desktop)));
        // The same foreground tab must not receive a tap when the contact
        // actually scrolls. Finish over the original hit to test ownership,
        // not merely the pointer landing outside the rectangle.
        let away=pos+vec2(0.0,30.0);
        assert_eq!(render(&mut focus,vec![Event::PointerMoved(pos),edge(true)],true).0,None);
        assert_eq!(render(&mut focus,vec![Event::PointerMoved(away)],true).0,None);
        assert_eq!(render(&mut focus,vec![Event::PointerMoved(pos)],true).0,None);
        assert_eq!(render(&mut focus,vec![edge(false)],true).0,None);

        let mut wrapped=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let text="A VERY LONG LOCALIZED SURFACE LABEL";
            let galley=surface_tab_text(ui.painter(),text,90.0,1.5,SpPalette::HIGH_EMPHASIS);
            assert_eq!(galley.text(),text);
            assert!(galley.rows.len()>1&&galley.size().x<=90.5);
            assert!(galley.job.wrap.overflow_character.is_none());
        });
        finish_frame(&ctx, &mut wrapped);
    }

    // These headless browse tests inspect paint shapes, not GPU textures. Retire the
    // delta before returning, so skipping a follow-up frame or failing a paint/input
    // assertion cannot drop a live delta and hide the original test failure.
    fn browse_test_frame<T>(
        ctx: &egui::Context,
        input: egui::RawInput,
        mut draw: impl FnMut(&mut egui::Ui) -> T,
    ) -> (T, Vec<egui::epaint::ClippedShape>) {
        let mut observed = None;
        let mut output = ctx.run_ui(input, |ui| observed = Some(draw(ui)));
        finish_frame(ctx, &mut output);
        (observed.expect("browse test painted a frame"), output.shapes)
    }

    #[test]
    fn w52_view_empty_browse_is_current_visible_and_source_scoped() {
        let scope=visit();
        let choice=BindingChoice::Auto;
        let selection=ViewSelection::default();
        let mut snapshot=ViewLayoutSnapshot::from_snapshot(scope,"Fixture",&choice,None,None,None,"en").unwrap();
        snapshot.set_source_read(Some(super::super::ReadState::Checking));
        snapshot.set_browse_available(true);
        assert!(!snapshot.can_browse(selection));
        snapshot.set_source_read(Some(super::super::ReadState::Missing));
        assert!(snapshot.can_browse(selection));
        for scale in [1.0,1.25,1.5] {
            let ctx=egui::Context::default();
            ui::install_fonts(&ctx);
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(360.0,600.0));
            let mut focus=Focus::default();
            focus.current=Some(scope.browse_id());
            let input=||egui::RawInput{screen_rect:Some(screen),..Default::default()};
            let ((intent, has_browse, visible_focus), neutral) = browse_test_frame(&ctx, input(), |ui| {
                focus.begin(ui,None,false);
                let (_, intent) = draw_selected(ui,&mut focus,10.0,0.0,340.0,scale,scope,
                    &snapshot,&choice,selection,false,true);
                (intent, focus.exists(scope.browse_id()),
                    focus.focused().is_some_and(|(rect,_)|ui.clip_rect().contains_rect(rect)))
            });
            assert_eq!(intent, None);
            assert!(has_browse);
            assert!(visible_focus);
            assert!(neutral.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text().contains(i18n::t!("No source layout")))));
            assert!(!neutral.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()==i18n::t!("Unknown"))));
            for (armed,expected) in [(false,None),(true,Some(ViewLayoutIntent::Browse))] {
                let (intent, _) = browse_test_frame(&ctx, input(), |ui| {
                    focus.begin(ui,None,true);
                    draw_selected(ui,&mut focus,10.0,0.0,340.0,scale,scope,
                        &snapshot,&choice,selection,false,armed).1
                });
                assert_eq!(intent, expected);
            }
            let ((clipped, stale), _) = browse_test_frame(&ctx, input(), |ui| {
                ui.set_clip_rect(Rect::from_min_max(screen.min,pos2(screen.right(),50.0)));
                focus.begin(ui,None,true);
                let (_, clipped) = draw_selected(ui,&mut focus,10.0,0.0,340.0,scale,scope,
                    &snapshot,&choice,selection,false,true);
                let old=ReadOnlyVisit{generation:scope.generation+1,..scope};
                let (_, stale) = draw_selected(ui,&mut focus,10.0,0.0,340.0,scale,old,
                    &snapshot,&choice,selection,false,true);
                (clipped, stale)
            });
            assert_eq!(clipped, None);
            assert_eq!(stale, None);
        }
        snapshot.set_browse_available(false);
        assert!(!snapshot.can_browse(selection));
        let doc=LayoutDocument::parse(W26_LAYOUT).unwrap();
        let mut parsed=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&choice,
            Some(&doc),None,None,None,"en").unwrap();
        parsed.set_browse_available(true);
        parsed.set_source_read(Some(super::super::ReadState::Ready));
        assert!(parsed.has_source_mapping(selection));
        assert!(!parsed.can_browse(selection));
    }

    #[test]
    fn w52_desktop_empty_checks_and_only_activates_visible_browse() {
        let scope=visit();
        let choice=BindingChoice::Auto;
        let selection=ViewSelection{surface:ViewSurface::Desktop,group:0};
        let mut snapshot=ViewLayoutSnapshot::from_snapshot(scope,"Fixture",&choice,None,None,None,"en").unwrap();
        snapshot.set_browse_available(true);
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d|d.insert_temp(Id::unique("aurora_active_skin"),
            crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(500.0,800.0));
        for scale in [1.38,2.07] {
            for (state,label,show_browse) in [
                (super::super::ReadState::Checking,t!("Checking layout"),false),
                (super::super::ReadState::Missing,t!("No desktop mapping"),true),
            ] {
                snapshot.set_source_read(Some(state));
                let mut focus=Focus::default();
                focus.current=Some(scope.browse_id());
                let input=||egui::RawInput{screen_rect:Some(screen),..Default::default()};
                let ((intent, [status, back, browse], has_browse, focused, clip), neutral) =
                    browse_test_frame(&ctx, input(), |ui| {
                        focus.begin(ui,None,false);
                        let (_, intent) = draw_selected(ui,&mut focus,10.0,70.0,480.0,scale,scope,
                            &snapshot,&choice,selection,false,true);
                        (intent, crate::shell::painted_controller_view_empty(ui.ctx()),
                            focus.exists(scope.browse_id()), focus.focused().map(|(r,_)|r), ui.clip_rect())
                    });
                assert_eq!(intent, None);
                assert!(status.is_some()&&back.is_some());
                assert_eq!(browse.is_some(),show_browse);
                assert_eq!(has_browse,show_browse);
                assert!(neutral.iter().any(|s| matches!(&s.shape,egui::Shape::Text(t)
                    if t.galley.text().contains(t!("Desktop Configuration")) && t.galley.text().contains(label))));
                let Some(hit) = browse else { continue };
                assert_eq!(focused, Some(hit));
                assert!(clip.contains_rect(hit));
                for clipped in [false,true] {
                    let mut focus=Focus::default();
                    focus.current=Some(scope.browse_id());
                    let (intent, _) = browse_test_frame(&ctx, input(), |ui| {
                        if clipped {
                            ui.set_clip_rect(Rect::from_min_max(screen.min,pos2(screen.right(),hit.center().y)));
                        }
                        focus.begin(ui,None,true);
                        draw_selected(ui,&mut focus,10.0,70.0,480.0,scale,scope,
                            &snapshot,&choice,selection,false,true).1
                    });
                    assert_eq!(intent,(!clipped).then_some(ViewLayoutIntent::Browse));
                }
            }
        }
    }

    #[test]
    fn w52_gamepad_empty_protects_only_the_visible_legend_and_browse() {
        let scope = visit();
        let choice = BindingChoice::Auto;
        let selection = ViewSelection::default();
        let mut snapshot = ViewLayoutSnapshot::from_snapshot(
            scope, "Fixture", &choice, None, None, None, "en",
        ).unwrap();
        snapshot.set_browse_available(true);
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"),
            crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 720.0));
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        for (read, caption, has_browse) in [
            (super::super::ReadState::Checking, t!("Checking layout"), false),
            (super::super::ReadState::Missing, t!("No source layout"), true),
        ] {
            snapshot.set_source_read(Some(read));
            let (([status, back, browse], clip), shapes) = browse_test_frame(&ctx, input(), |ui| {
                let mut focus = Focus::default();
                focus.begin(ui, None, false);
                let (_, intent) = draw_selected(ui, &mut focus, 8.0, 30.0, 304.0, 2.07, scope,
                    &snapshot, &choice, selection, false, true);
                assert_eq!(intent, None);
                (crate::shell::painted_controller_view_empty(ui.ctx()), ui.clip_rect())
            });
            assert_eq!(browse.is_some(), has_browse);
            assert!(clip.contains_rect(status.unwrap()) && clip.contains_rect(back.unwrap()));
            if let Some(browse) = browse {
                assert!(clip.contains_rect(browse) && back.unwrap().right() < browse.left());
            }
            let text = shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text().contains(caption) => Some(t),
                _ => None,
            }).expect("real Gamepad legend");
            assert!(!text.galley.elided);
            assert!(status.unwrap().expand(0.1)
                .contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2())));
        }
        let ([status, back, browse], _) = browse_test_frame(&ctx, input(), |ui| {
            ui.set_clip_rect(Rect::from_min_max(screen.min, pos2(screen.right(), 55.0)));
            let mut focus = Focus::default();
            focus.current = Some(scope.browse_id());
            focus.begin(ui, None, true);
            assert_eq!(draw_selected(ui, &mut focus, 8.0, 30.0, 304.0, 2.07, scope,
                &snapshot, &choice, selection, false, true).1, None);
            crate::shell::painted_controller_view_empty(ui.ctx())
        });
        assert_eq!([status, back, browse], [None; 3]);
    }

    #[test]
    fn w52_view_only_toast_protects_all_painted_callouts_and_retires_the_witness() {
        let group = DocumentGroup {
            title: "Synthetic".into(),
            is_layer: Some(false),
            mapping_uncertain: false,
            bindings: [
                (Control::A, "button_a", "W52-a-label"),
                (Control::B, "button_b", "W52-b-label"),
                (Control::X, "button_x", "W52-x-label"),
                (Control::Y, "button_y", "W52-y-label"),
                (Control::RB, "right_bumper", "W52-neighbour-side"),
                (Control::RightStickUp, "right_stick_up", "W52-neighbour-stick"),
                (Control::Gyro, "gyro", "W52-neighbour-gyro"),
            ].into_iter().map(|(control, input, label)| DocumentBinding {
                pad_icon: None,
                focus_key: None,
                source: "button_diamond".into(),
                input: input.into(),
                control: Some(control),
                label: if control == Control::A {
                    format!("{label} {} W52-wrapped-end", "Long synthetic binding ".repeat(8))
                } else { label.into() },
            }).collect(),
        };

        for scale in [1.0, 1.15, 1.25, 1.42, 1.5] {
            for width in [1120.0, 620.0] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 2400.0));
                let diagram = Rect::from_min_size(pos2(20.0, 20.0), vec2(width, 350.0));
                let frame = |clip: Rect, show_diagram: bool, group: Option<&DocumentGroup>| {
                    let mut witness = None;
                    let mut output = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            ui.set_clip_rect(ui.clip_rect().intersect(clip));
                            if show_diagram {
                                paint_handheld_diagram(ui, diagram, scale, group);
                            }
                            witness = crate::shell::painted_controller_notice_row(ui.ctx());
                        },
                    );
                    finish_frame(&ctx, &mut output);
                    (witness, std::mem::take(&mut output.shapes))
                };
                let (witness, shapes) = frame(screen, true, Some(&group));
                let label = |needle: &str| {
                    shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text().contains(needle) => {
                            let bounds = text.galley.rect.translate(text.pos.to_vec2()).intersect(shape.clip_rect);
                            bounds.is_positive().then_some(bounds)
                        }
                        _ => None,
                    }).expect("the actual painter must draw the visible synthetic label")
                };
                let x = label("W52-x-label");
                let y = label("W52-y-label");
                let a = label("W52-a-label");
                let b = label("W52-b-label");
                let painted = witness.expect("visible callouts publish same-pass paint");
                for caption in [
                    t!("Face Buttons"), t!("D-Pad"), t!("Left Stick"),
                    t!("Right Stick"), t!("Gyro"), t!("Left Trackpad"), t!("Right Trackpad"),
                    "W52-a-label", "W52-wrapped-end", "W52-b-label", "W52-x-label", "W52-y-label",
                    "W52-neighbour-side", "W52-neighbour-stick", "W52-neighbour-gyro",
                ] {
                    assert!(painted.expand(0.5).contains_rect(label(caption)),
                            "unprotected visible callout {caption}, {scale} / {width}");
                }
                // The long binding actually wraps. A toast covering A or the
                // upper fragment of B (uiw47) cannot pass the collision test.
                assert!(a.height() > 16.0 * scale && painted.intersects(a) && painted.intersects(b));
                assert!(painted.left() < a.left(), "the left key/callout ink is protected too");
                let partial_clip = Rect::from_min_max(screen.min, pos2(screen.right(), x.center().y));
                let partial = frame(partial_clip, true, Some(&group)).0
                    .expect("the visible fragment of X still matters");
                assert!(partial_clip.contains_rect(partial) && partial.intersects(x) && !partial.intersects(y));
                assert!((partial.bottom() - partial_clip.bottom()).abs() < 0.01);
                let hidden = Rect::from_min_max(screen.min, pos2(screen.right(), painted.top() - 1.0));
                assert!(frame(hidden, true, Some(&group)).0.is_none(), "offscreen paint is not a reservation");

                let (unknown, unknown_shapes) = frame(screen, true, None);
                let unknown = unknown.expect("unresolved callouts still paint");
                let mut unknown_count = 0;
                let mut face_heading = false;
                for shape in &unknown_shapes {
                    if let egui::Shape::Text(text) = &shape.shape {
                        if text.galley.text() == t!("Unknown") || text.galley.text() == t!("Face Buttons") {
                            let bounds = text.galley.rect.translate(text.pos.to_vec2()).intersect(shape.clip_rect);
                            if bounds.is_positive() {
                                assert!(unknown.expand(0.5).contains_rect(bounds));
                                unknown_count += usize::from(text.galley.text() == t!("Unknown"));
                                face_heading |= text.galley.text() == t!("Face Buttons");
                            }
                        }
                    }
                }
                assert!(unknown_count >= 4 && face_heading);
                assert!(frame(screen, false, None).0.is_none(), "another pass without the page must be clear");
            }
        }
    }

    #[test]
    fn w52_view_only_toast_protects_scrolled_binding_descriptions_and_back_retires() {
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let cfg = ViewConfig {
            radial_menu: ViewMenu { enabled: true,
                slots: vec!["W52 measured long radial binding description".into()] },
            touch_menu: ViewMenu::default(),
        };
        let scope = visit();
        let choice = BindingChoice::Auto;
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            scope, "Fixture", &choice, Some(&doc), None, None, Some(&cfg), "en",
        ).unwrap();
        for scale in [1.15, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_active_skin"),
                    crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
            });
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 2400.0));
            let mut focus = Focus::default();
            let mut witness = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                assert_eq!(draw_selected(ui, &mut focus, 20.0, 0.0, 860.0, scale,
                    scope, &snapshot, &choice, ViewSelection::default(), false, true).1, None);
                witness = crate::shell::painted_controller_notice_row(ui.ctx());
                let tabs=crate::shell::painted_controller_view_tabs(ui.ctx()).expect("both actually painted selector tabs");
                assert!(tabs.is_positive()&&ui.clip_rect().contains_rect(tabs));
            });
            finish_frame(&ctx, &mut output);
            let binding = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text().contains("W52 measured long radial binding description") =>
                    Some(text.galley.rect.translate(text.pos.to_vec2()).intersect(shape.clip_rect)),
                _ => None,
            }).expect("measured saved description must paint");
            assert!(binding.is_positive() && witness.unwrap().expand(0.5).contains_rect(binding));
            // Simulate the viewport after scrolling: only the middle of this
            // description is visible, not the earlier diagram or heading.
            let scroll_clip = Rect::from_min_max(pos2(screen.left(), binding.top() + 1.0),
                pos2(screen.right(), binding.center().y));
            assert!(scroll_clip.is_positive());
            let mut clipped_witness = None;
            let mut clipped = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(scroll_clip));
                focus.begin(ui, None, false);
                assert_eq!(draw_selected(ui, &mut focus, 20.0, 0.0, 860.0, scale,
                    scope, &snapshot, &choice, ViewSelection::default(), false, true).1, None);
                clipped_witness = crate::shell::painted_controller_notice_row(ui.ctx());
                assert!(crate::shell::painted_controller_view_tabs(ui.ctx()).is_none(),"offscreen tabs do not reserve stale pixels");
            });
            finish_frame(&ctx, &mut clipped);
            let footprint = clipped_witness.expect("the visible description fragment is protected");
            assert!(scroll_clip.contains_rect(footprint)
                && footprint.expand(0.5).contains_rect(binding.intersect(scroll_clip)));
            let mut leave = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                assert_eq!(draw_selected(ui, &mut focus, 20.0, 0.0, 860.0, scale,
                    scope, &snapshot, &choice, ViewSelection::default(), true, true).1,
                    Some(ViewLayoutIntent::Back));
                assert!(crate::shell::painted_controller_notice_row(ui.ctx()).is_none());
                assert!(crate::shell::painted_controller_view_tabs(ui.ctx()).is_none(),"B leaves the tab footprint too");
            });
            finish_frame(&ctx, &mut leave);
        }
    }

    #[test]
    fn w52_view_both_real_tabs_avoid_complete_toast_without_focus_jump_at_150() {
        use crate::app::Toast;
        let doc=LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "actions" { "Desktop" { "title" "Desktop" } "Gamepad" { "title" "Gamepad" } }
            "group" { "id" "11" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
            } }
            "group" { "id" "12" "mode" "four_buttons" "inputs" {
                "button_b" { "activators" { "press" { "bindings" { "binding" "key_press VK_21" } } } }
            } }
            "preset" { "id" "0" "name" "Desktop" "group_source_bindings" { "11" "button_diamond active" } }
            "preset" { "id" "1" "name" "Gamepad" "group_source_bindings" { "12" "button_diamond active" } }
        }"#).unwrap();
        let original=doc.write();
        let scope=visit();
        let choice=BindingChoice::Auto;
        let mut mapped=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&choice,Some(&doc),None,None,None,"en").unwrap();
        mapped.set_source_read(Some(super::super::ReadState::Ready));
        mapped.set_pad_input(true);
        let mut missing=ViewLayoutSnapshot::from_snapshot(scope,"Fixture",&choice,None,None,None,"en").unwrap();
        missing.set_source_read(Some(super::super::ReadState::Missing));
        missing.set_pad_input(true);
        missing.set_browse_available(true);
        // UIW82 exposed the obstruction at s=2.07 (frozen tabs
        // x641..952/968..1279, y151..238). M19's already-signed
        // adaptive tabs keep those horizontal slots but move higher and
        // grow to the actual measured reference height. Use their real ink
        // clip rectangles, never the retired frozen height as the witness.
        fn frame_card(shape:&egui::Shape,ink:Rect)->Option<Rect>{
            match shape{
                egui::Shape::Vec(items)=>items.iter().find_map(|item|frame_card(item,ink)),
                egui::Shape::Rect(r) if r.stroke.width>0.0&&r.fill.a()>0
                    && r.rect.expand(0.01).contains_rect(ink)&&r.rect.width()<1200.0 =>Some(r.rect),
                _=>None,
            }
        }
        for scale in [1.0,1.38,2.07] {
            for snapshot in [&missing,&mapped] {
                for two_lines in [false,true] {
                    let ctx=egui::Context::default();
                    ui::install_fonts(&ctx);
                    ctx.data_mut(|d|d.insert_temp(Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
                    let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1080.0));
                    let header=Rect::from_min_max(screen.min,pos2(screen.right(),60.0*scale));
                    let footer=Rect::from_min_max(pos2(0.0,screen.bottom()-42.0*scale),screen.max);
                    let clip=Rect::from_min_max(pos2(screen.left(),header.bottom()),pos2(screen.right(),footer.top()));
                    let left=46.0*scale;
                    let width=screen.width()-2.0*left;
                    let top=65.0*scale;
                    let title="View notice";
                    let body=if two_lines{"Ready
Details"}else{"Ready"};
                    let mut cards=vec![Toast::feedback_for_test(title,body,5.0)];
                    let frame=|cards:&mut Vec<Toast>,now,selected:ViewSurface,focused:Id,paint_view:bool|{
                        let mut focus=Focus::default();
                        focus.current=Some(focused);
                        let mut tabs=None;
                        let mut shoulders=[None;5];
                        let mut empty=[None;3];
                        let show_empty=paint_view && std::ptr::eq(snapshot,&missing);
                        let mut selected_focus=None;
                        let mut toast_shapes:Vec<egui::epaint::ClippedShape>=Vec::new();
                        let mut last_width=None;
                        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(now),..Default::default()},|ui|{
                            let ctx=ui.ctx();
                            assert!(crate::shell::painted_controller_view_tabs(ctx).is_none());
                            assert_eq!(crate::shell::painted_controller_view_empty(ctx),[None;3]);
                            crate::shell::set_launcher_notice_header(ctx,header);
                            if paint_view{
                                ui.set_clip_rect(ui.clip_rect().intersect(clip));
                                focus.begin(ui,None,false);
                                let(_,intent)=draw_selected(ui,&mut focus,left,top,width,scale,scope,
                                    snapshot,&choice,ViewSelection{surface:selected,group:0},false,true);
                                assert_eq!(intent,None);
                                tabs=crate::shell::painted_controller_view_tabs(ui.ctx());
                                shoulders=crate::shell::painted_controller_notice_top(ui.ctx());
                                empty=crate::shell::painted_controller_view_empty(ui.ctx());
                                assert_eq!(empty.iter().filter(|r|r.is_some()).count(),if show_empty{3}else{0});
                                selected_focus=focus.focused().map(|(r,_)|r);
                                if focused==scope.browse_id() || focused==scope.back_id() {
                                    let action=if focused==scope.back_id(){empty[1]}else{empty[2]};
                                    assert_eq!(selected_focus,action,"current visible action hit");
                                }else{
                                    assert!(tabs.unwrap().contains_rect(selected_focus.unwrap()));
                                }
                                assert!(shoulders[1].is_some()&&shoulders[2].is_some());
                            }
                            crate::shell::set_steam_chrome_footprint(ui.ctx(),footer,1.0,selected_focus,false);
                            let before=ui.ctx().memory(|m|m.focused());
                            let toast_id=Id::unique("toasts");
                            last_width=ui.ctx().memory(|m|m.area_rect(toast_id)).map(|r|r.width());
                            crate::shell::render_controller_view_toasts_for_test(cards,ui.ctx(),scale,true,now);
                            // Inspect the real foreground painter, not a page panel behind
                            // the same text bounds. A shadow has no stroke; the card does.
                            let layer=egui::LayerId::new(egui::Order::Foreground,toast_id);
                            toast_shapes=ui.ctx().graphics(|g|g.get(layer)
                                .map(|list|list.all_entries().cloned().collect()).unwrap_or_default());
                            assert_eq!(ui.ctx().memory(|m|m.focused()),before);
                            if paint_view{assert_eq!(focus.current,Some(focused));}
                        });
                        finish_frame(&ctx, &mut out);
                        if paint_view {
                            let painted_tab=|surface| {
                                let label=match surface {
                                    ViewSurface::Desktop=>t!("Desktop"),
                                    ViewSurface::Gamepad=>t!("Gamepad"),
                                }.to_uppercase();
                                out.shapes.iter().find_map(|shape|match &shape.shape {
                                    egui::Shape::Text(t) if t.galley.text()==label =>
                                        Some(shape.clip_rect),
                                    _=>None,
                                }).expect("both actual adaptive tab labels painted")
                            };
                            let left=painted_tab(ViewSurface::Desktop);
                            let right=painted_tab(ViewSurface::Gamepad);
                            assert!(left.is_positive()&&right.is_positive()&&left.right()<right.left());
                            assert_eq!(tabs,Some(left.union(right)),
                                "the receipt is exactly both actual tab paint clips");
                            assert!(left.height()>=56.0*scale-0.02&&right.height()>=56.0*scale-0.02);
                        }
                        if show_empty {
                            let caption = if selected == ViewSurface::Desktop {
                                t!("No desktop mapping")
                            } else {
                                t!("No source layout")
                            };
                            for (label,bounds) in [(caption,empty[0]),
                                (t!("Back"),empty[1]),(t!("Browse Layouts"),empty[2])] {
                                let ink=out.shapes.iter().find_map(|shape|match &shape.shape {
                                    egui::Shape::Text(t) if t.galley.text().contains(label) =>
                                        Some(t.galley.mesh_bounds.translate(t.pos.to_vec2())),
                                    _=>None,
                                }).expect("actual empty surface paint");
                                assert!(bounds.unwrap().expand(1.0).contains_rect(ink));
                            }
                            assert!(empty[1].unwrap().right()<empty[2].unwrap().left());
                        }
                        let text=|wanted:&str|toast_shapes.iter().find_map(|shape|match &shape.shape{
                            egui::Shape::Text(t) if t.galley.job.text==wanted=>{
                                assert!(!t.galley.elided);
                                if wanted==body&&two_lines{assert!(t.galley.rows.len()>=2);}
                                let ink=t.galley.mesh_bounds.translate(t.pos.to_vec2());
                                assert!(shape.clip_rect.expand(0.01).contains_rect(ink));
                                Some(ink)
                            },_=>None
                        });
                        let card=match(text(title),text(body)){
                            (Some(a),Some(b))=>{
                                let ink=a.union(b);
                                let mut frames=toast_shapes.iter().filter_map(|shape|
                                    frame_card(&shape.shape,ink).map(|rect|(rect,shape.clip_rect)));
                                let(card,card_clip)=frames.next().expect("actual complete framed toast");
                                assert!(frames.next().is_none(),"ambiguous toast frames");
                                assert!(card_clip.expand(0.01).contains_rect(card),
                                    "scale={scale} time={now} view={paint_view} two_lines={two_lines} card={card:?} clip={card_clip:?} previous_width={last_width:?}");
                                if !paint_view && scale == 2.07 && !two_lines {
                                    eprintln!("View 150% first restored frame: previous_area_width={last_width:?}, card={card:?}, clip={card_clip:?}");
                                }
                                if let Some(r)=tabs{
                                    assert!(!card.shrink(0.01).intersects(r));
                                    if card_clip.width()<screen.width()-1.0||card_clip.height()<screen.height()-1.0{
                                        assert!(!card_clip.shrink(0.01).intersects(r),"scoped paint and shadow cannot cover either tab");
                                    }
                                }
                                for r in shoulders.into_iter().chain(empty).flatten(){
                                    assert!(!card.shrink(0.01).intersects(r));
                                    if card_clip.width()<screen.width()-1.0||card_clip.height()<screen.height()-1.0{
                                        assert!(!card_clip.shrink(0.01).intersects(r));
                                    }
                                }
                                assert!(!card.shrink(0.01).intersects(header)&&!card.shrink(0.01).intersects(footer));
                                Some(card)
                            },
                            (None,None)=>None,
                            _=>panic!("a real feedback card cannot lose either title or body"),
                        };
                        (tabs,card)
                    };
                    let gamepad=scope.surface_id(ViewSurface::Gamepad);
                    let desktop=scope.surface_id(ViewSurface::Desktop);
                    let _=frame(&mut cards,0.5,ViewSurface::Gamepad,gamepad,true);
                    let(a,first)=frame(&mut cards,1.0,ViewSurface::Gamepad,gamepad,true);
                    let(b,other_focus)=frame(&mut cards,2.0,ViewSurface::Gamepad,desktop,true);
                    assert_eq!(a,b,"both real tab slots are independent of focus");
                    assert_eq!(first.expect("complete real toast at requested scale"),
                        other_focus.expect("complete real toast with opposite tab focus"));
                    if scale==2.07{
                        let r=a.unwrap();
                        assert!((r.left()-641.0).abs()<2.0&&(r.right()-1279.0).abs()<2.0);
                        assert!((r.top()-surface_tab_top(top,screen.top(),scale)).abs()<0.02);
                        assert!(r.height()>=56.0*scale-0.02&&r.height()>87.0,
                            "retain the taller M19 tab, not the frozen 87px geometry");
                    }
                    let(c,switched)=frame(&mut cards,3.0,ViewSurface::Desktop,desktop,true);
                    assert_eq!(a,c,"neither selection may hide the opposite tab");
                    assert!(switched.is_some());
                    if std::ptr::eq(snapshot,&missing) {
                        let(_,back_focus)=frame(&mut cards,3.25,ViewSurface::Desktop,scope.back_id(),true);
                        let(_,browse_focus)=frame(&mut cards,3.5,ViewSurface::Desktop,scope.browse_id(),true);
                        assert_eq!(switched,back_focus,"Back focus cannot move or hide the notice");
                        assert_eq!(switched,browse_focus,"Browse focus cannot move or hide the notice");
                    }
                    let(retired,restored)=frame(&mut cards,4.0,ViewSurface::Desktop,desktop,false);
                    assert!(retired.is_none());
                    let restored=restored.expect("feedback stays visible in the first unscoped frame");
                    let full_width=320.0*scale+(22.0*scale).round()+(16.0*scale).round()
                        +2.0*scale.clamp(1.0,2.0);
                    assert!((restored.width()-full_width).abs()<1.0,"full preferred card width");
                    assert!((restored.right()-(screen.right()-20.0*scale)).abs()<1.0,
                        "right inset must not depend on the previous slot width: {restored:?}");
                    assert!(frame(&mut cards,5.0,ViewSurface::Desktop,desktop,false).1.is_none());
                    assert!(cards.is_empty(),"no extension of original expiry");
                }
            }
        }
        assert_eq!(doc.write(),original);
    }

    #[test]
    fn w52_view_tab_only_selection_pass_keeps_both_receipts_and_never_fakes_lower_row() {
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d|d.insert_temp(Id::unique("aurora_active_skin"),
            crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
        let scope=visit();
        let choice=BindingChoice::Auto;
        let selection=ViewSelection::default();
        let mut missing=ViewLayoutSnapshot::from_snapshot(scope,"Fixture",&choice,None,None,None,"en").unwrap();
        missing.set_source_read(Some(super::super::ReadState::Missing));
        missing.set_pad_input(true);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1080.0));
        let mut focus=Focus::default();
        focus.current=Some(scope.surface_id(ViewSurface::Desktop));
        // The old fixed y240 clip would cut off the taller M19 hit.
        // First measure the actual current painted pair; use only its
        // exact vertical band for the subsequent tab-only A pass.
        let mut full=None;
        let mut measured=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            focus.begin(ui,None,false);
            assert_eq!(draw_selected(ui,&mut focus,95.0,134.55,1730.0,2.07,scope,&missing,&choice,
                selection,false,true).1,None);
            full=crate::shell::painted_controller_view_tabs(ui.ctx());
        });
        finish_frame(&ctx, &mut measured);
        let full=full.expect("actual taller adaptive tab pair");
        assert!(full.height()>=56.0*2.07-0.02&&full.width()>630.0);
        let band=Rect::from_min_max(pos2(0.0,full.top()),pos2(1920.0,full.bottom()));
        let mut expected=None;
        let mut warm=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            ui.set_clip_rect(ui.clip_rect().intersect(band));
            focus.begin(ui,None,false);
            assert_eq!(draw_selected(ui,&mut focus,95.0,134.55,1730.0,2.07,scope,&missing,&choice,
                selection,false,true).1,None);
            expected=crate::shell::painted_controller_view_tabs(ui.ctx());
            assert!(expected.is_some_and(|r|r.width()>630.0&&band.contains_rect(r)));
            assert_eq!(expected,Some(full),"clipping must not alter actual tab geometry");
            assert!(crate::shell::painted_controller_notice_row(ui.ctx()).is_none());
        });
        finish_frame(&ctx, &mut warm);
        let mut early=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            ui.set_clip_rect(ui.clip_rect().intersect(band));
            focus.begin(ui,None,true);
            assert_eq!(draw_selected(ui,&mut focus,95.0,134.55,1730.0,2.07,scope,&missing,&choice,
                selection,false,true).1,Some(ViewLayoutIntent::SelectSurface(ViewSurface::Desktop)));
            // A retiring first-tab action still paints/protects the other
            // slot. There is no artificial lower-row receipt to route shell.
            assert_eq!(crate::shell::painted_controller_view_tabs(ui.ctx()),expected);
            assert!(crate::shell::painted_controller_notice_row(ui.ctx()).is_none());
        });
        finish_frame(&ctx, &mut early);
        let mut off=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            assert!(crate::shell::painted_controller_view_tabs(ui.ctx()).is_none());
            assert!(crate::shell::painted_controller_notice_row(ui.ctx()).is_none());
        });
        finish_frame(&ctx, &mut off);
    }

    // The authored binding's semantic identity, not its former list
    // position. Assert the actual lower roster contains this exact unique
    // source row; a different row with a similar label cannot pass.
    fn authored_lower_test_row(snapshot: &ViewLayoutSnapshot, scope: ReadOnlyVisit,
        selection: ViewSelection, control: Control) -> (Id, String)
    {
        let doc = snapshot.displayed_document(selection).expect("authored fixture document");
        let source = doc.group(selection).expect("authored fixture group");
        let mut bindings = source.bindings.iter().filter(|binding| binding.control == Some(control));
        let binding = bindings.next().expect("exact authored control binding");
        assert!(bindings.next().is_none(), "fixture control must denote one complete binding");
        let binding_key = binding.focus_key.expect("parsed machine binding provenance");
        let caption = format!("{}  \u{2192}  {}", control.name(), binding.label);
        let rear = snapshot.rear_group(selection, Some(source));
        let (namespace, rows) = lower_rows(snapshot, scope, selection, Some(doc), rear.as_ref().or(Some(source)));
        let target = namespace.with((binding_key, 0usize));
        let mut exact = rows.iter().filter(|(row, id)| !row.section && row.text == caption && *id == Some(target));
        assert!(exact.next().is_some() && exact.next().is_none(),
            "the full measured list must contain the exact unique authored row");
        assert_eq!(rows.iter().filter(|(_, id)| *id == Some(target)).count(), 1);
        assert_ne!(target, scope.key(2), "a retired positional focus alias cannot represent a binding");
        (target, caption)
    }

    #[test]
    fn w52_view_callout_focus_uses_measured_read_only_rows_at_all_scales() {
        use crate::bigpicture::focus::Dir;
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let before = snapshot.clone();
        let selection = ViewSelection::default();
        let group = snapshot.displayed_document(selection).unwrap().group(selection).unwrap();
        let face = deck_control_rows(Some(group), &[(Control::A, DeckKey::Glyph(SteamGlyph::FaceConfirm))]);
        assert!(face[0].focusable);
        let (binding_id, binding_caption) = authored_lower_test_row(&snapshot, visit(), selection, Control::A);
        let head = DiagramFocus::id(visit(), selection, 6, 0, t!("Face Buttons"));
        let command = DiagramFocus::id(visit(), selection, 6, 1, &face[0].text);
        let empty_gyro = DiagramFocus::id(visit(), selection, 4, 0, t!("Gyro"));
        let empty_command = DiagramFocus::id(visit(), selection, 4, 1, t!("Unassigned"));
        assert_ne!(command, DiagramFocus::id(visit(), ViewSelection { group: 1, ..selection }, 6, 1, &face[0].text));
        assert_ne!(command, DiagramFocus::id(ReadOnlyVisit { generation: 10, ..visit() }, selection, 6, 1, &face[0].text));

        for scale in [1.0, 1.25, 1.5] {
            for width in [340.0, 1700.0] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"),
                    crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width + 20.0, 6000.0));
                let mut focus = Focus::default();
                focus.current = Some(head);
                let mut run = |dir, press, height, offset, events| {
                    let screen = Rect::from_min_size(screen.min, vec2(screen.width(), height));
                    ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                        focus.begin(ui, dir, press);
                        let (_, intent) = draw_selected(ui, &mut focus, 10.0, offset, width, scale,
                            visit(), &snapshot, &BindingChoice::Auto, selection, false, true);
                        assert_eq!(intent, None, "no callout changes bindings or selection");
                        assert!(focus.exists(head) && focus.exists(command) && focus.exists(empty_gyro));
                        assert!(!focus.exists(empty_command));
                        // The original complete list still has the real binding,
                        // including offscreen registration for directional reveal.
                        assert!(focus.exists(binding_id));
                        assert!(!focus.exists(visit().key(2)), "the old positional alias stays retired");
                        focus.end(&[visit().surface_id(ViewSurface::Gamepad)], visit().back_id());
                    })
                };
                // First paint registers the actual geometry. A D-pad move from
                // the face heading selects the first real command in that lane.
                let mut out = run(None, false, 6000.0, 0.0, vec![]);
                finish_frame(&ctx, &mut out);
                let mut out = run(Some(Dir::Down), true, 6000.0, 0.0, vec![]);
                finish_frame(&ctx, &mut out);
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_8)));
                // Geometry/IDs remain meaningful outside the viewport for the
                // host's existing reveal-on-directional-move scroller.
                let mut out = run(None, false, 120.0, 0.0, vec![]);
                finish_frame(&ctx, &mut out);
                drop(run);
                assert_eq!(focus.current, Some(command));
                let (rect, place) = focus.focused().expect("registered offscreen command");
                assert_eq!(place, Place::Page);
                assert!(rect.top() > 120.0);
                assert!(rect.left() >= 9.0 && rect.right() <= width + 11.0);
                assert!(rect.is_positive() && rect.is_finite());

                // The exact full authored list row is also a measured,
                // focusable read-only target at every original scale/width.
                // A fresh confirm at it still cannot produce a write intent.
                focus.current = Some(binding_id);
                let mut actual = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, true);
                    let (_, intent) = draw_selected(ui, &mut focus, 10.0, 0.0, width, scale,
                        visit(), &snapshot, &BindingChoice::Auto, selection, false, true);
                    actual = Some((focus.focused(), ui.clip_rect(), intent));
                });
                finish_frame(&ctx, &mut out);
                let (focused, clip, intent) = actual.expect("actual lower draw");
                assert_eq!(intent, None);
                let (row, place) = focused.expect("exact authored lower binding registered");
                assert_eq!(place, Place::Page);
                assert!(row.is_finite() && row.is_positive() && clip.contains_rect(row));
                assert!(row.left() >= 9.0 && row.right() <= width + 11.0);
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG && r.rect == row)));
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.text() == binding_caption
                        && row.expand(0.5).contains_rect(text.visual_bounding_rect()))));
            }
        }
        assert_eq!(snapshot, before);
    }

    #[test]
    fn w52_view_callout_click_only_focuses_and_back_leaves() {
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let before = snapshot.clone();
        let selection = ViewSelection::default();
        let group = snapshot.displayed_document(selection).unwrap().group(selection).unwrap();
        let face = deck_control_rows(Some(group), &[(Control::A, DeckKey::Glyph(SteamGlyph::FaceConfirm))]);
        let target = DiagramFocus::id(visit(), selection, 6, 1, &face[0].text);
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0,0.0), vec2(1200.0,3200.0));
        let mut focus = Focus::default();
        focus.current = Some(target);
        let mut frame = |focus: &mut Focus, events, back| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let (_, intent) = draw_selected(ui, focus, 10.0, 0.0, 1180.0, 1.0,
                    visit(), &snapshot, &BindingChoice::Auto, selection, back, true);
                assert_eq!(intent, if back { Some(ViewLayoutIntent::Back) } else { None });
            });
            finish_frame(&ctx, &mut out);
        };
        frame(&mut focus, vec![], false);
        let pos = focus.focused().unwrap().0.center();
        focus.current = Some(visit().back_id());
        let edge = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE };
        frame(&mut focus, vec![egui::Event::PointerMoved(pos),edge(true)], false);
        frame(&mut focus, vec![edge(false)], false);
        assert_eq!(focus.current, Some(target));
        frame(&mut focus, vec![], true);
        assert_eq!(snapshot, before);

        let unknown = ViewLayoutSnapshot::from_snapshot(visit(), "Fixture", &BindingChoice::Auto,
            None, None, None, "en").unwrap();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let _ = draw_selected(ui, &mut focus, 10.0, 0.0, 1180.0, 1.0,
                visit(), &unknown, &BindingChoice::Auto, selection, false, true);
            assert!(!focus.exists(target));
            assert!(!focus.exists(DiagramFocus::id(visit(), selection, 4, 0, t!("Gyro"))));
        });
        finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w51_left_trackpad_heading_follows_measured_group_at_wide_and_narrow_scales() {
        let label = "Synthetic trackpad command";
        let group = DocumentGroup {
            title: "Synthetic layout".into(),
            is_layer: None,
            mapping_uncertain: false,
            bindings: vec![DocumentBinding {
                pad_icon: None,
                focus_key: None,
                source: "left_trackpad".into(),
                input: String::new(),
                control: None,
                label: label.into(),
            }],
        };
        for scale in [1.0, 1.25, 1.5] {
            for (minimum_width, wide) in [(1600.0_f32, true), (310.0, false)] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(pos2(0.0, 0.0),
                    vec2(if wide { 4096.0 } else { minimum_width + 80.0 }, 4000.0));
                let mut area = Rect::from_min_size(pos2(25.0, 20.0), vec2(minimum_width, 200.0));
                let mut measured_group = 0.0_f32;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    // The wide branch threshold alone doesn't guarantee blank
                    // space before this particular measured group: at 1.5x a
                    // 1600pt diagram has only 348pt of left label budget.
                    // Measure the same font and complete strings as production,
                    // then reserve a provably nonzero margin in the wide case.
                    let font = w::font(16.0 * scale);
                    measured_group = [t!("Left Trackpad"), label].into_iter()
                        .map(|text| paint::text_width(ui.painter(), text, font.clone()))
                        .fold(0.0, f32::max);
                    if wide {
                        // 0.2625 is half the area outside the 47.5% device;
                        // 48*s covers the outer gap and keycap+text gap.
                        let width = minimum_width.max(((measured_group + 48.0 * scale + 32.0) / 0.2625).ceil());
                        area = Rect::from_min_size(area.min, vec2(width, area.height()));
                    }
                    paint_handheld_diagram(ui, area, scale, Some(&group));
                });
                finish_frame(&ctx, &mut output);
                assert!(area.right() <= screen.right(), "fixture must fit in its viewport");
                assert_eq!(area.width() >= 760.0 * scale, wide, "fixture must hit the real layout branch");
                if wide {
                    let side_w = (area.width() * 0.2625 - 16.0 * scale).max(1.0);
                    let cap = (24.0 * scale).min(side_w * 0.26).max(1.0);
                    let gap = (8.0 * scale).min(side_w * 0.07).max(1.0);
                    assert!(side_w - cap - gap - measured_group > 10.0, "wide fixture must actually leave a group margin");
                }
                let text_rect = |value: &str| {
                    output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == value =>
                            Some(text.galley.rect.translate(text.pos.to_vec2())),
                        _ => None,
                    }).expect("layout label painted")
                };
                let heading = text_rect(t!("Left Trackpad"));
                let command = text_rect(label);
                assert!(heading.bottom() < command.top());
                assert!(area.left() - 0.5 <= heading.left());
                assert!(heading.right() <= area.right() + 0.5);
                if wide {
                    let expected_x = command.right() - heading.width().max(command.width());
                    assert!((heading.left() - expected_x).abs() < 0.75);
                    assert!(heading.left() > area.left() + 10.0);
                } else {
                    assert!((heading.left() - area.left()).abs() < 0.75);
                    assert!(command.left() > heading.left());
                }
            }
        }
    }

    #[test]
    fn w53_deck_view_trackpad_mode_click_touch_direction_galley() {
        // Same output via a physical direction and an unclassified wheel input:
        // the command itself never attests what the user's finger did.
        let wheel = "mouse_button WHEEL_UP";
        assert!(matches!(Output::parse(wheel), Some(Output::Wheel(1))));
        let long = format!("game_action one {}_END", "é測試".repeat(14));
        let left = [
            ("click", "game_action one L_CLICK", "click"),
            ("touch", "game_action one L_TOUCH", "touch"),
            ("dpad_north", wheel, "north"),
            ("dpad_west", "game_action one L_WEST", "west"),
            ("scroll_up", wheel, "note"),
            ("vendor_unknown", long.as_str(), "note"),
        ];
        let right = [
            ("click", "game_action one R_CLICK", "click"),
            ("touch", "game_action one R_TOUCH", "touch"),
            ("dpad_south", wheel, "south"),
            ("dpad_east", "game_action one R_EAST", "east"),
        ];
        let inputs = |spec: &[(&str, &str, &str)]| spec.iter().map(|(name, command, _)|
            format!(r#""{name}" {{ "activators" {{ "press" {{ "bindings" {{ "binding" "{command}" }} }} }} }}"#)
        ).collect::<Vec<_>>().join("\n");
        let raw = format!(r#""controller_mappings" {{
            "controller_type" "controller_neptune"
            "group" {{ "id" "1" "mode" "scrollwheel" "inputs" {{ {} }} }}
            "group" {{ "id" "2" "mode" "relative_mouse" "inputs" {{ {} }} }}
            "preset" {{ "id" "0" "name" "one" "group_source_bindings" {{
                 "1" "left_trackpad active" "2" "right_trackpad active" }} }}
        }}"#, inputs(&left), inputs(&right));
        let doc = LayoutDocument::parse(&raw).expect("valid authored mapping");
        let before = doc.write();
        let scope = visit();
        let selection = ViewSelection::default();
        let saved = BindingChoice::Auto;
        let frame = |ctx: &egui::Context, focus: &mut Focus, snap: &ViewLayoutSnapshot,
                     selected, width, scale, top, events, confirm, back| {
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width+24.0, 7500.0))),
                events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, confirm);
                intent = draw_selected(ui, focus, 12.0, top, width, scale, scope, snap, &saved,
                    selected, back, true).1;
            });
            finish_frame(ctx, &mut out);
            (out, intent)
        };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                let project = |doc| ViewLayoutSnapshot::from_resolved_snapshot(
                    scope, "Fixture", &saved, doc, None, None, None, lang.code()).unwrap();
                let snap = project(Some(&doc));
                let original = snap.clone();
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                for width in [350.0, 1700.0] {
                    for scale in [1.0, 1.42, 1.5] {
                        let mut focus = Focus::default();
                        let (out, intent) = frame(&ctx, &mut focus, &snap, selection, width, scale,
                            -55.0, vec![], false, false);
                        assert_eq!(intent, None);
                        for (lane, side, mode, actions) in [
                            (0, "L", format!("{} · scrollwheel", t!("Scroll wheel")), left.as_slice()),
                            (1, "R", format!("{} · relative_mouse", t!("As Mouse")), right.as_slice()),
                        ] {
                            let notes = std::iter::once((mode, "note")).chain(actions.iter().map(
                                |&(input, cmd, mark)| (format!("{input} · {}", binding_label(cmd)), mark)));
                            let mut last_bottom = 0.0;
                            for (index, (caption, mark)) in notes.enumerate() {
                                let (clip, area) = out.shapes.iter().find_map(|c| match &c.shape {
                                    egui::Shape::Text(t) if t.galley.text() == caption && !t.galley.elided =>
                                        Some((c.clip_rect, t.galley.rect.translate(t.pos.to_vec2()))),
                                    _ => None,
                                }).unwrap_or_else(|| panic!("missing complete callout: {caption}"));
                                assert!(clip.expand(1.0).contains_rect(area), "{caption} {clip:?} {area:?}");
                                assert!(last_bottom <= clip.top() + 0.01);
                                last_bottom = clip.bottom();
                                let row = DiagramFocus::id(scope, selection, lane, 6 + index, &caption);
                                assert!(focus.exists(row), "measured callout must be read-only focusable");
                                let mut badge = None;
                                let mut outlined = false;
                                let mut triangle = None;
                                for c in out.shapes.iter().filter(|c| c.clip_rect == clip) {
                                    match &c.shape {
                                        egui::Shape::Text(t) if matches!(t.galley.text(), "L" | "R") => {
                                            assert_eq!(t.galley.text(), side);
                                            let r = t.galley.rect.translate(t.pos.to_vec2());
                                            assert!(!r.intersects(area), "glyph crosses its own caption");
                                            badge = Some(r);
                                        }
                                        egui::Shape::Rect(r) if r.stroke.width > 0.0 => outlined = true,
                                        egui::Shape::Path(p) if p.closed && p.points.len() == 3 => {
                                            triangle = Some([p.points[0], p.points[1], p.points[2]]);
                                        }
                                        _ => {}
                                    }
                                }
                                match mark {
                                    "note" => assert!(badge.is_none() && !outlined && triangle.is_none(),
                                        "unattested mode/input invented a physical glyph: {caption}"),
                                    "touch" => assert!(badge.is_some() && outlined && triangle.is_none(),
                                        "touch must paint its frame, not a click: {caption}"),
                                    dir => {
                                        assert!(badge.is_some() && !outlined);
                                        let [a,b,c] = triangle.expect("actual input arrow");
                                        let points_match = match dir {
                                            // Click and south both point down. Their position relative to
                                            // the pad legend distinguishes the two authored gestures.
                                            "click" | "south" => {
                                                let pad_y = badge.expect("painted pad legend").center().y;
                                                a.y == b.y && a.x.min(b.x) < c.x && c.x < a.x.max(b.x)
                                                    && c.y > a.y
                                                    && if dir == "click" { c.y < pad_y } else { a.y > pad_y }
                                            }
                                            "north" => a.y < b.y && b.y == c.y,
                                            "west" => a.x < b.x && b.x == c.x,
                                            "east" => b.x > a.x && a.x == c.x,
                                            _ => false,
                                        };
                                        assert!(points_match, "{caption}: incorrect painted arrow");
                                    }
                                }
                            }
                        }
                    }
                }
                // Read and hit the very same scrolled row: never edit or
                // activate a row that retired between pointer down and up.
                let (width, scale, top) = (800.0, 1.42, -75.0);
                let click = format!("click · {}", binding_label(left[0].1));
                let id = DiagramFocus::id(scope, selection, 0, 7, &click);
                let mut focus = Focus::default();
                frame(&ctx, &mut focus, &snap, selection, width, scale, top, vec![], false, false);
                focus.current = Some(id);
                let (out, intent) = frame(&ctx, &mut focus, &snap, selection, width, scale, top, vec![], true, false);
                assert_eq!(intent, None);
                let r = focus.focused().expect("actual click callout").0;
                assert!(out.shapes.iter().any(|c| c.clip_rect == r && matches!(&c.shape,
                    egui::Shape::Text(t) if t.galley.text() == click)));
                let pos = r.center();
                let event = |pressed| egui::Event::PointerButton { pos,
                    button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
                focus.current = Some(scope.back_id());
                let (_, intent) = frame(&ctx, &mut focus, &snap, selection, width, scale, top,
                    vec![egui::Event::PointerMoved(pos), event(true)], false, false);
                assert_eq!(intent, None);
                assert_eq!(frame(&ctx, &mut focus, &snap, selection, width, scale, top,
                    vec![event(false)], false, false).1, None);
                assert_eq!(focus.current, Some(id));
                let xbox = LayoutDocument::parse(&raw.replace("controller_neptune","controller_xboxone")).unwrap();
                let duplicate = LayoutDocument::parse(&raw.replace(r#""2" "right_trackpad active""#,
                    r#""2" "left_trackpad active""#)).unwrap();
                for (next, sel) in [(project(None), selection), (project(Some(&xbox)), selection),
                    (project(Some(&duplicate)), selection),
                    (snap.clone(), ViewSelection { surface: ViewSurface::Desktop, group: 0 })] {
                    frame(&ctx, &mut focus, &snap, selection, width, scale, top, vec![event(true)], false, false);
                    let (out, intent) = frame(&ctx, &mut focus, &next, sel, width, scale, top,
                        vec![event(false)], false, false);
                    assert_eq!(intent, None);
                    assert!(!focus.exists(id));
                    assert!(!out.shapes.iter().any(|c| matches!(&c.shape,
                        egui::Shape::Text(t) if t.galley.text()==click)));
                }
                assert_eq!(frame(&ctx, &mut focus, &snap, selection, width, scale, top,
                    vec![], false, true).1, Some(ViewLayoutIntent::Back));
                assert_eq!(snap, original);
            });
        }
        assert_eq!(doc.write(), before);
    }

    #[test]
    fn w52_left_trackpad_long_binding_wraps_in_real_fixed_wide_and_narrow_lanes() {
        let label = format!("{} END-OF-TRACKPAD-BINDING", "Synthetic trackpad command ".repeat(12));
        let group = DocumentGroup {
            title: "Synthetic layout".into(), is_layer: None,
            mapping_uncertain: false,
            bindings: vec![DocumentBinding {
                pad_icon: None,
                focus_key: None,
                source: "left_trackpad".into(), input: String::new(),
                control: None, label: label.clone(),
            }],
        };
        for scale in [1.0, 1.25, 1.5] {
            for (width, wide) in [(1600.0, true), (310.0, false)] {
                let ctx=egui::Context::default();
                ui::install_fonts(&ctx);
                let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(width+80.0,4000.0));
                let area=Rect::from_min_size(pos2(25.0,20.0),vec2(width,200.0));
                let mut output=ctx.run_ui(egui::RawInput {
                    screen_rect:Some(screen), ..Default::default()
                }, |ui| { paint_handheld_diagram(ui,area,scale,Some(&group)); });
                finish_frame(&ctx, &mut output);
                assert_eq!(area.width() >= 760.0*scale,wide);
                let text_shape=|value:&str| output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text()==value => Some((text,shape.clip_rect)),
                    _=>None,
                }).expect("the complete actual label must be painted");
                let (heading,heading_clip)=text_shape(t!("Left Trackpad"));
                let (command,command_clip)=text_shape(&label);
                assert!(command.galley.rows.len()>1, "expected a wrapped long binding");
                assert!(!command.galley.elided);
                assert!(!heading.galley.elided);
                let h=heading.galley.rect.translate(heading.pos.to_vec2());
                let c=command.galley.rect.translate(command.pos.to_vec2());
                assert!(h.bottom()<c.top());
                for (r,clip) in [(h,heading_clip),(c,command_clip)] {
                    assert!(r.left()>=area.left()-0.5 && r.right()<=area.right()+0.5);
                    assert!(r.left()>=clip.left()-1.0 && r.right()<=clip.right()+1.0);
                    assert!(r.top()>=clip.top()-1.0 && r.bottom()<=clip.bottom()+1.0);
                }
                if wide {
                    // A long measured group may legitimately use the entire
                    // lane. Still require its exact group-relative alignment.
                    let expected_x=c.right()-h.width().max(c.width());
                    assert!((h.left()-expected_x).abs()<0.75);
                } else {
                    assert!((h.left()-area.left()).abs()<0.75);
                    assert!(c.left()>h.left());
                }
            }
        }
    }

    #[test]
    fn w26_focus_on_group_control_changes_only_displayed_group() {
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let before = snapshot.clone();
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 850.0));
        let mut focus = Focus::default();
        focus.current = Some(visit().group_button(true));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let (_, intent) = draw_selected(ui, &mut focus, 10.0, 0.0, 880.0, 1.0, visit(), &snapshot,
                &BindingChoice::Auto, ViewSelection::default(), false, true);
            assert_eq!(intent, Some(ViewLayoutIntent::SelectGroup(1, true)));
        });
        finish_frame(&ctx, &mut out);
        assert_eq!(snapshot, before);
    }

    #[test]
    fn w26_desktop_surface_does_not_paint_game_bindings() {
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let (_, intent) = draw_selected(ui, &mut focus, 10.0, 0.0, 880.0, 1.0, visit(), &snapshot,
                &BindingChoice::Auto, ViewSelection { surface: ViewSurface::Desktop, group: 0 }, false, true);
            assert_eq!(intent, None);
        });
        finish_frame(&ctx, &mut output);
        let painted = |term: &str| output.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Text(t) => t.galley.text().contains(term),
            _ => false,
        });
        assert!(painted(super::super::layout_unresolved()));
        assert!(!painted("different_action"));
        assert!(!painted("First group"));
    }

    #[test]
    fn ui_w14_cold_view_uses_only_the_resolved_auto_document_and_named_author() {
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "title" "Cold layout"
            "author_name" "Fixture author"
        }"#).unwrap();
        let cold = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        assert!(cold.rows.iter().any(|row| row.text == "Cold layout"));
        assert!(cold.rows.iter().any(|row| row.text.contains("Fixture author")));
        let preview_only = ViewLayoutSnapshot::from_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, "en",
        ).unwrap();
        assert!(!preview_only.rows.iter().any(|row| row.text == "Cold layout"));
    }

    fn visit() -> ReadOnlyVisit {
        ReadOnlyVisit { visit: ViewVisit { owner: 5, game: 42, opened: 19 }, wake: None, generation: 9 }
    }

    #[test]
    fn w53_view_lower_binding_id_survives_same_visit_rear_projection_churn() {
        use super::super::{ReadState, RearViewReadback as R};
        let raw = W26_LAYOUT.replace("\"2\" \"button_diamond inactive\"", "\"2\" \"button_diamond active\"");
        let doc = LayoutDocument::parse(&raw).unwrap();
        let scope = visit();
        let choice = BindingChoice::Auto;
        let selection = ViewSelection::default();

        for (language, width, scale) in [
            (i18n::Lang::English, 780.0, 1.0),
            (i18n::Lang::SimplifiedChinese, 420.0, 1.5),
        ] {
            crate::builtin::with_language(language, || {
                let mut snapshot = ViewLayoutSnapshot::from_resolved_snapshot(scope, "Fixture", &choice,
                    Some(&doc), None, None, None, language.code()).unwrap();
                let doc_view = snapshot.displayed_document(selection).unwrap();
                let source_group = doc_view.group(selection).unwrap();
                assert_eq!(source_group.bindings.len(), 2);
                let proof = EffectiveRearView {
                    digest: snapshot.resolved_digest.clone(),
                    preset: Some(doc_view.preset_key(selection).unwrap().clone()),
                    labels: [Some("L4-fixture-bound".into()), None, None, None],
                    unsupported: [false; 4],
                    device_key: Some("fixture-device".into()),
                };
                let layout = |snapshot: &ViewLayoutSnapshot, selection| {
                    let doc = snapshot.displayed_document(selection);
                    let authored = doc.and_then(|doc| doc.group(selection));
                    let rear = snapshot.rear_group(selection, authored);
                    lower_rows(snapshot, scope, selection, doc, rear.as_ref().or(authored)).1
                };
                let bare = layout(&snapshot, selection);
                // The two source bindings must have distinct true keys.
                let a = bare[1].1.unwrap();
                let b = bare[2].1.unwrap();
                assert_ne!(a, b);
                let source_caption = bare[1].0.text.clone();
                snapshot.set_rear_readback(Some(proof.clone()));
                snapshot.set_rear_status(Some(ReadState::Ready), R::SavedUnverified);
                let partial = layout(&snapshot, selection);
                assert_eq!(partial[1].0.text, t!("Unknown"));
                let unknown_id = partial[1].1.unwrap();
                assert_eq!(partial[2].1, Some(a), "Unknown cannot own the former source ID");
                assert_eq!(partial[3].1, Some(b));
                let saved = partial[4].1.unwrap();

                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"),
                    crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width + 40.0, 1500.0));
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let mut frame = |snapshot: &ViewLayoutSnapshot, preferred: Option<Id>, press, back| {
                    if let Some(id) = preferred { focus.current = Some(id); }
                    let mut observed = None;
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        focus.begin(ui, None, press);
                        let intent = draw_selected(ui, &mut focus, 20.0, -235.0, width, scale,
                            scope, snapshot, &choice, selection, back, true).1;
                        observed = Some((focus.current, focus.exists(a), focus.exists(b),
                            focus.exists(saved), focus.exists(unknown_id), intent));
                    });
                    textures.finish(&mut output);
                    let paints = |caption: &str| output.shapes.iter().any(|shape|
                        matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == caption));
                    (observed.unwrap(), paints(&source_caption))
                };
                let (first, paints_a) = frame(&snapshot, Some(a), false, false);
                assert_eq!(first, (Some(a), true, true, true, true, None));
                assert!(paints_a);

                // Temporarily losing this overlay does not revoke the parsed
                // group. The same source stays selected, even with a stale A.
                snapshot.set_rear_readback(None);
                snapshot.set_rear_status(Some(ReadState::Ready), R::ScopeUnavailable);
                let (retired, paints_a) = frame(&snapshot, None, true, false);
                assert_eq!(retired, (Some(a), true, true, false, false, None));
                assert!(paints_a);

                snapshot.set_rear_readback(Some(proof.clone()));
                snapshot.set_rear_status(Some(ReadState::Ready), R::SavedUnverified);
                let (restored, _) = frame(&snapshot, None, false, false);
                assert_eq!(restored, first);

                // If the exact selected rear row disappears, fallback stays
                // in this group and a later matching restoration cannot steal it.
                let (focused_rear, _) = frame(&snapshot, Some(saved), false, false);
                assert_eq!(focused_rear.0, Some(saved));
                snapshot.set_rear_readback(None);
                snapshot.set_rear_status(Some(ReadState::Ready), R::ScopeUnavailable);
                let (fallback, _) = frame(&snapshot, None, true, false);
                assert_eq!(fallback, (Some(b), true, true, false, false, None));
                snapshot.set_rear_readback(Some(proof.clone()));
                snapshot.set_rear_status(Some(ReadState::Ready), R::SavedUnverified);
                assert_eq!(frame(&snapshot, None, false, false).0.0, Some(b));

                // A failed authoritative read still forbids same-visit resurrection.
                snapshot.set_rear_status(Some(ReadState::Ready), R::ReadUnavailable);
                snapshot.set_rear_readback(Some(proof));
                assert_eq!(frame(&snapshot, None, false, false).0.3, false);
                let other = layout(&snapshot, snapshot.shoulder_target(selection, 1));
                assert!(other.iter().all(|(_, key)| *key != Some(a) && *key != Some(b)));
                assert_eq!(frame(&snapshot, None, false, true).0.5, Some(ViewLayoutIntent::Back));
                assert_eq!(doc.write(), LayoutDocument::parse(&raw).unwrap().write());
            });
        }
    }

    #[test]
    fn w52_rear_view_status_retires_failed_projection_and_distinguishes_desktop_absence() {
        use super::super::{ReadState,RearViewReadback as R};
        let scope=ReadOnlyVisit{visit:ViewVisit{owner:1,game:42,opened:3},wake:None,generation:1};
        let mut snapshot=ViewLayoutSnapshot::from_resolved_snapshot(scope,"Fixture",&BindingChoice::Auto,
            None,None,None,None,"en").unwrap();
        let gamepad=ViewSelection{surface:ViewSurface::Gamepad,group:0};
        let desktop=ViewSelection{surface:ViewSurface::Desktop,group:0};
        snapshot.set_rear_status(Some(ReadState::Missing),R::NotSaved);
        assert_eq!(snapshot.unresolved_caption(gamepad.surface),t!("No source layout"));
        assert_eq!(snapshot.unresolved_caption(desktop.surface),t!("No desktop mapping"));
        assert_eq!(snapshot.rear_status_caption(gamepad.surface),Some(t!("Not saved")));
        assert!(snapshot.rear_status_caption(desktop.surface).is_none());
        assert!(snapshot.rear_group(gamepad,None).is_none());
        let view=EffectiveRearView{digest:None,preset:None,labels:[Some("A".into()),None,None,None],
            unsupported:[false,true,false,false],device_key:None};
        snapshot.set_rear_readback(Some(view.clone()));
        snapshot.set_rear_status(Some(ReadState::Missing),R::SavedUnverified);
        let merged=snapshot.rear_group(gamepad,None).unwrap();
        assert!(merged.bindings.iter().any(|b|b.control==Some(Control::R4)&&b.label.contains(t!("Unsupported"))));
        assert!(snapshot.rear_group(desktop,None).is_none());
        snapshot.set_rear_readback(None);
        snapshot.set_rear_status(Some(ReadState::Missing),R::ReadUnavailable);
        assert!(snapshot.rear_group(gamepad,None).is_none());
        assert_eq!(snapshot.rear_status_caption(gamepad.surface),Some(t!("Readback unavailable")));
        snapshot.set_rear_readback(Some(view.clone()));
        assert!(snapshot.rear_group(gamepad,None).is_none(),"same-visit failed read retires old bank");
        snapshot.set_source_read(Some(ReadState::Failed));
        assert_eq!(snapshot.unresolved_caption(desktop.surface),t!("Source layout unavailable"));
        assert_eq!(snapshot.unresolved_caption(gamepad.surface),t!("Source layout unavailable"));
        let mut reopened=ViewLayoutSnapshot::from_resolved_snapshot(ReadOnlyVisit{visit:ViewVisit{owner:2,opened:4,..scope.visit},generation:2,..scope},"Fixture",
            &BindingChoice::Auto,None,None,None,None,"en").unwrap();
        assert!(reopened.rear_group(gamepad,None).is_none());
        reopened.set_rear_readback(Some(view));
        assert!(reopened.rear_group(gamepad,None).is_some(),"a new verified read can restore a saved overlay");
    }

    #[test]
    fn w52_effective_rear_only_overlays_current_gamepad_scope_and_retires_device_change() {
        let scope = visit();
        let choice = BindingChoice::Auto;
        let mut snapshot = ViewLayoutSnapshot::from_snapshot(scope, "Fixture", &choice, None, None, None, "en").unwrap();
        let proof = EffectiveRearView { digest: None, preset: None, labels: [
            Some("A".into()), Some("B".into()), None, Some("Y".into()),
        ], unsupported:[false;4],device_key:Some("fixture-device-1".into()) };
        let gamepad = ViewSelection::default();
        let desktop = ViewSelection {surface: ViewSurface::Desktop, group: 0};
        assert!(snapshot.rear_group(gamepad, None).is_none());
        snapshot.set_rear_readback(Some(proof.clone()));
        let merged = snapshot.rear_group(gamepad, None).unwrap();
        assert!(merged.mapping_uncertain && merged.is_layer.is_none());
        assert_eq!(merged.bindings.iter().map(|b| b.control).collect::<Vec<_>>(),
            vec![Some(Control::L4), Some(Control::R4), Some(Control::R5)]);
        assert_eq!(merged.bindings[0].label, format!("{}: A", t!("Saved")));
        let rows = deck_control_rows(Some(&merged), &[(Control::L5, DeckKey::Cap("L5")),(Control::A,DeckKey::Cap("A"))]);
        assert!(rows.iter().all(|r| r.text == t!("Unknown")));
        assert!(snapshot.rear_group(desktop, None).is_none());
        assert!(snapshot.rear_group(ViewSelection {group: 1, ..gamepad}, None).is_none());
        snapshot.set_rear_readback(None);
        assert!(snapshot.rear_group(gamepad, None).is_none());
        snapshot.set_rear_readback(Some(proof.clone()));
        assert!(snapshot.rear_group(gamepad, None).is_some());
        snapshot.set_rear_readback(Some(EffectiveRearView {device_key:Some("fixture-device-2".into()), ..proof.clone()}));
        assert!(snapshot.rear_group(gamepad, None).is_none());
        snapshot.set_rear_readback(Some(proof));
        assert!(snapshot.rear_group(gamepad, None).is_none(), "device ABA is not a new verified view");
    }

    #[test]
    fn w52_effective_rear_preserves_raw_document_and_exact_selected_set() {
        let scope = visit();
        let choice = BindingChoice::Auto;
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let mut snapshot = ViewLayoutSnapshot::from_resolved_snapshot(scope, "Fixture", &choice,
            Some(&doc), None, None, None, "en").unwrap();
        let gamepad = ViewSelection::default();
        let actual = snapshot.document.as_ref().unwrap();
        let first = actual.group(gamepad).unwrap().clone();
        let preset = actual.preset_key(gamepad).unwrap().clone();
        let proof = EffectiveRearView { digest: snapshot.resolved_digest.clone(), preset: Some(preset),
            labels: [Some("A".into()), None, Some("B".into()), None], unsupported:[false;4],device_key:Some("fixture-device".into()) };
        snapshot.set_rear_readback(Some(proof.clone()));
        let merged = snapshot.rear_group(gamepad, Some(&first)).unwrap();
        assert_eq!(&merged.bindings[..first.bindings.len()], &first.bindings[..]);
        assert_eq!(merged.bindings.len(), first.bindings.len()+2);
        assert_eq!(snapshot.document.as_ref().unwrap().group(gamepad), Some(&first));
        let other = snapshot.shoulder_target(gamepad, 1);
        assert_ne!(other, gamepad);
        let raw_other = snapshot.document.as_ref().unwrap().group(other).unwrap();
        assert!(snapshot.rear_group(other, Some(raw_other)).is_none());
        snapshot.set_rear_readback(Some(EffectiveRearView { digest: Some("wrong-digest".into()), ..proof.clone() }));
        assert!(snapshot.rear_group(gamepad, Some(&first)).is_none());
        let mut preview = ViewLayoutSnapshot::from_snapshot(scope, "Fixture", &choice, Some(&doc), None, None, "en").unwrap();
        preview.set_rear_readback(Some(proof));
        assert!(preview.rear_group(gamepad, None).is_none(), "parsed preview is not an effective bank");
    }

    #[test]
    fn w52_view_shortcut_hints_follow_active_input_and_actual_shoulder_route() {
        assert_eq!(surface_hint(false, 0, false), Some("F6"));
        assert_eq!(surface_hint(false, 2, true), Some("F7"));
        assert_eq!(surface_hint(true, 0, false), Some("LB"));
        assert_eq!(surface_hint(true, 1, true), Some("RB"));
        assert_eq!(surface_hint(true, 2, false), None);
        assert_eq!(surface_hint(true, 2, true), None);
        // Additional groups must never advertise the shoulders as surface
        // shortcuts; the real keyboard shortcuts remain available.
        for next in [false, true] {
            assert_eq!(surface_hint(true, usize::MAX, next), None);
            assert_eq!(surface_hint(false, usize::MAX, next), Some(if next { "F7" } else { "F6" }));
        }
        let mut snapshot = ViewLayoutSnapshot::from_snapshot(visit(), "Fixture", &BindingChoice::Auto,
            None, None, None, "en").unwrap();
        assert!(!snapshot.pad_input);
        snapshot.set_pad_input(true);
        assert_eq!(surface_hint(snapshot.pad_input, 0, true), Some("RB"));
        snapshot.set_pad_input(false);
        assert_eq!(surface_hint(snapshot.pad_input, 0, true), Some("F7"));
    }

    #[test]
    fn w52_gyro_readback_separates_source_saved_and_unavailable_by_preset(){
        let doc=LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_steamdeck"
            "actions" { "A" { "title" "First" } "B" { "title" "Second" } }
            "group" { "id" "0" "mode" "mouse" }
            "preset" { "name" "A" "id" "0" "group_source_bindings" { "0" "gyro active" } }
            "preset" { "name" "B" "id" "1" "group_source_bindings" { "0" "gyro active" } }
        }"#).unwrap();
        let scope=visit();
        let choice=BindingChoice::Auto;
        let mut snap=ViewLayoutSnapshot::from_resolved_snapshot(scope,"test",&choice,Some(&doc),None,None,None,"en").unwrap();
        let digest=snap.resolved_digest.clone().unwrap();
        let make=|direct,inherited|SavedGyroView::test_projection(serde_json::json!({
            "owner":scope.visit.owner,"game":scope.visit.game,"choice":choice,"layout_sha256":digest,
            "gyro_set_version":1,"index":0,"set":"A"
        }),direct,inherited);
        let selection=ViewSelection::default();
        let local = client::pads::ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsRightStick,
            gyro_gate: Some(serde_json::from_value(serde_json::json!({
                "activation": "StickTouch",
                "button_mask": 0
            })).unwrap()),
            ..Default::default()
        };
        snap.set_gyro_readback(Some(make(Some(local),None)));
        let rows=snap.gyro_readback_rows(scope, selection);
        assert_eq!(rows[0].text,format!("{} · {}",t!("Gyro"),t!("Source layout")));
        assert_eq!(rows[1].text,"mouse");
        assert_eq!(rows[2].text,format!("{} · {}",t!("Gyro"),t!("Local override (saved)")));
        assert!(rows.iter().any(|row|row.text.contains(t!("As Right Stick"))));
        assert_eq!(rows.last().unwrap().text, format!("{}: {}", t!("Activation"), t!("Trackpad Touch")));
        assert_eq!(snap.gyro_readback_rows(scope,ViewSelection{group:1,..selection}).last().unwrap().text,t!("Unavailable"));
        let wrong=ReadOnlyVisit{visit:ViewVisit{owner:scope.visit.owner+1,..scope.visit},..scope};
        assert_eq!(snap.gyro_readback_rows(wrong,selection).last().unwrap().text,t!("Unavailable"));
        snap.set_gyro_readback(Some(make(None,Some(ScopedGyroMode::AsMouse))));
        assert!(snap.gyro_readback_rows(scope,selection).iter().any(|row|
            row.text.contains(t!("Inherit")) && row.text.contains(t!("As Mouse"))));
        snap.set_gyro_readback(Some(make(None,None)));
        assert_eq!(snap.gyro_readback_rows(scope,selection).last().unwrap().text,t!("No saved override"));
        let changed=LayoutDocument::parse(&doc.write().replace("\"mouse\"","\"joystick_move\"")).unwrap();
        let mut fresh=ViewLayoutSnapshot::from_resolved_snapshot(scope,"test",&choice,Some(&changed),None,None,None,"en").unwrap();
        fresh.set_gyro_readback(Some(make(Some(local),None)));
        assert_eq!(fresh.gyro_readback_rows(scope,selection).last().unwrap().text,t!("Unavailable"));
        let mut preview=ViewLayoutSnapshot::from_resolved_snapshot(scope,"test",&choice,None,Some(&doc),None,None,"en").unwrap();
        preview.set_gyro_readback(Some(make(Some(local),None)));
        assert!(preview.gyro_readback_rows(scope,selection).is_empty());
    }

    #[test]
    fn m5_view_layout_reads_exact_saved_rows_without_fabricating_remote_or_default_layout() {
        let mut doc = LayoutDocument::automatic();
        doc.set_title("Fixture VDF");
        doc.set_binding(Control::A, &Output::Key(0x20));
        let choice = BindingChoice::Template(TemplateChoice::BuiltIn(BuiltInTemplate::Camera));
        let mut template = GameControllerLayout::for_app(42, ControllerTemplateId::GamepadWithJoystickTrackpad);
        template.binding_overrides.insert(InputSource::LeftStick, InputBinding::new(
            InputSource::LeftStick, BindingMode::WasdKeys, Some("Fixture override"), Some(130),
        ));
        let mut cfg = ViewConfig::default();
        cfg.radial_menu.enabled = true;
        cfg.radial_menu.slots = vec!["Fixture radial A".into(), "Fixture radial B".into()];
        cfg.touch_menu.slots = vec!["Hidden disabled touch slot".into()];
        let doc_before = doc.write();
        let template_before = template.clone();
        let config_before = cfg.clone();
        let first = ViewLayoutSnapshot::from_snapshot(visit(), "Fixture game", &choice, Some(&doc), Some(&template), Some(&cfg), "en").unwrap();
        let has = |snapshot: &ViewLayoutSnapshot, value: &str| snapshot.rows.iter().any(|row| row.text.contains(value));
        assert!(has(&first, "#42 · Fixture game"));
        assert!(has(&first, "Fixture VDF"));
        assert!(has(&first, &format!("A  →  {}", Output::Key(0x20).display_label())));
        assert!(has(&first, "Left Stick  →  WASD · Fixture override · 130%"));
        assert!(has(&first, "2  ·  Fixture radial B"));
        assert!(!has(&first, "Hidden disabled touch slot"));

        for selection in [BindingChoice::Auto, BindingChoice::Workshop(77)] {
            let other = GameControllerLayout::for_app(999, template.template_id);
            let snapshot = ViewLayoutSnapshot::from_snapshot(visit(), "", &selection, Some(&doc), Some(&other), Some(&cfg), "en").unwrap();
            assert!(has(&snapshot, "#42"));
            assert!(!has(&snapshot, "Fixture VDF"));
            assert!(!has(&snapshot, template.template_id.name("en")));
            assert!(has(&snapshot, if selection == BindingChoice::Auto { t!("Automatic") } else { super::super::layout_unresolved() }));
        }
        assert_eq!(doc.write(), doc_before);
        assert_eq!(template, template_before);
        assert_eq!(cfg, config_before);
    }

    #[test]
    fn m5_view_layout_real_painter_only_returns_back_and_keeps_snapshot_intact() {
        let sheet = ViewLayoutSnapshot::from_snapshot(visit(), "Fake", &BindingChoice::Auto, None, None,
            None, "en").unwrap();
        let before = sheet.clone();
        let old = visit();
        let new = ReadOnlyVisit { generation: old.generation + 1, ..old };
        assert_ne!(old.back_id(), new.back_id());
        assert!(sheet.matches(old, &BindingChoice::Auto));
        assert!(!sheet.matches(new, &BindingChoice::Auto));
        assert!(!sheet.matches(old, &BindingChoice::Workshop(303)));
        let (sample, transition) = crate::odin_resume::Input::test_pair();
        let stamped = ReadOnlyVisit { wake: Some(sample.stamp()), ..old };
        let stamped_sheet = ViewLayoutSnapshot::from_snapshot(stamped, "Fake", &BindingChoice::Auto, None, None,
            None, "en").unwrap();
        transition(crate::odin_resume::Action::PrepareForSleep);
        transition(crate::odin_resume::Action::Resume);
        assert!(!stamped_sheet.matches(ReadOnlyVisit { wake: Some(sample.stamp()), ..stamped }, &BindingChoice::Auto));
        for (target, explicit_back, armed, expected) in [
            (old.key(2), false, true, None), // game identity focused + A
            (old.key(2), true, true, Some(ViewLayoutIntent::Back)), // A and B in one frame
            (old.back_id(), false, false, None), // opening A cannot re-activate Back
            (old.back_id(), false, true, Some(ViewLayoutIntent::Back)),
            (old.back_id(), true, false, Some(ViewLayoutIntent::Back)), // B can always leave
        ] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 600.0));
            let mut focus = Focus::default();
            focus.current = Some(target);
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, true);
                let (_, intent) = draw(ui, &mut focus, 10.0, 0.0, 340.0, 1.0, old, &sheet, &BindingChoice::Auto, explicit_back, armed);
                result = result.or(intent);
            });
            finish_frame(&ctx, &mut output);
            assert_eq!(result, expected);
        }
        assert_eq!(sheet, before);
    }

    #[test]
    fn w94_b6_view_only_row_focus_guards_ring_behind_not_steam_skin() {
        let doc = LayoutDocument::parse(&W26_LAYOUT.replace("different_action", "TUNIC")).unwrap();
        let sheet = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let old = visit();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 600.0));
        for steam_skin in [false, true] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| {
                d.insert_temp(
                    Id::unique("aurora_active_skin"),
                    if steam_skin {
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode
                    } else {
                        crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault
                    },
                );
            });
            let mut focus = Focus::default();
            let selected = ViewSelection { surface: ViewSurface::Gamepad, group: 1 };
            let (target, caption) = authored_lower_test_row(&sheet, old, selected, Control::B);
            assert!(caption.contains("TUNIC"));
            let mut height = 0.0;
            let mut measure = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                focus.begin(ui,None,false);
                height = draw_selected(ui,&mut focus,10.0,0.0,340.0,1.0,old,&sheet,
                    &BindingChoice::Auto,selected,false,true).0;
            });
            finish_frame(&ctx, &mut measure);
            // Scroll the actual full list into view through the same host
            // offset. The complete TUNIC binding is registered, never the
            // retired position or diagnostic identity.
            assert!(focus.exists(target));
            assert!(!focus.exists(old.key(2)));
            focus.current = Some(target);
            let mut measured = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    let (_, intent) = draw_selected(ui,&mut focus,10.0,300.0-height,340.0,1.0,
                        old,&sheet,&BindingChoice::Auto,selected,false,true);
                    measured = Some((focus.focused(), ui.clip_rect(), intent));
                },
            );
            finish_frame(&ctx, &mut output);
            let (focused, clip, intent) = measured.expect("actual scrolled lower row paint");
            let (row, place) = focused.expect("exact authored TUNIC row remains selected");
            assert_eq!(intent, None);
            assert_eq!(place, Place::Page);
            assert!(row.is_finite() && row.is_positive() && clip.contains_rect(row));
            assert!(row.width() >= 339.0);
            assert!(output.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.text() == caption
                    && row.expand(0.5).contains_rect(t.visual_bounding_rect()))));
            let has_focus_fill = output.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG && r.rect.width() >= 339.0)
            });
            let has_black_row_text = output.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.text().contains("TUNIC")
                        && t.galley.job.sections.iter().any(|sec| sec.format.color == Color32::BLACK))
            });
            assert_eq!(has_focus_fill, steam_skin, "steam_skin={steam_skin}");
            assert_eq!(has_black_row_text, steam_skin, "steam_skin={steam_skin}");
        }
    }


    #[test]
    fn w53_view_layout_known_authored_pad_families_keep_readonly_callouts() {
        const SOURCE: &str = r#""controller_mappings" {
            "title" "Authored saved view fixture"
            FAMILY_DECLARATION
            "actions" {
                "one" { "title" "SAME_VISIBLE_TITLE" }
                "two" { "title" "SAME_VISIBLE_TITLE" }
                "Desktop" { "title" "Desktop fixture" }
            }
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "game_action one FIRST_ONLY" } } } }
            } }
            "group" { "id" "2" "mode" "four_buttons" "inputs" {
                "button_b" { "activators" { "press" { "bindings" { "binding" "game_action two SECOND_ONLY" } } } }
            } }
            "group" { "id" "3" "mode" "four_buttons" "inputs" {
                "button_x" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
            } }
            "preset" { "id" "0" "name" "one" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "id" "1" "name" "two" "group_source_bindings" { "2" "button_diamond active" } }
            "preset" { "id" "2" "name" "Desktop" "group_source_bindings" { "3" "button_diamond active" } }
        }"#;
        let title = "Same name · Synthetic layout 键位 ".repeat(4);
        let scope = visit();
        let choice = BindingChoice::Auto;
        let cfg = ViewConfig::default();
        let saved_cfg = cfg.clone();
        let first = ViewSelection::default();
        let desktop = ViewSelection { surface: ViewSurface::Desktop, group: 0 };
        let space = Output::parse("key_press VK_20").unwrap().display_label();
        for (declaration, kind) in [
            (r#""controller_type" "controller_ps5""#, Some(AuthoredDevice::PlayStation)),
            (r#""controller_type" "controller_ps4""#, Some(AuthoredDevice::PlayStation)),
            (r#""controller_type" "controller_switch_pro""#, Some(AuthoredDevice::Nintendo)),
            (r#""controller_type" "controller_unrecognized""#, None),
            (r#""controller_type" "controller_ps5" "Controller_Type" "controller_switch_pro""#, None),
            (r#""controller_type" "controller_ps4" "controller_type" "controller_ps4""#, None),
            (r#""controller_type" { "id" "controller_ps5" }"#, None),
            ("", None),
        ] {
            let source = SOURCE.replace("FAMILY_DECLARATION", declaration).replace("SAME_VISIBLE_TITLE", title.trim());
            let original_bytes = source.as_bytes().to_vec();
            let doc = LayoutDocument::parse(&source).unwrap();
            let original_document = doc.write();
            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                crate::builtin::with_language(lang, || {
                    let mut snapshot = ViewLayoutSnapshot::from_resolved_snapshot(scope, "Saved fixture", &choice,
                        Some(&doc), None, None, Some(&cfg), lang.code()).unwrap();
                    snapshot.set_observed_device(Some("Connected Xbox Wireless Controller"));
                    snapshot.set_pad_input(true);
                    let snapshot_before = snapshot.clone();
                    let selected = snapshot.displayed_document(first).unwrap();
                    let second = snapshot.shoulder_target(first, 1);
                    assert_eq!(selected.kind, kind);
                    assert_eq!(snapshot.group_count(first), 2);
                    assert_eq!(snapshot.group_count(desktop), 1);
                    assert_eq!(selected.group(first).unwrap().title, selected.group(second).unwrap().title);
                    assert_eq!(snapshot.shoulder_target(second, 1), first);
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    for (width, scale) in [(790.0, 1.0), (635.0, 1.42), (435.0, 1.50)] {
                        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width + 20.0, 1800.0));
                        let raw = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        let mut focus = Focus::default();
                        let mut stale = None;
                        let mut current = first;
                        let mut gamepad_group = first.group;
                        for (view, transition, marker, cap, control) in [
                            (first, None, "FIRST_ONLY", "B", Control::A),
                            (second, Some((scope.group_button(true), ViewLayoutIntent::SelectGroup(1, true))),
                                "SECOND_ONLY", "A", Control::B),
                            (desktop, Some((scope.surface_id(ViewSurface::Desktop), ViewLayoutIntent::SelectSurface(ViewSurface::Desktop))),
                                space.as_str(), "Y", Control::X),
                            (second, Some((scope.surface_id(ViewSurface::Gamepad), ViewLayoutIntent::SelectSurface(ViewSurface::Gamepad))),
                                "SECOND_ONLY", "A", Control::B),
                            (first, Some((scope.group_button(false), ViewLayoutIntent::SelectGroup(0, false))),
                                "FIRST_ONLY", "B", Control::A),
                        ] {
                            if let Some((target, expected)) = transition {
                                let mut intent = None;
                                let mut out = ctx.run_ui(raw(), |ui| {
                                    focus.current = Some(target);
                                    focus.begin(ui, None, true);
                                    intent = draw_selected(ui, &mut focus, 10.0, 0.0, width, scale,
                                        scope, &snapshot, &choice, current, false, true).1;
                                });
                                textures.finish(&mut out);
                                assert_eq!(intent, Some(expected));
                                current = match intent {
                                    Some(ViewLayoutIntent::SelectSurface(surface)) => ViewSelection {
                                        surface, group: if surface == ViewSurface::Gamepad { gamepad_group } else { 0 },
                                    },
                                    Some(ViewLayoutIntent::SelectGroup(group, _)) => {
                                        gamepad_group = group;
                                        ViewSelection { group, ..current }
                                    }
                                    _ => unreachable!("only the verified navigation intent can change this fixture"),
                                };
                            }
                            assert_eq!(current, view);
                            let group = selected.group(view).unwrap();
                            assert_eq!(group.bindings.len(), 1);
                            let binding = &group.bindings[0];
                            assert_eq!(binding.control, Some(control));
                            let target = DiagramFocus::id(scope, view, 5, 0, &binding.label);
                            let mut actual = None;
                            let mut out = ctx.run_ui(raw(), |ui| {
                                focus.current = Some(target);
                                focus.begin(ui, None, true);
                                let result = draw_selected(ui, &mut focus, 10.0, 0.0, width, scale,
                                    scope, &snapshot, &choice, view, false, true);
                                actual = Some((result, focus.focused(), ui.clip_rect(),
                                    stale.is_some_and(|old| focus.exists(old))));
                            });
                            textures.with_frame(&mut out, |_, output| {
                                let ((height, intent), registered, clip, stale_visible) = actual.unwrap();
                                assert!(height > 0.0 && intent.is_none(), "confirm must not edit a callout");
                                assert!(!stale_visible, "another surface or group's focus remained active");
                                let painted_text = |needle: &str| output.shapes.iter().any(|s| matches!(
                                    &s.shape, egui::Shape::Text(t) if t.galley.text().contains(needle)));
                                for label in ["FIRST_ONLY", "SECOND_ONLY", space.as_str()] {
                                    assert_eq!(painted_text(label), label == marker, "{view:?} leaked {label}");
                                }
                                let outline = output.shapes.iter().find_map(|s| match &s.shape {
                                    egui::Shape::Path(path) if path.closed && path.points.len() == 18 =>
                                        Some(Rect::from_points(&path.points)),
                                    _ => None,
                                });
                                assert_eq!(painted_text(t!("Generic controller outline")), kind.is_some());
                                if kind.is_none() {
                                    assert!(outline.is_none() && registered.is_none(), "unproven type drew a diagram");
                                    return;
                                }
                                let outline = outline.expect("neutral outline path was painted");
                                let (row, place) = registered.expect("real selected binding is focusable");
                                assert!(matches!(place, Place::Page));
                                assert!(row.is_positive() && clip.contains_rect(row) && outline.bottom() < row.top());
                                if view.surface == ViewSurface::Gamepad {
                                    let title = output.shapes.iter().find_map(|s| match &s.shape {
                                        egui::Shape::Text(t) if t.galley.text().starts_with(
                                            if view == first { "1 / 2" } else { "2 / 2" }) =>
                                            Some(t.visual_bounding_rect()),
                                        _ => None,
                                    }).expect("real wrapped group title");
                                    assert!(title.bottom() < outline.top(), "long group title overlaps the diagram");
                                }
                                let badge = Rect::from_min_max(row.min, pos2(row.left() + 32.0 * scale, row.bottom()));
                                let in_badge = |s: &egui::epaint::ClippedShape| badge.contains_rect(s.shape.visual_bounding_rect());
                                assert!(output.shapes.iter().any(|s| in_badge(s) && matches!(&s.shape,
                                    egui::Shape::Circle(c) if c.fill == SpPalette::HIGH_EMPHASIS)));
                                let letter = output.shapes.iter().any(|s| in_badge(s) && matches!(
                                    &s.shape, egui::Shape::Text(t) if t.galley.text() == cap));
                                let ps_vector = output.shapes.iter().any(|s| in_badge(s) && match &s.shape {
                                    egui::Shape::LineSegment { .. } => control == Control::A,
                                    egui::Shape::Circle(c) => control == Control::B && c.stroke.width > 0.0,
                                    egui::Shape::Rect(r) => control == Control::X && r.stroke.width > 0.0,
                                    _ => false,
                                });
                                assert_eq!(letter, kind == Some(AuthoredDevice::Nintendo));
                                assert_eq!(ps_vector, kind == Some(AuthoredDevice::PlayStation));
                                let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                                assert!(meshes.iter().any(|m| match &m.primitive {
                                    egui::epaint::Primitive::Mesh(mesh) => mesh.vertices.iter().any(|v|
                                        m.clip_rect.contains(v.pos) && badge.contains(v.pos)
                                            && v.color == SpPalette::HIGH_EMPHASIS),
                                    _ => false,
                                }), "keycap path never reached a visible tessellated mesh");
                            });
                            stale = Some(target);
                        }
                        for explicit_back in [true, false] {
                            let mut intent = None;
                            let mut out = ctx.run_ui(raw(), |ui| {
                                focus.current = Some(scope.back_id());
                                focus.begin(ui, None, !explicit_back);
                                intent = draw_selected(ui, &mut focus, 10.0, 0.0, width, scale, scope,
                                    &snapshot, &choice, first, explicit_back, true).1;
                            });
                            textures.finish(&mut out);
                            assert_eq!(intent, Some(ViewLayoutIntent::Back));
                        }
                    }
                    assert_eq!(snapshot, snapshot_before);
                });
            }
            assert_eq!(source.as_bytes(), original_bytes.as_slice());
            assert_eq!(doc.write(), original_document);
            assert_eq!(cfg, saved_cfg);
        }
    }

    #[test]
    fn m28j_multi_set_switch_and_scale_keep_physical_callouts_disjoint() {
        let scope = visit();
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let choice = BindingChoice::Auto;
        let sheet = ViewLayoutSnapshot::from_resolved_snapshot(
            scope, "Fixture", &choice, Some(&doc), None, None, None, "en",
        ).unwrap();
        assert_eq!(sheet.group_count(ViewSelection::default()), 2);

        let key_label = Output::parse("key_press VK_20").unwrap().display_label();
        for (width, scale) in [(1200.0, 1.0), (960.0, 1.25), (680.0, 1.5)] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width + 20.0, 1800.0));
            for (group_idx, expected_label, expected_binding, absent_label) in [
                (0usize, "1 / 2", key_label.as_str(), "different_action"),
                (1usize, "2 / 2", "different_action", key_label.as_str()),
            ] {
                let selection = ViewSelection { surface: ViewSurface::Gamepad, group: group_idx };
                let mut focus = Focus::default();
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        focus.begin(ui, None, false);
                        let (height, intent) = draw_selected(
                            ui, &mut focus, 10.0, 20.0, width, scale, scope,
                            &sheet, &choice, selection, false, true,
                        );
                        assert_eq!(intent, None);
                        assert!(height > 100.0);
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);
                let has = |needle: &str| out.shapes.iter().any(|s| matches!(
                    &s.shape,
                    egui::Shape::Text(t) if t.galley.text().contains(needle)
                ));
                assert!(has(expected_label), "missing {expected_label} at width={width} scale={scale}");
                assert!(has(expected_binding), "missing {expected_binding} at width={width} scale={scale}");
                assert!(!has(absent_label), "stale {absent_label} leaked into group {group_idx}");
                // Group progress label must stay strictly clipped between the left and right switcher buttons.
                let side = (76.0 * scale).min(width * 0.20).max(1.0);
                let gap = (8.0 * scale).min(width * 0.04).max(1.0);
                let center_left = 10.0 + side + gap;
                let center_right = 10.0 + width - side - gap;
                let progress_shape = out.shapes.iter().find(|s| matches!(
                    &s.shape,
                    egui::Shape::Text(t) if t.galley.text().contains(expected_label)
                )).expect("group progress text");
                assert!(progress_shape.clip_rect.left() >= center_left - 0.5
                    && progress_shape.clip_rect.right() <= center_right + 0.5,
                    "group progress clip {:?} overlaps side buttons [{center_left}, {center_right}]",
                    progress_shape.clip_rect);
            }
        }
    }

    #[test]
    fn w53_m48v_retired_layout_rows_do_not_transfer_to_empty_or_same_caption_device() {
        const DATA: &str = r#""controller_mappings" {
            "title" "Offline fixture"
            "controller_type" "DEVICE_FAMILY"
            "actions" {
                "primary" { "title" "SAME SET NAME" }
                "empty" { "title" "SAME SET NAME" }
            }
            "group" { "id" "1" "mode" "four_buttons" "gameactions" { "primary" "LONG_COMMAND" } }
            "preset" { "id" "0" "name" "primary" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "id" "1" "name" "empty" "group_source_bindings" { } }
        }"#;
        let old_scope = visit();
        let fresh_scope = ReadOnlyVisit { generation: old_scope.generation + 1, ..old_scope };
        let picked = ViewSelection::default();
        let empty = ViewSelection { group: 1, ..picked };
        let long_label = format!("{} END_MARKER", "Offline keyboard layout command ".repeat(9));
        let layout = |family: &str| {
            let source = DATA.replace("DEVICE_FAMILY", family).replace("LONG_COMMAND", &long_label);
            LayoutDocument::parse(&source).unwrap()
        };
        let origin = layout("controller_neptune");
        let replacement = layout("controller_xboxone");
        let origin_before = origin.write();
        let replacement_before = replacement.write();
        let choice = BindingChoice::Auto;
        let original = ViewLayoutSnapshot::from_resolved_snapshot(
            old_scope, "Fixture", &choice, Some(&origin), None, None, None, "en",
        ).unwrap();
        let new_device = ViewLayoutSnapshot::from_resolved_snapshot(
            fresh_scope, "Fixture", &choice, Some(&replacement), None, None, None, "en",
        ).unwrap();
        let view_rows = |snapshot: &ViewLayoutSnapshot, scope, selection| {
            let doc = snapshot.displayed_document(selection);
            let group = doc.and_then(|doc| doc.group(selection));
            lower_rows(snapshot, scope, selection, doc, group)
        };
        let occupied = view_rows(&original, old_scope, picked);
        let vacant = view_rows(&original, old_scope, empty);
        let other = view_rows(&new_device, fresh_scope, picked);
        // ARM64's read-only native gyro projection appends two section/value
        // pairs even without a saved override. The mapping row roster remains
        // exact: one heading + one binding/status, not "at least two rows".
        let target_row = |rows: &(Id, Vec<(Row, Option<Id>)>), empty: bool| {
            let entries = &rows.1;
            let gyro_tail = if client::STANDALONE_ARM {
                vec![
                    (format!("{} · {}", t!("Gyro"), t!("Source layout")), true),
                    (t!("No binding").to_owned(), false),
                    (format!("{} · {}", t!("Gyro"), t!("Local override (saved)")), true),
                    (t!("Unavailable").to_owned(), false),
                ]
            } else { Vec::new() };
            assert_eq!(entries.len(), 2 + gyro_tail.len());
            assert!(entries[0].0.section && entries[0].1.is_none());
            assert!(entries[0].0.text.contains("SAME SET NAME"));
            let matches: Vec<_> = entries.iter().enumerate().filter(|(_, (row, _))|
                !row.section && (row.text.ends_with("END_MARKER") || row.text == t!("Unassigned")))
                .map(|(index, _)| index).collect();
            assert_eq!(matches, vec![1], "exactly one semantic mapping/status target");
            let target = &entries[1].0;
            if empty { assert_eq!(target.text, t!("Unassigned")); }
            else { assert!(target.text.ends_with("END_MARKER"), "{:?}", target.text); }
            for ((row, _), (text, section)) in entries[2..].iter().zip(gyro_tail) {
                assert_eq!((&row.text, row.section), (&text, section));
            }
            let mut ids = std::collections::HashSet::new();
            for (row, id) in entries {
                assert_eq!(id.is_none(), row.section, "only value rows own focus");
                if let Some(id) = id { assert!(ids.insert(*id), "duplicate focus identity"); }
            }
            (entries[1].1.unwrap(), ids)
        };
        let (previous_binding, occupied_ids) = target_row(&occupied, false);
        let (empty_status, vacant_ids) = target_row(&vacant, true);
        let (current_binding, other_ids) = target_row(&other, false);
        assert!(occupied_ids.is_disjoint(&vacant_ids));
        assert!(occupied_ids.is_disjoint(&other_ids));
        assert!(vacant_ids.is_disjoint(&other_ids));
        assert_eq!(occupied.1[1].0.text, other.1[1].0.text, "identical visible mappings are intentional");
        assert_ne!(occupied.0, vacant.0);
        assert_ne!(occupied.0, other.0);
        assert_ne!(previous_binding, empty_status);
        assert_ne!(previous_binding, current_binding);

        for (width, scale) in [(850.0, 1.00), (690.0, 1.42), (425.0, 1.50)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 1050.0));
            let mut focus = Focus::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut frame = |rows: &(Id, Vec<(Row, Option<Id>)>), scope: ReadOnlyVisit,
                             selection: ViewSelection, seed: Option<Id>, press: bool, enabled: bool| {
                if let Some(id) = seed { focus.current = Some(id); }
                let mut seen = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, press);
                    ui.scope(|ui| {
                        if !enabled { ui.disable(); }
                        let changed = reconcile_lower_focus(ui, &mut focus, scope, selection, rows.0,
                            rows.1.iter().filter_map(|(_, id)| *id).collect());
                        seen = Some((changed, focus.current, focus.take_press()));
                        let galley = cfg_paint::summary_text(ui.painter(), &rows.1[1].0.text,
                            width - 48.0, 18.0 * scale, Color32::WHITE);
                        assert!(!galley.elided);
                        assert!(galley.size().x <= width - 47.0);
                        if rows.1[1].0.text.ends_with("END_MARKER") { assert!(galley.rows.len() > 1); }
                        ui.painter().galley(pos2(24.0, 24.0), galley, Color32::WHITE);
                    });
                });
                textures.finish(&mut out);
                assert!(out.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(t) if t.galley.text() == rows.1[1].0.text
                )));
                seen.unwrap()
            };
            assert_eq!(frame(&occupied, old_scope, picked, Some(previous_binding), false, true),
                (false, Some(previous_binding), false));
            // A disabled measurement pass must not consume the active visit's retained roster.
            assert_eq!(frame(&vacant, old_scope, empty, None, false, false),
                (false, Some(previous_binding), false));
            // The incoming A cannot claim the unassigned caption or the fallback tab.
            assert_eq!(frame(&vacant, old_scope, empty, None, true, true),
                (true, Some(old_scope.surface_id(empty.surface)), false));
            // A deliberate return to the occupied group does not steal a current tab target.
            assert_eq!(frame(&occupied, old_scope, picked, None, false, true),
                (true, Some(old_scope.surface_id(picked.surface)), false));
            // The host has switched visits and explicitly selected the new tab.
            assert_eq!(frame(&other, fresh_scope, picked, Some(fresh_scope.surface_id(picked.surface)),
                false, true), (false, Some(fresh_scope.surface_id(picked.surface)), false));
            assert_eq!(frame(&other, fresh_scope, picked, Some(current_binding), false, true),
                (false, Some(current_binding), false));
        }
        assert_eq!(origin.write(), origin_before);
        assert_eq!(replacement.write(), replacement_before);
    }


    #[test]
    fn m49r_removed_deck_side_focus_returns_only_to_current_view_tab() {
        let scope = visit();
        let selection = ViewSelection::default();
        let tab = scope.surface_id(selection.surface);
        let long = format!("{} END_MARKER", "Synthetic rear command ".repeat(8));
        let bind = |control, label: &str| DocumentBinding {
            source: "test".into(), input: String::new(), control: Some(control),
            label: label.into(), pad_icon: None, focus_key: None,
        };
        let old = DocumentGroup {
            title: "Action set".into(), is_layer: Some(false), mapping_uncertain: false,
            bindings: vec![bind(Control::L4, &long), bind(Control::R4, "Right rear")],
        };
        let right_only = DocumentGroup { bindings: vec![bind(Control::R4, "Right rear")], ..old.clone() };
        let empty = DocumentGroup { bindings: vec![], ..old.clone() };
        let side = deck_side_rows(Some(&old));
        let left = DiagramFocus::id(scope, selection, 0, 2, &side[0][2].text);
        let right = DiagramFocus::id(scope, selection, 1, 2, &side[1][2].text);
        assert_ne!(left, right);
        assert!(side[0][2].text.ends_with("END_MARKER"));

        for (width, scale) in [(780.0, 1.0), (360.0, 1.5)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 800.0));
            let mut tex = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut frame = |group: &DocumentGroup, seed: Option<Id>, press: bool, enabled: bool| {
                if let Some(id) = seed { focus.current = Some(id); }
                let mut seen = None;
                let mut long_wrapped = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, press);
                    ui.scope(|ui| {
                        if !enabled { ui.disable(); }
                        let retired = reconcile_deck_side_focus(ui, &mut focus, scope, selection, Some(group));
                        let pending = focus.take_press();
                        let _ = focus.item(ui, tab, Rect::from_min_size(pos2(12.0, 12.0), vec2(140.0, 44.0)),
                            ui.clip_rect(), Place::Page);
                        let sides = deck_side_rows(Some(group));
                        let mut diagram = DiagramFocus { scope, selection, focus: &mut focus };
                        for (lane, lines) in sides.iter().enumerate() {
                            let r = Rect::from_min_size(pos2(12.0 + lane as f32 * (width * 0.5), 100.0),
                                vec2(width * 0.5 - 24.0, 100.0));
                            let line = &lines[2];
                            let _ = diagram.line(ui, lane, 2, line, r, scale);
                            let ink = Color32::WHITE;
                            let galley = cfg_paint::summary_text(ui.painter(), &line.text, r.width(), 16.0 * scale, ink);
                            if line.text.ends_with("END_MARKER") {
                                long_wrapped = Some(!galley.elided && galley.rows.len() > 1);
                            }
                            ui.painter().galley(r.min, galley, ink);
                        }
                        seen = Some((retired, focus.current, pending, focus.exists(left), focus.exists(right)));
                    });
                });
                tex.finish(&mut output);
                assert_ne!(long_wrapped, Some(false));
                assert!(output.shapes.iter().any(|s| matches!(s.shape, egui::Shape::Text(_))));
                seen.unwrap()
            };
            assert_eq!(frame(&old, Some(left), false, true), (false, Some(left), false, true, true));
            assert!(!frame(&empty, None, false, false).0, "passive paint cannot change the roster");
            assert_eq!(frame(&right_only, None, true, true), (true, Some(tab), false, false, true));
            assert_eq!(frame(&old, None, false, true), (false, Some(tab), false, true, true));
            assert_eq!(frame(&right_only, Some(right), false, true), (false, Some(right), false, false, true));
            assert_eq!(frame(&empty, None, true, true), (true, Some(tab), false, false, false));
            assert_eq!(frame(&empty, None, true, true), (false, Some(tab), true, false, false));
        }
    }


}

#[cfg(test)]
mod m50p_pad_inspection_tests {
use super::*;
fn document() -> LayoutDocument {
    LayoutDocument::parse(r#"
"controller_mappings" {
 "controller_type" "controller_xboxone"
 "actions" { "game" { "title" "Game" } }
 "action_layers" { "layer" { "title" "Layer" "parent" "game" } }
 "group" { "id" "1" "mode" "four_buttons" "inputs" {
 "button_a" { "activators" {
 "Full_Press" { "bindings" { "binding" "pad A" "binding" "pad A" "binding" "xinput_button A" "binding" "key_press K" } }
 "Double_Press" { "bindings" { "binding" "Pad: A" } }
 "Long_Press" { "bindings" { "binding" "game_action game Hold" } }
 } }
 "button_b" { "activators" { "Full_Press" { "bindings" { "binding" "unassigned" } } } }
 } }
 "group" { "id" "2" "mode" "four_buttons" "inputs" {
 "button_x" { "activators" { "Full_Press" { "bindings" { "binding" "pad X" } } } }
 } }
 "preset" { "name" "game" "group_source_bindings" { "1" "button_diamond active" } }
 "preset" { "name" "layer" "group_source_bindings" { "2" "button_diamond active" } }
}
"#).unwrap()
}
#[test] fn real_protocol_unknown_is_not_bound() {
    crate::builtin::with_language(i18n::Lang::English, || {
 assert_eq!(Output::parse("Pad: A"),None);
 assert_eq!(Output::parse("pad A"),Some(Output::Pad(Control::A)));
 assert_ne!(binding_label("Pad: A"),binding_label("pad A"),"unknown raw collides with typed output");
 assert_eq!(binding_label("Pad: A"),format!("{}: Pad: A",t!("Unknown")));
 assert_eq!(binding_label(""),"");
    });
}
#[test] fn real_projection_keeps_timing_layer_unassigned_and_distinct_outputs() {
    crate::builtin::with_language(i18n::Lang::English, || {
 let doc=document();let before=doc.write();
 let view=DocumentView::from_document(&doc);
 assert_eq!(view.groups.len(),2);
 let base=&view.groups[0]; let layer=&view.groups[1];
 assert_eq!(base.is_layer,Some(false));assert_eq!(layer.is_layer,Some(true));
 let labels:Vec<_>=base.bindings.iter().map(|row|row.label.as_str()).collect();
 eprintln!("base={labels:?}; layer={:?}",layer.bindings);
 assert!(labels.contains(&t!("Unassigned")));
 assert!(labels.contains(&format!("{} · game · Hold",t!("Button Hold")).as_str()));
 assert!(labels.contains(&format!("{} · {}: Pad: A",t!("Double press"),t!("Unknown")).as_str()));
 assert_eq!(layer.bindings[0].label,"Pad: X");
 assert_eq!(doc.write(),before);
 assert_eq!(labels[0],format!("{} · Pad: A + Key: K",t!("Regular press")),"same typed output repeats within one activator");
    });
}

#[test]
fn m50p_chord_display_deduplicates_only_within_each_activator() {
    crate::builtin::with_language(i18n::Lang::English, || {
    let source = document().write()
        .replace("\"Pad: A\"", "\"pad A\"")
        .replace("\"game_action game Hold\"", "\"game_action game Hold, Native caption\"");
    let doc = LayoutDocument::parse(&source).unwrap();
    let before = doc.write();
    let view = DocumentView::from_document(&doc);
    let base = &view.groups[0];
    assert_eq!(base.bindings.len(), 4);
    assert_eq!(base.bindings[1].label, format!("{} · Pad: A", t!("Double press")));
    assert_eq!(base.bindings[2].label, format!("{} · Native caption · game · Hold", t!("Button Hold")));
    assert_ne!(base.bindings[0].focus_key, base.bindings[1].focus_key);
    assert_eq!(doc.write(), before);
    let changed = LayoutDocument::parse(&source.replace("\"xinput_button A\"", "\"gamepad_button A\"")).unwrap();
    let other = DocumentView::from_document(&changed);
    assert_eq!(other.groups[0].bindings[0].label, base.bindings[0].label);
    assert_ne!(other.groups[0].bindings[0].focus_key, base.bindings[0].focus_key,
        "same display must not erase distinct raw authored sequences");
    });
}

  #[test]
  fn m56z_explicit_unassigned_localized_without_changing_raw_identity() {
      // Same physical control and same output in different activators; only
      // repeated equivalent outputs inside one chord may collapse.
      let mut doc = LayoutDocument::parse(r#""controller_mappings" {
 "controller_type" "controller_xboxone"
 "actions" {"game" {"title" "Same"} "other" {"title" "Same"}}
 "group" {"id" "1" "mode" "four_buttons" "inputs" {
 "button_a" {"activators" {"Full_Press" {"bindings" {"binding" "key_press K"}}}}
 "button_b" {"activators" {
 "Full_Press" {"bindings" {"binding" "unassigned" "binding" "unassigned"}}
 "Release_Press" {"bindings" {"binding" "unassigned"}}
 }} }}
 "group" {"id" "2" "mode" "four_buttons" "inputs" {"button_x" {"activators" {"Full_Press" {"bindings" {"binding" "pad X"}}}}}}
 "preset" {"name" "game" "group_source_bindings" {"1" "button_diamond active"}}
 "preset" {"name" "other" "group_source_bindings" {"2" "button_diamond active"}}
 }"#).unwrap();
      doc.set_binding(Control::Y, &Output::Unassigned);
      let mut original = None;
      let before = doc.write();
      for lang in i18n::Lang::ALL {
          crate::builtin::with_language(lang, || {
              assert_eq!(Output::parse("unassigned"), Some(Output::Unassigned));
              assert_eq!(Output::Unassigned.display_label(), "Unassigned");
              let expected = t!("Unassigned");
              if lang == i18n::Lang::English { assert_eq!(expected, "Unassigned"); }
              if lang == i18n::Lang::SimplifiedChinese { assert_eq!(expected, "未分配"); }
              assert_eq!(binding_label("unassigned"), expected);
              assert_eq!(binding_label("Pad: A"), format!("{}: Pad: A", t!("Unknown")));
              assert_eq!(binding_label("pad A"), "Pad: A");
              assert_eq!(binding_label("key_press K"), "Key: K");
              let view = DocumentView::from_document(&doc);
              let base = view.group(ViewSelection { surface: ViewSurface::Gamepad, group: 0 }).unwrap();
              let labels: Vec<_> = base.bindings.iter().filter(|b| b.input == "button_b").map(|b| b.label.as_str()).collect();
              assert_eq!(labels, vec![format!("{} · {expected}",t!("Regular press")), format!("{} · {expected}",t!("Release press"))], "explicit empty rows, not absence or collapsed activator");
              let overrides = view.group(ViewSelection { surface: ViewSurface::Gamepad, group: 2 }).unwrap();
              assert_eq!(overrides.bindings.len(), 1);
              assert_eq!(overrides.bindings[0].label, expected, "explicit saved override localizes too");
              assert_eq!(doc.overrides().collect::<Vec<_>>(), vec![(Control::Y, Output::Unassigned)]);
              let keys: Vec<_> = base.bindings.iter().chain(&overrides.bindings).map(|b| b.focus_key).collect();
              assert_eq!(keys.iter().collect::<std::collections::HashSet<_>>().len(), keys.len());
              if let Some(ref old) = original { assert_eq!(&keys, old, "locale changes display only"); }
              else { original = Some(keys); }
              assert_eq!(view.group(ViewSelection { surface: ViewSurface::Gamepad, group: 1 }).unwrap().bindings[0].label, "Pad: X");
              assert_eq!(doc.write(), before);
          });
      }
  }

}

#[cfg(test)]
mod m54i_mode_regressions {
    use super::*;

    fn empty(scope: ReadOnlyVisit, choice: BindingChoice) -> ViewLayoutSnapshot {
        ViewLayoutSnapshot {
            key: scope.back_id(), wake: scope.wake, choice, rows: vec![], details: vec![],
            document: None, resolved_identity: None, resolved_digest: None, saved_gyro: None,
            saved_commands: None, saved_rear: None, rear_status: super::super::RearViewReadback::Unknown,
            source_read: None, rear_device: None, rear_retired: false, pad_input: false,
            browse_available: false, local_buttons: None, observed_device: None,
            preview_document: None, preview_identity: None,
        }
    }

    fn projection(controller_type: &str, selected_binding: &str) -> DocumentView {
        let group = |label: &str| DocumentGroup {
            title: "Same set caption".into(), is_layer: Some(false), mapping_uncertain: false,
            bindings: vec![DocumentBinding {
                pad_icon: None, focus_key: None, source: "button_diamond".into(),
                input: "button_a".into(), label: label.into(), control: None,
            }],
        };
        DocumentView {
            focus_key: Id::NULL, kind: Some(AuthoredDevice::Xbox), controller_type: controller_type.into(),
            groups: vec![group("Default"), group(selected_binding)],
            preset_keys: vec![Some((0, "default".into())), Some((1, "selected".into()))],
            gamepad_groups: vec![0, 1], desktop_group: None,
        }
    }

    #[test]
    fn m54i_preview_dropout_replacement_return_keeps_only_saved_manual_group() {
        let opened = ReadOnlyVisit { visit: ViewVisit { owner: 5, game: 42, opened: 19 },
            wake: None, generation: 9 };
        let replacement = ReadOnlyVisit { generation: 10, ..opened };
        let returned = ReadOnlyVisit { generation: 11, ..opened };
        let selected = ViewSelection { surface: ViewSurface::Gamepad, group: 1 };
        let desktop = ViewSelection { surface: ViewSurface::Desktop, group: 0 };
        let community = BindingChoice::Community(54);
        let preview_name = "Synthetic community option".to_string();
        let mut preview = empty(opened, community.clone());
        preview.preview_identity = Some(preview_name.clone());
        assert!(!preview.device_neutral_empty(), "metadata-only preview must retire on proof loss");
        let dropout = empty(opened, BindingChoice::Auto);
        assert!(dropout.device_neutral_empty());
        assert_eq!(dropout.group_count(selected), 0);

        let staged = projection("controller_xboxone", "unsaved community edit");
        preview.preview_document = Some(staged.clone());
        assert!(preview.matches(opened, &community));
        assert_eq!(preview.group_count(selected), 2);
        assert_eq!(preview.displayed_document(selected).unwrap().group(selected).unwrap()
            .bindings[0].label, "unsaved community edit");
        assert!(preview.displayed_document(desktop).is_none(), "do not show preview as Desktop");

        let mut next = empty(replacement, community.clone());
        next.preview_identity = Some(preview_name);
        // Visible caption, bindings, family and ordinal are deliberately identical.
        next.preview_document = Some(projection("controller_xbox360", "unsaved community edit"));
        assert!(!preview.same_selected_group(&next, selected), "do not inherit the old group by ordinal");
        assert!(!preview.matches(replacement, &community), "no stale interaction on replacement");
        assert!(!preview.matches(returned, &community), "returning kit requires a fresh visit");
        assert_ne!(opened.surface_id(selected.surface), returned.surface_id(selected.surface));

        // The fresh read-only sheet projects the returned saved manual mapping.
        let manual = BindingChoice::LocalFile("synthetic-saved.vdf".into());
        let mut saved = empty(returned, manual.clone());
        saved.resolved_identity = Some("Synthetic saved manual mapping".into());
        saved.resolved_digest = Some("fixture-digest".into());
        let authentic = projection("controller_xboxone", "saved manual mapping");
        saved.document = Some(authentic.clone());
        assert!(saved.matches(returned, &manual));
        assert!(!saved.matches(returned, &community));
        assert!(!saved.matches(opened, &manual));
        assert!(!preview.same_selected_group(&saved, selected));
        assert_eq!(saved.displayed_document(selected).unwrap().group(selected).unwrap()
            .bindings[0].label, "saved manual mapping");
        assert_eq!(saved.document.as_ref(), Some(&authentic));
        assert_eq!(preview.preview_document.as_ref(), Some(&staged));
    }
}
