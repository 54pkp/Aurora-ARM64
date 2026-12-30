use super::*;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Scope {
    friend: FriendInviteScope,
    connection_floor: u64,
}

fn scope(bp: &BigPicture, app: &SteamApp, friend: model::SteamId) -> Option<Scope> {
    if bp.in_game() || bp.pin_modal_open() || bp.is_lock_screen_active()
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.cloud_conflict.is_open()
        || bp.launch_dialog || bp.launch_modal_owns_input() || app.state.connection_attempt.is_some()
        || bp.activate_product.is_open() || bp.game_gear_menu.is_some() || bp.library_filter_drawer.is_some()
        || bp.guide_chord_sheet || bp.shortcut_picker.is_some()
        || app.state.launch_epoch == 0 { return None; }
    Some(Scope { friend: friend_page_scope(bp,app,friend)?,
        connection_floor:app.state.connection_attempt_floor })
}

enum Stage {
    Edit,
    Clear,
    Pending(client::NicknameEditPending, Instant),
    Result(client::NicknameOutcome),
}

/// Never store private draft text in egui's shared temp/cache, accessibility
/// IDs, preferences, logs or a public Debug representation.
pub(in crate::bigpicture) struct Editor {
    scope: Scope,
    instance: u64,
    revision: u64,
    original: Option<String>,
    pub(in crate::bigpicture) text: String,
    keyboard: bool,
    stage: Stage,
    opener: Id,
}

impl Editor {
    fn new(scope: Scope, frame: u64, original: Option<String>, opener: Id) -> Self {
        Self { scope, instance:frame, revision:0, text:original.clone().unwrap_or_default(),
            original, keyboard:true,stage:Stage::Edit,opener }
    }

    fn id(&self, key: &'static str) -> Id {
        private_ui_id(("bp-friend-nickname",self.scope,self.instance,self.revision,key))
    }

    pub(in crate::bigpicture) fn on_page(&self,bp:&BigPicture) -> bool {
        bp.page()==Page::Friend(self.scope.friend.recipient) && bp.page_focus_epoch==self.scope.friend.visit
    }

    pub(in crate::bigpicture) fn keyboard(&self,bp:&BigPicture) -> bool {
        self.on_page(bp) && self.keyboard && matches!(self.stage,Stage::Edit)
    }

    pub(in crate::bigpicture) fn target(&self,bp:&BigPicture) -> Option<Id> {
        self.keyboard(bp).then(||self.id("field"))
    }

    fn advance(&mut self,stage:Stage) {
        self.stage=stage;
        self.revision=self.revision.wrapping_add(1);
    }

    fn desired(&self) -> Option<String> {
        let value=self.text.trim();
        (!value.is_empty() && value.len()<=512 && !value.chars().any(char::is_control)).then(||value.to_owned())
    }

    fn poll(&mut self,ctx:&egui::Context) {
        let Stage::Pending(pending,deadline)=&mut self.stage else {return;};
        let result=pending.poll().or_else(||(Instant::now()>=*deadline).then_some(client::NicknameOutcome::Unknown));
        if let Some(result)=result { self.advance(Stage::Result(result)); }
        else {ctx.request_repaint_after(Duration::from_millis(250));}
    }
}

fn redirect(bp:&mut BigPicture,id:Id) {
    bp.focus.take_press();
    bp.focus.redirect_direction(id);
    bp.preferred=Some(id);
}

pub(in crate::bigpicture) fn close_keyboard(bp:&mut BigPicture) -> bool {
    let Some(edit)=bp.friend_nickname.as_mut().filter(|e|e.keyboard) else{return false;};
    edit.keyboard=false;
    edit.revision=edit.revision.wrapping_add(1);
    let id=edit.id("field");
    bp.osk.reset_focus();
    bp.osk.field_rect=None;
    redirect(bp,id);
    true
}

/// Root's existing higher-priority overlays still win. B first retires the
/// keyboard, then the local editor/clear review. Never dispatch from Back.
pub(in crate::bigpicture) fn back(bp:&mut BigPicture) -> bool {
    if !bp.friend_nickname.as_ref().is_some_and(|e|e.on_page(bp)) {return false;}
    if close_keyboard(bp) {return true;}
    let mut edit=bp.friend_nickname.take().expect("current nickname editor");
    if matches!(edit.stage,Stage::Clear) {
        edit.advance(Stage::Edit);
        redirect(bp,edit.id("clear"));
        bp.friend_nickname=Some(edit);
    } else {
        redirect(bp,edit.opener);
    }
    true
}

pub(in crate::bigpicture) fn retire(bp:&mut BigPicture, app:&SteamApp, ctx:&egui::Context) {
    if bp.friend_nickname.as_ref().is_some_and(|e|
        scope(bp,app,e.scope.friend.recipient)!=Some(e.scope) || !super::super::handoff::focused(ctx)) {
        if bp.friend_nickname.take().is_some_and(|e|e.keyboard) {bp.osk.reset_focus();}
        bp.focus.take_press();
    }
}

pub(super) fn open(bp:&mut BigPicture, ui:&Ui, f:&Frame, friend: model::SteamId, opener:Id) {
    let Some(scope)=scope(bp,f.app,friend) else{return;};
    if bp.friend_nickname.is_some() {return;}
    let original=f.app.state.personas.get(&friend).and_then(|p|p.nickname.clone());
    let edit=Editor::new(scope,ui.ctx().cumulative_frame_nr(),original,opener);
    bp.osk.reset_focus();
    bp.focus.take_press();
    bp.friend_nickname=Some(edit);
    ui.ctx().request_repaint();
}

fn row(bp:&mut BigPicture, ui:&mut Ui, f:&Frame, edit:&Editor, key:&'static str,
    lane:u8, y:&mut f32, label:&str, value:&str) -> bool {
    let rect=Rect::from_min_size(pos2(f.view.left()+f.pad,*y),
        vec2((f.view.width()-2.0*f.pad).max(1.0),(52.0*f.s).max(44.0)));
    *y=rect.bottom()+8.0*f.s;
    let id=edit.id(key);
    let before=bp.focus.controller_press_on(id);
    let hit=compact_row(bp,ui,f,id,rect,icons::USER_CIRCLE,label,value);
    friend_invite_accepts(bp,ui,f,FriendInvitePresentation {scope:edit.scope.friend,
        action:(edit.instance,edit.revision,key),rect,clip:friend_action_clip(ui,f)},lane,&hit,before)
        && scope(bp,f.app,edit.scope.friend.recipient)==Some(edit.scope)
        && ui.ctx().cumulative_frame_nr()>edit.instance
}

fn note(ui:&Ui,f:&Frame,y:&mut f32,msg:&str) {
    *y=paint::wrapped(ui.painter(),pos2(f.view.left()+f.pad,*y),msg,w::font(24.0*f.s),
        f.t.text,(f.view.width()-2.0*f.pad).max(1.0),usize::MAX).bottom()+12.0*f.s;
}

fn submit(edit:&mut Editor, f:&Frame, desired: Option<String>) {
    // Do not rebase on a concurrent change or infer that an empty unknown
    // value is authoritative. The actor does the same CAS on its actual list.
    let friend=edit.scope.friend;
    if f.app.state.personas.get(&friend.recipient).is_none_or(|p|p.nickname!=edit.original)
        || desired==edit.original {
        edit.advance(Stage::Result(client::NicknameOutcome::Rejected));
        return;
    }
    let result=f.app.client.try_set_nickname(friend.owner,friend.launch,friend.recipient,
        edit.original.clone(),desired);
    edit.advance(match result {
        Some(p)=>Stage::Pending(p,Instant::now()+Duration::from_secs(15)),
        None=>Stage::Result(client::NicknameOutcome::Rejected),
    });
}

/// When open, this owns the friend body's controls: the other social actions
/// are not registered beneath a review or draft. The header remains live.
pub(super) fn draw(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,mut y:f32,top:f32) -> Option<f32> {
    let mut edit=bp.friend_nickname.take()?;
    if scope(bp,f.app,edit.scope.friend.recipient)!=Some(edit.scope) {return None;}
    let revision=edit.revision;
    edit.poll(ui.ctx());
    if edit.revision!=revision {redirect(bp,edit.id("cancel"));}
    let mut keep=true;
    match &edit.stage {
        Stage::Edit => {
            let field=edit.id("field");
            if !edit.keyboard && bp.focus.current.is_none() {bp.preferred=Some(field);}
            if row(bp,ui,f,&edit,"field",11,&mut y,t!("Nickname"),&edit.text) {
                edit.keyboard=true;
                edit.revision=edit.revision.wrapping_add(1);
                bp.osk.reset_focus();
            }
            let desired=edit.desired();
            if !edit.keyboard && desired.is_some() && desired!=edit.original {
                if row(bp,ui,f,&edit,"save",12,&mut y,t!("Save"),"") {
                    submit(&mut edit,f,desired);
                    redirect(bp,edit.id("cancel"));
                }
            }
            if !edit.keyboard && matches!(edit.stage,Stage::Edit) && edit.original.is_some() {
                if row(bp,ui,f,&edit,"clear",13,&mut y,t!("Remove nickname"),"") {
                    edit.advance(Stage::Clear);
                    redirect(bp,edit.id("cancel"));
                }
            }
            if matches!(edit.stage,Stage::Edit) && !edit.keyboard
                && row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Cancel"),"") {
                keep=false;
            }
        }
        Stage::Clear => {
            note(ui,f,&mut y,t!("Remove nickname") );
            if row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Cancel"),"") {
                edit.advance(Stage::Edit);
                redirect(bp,edit.id("clear"));
            } else if row(bp,ui,f,&edit,"confirm",15,&mut y,t!("Remove nickname"),"") {
                submit(&mut edit,f,None);
                redirect(bp,edit.id("cancel"));
            }
        }
        Stage::Pending(..) => {
            note(ui,f,&mut y,t!("Waiting for confirmation"));
            if row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Back"),"") {keep=false;}
        }
        Stage::Result(result) => {
            note(ui,f,&mut y,match result {
                client::NicknameOutcome::Observed=>t!("Saved"),
                client::NicknameOutcome::Rejected=>t!("Failed"),
                client::NicknameOutcome::Unknown=>t!("Not confirmed"),
            });
            if row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Done"),"") {keep=false;}
        }
    }
    if keep {bp.friend_nickname=Some(edit);} else {redirect(bp,edit.opener);}
    Some(y-top)
}

/// The real keyboard paints a separate field above the dock, even after the
/// header scrolls out. No other text owner is borrowed.
pub(in crate::bigpicture) fn paint_keyboard_field(bp:&BigPicture,ui:&Ui,screen:Rect,t:&ui::Theme,s:f32,now:f64) {
    let Some(edit)=bp.friend_nickname.as_ref().filter(|e|e.keyboard(bp)) else{return;};
    let keyboard_top=screen.bottom()-super::super::osk::overlay_height_for_ctx(ui.ctx(),screen,s,&bp.osk);
    let width=(820.0*s).min((screen.width()-24.0*s).max(1.0));
    let bottom=keyboard_top.max(screen.top()+1.0);
    let rect=Rect::from_min_max(pos2(screen.center().x-width/2.0,(bottom-56.0*s).max(screen.top())),
        pos2(screen.center().x+width/2.0,bottom));
    let p=ui.painter().with_clip_rect(rect);
    p.rect_filled(rect,egui::CornerRadius::ZERO,Color32::from_rgb(27,31,40));
    super::super::osk::paint_single_line_field(&p,rect.shrink(8.0*s),&edit.text,t!("Nickname"),
        w::font(18.0*s),t,now,true,bp.osk.caret,bp.osk.selected_all);
}
#[cfg(test)]
mod tests {
    use super::*;
    fn open_fixture() -> (BigPicture,Id) {
        let mut bp=BigPicture::default();
        bp.open(Page::Friend(13),1.0);
        let opener=Id::new("nickname-opener-fixture");
        let scope=Scope {friend:FriendInviteScope{owner:7,login:8,launch:9,visit:bp.page_focus_epoch,recipient:13},connection_floor:2};
        bp.friend_nickname=Some(Editor::new(scope,12,Some("旧备注 fixture".to_owned()),opener));
        (bp,opener)
    }

    #[test]
    fn w52_friend_nickname_b_closes_keyboard_then_editor_without_saving_and_returns_focus() {
        let (mut bp,opener)=open_fixture();
        assert!(bp.osk_open());
        bp.friend_nickname.as_mut().unwrap().text="new synthetic note".into();
        bp.back(2.0);
        assert!(!bp.osk_open());
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text,"new synthetic note");
        bp.back(2.0);
        assert!(bp.friend_nickname.is_none());
        assert_eq!(bp.page(),Page::Friend(13));
        assert_eq!(bp.focus.current,Some(opener));
    }

    #[test]
    fn w52_friend_nickname_clear_cancel_is_independent_and_old_visit_cannot_retarget() {
        let (mut bp,_)=open_fixture();
        assert!(close_keyboard(&mut bp));
        let edit=bp.friend_nickname.as_mut().unwrap();
        edit.text.clear();
        assert!(edit.desired().is_none()); // blank never saves via edit
        let previous=edit.id("clear");
        edit.advance(Stage::Clear);
        assert_ne!(previous,edit.id("clear"));
        bp.back(2.0);
        assert!(matches!(bp.friend_nickname.as_ref().unwrap().stage,Stage::Edit));
        assert_eq!(bp.friend_nickname.as_ref().unwrap().original.as_deref(),Some("旧备注 fixture"));
        bp.page_focus_epoch=bp.page_focus_epoch.wrapping_add(1);
        assert!(!back(&mut bp));
        assert!(!bp.osk_open());
    }
}