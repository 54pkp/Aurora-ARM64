//! Live Community metadata only: the existing Settings controller owns the
//! typed request allocator, event matching and service cursor. Never import,
//! write, download or turn public metadata into a verified binding document.
use super::{Frame, Visit};
use crate::builtin::settings::{NativeCommunityScope, NativeCommunityPage, Settings};
use client::BindingChoice;
use std::sync::Arc;

pub(super) fn catalog_tab(choice: &BindingChoice) -> usize {
    match choice {
        BindingChoice::Template(_) | BindingChoice::Auto => 0,
        BindingChoice::Community(_) => 3,
        _ => 1,
    }
}
pub(super) fn choice_key(choice: &BindingChoice) -> String {
    // Typed identity, not the title/ordinal. This is only hashed into a local UI Id.
    serde_json::to_string(choice).unwrap_or_else(|_| format!("{choice:?}"))
}
impl super::CatalogOpener {
    pub(super) fn return_position(&self, rows: &[super::Item]) -> (Option<usize>, f32) {
        let index = super::exact_catalog_index(rows, &self.item);
        (index, if index.is_some() { self.scroll } else { 0.0 })
    }
}

impl super::Picker {
    /// A preview is opened for the controller roster on which the card was
    /// chosen. A replacement endpoint must not inherit its receiver, visible
    /// action set, confirm target or return-focus ticket, even at equal count.
    pub(super) fn retire_catalog_device_preview(&mut self) {
        use super::View;
        self.return_catalog = None;
        let Some(opener) = self.catalog_opener.take() else { return };
        if !matches!(self.view, View::Loading | View::Preview | View::Confirm
            | View::Verified | View::CachedCommunity | View::Failed) { return; }
        self.choose_tab = opener.tab;
        self.document = None;
        self.selection.preview = None;
        self.return_choice = None;
        self.notice = None;
        self.summary_set = 0;
        self.catalog_refresh_pending = true;
        self.switch(View::Templates); // drops the old request receiver before poll
    }
}

pub(super) struct LiveBrowse {
    scope: NativeCommunityScope,
    token: Arc<()>,
    pub(super) failed: bool,
}
impl LiveBrowse {
    fn current_scope(f: &Frame, visit: Visit) -> NativeCommunityScope {
        NativeCommunityScope { owner: visit.owner, app: visit.game, login: f.app.state.launch_epoch,
            ui_login: f.app.qam_identity_epochs().0, visit: visit.opened }
    }
    pub(super) fn current(&self, f: &Frame, visit: Visit) -> bool {
        self.scope == Self::current_scope(f, visit) && f.app.state.online()
            && f.app.state.phase == client::state::Phase::LoggedIn
    }
    pub(super) fn new(f: &Frame, visit: Visit) -> Self {
        Self { scope: Self::current_scope(f, visit), token: Arc::new(()), failed: false }
    }
    fn via<R>(&self, f: &mut Frame, visit: Visit,
        op: impl FnOnce(&mut Settings, &mut extensions::Ctx<'_>) -> R) -> Option<R> {
        if !self.current(f, visit) { return None; }
        let app = &mut *f.app;
        let env = extensions::Env { state: &app.state, local: &app.local, theme: &app.prefs.theme,
            zoom: app.prefs.zoom, client: &app.client, actions: f.actions };
        app.registry.with_ext::<Settings, _>("settings", env, |settings, ctx| {
            (ctx.state.steam_id == self.scope.owner && ctx.state.online())
                .then(|| op(settings, ctx))
        }).flatten()
    }
    pub(super) fn snapshot(&self, f: &mut Frame, visit: Visit) -> Option<NativeCommunityPage> {
        self.via(f, visit, |settings, ctx| settings.native_community_snapshot(ctx.state, self.scope, &self.token)).flatten()
    }
    pub(super) fn request(&mut self, f: &mut Frame, visit: Visit, first: bool) -> bool {
        let accepted = self.via(f, visit, |settings, ctx| settings.native_community_request(ctx, self.scope, &self.token, first))
            .unwrap_or(false);
        self.failed = !accepted;
        accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w52_catalog_return_restores_only_the_exact_current_item() {
        use super::super::{CatalogOpener, Item};
        let item = Item { choice: BindingChoice::Community(42), title: "Twin".into(), kind: "pad".into() };
        let other = Item { choice: BindingChoice::Community(43), ..item.clone() };
        let replaced = Item { kind: "changed".into(), ..item.clone() };
        let opener = CatalogOpener { item: item.clone(), visit: Visit { owner: 1, game: 9, opened: 2 },
            login: (3, 4), tab: 3, scroll: 120.0 };
        assert_eq!(opener.return_position(&[other.clone(), item.clone()]), (Some(1), 120.0));
        assert_eq!(opener.return_position(&[other]), (None, 0.0));
        assert_eq!(opener.return_position(&[replaced]), (None, 0.0));
        assert_eq!(opener.return_position(&[item.clone(), item]), (None, 0.0));
    }

    #[test]
    fn w52_queued_template_doc_and_action_set_cannot_follow_replacement_device() {
        use super::super::{CalDevice, CatalogOpener, Item, LayoutDocument, Picker, Preview, Reply, View};
        let device = CalDevice { id: "fixture".into(), name: "Offline".into(), backend: "SDL3",
            vendor: 1, product: 2, slot: Some(0), transport: client::ConnectionKind::Unknown, key: "fixture".into() };
        let old = vec![(device.clone(), Some(7))];
        let replacement = vec![(device, Some(8))];
        let item = Item { choice: BindingChoice::Community(21), title: "First".into(), kind: "pad".into() };
        let visit = Visit { owner: 1, game: 9, opened: 2 };
        for view in [View::Loading, View::Preview, View::CachedCommunity, View::Confirm, View::Verified] {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut picker = Picker { view, pads: Some(1), input_roster: Some(Some(old.clone())),
                catalog_opener: Some(CatalogOpener { item: item.clone(), visit, login: (3, 4), tab: 3, scroll: 90.0 }),
                pending: Some(rx), summary_set: 2, ..Default::default() };
            picker.selection.bind(visit, &BindingChoice::Auto);
            picker.selection.items = vec![item.clone()];
            assert!(picker.selection.select(0));
            if view != View::Loading { picker.document = Some(Preview::new(LayoutDocument::automatic())); }
            assert!(!picker.sync_device_roster(1, Some(old.clone())));
            assert_eq!(picker.summary_set, 2);
            assert!(picker.view == view && picker.pending.is_some() && picker.catalog_opener.is_some());
            assert!(tx.send(Reply::Document(Some(Preview::new(LayoutDocument::automatic())))).is_ok());
            assert!(picker.sync_device_roster(1, Some(replacement.clone())));
            picker.poll();
            assert!(picker.view == View::Templates && picker.catalog_refresh_pending);
            assert_eq!((picker.choose_tab, picker.summary_set), (3, 0));
            assert!(picker.pending.is_none() && picker.document.is_none() && picker.selection.preview.is_none());
            assert!(picker.preview_origin.is_none() && picker.verified_preview_document.is_none());
            assert!(picker.catalog_opener.is_none() && picker.return_catalog.is_none());
            assert!(tx.send(Reply::Checked(true)).is_err());
            assert!(!picker.selection.commit(visit, &BindingChoice::Auto, |_| panic!("no implicit Apply")));
        }
    }

    #[test]
    fn w52_catalog_real_templates_and_custom_are_not_descriptive_snapshots() {
        for template in client::BuiltInTemplate::ALL {
            let choice = BindingChoice::Template(client::TemplateChoice::BuiltIn(template));
            assert_eq!(catalog_tab(&choice), 0);
            assert_ne!(choice_key(&choice), choice_key(&BindingChoice::Auto));
        }
        let installed = BindingChoice::Template(client::TemplateChoice::Installed(
            client::TemplateFileName::try_from("same-title.vdf".to_owned()).unwrap()));
        assert_eq!(catalog_tab(&installed), 0);
        assert_ne!(choice_key(&installed), choice_key(&BindingChoice::Template(
            client::TemplateChoice::BuiltIn(client::BuiltInTemplate::Gamepad))));
        let custom = BindingChoice::Custom(client::LayoutId::try_from("a".repeat(32)).unwrap());
        assert_eq!(catalog_tab(&custom), 1);
        assert_ne!(choice_key(&custom), choice_key(&installed));
        assert_eq!(catalog_tab(&BindingChoice::Community(40)), 3);
        assert_ne!(choice_key(&BindingChoice::Community(40)), choice_key(&BindingChoice::Community(41)));
    }
}
