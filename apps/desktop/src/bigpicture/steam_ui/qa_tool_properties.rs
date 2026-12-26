//! Private, fixed-target painter evidence. Never attests an input, a swap or physical scanout.
use super::{AppId, BigPicture, Focus, GamePropertiesTab, Id, Rect, Ui};
use egui::{Context, LayerId, Shape, ViewportId};
use std::path::Path;

pub(super) const TARGET: AppId = 3029110;

fn admitted() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        client::store::qa_transfers_active()
            && std::env::var_os("AURORA_QA_PRESENT").as_deref() == Some(std::ffi::OsStr::new("1"))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        false
    }
}

pub(super) fn enabled(app: AppId) -> bool {
    app == TARGET && admitted()
}

pub(super) fn clear(bp: &BigPicture, ui: &Ui) -> bool {
    bp.active
        && bp.is_steam_skin()
        && !bp.in_game()
        && !bp.is_deck_preview()
        && !bp.is_lock_screen_active()
        && !bp.chat_input_blocked
        && !bp.guide_chord_sheet
        && !bp.top_level_motion.sliding
        && !bp.pin_modal_open()
        && !bp.activate_product.is_open()
        && !bp.cloud_conflict.is_open()
        && bp.shortcut_picker.is_none()
        && bp.library_filter_drawer.is_none()
        && !bp.launch_dialog
        && bp.quick_access.is_none()
        && bp.menu.is_none()
        && !bp.osk_open()
        && super::super::super::qa_state::may_capture(bp)
        && super::super::super::handoff::focused(ui.ctx())
        && visible(ui)
}
fn visible(ui: &Ui) -> bool {
    ui.ctx().viewport_id() == ViewportId::ROOT
        && !ui.ctx().will_discard()
        && ui.is_visible()
        && ui.is_enabled()
        && ui.opacity() >= 0.999
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Action {
    GearProperties,
    GearOther,
    TabInstalled,
    TabOther,
    Browse,
    Verify,
}
impl Action {
    fn token(self) -> &'static str {
        match self {
            Self::GearProperties => "properties",
            Self::GearOther => "other",
            Self::TabInstalled => "installed_tab",
            Self::TabOther => "other_tab",
            Self::Browse => "browse",
            Self::Verify => "verify",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Phase {
    Gear,
    Properties,
    Installed,
}
impl Phase {
    fn token(self) -> &'static str {
        match self {
            Self::Gear => "gear",
            Self::Properties => "properties",
            Self::Installed => "installed",
        }
    }
    fn accepts(self, a: Action) -> bool {
        match self {
            Self::Gear => matches!(a, Action::GearProperties | Action::GearOther),
            Self::Properties => matches!(a, Action::TabOther),
            Self::Installed => matches!(a, Action::TabInstalled | Action::Browse | Action::Verify),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct CopyProof {
    installed_match: bool,
    primary_library: bool,
}
fn exact(a: &Path, b: &Path) -> bool {
    a.as_os_str() == b.as_os_str()
}
fn absolute(p: &Path) -> bool {
    p.is_absolute()
        && p.components().all(|v| {
            !matches!(
                v,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
}
fn copy_proof(
    app: AppId,
    selected: &model::InstalledGame,
    root: &Path,
    roots: &[std::path::PathBuf],
    records: &[model::InstalledGame],
    complete: bool,
) -> Option<CopyProof> {
    if app != TARGET
        || selected.app_id != app
        || !complete
        || !absolute(root)
        || !absolute(&selected.library)
        || !absolute(&selected.install_dir)
        || !selected
            .install_dir
            .starts_with(selected.library.join("steamapps").join("common"))
        || !matches!(selected.state, model::InstallState::Installed)
        || roots.iter().filter(|r| exact(r, root)).count() != 1
        || roots.iter().filter(|r| exact(r, &selected.library)).count() != 1
    {
        return None;
    }
    let mut found = records.iter().filter(|g| g.app_id == app);
    let g = found.next()?;
    let installed_match = exact(&g.library, &selected.library)
        && exact(&g.install_dir, &selected.install_dir)
        && matches!(g.state, model::InstallState::Installed);
    if !installed_match || found.next().is_some() {
        return None;
    }
    Some(CopyProof {
        installed_match,
        primary_library: exact(&g.library, root),
    })
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn selected(
    app: AppId,
    g: &model::InstalledGame,
    local: &local::LocalState,
) -> Option<CopyProof> {
    copy_proof(
        app,
        g,
        &local.steam_root,
        &local.libraries,
        &local.installations,
        local.incomplete_scans.is_empty(),
    )
}

fn key() -> Id {
    Id::unique("w123-private-tool-properties")
}
pub(super) fn gear_visit(bp: &BigPicture, ui: &Ui, app: AppId, opened: f64) {
    if enabled(app) && clear(bp, ui) && bp.page() == super::Page::Game(app) {
        let ctx = ui.ctx();
        let pass = ctx.cumulative_pass_nr();
        ctx.data_mut(|d| {
            d.insert_temp(
                key().with("gear"),
                (pass, bp.page_focus_epoch, opened.to_bits()),
            )
        });
    }
}
pub(super) fn gear_scope(ctx: &Context, opened: f64) -> Option<(u64, u64)> {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, u64, u64)>(key().with("gear")))
        .filter(|p| p.0 == pass && p.2 == opened.to_bits())
        .map(|p| (p.1, p.2))
}

#[derive(Clone, Copy)]
struct Mark {
    pass: u64,
    layer: LayerId,
    id: Id,
    index: usize,
    end: usize,
    rect: Rect,
    ink: Rect,
    action: Action,
}
pub(super) struct Cursor(usize);
impl Cursor {
    pub(super) fn start(ui: &Ui, app: AppId, focused: bool) -> Option<Self> {
        if !focused || !enabled(app) || !visible(ui) {
            return None;
        }
        Some(Self(ui.ctx().graphics(|g| {
            g.get(ui.layer_id()).map_or(0, |p| p.next_idx().0)
        })))
    }
    pub(super) fn finish(self, ui: &Ui, id: Id, rect: Rect, clip: Rect, action: Action) {
        let ctx = ui.ctx();
        if !rect.is_finite()
            || !rect.is_positive()
            || !clip
                .intersect(ui.clip_rect())
                .intersect(ctx.content_rect())
                .contains_rect(rect)
        {
            return;
        }
        let pass = ctx.cumulative_pass_nr();
        let layer = ui.layer_id();
        let mark = ctx.graphics(|g| {
            let p = g.get(layer)?;
            let (index, ink) = p
                .all_entries()
                .enumerate()
                .skip(self.0)
                .find_map(|(idx, e)| {
                    let Shape::Text(t) = &e.shape else {
                        return None;
                    };
                    let ink = e.shape.visual_bounding_rect();
                    (t.galley.num_vertices != 0
                        && t.opacity_factor > 0.
                        && ink.is_finite()
                        && ink.is_positive()
                        && rect.contains_rect(ink)
                        && e.clip_rect.contains_rect(ink)
                        && e.transform_after_tessellation == egui::emath::TSTransform::IDENTITY)
                        .then_some((idx, ink))
                })?;
            Some(Mark {
                pass,
                layer,
                id,
                index,
                end: p.next_idx().0,
                rect,
                ink,
                action,
            })
        });
        if let Some(mark) = mark {
            ctx.data_mut(|d| d.insert_temp(key().with("paint"), Some(mark)));
        }
    }
}
pub(super) fn tab_action(t: GamePropertiesTab) -> Action {
    if t == GamePropertiesTab::InstalledFiles {
        Action::TabInstalled
    } else {
        Action::TabOther
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct State {
    visit: (u64, u64),
    phase: Phase,
    action: Action,
    copy: Option<CopyProof>,
}
fn edge(last: Option<(u64, State)>, frame: u64, current: State) -> bool {
    !last.is_some_and(|(n, v)| v == current && (n == frame || n.checked_add(1) == Some(frame)))
}
fn unblocked(ctx: &Context, m: Mark) -> bool {
    let Some(r) = ctx.read_response(m.id) else {
        return false;
    };
    if !r.enabled()
        || r.layer_id != m.layer
        || !r.interact_rect.contains_rect(m.rect)
        || ctx
            .layer_transform_to_global(m.layer)
            .is_some_and(|t| t != egui::emath::TSTransform::IDENTITY)
    {
        return false;
    }
    let layers: Vec<_> = ctx.memory(|mem| mem.layer_ids().collect());
    let Some(at) = layers.iter().position(|l| *l == m.layer) else {
        return false;
    };
    let mut known = layers.clone();
    if !known.contains(&LayerId::debug()) {
        known.push(LayerId::debug());
    }
    let upper: Vec<_> = known
        .iter()
        .enumerate()
        .filter(|(i, layer)| {
            layer.order > m.layer.order || (layer.order == m.layer.order && *i > at)
        })
        .map(|(_, l)| (*l, ctx.layer_transform_to_global(*l).unwrap_or_default()))
        .collect();
    ctx.graphics(|g| {
        // Egui also drains unregistered paint lists *after* registered areas of that
        // order. Their ordering/transform isn't attributable here: reject the pass.
        // Only inspect a clone, and only on this private fixed-target observation.
        let known_len: usize = known
            .iter()
            .filter_map(|l| g.get(*l))
            .map(|p| p.next_idx().0)
            .sum();
        if g.clone().drain(&layers, &Default::default()).len() != known_len {
            return false;
        }
        let Some(p) = g.get(m.layer) else {
            return false;
        };
        let Some(e) = p.all_entries().nth(m.index) else {
            return false;
        };
        if !matches!(&e.shape,Shape::Text(t) if t.galley.num_vertices != 0 && t.opacity_factor > 0.)
            || e.shape.visual_bounding_rect() != m.ink
            || !e.clip_rect.contains_rect(m.ink)
            || e.transform_after_tessellation != egui::emath::TSTransform::IDENTITY
        {
            return false;
        }
        let overlap = |e: &egui::epaint::ClippedShape, t: egui::emath::TSTransform| {
            let r = e.transform_after_tessellation * e.shape.visual_bounding_rect();
            !matches!(e.shape, Shape::Noop)
                && (t * r.intersect(e.clip_rect))
                    .intersect(m.rect)
                    .is_positive()
        };
        !p.all_entries()
            .skip(m.end)
            .any(|e| overlap(e, egui::emath::TSTransform::IDENTITY))
            && !upper.iter().any(|(l, t)| {
                g.get(*l)
                    .is_some_and(|p| p.all_entries().any(|e| overlap(e, *t)))
            })
    })
}
pub(super) fn stage(
    ui: &Ui,
    focus: &Focus,
    visit: (u64, u64),
    phase: Phase,
    copy: Option<CopyProof>,
) {
    let ctx = ui.ctx();
    let pass = ctx.cumulative_pass_nr();
    let Some(mark) = ctx
        .data_mut(|d| d.remove_temp::<Option<Mark>>(key().with("paint")).flatten())
        .filter(|m| {
            m.pass == pass
                && m.layer == ui.layer_id()
                && Some(m.id) == focus.current
                && focus.focused().is_some_and(|(r, _)| r == m.rect)
                && phase.accepts(m.action)
        })
    else {
        return;
    };
    if !visible(ui) || (phase != Phase::Gear && copy.is_none()) {
        return;
    }
    let state = State {
        visit,
        phase,
        action: mark.action,
        copy,
    };
    let install = ctx.data_mut(|d| {
        d.insert_temp(key().with("pending"), Some((mark, state)));
        if d.get_temp::<bool>(key()).unwrap_or(false) {
            return false;
        }
        d.insert_temp(key(), true);
        true
    });
    if install {
        ctx.on_end_pass("private-tool-properties", std::sync::Arc::new(finish_pass));
    }
}

fn current_root(view: ViewportId, discard: bool, current: u64, candidate: u64) -> bool {
    view == ViewportId::ROOT && !discard && current == candidate
}

fn finish_pass(ui: &mut Ui) {
    let ctx = ui.ctx();
    if ctx.viewport_id() != ViewportId::ROOT {
        return;
    }
    let Some((m, state)) = ctx.data_mut(|d| {
        d.remove_temp::<Option<(Mark, State)>>(key().with("pending"))
            .flatten()
    }) else {
        return;
    };
    let pass = ctx.cumulative_pass_nr();
    if !admitted()
        || !current_root(ctx.viewport_id(), ctx.will_discard(), pass, m.pass)
        || !super::super::super::handoff::focused(ctx)
        || !unblocked(ctx, m)
    {
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    let changed = ctx.data_mut(|d| {
        let k = key().with("retained");
        let old = d.get_temp::<(u64, State)>(k);
        d.insert_temp(k, (frame, state));
        edge(old, frame, state)
    });
    if changed {
        tracing::info!(
            target: "aurora::qa_local_tool", pid = std::process::id(), egui_pass = pass,
            phase = state.phase.token(), focused_action = state.action.token(),
            installed_match = state.copy.map(|v| v.installed_match),
            primary_library_match = state.copy.map(|v| v.primary_library), "QA_TOOL_PROPERTIES"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rows(root: &Path) -> model::InstalledGame {
        model::InstalledGame {
            app_id: TARGET,
            name: String::new(),
            library: root.into(),
            install_dir: root.join("steamapps/common/fixture"),
            size_on_disk: 0,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: Some(0),
            state: model::InstallState::Installed,
        }
    }
    #[test]
    fn w123_properties_record_not_root_fallback() {
        let root = std::env::current_dir().unwrap().join("primary");
        let alt = root.with_file_name("secondary");
        let roots = vec![root.clone(), alt.clone()];
        let a = rows(&root);
        let b = rows(&alt);
        assert_eq!(
            copy_proof(TARGET, &a, &root, &roots, &[a.clone()], true),
            Some(CopyProof {
                installed_match: true,
                primary_library: true
            })
        );
        assert_eq!(
            copy_proof(TARGET, &b, &root, &roots, &[b.clone()], true),
            Some(CopyProof {
                installed_match: true,
                primary_library: false
            })
        );
        for bad in [vec![], vec![a.clone(), b.clone()], vec![b.clone()]] {
            assert!(copy_proof(TARGET, &a, &root, &roots, &bad, true).is_none());
        }
        assert!(copy_proof(0, &a, &root, &roots, &[a.clone()], true).is_none());
        assert!(copy_proof(TARGET, &a, &root, &roots, &[a.clone()], false).is_none());
        let mut stale = a.clone();
        stale.install_dir.push("other");
        assert!(copy_proof(TARGET, &a, &root, &roots, &[stale], true).is_none());
        assert!(copy_proof(TARGET, &a, &root, &[], &[a.clone()], true).is_none());
    }
    #[test]
    fn w123_properties_retained_root_only() {
        assert!(current_root(ViewportId::ROOT, false, 42, 42));
        assert!(!current_root(ViewportId::ROOT, true, 42, 42));
        assert!(!current_root(ViewportId::ROOT, false, 42, 41));
        assert!(!current_root(
            ViewportId::from_hash_of("aux"),
            false,
            42,
            42
        ));
    }
    #[test]
    fn w123_properties_edges_and_phase_binding() {
        let s = State {
            visit: (1, 3),
            phase: Phase::Gear,
            action: Action::GearProperties,
            copy: None,
        };
        assert!(edge(None, 11, s));
        assert!(!edge(Some((10, s)), 11, s));
        assert!(!edge(Some((11, s)), 11, s));
        assert!(edge(Some((9, s)), 11, s));
        assert!(edge(Some((10, s)), 11, State { visit: (2, 3), ..s }));
        assert!(!Phase::Gear.accepts(Action::Verify));
        assert!(!Phase::Properties.accepts(Action::GearOther));
        assert!(Phase::Installed.accepts(Action::TabInstalled));
        assert!(Phase::Installed.accepts(Action::Verify));
    }
}
