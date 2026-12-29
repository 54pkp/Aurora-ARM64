//! Title-only receipt: keep ordinary native bindings isolated by exact old/new scope.
use super::*;

impl ActionSetSummary {
    /// Returns a copy of the bank, retaining all original entries. The
    /// prospective bank may be written only after the caller has independently
    /// read back the new private document and the same device/copy/login.
    pub fn title_rename_native_groups(
        app: AppId, key: &str, title: &str, old: &LayoutDocument, new: &LayoutDocument,
        old_base: &serde_json::Value, new_base: &serde_json::Value,
        groups: &[NativeBindingGroup],
    ) -> Result<Vec<NativeBindingGroup>, &'static str> {
        if !NativeBindingGroup::validate(app, groups) { return Err("invalid native binding bank"); }
        let old_digest = layout_sha256(old);
        let new_digest = layout_sha256(new);
        let mut expected = old.clone();
        if let Some((_,_,parent))=old.editable_action_layers()?.into_iter().find(|(id,_,_)|id==key){
            expected.rename_authored_layer(&parent,key,title)?;
        }else{expected.rename_action_set(key,title)?;}
        if &expected != new || old_base.get("layout_sha256").and_then(|v| v.as_str()) != Some(old_digest.as_str())
            || new_base.get("layout_sha256").and_then(|v| v.as_str()) != Some(new_digest.as_str())
        { return Err("not a title-only edit"); }
        if old == new { return Ok(groups.to_vec()); }
        let mut prospective = old_base.clone();
        prospective["layout_sha256"] = new_digest.clone().into();
        if &prospective != new_base { return Err("native binding identity changed"); }
        let private = old_base.get("choice").and_then(|v| serde_json::from_value::<BindingChoice>(v.clone()).ok())
            .is_some_and(|c| matches!(c, BindingChoice::Custom(_)));
        if !private || old_base.get("game").and_then(|v| v.as_u64()) != Some(u64::from(app)) {
            return Err("not the selected private layout");
        }
        let (_, old_sets) = summarize_layout_document(old);
        let (_, new_sets) = summarize_layout_document(new);
        if old_sets.len() != new_sets.len() || old_sets.iter().zip(&new_sets)
            .any(|(a,b)| a.name != b.name || a.is_layer != b.is_layer || a.bindings != b.bindings)
        { return Err("action-set source changed"); }
        let valid_base = |s: &serde_json::Value| scoped_native_v2(app, s)
            && s.get("set").is_none() && s.get("index").is_none()
            && s.get("device").is_some_and(|d| d.get("gyro_source").is_none());
        if !valid_base(old_base) || !valid_base(new_base) {
            // Renaming an unmapped document is still allowed. An existing
            // ordinary bank without an exact current V2 endpoint must not be
            // silently hidden or copied to a guessed device.
            let related = groups.iter().any(|g| g.has_ordinary_bindings()
                && ["account", "game", "choice", "layout_sha256"].iter()
                    .all(|k| g.scope.get(*k) == old_base.get(*k)));
            return if related { Err("native binding endpoint not verified") } else { Ok(groups.to_vec()) };
        }
        let mut scopes = vec![(old_base.clone(), new_base.clone())];
        for (index, set) in old_sets.iter().enumerate() {
            if set.is_layer || set.name.is_empty()
                || old_sets.iter().filter(|s| s.name == set.name).count() != 1
            { continue; }
            let mut prior = old_base.clone();
            prior["set"] = set.name.clone().into();
            prior["index"] = serde_json::json!(index);
            let mut later = new_base.clone();
            later["set"] = set.name.clone().into();
            later["index"] = serde_json::json!(index);
            scopes.push((prior, later));
        }
        let mut next = groups.to_vec();
        for (prior, later) in scopes {
            let Some(source) = groups.iter().find(|g| g.scope == prior && g.has_ordinary_bindings()) else { continue; };
            if groups.iter().any(|g| g.scope == later) { return Err("destination native binding already exists"); }
            // Menus, axis calibration, rear programs and activation receipts
            // have independent owners. They are not carried by a title edit.
            next.push(NativeBindingGroup { scope: later, entries: source.entries.clone(), commands: source.commands.clone(), menus: NativeMenus::new() });
        }
        if !NativeBindingGroup::validate(app, &next) { return Err("native binding bank exceeds limit"); }
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_title_only_handoff_retains_ordinary_entries_and_rejects_foreign_or_conflicting_scope() {
        let mut old = LayoutDocument::parse(r#""controller_mappings" { "preset" { "id" "0" "name" "Default" } }"#).unwrap();
        let key = old.add_action_set("Vehicle").unwrap();
        let mut new = old.clone();
        new.rename_action_set(&key, "Drive").unwrap();
        let app = 42;
        let owner = 76561197960265728_u64 + 7;
        let choice = BindingChoice::Custom(LayoutId("12345678901234567890123456789012".into()));
        let device = serde_json::json!({"backend":"SDL3","id":"fake","generation":1,
            "epoch":"fixture","vendor":1,"product":2});
        let a = scoped_native_base(owner, 3, app, &choice, &layout_sha256(&old), Path::new("fixture-install"), &device).unwrap();
        let b = scoped_native_base(owner, 3, app, &choice, &layout_sha256(&new), Path::new("fixture-install"), &device).unwrap();
        let mut scoped = a.clone();
        scoped["set"] = key.clone().into();
        scoped["index"] = serde_json::json!(1);
        let mut expected = b.clone();
        expected["set"] = key.clone().into();
        expected["index"] = serde_json::json!(1);
        let source = NativeSource::ROWS[0];
        let target = NativeTarget::CHOICES[0];
        let program = NativeCommandProgram { commands: vec![NativeCommand { id: 1, target: NativeTarget::B,
            activator: NativeActivator::LongPress { hold_ms: 300 }, subcommands: vec![NativeTarget::Y] }] };
        let original = NativeBindingGroup { scope: scoped, entries: BTreeMap::from([(source,target)]),
            commands: BTreeMap::from([(NativeSource::RtSoft, program)]), menus: NativeMenus::new() };
        let mut foreign = original.clone();
        foreign.scope["device"]["generation"] = serde_json::json!(2);
        let groups = vec![original.clone(), foreign.clone()];
        let next = ActionSetSummary::title_rename_native_groups(app, &key, "Drive", &old, &new, &a, &b, &groups).unwrap();
        assert_eq!(&next[..2], &groups);
        assert_eq!(next[2].scope, expected);
        assert_eq!(next[2].entries, original.entries);
        assert_eq!(next[2].commands, original.commands);
        assert!(next[2].menus.is_empty());
        let mut only_commands = original.clone();
        only_commands.entries.clear();
        let command_only = ActionSetSummary::title_rename_native_groups(app, &key, "Drive", &old, &new,
            &a, &b, &[only_commands.clone()]).unwrap();
        assert!(command_only[1].entries.is_empty());
        assert_eq!(command_only[1].commands, only_commands.commands);
        assert_eq!(command_only[1].scope, expected);
        let mut no_endpoint=a.clone();
        no_endpoint.as_object_mut().unwrap().remove("device");
        let mut later_no_endpoint=no_endpoint.clone();
        later_no_endpoint["layout_sha256"]=layout_sha256(&new).into();
        assert!(ActionSetSummary::title_rename_native_groups(app,&key,"Drive",&old,&new,&no_endpoint,&later_no_endpoint,&groups).is_err());
        let mut conflict = groups.clone();
        conflict.push(next[2].clone());
        assert!(ActionSetSummary::title_rename_native_groups(app,&key,"Drive",&old,&new,&a,&b,&conflict).is_err());
        for field in ["owner","login_epoch","game","choice","copy_sha256","device"] {
            let mut changed = b.clone();
            changed[field] = serde_json::Value::Null;
            assert!(ActionSetSummary::title_rename_native_groups(app,&key,"Drive",&old,&new,&a,&changed,&groups).is_err());
        }
        let mut unrelated = new.clone();
        unrelated.add_action_set("Other").unwrap();
        let mut unrelated_scope = b.clone();
        unrelated_scope["layout_sha256"] = layout_sha256(&unrelated).into();
        assert!(ActionSetSummary::title_rename_native_groups(app,&key,"Drive",&old,&unrelated,&a,&unrelated_scope,&groups).is_err());
    }
}
