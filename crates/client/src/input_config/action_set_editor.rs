//! Private Custom document edits share the original selection/raw-byte CAS.
use super::*;

impl ActionSetSummary {
    /// Duplicate precisely one base set in the selected writable private document.
    /// No alternative writer or broad document callback is exposed to the UI.
    /// All layer and ordinary private edits run exclusively through the guarded
    /// `ActionSetSummary::guarded_private_*` boundaries.
    pub fn guarded_private_set_copy(scope:(u64,u64,AppId,u64,u64),choice:&BindingChoice,
        digest:&str,parent:&str,title:&str,live:impl Fn()->bool)->Result<(u64,String,String),String>{
        Self::guarded_private_edit(scope,choice,digest,live,|doc|doc.copy_action_set(parent,title))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[test]
    fn m24z_copy_private_cas_exact_readback_rejects_stale_or_read_only_without_write(){
        let selections=Mutex::new(Selections::default());
        let choice=BindingChoice::Custom(LayoutId("12345678901234567890123456789012".into()));
        selections.lock().unwrap().choices.insert(42,choice.clone());
        let doc=LayoutDocument::parse(r#""controller_mappings" {
            "preset" {"id" "0" "name" "Walk" "aurora_ordinary_bindings" {"A" "pad X"}}
        }"#).unwrap();
        let original=doc.write();let digest=layout_sha256(&doc);
        let mut expected=doc.clone();let expected_key=expected.copy_action_set("Walk","Copy").unwrap();
        let text=RefCell::new(original.clone());let writes=std::cell::Cell::new(0);
        let call=|selected:&BindingChoice,rev:u64,old:&str,live:bool,source:&str|{
            ActionSetSummary::edit_custom_set_cas(&selections,7,42,rev,selected,old,||live,
                ||Ok(text.borrow().clone()),|before,after|{
                    if text.borrow().as_str()!=before{return Err("synthetic raw bytes changed".into());}
                    *text.borrow_mut()=std::str::from_utf8(after).unwrap().to_owned();
                    writes.set(writes.get()+1);Ok(())
                },|d|d.copy_action_set(source,"Copy"))
        };
        assert!(call(&BindingChoice::Auto,0,&digest,true,"Walk").is_err());
        assert!(call(&choice,0,&digest,false,"Walk").is_err());
        assert!(call(&choice,1,&digest,true,"Walk").is_err());
        assert!(call(&choice,0,&digest,true,"Missing").is_err());
        assert_eq!(writes.get(),0);assert_eq!(&*text.borrow(),&original);
        let (revision,fresh,key)=call(&choice,0,&digest,true,"Walk").unwrap();
        assert_eq!(revision,1);assert_eq!(key,expected_key);
        let read=LayoutDocument::parse(&text.borrow()).unwrap();
        assert_eq!(read,expected);assert_eq!(fresh,layout_sha256(&read));
        assert!(call(&choice,0,&digest,true,"Walk").is_err());
        assert!(call(&choice,1,&digest,true,"Walk").is_err());
        assert_eq!(writes.get(),1);assert_eq!(&*text.borrow(),&expected.write());
    }

    #[test]
    fn w52_private_action_author_uses_selection_and_raw_byte_cas_in_memory() {
        let app=42;
        let choice=BindingChoice::Custom(LayoutId("12345678901234567890123456789012".into()));
        let original=LayoutDocument::parse(r#""controller_mappings" {"preset" {"id" "0" "name" "Walk"}} "#).unwrap();
        let text=RefCell::new(original.write());
        let selections=Mutex::new(Selections::default());
        selections.lock().unwrap().choices.insert(app,choice.clone());
        let read=||Ok(text.borrow().clone());
        let replace=|before:&str,after:&[u8]|{
            if text.borrow().as_str()!=before{return Err("raw CAS changed".into());}
            *text.borrow_mut()=std::str::from_utf8(after).unwrap().to_owned();Ok(())
        };
        let (rev,digest,key)=ActionSetSummary::edit_custom_set_cas(&selections,7,app,0,&choice,
            &layout_sha256(&original),||true,read,replace,|doc|doc.add_authored_layer("Walk","Overlay")).unwrap();
        assert_eq!(rev,1);
        let first=text.borrow().clone();
        assert!(ActionSetSummary::edit_custom_set_cas(&selections,7,app,0,&choice,&layout_sha256(&original),
            ||true,read,replace,|doc|doc.remove_authored_layer("Walk",&key)).is_err());
        assert_eq!(*text.borrow(),first);
        assert!(ActionSetSummary::edit_custom_set_cas(&selections,7,app,rev,&choice,&digest,
            ||false,read,replace,|doc|doc.remove_authored_layer("Walk",&key)).is_err());
        assert_eq!(*text.borrow(),first);
        let (rev,_,_)=ActionSetSummary::edit_custom_set_cas(&selections,7,app,rev,&choice,&digest,
            ||true,read,replace,|doc|{doc.set_authored_ordinary_binding("Walk",Some(&key),Control::A,Some(&Output::Pad(Control::Y)))?;Ok(())}).unwrap();
        assert_eq!(rev,2);
        let doc=LayoutDocument::parse(&text.borrow()).unwrap();
        assert_eq!(doc.legacy_map_for_set(Some("Walk"),&[&key]).unwrap().0.get(&Control::A),Some(&vec![Output::Pad(Control::Y)]));
        assert!(doc.legacy_map_for_set(Some("Walk"),&[]).unwrap().0.get(&Control::A).is_none());
    }

    #[test]
    fn m26o_private_layer_cancel_and_roundtrip_preserve_sibling_press_and_release() {
        use std::cell::Cell;

        let mut doc = LayoutDocument::parse(r#""controller_mappings" {
            "actions" { "Foot" { "title" "Play" } "Wheel" { "title" "Play" } }
            "preset" { "id" "1" "name" "Wheel" "group_source_bindings" { "5" "button_diamond active" } }
            "preset" { "id" "0" "name" "Foot" }
            "group" { "id" "5" "inputs" { "button_a" { "activators" {
                "Full_Press" { "bindings" { "binding" "xinput_button A" "binding" "xinput_button LB" } }
                "Release_Press" { "bindings" { "binding" "xinput_button B" } }
            } } } }
        }"#).unwrap();
        let layer = doc.add_authored_layer("Foot", "Overlay").unwrap();
        let choice = BindingChoice::Custom(LayoutId("12345678901234567890123456789012".into()));
        let selections = Mutex::new(Selections::default());
        selections.lock().unwrap().choices.insert(42, choice.clone());
        let original = doc.write();
        let digest = layout_sha256(&doc);
        let raw = RefCell::new(original.clone());
        let writes = Cell::new(0);
        let proposed = Output::Pad(Control::Y);
        let apply = |parent: &str, key: Option<&str>, cancel_at_publish: bool| {
            let seen = Cell::new(false);
            ActionSetSummary::edit_custom_set_cas(&selections, 7, 42, 0, &choice, &digest,
                || !cancel_at_publish || !seen.replace(true),
                || Ok(raw.borrow().clone()), |before, after| {
                    assert_eq!(raw.borrow().as_str(), before);
                    *raw.borrow_mut() = std::str::from_utf8(after).unwrap().to_string();
                    writes.set(writes.get() + 1);
                    Ok(())
                }, |d| {
                    d.set_authored_ordinary_binding(parent, key, Control::A, Some(&proposed))?;
                    Ok(key.unwrap_or(parent).to_string())
                })
        };

        // Same caption, different stable key; neither a sibling's layer nor
        // an imported Full + Release row is editable by the ordinary picker.
        assert!(apply("Wheel", Some(&layer), false).is_err());
        assert!(apply("Wheel", None, false).is_err());
        assert!(apply("Foot", Some(&layer), true).is_err());
        assert_eq!(*raw.borrow(), original);
        assert_eq!(writes.get(), 0);

        let (revision, new_digest, key) = apply("Foot", Some(&layer), false).unwrap();
        assert_eq!(revision, 1);
        assert_eq!(key, layer);
        assert_eq!(writes.get(), 1);
        let decoded = LayoutDocument::parse(&raw.borrow()).unwrap();
        assert_eq!(layout_sha256(&decoded), new_digest);
        assert_eq!(decoded.mappings().get("group"), doc.mappings().get("group"));
        let input = decoded.mappings().path(&["group", "inputs", "button_a"]).unwrap();
        assert_eq!(input.obj("activators").unwrap().iter().map(|(kind, _)| kind).collect::<Vec<_>>(),
            vec!["Full_Press", "Release_Press"]);
        assert_eq!(vdf::controller::commands(input).collect::<Vec<_>>(),
            vec!["xinput_button A", "xinput_button LB", "xinput_button B"]);
        assert_eq!(decoded.legacy_map_for_set(Some("Foot"), &[&layer]).unwrap().0[&Control::A],
            vec![Output::Pad(Control::Y)]);
        assert_eq!(decoded.legacy_map_for_set(Some("Foot"), &[]), doc.legacy_map_for_set(Some("Foot"), &[]));
        assert_eq!(decoded.legacy_map_for_set(Some("Wheel"), &[&layer]), doc.legacy_map_for_set(Some("Wheel"), &[]));
        assert!(apply("Foot", Some(&layer), false).is_err());
        assert_eq!(writes.get(), 1);
    }

    #[test]
    fn m26o_reordered_equal_titles_keep_rear_release_and_chord_scoped_after_reload() {
        use crate::pads::action_layers::{R5Button, R5Press, R5Program};
        use R5BankOverride::{Inherit, Program};

        let foot = r#""preset" { "id" "0" "name" "Foot" }"#;
        let wheel = r#""preset" { "id" "1" "name" "Wheel" }"#;
        let proof = |a: &str, b: &str| {
            let doc = LayoutDocument::parse(&format!(r#""controller_mappings" {{
                "actions" {{ "Foot" {{ "title" "Play" }} "Wheel" {{ "title" "Play" }} }}
                {a} {b}
            }}"#)).unwrap();
            let (document, sets, digest) = selected_display_document(doc);
            assert_eq!(sets[0].title, sets[1].title);
            ActionProof { gyro_layers: OnceLock::new(), app: 42, account: 7, revision: 0,
                choice: BindingChoice::Auto, document, digest, sets,
                steam_root: PathBuf::new(), install_dir: PathBuf::from("fixture-game") }
        };
        let device = serde_json::json!({"backend":"SDL3","id":"fixture-pad","generation":1,
            "epoch":"test","vendor":1,"product":2});
        let scope = |p: &ActionProof, index| {
            let selected = independently_scoped_identity(p, &device, index).unwrap();
            let mut exact = scoped_native_base(76561197960265735, 1, 42, &p.choice, &p.digest,
                &p.install_dir, &device).unwrap();
            exact["set"] = selected["set"].clone();
            exact["index"] = selected["index"].clone();
            exact
        };
        let old = proof(foot, wheel);
        let swapped = proof(wheel, foot);
        let old_foot = scope(&old, 0);
        let old_wheel = scope(&old, 1);
        let new_foot = scope(&swapped, 1);
        let new_wheel = scope(&swapped, 0);
        let release = R5Program { main: R5Button::X, press: R5Press::Release, ..Default::default() };
        let long = R5Program { main: R5Button::B, sub: R5Button::RB, press: R5Press::Long,
            delay_ms: 75, ..Default::default() };
        let chord = R5Program { main: R5Button::Y, sub: R5Button::LB, press: R5Press::ChordLb,
            delay_ms: 100, ..Default::default() };
        let defaults = RearPrograms { r4: Some(long), r5: Some(release), ..Default::default() };
        let mut cfg = GameControllerRuntimeConfig::default();
        for bank in [&old_foot, &old_wheel] {
            assert!(RearProgramGroup::set(42, &mut cfg.rear_program_groups, bank, RearPrograms::default(), defaults));
        }
        assert!(RearProgramGroup::set_r5(42, &mut cfg.rear_program_groups, &old_foot, Inherit, Program(chord)));
        let bytes = serde_json::to_vec(&cfg).unwrap();
        let mut loaded: GameControllerRuntimeConfig = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(loaded.rear_program_groups, cfg.rear_program_groups);
        let live = |c: &GameControllerRuntimeConfig, s| c.with_rear_scope(42, Some(s)).active_rear_programs();
        assert_eq!(live(&loaded, &old_foot), RearPrograms { r5: Some(chord), ..defaults });
        assert_eq!(live(&loaded, &old_wheel), defaults);
        for bank in [&new_foot, &new_wheel] {
            assert_eq!(live(&loaded, bank), RearPrograms::default());
            assert!(!RearProgramGroup::set_r5(42, &mut loaded.rear_program_groups, bank, Program(chord), Inherit));
        }
        assert_eq!(serde_json::to_vec(&loaded).unwrap(), bytes);
        assert!(RearProgramGroup::set_r5(42, &mut loaded.rear_program_groups, &old_foot, Program(chord), Inherit));
        let restored: GameControllerRuntimeConfig = serde_json::from_slice(&serde_json::to_vec(&loaded).unwrap()).unwrap();
        assert_eq!(live(&restored, &old_foot), defaults);
        assert_eq!(live(&restored, &old_wheel), defaults);
    }

    #[test]
    fn m46r_reordered_equal_titles_copy_then_delete_layer_preserves_startup_and_siblings() {
        use std::cell::Cell;

        // Imported captions can coincide even though newly authored duplicate
        // captions are rejected. The preset order is deliberately non-id order.
        let mut doc = LayoutDocument::parse(r#""controller_mappings" {
            "actions" { "Foot" { "title" "Play" } "Wheel" { "title" "Play" } }
            "aurora_legacy_startup_set" "Wheel"
            "preset" { "id" "1" "name" "Wheel" "aurora_ordinary_bindings" { "A" "pad Y" } }
            "preset" { "id" "0" "name" "Foot" "aurora_ordinary_bindings" { "A" "pad X" } }
        }"#).unwrap();
        let other_layer = doc.add_authored_layer("Wheel", "Wheel Overlay").unwrap();
        doc.set_authored_ordinary_binding("Wheel", Some(&other_layer), Control::B,
            Some(&Output::Pad(Control::X))).unwrap();
        assert_eq!(doc.editable_action_sets().unwrap(), vec![
            ("Wheel".into(), "Play".into()), ("Foot".into(), "Play".into()),
        ]);
        let startup_map = doc.legacy_map();
        assert_eq!(startup_map.0[&Control::A], vec![Output::Pad(Control::Y)]);
        let foot_map = doc.legacy_map_for_set(Some("Foot"), &[]).unwrap();
        assert_eq!(foot_map.0[&Control::A], vec![Output::Pad(Control::X)]);
        let other_map = doc.legacy_map_for_set(Some("Wheel"), &[&other_layer]).unwrap();
        let original = doc.write();
        let raw = RefCell::new(original.clone());
        let writes = Cell::new(0);
        let choices = Mutex::new(Selections::default());
        let choice = BindingChoice::Custom(LayoutId("12345678901234567890123456789012".into()));
        choices.lock().unwrap().choices.insert(42, choice.clone());
        let read = || Ok(raw.borrow().clone());
        let replace = |before: &str, after: &[u8]| {
            assert_eq!(raw.borrow().as_str(), before);
            *raw.borrow_mut() = std::str::from_utf8(after).unwrap().to_owned();
            writes.set(writes.get() + 1);
            Ok(())
        };
        let check = |reopened: &LayoutDocument| {
            assert_eq!(reopened.custom_legacy_startup_set(), Some("Wheel"));
            assert_eq!(reopened.legacy_map(), startup_map);
            assert_eq!(reopened.legacy_map_for_set(Some("Foot"), &[]), Some(foot_map.clone()));
            assert_eq!(reopened.editable_action_layers().unwrap().first(),
                Some(&(other_layer.clone(), "Wheel Overlay".to_owned(), "Wheel".to_owned())));
            assert_eq!(reopened.legacy_map_for_set(Some("Wheel"), &[&other_layer]), Some(other_map.clone()));
        };
        let digest = layout_sha256(&doc);
        assert!(ActionSetSummary::edit_custom_set_cas(&choices, 7, 42, 0, &choice, &digest,
            || true, read, replace, |d| d.copy_action_set("Foot", "Play")).is_err());
        let live = Cell::new(true);
        assert!(ActionSetSummary::edit_custom_set_cas(&choices, 7, 42, 0, &choice, &digest,
            || live.replace(false), read, replace, |d| d.copy_action_set("Foot", "Copy")).is_err());
        assert_eq!(*raw.borrow(), original);
        assert_eq!(writes.get(), 0);

        let (rev, fresh, copy) = ActionSetSummary::edit_custom_set_cas(&choices, 7, 42, 0, &choice,
            &digest, || true, read, replace, |d| d.copy_action_set("Foot", "Copy")).unwrap();
        assert_eq!(rev, 1);
        assert_ne!(copy, "Foot");
        assert_ne!(copy, "Wheel");
        let reopened = LayoutDocument::parse(&raw.borrow()).unwrap();
        check(&reopened);
        assert_eq!(reopened.legacy_map_for_set(Some(&copy), &[]), Some(foot_map.clone()));
        let (rev, fresh, layer) = ActionSetSummary::edit_custom_set_cas(&choices, 7, 42, rev, &choice,
            &fresh, || true, read, replace, |d| {
                let layer = d.add_authored_layer(&copy, "Copy Overlay")?;
                d.set_authored_ordinary_binding(&copy, Some(&layer), Control::B, Some(&Output::Pad(Control::A)))?;
                Ok(layer)
            }).unwrap();
        assert_eq!(rev, 2);
        let before_delete = raw.borrow().clone();
        let attempt_delete = |parent: &str, current: &Cell<bool>| {
            ActionSetSummary::edit_custom_set_cas(&choices, 7, 42, rev, &choice, &fresh,
                || current.replace(false), read, replace, |d| {
                    d.remove_authored_layer(parent, &layer)?;
                    Ok(layer.clone())
                })
        };
        assert_eq!(attempt_delete("Wheel", &Cell::new(true)).unwrap_err(), "layer ownership changed");
        assert_eq!(attempt_delete(&copy, &Cell::new(true)).unwrap_err(),
            "action-set editor selection or scope changed");
        assert_eq!(*raw.borrow(), before_delete);
        assert_eq!(writes.get(), 2);

        let (next, final_digest, removed) = ActionSetSummary::edit_custom_set_cas(&choices, 7, 42, rev,
            &choice, &fresh, || true, read, replace, |d| {
                d.remove_authored_layer(&copy, &layer)?;
                Ok(layer.clone())
            }).unwrap();
        assert_eq!((next, removed), (3, layer.clone()));
        let final_doc = LayoutDocument::parse(&raw.borrow()).unwrap();
        check(&final_doc);
        assert_eq!(final_doc.editable_action_layers().unwrap(), vec![
            (other_layer.clone(), "Wheel Overlay".to_owned(), "Wheel".to_owned()),
        ]);
        assert_eq!(final_doc.legacy_map_for_set(Some(&copy), &[]), Some(foot_map));
        assert_eq!(layout_sha256(&final_doc), final_digest);
        assert!(ActionSetSummary::edit_custom_set_cas(&choices, 7, 42, rev, &choice, &fresh,
            || true, read, replace, |d| { d.remove_authored_layer("Wheel", &other_layer)?; Ok(()) }).is_err());
        assert_eq!(writes.get(), 3);
        assert_eq!(*raw.borrow(), final_doc.write());
    }

    #[test]
    fn m53w_copy_scoped_groups_manual_priority_and_adjacent_layouts() {
        use std::cell::Cell;
        let fixture = r#""controller_mappings" {
            "actions" { "Walk" { "title" "Walk" } "Drive" { "title" "Drive" } }
            "aurora_legacy_startup_set" "Drive"
            "aurora_bindings" { "A" "pad B" }
            "group" { "id" "7" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button Y" } } } }
                "button_b" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button X" } } } }
            } }
            "preset" { "id" "1" "name" "Drive" "group_source_bindings" { "7" "button_diamond active" "83" "dpad active" } }
            "preset" { "id" "0" "name" "Walk" "group_source_bindings" { "7" "button_diamond active" }
                "aurora_ordinary_bindings" { "A" "pad X" } }
        }"#;
        let doc = LayoutDocument::parse(fixture).unwrap();
        let raw = RefCell::new(doc.write());
        let other_layout = RefCell::new(doc.write());
        let selections = Mutex::new(Selections::default());
        let a = BindingChoice::Custom(LayoutId("12345678901234567890123456789012".into()));
        let b = BindingChoice::Custom(LayoutId("22345678901234567890123456789012".into()));
        {
            let mut selected = selections.lock().unwrap();
            selected.choices.insert(42,a.clone());
            selected.choices.insert(43,b.clone());
        }
        let digest = layout_sha256(&doc);
        let writes = Cell::new(0);
        let read = || Ok(raw.borrow().clone());
        let replace = |before:&str,after:&[u8]|{
            if raw.borrow().as_str()!=before {return Err("synthetic raw CAS changed".into());}
            *raw.borrow_mut()=std::str::from_utf8(after).unwrap().into();
            writes.set(writes.get()+1);
            Ok(())
        };
        let copy = |app, choice:&BindingChoice, rev, hash:&str, title:&str| {
            ActionSetSummary::edit_custom_set_cas(&selections,7,app,rev,choice,hash,
                ||true,read,replace,|d|d.copy_action_set("Walk",title))
        };
        let old_walk = doc.legacy_map_for_set(Some("Walk"),&[]).unwrap();
        let old_drive = doc.legacy_map();
        assert_eq!(old_walk.0[&Control::A],vec![Output::Pad(Control::X)]);
        assert_eq!(old_drive.0[&Control::A],vec![Output::Pad(Control::B)]);
        assert!(copy(43,&a,0,&digest,"New Walk").is_err());
        assert!(copy(42,&b,0,&digest,"New Walk").is_err());
        assert_eq!(writes.get(),0);
        let (rev,fresh,key) = copy(42,&a,0,&digest,"New Walk").unwrap();
        assert_eq!(rev,1);
        let first = LayoutDocument::parse(&raw.borrow()).unwrap();
        assert_eq!(fresh,layout_sha256(&first));
        let preset = |d:&LayoutDocument,k:&str| d.mappings().iter()
            .filter(|(tag,_)|*tag=="preset")
            .find_map(|(_,v)|v.as_obj().filter(|p|p.str("name")==Some(k))).unwrap().clone();
        assert_eq!(preset(&first,"Walk"),preset(&doc,"Walk"));
        assert_eq!(preset(&first,"Drive"),preset(&doc,"Drive"));
        assert_eq!(preset(&first,&key).obj("group_source_bindings").unwrap().str("84"),
            Some("button_diamond active"));
        assert_eq!(first.legacy_map_for_set(Some(&key),&[]),Some(old_walk.clone()));
        assert_eq!(first.legacy_map(),old_drive);
        let source_group = |d:&LayoutDocument,id:&str|d.mappings().iter()
            .filter(|(tag,_)|*tag=="group")
            .find_map(|(_,v)|v.as_obj().filter(|g|g.str("id")==Some(id))).unwrap().clone();
        assert_eq!(source_group(&first,"7"),source_group(&doc,"7"));
        assert_eq!(source_group(&first,"84").obj("inputs"),source_group(&doc,"7").obj("inputs"));
        assert!(copy(42,&a,0,&digest,"New Walk Again").is_err());
        assert!(copy(42,&a,rev,&fresh,"New Walk").is_err());
        assert_eq!(writes.get(),1);
        assert_eq!(*raw.borrow(),first.write());

        // A new scoped manual override belongs solely to the copy. Removing
        // it exposes this document's global manual override, not the source's.
        let (rev,fresh,_) = ActionSetSummary::edit_custom_set_cas(&selections,7,42,rev,&a,&fresh,
            ||true,read,replace,|d|{
                d.set_authored_ordinary_binding(&key,None,Control::A,Some(&Output::Pad(Control::Y)))?;
                Ok(())
            }).unwrap();
        let edited = LayoutDocument::parse(&raw.borrow()).unwrap();
        assert_eq!(edited.legacy_map_for_set(Some(&key),&[]).unwrap().0[&Control::A],vec![Output::Pad(Control::Y)]);
        assert_eq!(edited.legacy_map_for_set(Some("Walk"),&[]),Some(old_walk.clone()));
        let (rev,fresh,_) = ActionSetSummary::edit_custom_set_cas(&selections,7,42,rev,&a,&fresh,
            ||true,read,replace,|d|{
                d.set_authored_ordinary_binding(&key,None,Control::A,None)?;
                Ok(())
            }).unwrap();
        let final_doc = LayoutDocument::parse(&raw.borrow()).unwrap();
        assert_eq!(rev,3);
        assert_eq!(fresh,layout_sha256(&final_doc));
        assert_eq!(final_doc.legacy_map_for_set(Some(&key),&[]).unwrap().0[&Control::A],vec![Output::Pad(Control::B)]);
        assert_eq!(final_doc.legacy_map_for_set(Some("Walk"),&[]),Some(old_walk));
        assert_eq!(final_doc.legacy_map(),old_drive);
        assert_eq!(preset(&final_doc,"Walk"),preset(&doc,"Walk"));
        assert_eq!(source_group(&final_doc,"7"),source_group(&doc,"7"));
        assert_eq!(writes.get(),3);
        assert_eq!(*other_layout.borrow(),doc.write());
        let selected = selections.lock().unwrap();
        assert_eq!(selected.choices.get(&43),Some(&b));
        assert_eq!(selected.revisions.get(&43),None);
        assert_eq!(selected.choices.get(&42),Some(&a));
        assert_eq!(selected.revisions.get(&42),Some(&3));
    }

    #[test]
    fn m53w_copy_nested_action_or_owned_layer_is_atomic_reject_and_cancel_preserves_raw() {
        use std::cell::Cell;
        let fixture = r#""controller_mappings" {
            "group" { "id" "7" "inputs" { "button_a" {
                "activators" { "Full_Press" { "bindings" { "binding" "xinput_button Y" } } }
            } } }
            "preset" { "id" "0" "name" "Walk" "group_source_bindings" { "7" "button_diamond active" } }
            "preset" { "id" "1" "name" "Drive" }
        }"#;
        let doc = LayoutDocument::parse(fixture).unwrap();
        let mut with_layer = doc.clone();
        let layer=with_layer.add_authored_layer("Walk","Overlay").unwrap();
        with_layer.set_authored_ordinary_binding("Walk",Some(&layer),Control::B,Some(&Output::Pad(Control::X))).unwrap();
        let cases = [
            with_layer.write(),
            fixture.replace("xinput_button Y","game_action Walk Jump"),
            fixture.replace("xinput_button Y","xinput_button Y, set Drive"),
            fixture.replace("\"binding\" \"xinput_button Y\"","\"binding\" \"xinput_button Y\" \"binding\" \"xinput_button X\""),
            fixture.replace("\"Full_Press\"","\"Long_Press\""),
        ];
        let choice = BindingChoice::Custom(LayoutId("12345678901234567890123456789012".into()));
        for text in cases {
            let decoded = LayoutDocument::parse(&text).unwrap();
            let digest=layout_sha256(&decoded);
            let raw=RefCell::new(text.clone());
            let choices=Mutex::new(Selections::default());
            choices.lock().unwrap().choices.insert(42,choice.clone());
            let writes=Cell::new(0);
            let res=ActionSetSummary::edit_custom_set_cas(&choices,7,42,0,&choice,&digest,||true,
                ||Ok(raw.borrow().clone()),|_,_|{writes.set(writes.get()+1);Ok(())},
                |d|d.copy_action_set("Walk","New Walk"));
            assert!(res.is_err(),"unsupported nested/layer copy must reject, not silently truncate");
            assert_eq!(writes.get(),0);
            assert_eq!(*raw.borrow(),text);
            assert_eq!(choices.lock().unwrap().revisions.get(&42),None);
        }

        let raw=RefCell::new(fixture.to_string());
        let digest=layout_sha256(&doc);
        let choices=Mutex::new(Selections::default());
        choices.lock().unwrap().choices.insert(42,choice.clone());
        let alive=Cell::new(true);
        let reads=Cell::new(0);
        let writes=Cell::new(0);
        let res=ActionSetSummary::edit_custom_set_cas(&choices,7,42,0,&choice,&digest,||alive.get(),
            ||{reads.set(reads.get()+1);Ok(raw.borrow().clone())},|_,_|{writes.set(writes.get()+1);Ok(())},
            |d|{let copy=d.copy_action_set("Walk","New Walk")?;alive.set(false);Ok(copy)});
        assert!(res.is_err());
        assert_eq!(reads.get(),1);
        assert_eq!(writes.get(),0);
        assert_eq!(*raw.borrow(),fixture);
        // Equivalent canonical bytes with changed raw whitespace still require
        // compare-and-swap against the exact text read, not digest alone.
        let changed=format!("{}\n",fixture);
        assert_eq!(layout_sha256(&LayoutDocument::parse(&changed).unwrap()),digest);
        let res=ActionSetSummary::edit_custom_set_cas(&choices,7,42,0,&choice,&digest,||true,
            ||Ok(raw.borrow().clone()),|before,after|{
                if raw.borrow().as_str()!=before {return Err("synthetic raw CAS changed".into());}
                *raw.borrow_mut()=std::str::from_utf8(after).unwrap().into();
                writes.set(writes.get()+1);Ok(())
            },|d|{let key=d.copy_action_set("Walk","New Walk")?;*raw.borrow_mut()=changed.clone();Ok(key)});
        assert_eq!(res.unwrap_err(),"synthetic raw CAS changed");
        assert_eq!(*raw.borrow(),changed);
        assert_eq!(writes.get(),0);
        assert_eq!(choices.lock().unwrap().revisions.get(&42),None);
    }

    #[test]
    fn m29r_guarded_private_writers_reject_missing_scope_or_retired_lease_before_disk() {
        let choice = BindingChoice::Custom(LayoutId("12345678901234567890123456789012".into()));
        let digest = "a".repeat(64);
        let prefs = crate::preferences_revision();
        let owner = 76561197960265735u64;
        for bad_scope in [
            (0, 1, 42, 0, prefs),
            (owner, 0, 42, 0, prefs),
            (owner, 1, 0, 0, prefs),
        ] {
            let err = ActionSetSummary::guarded_private_set_copy(
                bad_scope, &choice, &digest, "Walk", "Copy", || panic!("scope check runs first"),
            ).unwrap_err();
            assert_eq!(err, "private action edit scope unavailable");
            let err = ActionSetSummary::guarded_private_layer(
                bad_scope, &choice, &digest, "Walk", None, Some("Overlay"), || panic!("scope check runs first"),
            ).unwrap_err();
            assert_eq!(err, "private action edit scope unavailable");
            let err = ActionSetSummary::guarded_private_ordinary(
                bad_scope, &choice, &digest, "Walk", None, Control::A, Some(&Output::Pad(Control::Y)),
                || panic!("scope check runs first"),
            ).unwrap_err();
            assert_eq!(err, "private action edit scope unavailable");
        }
        let valid_scope = (owner, 1, 42, 0, prefs);
        assert_eq!(
            ActionSetSummary::guarded_private_set_copy(valid_scope, &choice, &digest, "Walk", "Copy", || false).unwrap_err(),
            "private action edit retired",
        );
        assert_eq!(
            ActionSetSummary::guarded_private_layer(valid_scope, &choice, &digest, "Walk", None, Some("Overlay"), || false).unwrap_err(),
            "private action edit retired",
        );
        assert_eq!(
            ActionSetSummary::guarded_private_layer(valid_scope, &choice, &digest, "Walk", Some("AuroraLayer_1"), Some("Renamed"), || false).unwrap_err(),
            "private action edit retired",
        );
        assert_eq!(
            ActionSetSummary::guarded_private_layer(valid_scope, &choice, &digest, "Walk", Some("AuroraLayer_1"), None, || false).unwrap_err(),
            "private action edit retired",
        );
        assert_eq!(
            ActionSetSummary::guarded_private_ordinary(
                valid_scope, &choice, &digest, "Walk", None, Control::A, Some(&Output::Pad(Control::Y)), || false,
            ).unwrap_err(),
            "private action edit retired",
        );
    }

}
