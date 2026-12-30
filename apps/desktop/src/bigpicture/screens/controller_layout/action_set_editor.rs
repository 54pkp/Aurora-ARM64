//! Verified private document authoring, not live action-set activation.
use super::*;

#[derive(Clone,Debug,PartialEq,Eq)]
pub(super) enum Operation {
    AddLayer { parent:String },
    RenameLayer { parent:String, key:String },
    DeleteLayer { parent:String, key:String },
    Ordinary { parent:String, layer:Option<String>, control:client::Control },
}
impl Operation {
    pub(super) fn label(&self)->&'static str{
        match self {
            Self::AddLayer{..}=>t!("Add Action Layer"),
            Self::RenameLayer{..}=>t!("Rename Action Layer"),
            Self::DeleteLayer{..}=>t!("Delete Action Layer"),
            Self::Ordinary{..}=>t!("Edit Binding"),
        }
    }
    pub(super) fn stable_id(&self)->String{
        match self{
            Self::AddLayer{parent}=>format!("add:{parent:?}"),
            Self::RenameLayer{parent,key}=>format!("rename:{parent:?}:{key:?}"),
            Self::DeleteLayer{parent,key}=>format!("delete:{parent:?}:{key:?}"),
            Self::Ordinary{parent,layer,control}=>format!("binding:{parent:?}:{layer:?}:{}",control.name()),
        }
    }
    pub(super) fn parent_key(&self)->&str {
        match self {Self::AddLayer{parent}|Self::RenameLayer{parent,..}
            |Self::DeleteLayer{parent,..}|Self::Ordinary{parent,..}=>parent}
    }
    fn layer_key(&self)->Option<&str> {
        match self {Self::RenameLayer{key,..}|Self::DeleteLayer{key,..}=>Some(key),
            Self::Ordinary{layer,..}=>layer.as_deref(),Self::AddLayer{..}=>None}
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
        let parent=self.parent_key().to_owned();
        if let Some(key)=self.layer_key(){
            let same=Self::RenameLayer{parent:parent.clone(),key:key.to_owned()};
            if live(&same){return Some(same);}
        }
        let parent=Self::AddLayer{parent};
        live(&parent).then_some(parent)
    }
    pub(super) fn starts_keyboard(&self)->bool{matches!(self,Self::AddLayer{..}|Self::RenameLayer{..})}
    pub(super) fn rename_key(&self)->Option<&str>{match self{Self::RenameLayer{key,..}=>Some(key),_=>None}}
    pub(super) fn target_label(&self,doc:&LayoutDocument)->String{
        let (parent,layer,control)=match self{
            Self::AddLayer{parent}=>(parent,None,None),
            Self::RenameLayer{parent,key}|Self::DeleteLayer{parent,key}=>(parent,Some(key),None),
            Self::Ordinary{parent,layer,control}=>(parent,layer.as_ref(),Some(control)),
        };
        let base=doc.editable_action_sets().ok().and_then(|rows|{
            let (_,title)=rows.iter().find(|(id,_)|id==parent)?;
            let caption=summary_caption(title);
            Some(if rows.iter().filter(|(_,name)|summary_caption(name)==caption).count()>1{format!("{caption} ({parent})")}else{caption})
        }).unwrap_or_else(||parent.clone());
        let target=layer.map(|key|doc.editable_action_layers().ok().and_then(|rows|{
            let (_,title,_)=rows.iter().find(|(id,_,p)|id==key&&p==parent)?;
            let caption=summary_caption(title);
            // Distinct internal layer keys may have the same display caption
            // (including normalized/localized tags). Keep the exact key
            // visible only when this same parent needs disambiguation.
            Some(if rows.iter().filter(|(_,title,p)|p==parent&&summary_caption(title)==caption).count()>1{
                format!("{caption} ({key})")
            }else{caption})
        }).unwrap_or_else(||key.clone()));
        let mut value=target.map_or(base.clone(),|title|format!("{base} / {title}"));
        if let Some(control)=control{value.push_str(" / ");value.push_str(control.name());}
        value
    }
    pub(super) fn draft(&self,doc:&LayoutDocument)->Option<String>{
        match self {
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
    pub(super) fn commit(&self,ctx:&ActionSetContext,account:u32,app:AppId,draft:&str)->Result<(u64,String,String),String>{
        use client::ActionSetSummary as A;
        match self {
            Self::AddLayer{parent}=>A::add_custom_layer(account,app,ctx.revision,&ctx.choice,&ctx.digest,parent,draft),
            Self::RenameLayer{parent,key}=>A::rename_custom_layer(account,app,ctx.revision,&ctx.choice,&ctx.digest,parent,key,draft),
            Self::DeleteLayer{parent,key}=>A::remove_custom_layer(account,app,ctx.revision,&ctx.choice,&ctx.digest,parent,key),
            Self::Ordinary{parent,layer,control}=>{
                let output=chosen_output(draft).ok_or("unsupported ordinary choice")?;
                A::set_custom_ordinary_binding(account,app,ctx.revision,&ctx.choice,&ctx.digest,parent,layer.as_deref(),*control,output.as_ref())
            }
        }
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
pub(super) fn rows(ctx:&ActionSetContext)->Vec<(Operation,String,bool)>{
    if !matches!(ctx.choice,BindingChoice::Custom(_)){return vec![];}
    let Ok(bases)=ctx.document.editable_action_sets() else {return vec![];};
    let Ok(layers)=ctx.document.editable_action_layers() else {return vec![];};
    let mut rows=Vec::new();
    for (parent,_) in bases{
        let add=Operation::AddLayer{parent:parent.clone()};
        rows.push((add.clone(),add.target_label(&ctx.document),true));
        for (key,_,_) in layers.iter().filter(|(_,_,p)|p==&parent){
            let rename=Operation::RenameLayer{parent:parent.clone(),key:key.clone()};
            rows.push((rename.clone(),rename.target_label(&ctx.document),true));
            let delete=Operation::DeleteLayer{parent:parent.clone(),key:key.clone()};
            rows.push((delete.clone(),delete.target_label(&ctx.document),true));
            for control in BUTTON_KEYS{
                let op=Operation::Ordinary{parent:parent.clone(),layer:Some(key.clone()),control};
                let label=op.target_label(&ctx.document);
                let value=op.draft(&ctx.document);
                let caption=value.as_ref().map_or_else(||t!("External layout (read-only)").to_owned(),|value|
                    choices().into_iter().find(|(v,_)|v==value).map(|(_,l)|l).unwrap_or_else(||t!("Unknown").to_owned()));
                let enabled=value.as_ref().is_some_and(|v|chosen_output(v).is_some());
                rows.push((op,format!("{label}: {caption}"),enabled));
            }
        }
    }
    rows
}
#[cfg(test)]
mod tests{
    use super::*;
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
}
