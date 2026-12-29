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
