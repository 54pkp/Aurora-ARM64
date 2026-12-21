use super::*;

#[test]
fn back_restores_parent_and_consumes_the_transition_once() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    let parent = qa_id("decky-manage");
    section.focus.current = Some(parent);
    section.scroll.pos = 123.;
    page.open(&mut section);
    assert!(page.is_open());
    assert_eq!(section.focus.current, Some(qa_id(BACK)));
    page.open(&mut section);
    assert!(page.back(&mut section));
    assert_eq!(section.focus.current, Some(parent));
    assert_eq!(section.scroll.pos, 123.);
    assert!(!page.is_open());
    assert!(!page.back(&mut section));
    let mut picker = None;
    assert!(page.sync_picker(&mut picker, &[]));
    assert!(!page.sync_picker(&mut picker, &[]));
}

fn job(writing: bool) -> (Pending, mpsc::Sender<Result<Reply, Failure>>) {
    let (tx, rx) = mpsc::channel();
    let task = tokio::spawn(std::future::pending::<()>());
    (Pending { task, rx, writing }, tx)
}

#[tokio::test]
async fn abandoning_a_write_never_enables_automatic_retry() {
    for close in [false, true] {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        let (job, sender) = job(true);
        page.pending = Some(job);
        if close {
            page.close();
        } else {
            page.blur();
        }
        assert!(page.pending.is_none());
        assert!(sender.send(Ok(Reply::Queued)).is_err());
        page.close();
        page.open(&mut section);
        assert_eq!(page.notice, Notice::Unknown);
        assert!(page.catalog.is_none());
        assert!(page.review.is_none());
    }
}

#[tokio::test]
async fn stale_replies_cannot_restore_a_previous_page() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    let (read, sender) = job(false);
    page.pending = Some(read);
    page.close();
    assert!(sender.send(Err(Failure::Timeout)).is_err());
    page.open(&mut section);
    let (write, sender) = job(true);
    page.pending = Some(write);
    drop(sender);
    assert!(page.collect());
    assert_eq!(page.notice, Notice::Unknown);
    assert!(!page.collect());
}

#[tokio::test]
async fn queued_reload_requires_manual_refresh_after_return() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    let (write, sender) = job(true);
    page.pending = Some(write);
    assert!(sender.send(Ok(Reply::Queued)).is_ok());
    assert!(page.collect());
    page.back(&mut section);
    page.open(&mut section);
    assert_eq!(page.notice, Notice::Queued);
    assert!(page.catalog.is_none() && page.pending.is_none());
}

#[tokio::test]
async fn failed_refresh_keeps_uncertain_change_across_reentry() {
    for notice in [Notice::Queued, Notice::Unknown] {
        for disconnect in [false, true] {
            let mut page = Management::default();
            let mut section = SectionState::default();
            page.open(&mut section);
            page.notice = notice;
            let (read, sender) = job(false);
            page.pending = Some(read);
            if !disconnect {
                assert!(sender.send(Err(Failure::Timeout)).is_ok());
            }
            drop(sender);
            assert!(page.collect());
            assert_eq!(page.notice, notice);
            assert!(page.back(&mut section));
            page.open(&mut section);
            assert_eq!(page.notice, notice);
            assert!(page.pending.is_none() && page.catalog.is_none() && page.review.is_none());
        }
    }
}

#[tokio::test]
async fn interrupted_refresh_cannot_erase_an_uncertain_change() {
    for notice in [Notice::Queued, Notice::Unknown] {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.notice = notice;
        let (read, sender) = job(false);
        page.pending = Some(read);
        page.blur();
        assert!(sender.send(Err(Failure::Timeout)).is_err());
        assert_eq!(page.notice, notice);
        page.close();
        page.open(&mut section);
        assert_eq!(page.notice, notice);
        assert!(page.pending.is_none() && page.catalog.is_none() && page.review.is_none());
    }
}

#[test]
fn decky_plugin_order_persists_in_aurora_prefs_and_merges_new_plugins_at_end() {
    use super::super::inventory::{Plugin, apply_saved_order, reorder_saved_order};

    let mut prefs: crate::app::Prefs = serde_json::from_str("{}").unwrap();
    assert!(prefs.decky_plugin_order.is_empty());

    // Simulate Decky Loader reporting ["Alpha", "Beta", "Gamma"].
    let loader_order = ["Alpha", "Beta", "Gamma"];
    // User moves "Gamma" up above "Beta" in Manage Plugins.
    let updated = reorder_saved_order(&prefs.decky_plugin_order, &loader_order, 2, true).unwrap();
    assert_eq!(updated, ["Alpha", "Gamma", "Beta"]);
    prefs.decky_plugin_order = updated;

    // Persist through Aurora's Prefs JSON serialization (simulating restart).
    let serialized = serde_json::to_string(&prefs).unwrap();
    let restored: crate::app::Prefs = serde_json::from_str(&serialized).unwrap();
    assert_eq!(restored.decky_plugin_order, ["Alpha", "Gamma", "Beta"]);

    // After restart, Decky Loader's own settings.json still reports ["Alpha", "Beta", "Gamma"]
    // plus newly installed plugins "00-New" and "Delta". Aurora restores its saved order and
    // merges newly installed plugins gracefully at the end without touching Loader settings.
    let mut restarted_entries = vec![
        manage::Entry { name: "Alpha".into(), version: Some("1.0".into()), hidden: false, disabled: false },
        manage::Entry { name: "Beta".into(), version: Some("1.0".into()), hidden: false, disabled: false },
        manage::Entry { name: "Gamma".into(), version: Some("1.0".into()), hidden: false, disabled: false },
        manage::Entry { name: "00-New".into(), version: Some("1.0".into()), hidden: false, disabled: false },
        manage::Entry { name: "Delta".into(), version: Some("1.0".into()), hidden: false, disabled: false },
    ];
    apply_saved_order(&mut restarted_entries, &restored.decky_plugin_order, |e| e.name.as_str());
    let names: Vec<&str> = restarted_entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Alpha", "Gamma", "Beta", "00-New", "Delta"]);

    // Local inventory fallback also applies the same persisted order.
    let mut inv = Inventory {
        plugins: ["Delta", "Beta", "00-New", "Gamma", "Alpha"]
            .into_iter()
            .map(|name| Plugin {
                name: name.into(),
                version: Some("1.0".into()),
                api_version: Some(1),
                root: false,
                status: Status::Unknown,
                loaded_version: None,
            })
            .collect(),
        ..Default::default()
    };
    inv.apply_order(&restored.decky_plugin_order);
    let local_names: Vec<&str> = inv.plugins.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(local_names, ["Alpha", "Gamma", "Beta", "00-New", "Delta"]);
}

#[tokio::test]
async fn rollback_commit_clears_quarantine_and_uninstall_notice_is_localized() {
    check_rollback_isolation("QuarantinedRollbackTarget", None).await;
    check_rollback_isolation("QuarantinedUnverifiedRollbackTarget", Some(Failure::Timeout)).await;
}

async fn check_rollback_isolation(plugin: &str, sync_error: Option<Failure>) {
    let _ = clear_plugin_quarantine(plugin);
    for _ in 0..super::super::health_guard::MAX_CRASHES {
        let _ = record_runtime_crash(plugin);
    }
    assert!(plugin_is_quarantined(plugin));

    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);

    let (tx, rx) = mpsc::channel();
    let task = tokio::spawn(std::future::pending::<()>());
    page.stage_pending = Some(StagePending {
        task,
        rx,
        writing: true,
        downloading: false,
    });
    tx.send(StageReply::Committed {
        operation: staging::Operation::Rollback,
        sync_error,
        result: Ok(staging::CommitOutcome {
            operation: staging::Operation::Rollback,
            plugin_name: plugin.to_owned(),
            dir_name: "quarantined-rollback".to_owned(),
            active: staging::PackageIdentity {
                name: plugin.to_owned(),
                version: "1.0.0".to_owned(),
                api_version: 1,
                root: false,
                author: None,
                sha256: "a".repeat(64),
                file_count: 3,
                total_bytes: 128,
            },
            backup: None,
            grants: staging::GrantInvalidation::Cleared { revoked: 0 },
        }),
        catalog: None,
        armada_tweaks_active: false,
    })
    .unwrap();

    assert_eq!(page.collect_stage(1), Some(BACK));
    assert_eq!(plugin_is_quarantined(plugin), sync_error.is_some());
    assert_eq!(plugin_can_load(plugin), sync_error.is_none());
    assert_eq!(page.refresh_error, sync_error);
    clear_plugin_quarantine(plugin);
    assert_eq!(
        page.notice,
        Notice::StageApplied {
            operation: staging::Operation::Rollback,
            grants: staging::GrantInvalidation::Cleared { revoked: 0 },
        }
    );

    let uninstall_notice = controls::message(Notice::StageApplied {
        operation: staging::Operation::Uninstall,
        grants: staging::GrantInvalidation::Cleared { revoked: 1 },
    });
    assert!(uninstall_notice.is_some());
}

#[test]
fn bulk_update_check_flags_outdated_plugins_and_preserves_npu_immutability() {
    let store = vec![
        staging::StorePluginEntry {
            name: "Odin3 NPU Power".into(),
            author: "Locked".into(),
            description: "Should never update".into(),
            tags: vec![],
            version: "0.9.9".into(),
            download_url: "https://plugins.deckbrew.xyz/plugins/npu.zip".into(),
        },
        staging::StorePluginEntry {
            name: "CSS Loader".into(),
            author: "DeckThemes".into(),
            description: "Themes".into(),
            tags: vec!["UI".into()],
            version: "2.2.0".into(),
            download_url: "https://plugins.deckbrew.xyz/plugins/css.zip".into(),
        },
        staging::StorePluginEntry {
            name: "TabMaster".into(),
            author: "Tormak".into(),
            description: "Library tabs".into(),
            tags: vec!["Library".into()],
            version: "1.4.0".into(),
            download_url: "https://plugins.deckbrew.xyz/plugins/tab.zip".into(),
        },
    ];
    let installed = vec![
        ("Odin3 NPU Power".into(), "0.1.1".into()),
        ("CSS Loader".into(), "2.1.0".into()),
        ("TabMaster".into(), "1.4.0".into()),
    ];
    let updates = staging::compute_available_updates(&installed, &store);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].plugin_name, "CSS Loader");
    assert_eq!(updates[0].installed_version, "2.1.0");
    assert_eq!(updates[0].available.version, "2.2.0");
}
