//! Local, selection-scoped cursor preferences. No runtime activation or
//! network producer is involved. All I/O targets the selected managed Custom.
use super::*;
use crate::pads::NativeEndpoint;
use vdf::controller::{CursorActionSets, CursorVisibility};

pub(super) fn custom_file(root: &Path, account: u32, app: AppId, choice: &BindingChoice)
    -> Result<(storage::Directory, String), String> {
    let BindingChoice::Custom(id) = choice else {
        return Err("only an existing private custom layout is writable".into());
    };
    if account == 0 || app == 0 { return Err("invalid layout owner or game".into()); }
    let dir = storage::Directory::open(root, &["controller-bindings", &account.to_string(),
        &app.to_string(), "custom"], false).map_err(|e| e.to_string())?;
    Ok((dir, format!("{}.vdf", id.0)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin<E> { owner: u64, login: u64, app: AppId, endpoint: E }

impl<E: PartialEq> Origin<E> {
    fn matches(&self, owner: u64, login: u64, app: AppId, endpoint: &E) -> bool {
        self.owner != 0 && model::account_id(self.owner) != 0 && self.login != 0 && self.app != 0
            && (self.owner, self.login, self.app) == (owner, login, app) && &self.endpoint == endpoint
    }
}

#[derive(Clone, Debug)]
struct Version { choice: BindingChoice, revision: u64, digest: String }

/// Exact local readback. Keep the original ticket until the click; supply
/// the independently current actor, app and selected endpoint on every edit.
#[derive(Clone, Debug)]
pub struct CustomCursorOptions {
    origin: Origin<NativeEndpoint>,
    ticket: InspectionTicket,
    version: Version,
    options: CursorActionSets,
}

// This same fence serves opening, writing and post-write disk readback. The
// inspection-book guard prevents an actor/login/app switch during the edit;
// the current native roster is checked again inside the original byte CAS.
fn admitted_ticket<'a, E>(book: &'a InspectionBook, origin: &Origin<E>, version: &Version,
    expected: Option<&InspectionTicket>) -> Option<&'a InspectionTicket> {
    book.latest.as_ref().filter(|t| book.current(t) &&
        (t.owner, t.login, t.app) == (origin.owner, origin.login, origin.app)
        && t.choice == version.choice && expected.is_none_or(|seen| seen == *t))
}

fn with_scope<T>(origin: &Origin<NativeEndpoint>, version: &Version, expected: Option<&InspectionTicket>,
    use_file: impl FnOnce(&storage::Directory, &str, &dyn Fn() -> bool) -> Result<T, String>
) -> Result<(InspectionTicket, T), String> {
    if !origin.matches(origin.owner, origin.login, origin.app, &origin.endpoint)
        || !matches!(version.choice, BindingChoice::Custom(_)) {
        return Err("cursor options require a current private Custom layout".into());
    }
    let book = inspection_book().lock().map_err(|_| "controller session unavailable")?;
    let ticket = admitted_ticket(&book, origin, version, expected)
        .ok_or("controller editor session changed; reopen the editor")?;
    let live = || crate::pads::scoped_native_editor_scope(origin.owner, origin.login, origin.app,
        &version.choice, &version.digest, &ticket.install_dir, &origin.endpoint).is_some();
    if !live() { return Err("controller endpoint changed or unavailable".into()); }
    let (dir, name) = custom_file(&crate::store::config_dir(), model::account_id(origin.owner),
        origin.app, &version.choice)?;
    Ok((ticket.clone(), use_file(&dir, &name, &live)?))
}

fn read_selected(
    selection: &Mutex<Selections>, account: u32, app: AppId, version: &Version,
    current: &dyn Fn() -> bool, read: impl Fn() -> Result<String, String>,
) -> Result<CursorActionSets, String> {
    // Do not canonicalize, create or rewrite anything on a read. Check the
    // selection before and after I/O and the canonical digest of the same doc.
    let selected = || selection.lock().is_ok_and(|s|
        s.choices.get(&app) == Some(&version.choice) &&
        s.revisions.get(&app).copied().unwrap_or(0) == version.revision);
    if account == 0 || app == 0 || !matches!(version.choice, BindingChoice::Custom(_))
        || !current() || !selected() { return Err("cursor option scope changed".into()); }
    let raw = read()?;
    let doc = LayoutDocument::parse(&raw).map_err(|e| e.to_string())?;
    if layout_sha256(&doc) != version.digest { return Err("cursor layout changed".into()); }
    let options = doc.cursor_action_sets().map_err(str::to_owned)?;
    if read()? != raw || !selected() || !current() { return Err("cursor layout or scope changed".into()); }
    Ok(options)
}

fn edit_selected(
    selections: &Mutex<Selections>, account: u32, app: AppId, version: &Version,
    current: &dyn Fn() -> bool, read: impl Fn() -> Result<String, String>,
    replace: impl FnOnce(&str, &[u8]) -> Result<(), String>, side: CursorVisibility, key: Option<&str>,
) -> Result<(u64, String, CursorActionSets), String> {
    ActionSetSummary::edit_custom_set_cas(selections, account, app, version.revision, &version.choice,
        &version.digest, current, read, replace, |doc| {
            doc.set_cursor_action_set(side, key)?;
            doc.cursor_action_sets()
        })
}

impl ActionSetSummary {
    /// Open from the current editor's measured owner/login, endpoint and
    /// displayed selection revision/digest; never opens a Steam source VDF.
    pub fn custom_cursor_options(owner: u64, login: u64, app: AppId, endpoint: &NativeEndpoint,
        choice: &BindingChoice, revision: u64, digest: &str) -> Result<CustomCursorOptions, String> {
        let origin = Origin {owner, login, app, endpoint: endpoint.clone()};
        let version = Version {choice: choice.clone(), revision, digest: digest.to_owned()};
        CustomCursorOptions::open(origin, version, None)
    }
}

impl CustomCursorOptions {
    fn open(origin: Origin<NativeEndpoint>, version: Version, expected: Option<&InspectionTicket>) -> Result<Self, String> {
        let (ticket, options) = with_scope(&origin, &version, expected, |dir, name, current|
            read_selected(bindings_lock(), model::account_id(origin.owner), origin.app, &version, current,
                || dir.read(name).map_err(|e| e.to_string())))?;
        Ok(Self {origin, ticket, version, options})
    }

    pub fn visible(&self) -> Option<&str> { self.options.visible.as_deref() }
    pub fn hidden(&self) -> Option<&str> { self.options.hidden.as_deref() }
    pub fn revision(&self) -> u64 { self.version.revision }
    pub fn digest(&self) -> &str { &self.version.digest }

    pub fn save_visible(&self, owner: u64, login: u64, app: AppId, endpoint: &NativeEndpoint,
        target: Option<&str>) -> Result<Self, String> {
        self.save(owner, login, app, endpoint, CursorVisibility::Visible, target)
    }
    pub fn save_hidden(&self, owner: u64, login: u64, app: AppId, endpoint: &NativeEndpoint,
        target: Option<&str>) -> Result<Self, String> {
        self.save(owner, login, app, endpoint, CursorVisibility::Hidden, target)
    }
    fn save(&self, owner: u64, login: u64, app: AppId, endpoint: &NativeEndpoint,
        side: CursorVisibility, key: Option<&str>) -> Result<Self, String> {
        if !self.origin.matches(owner, login, app, endpoint) {
            return Err("cursor editor owner, game or selected endpoint changed".into());
        }
        let account = model::account_id(owner);
        let (_, (revision, digest, expected)) = with_scope(&self.origin, &self.version, Some(&self.ticket), |dir, name, current|
            edit_selected(bindings_lock(), account, app, &self.version, current,
                || dir.read(name).map_err(|e| e.to_string()),
                |old, bytes| dir.replace_checked(name, old, bytes).map_err(|e| e.to_string()),
                side, key))?;
        if revision != self.version.revision { crate::preferences_changed(); }
        // Reopen the specific file after publication. Never roll back over a
        // later writer or turn a stale readback into a success receipt.
        let result = Self::open(self.origin.clone(), Version { choice:self.version.choice.clone(), revision, digest },
            Some(&self.ticket))
            .map_err(|e| format!("local cursor edit checked; current readback unavailable: {e}"))?;
        if result.options != expected { return Err("local cursor option readback differs".into()); }
        Ok(result)
    }
}

#[cfg(test)]
mod w52_cursor_scope_tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use CursorVisibility::{Hidden, Visible};

    struct Memory {
        raw: RefCell<String>,
        writes: Cell<usize>,
        selections: Mutex<Selections>,
        choice: BindingChoice,
    }
    impl Memory {
        fn new() -> Self {
            let choice = BindingChoice::Custom(LayoutId::try_from("1".repeat(32)).unwrap());
            let mut selections = Selections::default();
            selections.choices.insert(91, choice.clone());
            Self {
                raw: RefCell::new(r#""controller_mappings" {
                    "preset" { "id" "0" "name" "First" }
                    "preset" { "id" "1" "name" "Second" }
                    "vendor" "left" "vendor" "right" }"#.into()),
                writes: Cell::new(0), selections: Mutex::new(selections), choice,
            }
        }
        fn version(&self, revision: u64) -> Version {
            let doc = LayoutDocument::parse(&self.raw.borrow()).unwrap();
            Version {choice: self.choice.clone(), revision, digest: layout_sha256(&doc)}
        }
        fn read(&self) -> Result<String,String> { Ok(self.raw.borrow().clone()) }
        fn replace(&self, old: &str, new: &[u8]) -> Result<(),String> {
            let mut raw = self.raw.borrow_mut();
            if raw.as_str() != old {return Err("conflict".into());}
            *raw = std::str::from_utf8(new).unwrap().to_owned();
            self.writes.set(self.writes.get()+1);
            Ok(())
        }
        fn edit(&self, version: &Version, side: CursorVisibility, key: Option<&str>)
            -> Result<(u64,String,CursorActionSets),String> {
            edit_selected(&self.selections,7,91,version,&|| true,|| self.read(),
                |old, new| self.replace(old,new), side,key)
        }
    }

    #[test]
    fn w52_cursor_private_memory_read_cas_reload_noop_and_selection_aba() {
        let f = Memory::new();
        let v0 = f.version(0);
        let read = |version: &Version| read_selected(&f.selections,7,91,version,&|| true,|| f.read());
        assert_eq!(read(&v0).unwrap(),CursorActionSets::default());
        assert_eq!(f.edit(&v0,Hidden,None).unwrap().0,0);
        assert_eq!(f.writes.get(),0); // original formatting untouched
        let (rev,digest,saved)=f.edit(&v0,Visible,Some("Second")).unwrap();
        let v1=Version{revision:rev,digest,choice:f.choice.clone()};
        assert_eq!((rev,saved.target(Visible),saved.target(Hidden)),(1,Some("Second"),None));
        assert_eq!(read(&v1).unwrap(),saved);
        assert!(read(&v0).is_err());
        assert!(f.edit(&v0,Hidden,Some("First")).is_err());
        let (rev,digest,saved)=f.edit(&v1,Hidden,Some("First")).unwrap();
        let v2=Version{revision:rev,digest,choice:f.choice.clone()};
        assert_eq!(read(&v2).unwrap(),saved);
        assert_eq!((saved.target(Visible),saved.target(Hidden)),(Some("Second"),Some("First")));
        assert_eq!(f.edit(&v2,Visible,Some("Second")).unwrap().0,2);
        assert_eq!(f.writes.get(),2);
        let raw=f.read().unwrap();
        let template=BindingChoice::Template(TemplateChoice::BuiltIn(BuiltInTemplate::Gamepad));
        update_selection(&mut f.selections.lock().unwrap(),91,template.clone());
        assert!(read(&v2).is_err());
        assert!(f.edit(&v2,Hidden,None).is_err());
        let template_version=Version{choice:template,revision:3,digest:v2.digest.clone()};
        assert!(read(&template_version).is_err());
        assert!(f.edit(&template_version,Visible,None).is_err());
        update_selection(&mut f.selections.lock().unwrap(),91,f.choice.clone());
        assert!(f.edit(&v2,Visible,None).is_err());
        assert_eq!(f.read().unwrap(),raw);
        assert_eq!(f.writes.get(),2);
    }

    #[test]
    fn w52_cursor_replaced_inspection_and_session_retirement_are_not_a_current_origin() {
        let f=Memory::new();
        let version=f.version(0);
        let origin=Origin{owner:model::account_to_steam_id(7),login:15,app:91,endpoint:("pad",8)};
        let original=InspectionTicket{owner:origin.owner,login:15,app:91,request:1,
            steam_root:"synthetic-root".into(),install_dir:"copy-one".into(),
            choice:f.choice.clone(),revision:0,preferences:0};
        let mut book=InspectionBook::default();
        assert!(admitted_ticket(&book,&origin,&version,None).is_none());
        assert!(book.register(original.clone()));
        assert_eq!(admitted_ticket(&book,&origin,&version,None),Some(&original));
        let newer=InspectionTicket{request:2,install_dir:"copy-two".into(),..original.clone()};
        assert!(book.register(newer.clone()));
        assert!(admitted_ticket(&book,&origin,&version,Some(&original)).is_none());
        assert_eq!(admitted_ticket(&book,&origin,&version,Some(&newer)),Some(&newer));
        book.retire(origin.owner,origin.login);
        assert!(admitted_ticket(&book,&origin,&version,Some(&newer)).is_none());
    }

    #[test]
    fn w52_cursor_owner_app_endpoint_scope_and_late_failure_never_publish() {
        let owner=model::account_to_steam_id(7);
        let endpoint=("synthetic-roster",5);
        let origin=Origin{owner,login:12,app:91,endpoint};
        assert!(origin.matches(owner,12,91,&endpoint));
        assert!(!origin.matches(model::account_to_steam_id(9),12,91,&endpoint));
        assert!(!origin.matches(owner,13,91,&endpoint));
        assert!(!origin.matches(owner,12,92,&endpoint));
        assert!(!origin.matches(owner,12,91,&("synthetic-roster",6)));
        assert!(!origin.matches(owner,12,91,&("other-roster",5)));
        let f=Memory::new();
        let v=f.version(0);
        let before=f.read().unwrap();
        let checks=Cell::new(0);
        let drops_before_publish=|| { let n=checks.get(); checks.set(n+1); n==0 };
        assert!(edit_selected(&f.selections,7,91,&v,&drops_before_publish,||f.read(),
            |old,new|f.replace(old,new),Hidden,Some("First")).is_err());
        assert!(f.edit(&v,Hidden,Some("Missing")).is_err());
        assert!(edit_selected(&f.selections,7,91,&v,&||true,||f.read(),
            |_,_| Err("disk refused replacement".into()),Visible,Some("First")).is_err());
        let wrong_digest=Version{digest:"a".repeat(64),..v.clone()};
        assert!(f.edit(&wrong_digest,Hidden,Some("First")).is_err());
        assert_eq!(f.read().unwrap(),before);
        assert_eq!(f.writes.get(),0);
        assert_eq!(f.selections.lock().unwrap().revisions.get(&91),None);

        // Another writer changes *only the raw encoding* between draft and
        // publication. A matching parsed digest is not permission to overwrite it.
        let changed=format!("{before}\n ");
        let result=edit_selected(&f.selections,7,91,&v,&||true,||f.read(),|old,new|{
            *f.raw.borrow_mut()=changed.clone();
            f.replace(old,new)
        },Hidden,Some("First"));
        assert!(result.is_err());
        assert_eq!(f.read().unwrap(),changed);
        assert_eq!(f.writes.get(),0);
        assert_eq!(f.selections.lock().unwrap().revisions.get(&91),None);

        // Reject an observation if the file changes between the two reads.
        let n=Cell::new(false);
        assert!(read_selected(&f.selections,7,91,&v,&||true,|| {
            Ok(if n.replace(true) {before.clone()} else {changed.clone()})
        }).is_err());
    }
}
