//! Copy one private base preset; never rewrite its source or assume opaque IDs are portable.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const UNSUPPORTED: &str = "This action set contains a layer, native action or unsupported reference; nothing was copied.";
const GROUPS: &str = "The source contains an ambiguous or missing group; nothing was copied.";

fn fields(obj: &Obj, keys: &[&str]) -> bool {
    let mut seen = BTreeSet::new();
    obj.iter().all(|(key, _)| keys.contains(&key) && seen.insert(key))
}

fn numeric_id(value: &str) -> SetEditResult<u32> {
    value.parse::<u32>().ok().filter(|n| n.to_string() == value).ok_or(GROUPS)
}

// Only source-independent digital commands, not native game actions, timed or
// vendor activators, mode shifts, commands with suffixes, or nested references.
fn plain_group(group: &Obj, source: &str) -> SetEditResult<()> {
    if !Control::ALL.iter().any(|c| c.steam().0 == source)
        || !fields(group, &["id", "mode", "inputs"])
        || set_str(group, "mode")?.is_some_and(|mode| !matches!(mode, "four_buttons" | "dpad" | "switches" | "buttons"))
    { return Err(UNSUPPORTED); }
    let mut controls = BTreeSet::new();
    for (name, value) in set_obj(group, "inputs")?.into_iter().flat_map(Obj::iter) {
        let control = Control::from_steam(source, name).filter(|_| !name.is_empty()).ok_or(UNSUPPORTED)?;
        if !controls.insert(control) { return Err(GROUPS); }
        let input = value.as_obj().ok_or(UNSUPPORTED)?;
        let act = set_obj(input, "activators")?.ok_or(UNSUPPORTED)?;
        let full = set_obj(act, "Full_Press")?.ok_or(UNSUPPORTED)?;
        let binds = set_obj(full, "bindings")?.ok_or(UNSUPPORTED)?;
        let cmd = set_str(binds, "binding")?.ok_or(UNSUPPORTED)?;
        if !fields(input, &["activators"]) || !fields(act, &["Full_Press"])
            || !fields(full, &["bindings"]) || !fields(binds, &["binding"]) || cmd.contains(',')
            || !matches!(Output::parse(cmd), Some(Output::Pad(_) | Output::Unassigned | Output::Key(_)
                | Output::MouseButton(_) | Output::Wheel(_)))
        { return Err(UNSUPPORTED); }
    }
    Ok(())
}

fn contains_key(obj: &Obj, key: &str) -> bool {
    let mentions = |s: &str| s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|t| t.eq_ignore_ascii_case(key));
    obj.iter().any(|(k, v)| mentions(k) || match v { Value::Str(s) => mentions(s), Value::Obj(child) => contains_key(child, key) })
}

impl LayoutDocument {
    /// Duplicate an exact base set in an in-memory document. Every failure
    /// leaves the whole original untouched, including on limits/readback.
    pub fn copy_action_set(&mut self, source: &str, title: &str) -> SetEditResult<String> {
        let rows = self.editable_action_sets()?;
        if !rows.iter().any(|(key, _)| key == source) { return Err("Source action set unavailable."); }
        let m = self.mappings();
        let layers = self.editable_action_layers()?;
        if set_obj(m,"action_layers")?.is_some_and(|defs| defs.iter().any(|(k,_)|
            !layers.iter().any(|(id,_,parent)|id==k && parent!=source)))
        { return Err(UNSUPPORTED); }
        if let Some(def) = set_obj(m,"actions")?.and_then(|o|o.obj(source)) {
            if !fields(def, &["title"]) { return Err(UNSUPPORTED); }
        }
        let src = self.ordinary_target(source, None)?;
        if !fields(src, &["id", "name", "group_source_bindings", ORDINARY_BINDINGS]) { return Err(UNSUPPORTED); }
        let ordinary = set_obj(src, ORDINARY_BINDINGS)?.cloned();
        if let Some(obj) = ordinary.as_ref() {
            for (name, value) in obj.iter() {
                let ctrl = Control::named(name).filter(|c|is_ordinary_control(*c)).ok_or(UNSUPPORTED)?;
                let raw = value.as_str().filter(|s|!s.contains(',')).ok_or(UNSUPPORTED)?;
                if !matches!(self.authored_ordinary_binding(source,None,ctrl)?,Some(ref out) if Some(out)==Output::parse(raw).as_ref()) {
                    return Err(UNSUPPORTED);
                }
            }
        }
        let mut groups = BTreeMap::new();
        let mut max_id = 0;
        for (tag,v) in m.iter() {
            if tag.eq_ignore_ascii_case("group") {
                if tag!="group" {return Err(GROUPS);}
                let group = v.as_obj().ok_or(GROUPS)?;
                let id = numeric_id(set_str(group,"id")?.ok_or(GROUPS)?)?;
                if groups.insert(id,group).is_some() {return Err(GROUPS);}
                max_id=max_id.max(id);
            } else if tag=="preset" {
                let preset=v.as_obj().ok_or(GROUPS)?;
                // Reserve even dangling links of other presets; never let a new group capture one.
                for (id,_) in set_obj(preset,"group_source_bindings")?.into_iter().flat_map(Obj::iter) {
                    max_id=max_id.max(numeric_id(id)?);
                }
            }
        }
        let mut new_groups=Vec::new();
        let mut new_links=Obj::default();
        let mut sources=BTreeSet::new();
        let mut ids=BTreeSet::new();
        for (id, link) in set_obj(src,"group_source_bindings")?.into_iter().flat_map(Obj::iter) {
            let n=numeric_id(id)?;
            let spec=link.as_str().ok_or(GROUPS)?;
            let kind=spec.strip_suffix(" active").ok_or(UNSUPPORTED)?;
            if !ids.insert(n)||!sources.insert(kind){return Err(GROUPS);}
            let group=*groups.get(&n).ok_or(GROUPS)?;
            plain_group(group,kind)?;
            max_id=max_id.checked_add(1).ok_or("No unused group ID remains.")?;
            let fresh=max_id.to_string();
            let mut copied=group.clone();
            edit_text(&mut copied,"id",&fresh);
            new_groups.push(("group".to_owned(),Value::Obj(copied)));
            new_links.0.push((fresh,link.clone()));
        }
        let mut draft=self.clone();
        let key=draft.add_action_set(title)?;
        if contains_key(&self.0,&key){return Err("A pre-existing reference uses the new set key; nothing was copied.");}
        draft.with_set_edit(|m|{
            let at=m.0.iter().position(|(tag,v)|tag=="preset" && v.as_obj().and_then(|p|p.str("name"))==Some(key.as_str()))
                .ok_or("New set did not round trip.")?;
            let Value::Obj(p)=&mut m.0[at].1 else{return Err("New set did not round trip.");};
            *edit_obj(p,"group_source_bindings")?=new_links;
            if let Some(o)=ordinary { *edit_obj(p,ORDINARY_BINDINGS)?=o; }
            // The client summary reads groups in order; definitions must precede the preset that uses them.
            m.0.splice(at..at,new_groups);
            Ok(())
        })?;
        *self=draft;
        Ok(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = r#""controller_mappings" {
        "actions" { "Walk" { "title" "Walking" } }
        "aurora_legacy_startup_set" "Walk"
        "group" { "id" "7" "mode" "four_buttons" "inputs" { "button_a" {
            "activators" { "Full_Press" { "bindings" { "binding" "xinput_button Y" } } }
        } } }
        "group" { "id" "9" "inputs" { "left_bumper" {
            "activators" { "Full_Press" { "bindings" { "binding" "xinput_button X" } } }
        } } }
        "preset" { "id" "0" "name" "Walk" "group_source_bindings" { "7" "button_diamond active" "9" "switch active" }
            "aurora_ordinary_bindings" { "B" "pad A" } }
        "preset" { "id" "1" "name" "Drive" "group_source_bindings" { "7" "button_diamond active" "50" "dpad active" } }
        "vendor" { "source_set" "Walk" "keep" "A" "keep" "B" }
    }"#;
    fn groups(doc: &LayoutDocument) -> Vec<&Obj> {
        doc.mappings().iter().filter(|(k,_)| *k=="group").map(|(_,v)|v.as_obj().unwrap()).collect()
    }
    #[test]
    fn m24z_copy_remaps_two_groups_preserves_shared_source_and_round_trips() {
        let before=LayoutDocument::parse(SOURCE).unwrap();
        let mut doc=before.clone();
        let key=doc.copy_action_set("Walk","New Walk").unwrap();
        assert_ne!(key,"Walk"); assert_ne!(key,"New Walk");
        let mut doc=LayoutDocument::parse(&doc.write()).unwrap();
        let src=before.ordinary_target("Walk",None).unwrap();
        let new=doc.ordinary_target(&key,None).unwrap();
        assert_ne!(src.str("id"),new.str("id"));
        assert_eq!(new.str("id"),Some("2"));
        assert_eq!(doc.editable_action_sets().unwrap().last(),Some(&(key.clone(),"New Walk".to_owned())));
        assert_eq!(new.obj(ORDINARY_BINDINGS),src.obj(ORDINARY_BINDINGS));
        let links=new.obj("group_source_bindings").unwrap();
        assert_eq!(links.str("51"),Some("button_diamond active")); assert_eq!(links.str("52"),Some("switch active"));
        let old=groups(&before); let actual=groups(&doc);
        assert_eq!(actual.len(),4); assert_eq!(&actual[..2],&old[..]);
        let prefix=doc.mappings().iter().take_while(|(tag,v)|*tag!="preset" || v.as_obj().and_then(|p|p.str("name"))!=Some(key.as_str()));
        assert_eq!(prefix.filter(|(tag,_)|*tag=="group").count(),4);
        for (i,fresh) in ["51","52"].iter().enumerate(){
            let mut expected=old[i].clone();edit_text(&mut expected,"id",fresh);
            assert_eq!(actual[i+2],&expected);
        }
        assert_eq!(before.ordinary_target("Drive",None),doc.ordinary_target("Drive",None));
        assert_eq!(src,doc.ordinary_target("Walk",None).unwrap());
        assert_eq!(before.mappings().obj("vendor"),doc.mappings().obj("vendor"));
        assert_eq!(doc.custom_legacy_startup_set(),Some("Walk"));
        assert_eq!(before.legacy_map(),doc.legacy_map());
        let expected=before.legacy_map_for_set(Some("Walk"),&[]).unwrap();
        assert_eq!(doc.legacy_map_for_set(Some(&key),&[]),Some(expected.clone()));
        doc.set_authored_ordinary_binding(&key,None,Control::A,Some(&Output::Pad(Control::B))).unwrap();
        let after=LayoutDocument::parse(&doc.write()).unwrap();
        assert_eq!(after.legacy_map_for_set(Some("Walk"),&[]),Some(expected.clone()));
        assert_ne!(after.legacy_map_for_set(Some(&key),&[]),Some(expected));
    }
    #[test]
    fn m24z_copy_unsupported_or_stale_references_leave_original_bytes_unchanged(){
        for input in [
            SOURCE.replace("Full_Press","Long_Press"),
            SOURCE.replace("xinput_button Y","game_action Walk Jump"),
            SOURCE.replace("xinput_button Y","xinput_button Y, set Walk"),
            SOURCE.replace("\"id\" \"9\" \"inputs\"","\"id\" \"7\" \"inputs\""),
            SOURCE.replace("\"9\" \"switch active\"","\"19\" \"switch active\""),
            SOURCE.replace("\"9\" \"switch active\"","\"9\" \"button_diamond active\""),
            SOURCE.replace("\"title\" \"Walking\"","\"title\" \"Walking\" \"Button\" { \"Jump\" \"#Jump\" }"),
            SOURCE.replace("\"aurora_legacy_startup_set\" \"Walk\"","\"action_layers\" { \"Unowned\" { \"title\" \"L\" } }"),
            SOURCE.replace("\"aurora_ordinary_bindings\"","\"vendor_set_ref\" \"Drive\" \"aurora_ordinary_bindings\""),
            SOURCE.replace("\"source_set\" \"Walk\"","\"source_set\" \"AuroraSet_1\""),
        ]{
            let mut doc=LayoutDocument::parse(&input).unwrap();let old=doc.write();
            assert!(doc.copy_action_set("Walk","Copy").is_err());assert_eq!(doc.write(),old);
        }
        let mut doc=LayoutDocument::parse(SOURCE).unwrap();
        let old=doc.write();
        for (source,title) in [("Walk","Walking"),("walk","New"),("Drive"," "),("Missing","New")]{
            assert!(doc.copy_action_set(source,title).is_err());assert_eq!(doc.write(),old);
        }
    }
}
