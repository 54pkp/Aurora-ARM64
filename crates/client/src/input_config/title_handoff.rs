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
        // The runtime can still route an old-format bank on this SDL device.
        // A title edit changes the digest; leaving that bank behind loses its
        // mapping. A matching legacy device can only block the edit, not
        // authorize projecting old bindings into the V2 endpoint.
        if groups.iter().any(|g| g.has_ordinary_bindings()
            && g.scope.get("scope_version").is_none()
            && ["account", "game", "choice", "layout_sha256"].iter()
                .all(|k| g.scope.get(*k) == old_base.get(*k))
            && g.scope.get("device").is_some_and(|device|
                same_native_device(&old_base["device"], device)))
        {
            return Err("legacy native binding must be preserved");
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

    /// Carry only ordinary mappings from demonstrably surviving scopes. A
    /// native identity contains the document fingerprint and the *old* set
    /// ordinal; neither a display title nor another device proves membership.
    pub fn layer_membership_native_groups(
        app: AppId, parent: &str, changed_key: &str, added_title: Option<&str>,
        old: &LayoutDocument, new: &LayoutDocument,
        old_base: &serde_json::Value, new_base: &serde_json::Value, groups: &[NativeBindingGroup],
    ) -> Result<Vec<NativeBindingGroup>, &'static str> {
        let mut expected = old.clone();
        if let Some(title) = added_title {
            if expected.add_authored_layer(parent, title)? != changed_key { return Err("new layer key changed"); }
        } else { expected.remove_authored_layer(parent, changed_key)?; }
        let digest = layout_sha256(new);
        let mut expected_base = old_base.clone();
        expected_base["layout_sha256"] = digest.into();
        if expected != *new || old == new || !NativeBindingGroup::validate(app, groups)
            || old_base["layout_sha256"].as_str() != Some(layout_sha256(old).as_str())
            || expected_base != *new_base || old_base["game"].as_u64() != Some(u64::from(app))
            || !serde_json::from_value::<BindingChoice>(old_base["choice"].clone())
                .is_ok_and(|c| matches!(c, BindingChoice::Custom(_))) {
            return Err("private layer edit not proven");
        }
        let related = |s: &serde_json::Value| ["account", "game", "choice", "layout_sha256"]
            .iter().all(|k| s.get(*k) == old_base.get(*k));
        if !scoped_native_v2(app, old_base) || !scoped_native_v2(app, new_base)
            || old_base.get("set").is_some() || old_base.get("index").is_some()
            || old_base["device"].get("gyro_source").is_some() {
            return if groups.iter().any(|g| g.has_ordinary_bindings() && related(&g.scope)) {
                Err("native binding endpoint not verified")
            } else { Ok(groups.to_vec()) };
        }
        let (_, before) = summarize_layout_document(old);
        let (_, after) = summarize_layout_document(new);
        let mut next = groups.to_vec();
        for g in groups.iter().filter(|g| g.has_ordinary_bindings() && related(&g.scope)) {
            let mut base = g.scope.clone();
            let fields = base.as_object_mut().ok_or("invalid binding scope")?;
            let key = fields.remove("set");
            let index = fields.remove("index");
            if base != *old_base {
                // Another independently qualified endpoint/copy is not ours.
                // A legacy or incomplete bank cannot safely be identified as foreign.
                if !scoped_native_v2(app, &g.scope) { return Err("unproven native binding owner"); }
                continue;
            }
            let mut target = new_base.clone();
            match (key, index) {
                (None, None) => {}
                (Some(k), Some(i)) => {
                    let name = k.as_str().ok_or("invalid binding key")?;
                    let old_index = i.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or("invalid binding index")?;
                    let set = before.get(old_index).filter(|set| !set.is_layer && !name.is_empty() && set.name == name)
                        .ok_or("source binding set not proven")?;
                    if before.iter().filter(|s| s.name == name).count() != 1 { return Err("ambiguous source binding"); }
                    let mut rows = after.iter().enumerate().filter(|(_, s)| s.name == name);
                    let (j, found) = rows.next().ok_or("binding set no longer exists")?;
                    if rows.next().is_some() || found.is_layer || found.bindings != set.bindings
                        || !native_commands::unique_program_preset_at(old,name,old_index)
                        || !native_commands::unique_program_preset_at(new,name,j) {
                        return Err("set membership or bindings changed");
                    }
                    target["set"] = k;
                    target["index"] = serde_json::json!(j);
                }
                _ => return Err("incomplete binding scope"),
            }
            if let Some(dest) = next.iter().find(|other| other.scope == target) {
                // A remove can restore the precise digest preceding the add.
                // Independently prove the complete ordinary projection; never
                // reuse a destination just because its name/digest is familiar.
                if dest.entries == g.entries && dest.commands == g.commands && dest.menus.is_empty() { continue; }
                return Err("destination binding conflicts with the current bank");
            }
            next.push(NativeBindingGroup { scope: target, entries: g.entries.clone(),
                commands: g.commands.clone(), menus: NativeMenus::new() });
        }
        if !NativeBindingGroup::validate(app, &next) { return Err("native bank limit exceeded"); }
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn m45s_private_aux_roundtrip_preserves_ordinary_program_not_foreign_scopes() {
        let mut old = LayoutDocument::automatic();
        let walk = old.add_action_set("Walk").unwrap();
        let other = old.add_action_set("Other").unwrap();
        let (app,owner) = (42,76561197960265735_u64);
        let choice = BindingChoice::Custom(LayoutId::try_from("12345678901234567890123456789012".to_owned()).unwrap());
        let device = serde_json::json!({"backend":"SDL3","id":"synthetic","generation":1,"epoch":"fixture","vendor":1,"product":2});
        let base = |d:&LayoutDocument| scoped_native_base(owner,3,app,&choice,&layout_sha256(d),Path::new("fixture-A"),&device).unwrap();
        let identity = |d:&LayoutDocument,name:&str| {
            let (_,sets) = summarize_layout_document(d);
            let mut s=base(d); s["set"]=name.into(); s["index"]=sets.iter().position(|set| !set.is_layer && set.name == name).unwrap().into(); s
        };
        let command = NativeCommandProgram { commands: vec![NativeCommand { id:1,target:NativeTarget::B,
            activator:NativeActivator::LongPress{hold_ms:300},subcommands:vec![NativeTarget::Y] }] };
        let walk_bank = NativeBindingGroup { scope:identity(&old,&walk),entries:BTreeMap::new(),
            commands:BTreeMap::from([(NativeSource::RtSoft,command.clone())]),menus:NativeMenus::new() };
        let independent = NativeBindingGroup { scope:identity(&old,&other),entries:BTreeMap::from([(NativeSource::LtSoft,NativeTarget::X)]),
            commands:BTreeMap::new(),menus:NativeMenus::new() };
        let mut foreign=walk_bank.clone(); foreign.scope["device"]["generation"]=2.into();
        let mut replica=walk_bank.clone(); replica.scope["copy_sha256"]="5".repeat(64).into();
        let initial=vec![walk_bank.clone(),independent.clone(),foreign.clone(),replica.clone()];
        let mut with_aux=old.clone(); let aux=with_aux.add_authored_layer(&walk,"Aux").unwrap();
        let carry=|a:&LayoutDocument,b:&LayoutDocument,k:Option<&str>,v:&[NativeBindingGroup]| {
            ActionSetSummary::layer_membership_native_groups(app,&walk,&aux,k,a,b,&base(a),&base(b),v)
        };
        let staged=carry(&old,&with_aux,Some("Aux"),&initial).unwrap();
        let added=LayoutDocument::parse(&with_aux.write()).unwrap();
        assert_eq!(staged.iter().find(|g| g.scope==identity(&added,&walk)).unwrap().commands,walk_bank.commands);
        let mut next=added.clone(); next.remove_authored_layer(&walk,&aux).unwrap();
        let final_doc=LayoutDocument::parse(&next.write()).unwrap();
        let rebound=carry(&added,&final_doc,None,&staged).unwrap();
        let wire = serde_json::to_vec(&serde_json::json!({"native_bindings":&rebound})).unwrap();
        let bank = NativeBindingGroup::from_entry(app,&serde_json::from_slice(&wire).unwrap()).unwrap();
        let exact=bank.iter().find(|g|g.scope==identity(&final_doc,&walk)).unwrap();
        assert_eq!(exact.commands.get(&NativeSource::RtSoft),Some(&command));
        assert!(exact.menus.is_empty());
        assert_eq!(rebound.iter().find(|g|g.scope==identity(&final_doc,&other)).unwrap().entries,independent.entries);
        assert_eq!(&rebound[..initial.len()],&initial);
        assert_eq!(rebound.iter().filter(|g|g.scope["device"]["generation"]==2 || g.scope["copy_sha256"]=="5".repeat(64)).count(),2);
        assert!(carry(&added,&final_doc,None,&[]).unwrap().is_empty());
        let mut conflict=staged.clone();
        let target=identity(&final_doc,&walk);
        if let Some(g)=conflict.iter_mut().find(|g|g.scope==target){g.commands.clear();g.entries.insert(NativeSource::RtSoft,NativeTarget::X);}
        else {let mut g=walk_bank.clone();g.scope=target;g.commands.clear();g.entries.insert(NativeSource::RtSoft,NativeTarget::X);conflict.push(g);}
        assert!(carry(&added,&final_doc,None,&conflict).is_err());
        let mut unknown=staged.iter().find(|g|g.scope==identity(&added,&walk)).unwrap().clone();unknown.scope["set"]="missing".into();
        assert!(carry(&added,&final_doc,None,&[unknown]).is_err());
        let mut no_endpoint=base(&added); no_endpoint.as_object_mut().unwrap().remove("device");
        let mut new_endpoint=no_endpoint.clone();new_endpoint["layout_sha256"]=layout_sha256(&final_doc).into();
        assert!(ActionSetSummary::layer_membership_native_groups(app,&walk,&aux,None,&added,&final_doc,&no_endpoint,&new_endpoint,&staged).is_err());
        let mut named=added.write();
        let end=named.rfind('}').unwrap();
        named.insert_str(end,&format!(r#" "vendor" {{ "binding" "hold_action_set_layer {aux}" }} "#));
        let mut referenced=LayoutDocument::parse(&named).unwrap();
        let unchanged=referenced.write();
        assert!(referenced.remove_authored_layer(&walk,&aux).is_err());
        assert_eq!(referenced.write(),unchanged);
        let mut with_menu=walk_bank.clone();
        with_menu.menus.insert(NativeMenuPage::Radial, NativeMenuBinding { source:None,
            targets:vec![NativeTarget::A,NativeTarget::B,NativeTarget::X,NativeTarget::Y] });
        let menu_bank=carry(&old,&with_aux,Some("Aux"),&[with_menu.clone()]).unwrap();
        assert_eq!(menu_bank[0].menus,with_menu.menus);
        assert!(menu_bank[1].menus.is_empty());
        let mut unrelated=final_doc.clone();unrelated.add_action_set("Extra").unwrap();
        assert!(carry(&added,&unrelated,None,&staged).is_err());
    }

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

    #[test]
    fn m48x_title_handoff_keeps_current_legacy_bank_without_admitting_old_game() {
        let mut old = LayoutDocument::automatic();
        let walk = old.add_action_set("Walk").unwrap();
        let mut edited = old.clone();
        edited.rename_action_set(&walk, "Run").unwrap();
        let owner = 76561197960265735_u64;
        let choice = BindingChoice::Custom(
            LayoutId::try_from("12345678901234567890123456789012".to_owned()).unwrap(),
        );
        let device = serde_json::json!({"backend":"SDL3","id":"fixture-sdl-device",
            "generation":1,"epoch":"offline-fixture","vendor":1,"product":2});
        let base = |game, doc: &LayoutDocument| scoped_native_base(
            owner, 3, game, &choice, &layout_sha256(doc), Path::new("fixture-copy"), &device,
        ).unwrap();
        let old_a = base(42, &old);
        let new_a = base(42, &edited);
        let legacy_device = serde_json::json!({"backend":"SDL3","id":"fixture-sdl-device",
            "slot":0,"vendor":1,"product":2,"transport":"Unknown"});
        let same_device = |scope: &serde_json::Value| serde_json::json!({
            "account": scope["account"], "game": scope["game"], "choice": scope["choice"],
            "layout_sha256": scope["layout_sha256"], "device": legacy_device,
        });
        let entry = |scope| NativeBindingGroup {
            scope, entries: BTreeMap::from([(NativeSource::LtSoft, NativeTarget::X)]),
            commands: BTreeMap::new(), menus: NativeMenus::new(),
        };
        let current = entry(same_device(&old_a));
        let mut active_set = current.clone();
        active_set.scope["set"] = walk.clone().into();
        let (_, sets) = summarize_layout_document(&old);
        let index = sets.iter().position(|set| set.name == walk).unwrap();
        active_set.scope["index"] = index.into();
        assert!(NativeBindingGroup::validate(42, &[current.clone(), active_set.clone()]));
        for admitted in [current, active_set] {
            assert_eq!(ActionSetSummary::title_rename_native_groups(
                42, &walk, "Run", &old, &edited, &old_a, &new_a, &[admitted.clone()],
            ).unwrap_err(), "legacy native binding must be preserved");
            assert_eq!(ActionSetSummary::title_rename_native_groups(
                42, &walk, "Walk", &old, &old, &old_a, &old_a, &[admitted.clone()],
            ).unwrap(), vec![admitted]);
        }

        let mut foreign = entry(same_device(&old_a));
        foreign.scope["device"]["id"] = "another-sdl-device".into();
        let current_v2 = entry(old_a.clone());
        let bank = vec![foreign, current_v2.clone()];
        let next = ActionSetSummary::title_rename_native_groups(
            42, &walk, "Run", &old, &edited, &old_a, &new_a, &bank,
        ).unwrap();
        assert_eq!(&next[..bank.len()], &bank);
        assert_eq!(next[2], entry(new_a));

        let old_b = base(43, &old);
        let new_b = base(43, &edited);
        let delayed_a = entry(same_device(&old_a));
        assert!(ActionSetSummary::title_rename_native_groups(
            43, &walk, "Run", &old, &edited, &old_b, &new_b, &[delayed_a],
        ).is_err());
        assert_eq!(ActionSetSummary::title_rename_native_groups(
            43, &walk, "Run", &old, &edited, &old_b, &new_b, &[],
        ).unwrap(), vec![]);
    }

    #[test]
    fn m54w_relaunch_receipts_require_current_epoch_copy_and_manual_menu_owner() {
        let app = 42;
        let owner = 76561197960265735_u64;
        let choice = BindingChoice::Custom(LayoutId::try_from("12345678901234567890123456789012".to_owned()).unwrap());
        let mut old = LayoutDocument::automatic();
        let walk = old.add_action_set("Walk").unwrap();
        let mut renamed = old.clone();
        renamed.rename_action_set(&walk, "Run").unwrap();
        let device = serde_json::json!({"backend":"SDL3","id":"fixture-sdl","generation":5,
            "epoch":"current-pad","vendor":1,"product":2});
        let scope = |game, epoch, copy: &str, doc: &LayoutDocument, dev: &serde_json::Value| {
            let mut base = scoped_native_base(owner, epoch, game, &choice, &layout_sha256(doc), Path::new(copy), dev).unwrap();
            let (_, sets) = summarize_layout_document(doc);
            base["set"] = walk.clone().into();
            base["index"] = sets.iter().position(|set| set.name == walk).unwrap().into();
            base
        };
        let base = |game, doc:&LayoutDocument| scoped_native_base(owner, 7, game, &choice, &layout_sha256(doc),
            Path::new("current-copy"), &device).unwrap();
        let current = NativeBindingGroup {
            scope: scope(app, 7, "current-copy", &old, &device),
            entries: BTreeMap::from([(NativeSource::LtSoft, NativeTarget::Unbound)]),
            commands: BTreeMap::from([(NativeSource::RtSoft, NativeCommandProgram {
                commands: vec![NativeCommand { id:1, target:NativeTarget::B,
                    activator:NativeActivator::LongPress { hold_ms:300 }, subcommands:vec![NativeTarget::Y] }]
            })]),
            menus: BTreeMap::from([(NativeMenuPage::Radial, NativeMenuBinding {
                source:Some(NativeSource::LeftStickClick),
                targets:vec![NativeTarget::A,NativeTarget::B,NativeTarget::X,NativeTarget::Y]
            })]),
        };
        let retired = |identity| {
            let mut row = current.clone();
            row.scope = identity;
            row.entries.insert(NativeSource::LtSoft, NativeTarget::A);
            row.commands.get_mut(&NativeSource::RtSoft).unwrap().commands[0].target = NativeTarget::X;
            row
        };
        let mut old_device = device.clone();
        old_device["generation"] = 4.into();
        old_device["epoch"] = "retired-pad".into();
        let old_login = retired(scope(app, 6, "current-copy", &old, &device));
        let old_copy = retired(scope(app, 7, "retired-copy", &old, &device));
        let old_pad = retired(scope(app, 7, "current-copy", &old, &old_device));
        let original = vec![old_login, old_copy, old_pad, current.clone()];
        assert!(NativeBindingGroup::validate(app, &original));
        let rename = |rows: &[NativeBindingGroup]| ActionSetSummary::title_rename_native_groups(
            app, &walk, "Run", &old, &renamed, &base(app,&old), &base(app,&renamed), rows);
        // A current edit cannot adopt a stale same-label, same-app record.
        for stale in &original[..3] {
            assert_eq!(rename(std::slice::from_ref(stale)).unwrap(), vec![stale.clone()]);
        }
        let mut foreign = current.clone();
        foreign.scope = scope(43, 7, "current-copy", &old, &device);
        assert!(rename(&[foreign]).is_err()); // caller must partition games.
        let carried = rename(&original).unwrap();
        assert_eq!(&carried[..original.len()], &original);
        assert_eq!(carried.len(), original.len()+1);
        let new_scope = scope(app, 7, "current-copy", &renamed, &device);
        let new_row = carried.last().unwrap();
        assert_eq!(new_row.scope, new_scope);
        assert_eq!(new_row.entries, current.entries); // manual unbound shadows older mappings
        assert_eq!(new_row.commands, current.commands);
        assert!(new_row.menus.is_empty()); // independent menu ownership cannot transfer
        assert_eq!(carried[3].menus, current.menus);
        let wire = serde_json::json!({"native_bindings":carried});
        let bank = NativeBindingGroup::from_entry(app, &wire).unwrap();
        assert_eq!(bank, carried);
        // Existing destination is not proof that the old editor receipt can replay.
        assert_eq!(rename(&bank).unwrap_err(), "destination native binding already exists");
        assert_eq!(&bank[..original.len()], &original);
    }
}
