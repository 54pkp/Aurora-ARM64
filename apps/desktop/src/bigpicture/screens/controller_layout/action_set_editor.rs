//! Verified private document authoring, not live action-set activation.
use super::*;

#[derive(Clone,Debug,PartialEq,Eq)]
pub(super) enum Operation {
    CopyBase { parent:String },
    AddLayer { parent:String },
    RenameLayer { parent:String, key:String },
    DeleteLayer { parent:String, key:String },
    Ordinary { parent:String, layer:Option<String>, control:client::Control },
}
impl Operation {
    pub(super) fn label(&self)->&'static str{
        match self {
            Self::CopyBase{..}=>t!("Copy"),
            Self::AddLayer{..}=>t!("Add Action Layer"),
            Self::RenameLayer{..}=>t!("Rename Action Layer"),
            Self::DeleteLayer{..}=>t!("Delete Action Layer"),
            Self::Ordinary{..}=>t!("Edit Binding"),
        }
    }
    pub(super) fn stable_id(&self)->String{
        match self{
            Self::CopyBase{parent}=>format!("copy-base:{parent:?}"),
            Self::AddLayer{parent}=>format!("add:{parent:?}"),
            Self::RenameLayer{parent,key}=>format!("rename:{parent:?}:{key:?}"),
            Self::DeleteLayer{parent,key}=>format!("delete:{parent:?}:{key:?}"),
            Self::Ordinary{parent,layer,control}=>format!("binding:{parent:?}:{layer:?}:{}",control.name()),
        }
    }
    pub(super) fn parent_key(&self)->&str {
        match self {Self::CopyBase{parent}|Self::AddLayer{parent}|Self::RenameLayer{parent,..}
            |Self::DeleteLayer{parent,..}|Self::Ordinary{parent,..}=>parent}
    }
    fn layer_key(&self)->Option<&str> {
        match self {Self::RenameLayer{key,..}|Self::DeleteLayer{key,..}=>Some(key),
            Self::Ordinary{layer,..}=>layer.as_deref(),Self::CopyBase{..}|Self::AddLayer{..}=>None}
    }

    // After the signed deletion, prefer the next surviving sibling; for a
    // removed tail choose its previous sibling. Do not retarget a different
    // set, another identical title, or a destructive button at its ordinal.
    // The caller still resolves this focus-only intent against fresh rows.
    pub(super) fn after_saved(&self, prior:&LayoutDocument)->Self {
        let Self::DeleteLayer{parent,key}=self else{return self.clone();};
        let adjacent=prior.editable_action_layers().ok().and_then(|layers|{
            let siblings:Vec<_>=layers.iter().filter(|(_,_,p)|p==parent).collect();
            let at=siblings.iter().position(|(id,_,_)|id==key)?;
            siblings.get(at+1).or_else(||at.checked_sub(1).and_then(|i|siblings.get(i)))
                .map(|(id,_,_)|id.as_str().to_owned())
        });
        adjacent.map_or_else(||Self::AddLayer{parent:parent.clone()},
            |key|Self::RenameLayer{parent:parent.clone(),key})
    }

    // Resolve only enabled, unique rows from the current checked projection.
    // A missing or unreadable binding may navigate to its own layer's Rename
    // or parent Add, but never authorize that different operation.
    pub(super) fn return_target(&self,rows:&[(Operation,String,bool)])->Option<Self> {
        let live=|op:&Self|{
            let mut matches=rows.iter().filter(|(row,_,_)|row==op);
            matches.next().is_some_and(|(_,_,enabled)|*enabled) && matches.next().is_none()
        };
        if live(self){return Some(self.clone());}
        if matches!(self, Self::CopyBase{..}) { return None; }
        let parent=self.parent_key().to_owned();
        if let Some(key)=self.layer_key(){
            let same=Self::RenameLayer{parent:parent.clone(),key:key.to_owned()};
            if live(&same){return Some(same);}
        }
        let parent=Self::AddLayer{parent};
        live(&parent).then_some(parent)
    }
    /// An add receipt is a focus witness, not an action or an ordinal. Do not
    /// use the permissive ordinary-return fallback for a different snapshot.
    pub(super) fn exact_added_row(parent:&str,key:&str,rows:&[(Operation,String,bool)])->Option<Self>{
        let row=Self::RenameLayer{parent:parent.to_owned(),key:key.to_owned()};
        let mut found=rows.iter().filter(|(op,_,_)|op==&row);
        (found.next().is_some_and(|(_,_,enabled)|*enabled) && found.next().is_none()).then_some(row)
    }
    pub(super) fn starts_keyboard(&self)->bool{matches!(self,Self::CopyBase{..}|Self::AddLayer{..}|Self::RenameLayer{..})}
    pub(super) fn rename_key(&self)->Option<&str>{match self{Self::RenameLayer{key,..}=>Some(key),_=>None}}
    pub(super) fn target_label(&self, doc: &LayoutDocument) -> String {
        target_caption(self, ScopeCaptions::read(doc).as_ref())
    }
    pub(super) fn draft(&self,doc:&LayoutDocument)->Option<String>{
        match self {
            Self::CopyBase{parent}=>doc.editable_action_sets().ok()?.iter().any(|(key,_)|key==parent).then(String::new),
            Self::AddLayer{..}=>Some(String::new()),
            Self::RenameLayer{parent,key}=>doc.editable_action_layers().ok()?.into_iter()
                .find(|(id,_,p)|id==key&&p==parent).map(|(_,title,_)|title),
            Self::DeleteLayer{..}=>Some(String::new()),
            Self::Ordinary{parent,layer,control}=>doc.authored_ordinary_binding(parent,layer.as_deref(),*control)
                .ok().map(|out|out.map_or_else(String::new,|out|out.encode())),
        }
    }
    pub(super) fn edit(&self,doc:&mut LayoutDocument,draft:&str)->Result<String,&'static str>{
        match self {
            Self::CopyBase{parent}=>doc.copy_action_set(parent,draft),
            Self::AddLayer{parent}=>doc.add_authored_layer(parent,draft),
            Self::RenameLayer{parent,key}=>{doc.rename_authored_layer(parent,key,draft)?;Ok(key.clone())},
            Self::DeleteLayer{parent,key}=>{doc.remove_authored_layer(parent,key)?;Ok(key.clone())},
            Self::Ordinary{parent,layer,control}=>{
                let output=chosen_output(draft).ok_or("unsupported ordinary choice")?;
                doc.set_authored_ordinary_binding(parent,layer.as_deref(),*control,output.as_ref())?;
                Ok(layer.as_ref().unwrap_or(parent).clone())
            }
        }
    }
    // Persistence is intentionally owned exclusively by `personal_save::Pending`
    // through `ActionSetSummary::guarded_private_*`; no unguarded direct commit
    // helper is exposed here.
}

pub(super) fn edit_can_confirm(ui: &Ui, ready: bool, confirm_after: u64) -> bool {
    ready
        && ui.ctx().cumulative_frame_nr() > confirm_after
        && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard()
}

/// Escape cancels `PrivateActionSetEdit` only on an armed, non-discarded first
/// pass with a fresh (non-repeating) Escape press event.
pub(super) fn escape_cancel_pressed(ui: &Ui, can_confirm: bool) -> bool {
    can_confirm
        && ui.is_enabled()
        && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard()
        && ui.input(|i| {
            i.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        repeat: false,
                        ..
                    }
                )
            })
        })
}
fn inline_caption(value: &str) -> String {
    summary_caption(value).split_whitespace().collect::<Vec<_>>().join(" ")
}

struct ScopeCaptions {
    bases: Vec<(String, String)>,
    layers: Vec<(String, String, String)>,
}

impl ScopeCaptions {
    fn read(doc: &LayoutDocument) -> Option<Self> {
        let bases = unique_scope_captions(&doc.editable_action_sets().ok()?);
        let raw_layers = doc.editable_action_layers().ok()?;
        let mut layers = Vec::with_capacity(raw_layers.len());
        for (parent, _) in &bases {
            let siblings: Vec<_> = raw_layers.iter().filter(|(_, _, p)| p == parent)
                .map(|(key, title, _)| (key.clone(), title.clone())).collect();
            layers.extend(unique_scope_captions(&siblings).into_iter()
                .map(|(key, caption)| (key, caption, parent.clone())));
        }
        Some(Self { bases, layers })
    }

    fn parent(&self, key: &str) -> String {
        self.bases.iter().find(|(id, _)| id == key)
            .map_or_else(|| inline_caption(key), |(_, caption)| caption.clone())
    }

    fn layer(&self, parent: &str, key: &str) -> String {
        self.layers.iter().find(|(id, _, p)| id == key && p == parent)
            .map_or_else(|| inline_caption(key), |(_, caption, _)| caption.clone())
    }
}

pub(super) fn base_set_caption(rows:&[(String,String)], key:&str, title:&str)->String {
    unique_scope_captions(rows).into_iter().find(|(id, _)| id == key)
        .map_or_else(|| visible_scope_name(key, title), |(_, caption)| caption)
}

// The first disambiguation can itself collide with an authored title, or
// two different keys can have the same sanitized display spelling. Resolve
// those final collisions too, within each set of visible siblings. The extra
// number is only a caption, never the edit, selection or return identity.
fn unique_scope_captions(rows: &[(String, String)]) -> Vec<(String, String)> {
    use std::collections::{BTreeMap, BTreeSet};
    let names: Vec<_> = rows.iter().map(|(key, title)| visible_scope_name(key, title)).collect();
    let mut counts = BTreeMap::new();
    for name in &names { *counts.entry(name.as_str()).or_insert(0usize) += 1; }
    let mut labels: Vec<_> = rows.iter().zip(&names).map(|((key, _), name)|
        (key.clone(), named_caption(key, name, counts[name.as_str()] > 1))).collect();
    let mut totals = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (_, label) in &labels {
        *totals.entry(label.clone()).or_insert(0usize) += 1;
        if let Some(number) = label.strip_prefix('#').and_then(|s| s.split_once(" · "))
            .and_then(|(n, _)| n.parse::<usize>().ok())
        {
            used.insert(number);
        }
    }
    let mut collisions: Vec<_> = (0..labels.len())
        .filter(|&i| labels[i].1.is_empty() || totals[&labels[i].1] > 1).collect();
    // Sorting exact keys means a reordered document does not exchange the
    // labels of two otherwise identical-looking targets.
    collisions.sort_by(|&a, &b| labels[a].0.cmp(&labels[b].0));
    let mut number = 1usize;
    for i in collisions {
        while used.contains(&number) { number += 1; }
        labels[i].1 = format!("#{number} · {}", labels[i].1);
        number += 1;
    }
    labels
}


fn visible_scope_name(key: &str, title: &str) -> String {
    let name = inline_caption(title);
    // A verified imported layout can specify a blank title. Its fallback is
    // already visible as a name, so it must participate in collision checks.
    if name.is_empty() { inline_caption(key) } else { name }
}

fn named_caption(key: &str, name: &str, duplicate: bool) -> String {
    if duplicate { format!("[{}] {name}", inline_caption(key)) }
    else { name.to_owned() }
}

// User text cannot introduce another row of scope labels. The line breaks are
// structural; one long name must not crowd the other name out of the row.
fn target_caption(op: &Operation, scope: Option<&ScopeCaptions>) -> String {
    let parent_key = op.parent_key();
    let parent = scope.map_or_else(|| inline_caption(parent_key), |s| s.parent(parent_key));
    let mut value = format!("{}: {parent}", t!("Action Set"));
    if let Some(key) = op.layer_key() {
        let layer = scope.map_or_else(|| inline_caption(key), |s| s.layer(parent_key, key));
        value.push_str(&format!("\n{}: {layer}", t!("Action layer")));
    }
    if let Operation::Ordinary { control, .. } = op {
        value.push('\n');
        value.push_str(control.name());
    }
    value
}

fn target_galley(painter: &egui::Painter, caption: &str, width: f32, size: f32)
    -> std::sync::Arc<egui::Galley>
{
    let mut job = egui::text::LayoutJob::simple(caption.to_owned(), w::font(size),
        egui::Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = None;
    painter.layout_job(job)
}

pub(super) struct AuthorRow {
    pub(super) card: Rect,
    left: f32,
    right: f32,
    galley: std::sync::Arc<egui::Galley>,
}

impl AuthorRow {
    pub(super) fn measure(painter: &egui::Painter, base: Rect, scale: f32, caption: &str) -> Self {
        let controls = cfg_paint::BindingRowControlLayout::compute(base, scale);
        let pad = (cfg_paint::EDITOR_CARD_PAD_CSS * scale).min(base.width().max(0.0) * 0.15);
        let left = base.left() + pad;
        let right = (controls.inline_action_btn.left() - pad).max(left);
        let galley = target_galley(painter, caption, right - left, 14.0 * scale);
        let height = base.height().max(galley.size().y + 8.0 * scale + 1.0);
        let card = Rect::from_min_size(base.min, vec2(base.width(), height));
        Self { card, left, right, galley }
    }

    pub(super) fn paint(&self, painter: &egui::Painter, scale: f32, focused: bool,
        button: &str, state: cfg_paint::ControlVisualState, ink: egui::Color32)
    {
        cfg_paint::paint_inline_action_row(painter, self.card, scale, focused, "", button, state);
        let top = self.card.center().y - self.galley.size().y * 0.5;
        let clip = Rect::from_min_max(pos2(self.left, self.card.top()), pos2(self.right, self.card.bottom()));
        painter.with_clip_rect(clip).galley(pos2(self.left, top), self.galley.clone(), ink);
    }
}

fn paint_scope_note(painter: &egui::Painter, pos: egui::Pos2, width: f32, scale: f32,
    label: &str, ink: egui::Color32) -> f32
{
    let text = target_galley(painter, label, width, 18.0 * scale);
    let bounds = Rect::from_min_size(pos, vec2(width, text.size().y));
    painter.with_clip_rect(bounds).galley(pos, text, ink);
    bounds.bottom() + 10.0 * scale
}

fn paint_target_caption(ui: &Ui, f: &Frame, y: &mut f32, caption: &str) {
    let pos = pos2(f.view.left() + f.pad, *y);
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    *y = paint_scope_note(ui.painter(), pos, width, f.s, caption, f.t.text_dim);
}

pub(super) fn paint_target(ui: &Ui, f: &Frame, y: &mut f32, op: &Operation, doc: &LayoutDocument) {
    paint_target_caption(ui, f, y, &op.target_label(doc));
}

fn base_rename_target_caption(doc: &LayoutDocument, key: &str, label: &str) -> Option<String> {
    let rows = doc.editable_action_sets().ok()?;
    let mut matching = rows.iter().filter(|(id, _)| id == key);
    let (_, title) = matching.next()?;
    if matching.next().is_some() { return None; }
    Some(format!("{label}: {}", base_set_caption(&rows, key, title)))
}

pub(super) fn paint_base_rename_target(ui: &Ui, f: &Frame, y: &mut f32, doc: &LayoutDocument, key: &str) {
    // The caller already validated the exact edit proof. Use its immutable
    // source, not the editable draft, saved selection or any second read.
    if let Some(caption) = base_rename_target_caption(doc, key, t!("Action Set")) {
        paint_target_caption(ui, f, y, &caption);
    }
}

fn chosen_output(value:&str)->Option<Option<client::Output>>{
    if value.is_empty(){return Some(None);}
    let output=client::Output::parse(value)?;
    let allowed=matches!(&output,client::Output::Unassigned)
        || matches!(&output,client::Output::Pad(c) if BUTTON_KEYS.contains(c)||DPAD_KEYS.contains(c));
    (allowed&&output.encode()==value).then_some(Some(output))
}
pub(super) fn choices()->Vec<(String,String)>{
    std::iter::once((String::new(),t!("Default").to_owned()))
        .chain(std::iter::once((client::Output::Unassigned.encode(),t!("Unassigned").to_owned())))
        .chain(BUTTON_KEYS.iter().chain(DPAD_KEYS.iter()).map(|&key|(client::Output::Pad(key).encode(),key.name().to_owned())))
        .collect()
}
pub(super) fn rows(ctx: &ActionSetContext) -> Vec<(Operation, String, bool)> {
    if !matches!(ctx.choice, BindingChoice::Custom(_)) { return vec![]; }
    document_rows(&ctx.document)
}

// Unlike rename rows, copy has one source: the currently selected, exact base.
pub(super) fn copy_allowed(ctx:&ActionSetContext, cfg:&GameControllerConfig, parent:&str)->bool {
    let Some(i)=ctx.selected(cfg) else{return false;};
    let Some(identity)=ctx.identity(i) else{return false;};
    matches!(ctx.choice, BindingChoice::Custom(_))
        && ctx.scope.get("layout_sha256").and_then(|v|v.as_str())==Some(ctx.digest.as_str())
        && ctx.sets[i].name==parent && !ctx.sets[i].is_layer
        && cfg.native_bindings.is_empty() && cfg.native_axes.is_empty() && cfg.rear_program_groups.is_empty()
        && cfg.action_set_history.len()<128
        && !cfg.action_set_history.iter().chain(cfg.action_set_scope.iter()).any(|other|
            other!=&identity && other.get("layout_sha256")==identity.get("layout_sha256"))
}

fn copy_disabled_reason(lang: i18n::Lang) -> &'static str {
    t!("Existing scoped controller bindings or selections cannot be safely carried to a new layout revision.", @lang lang)
}

pub(super) fn copy_row(ctx:&ActionSetContext,cfg:&GameControllerConfig)->Option<(Operation,String,bool)>{
    copy_row_for_language(ctx, cfg, i18n::language())
}

fn copy_row_for_language(ctx: &ActionSetContext, cfg: &GameControllerConfig, lang: i18n::Lang) -> Option<(Operation, String, bool)> {
    if !matches!(ctx.choice,BindingChoice::Custom(_)){return None;}
    let index=ctx.selected(cfg)?;
    let parent=&ctx.sets.get(index)?.name;
    let enabled=copy_allowed(ctx,cfg,parent);
    let mut label=format!("{}: {}", t!("Action Set", @lang lang),ctx.overview_set_label(index)?);
    if !enabled {
        label.push('\n');
        label.push_str(copy_disabled_reason(lang));
    }
    Some((Operation::CopyBase{parent:parent.clone()},label,enabled))
}

fn document_rows(doc: &LayoutDocument) -> Vec<(Operation, String, bool)> {
    let Some(scope) = ScopeCaptions::read(doc) else { return vec![]; };
    let mut rows = Vec::new();
    let choices = choices();
    for (parent, _) in &scope.bases {
        let mut layers = scope.layers.iter().filter(|(_, _, p)| p == parent).peekable();
        let add = Operation::AddLayer { parent: parent.clone() };
        let mut label = target_caption(&add, Some(&scope));
        if layers.peek().is_none() {
            label.push_str(&format!("\n{}: {}", t!("Action layer"), t!("None")));
        }
        rows.push((add, label, true));
        for (key, _, _) in layers {
            let rename = Operation::RenameLayer { parent: parent.clone(), key: key.clone() };
            let label = target_caption(&rename, Some(&scope));
            rows.push((rename, label.clone(), true));
            rows.push((Operation::DeleteLayer { parent: parent.clone(), key: key.clone() }, label, true));
            for control in BUTTON_KEYS {
                let op = Operation::Ordinary { parent: parent.clone(), layer: Some(key.clone()), control };
                let label = target_caption(&op, Some(&scope));
                let value = op.draft(doc);
                let caption = value.as_ref().map_or_else(|| t!("External layout (read-only)"),
                    |value| choices.iter().find(|(v, _)| v == value).map(|(_, l)| l.as_str())
                        .unwrap_or_else(|| t!("Unknown")));
                let enabled = value.as_ref().is_some_and(|v| chosen_output(v).is_some());
                rows.push((op, format!("{label}: {caption}"), enabled));
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn m26a_cross_set_preview_and_return_never_replace_an_opaque_binding() {
        let mut doc=LayoutDocument::parse(r#""controller_mappings" {
            "preset" {"id" "0" "name" "Walk" "group_source_bindings" {"7" "button_diamond active"}}
            "preset" {"id" "1" "name" "Drive"}
            "group" {"id" "7" "inputs" {"button_a" {"activators" {"Vendor_Future" {"bindings" {
                "binding" "opaque first" "binding" "opaque second"
            }}}}}}
        }"#).unwrap();
        let layer=|parent:&str| Operation::AddLayer{parent:parent.into()};
        let walk_key=layer("Walk").edit(&mut doc,"Foot").unwrap();
        let drive_key=layer("Drive").edit(&mut doc,"Wheel").unwrap();
        let binding=|parent:&str,key:&str| Operation::Ordinary{
            parent:parent.into(),layer:Some(key.into()),control:client::Control::A};
        let walk=binding("Walk",&walk_key);
        let drive=binding("Drive",&drive_key);
        let a=client::Output::Pad(client::Control::X).encode();
        let b=client::Output::Pad(client::Control::Y).encode();
        drive.edit(&mut doc,&a).unwrap();
        let before=doc.write();
        let rows=document_rows(&doc);
        assert!(rows.iter().any(|(op,_,ok)|op==&walk && !ok));
        assert!(rows.iter().any(|(op,_,ok)|op==&drive && *ok));
        assert_eq!(drive.return_target(&rows),Some(drive.clone()));
        assert_eq!(walk.return_target(&rows),Some(Operation::RenameLayer{
            parent:"Walk".into(),key:walk_key}));
        assert!(walk.draft(&doc).is_none());
        assert!(walk.edit(&mut doc,&b).is_err());
        assert_eq!(doc.write(),before);
        let mut preview=doc.clone();
        drive.edit(&mut preview,&b).unwrap();
        assert_eq!(drive.draft(&preview),Some(b.clone()));
        drop(preview); // cancel: no persistence call
        assert_eq!(doc.write(),before);
        drive.edit(&mut doc,&b).unwrap();
        assert!(walk.draft(&doc).is_none());
        drive.edit(&mut doc,&a).unwrap();
        // Reversing the one known edit leaves the entire canonical document,
        // including the foreign group's ordered duplicate vendor keys, intact.
        assert_eq!(doc.write(),before);
    }

    #[test]
    fn w52_action_layer_return_never_uses_disabled_or_foreign_same_name_row(){
        let mut doc=LayoutDocument::parse(r#""controller_mappings" {"preset" {"id" "0" "name" "Walk"} "preset" {"id" "1" "name" "Drive"}}"#).unwrap();
        let add=Operation::AddLayer{parent:"Walk".into()};
        let first=add.edit(&mut doc,"Left").unwrap();
        let tail=add.edit(&mut doc,"Right").unwrap();
        let foreign=Operation::AddLayer{parent:"Drive".into()}.edit(&mut doc,"Foreign").unwrap();
        let dead=Operation::DeleteLayer{parent:"Walk".into(),key:tail.clone()};
        let own=Operation::RenameLayer{parent:"Walk".into(),key:first.clone()};
        let foreign=Operation::RenameLayer{parent:"Drive".into(),key:foreign};
        assert_eq!(dead.after_saved(&doc),own);
        let callback=dead.after_saved(&doc);
        assert!(dead.edit(&mut doc,"").is_ok());
        let rows=vec![(foreign.clone(),"Right".into(),true),(own.clone(),"Right".into(),true),(add.clone(),"Add".into(),true)];
        assert_eq!(callback.return_target(&rows),Some(own.clone()));
        let old=Operation::Ordinary{parent:"Walk".into(),layer:Some(first),control:client::Control::A};
        let disabled=vec![(old.clone(),"Same A".into(),false),(foreign.clone(),"Same A".into(),true),(own.clone(),"Same A".into(),true),(add.clone(),"Add".into(),true)];
        assert_eq!(old.return_target(&disabled),Some(own.clone()));
        let ambiguous=vec![(old.clone(),"A".into(),true),(old.clone(),"A".into(),true),(add.clone(),"Add".into(),true)];
        assert_eq!(old.return_target(&ambiguous),Some(add));
        assert_eq!(old.return_target(&[(foreign,"A".into(),true)]),None);
    }

    #[test]
    fn w52_author_ui_choices_and_same_parent_proof(){
        let mut doc=LayoutDocument::parse(r#""controller_mappings" {"preset" {"id" "0" "name" "Walk"} "preset" {"id" "1" "name" "Drive"}}"#).unwrap();
        let key=Operation::AddLayer{parent:"Walk".into()}.edit(&mut doc,"Aux").unwrap();
        let op=Operation::Ordinary{parent:"Walk".into(),layer:Some(key.clone()),control:client::Control::A};
        for (value,_) in choices(){assert!(op.edit(&mut doc.clone(),&value).is_ok());}
        assert!(Operation::DeleteLayer{parent:"Drive".into(),key:key.clone()}.edit(&mut doc.clone(),"").is_err());
        assert!(op.edit(&mut doc.clone(),"key_press A").is_err());
        assert_ne!(op.stable_id(),Operation::Ordinary{parent:"Walk".into(),layer:Some(key),control:client::Control::B}.stable_id());
    }
    #[test]
    fn m24s_base_set_rename_caption_retains_duplicate_keys_and_long_label() {
        let title="\u{64cd}\u{4f5c}\u{96c6} Long mixed label ".repeat(8);
        let rows=vec![("Walk".into(),title.clone()),("Drive".into(),format!(" {title}\n"))];
        assert!(base_set_caption(&rows,"Walk",&title).starts_with("[Walk] "));
        let drive=base_set_caption(&rows,"Drive",&title);
        assert!(drive.starts_with("[Drive] ") && drive.contains("Long mixed label"));
        assert!(!drive.contains('\n'));
        assert_eq!(base_set_caption(&rows,"New",""),"New");
    }
    fn duplicate_title_document() -> LayoutDocument {
        let title = "\u{64cd}\u{4f5c}\u{96c6} Ansicht tr\u{e8}s longue \u{434}\u{43b}\u{438}\u{43d}\u{43d}\u{430}\u{44f} ".repeat(4);
        let title = title.trim();
        // Existing checked documents may already have repeated titles. This
        // fixture does not relax the authoring API's duplicate-title rule.
        LayoutDocument::parse(&format!(r#""controller_mappings" {{
            "aurora_layer_serial" "2"
            "actions" {{ "Walk" {{ "title" "{title}" }} "Drive" {{ "title" "{title}" }} }}
            "action_layers" {{
                "AuroraLayer_1" {{ "title" "{title}" "aurora_parent_set_key" "Walk" "aurora_layer_author_version" "1" }}
                "AuroraLayer_2" {{ "title" "{title}" "aurora_parent_set_key" "Drive" "aurora_layer_author_version" "1" }}
            }}
            "preset" {{ "id" "1" "name" "Walk" }}
            "preset" {{ "id" "2" "name" "Drive" }}
            "preset" {{ "id" "3" "name" "Empty" }}
            "preset" {{ "id" "4" "name" "AuroraLayer_1" }}
            "preset" {{ "id" "5" "name" "AuroraLayer_2" }}
        }}"#)).unwrap()
    }


    #[test]
    fn m42d_action_set_display_collision_includes_blank_title_fallback() {
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "aurora_layer_serial" "2"
            "actions" { "Walk" { "title" "   " } "Drive" { "title" "Walk" } }
            "action_layers" {
                "AuroraLayer_1" { "title" "   " "aurora_parent_set_key" "Walk" "aurora_layer_author_version" "1" }
                "AuroraLayer_2" { "title" "AuroraLayer_1" "aurora_parent_set_key" "Walk" "aurora_layer_author_version" "1" }
            }
            "preset" { "id" "1" "name" "Walk" }
            "preset" { "id" "2" "name" "Drive" }
            "preset" { "id" "3" "name" "AuroraLayer_1" }
            "preset" { "id" "4" "name" "AuroraLayer_2" }
        }"#).unwrap();
        let bases = doc.editable_action_sets().unwrap();
        assert_eq!(base_set_caption(&bases, "Walk", "   "), "[Walk] Walk");
        assert_eq!(base_set_caption(&bases, "Drive", "Walk"), "[Drive] Walk");
        assert_eq!(base_rename_target_caption(&doc, "Walk", "Scope").as_deref(), Some("Scope: [Walk] Walk"));
        assert_eq!(base_rename_target_caption(&doc, "Drive", "Scope").as_deref(), Some("Scope: [Drive] Walk"));
        let scope = ScopeCaptions::read(&doc).unwrap();
        assert_eq!(scope.parent("Walk"), "[Walk] Walk");
        assert_eq!(scope.parent("Drive"), "[Drive] Walk");
        assert_eq!(scope.layer("Walk", "AuroraLayer_1"), "[AuroraLayer_1] AuroraLayer_1");
        assert_eq!(scope.layer("Walk", "AuroraLayer_2"), "[AuroraLayer_2] AuroraLayer_1");
    }

    #[test]
    fn m42d_action_set_last_layer_return_is_focus_only_and_same_parent_after_reorder() {
        let mut doc = duplicate_title_document();
        let removed = Operation::DeleteLayer { parent: "Walk".into(), key: "AuroraLayer_1".into() };
        let own_add = Operation::AddLayer { parent: "Walk".into() };
        let foreign = Operation::RenameLayer { parent: "Drive".into(), key: "AuroraLayer_2".into() };
        let return_op = removed.after_saved(&doc);
        assert_eq!(return_op, own_add);
        removed.edit(&mut doc, "").unwrap();
        let mut rows = document_rows(&doc);
        rows.reverse(); // Row order, current ordinal and repeated display text are not identity.
        let own_index = rows.iter().position(|(op, _, _)| op == &own_add).unwrap();
        assert!(rows.iter().any(|(op, _, enabled)| op == &foreign && *enabled));
        let saved = doc.write();
        assert_eq!(return_op.return_target(&rows), Some(own_add.clone()));
        rows[own_index].2 = false;
        assert_eq!(return_op.return_target(&rows), None);
        rows.remove(own_index);
        assert_eq!(return_op.return_target(&rows), None);
        assert_eq!(doc.write(), saved);
    }
    #[test]
    fn w52_author_scope_follows_keys_after_parent_rename_and_empty_group() {
        let mut doc = duplicate_title_document();
        let walk = Operation::RenameLayer { parent: "Walk".into(), key: "AuroraLayer_1".into() };
        let drive = Operation::RenameLayer { parent: "Drive".into(), key: "AuroraLayer_2".into() };
        let empty = Operation::AddLayer { parent: "Empty".into() };
        let original = document_rows(&doc);
        let label = |rows: &[(Operation, String, bool)], op: &Operation|
            rows.iter().find(|(candidate, _, enabled)| candidate == op && *enabled).unwrap().1.clone();
        assert!(label(&original, &walk).lines().next().unwrap().contains("[Walk]"));
        assert!(label(&original, &drive).lines().next().unwrap().contains("[Drive]"));
        assert_eq!(label(&original, &walk).lines().nth(1), label(&original, &drive).lines().nth(1));
        assert!(label(&original, &empty).contains(t!("None")));
        assert_eq!(empty.return_target(&original), Some(empty.clone()));
        let origin = walk.stable_id();
        doc.rename_action_set("Walk", "Renamed Walk").unwrap();
        let live = document_rows(&doc);
        assert!(label(&live, &walk).contains("Renamed Walk"));
        assert_eq!(walk.return_target(&live), Some(walk.clone()));
        assert_eq!(walk.stable_id(), origin);
        assert_eq!(walk.edit(&mut doc, "Renamed layer").unwrap(), "AuroraLayer_1");
        assert_eq!(drive.parent_key(), "Drive");
        assert!(label(&document_rows(&doc), &drive).contains(t!("Action layer")));
        let foreign = Operation::RenameLayer { parent: "Drive".into(), key: "AuroraLayer_1".into() };
        let add_walk = Operation::AddLayer { parent: "Walk".into() };
        // Same layer key in a new parent is not the original operation.
        let mut changed = vec![(foreign, label(&live, &walk), true), (add_walk.clone(), "Walk".into(), true)];
        assert_eq!(walk.return_target(&changed), Some(add_walk));
        changed.pop();
        assert_eq!(walk.return_target(&changed), None);
    }

    #[test]
    fn w52_author_scope_150_percent_renders_full_scope_off_button() {
        let doc = duplicate_title_document();
        let op = Operation::Ordinary { parent: "Drive".into(), layer: Some("AuroraLayer_2".into()), control: client::Control::A };
        let label = document_rows(&doc).into_iter().find(|(row, _, enabled)| row == &op && *enabled).unwrap().1;
        assert_eq!(label.lines().count(), 3);
        let ctx = egui::Context::default();
        let mut result = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(530.0, 1100.0))),
            ..Default::default() }, |ui| {
            let painter = ui.painter();
            let base = Rect::from_min_size(pos2(12.0, 12.0), vec2(420.0, cfg_paint::EDITOR_CARD_H_CSS * 1.5));
            let row = AuthorRow::measure(painter, base, 1.5, &label);
            assert!(row.card.height() > base.height());
            assert!(!row.galley.elided && row.galley.rows.len() > 3);
            let controls = cfg_paint::BindingRowControlLayout::compute(row.card, 1.5);
            assert!(row.right < controls.inline_action_btn.left());
            assert!(row.card.contains_rect(controls.inline_action_btn));
            assert!(row.galley.size().y + 12.0 <= row.card.height());
            row.paint(painter, 1.5, true, t!("Edit Binding"), cfg_paint::ControlVisualState::Focused, egui::Color32::WHITE);
            let editor_start = pos2(12.0, row.card.bottom()+10.0);
            let caption = op.target_label(&doc);
            let next = paint_scope_note(painter, editor_start, 420.0, 1.5, &caption, egui::Color32::WHITE);
            assert!(next > editor_start.y + 18.0*1.5*4.0, "the original four-line cap would hide part of the scope");
            assert!(painter.clip_rect().contains_rect(row.card));
        });
        crate::test_textures::finish_frame(&ctx, &mut result);
        let text = result.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => Some((text, clipped.clip_rect)),
            _ => None,
        }).unwrap();
        assert!(text.1.contains_rect(text.0.galley.rect.translate(text.0.pos.to_vec2())));
    }

    #[test]
    fn w53_base_rename_keeps_original_scope_caption_visible_as_draft_changes() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            let title = if lang == i18n::Lang::SimplifiedChinese {
                format!("{}原目标", "接近的合成动作集名称".repeat(10))
            } else {
                format!("{}original", "Close synthetic action set name ".repeat(3))
            };
            let peer = if lang == i18n::Lang::SimplifiedChinese { "接近的另一目标" } else { "Close synthetic action set peer" };
            let mut doc = LayoutDocument::parse(r#""controller_mappings" {
                "preset" { "id" "0" "name" "Patrol" }
                "preset" { "id" "1" "name" "PatrolPeer" }
            }"#).unwrap();
            doc.rename_action_set("Patrol", &title).unwrap();
            doc.rename_action_set("PatrolPeer", peer).unwrap();
            let rows = doc.editable_action_sets().unwrap();
            let op = PrivateSetOperation::Rename("Patrol".into());
            assert!(!private_set_title_ok(&rows, &op, peer), "duplicate draft must remain invalid");
            let original = doc.write();
            let label = t!("Action Set", @lang lang);
            let caption = base_rename_target_caption(&doc, "Patrol", label).unwrap();
            assert_eq!(caption, format!("{label}: {title}"));
            assert_eq!(base_rename_target_caption(&doc, "PatrolPeer", label).unwrap(), format!("{label}: {peer}"));
            assert!(base_rename_target_caption(&doc, "retired-key", label).is_none());
            let ambiguous = LayoutDocument::parse(r#""controller_mappings" {
                "preset" { "id" "0" "name" "Patrol" }
                "preset" { "id" "1" "name" "Patrol" }
            }"#).unwrap();
            assert!(base_rename_target_caption(&ambiguous, "Patrol", label).is_none());

            for scale in [1.0, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                for (frame, draft) in [title.as_str(), peer, "New unsaved draft", ""].into_iter().enumerate() {
                    let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(365.0, 1100.0));
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(area), time: Some(1.0 + frame as f64 * 0.1), ..Default::default()
                    }, |ui| {
                        let pos = pos2(12.0, 16.0);
                        let after_original = paint_scope_note(ui.painter(), pos, 320.0, scale, &caption, egui::Color32::WHITE);
                        if !draft.is_empty() {
                            paint_scope_note(ui.painter(), pos2(pos.x, after_original), 320.0, scale, draft, egui::Color32::WHITE);
                        }
                    });
                    textures.finish(&mut out);
                    let original_scope = out.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == caption.as_str() => Some((t, s.clip_rect)),
                        _ => None,
                    }).expect("wrapped immutable original rename target");
                    assert!(!original_scope.0.galley.elided);
                    assert!(original_scope.0.galley.rows.len() > 1);
                    assert!(original_scope.1.expand(1.0).contains_rect(
                        original_scope.0.galley.rect.translate(original_scope.0.pos.to_vec2())));
                    if !draft.is_empty() {
                        let draft = out.shapes.iter().find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.galley.text() == draft => Some(t),
                            _ => None,
                        }).expect("separate volatile draft");
                        assert!(draft.pos.y >= original_scope.1.bottom());
                    }
                    assert_eq!(doc.write(), original);
                }
            }
        }
    }

    #[test]
    fn m29r_private_set_edit_escape_rejects_first_frame_repeat_and_discarded_pass() {
        use egui::{Context, Event, Key, Modifiers, RawInput};

        let ctx = Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let esc = |pressed, repeat| Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
        };

        let mut run = |events: Vec<Event>, ready: bool, same_frame_entry: bool, discard: bool, disabled: bool| {
            let mut passes = Vec::new();
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen),
                focused: true,
                events,
                ..Default::default()
            }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                let confirm_after = if same_frame_entry { frame } else { frame.saturating_sub(1) };
                if discard && ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("synthetic discard");
                }
                if disabled {
                    ui.disable();
                }
                let can = edit_can_confirm(ui, ready, confirm_after);
                let cancelled = escape_cancel_pressed(ui, can);
                passes.push((ui.ctx().current_pass_index(), can, cancelled));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            passes
        };

        // Warmup frame advances cumulative_frame_nr past 0.
        let _ = run(vec![], false, true, false, false);
        // Entry/first frame (confirm_after == frame): fresh Escape must not cancel.
        assert_eq!(run(vec![esc(true, false)], true, true, false, false), vec![(0, false, false)]);
        // egui derives repeat from keys_down: only a release makes the next
        // physical press a fresh edge. Keep the same Context across all frames.
        assert_eq!(run(vec![esc(false, false)], false, false, false, false), vec![(0, false, false)]);
        // Unready frame: fresh Escape must not cancel.
        assert_eq!(run(vec![esc(true, false)], false, false, false, false), vec![(0, false, false)]);
        // Armed frame with held/repeating Escape (repeat: true): must not cancel.
        assert_eq!(run(vec![esc(true, true)], true, false, false, false), vec![(0, true, false)]);
        // Armed frame with Escape release only: must not cancel.
        assert_eq!(run(vec![esc(false, false)], true, false, false, false), vec![(0, true, false)]);
        // Discarded pass 0 and follow-up pass 1: neither pass may cancel.
        let discarded = run(vec![esc(true, false)], true, false, true, false);
        assert!(discarded.len() >= 2 && discarded.iter().all(|&(_, can, cancelled)| !can && !cancelled));
        assert_eq!(run(vec![esc(false, false)], true, false, false, false), vec![(0, true, false)]);
        // Disabled UI with fresh Escape: must not cancel.
        assert_eq!(run(vec![esc(true, false)], true, false, false, true), vec![(0, true, false)]);
        // Re-enabling the surface while Escape is still down cannot cancel it,
        // even if the input adapter marked the subsequent press as non-repeating.
        assert_eq!(run(vec![esc(true, false)], true, false, false, false), vec![(0, true, false)]);
        assert_eq!(run(vec![esc(false, false)], true, false, false, false), vec![(0, true, false)]);
        // Armed, enabled, non-discarded first pass with fresh Escape (repeat: false): cancels.
        assert_eq!(run(vec![esc(true, false)], true, false, false, false), vec![(0, true, true)]);
    }

    #[test]
    fn m29r_copy_row_and_author_row_render_unclipped_across_scales_and_locales() {
        let document = LayoutDocument::parse(r#""controller_mappings" {
            "preset" {"id" "0" "name" "Walk"} "preset" {"id" "1" "name" "Drive"}
        }"#).unwrap();
        let (_, sets) = client::parse_vdf_summary(&document.write());
        let choice = BindingChoice::Custom(
            client::LayoutId::try_from("0123456789abcdef0123456789abcdef".to_owned()).unwrap(),
        );
        let scope = serde_json::json!({"game": 42, "device": {"generation": 2}, "layout_sha256": "fixture"});
        let ctx_data = ActionSetContext {
            document,
            digest: "fixture".into(),
            device: None,
            endpoint: None,
            sets,
            choice,
            revision: 8,
            scope,
            install: None,
            root: PathBuf::from("synthetic-only"),
            preferences: 3,
            actor_login: 4,
            ui_login: 5,
        };
        let mut cfg = GameControllerConfig::default();
        cfg.action_set_scope = ctx_data.identity(1);
        let (_, enabled_caption, is_enabled) = copy_row(&ctx_data, &cfg).unwrap();
        assert!(is_enabled && enabled_caption.contains("Drive"));

        // The newest matching history entry, not the legacy scope, selects
        // the row. The other same-document selection still blocks copying.
        cfg.action_set_history.push(ctx_data.identity(0).unwrap());
        let (walk, _, walk_enabled) = copy_row(&ctx_data, &cfg).unwrap();
        assert_eq!(walk, Operation::CopyBase { parent: "Walk".into() });
        assert!(!walk_enabled);
        cfg.action_set_history.push(ctx_data.identity(1).unwrap());
        assert_eq!(ctx_data.selected(&cfg), Some(1));
        let (op, disabled_caption, is_enabled) = copy_row(&ctx_data, &cfg).unwrap();
        assert!(!is_enabled && op == Operation::CopyBase { parent: "Drive".into() });
        assert!(disabled_caption.contains(copy_disabled_reason(i18n::language())));

        let egui_ctx = egui::Context::default();
        ui::install_fonts(&egui_ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        for scale in [1.0_f32, 1.25, 1.5] {
            for lang in i18n::Lang::ALL {
                // Render the production row, not a reconstructed English caption.
                let (op, caption, enabled) = copy_row_for_language(&ctx_data, &cfg, lang).unwrap();
                assert!(!enabled && op == Operation::CopyBase { parent: "Drive".into() });
                let reason = copy_disabled_reason(lang);
                assert_eq!(caption.lines().last(), Some(reason));
                if lang != i18n::Lang::English {
                    assert_ne!(reason, copy_disabled_reason(i18n::Lang::English));
                }
                let button = i18n::tr_for_language(lang, "Copy");
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 960.0));
                let mut out = egui_ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    ..Default::default()
                }, |ui| {
                    let painter = ui.painter();
                    let base = Rect::from_min_size(
                        pos2(12.0, 12.0),
                        vec2(560.0, cfg_paint::EDITOR_CARD_H_CSS * scale),
                    );
                    let row = AuthorRow::measure(painter, base, scale, &caption);
                    assert!(!row.galley.elided, "elided at scale={scale}, lang={lang:?}");
                    let controls = cfg_paint::BindingRowControlLayout::compute(row.card, scale);
                    assert!(row.right < controls.inline_action_btn.left());
                    assert!(row.card.contains_rect(controls.inline_action_btn));
                    assert!(row.galley.size().y + 8.0 * scale <= row.card.height());
                    row.paint(
                        painter,
                        scale,
                        false,
                        button,
                        cfg_paint::ControlVisualState::Disabled,
                        egui::Color32::LIGHT_GRAY,
                    );
                });
                textures.with_frame(&mut out, |frame, output| {
                    let clipped = output.shapes.iter().find(|clipped| matches!(&clipped.shape,
                        egui::Shape::Text(text) if text.galley.job.text == caption))
                        .expect("painted disabled copy_row caption");
                    let egui::Shape::Text(text) = &clipped.shape else { unreachable!() };
                    assert!(clipped.clip_rect.contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
                    let atlas_id = egui::TextureId::Managed(0);
                    let atlas = frame.image(atlas_id).expect("resident font atlas");
                    assert!(text.galley.rows.iter().flat_map(|row| &row.glyphs).any(|glyph| {
                        let uv = &glyph.uv_rect;
                        (uv.min[1]..uv.max[1]).any(|y| (uv.min[0]..uv.max[0]).any(|x|
                            atlas[(usize::from(x), usize::from(y))].a() != 0))
                    }), "caption glyphs have no uploaded ink: {lang:?}, {scale}");
                    let meshes = egui_ctx.tessellate(vec![clipped.clone()], output.pixels_per_point);
                    assert!(meshes.iter().any(|p| matches!(&p.primitive,
                        egui::epaint::Primitive::Mesh(m) if m.texture_id == atlas_id && !m.indices.is_empty())),
                        "no visible caption mesh: {lang:?}, {scale}");
                });
            }
        }
    }


    // The disambiguating caption itself can collide with a legal name, and
    // imported keys can become equal only after display sanitization.
    #[test]
    fn m44i_author_caption_collision_after_key_prefix_does_not_shadow_target() {
        let text = r#""controller_mappings" {
            "actions" {
                "Walk" {"title" "Shared"}
                "Drive" {"title" "Shared"}
                "Other" {"title" "[Walk] Shared"}
                "Left  Key" {"title" "Space"}
                "Left Key" {"title" "Space"}
            }
            "preset" {"id" "0" "name" "Walk"}
            "preset" {"id" "1" "name" "Drive"}
            "preset" {"id" "2" "name" "Other"}
            "preset" {"id" "3" "name" "Left  Key"}
            "preset" {"id" "4" "name" "Left Key"}
            "aurora_layer_serial" "3"
            "action_layers" {
                "AuroraLayer_1" {"title" "Shared layer" "aurora_parent_set_key" "Drive" "aurora_layer_author_version" "1"}
                "AuroraLayer_2" {"title" "Shared layer" "aurora_parent_set_key" "Drive" "aurora_layer_author_version" "1"}
                "AuroraLayer_3" {"title" "[AuroraLayer_1] Shared layer" "aurora_parent_set_key" "Drive" "aurora_layer_author_version" "1"}
            }
            "preset" {"id" "5" "name" "AuroraLayer_1"}
            "preset" {"id" "6" "name" "AuroraLayer_2"}
            "preset" {"id" "7" "name" "AuroraLayer_3"}
        }"#;
        let doc = LayoutDocument::parse(text).unwrap();
        let rows = doc.editable_action_sets().unwrap();
        let labels: Vec<_> = rows.iter().map(|(key, title)| base_set_caption(&rows, key, title)).collect();
        let distinct = labels.iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(distinct.len(), rows.len(), "every visible management scope must be distinguishable");
        let scope = ScopeCaptions::read(&doc).unwrap();
        for ((key, title), label) in rows.iter().zip(&labels) {
            let op = Operation::AddLayer { parent:key.clone() };
            assert_eq!(scope.parent(key), *label);
            assert!(label.contains(title));
            assert_eq!(base_rename_target_caption(&doc, key, "Scope"),
                Some(format!("Scope: {label}")));
            let author_rows = document_rows(&doc);
            assert_eq!(op.return_target(&author_rows), Some(op.clone()));
            assert_eq!(author_rows.iter().find(|(row, _, _)| row == &op).unwrap().1.lines().next(),
                Some(format!("{}: {label}", t!("Action Set")).as_str()));
        }
        let layer_rows = doc.editable_action_layers().unwrap();
        let layer_labels: Vec<_> = layer_rows.iter().map(|(key, _, parent)| scope.layer(parent, key)).collect();
        assert_eq!(layer_labels.iter().collect::<std::collections::BTreeSet<_>>().len(), layer_rows.len());
        for ((key, _, parent), label) in layer_rows.iter().zip(&layer_labels) {
            let op = Operation::RenameLayer { parent:parent.clone(), key:key.clone() };
            assert!(op.target_label(&doc).ends_with(label));
            assert_eq!(op.return_target(&document_rows(&doc)), Some(op.clone()));
        }
        let mut reversed = rows.clone();
        reversed.reverse();
        for ((key, title), label) in rows.iter().zip(&labels) {
            assert_eq!(base_set_caption(&reversed, key, title), *label, "row order must not change the caption identity");
        }
    }

    #[test]
    fn m44i_copy_and_rename_preview_cancel_preserves_original_and_inherited_bindings() {
        let mut doc = LayoutDocument::parse(r#""controller_mappings" {
            "aurora_legacy_startup_set" "Walk"
            "preset" {"id" "0" "name" "Walk" "aurora_ordinary_bindings" {"A" "pad X"}}
            "preset" {"id" "1" "name" "Drive" "aurora_ordinary_bindings" {"A" "pad Y"}}
        }"#).unwrap();
        let layer = Operation::AddLayer { parent:"Drive".into() }.edit(&mut doc,"Aux").unwrap();
        let rename = Operation::RenameLayer { parent:"Drive".into(), key:layer.clone() };
        let copy = Operation::CopyBase { parent:"Walk".into() };
        let original = doc.write();
        let before = doc.legacy_map_for_set(Some("Drive"), &[layer.as_str()]);
        assert!(before.is_some());
        let original_rows = document_rows(&doc);
        let overlong = "x".repeat(129);
        for invalid in ["", " ", "walk", "#Token", overlong.as_str()] {
            let mut preview = doc.clone();
            assert!(copy.edit(&mut preview, invalid).is_err());
            assert!(rename.edit(&mut preview, invalid).is_err());
            assert_eq!(preview.write(), original, "failed preview is atomic");
        }
        let title = "新しい action set";
        let mut preview = doc.clone();
        let fresh = copy.edit(&mut preview, title).unwrap();
        assert_ne!(fresh, "Walk");
        assert_eq!(preview.legacy_map_for_set(Some(fresh.as_str()), &[]),
            doc.legacy_map_for_set(Some("Walk"), &[]));
        assert_eq!(preview.custom_legacy_startup_set(), Some("Walk"));
        assert_eq!(preview.legacy_map_for_set(Some("Drive"), &[layer.as_str()]), before);
        rename.edit(&mut preview, "Unsaved rename").unwrap();
        assert_eq!(rename.draft(&preview).as_deref(), Some("Unsaved rename"));
        drop(preview);
        assert_eq!(doc.write(), original);
        assert_eq!(rename.draft(&doc).as_deref(), Some("Aux"));
        assert_eq!(copy.draft(&doc).as_deref(), Some(""));
        let reopened = LayoutDocument::parse(&doc.write()).unwrap();
        let new_rows = document_rows(&reopened);
        assert_eq!(new_rows, original_rows);
        assert_eq!(rename.return_target(&new_rows), Some(rename.clone()));
        assert_eq!(reopened.legacy_map_for_set(Some("Drive"), &[layer.as_str()]), before);
        assert_eq!(reopened.custom_legacy_startup_set(), Some("Walk"));
        assert!(reopened.editable_action_sets().unwrap().iter().all(|(key, _)| key != &fresh));
        // A new explicit copy after cancellation still needs a fresh draft.
        let mut reopened = reopened;
        assert!(copy.edit(&mut reopened, "").is_err());
        assert_eq!(reopened.write(), original);
    }


    #[test]
    fn m58e_rename_same_name_layers_cancel_without_retargeting_the_base() {
        let mut original = duplicate_title_document();
        let base = PrivateSetOperation::Rename("Walk".into());
        let walk = Operation::RenameLayer {
            parent: "Walk".into(),
            key: "AuroraLayer_1".into(),
        };
        let drive = Operation::RenameLayer {
            parent: "Drive".into(),
            key: "AuroraLayer_2".into(),
        };
        let peers = original.editable_action_sets().unwrap();
        original.rename_action_set("Drive", "第二个操作集").unwrap();
        let current = original.editable_action_sets().unwrap();
        assert!(private_set_title_ok(&peers, &base, "准备重命名"));
        assert!(!private_set_title_ok(&current, &base, "第二个操作集"));
        assert!(!private_set_title_ok(&current, &PrivateSetOperation::Rename("retired".into()), "准备重命名"));
        let original_caption = base_rename_target_caption(&original, "Walk", "Scope").unwrap();
        assert_ne!(walk.target_label(&original), drive.target_label(&original));
        assert_eq!(walk.draft(&original), drive.draft(&original));
        assert_ne!(walk.stable_id(), drive.stable_id());

        // A candidate is only checked against a copy; Cancel abandons that
        // copy. It cannot change either set's document or take the peer row.
        let before = original.write();
        let mut preview = original.clone();
        preview.rename_action_set("Walk", "准备重命名").unwrap();
        assert_eq!(drive.draft(&preview), drive.draft(&original));
        assert_eq!(
            base_rename_target_caption(&original, "Walk", "Scope").as_deref(),
            Some(original_caption.as_str())
        );
        drop(preview);
        assert_eq!(original.write(), before);

        let mut reordered = document_rows(&original);
        reordered.reverse();
        assert_eq!(exact_private_cancel_row(&walk, &reordered), Some(walk.clone()));
        reordered.retain(|(op, _, _)| op != &walk);
        assert!(reordered.iter().any(|(op, _, enabled)| op == &drive && *enabled));
        assert!(exact_private_cancel_row(&walk, &reordered).is_none());
    }


}
