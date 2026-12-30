//! Private Custom document edits share the original selection/raw-byte CAS.
use super::*;

impl ActionSetSummary {
    /// Duplicate precisely one base set in the selected writable private document.
    /// No alternative writer or broad document callback is exposed to the UI.
    pub fn guarded_private_set_copy(scope:(u64,u64,AppId,u64,u64),choice:&BindingChoice,
        digest:&str,parent:&str,title:&str,live:impl Fn()->bool)->Result<(u64,String,String),String>{
        Self::guarded_private_edit(scope,choice,digest,live,|doc|doc.copy_action_set(parent,title))
    }

    pub fn add_custom_layer(account:u32,app:AppId,rev:u64,choice:&BindingChoice,digest:&str,
        parent:&str,title:&str)->Result<(u64,String,String),String>{
        Self::edit_custom_set(account,app,rev,choice,digest,|doc|doc.add_authored_layer(parent,title))
    }
    pub fn rename_custom_layer(account:u32,app:AppId,rev:u64,choice:&BindingChoice,digest:&str,
        parent:&str,key:&str,title:&str)->Result<(u64,String,String),String>{
        Self::edit_custom_set(account,app,rev,choice,digest,|doc|{
            doc.rename_authored_layer(parent,key,title)?;Ok(key.to_owned())
        })
    }
    pub fn remove_custom_layer(account:u32,app:AppId,rev:u64,choice:&BindingChoice,digest:&str,
        parent:&str,key:&str)->Result<(u64,String,String),String>{
        Self::edit_custom_set(account,app,rev,choice,digest,|doc|{
            doc.remove_authored_layer(parent,key)?;Ok(key.to_owned())
        })
    }
    pub fn set_custom_ordinary_binding(account:u32,app:AppId,rev:u64,choice:&BindingChoice,digest:&str,
        parent:&str,layer:Option<&str>,control:Control,output:Option<&Output>)->Result<(u64,String,String),String>{
        Self::edit_custom_set(account,app,rev,choice,digest,|doc|{
            doc.set_authored_ordinary_binding(parent,layer,control,output)?;
            Ok(layer.unwrap_or(parent).to_owned())
        })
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
}
