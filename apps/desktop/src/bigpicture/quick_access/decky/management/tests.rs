use super::*;

fn w47_store_entry(name: &str, version: &str, artifact: &str) -> staging::StorePluginEntry {
    staging::StorePluginEntry {
        name: name.into(),
        author: "M\u{e9}lodie".into(),
        description: "Simulation fixture".into(),
        tags: vec!["\u{4e2d}\u{6587}".into()],
        version: version.into(),
        download_url: artifact.into(),
    }
}

fn m25f_parsed_store_fixture(count: usize) -> Vec<staging::StorePluginEntry> {
    let plugins: Vec<_> = (0..count).map(|index| serde_json::json!({
        "name": format!("Offline fixture plugin {index:04}"),
        "author": "Synthetic",
        "description": "Synthetic catalog row",
        "versions": [{"name": "1.0.0", "hash": format!("{index:08x}")}]
    })).collect();
    staging::parse_store_catalog_json(&serde_json::to_vec(&plugins).unwrap()).unwrap()
}

#[test]
fn w52_store_plugin_257_is_searchable_and_only_a_real_bounded_window_is_shown() {
    let cap = staging::MAX_STORE_ENTRIES;
    assert_eq!(cap, 256);
    let all = controls::PluginSearch::fixture("").filter();
    for count in [0, cap, cap + 1] {
        let mut entries = m25f_parsed_store_fixture(count);
        assert_eq!(entries.len(), count);
        if count > cap { entries[cap].name = "Unique synthetic tail needle".into(); }
        let first = StoreWindow::project(&entries, &all, false, &[], 0);
        assert_eq!(first.matched, count);
        assert_eq!(first.rows.len(), count.min(cap));
        assert!(first.rows.iter().all(|row| row.unique && row.unique_name));
        assert_eq!(first.pages(), count.div_ceil(cap).max(1));
        let last = StoreWindow::project(&entries, &all, false, &[], usize::MAX);
        assert_eq!(last.page, first.pages()-1);
        assert!(last.rows.len() <= cap);
        if count > cap {
            let selected = &entries[cap];
            assert_eq!(last.rows, [StoreWindowRow { index: cap, unique: true, unique_name: true }]);
            assert!(first.rows.iter().all(|row| StoreIdentity::row_id(&entries[row.index]) != StoreIdentity::row_id(selected)));
            let mut store = StoreBrowser { entries: Some(entries.clone()), window_page: 1, ..Default::default() };
            let filtered = controls::PluginSearch::fixture("tail needle").filter();
            let projected = store.window_for(&filtered, false, &[]).unwrap();
            assert_eq!(projected.page, 0);
            assert_eq!(projected.matched, 1);
            assert_eq!(projected.rows, [StoreWindowRow { index: cap, unique: true, unique_name: true }]);
            assert_eq!(StoreIdentity::row_id(&entries[projected.rows[0].index]), StoreIdentity::row_id(selected));
            assert_eq!(store.window_for(&filtered, false, &[]), Some(projected.clone())); // actual cached paint
            let absent = controls::PluginSearch::fixture("no such synthetic plugin").filter();
            let miss = store.window_for(&absent, false, &[]).unwrap();
            assert_eq!(miss.matched, 0);
            assert!(miss.rows.is_empty()); // no match anywhere in finite fetched source
            // Return from actual selected tail artifact after fresh source: exact
            // current filtered rank, not former page or array ordinal.
            store.last_row = Some(StoreIdentity::from_entry(selected));
            assert_eq!(store.focus_after_fetch(&[]), StoreIdentity::row_id(selected));
            assert_eq!(store.window_page, 1);
            assert_ne!(store_page_id(0, true), store_page_id(1, true));
            assert_ne!(store_page_id(0, true), store_page_id(1, false));
        }
    }
}

#[test]
fn w52_store_tail_duplicate_identity_and_name_cannot_authorize_first_page_action_or_update() {
    let cap = staging::MAX_STORE_ENTRIES;
    let mut entries = m25f_parsed_store_fixture(cap + 1);
    let exact = w47_store_entry("Synthetic Twin", "2.0", "one.zip");
    entries[0] = exact.clone();
    entries[cap] = exact.clone();
    let all = controls::PluginSearch::fixture("").filter();
    let first = StoreWindow::project(&entries, &all, false, &[], 0);
    let last = StoreWindow::project(&entries, &all, false, &[], 1);
    assert_eq!(first.rows[0], StoreWindowRow { index: 0, unique: false, unique_name: false });
    assert_eq!(last.rows, [StoreWindowRow { index: cap, unique: false, unique_name: false }]);
    let filtered = controls::PluginSearch::fixture("synthetic twin").filter();
    let both = StoreWindow::project(&entries, &filtered, false, &[], 0);
    assert_eq!(both.matched, 2);
    assert_eq!(both.rows, [
        StoreWindowRow { index: 0, unique: false, unique_name: false },
        StoreWindowRow { index: cap, unique: false, unique_name: false },
    ]);
    let mut store = StoreBrowser { entries: Some(entries.clone()), last_row: Some(StoreIdentity::from_entry(&exact)),
        ..Default::default() };
    assert_eq!(store.focus_after_fetch(&[]), store_refresh_id());
    assert!(store.last_row.is_none());

    // Same name, distinct signed artifact remains a distinct Store row but
    // cannot be selected by name as a supposedly unique installed update.
    entries[cap] = w47_store_entry("Synthetic Twin", "3.0", "two.zip");
    let first = StoreWindow::project(&entries, &all, false, &[], 0);
    let last = StoreWindow::project(&entries, &all, false, &[], 1);
    assert_eq!(first.rows[0], StoreWindowRow { index: 0, unique: true, unique_name: false });
    assert_eq!(last.rows, [StoreWindowRow { index: cap, unique: true, unique_name: false }]);
    assert_ne!(StoreIdentity::row_id(&entries[0]), StoreIdentity::row_id(&entries[cap]));
    let installed = [("Synthetic Twin".to_owned(), "1.0".to_owned())];
    assert_eq!(store_update_candidates(&installed, &entries[..cap]).len(), 1);
    assert!(store_update_candidates(&installed, &entries).is_empty());

    // A validated tail-only update is discoverable and binds exact artifact.
    entries[0].name = "Different synthetic head".into();
    let updates = store_update_candidates(&installed, &entries);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].available, entries[cap]);
    let selected = StoreWindow::project(&entries, &all, true, &updates, 0);
    assert_eq!(selected.rows, [StoreWindowRow { index: cap, unique: true, unique_name: true }]);
}

#[test]
fn w52_store_search_window_transition_fences_only_the_results_until_first_active_paint() {
    let mut store = StoreBrowser::default();
    store.result_fence_pending = true;
    assert!(store.result_input_blocked(10, false, true)); // discarded pass
    assert!(store.result_fence_pending);
    assert!(store.result_input_blocked(10, true, false)); // covered/new edit
    assert!(store.result_fence_pending);
    assert!(store.result_input_blocked(11, true, true));
    assert!(!store.result_fence_pending);
    assert!(store.result_input_blocked(11, true, true));
    assert!(!store.result_input_blocked(12, true, true));
}

#[test]
fn w47_store_filter_targets_are_distinct_at_supported_scales() {
    assert_ne!(store_filter_id(false), store_filter_id(true));
    for s in [1.0, 1.25, 1.42, 1.50] {
        let outer = Rect::from_min_size(pos2(13.0, 29.0), vec2(300.0 * s, 48.0 * s));
        let [all, updates] = store_filter_rects(outer, s);
        assert!(all.is_positive() && updates.is_positive());
        assert!(outer.contains_rect(all) && outer.contains_rect(updates));
        assert!(!all.intersect(updates).is_positive());
        assert!(all.contains(all.center()) && !all.contains(updates.center()));
        assert!(updates.contains(updates.center()) && !updates.contains(all.center()));
    }
}

#[test]
fn w47_store_focus_restores_only_the_unique_visible_artifact_after_reordering() {
    let a = w47_store_entry("Vela", "2.0", "a.zip");
    let b = w47_store_entry("Armada", "1.0", "b.zip");
    let target = StoreIdentity::from_entry(&a);
    let mut store = StoreBrowser {
        entries: Some(vec![b.clone(), a.clone()]),
        last_row: Some(target.clone()),
        ..Default::default()
    };
    assert_eq!(store.focus_after_fetch(&[]), StoreIdentity::row_id(&a));
    assert_ne!(StoreIdentity::row_id(&a), StoreIdentity::row_id(&b));

    let mut changed_artifact = a.clone();
    changed_artifact.download_url = "other.zip".into();
    let mut changed_version = a.clone();
    changed_version.version = "3.0".into();
    assert_ne!(StoreIdentity::row_id(&a), StoreIdentity::row_id(&changed_version));
    assert_ne!(StoreIdentity::row_id(&a), StoreIdentity::row_id(&changed_artifact));
    for invalid in [
        vec![b.clone()],
        vec![b.clone(), changed_artifact],
        vec![b.clone(), changed_version],
        vec![a.clone(), a.clone()],
    ] {
        store.entries = Some(invalid);
        store.last_row = Some(target.clone());
        assert_eq!(store.focus_after_fetch(&[]), store_refresh_id());
        assert!(store.last_row.is_none());
    }
    store.last_row = Some(target.clone());
    store.entries = Some(vec![a.clone(), b]);
    store.search = controls::PluginSearch::fixture("Wine");
    assert_eq!(store.focus_after_fetch(&[]), store_refresh_id());
    store.last_row = Some(target);
    store.search.clear();
    store.updates_only_filter = true;
    assert_eq!(store.focus_after_fetch(&[]), store_refresh_id());
}

#[test]
fn w47_store_search_matches_unicode_and_update_filter_binds_exact_package() {
    let a = w47_store_entry("Wine Cellar", "2.0", "exact.zip");
    let b = w47_store_entry("Wine Cellar", "1.0", "different.zip");
    let updates = [staging::StoreUpdateCandidate {
        plugin_name: "Wine Cellar".into(),
        installed_version: "1.0".into(),
        available: a.clone(),
    }];
    let search = controls::PluginSearch::fixture("  WINE M\u{c9}LODIE \u{4e2d}\u{6587}  ").filter();
    assert!(store_row_visible(&a, &search, false, false));
    assert!(store_row_visible(&a, &search, true, store_update(&updates, &a).is_some()));
    assert!(!store_row_visible(&b, &search, true, store_update(&updates, &b).is_some()));
    let installed_search = controls::PluginSearch::fixture("armada LITE").filter();
    assert!(installed_search.matches(["Armada", "Lite"]));
    assert!(!installed_search.matches(["Armada", "Wine Cellar"]));
    assert!(controls::PluginSearch::fixture("  ").filter().matches(["Vela"]));
}

#[test]
fn w47_store_long_description_wraps_beyond_four_rows_without_eliding_text() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let text = format!("{} {}", "\u{8bf4}\u{660e}abc123".repeat(18), "tail");
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for s in [1.0, 1.42, 1.5] {
            let job = store_description_layout(s, 112.0 * s, &text);
            assert_eq!(job.text, text);
            assert!(job.wrap.break_anywhere);
            assert_eq!(job.wrap.max_rows, usize::MAX);
            let galley = ui.painter().layout_job(job);
            assert!(galley.rows.len() > 4);
            assert!(galley.size().x <= 113.0 * s);
        }
    });
    textures.finish(&mut out);
}

#[test]
fn w47_back_preserves_catalog_search_and_scroll_without_reusing_store_search() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    page.catalog_search = controls::PluginSearch::fixture("Armada");
    section.scroll.pos = 93.0;
    page.store.open_fresh();
    page.store.search = controls::PluginSearch::fixture("Vela");
    page.remember_list(&mut section);
    section.scroll.pos = 27.0;

    assert!(page.back(&mut section));
    assert_eq!(section.scroll.pos, 93.0);
    assert_eq!(section.focus.current, Some(qa_id("decky-manage-install-store")));
    assert!(page.catalog_search.filter().matches(["Armada"]));
    assert!(!page.catalog_search.filter().matches(["Vela"]));
    assert!(page.store.search.filter().is_empty());
    page.blur();
    assert!(page.catalog_search.filter().is_empty());
}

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
fn w52_manual_order_confirmation_restores_exact_visible_plugin_and_rejects_stale_order() {
    use super::super::inventory::Plugin;
    fn catalog(order: &[String]) -> Catalog {
        let specs = ["Alpha", "Beta", "Gamma"];
        let entries = specs.iter().map(|&name| manage::Entry { name: name.into(),
            version: Some("1.0".into()), hidden: false, disabled: false }).collect();
        let plugins = specs.iter().map(|&name| Plugin { name: name.into(), version: Some("1.0".into()),
            api_version: Some(1), root: false, status: Status::Loaded, loaded_version: Some("1.0".into()) }).collect();
        Catalog::new(Inventory { plugins, ..Default::default() },
            manage::Snapshot::test_snapshot("v3.3.1", entries, false), None, order)
    }
    for stale in [false, true] {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        let mut order: Vec<String> = ["Alpha", "Beta", "Gamma"].iter().map(|s| (*s).into()).collect();
        page.catalog = Some(catalog(&order));
        page.notice = Notice::Ready;
        page.catalog_search = controls::PluginSearch::fixture("Gamma");
        let select = Selection::Loader(2);
        let target = select.id(page.catalog.as_ref().unwrap()).unwrap();
        page.selected = Some(select);
        section.focus.current = Some(target);
        section.scroll.pos = 175.;
        section.scroll.target = 190.;
        page.remember_list(&mut section);
        let action_id = target.with("move-up");
        section.focus.current = Some(action_id);
        section.scroll.pos = 52.;
        let choice = Choice::Plugin(manage::Action::MoveUp);
        let plan = page.catalog.as_ref().unwrap().prepare(choice, Some(2), &order).unwrap();
        page.review = Some(Review { plan, choice, confirm_id: qa_id("fixture-confirm"),
            until: Instant::now() + REVIEW_LIMIT, shown_at: None });
        page.remember_list(&mut section);
        section.focus.current = Some(qa_id(CANCEL));
        assert!(page.back(&mut section));
        assert!(page.review.is_none() && page.review_parent.is_none() && page.selected == Some(select));
        assert_eq!(section.focus.current, Some(action_id));
        assert_eq!(section.scroll.pos, 52.);
        assert!(page.suppress && page.list.is_some());
        // Fresh explicit review. The frozen saved order must still match on
        // confirm; an external preference change is not overwritten.
        let plan = page.catalog.as_ref().unwrap().prepare(choice, Some(2), &order).unwrap();
        let PendingChange::AuroraOrder { expected, next } = plan else { panic!("local move must not use Loader") };
        if stale { order.swap(0, 1); }
        let before = order.clone();
        assert!(matches!(page.confirm_local_order(choice, expected, next, &mut order), Navigation::Back));
        assert!(page.selected.is_none() && page.list.is_some());
        if stale {
            assert_eq!(order, before);
            assert_eq!(page.notice, Notice::Failed(Failure::Rejected));
        } else {
            assert_eq!(order, ["Alpha", "Gamma", "Beta"]);
            assert_eq!(page.catalog.as_ref().unwrap().entries()[1].name, "Gamma");
            assert_eq!(page.notice, Notice::OrderChanged);
            assert_ne!(controls::message(page.notice), controls::message(Notice::Verified));
        }
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, Some(target));
        assert_eq!(section.scroll.pos, 175.);
        assert_eq!(section.scroll.target, 175.);
        assert!(page.selected.is_none() && page.list.is_none() && page.suppress);
        // Filtered or replaced identity must land at Refresh, not another row.
        let catalog = page.catalog.as_ref().unwrap();
        let selected = catalog.entries().iter().position(|e| e.name == "Gamma").unwrap();
        let identity = controls::RefreshPlugin::capture(catalog.entries(), &catalog.local, Selection::Loader(selected)).unwrap();
        page.catalog_search = controls::PluginSearch::fixture("Alpha");
        assert_eq!(page.moved_catalog_target(Some(&identity)), controls::list_refresh_id());
        page.catalog_search = controls::PluginSearch::fixture("Gamma");
        page.selected = Some(Selection::Loader(selected));
        page.remember_list(&mut section);
        section.focus.current = Some(target.with("move-up"));
        let plan = page.catalog.as_ref().unwrap().prepare(choice, Some(selected), &order).unwrap();
        page.review = Some(Review { plan, choice, confirm_id: qa_id("fixture-old-review"),
            until: Instant::now() + REVIEW_LIMIT, shown_at: None });
        page.remember_list(&mut section);
        assert!(page.review_origin_current());
        // Real manifest remains installed but its old ordinal now denotes
        // another plugin. A stale review cannot be confirmed from that row.
        page.catalog.as_mut().unwrap().entries.swap(0, selected);
        assert!(!page.review_origin_current());
        assert!(page.back(&mut section));
        assert!(page.selected.is_none() && page.review.is_none());
        assert_eq!(section.focus.current, Some(target));
        page.catalog.as_mut().unwrap().entries[0].version = Some("2.0".into());
        assert_eq!(page.moved_catalog_target(Some(&identity)), controls::list_refresh_id());
    }
}


fn w52_plugin_focus_catalog() -> Catalog {
    use super::super::inventory::Plugin;
    let names = ["Alpha", "LongPluginName Same Review", "Gamma"];
    let entries = names.iter().map(|&name| manage::Entry {
        name: name.into(), version: Some("1.0".into()), hidden: false, disabled: false,
    }).collect();
    let plugins = names.iter().map(|&name| Plugin {
        name: name.into(), version: Some("1.0".into()), api_version: Some(1),
        root: false, status: Status::Loaded, loaded_version: Some("1.0".into()),
    }).collect();
    Catalog::new(Inventory { plugins, ..Default::default() },
        manage::Snapshot::test_snapshot("v3.3.1", entries, false), None, &[])
}

#[test]
fn w52_update_dot_requires_current_successful_unique_trusted_newer_catalog(){
    let now=Instant::now();
    let scope=UpdateDotScope{owner:7,login:11,actor:13};
    let fixture=|entries:Vec<staging::StorePluginEntry>|{
        let mut page=Management::default();let mut section=SectionState::default();
        page.open(&mut section);
        page.sync_update_dot_scope(Some(scope));
        page.catalog=Some(w52_plugin_focus_catalog());
        page.notice=Notice::Ready;
        page.dot_catalog_read=Some((scope,now));
        page.store.updates_checked=true;
        page.store.dot_checked=Some((scope,now));
        page.store.entries=Some(entries);
        page
    };
    let newer=w47_store_entry("Alpha","2.0","unique.zip");
    let mut page=fixture(vec![newer.clone()]);
    page.publish_update_dot(now);
    let receipt=page.update_dot.expect("actual trusted newer candidate");
    assert_eq!(receipt.remaining(scope,now),Some(UPDATE_DOT_FRESHNESS));
    for stale in [UpdateDotScope{owner:9,..scope},UpdateDotScope{login:12,..scope},UpdateDotScope{actor:14,..scope}]{
        assert!(receipt.remaining(stale,now).is_none());
    }
    assert!(receipt.remaining(scope,now+UPDATE_DOT_FRESHNESS).is_none());
    for entries in [vec![w47_store_entry("Alpha","1.0","same.zip")],
                    vec![newer.clone(),newer.clone()],
                    vec![w47_store_entry("Alpha","nightly","unknown.zip")],
                    vec![w47_store_entry("Alpha","3.0-rc","unknown.zip")],
                    vec![w47_store_entry("Alpha","0.9","older.zip")],
                    vec![w47_store_entry("Missing","2.0","unknown.zip")]]{
        let mut page=fixture(entries);page.publish_update_dot(now);assert!(page.update_dot.is_none());
    }
    let mut page=fixture(vec![newer.clone()]);
    page.catalog.as_mut().unwrap().local.plugins[0].version=None;
    page.publish_update_dot(now);assert!(page.update_dot.is_none());
    let mut page=fixture(vec![newer.clone()]);
    let duplicate=page.catalog.as_ref().unwrap().local.plugins[0].clone();
    page.catalog.as_mut().unwrap().local.plugins.push(duplicate);
    page.publish_update_dot(now);assert!(page.update_dot.is_none());
    let mut page=fixture(vec![newer.clone()]);
    page.catalog.as_mut().unwrap().local.plugins.remove(0); // removed/uninstalled
    page.publish_update_dot(now);assert!(page.update_dot.is_none());
    let mut page=fixture(vec![newer.clone()]);
    page.store.failed=true;
    page.publish_update_dot(now);assert!(page.update_dot.is_none());
    page.store.failed=false;page.store.updates_checked=false;
    page.publish_update_dot(now);assert!(page.update_dot.is_none());
    let mut page=fixture(vec![newer.clone()]);
    page.dot_catalog_read=Some((scope,now-UPDATE_DOT_FRESHNESS));
    page.publish_update_dot(now);assert!(page.update_dot.is_none());
    let mut page=fixture(vec![newer]);
    page.publish_update_dot(now);assert!(page.update_dot.is_some());
    page.sync_update_dot_scope(Some(UpdateDotScope{actor:14,..scope}));
    assert!(page.update_dot.is_none()&&page.store.dot_checked.is_none());
    page.sync_update_dot_scope(Some(scope));page.publish_update_dot(now);
    assert!(page.update_dot.is_none(),"same-value scope return cannot revive old receipt");
}

#[test]
fn w52_plugin_focus_current_filtered_row_excludes_duplicate_or_retired_identity() {
    let mut catalog = w52_plugin_focus_catalog();
    let id = Selection::Loader(1).id(&catalog).unwrap();
    let filter = controls::PluginSearch::fixture("longplugin same").filter();
    assert_eq!(catalog.visible_row_id(id, &filter), Some(id));
    catalog.entries.swap(0, 1);
    assert_eq!(catalog.visible_row_id(id, &filter), Some(id));
    assert_eq!(catalog.visible_row_id(id, &controls::PluginSearch::fixture("Gamma").filter()), None);
    catalog.entries.push(catalog.entries[0].clone());
    assert_eq!(catalog.visible_row_id(id, &filter), None);
    catalog.entries.pop();
    catalog.entries[0].version = Some("2.0".into());
    assert_eq!(catalog.visible_row_id(id, &filter), None);
}

#[test]
fn w52_m27a_catalog_back_never_lands_on_replaced_former_name() {
    let mut catalog = w52_plugin_focus_catalog();
    let filter = controls::PluginSearch::fixture("").filter();
    let selected = Selection::Loader(1);
    let anchor = CatalogOpener::capture(&catalog, selected, &filter).unwrap();
    let expected = selected.id(&catalog).unwrap();
    catalog.entries.swap(0, 1);
    catalog.local.plugins.swap(0, 1);
    assert_eq!(anchor.target(&catalog, &filter), Some(expected));
    // Same display name/version/row ID still aliases a different manifest.
    for plugin in &mut catalog.local.plugins { plugin.api_version = Some(99); }
    assert_eq!(anchor.target(&catalog, &filter), None);
    let mut genuine = catalog.local.plugins[0].clone();
    genuine.name = "New Synthetic Package".into();
    catalog.local.plugins.push(genuine.clone());
    catalog.entries.push(manage::Entry {
        name: genuine.name.clone(), version: genuine.version.clone(), hidden: false, disabled: false,
    });
    let new_row = Selection::Loader(catalog.entries.len() - 1).id(&catalog).unwrap();
    assert_eq!(anchor.target(&catalog, &filter), Some(new_row));
    assert_eq!(anchor.target(&catalog, &controls::PluginSearch::fixture("LongPlugin").filter()), None);
    catalog.local.unavailable = true;
    assert_eq!(anchor.target(&catalog, &filter), None);
}

#[test]
fn w52_plugin_focus_uninstall_return_stale_ordinal_and_renderer_retirement() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    page.catalog = Some(w52_plugin_focus_catalog());
    page.notice = Notice::Ready;
    page.catalog_search = controls::PluginSearch::fixture("longplugin");
    let selected = Selection::Loader(1);
    let id = selected.id(page.catalog.as_ref().unwrap()).unwrap();
    page.selected = Some(selected);
    section.focus.current = Some(id);
    section.scroll.pos = 153.0;
    page.remember_list(&mut section);
    section.focus.current = Some(id.with("uninstall"));
    section.scroll.pos = 71.0;
    page.uninstall_return_pending = true;
    page.remember_list(&mut section);
    assert!(page.uninstall_origin_current());
    page.catalog.as_mut().unwrap().entries.swap(0, 1);
    assert!(!page.uninstall_origin_current());
    assert!(page.back(&mut section));
    assert!(page.selected.is_none() && page.uninstall_origin.is_none());
    assert_eq!(section.focus.current, Some(id));
    assert_eq!(section.scroll.pos, 153.0);
    let selected = Selection::Loader(0);
    page.selected = Some(selected);
    page.remember_list(&mut section);
    section.focus.current = Some(id.with("uninstall"));
    page.uninstall_return_pending = true;
    page.remember_list(&mut section);
    page.blur();
    assert!(page.uninstall_origin.is_none() && !page.uninstall_return_pending);
    assert!(page.selected.is_none() && page.catalog.is_none());
    page.close();
    page.open(&mut section);
    assert_eq!(section.focus.current, Some(qa_id(BACK)));
    assert!(page.selected.is_none() && page.uninstall_origin.is_none());
}

#[tokio::test]
async fn w52_plugin_focus_uninstall_preview_back_and_visible_cancel_keep_exact_origin_and_no_write() {
    for review in [false, true] {
        let fixture = D0411Fixture::new("W52 Synthetic Uninstall Focus", D0411Reply::Import);
        let before = fixture.prewrite_evidence();
        let ctx = d0411_ui_context();
        let backend = StageBackend::Isolated(Some(fixture.clone()));
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.grants.sync_owner(Some(D0411_OWNER));
        let local = Inventory::scan_at(fixture.home.path());
        let entries = local.plugins.iter().map(|p| manage::Entry {
            name: p.name.clone(), version: p.version.clone(), hidden: false, disabled: false,
        }).collect();
        page.catalog = Some(Catalog::new(local,
            manage::Snapshot::test_snapshot("v3.3.1", entries, false),
            Some(fixture.lifecycle().load_state().unwrap()), &[]));
        page.notice = Notice::Ready;
        let catalog = page.catalog.as_ref().unwrap();
        let index = catalog.entries().iter().position(|e| e.name == fixture.name).unwrap();
        let selected = Selection::Loader(index);
        let row = selected.id(catalog).unwrap();
        let name = catalog.uninstall_target(selected).unwrap();
        section.focus.current = Some(row);
        section.scroll.pos = 113.0;
        // Use the same production selection route as the painted list. Direct
        // assignment bypasses capture of the exact manifest/filter opener.
        assert!(matches!(page.select_management_item(selected), Navigation::Focus(BACK)));
        assert_eq!(page.catalog_opener_target(), row);
        page.remember_list(&mut section);
        let action = row.with("uninstall");
        section.focus.current = Some(action);
        section.scroll.pos = 62.0;
        section.scroll.target = 77.0;
        section.focus.by_pointer = true;
        section.steam_manual_row = Some(action);
        page.launch_stage_uninstall_with_backend(&tokio::runtime::Handle::current(),
            ctx.clone(), name, backend.clone());
        assert!(page.has_unconfirmed_stage() && page.uninstall_return_pending);
        // Same transition as Panel::navigate before verification/review draws.
        page.remember_list(&mut section);
        assert!(page.uninstall_origin_current() && page.uninstall_origin.is_some());
        d0411_wait_preview_reply(&page).await;
        if review {
            assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, CANCEL);
            page.remember_list(&mut section);
            let mut focus = crate::bigpicture::focus::Focus::default();
            focus.current = Some(qa_id(CANCEL));
            assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, true, backend.clone()).is_none());
            assert!(page.stage_review.is_some());
            assert!(matches!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
                Some(Navigation::Back)));
        }
        assert!(page.back(&mut section));
        assert!(page.stage_pending.is_none() && page.stage_review.is_none() &&
            page.uninstall_origin.is_none() && !page.uninstall_return_pending);
        assert_eq!(page.selected, Some(selected));
        assert_eq!(section.focus.current, Some(action));
        assert_eq!(section.scroll.pos, 62.0);
        assert_eq!(section.scroll.target, 62.0);
        assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
        assert_eq!(fixture.prewrite_evidence(), before);
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, Some(row));
        assert_eq!(section.scroll.pos, 113.0);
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
async fn rollback_commit_without_receipt_keeps_quarantine_and_uninstall_notice_is_localized() {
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
    assert!(plugin_is_quarantined(plugin) && !plugin_can_load(plugin));
    assert_eq!(page.refresh_error, Some(sync_error.unwrap_or(Failure::Unavailable)));
    assert!(page.catalog.is_none() && !page.stage_receipt.synced);
    assert_eq!(page.upgrade_refresh_target.as_deref(), Some(plugin));
    assert!(page.has_upgrade_disk_receipt());
    clear_plugin_quarantine(plugin);
    assert_eq!(
        page.notice,
        Notice::RollbackDiskOnly {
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


// D04.11: test-only native ZIP/review/staging flow. The loopback peer models
// Loader receipts, never a running backend, so this harness is not Odin PASS.
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicUsize;

const D0411_OWNER: u64 = 41_041;
const D0411_DIR: &str = "d0411-dummy";
const D0411_NEXT_VERSION: &str = "2.0.0";
const D0411_SIBLING: &str = "D0411 Sibling";
const D0411_SIBLING_DIR: &str = "d0411-sibling";

#[derive(Clone, Copy, PartialEq, Eq)]
enum D0411Reply {
    Import,
    SourceVersionChanged,
    SourceMemoryDisabled,
    SourceSettingsDisabled,
    ReloadSourceVersionChanged,
    ReloadSourceMemoryDisabled,
    ReloadSourceSettingsDisabled,
    ReloadDiskWitnessChanged,
    ImportPreviousVersion,
    ImportThenStaleCatalog,
    ImportDisabledCandidate,
    ImportSettingsDisabledCandidate,
    ImportMissingCandidate,
    AckOnly,
    RollbackImport,
    RollbackAckOnly,
    StaleTransition,
    StaleGrantEpoch,
    WrongBackup,
}

#[derive(Debug, PartialEq, Eq)]
struct D0411DiskEvidence {
    state: staging::StagingState,
    live_package_sha256: String,
    backup_package_sha256: String,
}

// The pre-confirm path must preserve both plugins and both saved grants.
#[derive(Debug, PartialEq, Eq)]
struct D0411PrewriteEvidence {
    state_bytes: Vec<u8>,
    target_sha256: String,
    sibling_sha256: String,
    grants: Vec<grants::Entry>,
    backup_paths: Vec<PathBuf>,
}

#[derive(Debug)]
struct D0411RestoreEvidence {
    result: Result<staging::DiskRecovery, staging::StageError>,
    before: D0411DiskEvidence,
    after: Option<D0411DiskEvidence>,
}

#[derive(Default)]
struct D0411Grants(Mutex<Vec<grants::Entry>>);

impl staging::GrantStore for D0411Grants {
    fn list(&self, owner: u64) -> Option<Vec<grants::Entry>> {
        (owner == D0411_OWNER).then(|| self.0.lock().unwrap().clone())
    }

    fn revoke_outcome(&self, owner: u64, id: &str) -> grants::RevokeOutcome {
        if owner != D0411_OWNER {
            return grants::RevokeOutcome::Failed;
        }
        let mut entries = self.0.lock().unwrap();
        let Some(index) = entries.iter().position(|entry| entry.id == id) else {
            return grants::RevokeOutcome::NotFound;
        };
        entries.remove(index);
        grants::RevokeOutcome::Removed
    }
}

pub(super) struct D0411Fixture {
    home: tempfile::TempDir,
    name: String,
    reply: D0411Reply,
    grants: D0411Grants,
    previous: staging::PackageIdentity,
    sibling: staging::PluginRecord,
    sibling_grant: grants::Entry,
    reloads: AtomicUsize,
    restores: AtomicUsize,
    catalog_reads: AtomicUsize,
    catalog_report_active: AtomicBool,
    catalog_saved_disabled: AtomicBool,
    catalog_hide_local_target: AtomicBool,
    commit_pause: Mutex<Option<D0411CommitPause>>,
    restore_evidence: Mutex<Option<D0411RestoreEvidence>>,
}

// Both ends are scoped to a synthetic fixture; dropping the test's sender
// releases a waiting worker even if an assertion fails before it can resume.
struct D0411CommitPause {
    published: tokio::sync::oneshot::Sender<()>,
    resume: mpsc::Receiver<()>,
}

fn d0411_zip(path: &Path, dir: &str, name: &str, version: &str) {
    let status = std::process::Command::new("python3").args(["-I", "-B", "-c", r#"
import json, sys, zipfile
dest, directory, name, version = sys.argv[1:]
with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED) as archive:
    archive.writestr(f"{directory}/plugin.json", json.dumps({"name": name, "api_version": 2, "flags": [], "author": f"Fixture {version}"}))
    archive.writestr(f"{directory}/package.json", json.dumps({"version": version}))
    archive.writestr(f"{directory}/dist/index.js", "export default " + json.dumps(version) + ";")
"#]).arg(path).args([dir, name, version]).status().unwrap();
    assert!(status.success(), "could not create isolated fixture ZIP");
}

impl D0411Fixture {
    fn new(name: &str, reply: D0411Reply) -> Arc<Self> {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let homebrew = root.join("homebrew");
        fs::create_dir_all(homebrew.join("plugins")).unwrap();
        fs::create_dir_all(homebrew.join("services")).unwrap();
        fs::write(homebrew.join("services/.loader.version"), "v3.3.1").unwrap();
        let lifecycle = staging::PluginLifecycle::for_homebrew(&homebrew);
        let grants = D0411Grants::default();
        for (file, dir, label, version) in [
            ("old.zip", D0411_DIR, name, "1.0.0"),
            ("sibling.zip", D0411_SIBLING_DIR, D0411_SIBLING, "9.0.0"),
        ] {
            let path = root.join(file);
            d0411_zip(&path, dir, label, version);
            lifecycle.preview_install_zip(&path).unwrap()
                .commit_with_grants(Some(D0411_OWNER), &grants).unwrap();
        }
        d0411_zip(&root.join("next.zip"), D0411_DIR, name, D0411_NEXT_VERSION);
        let mut records = lifecycle.load_state().unwrap().plugins;
        let previous = records.remove(name).unwrap().active;
        let sibling = records.remove(D0411_SIBLING).unwrap();
        for (label, version, id) in [(name, "1.0.0", "11"), (D0411_SIBLING, "9.0.0", "22")] {
            grants.0.lock().unwrap().push(grants::Entry {
                name: label.to_owned(), version: version.to_owned(), method: "fixture".to_owned(),
                root: false, id: id.repeat(32),
            });
        }
        let sibling_grant = grants.0.lock().unwrap().iter()
            .find(|entry| entry.name == D0411_SIBLING).unwrap().clone();
        Arc::new(Self {
            home, name: name.to_owned(), reply, grants, previous, sibling, sibling_grant,
            reloads: AtomicUsize::new(0), restores: AtomicUsize::new(0),
            catalog_reads: AtomicUsize::new(0),
            catalog_report_active: AtomicBool::new(false),
            catalog_saved_disabled: AtomicBool::new(false),
            catalog_hide_local_target: AtomicBool::new(false),
            commit_pause: Mutex::new(None),
            restore_evidence: Mutex::new(None),
        })
    }

    fn homebrew(&self) -> PathBuf {
        self.home.path().join("homebrew")
    }

    pub(super) fn lifecycle(&self) -> staging::PluginLifecycle {
        staging::PluginLifecycle::for_homebrew(&self.homebrew())
    }

    pub(super) fn accepts_zip(&self, zip: &Path) -> bool {
        let root = std::fs::canonicalize(self.home.path()).unwrap();
        // Case under test is only the exact, scoped ZIP actually chosen by the picker.
        zip == root.join("next.zip") && validate_scoped_path(&root, zip).as_deref() == Some(zip)
    }

    fn check_target(
        &self, lifecycle: &staging::PluginLifecycle, owner: Option<u64>, name: &str,
    ) -> Result<(), staging::StageError> {
        if owner == Some(D0411_OWNER) && name == self.name && lifecycle.is_for_homebrew(&self.homebrew()) {
            Ok(())
        } else {
            Err(staging::StageError::PreconditionChanged)
        }
    }

    pub(super) fn commit(
        &self, plan: staging::StagedPlan, owner: Option<u64>,
    ) -> Result<(staging::CommitOutcome, staging::DiskGeneration), staging::StageError> {
        self.check_target(&plan.lifecycle(), owner, &plan.preview().plugin_name)?;
        let operation = if matches!(self.reply, D0411Reply::RollbackImport | D0411Reply::RollbackAckOnly) {
            staging::Operation::Rollback
        } else {
            staging::Operation::Upgrade
        };
        if plan.preview().operation != operation {
            return Err(staging::StageError::PreconditionChanged);
        }
        let committed = plan.commit_witnessed_for_test(owner, &self.grants)?;
        if let Some(pause) = self.commit_pause.lock().unwrap().take() {
            pause.published.send(()).expect("test must observe the committed package");
            pause.resume.recv_timeout(Duration::from_secs(12)).expect("test must release the worker");
        }
        Ok(committed)
    }

    fn stage_entries(&self, dir: &str) -> Vec<PathBuf> {
        let mut entries: Vec<_> = fs::read_dir(self.homebrew().join(".aurora-stage").join(dir))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort_unstable();
        entries
    }

    fn prewrite_evidence(&self) -> D0411PrewriteEvidence {
        let homebrew = self.homebrew();
        let plugins = homebrew.join("plugins");
        D0411PrewriteEvidence {
            state_bytes: fs::read(homebrew.join(".aurora-stage").join("state.json")).unwrap(),
            target_sha256: staging::compute_package_digest(&plugins.join(D0411_DIR)).unwrap(),
            sibling_sha256: staging::compute_package_digest(&plugins.join(D0411_SIBLING_DIR)).unwrap(),
            grants: self.grants.0.lock().unwrap().clone(),
            backup_paths: self.stage_entries("backups"),
        }
    }

    // This is a post-commit check: the target's old grant is now revoked.
    fn assert_sibling_unchanged(&self) {
        let state = self.lifecycle().load_state().unwrap();
        assert_eq!(state.plugins[D0411_SIBLING], self.sibling);
        let sibling_path = self.homebrew().join("plugins").join(D0411_SIBLING_DIR);
        assert_eq!(
            staging::compute_package_digest(&sibling_path).unwrap(),
            self.sibling.active.sha256
        );
        let entries = self.grants.0.lock().unwrap();
        assert_eq!(entries.as_slice(), std::slice::from_ref(&self.sibling_grant));
    }

    fn snapshot(&self, version: &str) -> Value {
        // A disk-like plugin inventory can still claim the current package is
        // enabled. The separate Loader setting is not derived from that list.
        let disabled_plugins = if self.reply == D0411Reply::ImportSettingsDisabledCandidate
            && version == D0411_NEXT_VERSION
        {
            json!([&self.name])
        } else {
            json!([])
        };
        json!({
            "version": {"current":"v3.3.1"},
            "plugins": [
                {"name": &self.name, "version":version,"load_type":1,"disabled":false},
                {"name": D0411_SIBLING, "version":"9.0.0","load_type":1,"disabled":false}
            ],
            "pluginOrder": [], "hiddenPlugins": [], "disabled_plugins": disabled_plugins, "sortPlugins": false
        })
    }

    pub(super) async fn reload(
        &self, receipt: &staging::CommitOutcome, witness: staging::DiskGeneration,
        source_version: Option<&str>,
        verify_published: impl std::future::Future<Output = Result<(), Failure>>,
        view_active: impl FnOnce() -> bool,
    ) -> Result<manage::ReloadWriteReceipt, Failure> {
        if receipt.plugin_name != self.name || receipt.dir_name != D0411_DIR {
            return Err(Failure::Session);
        }
        if receipt.operation == staging::Operation::Rollback {
            if source_version.is_some()
                || !matches!(self.reply, D0411Reply::RollbackImport | D0411Reply::RollbackAckOnly) {
                return Err(Failure::Session);
            }
            let values = self.snapshot(&self.previous.version);
            return manage::tests::d0411_reload_on_loopback(
                &receipt.plugin_name, &receipt.dir_name, &receipt.active.version, &values,
                self.reply == D0411Reply::RollbackImport, None, verify_published,
                || {
                    assert_eq!(self.reloads.fetch_add(1, Ordering::SeqCst), 0);
                    let state = self.lifecycle().load_state().unwrap();
                    assert_eq!(state.plugins[&self.name].active, self.previous);
                    assert_eq!(receipt.active, self.previous);
                    assert!(witness.matches_record(&state.plugins[&self.name]));
                    self.assert_sibling_unchanged();
                    for _ in 0..super::super::health_guard::MAX_CRASHES {
                        let _ = record_runtime_crash(&self.name);
                    }
                },
                view_active,
            ).await;
        }
        let source = source_version.ok_or(Failure::Session)?;
        // Distinct read-only inventory on the reload socket, not synthesized
        // from the expected prior version or the published candidate.
        let mut before = self.snapshot("1.0.0");
        match self.reply {
            D0411Reply::ReloadSourceVersionChanged => before["plugins"][0]["version"] = json!("1.1.0"),
            D0411Reply::ReloadSourceMemoryDisabled => before["plugins"][0]["disabled"] = json!(true),
            D0411Reply::ReloadSourceSettingsDisabled => before["disabled_plugins"] = json!([&self.name]),
            _ => {}
        }
        if matches!(self.reply, D0411Reply::ReloadSourceVersionChanged
            | D0411Reply::ReloadSourceMemoryDisabled | D0411Reply::ReloadSourceSettingsDisabled
            | D0411Reply::ReloadDiskWitnessChanged)
        {
            return manage::tests::d0411_reload_refused_on_loopback(
                &receipt.plugin_name, &receipt.dir_name, &receipt.active.version, source,
                &before, verify_published, view_active,
            ).await;
        }
        let mut values = self.snapshot(D0411_NEXT_VERSION);
        // Every Import* case emits the candidate's matching event; only the
        // independently requested Loader inventory/settings are varied.
        match self.reply {
            D0411Reply::ImportPreviousVersion => {
                values["plugins"][0]["version"] = json!(&self.previous.version);
            }
            D0411Reply::ImportDisabledCandidate => {
                values["plugins"][0]["disabled"] = json!(true);
            }
            D0411Reply::ImportMissingCandidate => {
                values["plugins"].as_array_mut().unwrap().remove(0);
            }
            _ => {}
        }
        let emit_import = matches!(
            self.reply,
            D0411Reply::Import
                | D0411Reply::ImportThenStaleCatalog
                | D0411Reply::ImportPreviousVersion
                | D0411Reply::ImportDisabledCandidate
                | D0411Reply::ImportSettingsDisabledCandidate
                | D0411Reply::ImportMissingCandidate
        );
        manage::tests::d0411_reload_on_loopback(
            &receipt.plugin_name, &receipt.dir_name, &receipt.active.version, &values,
            emit_import, Some((source, &before)), verify_published,
            || {
                assert_eq!(self.reloads.fetch_add(1, Ordering::SeqCst), 0);
                let homebrew = self.homebrew();
                let live = homebrew.join("plugins").join(D0411_DIR);
                let published: Value = serde_json::from_slice(&fs::read(live.join("package.json")).unwrap()).unwrap();
                assert_eq!(published["version"], D0411_NEXT_VERSION);
                assert_eq!(staging::compute_package_digest(&live).unwrap(), receipt.active.sha256);
                let stage = homebrew.join(".aurora-stage");
                let state = self.lifecycle().load_state().unwrap();
                let record = &state.plugins[&self.name];
                let backup = receipt.backup.as_ref().unwrap();
                assert_eq!(record.backup.as_ref(), Some(backup));
                assert_eq!(backup.identity, self.previous);
                assert!(witness.matches_record(record));
                if self.reply == D0411Reply::Import {
                    assert_eq!(self.lifecycle().verify_published_reload(receipt, witness), Ok(()));
                    for stale in [witness.stale_for_test(false), witness.stale_for_test(true)] {
                        assert_eq!(
                            self.lifecycle().verify_published_reload(receipt, stale),
                            Err(staging::StageError::PreconditionChanged),
                        );
                    }
                }
                assert_eq!(
                    staging::compute_package_digest(&stage.join("backups").join(&backup.backup_id)).unwrap(),
                    self.previous.sha256
                );
                self.assert_sibling_unchanged();
                // An isolation episode after dispatch is never cleared by a write receipt.
                for _ in 0..super::super::health_guard::MAX_CRASHES {
                    let _ = record_runtime_crash(&self.name);
                }
                assert!(plugin_is_quarantined(&self.name));
            },
            view_active,
        ).await
    }

    pub(super) fn restore(
        &self, lifecycle: &staging::PluginLifecycle, receipt: &staging::CommitOutcome,
        mut witness: staging::DiskGeneration, owner: Option<u64>,
    ) -> Result<staging::DiskRecovery, staging::StageError> {
        self.check_target(lifecycle, owner, &receipt.plugin_name)?;
        assert_eq!(self.restores.fetch_add(1, Ordering::SeqCst), 0);
        // Change only the recovery input. Keep the recorded active/backup pair
        // on disk, so stale-generation failures cannot be attributed to other guards.
        let mut receipt = receipt.clone();
        match self.reply {
            D0411Reply::StaleTransition => witness = witness.stale_for_test(false),
            D0411Reply::StaleGrantEpoch => witness = witness.stale_for_test(true),
            D0411Reply::WrongBackup => receipt.backup.as_mut().unwrap().backup_id.push_str("-wrong"),
            _ => {}
        }
        let before = self.disk_evidence();
        let result = lifecycle.restore_failed_disk_for_test(&receipt, witness, owner, &self.grants);
        let after = result.is_err().then(|| self.disk_evidence());
        *self.restore_evidence.lock().unwrap() = Some(D0411RestoreEvidence {
            result: result.clone(),
            before,
            after,
        });
        result
    }

    fn disk_evidence(&self) -> D0411DiskEvidence {
        let state = self.lifecycle().load_state().unwrap();
        let record = &state.plugins[&self.name];
        let backup = record.backup.as_ref().expect("upgrade created a backup before recovery");
        let live = self.homebrew().join("plugins").join(D0411_DIR);
        let backup_dir = self.homebrew().join(".aurora-stage").join("backups").join(&backup.backup_id);
        D0411DiskEvidence {
            live_package_sha256: staging::compute_package_digest(&live).unwrap(),
            backup_package_sha256: staging::compute_package_digest(&backup_dir).unwrap(),
            state,
        }
    }

    pub(super) async fn upgrade_source(&self) -> Result<manage::Snapshot, Failure> {
        let version = if self.reply == D0411Reply::SourceVersionChanged {
            "1.1.0"
        } else {
            "1.0.0"
        };
        let mut fresh = self.snapshot(version);
        match self.reply {
            D0411Reply::SourceMemoryDisabled => fresh["plugins"][0]["disabled"] = json!(true),
            D0411Reply::SourceSettingsDisabled => fresh["disabled_plugins"] = json!([&self.name]),
            _ => {}
        }
        manage::tests::d0411_inspect_on_loopback(&fresh).await
    }

    pub(super) async fn catalog(&self, order: &[String]) -> Option<Catalog> {
        self.catalog_reads.fetch_add(1, Ordering::SeqCst);
        let state = self.lifecycle().load_state().ok()?;
        let mut local = Inventory::scan_at(self.home.path());
        if self.catalog_hide_local_target.load(Ordering::Acquire) {
            // A separate inventory observation missed the candidate. Neither
            // the persisted package nor the independent Loader reply changed.
            local.plugins.retain(|plugin| plugin.name != self.name);
        }
        // Model a separate read-only Loader snapshot, not an echo of the disk.
        // Loader may still list the candidate after disk compensation, even
        // though neither its process nor a restored backend was verified.
        let reported = if self.catalog_report_active.load(Ordering::Acquire) {
            state.plugins.get(&self.name)?.active.version.as_str()
        } else if self.reply == D0411Reply::ImportThenStaleCatalog {
            self.previous.version.as_str()
        } else {
            D0411_NEXT_VERSION
        };
        let mut snapshot = self.snapshot(reported);
        if self.catalog_saved_disabled.load(Ordering::Acquire) {
            snapshot["disabled_plugins"] = json!([&self.name]);
        }
        let peer = manage::tests::d0411_inspect_on_loopback(&snapshot).await.ok()?;
        Some(Catalog::new(local, peer, Some(state), order))
    }
}

impl Drop for D0411Fixture {
    fn drop(&mut self) {
        // Only clear the synthetic test key; do not call host reset/dispatch APIs.
        let _ = lock_health_guard().on_user_retry(&self.name);
        quarantine_tokens().remove(&self.name);
    }
}

async fn d0411_collect(page: &mut Management, frame: u64) -> &'static str {
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if let Some(focus) = page.collect_stage(frame) {
                break focus;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("isolated stage operation did not return")
}

fn d0411_draw_stage_route(
    page: &mut Management,
    ctx: &egui::Context,
    focus: &mut crate::bigpicture::focus::Focus,
    protected: bool,
    backend: StageBackend,
) -> Option<Navigation> {
    d0411_draw_stage_route_for_owner(page, ctx, focus, protected, backend, Some(D0411_OWNER))
}

fn d0411_draw_stage_route_for_owner(
    page: &mut Management,
    ctx: &egui::Context,
    focus: &mut crate::bigpicture::focus::Focus,
    protected: bool,
    backend: StageBackend,
    owner: Option<u64>,
) -> Option<Navigation> {
    use crate::bigpicture::focus::Place;
    let viewport = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(960.0, 920.0));
    let theme = ui::Theme::default();
    let mut navigation = None;
    let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
        focus.begin_drawer(ui, None, true, |_| false, true);
        let mut rows = DrawerRows {
            ui, theme: &theme, focus, clip: viewport, span: viewport.x_range(),
            y: viewport.top() + 12.0, s: 1.0, active: !protected, place: Place::Page, open_style: true,
        };
        let frame = page.prepare_frame(owner, true, rows.active, owner.is_some() && backend.available());
        // Same early navigation as Management::show; never draw old review
        // rows on the frame that retires their account.
        if frame == FrameAction::FocusBack {
            if ctx.current_pass_index() == 0 {
                navigation = Some(Navigation::Focus(BACK));
            }
            return;
        }
        assert_eq!(frame, if protected { FrameAction::Protected } else { FrameAction::Proceed });
        let protected_frame = frame == FrameAction::Protected;
        let rt = tokio::runtime::Handle::current();
        let output = if page.has_unconfirmed_stage() {
            page.show_unconfirmed_stage(&mut rows, ctx, protected_frame)
        } else if page.stage_review.is_some() {
            page.show_stage_review(&mut rows, ctx.clone(), owner, protected_frame, backend.clone(),
                move |_| (rt, None, Vec::new()))
        } else if page.zip_picker.is_some() {
            page.show_stage_zip_picker(&mut rows, ctx.clone(), protected_frame, backend.clone(), &rt)
        } else {
            let blocked = protected_frame || std::mem::take(&mut page.suppress) || ctx.current_pass_index() != 0;
            let intent = if let Some(selected) = page.selected {
                page.catalog.as_ref().and_then(|catalog| catalog.details(&mut rows, selected, None))
            } else {
                controls::list(&mut rows, page.notice, page.refresh_error, page.catalog.as_ref(), true,
                    controls::UpdateCheckView { checking: false, failed: false, candidates: None },
                    controls::OverlapContext::default(), &mut page.catalog_search)
            };
            match intent.filter(|_| !blocked) {
                Some(controls::Intent::Select(selected)) => Some(page.select_management_item(selected)),
                Some(controls::Intent::Refresh) => page.launch_catalog_refresh(ctx.clone(), backend.clone(),
                    move |_| (rt, None, Vec::new())),
                Some(controls::Intent::InstallLocalZip) => {
                    let root = match &backend {
                        StageBackend::LoaderLoopback(fixture) => fs::canonicalize(fixture.home.path()).unwrap(),
                        StageBackend::Isolated(Some(fixture)) => fs::canonicalize(fixture.home.path()).unwrap(),
                        _ => unreachable!(),
                    };
                    page.zip_picker = Some(ZipPicker::open_at(ZipPickerMode::Install, root));
                    page.suppress = true;
                    Some(Navigation::Focus(BACK))
                }
                Some(controls::Intent::Update) => {
                    let root = match &backend {
                        StageBackend::Isolated(Some(fixture)) => fs::canonicalize(fixture.home.path()).unwrap(),
                        StageBackend::LoaderLoopback(fixture) => fs::canonicalize(fixture.home.path()).unwrap(),
                        _ => unreachable!(),
                    };
                    page.open_upgrade_picker(|mode| Some(ZipPicker::open_at(mode, root)))
                }
                Some(controls::Intent::Rollback) => {
                    page.trigger_stage_rollback(&rt, ctx.clone(), backend.clone())
                }
                Some(controls::Intent::Uninstall) => {
                    let target = page
                        .catalog
                        .as_ref()
                        .zip(page.selected)
                        .and_then(|(c, s)| c.uninstall_target(s).ok());
                    if let Some(plugin_name) = target {
                        page.launch_stage_uninstall_with_backend(&rt, ctx.clone(), plugin_name, backend.clone());
                        Some(Navigation::Focus(BACK))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        if ctx.current_pass_index() == 0 {
            navigation = output;
        }
    });
    crate::test_textures::finish_frame(ctx, &mut frame_output);
    navigation
}

async fn d0411_select_upgrade_zip(page: &mut Management, ctx: &egui::Context, fixture: &Arc<D0411Fixture>) {
    let mut section = SectionState::default();
    page.open(&mut section);
    // The initial list is an independent loopback Loader reply. No fixture
    // assignment to selected or zip_picker: activate the real rendered rows.
    let peer = manage::tests::d0411_inspect_on_loopback(&fixture.snapshot("1.0.0")).await.unwrap();
    page.catalog = Some(Catalog::new(Inventory::scan_at(fixture.home.path()), peer,
        Some(fixture.lifecycle().load_state().unwrap()), &[]));
    page.notice = Notice::Ready;
    let id = controls::selected_id(page.catalog.as_ref().unwrap().entries().iter()
        .find(|entry| entry.name == fixture.name).unwrap());
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(id);
    assert!(d0411_draw_stage_route(page, ctx, &mut focus, false, backend.clone()).is_none());
    assert!(page.selected.is_none());
    assert!(matches!(d0411_draw_stage_route(page, ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK));
    assert!(matches!(page.selected, Some(Selection::Loader(_))));
    focus.current = Some(id.with("update"));
    assert!(d0411_draw_stage_route(page, ctx, &mut focus, false, backend.clone()).is_none());
    assert!(page.zip_picker.is_none());
    assert!(matches!(d0411_draw_stage_route(page, ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK));
    let picker = page.zip_picker.as_ref().unwrap();
    assert!(matches!(&picker.mode, ZipPickerMode::Upgrade { plugin_name, expected_version }
        if plugin_name == &fixture.name && expected_version == "1.0.0"));
    let entry = picker.entries.iter().position(|item| item.name == "next.zip").unwrap();
    focus.current = Some(qa_id("decky-zip-picker-entry").with(entry));
    assert!(d0411_draw_stage_route(page, ctx, &mut focus, false, backend.clone()).is_none());
    assert!(page.stage_pending.is_none(), "opening input must not select the ZIP");
    assert!(!page.suppress, "opening suppression must be spent before the protected-frame check");
    assert!(d0411_draw_stage_route(page, ctx, &mut focus, true, backend.clone()).is_none());
    assert!(page.zip_picker.is_some() && page.stage_pending.is_none(),
        "protected input must not pick the ZIP even after opening suppression is spent");
    assert!(matches!(
        d0411_draw_stage_route(page, ctx, &mut focus, false, backend),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert!(page.stage_pending.as_ref().is_some_and(|job| !job.writing));
    assert!(page.zip_picker.is_none());
}

async fn d0411_wait_preview_reply(page: &Management) {
    tokio::time::timeout(Duration::from_secs(12), async {
        while !page.stage_pending.as_ref().unwrap().task.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("isolated ZIP preparation did not finish");
}

async fn d0411_prepare_upgrade(page: &mut Management, ctx: &egui::Context, fixture: &Arc<D0411Fixture>) {
    d0411_select_upgrade_zip(page, ctx, fixture).await;
    d0411_wait_preview_reply(page).await;
    let mut focus = crate::bigpicture::focus::Focus::default();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    assert!(matches!(
        d0411_draw_stage_route(page, ctx, &mut focus, false, backend),
        Some(Navigation::Focus(target)) if target == CANCEL
    ));
    let preview = page.stage_review.as_ref().unwrap().plan.preview();
    assert_eq!(preview.operation, staging::Operation::Upgrade);
    assert_eq!(preview.current.as_ref().unwrap().version, "1.0.0");
    assert_eq!(preview.target.version, D0411_NEXT_VERSION);
    assert!(!preview.target.root && preview.will_create_backup);
}

fn d0411_begin_refresh_from_list(page: &mut Management, ctx: &egui::Context, backend: &StageBackend) {
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(qa_id("decky-manage-refresh"));
    if page.suppress {
        assert!(d0411_draw_stage_route(page, ctx, &mut focus, false, backend.clone()).is_none());
        assert!(page.pending.is_none());
    }
    assert!(d0411_draw_stage_route(page, ctx, &mut focus, true, backend.clone()).is_none());
    assert!(page.pending.is_none(), "a protected frame must not even start a refresh");
    assert!(matches!(
        d0411_draw_stage_route(page, ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert!(page.pending.as_ref().is_some_and(|job| !job.writing));
}

async fn d0411_refresh_from_list(page: &mut Management, ctx: &egui::Context, backend: &StageBackend) {
    d0411_begin_refresh_from_list(page, ctx, backend);
    tokio::time::timeout(Duration::from_secs(12), async {
        while !page.collect() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("isolated management refresh did not return");
}

fn d0411_ui_context() -> egui::Context {
    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
    for font in [
        ui::widgets::font_medium(16.0), ui::widgets::font_semibold(20.0), ui::widgets::font_bold(24.0)
    ] {
        fonts.families.insert(font.family, fallback.clone());
    }
    ctx.set_fonts(fonts);
    ctx
}

async fn d0411_run_upgrade(name: &str, reply: D0411Reply) {
    let fixture = D0411Fixture::new(name, reply);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    // A previous successful sync leaves synced=true; a terminal failed-upgrade
    // reply must not retain that stale success receipt.
    page.stage_receipt = StageReceipt { synced: true };
    let before = fixture.prewrite_evidence();
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    // The focus row cannot commit on the first paint or in a protected frame.
    for protected in [false, true] {
        assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, protected, backend.clone()).is_none());
        assert!(page.stage_review.is_some() && page.stage_pending.is_none() && page.stage_view.is_none());
        assert_eq!(fixture.prewrite_evidence(), before, "blocked confirmation must leave disk and grants intact");
        assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
    }
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert!(page.stage_review.is_none());
    assert!(page.stage_pending.as_ref().is_some_and(|job| job.writing));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 1);
    assert!(plugin_is_quarantined(name) && !plugin_can_load(name));
    fixture.assert_sibling_unchanged();
    let live = fixture.homebrew().join("plugins").join(D0411_DIR);
    let package: Value = serde_json::from_slice(&fs::read(live.join("package.json")).unwrap()).unwrap();
    let state = fixture.lifecycle().load_state().unwrap();
    let live_record = &state.plugins[name];
    assert_eq!(staging::compute_package_digest(&live).unwrap(), live_record.active.sha256);
    if reply == D0411Reply::ImportThenStaleCatalog {
        // The write receipt was accepted; a later stale independent inventory
        // must neither be published nor used as authorization to restore/replay.
        assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
        assert_eq!(package["version"], D0411_NEXT_VERSION);
        assert_eq!(page.notice, Notice::Unknown);
        assert!(!page.stage_receipt.synced);
        assert!(page.catalog.is_none());
        assert_d0411_back_discards_picker_snapshot(&mut page, &fixture);
        return;
    }
    let diagnostic;
    let catalog = if reply == D0411Reply::Import {
        page.catalog.as_ref().unwrap()
    } else {
        assert!(page.catalog.is_none(), "do not publish a failed candidate");
        assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
        // The previous mock remains a separate diagnostic; publishing it into
        // management or the picker would confound disk recovery with live state.
        diagnostic = fixture.catalog(&[]).await.unwrap();
        &diagnostic
    };
    assert_eq!(catalog.staging.as_ref(), Some(&state));
    assert_eq!(
        catalog.local.plugins.iter().find(|plugin| plugin.name == name)
            .and_then(|plugin| plugin.version.as_deref()),
        Some(live_record.active.version.as_str())
    );
    let loader_entry = catalog.entries().iter().find(|plugin| plugin.name == name).unwrap();
    assert_eq!(loader_entry.version.as_deref(), Some(D0411_NEXT_VERSION));
    // This is a reported setting, not proof of successful backend startup.
    assert_eq!(
        loader_entry.disabled,
        reply == D0411Reply::ImportSettingsDisabledCandidate,
    );
    assert!(controls::message(page.notice).is_some());
    assert!(!page.stage_receipt.synced, "write/rollback is not backend readiness");
    match reply {
        D0411Reply::Import => {
            assert_eq!(page.notice, Notice::ReloadWrittenHealthUnknown);
            assert_eq!(page.refresh_error, None);
            assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
            assert_eq!(package["version"], D0411_NEXT_VERSION);
            assert_eq!(live_record.backup.as_ref().unwrap().identity, fixture.previous);
        }
        D0411Reply::AckOnly
        | D0411Reply::ImportPreviousVersion
        | D0411Reply::ImportDisabledCandidate
        | D0411Reply::ImportSettingsDisabledCandidate
        | D0411Reply::ImportMissingCandidate => {
            assert_eq!(page.notice, Notice::UpgradeRecovery { disk: staging::DiskRecovery::Restored });
            let failure = if reply == D0411Reply::AckOnly {
                Failure::Timeout
            } else {
                Failure::Unavailable
            };
            assert_eq!(page.refresh_error, Some(failure));
            assert_eq!(fixture.restores.load(Ordering::SeqCst), 1);
            assert_eq!(
                fixture.restore_evidence.lock().unwrap().as_ref().unwrap().result,
                Ok(staging::DiskRecovery::Restored),
            );
            assert_eq!(package["version"], "1.0.0");
            assert_eq!(live_record.active, fixture.previous);
            assert_ne!(loader_entry.version.as_deref(), Some(live_record.active.version.as_str()));
            let original: Value = serde_json::from_slice(&fs::read(live.join("plugin.json")).unwrap()).unwrap();
            assert_eq!(original["name"], name);
            assert_eq!(original["flags"], json!([]));
            assert_eq!(original["author"], "Fixture 1.0.0");
        }
        _ => {
            assert_eq!(page.notice, Notice::UpgradeRecovery { disk: staging::DiskRecovery::Unconfirmed });
            assert_eq!(page.refresh_error, Some(Failure::Timeout));
            assert_eq!(fixture.restores.load(Ordering::SeqCst), 1);
            assert_eq!(package["version"], D0411_NEXT_VERSION);
            assert_eq!(live_record.backup.as_ref().unwrap().identity, fixture.previous);
            let evidence = fixture.restore_evidence.lock().unwrap();
            let evidence = evidence.as_ref().expect("rejected recovery must retain its result");
            assert_eq!(evidence.result, Err(staging::StageError::PreconditionChanged));
            assert_eq!(evidence.before, *evidence.after.as_ref().expect("rejected recovery must capture disk"));
            assert_eq!(evidence.before.state, state);
            assert_eq!(evidence.before.live_package_sha256, live_record.active.sha256);
            assert_eq!(evidence.before.backup_package_sha256, fixture.previous.sha256);
        }
    }
    if reply == D0411Reply::Import {
        let before_refresh = fixture.prewrite_evidence();
        let backend = StageBackend::Isolated(Some(fixture.clone()));
        for _ in 0..2 {
            d0411_refresh_from_list(&mut page, &ctx, &backend).await;
            assert!(page.catalog.is_some(), "a corroborated read-only catalog is usable");
            assert_eq!(page.notice, Notice::ReloadWrittenHealthUnknown);
            assert!(!page.stage_receipt.synced && plugin_is_quarantined(name));
        }
        assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 3);
        assert_eq!(fixture.reloads.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.prewrite_evidence(), before_refresh);
    } else {
        assert_d0411_back_discards_picker_snapshot(&mut page, &fixture);
    }
}

fn assert_d0411_back_discards_picker_snapshot(page: &mut Management, fixture: &D0411Fixture) {
    let mut picker = Some(super::super::Snapshot {
        local: Inventory::scan_at(fixture.home.path()),
        runtime: Ok(()),
    });
    assert!(page.back(&mut SectionState::default()));
    assert!(page.sync_picker(&mut picker, &[]));
    let picker = picker.unwrap();
    assert!(picker.runtime.is_err());
    assert!(picker.local.unavailable && picker.local.plugins.is_empty());
}

#[tokio::test]
async fn d0411_zip_late_loader_readback_is_not_published_or_replayed() {
    d0411_run_upgrade("D0411 Fixture Late Catalog", D0411Reply::ImportThenStaleCatalog).await;
}

#[tokio::test]
async fn d0411_zip_post_confirm_readback_requires_matching_local_catalog() {
    let name = "D0411 Fixture Local Catalog Miss";
    let fixture = D0411Fixture::new(name, D0411Reply::Import);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    fixture.catalog_hide_local_target.store(true, Ordering::Release);

    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    assert_eq!(page.notice, Notice::Unknown);
    assert!(page.catalog.is_none() && !page.stage_receipt.synced);
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 1);
    let after_write = fixture.prewrite_evidence();
    let state = fixture.lifecycle().load_state().unwrap();
    assert_eq!(state.plugins[name].active.version, D0411_NEXT_VERSION);

    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert_eq!(page.notice, Notice::Unknown);
    assert!(page.catalog.is_none(), "refresh must also reject an uncorroborated entry");

    fixture.catalog_hide_local_target.store(false, Ordering::Release);
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert!(page.catalog.is_some(), "publish only a freshly corroborated catalog");
    assert!(!page.stage_receipt.synced && plugin_is_quarantined(name) && !plugin_can_load(name));
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 3);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.prewrite_evidence(), after_write, "refresh must not change disk or grants");
}

async fn d0411_manual_rollback_refresh(name: &str, reply: D0411Reply) {
    let fixture = D0411Fixture::new(name, reply);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let lifecycle = fixture.lifecycle();
    // Seed the reviewed backup with isolated files and grants only. The
    // confirmation below uses the management UI and its real staged worker.
    lifecycle.preview_upgrade_zip(&fixture.home.path().join("next.zip"), D0411_DIR).unwrap()
        .commit_with_grants(Some(D0411_OWNER), &fixture.grants).unwrap();
    fixture.catalog_report_active.store(true, Ordering::Release);
    let mut page = Management::default();
    page.open(&mut SectionState::default());
    page.grants.sync_owner(Some(D0411_OWNER));
    let catalog = fixture.catalog(&[]).await.unwrap();
    let index = catalog.entries().iter().position(|entry| entry.name == name).unwrap();
    page.catalog = Some(catalog);
    page.notice = Notice::Ready;
    page.selected = Some(Selection::Loader(index));
    page.upgrade_refresh_target = Some("Earlier unrelated plugin".to_owned());
    let plan = lifecycle.preview_rollback(name).unwrap();
    assert_eq!(page.accept_staged_plan(plan, ctx.cumulative_frame_nr()), CANCEL);
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.upgrade_refresh_target.as_deref(), Some(name));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    let expected = if reply == D0411Reply::RollbackImport {
        assert!(page.catalog.is_some() && page.refresh_error.is_none());
        assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 2);
        Notice::ReloadWrittenHealthUnknown
    } else {
        assert!(page.catalog.is_none());
        assert_eq!(page.refresh_error, Some(Failure::Timeout));
        assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 1);
        Notice::RollbackDiskOnly { grants: staging::GrantInvalidation::Cleared { revoked: 0 } }
    };
    assert_eq!(page.notice, expected);
    let before_refresh = fixture.prewrite_evidence();
    // No stale candidate catalog may be passed to the picker after rollback.
    fixture.catalog_report_active.store(false, Ordering::Release);
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert!(page.catalog.is_none());
    assert_eq!(page.notice, expected);
    assert_eq!(page.refresh_error, Some(Failure::Unavailable));
    fixture.catalog_report_active.store(true, Ordering::Release);
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert!(page.catalog.as_ref().unwrap().state.lists_enabled_version(name, &fixture.previous.version));
    assert_eq!(page.notice, expected);
    assert_eq!(page.upgrade_refresh_target.as_deref(), Some(name));
    assert!(page.refresh_error.is_none() && !page.stage_receipt.synced);
    assert!(plugin_is_quarantined(name) && !plugin_can_load(name));
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.prewrite_evidence(), before_refresh);
}

#[tokio::test]
async fn d0411_manual_rollback_keeps_health_unknown_across_catalog_refresh() {
    d0411_manual_rollback_refresh("D0411 Fixture Manual Rollback Import", D0411Reply::RollbackImport).await;
}

#[tokio::test]
async fn d0411_manual_rollback_timeout_hides_stale_catalog_without_reversing_disk() {
    d0411_manual_rollback_refresh("D0411 Fixture Manual Rollback Timeout", D0411Reply::RollbackAckOnly).await;
}

#[tokio::test]
async fn d0411_zip_review_cancel_preserves_disk_and_saved_grants() {
    let fixture = D0411Fixture::new("D0411 Fixture Cancel", D0411Reply::Import);
    let before = fixture.prewrite_evidence();
    let before_work = fixture.stage_entries("work");
    assert!(before_work.is_empty(), "fixture must start without leftover work");
    assert_eq!(before.grants.len(), 2, "fixture must include target and sibling grants");

    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    assert_eq!(fixture.prewrite_evidence(), before, "ZIP review is not a commit");
    let reviewed_work = fixture.stage_entries("work");
    assert_eq!(reviewed_work.len(), 1, "review must own one staged package");
    let cancelled_confirm = page.stage_review.as_ref().unwrap().confirm_id;

    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.default_focus());
    assert_eq!(focus.current, Some(qa_id(CANCEL)));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, true, backend.clone()).is_none());
    assert!(page.stage_review.is_some() && page.stage_pending.is_none() && page.stage_view.is_none());
    assert_eq!(fixture.stage_entries("work"), reviewed_work, "protected input must preserve the review");
    assert_eq!(fixture.prewrite_evidence(), before);
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert!(page.is_open() && page.stage_review.is_none() && page.stage_pending.is_none() && page.stage_view.is_none());
    assert!(page.suppress && page.upgrade_refresh_target.is_none());

    focus.current = Some(cancelled_confirm);
    // Exercise the old confirmation both during and after input suppression.
    for _ in 0..2 {
        assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    }
    assert!(page.stage_review.is_none() && page.stage_pending.is_none() && page.stage_view.is_none());
    assert_eq!(fixture.stage_entries("work"), before_work, "cancel must drop the staged package");
    assert_eq!(fixture.prewrite_evidence(), before, "cancel must keep live packages, state, backups and grants");
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn d0411_back_drops_queued_zip_review_before_return_to_catalog() {
    let fixture = D0411Fixture::new("D0411 Fixture Back Before Review", D0411Reply::Import);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    let before = fixture.prewrite_evidence();
    let before_work = fixture.stage_entries("work");
    d0411_select_upgrade_zip(&mut page, &ctx, &fixture).await;
    assert!(matches!(page.selected, Some(Selection::Loader(_))));
    // A ZIP prepare can complete just before Back while the detail has not
    // collected its result yet. Do not take the reply (that would show review).
    d0411_wait_preview_reply(&page).await;
    assert_eq!(fixture.stage_entries("work").len(), before_work.len() + 1);

    // Model the already displayed verification page, after its opening-input
    // fence elapsed. The active Back row must win over a ready review reply.
    page.suppress = false;
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(qa_id(BACK));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, true, backend.clone()).is_none());
    assert!(page.stage_pending.is_some() && page.stage_review.is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Back)
    ));
    assert!(page.stage_pending.is_some() && page.stage_review.is_none());
    // The production Panel routes Navigation::Back through this same handler.
    let mut section = SectionState::default();
    assert!(page.back(&mut section));
    assert!(page.is_open() && page.selected.is_none());
    assert!(page.stage_pending.is_none() && page.stage_review.is_none());
    assert!(!page.has_in_flight());
    assert!(page.collect_stage(ctx.cumulative_frame_nr()).is_none());
    assert_eq!(fixture.stage_entries("work"), before_work);

    // The cancelled reply cannot show a confirmation or accept a stray A
    // after returning to the catalog.
    focus.current = Some(qa_id("decky-manage-stage-confirm").with(ctx.cumulative_frame_nr()));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, true, backend.clone()).is_none());
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend).is_none());
    assert!(page.stage_review.is_none() && page.stage_pending.is_none());
    assert_eq!(fixture.prewrite_evidence(), before);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn d0411_back_retires_pending_preview_receiver_before_worker_returns() {
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    page.selected = Some(Selection::Loader(0));
    // The real ZIP worker publishes into this kind of channel after the
    // blocking preview returns. Model a late reply without touching packages.
    let (tx, rx) = mpsc::channel();
    page.stage_pending = Some(StagePending {
        task: tokio::spawn(std::future::pending::<()>()), rx, writing: false, downloading: false,
    });
    assert!(page.back(&mut section));
    assert!(page.is_open() && page.selected.is_none() && page.stage_pending.is_none());
    assert!(tx.send(StageReply::Prepared(Err(staging::StageError::PreconditionChanged))).is_err());
    assert!(!page.has_in_flight());
    assert!(page.collect_stage(1).is_none());
    assert!(page.stage_review.is_none());
}

#[tokio::test]
async fn d0411_zip_owner_change_cancels_original_review_without_writes() {
    let fixture = D0411Fixture::new("D0411 Fixture Owner Change Review", D0411Reply::Import);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    let before = fixture.prewrite_evidence();
    let before_work = fixture.stage_entries("work");
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;

    let mut focus = crate::bigpicture::focus::Focus::default();
    let stale_confirm = page.stage_review.as_ref().unwrap().confirm_id;
    focus.current = Some(stale_confirm);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(page.stage_review.is_some() && page.stage_pending.is_none());
    assert_eq!(fixture.stage_entries("work").len(), 1);
    // Even a protected frame can belong to a different logged-in account.
    let next_owner = Some(D0411_OWNER + 1);
    assert!(matches!(
        d0411_draw_stage_route_for_owner(&mut page, &ctx, &mut focus, true, backend.clone(), next_owner),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.grants.owner, next_owner);
    assert!(page.stage_review.is_none() && page.stage_pending.is_none() && page.stage_view.is_none());
    // Reusing the old confirm row must not start a write in the next account.
    focus.current = Some(stale_confirm);
    for _ in 0..2 {
        assert!(d0411_draw_stage_route_for_owner(&mut page, &ctx, &mut focus, false, backend.clone(), next_owner).is_none());
    }
    assert_eq!(fixture.stage_entries("work"), before_work);
    assert_eq!(fixture.prewrite_evidence(), before);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn d0411_zip_manual_refresh_reconciles_disk_and_loader_without_replaying() {
    let fixture = D0411Fixture::new("D0411 Fixture Manual Refresh", D0411Reply::AckOnly);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;

    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    let recovered = Notice::UpgradeRecovery { disk: staging::DiskRecovery::Restored };
    assert_eq!(page.notice, recovered);
    assert!(page.catalog.is_none());
    let before = fixture.prewrite_evidence();

    // A well-formed but stale candidate listing cannot obscure the disk
    // receipt. Neither may a matching version with split disable settings.
    for same_version in [false, true] {
        fixture.catalog_report_active.store(same_version, Ordering::Release);
        fixture.catalog_saved_disabled.store(same_version, Ordering::Release);
        d0411_refresh_from_list(&mut page, &ctx, &backend).await;
        assert_eq!(page.notice, recovered);
        assert_eq!(page.refresh_error, Some(Failure::Unavailable));
        assert!(page.catalog.is_none());
        assert_eq!(page.upgrade_refresh_target.as_deref(), Some(fixture.name.as_str()));
    }
    assert_d0411_back_discards_picker_snapshot(&mut page, &fixture);
    page.open(&mut SectionState::default());
    assert_eq!(page.notice, recovered, "the recovery notice survives a reopened page until reconciliation");
    fixture.catalog_saved_disabled.store(false, Ordering::Release);
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert_eq!(page.notice, recovered);
    assert_eq!(page.refresh_error, None);
    assert_eq!(page.upgrade_refresh_target.as_deref(), Some(fixture.name.as_str()));
    assert!(page.catalog.as_ref().unwrap().state.lists_enabled_version(&fixture.name, "1.0.0"));
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 3);

    d0411_begin_refresh_from_list(&mut page, &ctx, &backend);
    page.blur();
    assert!(page.pending.is_none() && page.catalog.is_none());
    assert_eq!(page.notice, recovered, "aborting a read must not expire the disk receipt");
    assert_d0411_back_discards_picker_snapshot(&mut page, &fixture);
    page.open(&mut SectionState::default());
    assert_eq!(page.notice, recovered);

    fixture.catalog_report_active.store(false, Ordering::Release);
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert_eq!(page.notice, recovered);
    assert_eq!(page.refresh_error, Some(Failure::Unavailable));
    assert!(page.catalog.is_none(), "a later refresh must also reject a stale listing");
    fixture.catalog_report_active.store(true, Ordering::Release);

    let entrypoint = fixture.homebrew().join("plugins").join(D0411_DIR).join("dist/index.js");
    let original = fs::read(&entrypoint).unwrap();
    fs::write(&entrypoint, b"export default 0;").unwrap();
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert_eq!(page.notice, recovered);
    assert_eq!(page.refresh_error, Some(Failure::Unavailable));
    assert!(page.catalog.is_none(), "matching metadata is not proof of identical code");

    fs::write(&entrypoint, original).unwrap();
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert_eq!(page.notice, recovered);
    assert_eq!(page.refresh_error, None);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.prewrite_evidence(), before, "Refresh is read-only, including the isolated grants and backup");
    assert!(!page.stage_receipt.synced && plugin_is_quarantined(&fixture.name));

    let mut picker = None;
    assert!(page.back(&mut SectionState::default()));
    assert!(page.sync_picker(&mut picker, &[]));
    let picker = picker.unwrap();
    assert!(picker.runtime.is_ok());
    let entry = picker.local.plugins.iter().find(|plugin| plugin.name == fixture.name).unwrap();
    assert_eq!(entry.loaded_version.as_deref(), Some("1.0.0"));
    assert!(plugin_is_quarantined(&fixture.name), "metadata is not backend startup evidence");
}

async fn d0411_reject_changed_source(name: &str, reply: D0411Reply) {
    let fixture = D0411Fixture::new(name, reply);
    let before = fixture.prewrite_evidence();
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend),
        Some(Navigation::Focus(target)) if target == BACK));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    assert_eq!(page.notice, Notice::StageFailed(StageFailure::PreconditionChanged));
    assert!(page.catalog.is_none());
    assert_eq!(fixture.prewrite_evidence(), before);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn d0411_zip_confirm_stale_loader_source_never_publishes_or_reloads() {
    d0411_reject_changed_source("D0411 Fixture Changed Source", D0411Reply::SourceVersionChanged).await;
}

#[tokio::test]
async fn d0411_zip_confirm_disabled_loader_source_never_publishes_or_reloads() {
    for (name, reply) in [
        ("D0411 Fixture Newly Disabled Memory", D0411Reply::SourceMemoryDisabled),
        ("D0411 Fixture Newly Disabled Settings", D0411Reply::SourceSettingsDisabled),
    ] {
        d0411_reject_changed_source(name, reply).await;
    }
}

#[tokio::test]
async fn d0411_zip_post_publish_source_change_prevents_reload_and_only_restores_disk() {
    for (name, reply) in [
        ("D0411 Fixture Reload Socket Version", D0411Reply::ReloadSourceVersionChanged),
        ("D0411 Fixture Reload Socket Memory", D0411Reply::ReloadSourceMemoryDisabled),
        ("D0411 Fixture Reload Socket Saved", D0411Reply::ReloadSourceSettingsDisabled),
    ] {
        let fixture = D0411Fixture::new(name, reply);
        let ctx = d0411_ui_context();
        let backend = StageBackend::Isolated(Some(fixture.clone()));
        let mut page = Management::default();
        d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
        let mut focus = crate::bigpicture::focus::Focus::default();
        focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
        assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
        assert!(matches!(
            d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend),
            Some(Navigation::Focus(target)) if target == BACK
        ));
        assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
        // The pre-publication source was acceptable, but the new socket's
        // independent read invalidated dispatch. Only disk compensation.
        assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.restores.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
        assert_eq!(page.notice, Notice::UpgradeRecovery { disk: staging::DiskRecovery::Restored });
        assert_eq!(page.refresh_error, Some(Failure::Unavailable));
        assert!(page.catalog.is_none() && !page.stage_receipt.synced);
        let state = fixture.lifecycle().load_state().unwrap();
        assert_eq!(state.plugins[name].active, fixture.previous);
        assert_eq!(
            staging::compute_package_digest(&fixture.homebrew().join("plugins").join(D0411_DIR)).unwrap(),
            fixture.previous.sha256,
        );
        fixture.assert_sibling_unchanged();
    }
}

#[tokio::test]
async fn d0411_zip_dispatch_socket_disk_witness_refuses_superseding_bytes_or_generation() {
    for (name, changed_bytes) in [
        ("D0411 Fixture Dispatch Changed Bytes", true),
        ("D0411 Fixture Dispatch Changed Generation", false),
    ] {
        let fixture = D0411Fixture::new(name, D0411Reply::ReloadDiskWitnessChanged);
        let ctx = d0411_ui_context();
        let backend = StageBackend::Isolated(Some(fixture.clone()));
        let mut page = Management::default();
        d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
        let (published, committed) = tokio::sync::oneshot::channel();
        let (resume, wait_for_dispatch) = mpsc::channel();
        *fixture.commit_pause.lock().unwrap() = Some(D0411CommitPause { published, resume: wait_for_dispatch });
        let mut focus = crate::bigpicture::focus::Focus::default();
        focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
        assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
        assert!(matches!(
            d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend),
            Some(Navigation::Focus(target)) if target == BACK
        ));
        tokio::time::timeout(Duration::from_secs(12), committed)
            .await.expect("isolated commit did not publish").expect("isolated commit failed");
        assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
        let published_disk = fixture.disk_evidence();
        // The independent source reply will still agree; only the exact disk
        // witness gate detects these superseding states. Modify fixture only.
        if changed_bytes {
            let entry = fixture.homebrew().join("plugins").join(D0411_DIR).join("dist/index.js");
            fs::write(entry, b"export default \"changed after publish\";").unwrap();
        } else {
            let mut state = fixture.lifecycle().load_state().unwrap();
            state.plugins.get_mut(name).unwrap().transition_count += 1;
            fs::write(fixture.homebrew().join(".aurora-stage/state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
        }
        let changed = fixture.prewrite_evidence();
        assert_ne!(fixture.disk_evidence(), published_disk);
        resume.send(()).unwrap();
        assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
        assert_eq!(page.notice, Notice::UpgradeRecovery { disk: staging::DiskRecovery::Unconfirmed });
        assert_eq!(page.refresh_error, Some(Failure::Unavailable));
        assert!(page.catalog.is_none() && !page.stage_receipt.synced);
        assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.restores.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
        {
            let evidence = fixture.restore_evidence.lock().unwrap();
            let evidence = evidence.as_ref().unwrap();
            assert!(evidence.result.is_err());
            assert_eq!(evidence.after.as_ref(), Some(&evidence.before));
        }
        assert_eq!(fixture.prewrite_evidence(), changed);
        fixture.assert_sibling_unchanged();
    }
}

#[tokio::test]
async fn d0411_zip_ack_import_readback_keeps_backend_health_unknown_and_isolated() {
    for (name, reply) in [
        ("D0411 Fixture Import", D0411Reply::Import),
        ("D0411 Fixture Old Readback", D0411Reply::ImportPreviousVersion),
        ("D0411 Fixture Disabled Readback", D0411Reply::ImportDisabledCandidate),
        ("D0411 Fixture Missing Readback", D0411Reply::ImportMissingCandidate),
    ] {
        d0411_run_upgrade(name, reply).await;
    }
}

#[tokio::test]
async fn d0411_zip_disk_like_catalog_cannot_override_loader_disabled_setting() {
    d0411_run_upgrade(
        "D0411 Fixture Settings Disabled",
        D0411Reply::ImportSettingsDisabledCandidate,
    ).await;
}

#[tokio::test]
async fn d0411_zip_ack_only_restores_the_witnessed_disk_backup_without_replay() {
    d0411_run_upgrade("D0411 Fixture Timeout", D0411Reply::AckOnly).await;
}

#[tokio::test]
async fn d0411_zip_stale_generation_and_wrong_backup_do_not_restore_disk() {
    for (name, reply) in [
        ("D0411 Fixture Stale Transition", D0411Reply::StaleTransition),
        ("D0411 Fixture Stale Epoch", D0411Reply::StaleGrantEpoch),
        ("D0411 Fixture Wrong Backup", D0411Reply::WrongBackup),
    ] {
        d0411_run_upgrade(name, reply).await;
    }
}

#[tokio::test]
async fn d0411_zip_back_after_disk_publish_retires_the_old_view() {
    let fixture = D0411Fixture::new("D0411 Fixture Back After Publish", D0411Reply::AckOnly);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    let (published, committed) = tokio::sync::oneshot::channel();
    let (resume, wait_for_back) = mpsc::channel();
    *fixture.commit_pause.lock().unwrap() = Some(D0411CommitPause { published, resume: wait_for_back });
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert!(page.stage_pending.as_ref().is_some_and(|job| job.writing));
    let view = page.stage_view.as_ref().unwrap().clone();
    tokio::time::timeout(Duration::from_secs(12), committed)
        .await.expect("isolated commit did not publish").expect("isolated commit failed");
    let published_disk = fixture.disk_evidence();
    assert_eq!(published_disk.state.plugins[&fixture.name].active.version, D0411_NEXT_VERSION);
    assert_eq!(published_disk.backup_package_sha256, fixture.previous.sha256);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);

    let mut section = SectionState::default();
    assert!(page.back(&mut section));
    assert!(!page.is_open() && page.stage_pending.is_none() && page.stage_view.is_none());
    assert!(!view.load(Ordering::Acquire));
    assert!(page.has_in_flight(), "successor work must wait for the retiring disk transaction");
    assert_eq!(page.notice, Notice::Unknown);
    let mut picker = None;
    assert!(page.sync_picker(&mut picker, &[]));
    page.open(&mut section);
    assert!(page.has_in_flight());

    let retiring = page.retiring_stage.as_mut().unwrap();
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(12), retiring)
        .await.expect("isolated retire did not finish").expect("isolated task failed");
    assert!(!page.has_in_flight());
    assert!(page.collect_stage(ctx.cumulative_frame_nr()).is_none());
    assert!(page.catalog.is_none());
    assert_eq!(page.notice, Notice::Unknown, "a retired view cannot publish into its successor");
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.restore_evidence.lock().unwrap().as_ref().unwrap().result,
        Ok(staging::DiskRecovery::Restored),
    );
    let state = fixture.lifecycle().load_state().unwrap();
    assert_eq!(state.plugins[&fixture.name].active, fixture.previous);
    let live = fixture.homebrew().join("plugins").join(D0411_DIR);
    assert_eq!(staging::compute_package_digest(&live).unwrap(), fixture.previous.sha256);
    fixture.assert_sibling_unchanged();
}

#[tokio::test]
async fn d0411_zip_owner_change_after_publish_retires_old_reload() {
    let fixture = D0411Fixture::new("D0411 Fixture Owner Change Published", D0411Reply::AckOnly);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    let (published, committed) = tokio::sync::oneshot::channel();
    let (resume, wait_for_switch) = mpsc::channel();
    *fixture.commit_pause.lock().unwrap() = Some(D0411CommitPause { published, resume: wait_for_switch });
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    let view = page.stage_view.as_ref().unwrap().clone();
    tokio::time::timeout(Duration::from_secs(12), committed)
        .await.expect("isolated commit did not publish").expect("isolated commit failed");
    let published_disk = fixture.disk_evidence();
    assert_eq!(published_disk.state.plugins[&fixture.name].active.version, D0411_NEXT_VERSION);
    assert_eq!(published_disk.backup_package_sha256, fixture.previous.sha256);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);

    let next_owner = Some(D0411_OWNER + 1);
    assert!(matches!(
        d0411_draw_stage_route_for_owner(&mut page, &ctx, &mut focus, true, backend, next_owner),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert!(page.is_open() && page.stage_pending.is_none() && page.stage_view.is_none());
    assert_eq!(page.grants.owner, next_owner);
    assert!(!view.load(Ordering::Acquire));
    assert!(page.has_in_flight(), "new account cannot overtake the retiring disk transaction");
    assert_eq!(page.notice, Notice::Unknown);

    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(12), page.retiring_stage.as_mut().unwrap())
        .await.expect("isolated retire did not finish").expect("isolated task failed");
    assert!(!page.has_in_flight() && page.catalog.is_none());
    assert!(page.collect_stage(ctx.cumulative_frame_nr()).is_none());
    assert_eq!(page.notice, Notice::Unknown, "retiring view cannot publish a new-account receipt");
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.catalog_reads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.restore_evidence.lock().unwrap().as_ref().unwrap().result,
        Ok(staging::DiskRecovery::Restored),
    );
    let state = fixture.lifecycle().load_state().unwrap();
    assert_eq!(state.plugins[&fixture.name].active, fixture.previous);
    assert_eq!(staging::compute_package_digest(&fixture.homebrew().join("plugins").join(D0411_DIR)).unwrap(),
        fixture.previous.sha256);
    fixture.assert_sibling_unchanged();
}

#[tokio::test]
async fn d0411_isolated_stage_never_falls_back_when_configuration_is_missing() {
    let fixture = D0411Fixture::new("D0411 Fixture Missing", D0411Reply::AckOnly);
    let ctx = d0411_ui_context();
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    let path = fixture.home.path().join("next.zip");
    page.launch_stage_zip(
        &tokio::runtime::Handle::current(), ctx.clone(), path,
        ZipPickerMode::Upgrade { plugin_name: fixture.name.clone(), expected_version: "1.0.0".to_owned() },
        StageBackend::Isolated(None),
    );
    assert!(page.stage_pending.is_none() && page.stage_review.is_none());
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    let plan = page.stage_review.take().unwrap().plan;
    page.launch_stage_commit(ctx, Some(D0411_OWNER), plan, StageBackend::Isolated(None),
        |_| panic!("disabled harness must not obtain production inputs"));
    assert!(page.stage_pending.is_none());
    assert_eq!(fixture.lifecycle().load_state().unwrap().plugins[&fixture.name].active, fixture.previous);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn d0411_real_management_route_select_cancel_reselect_confirm_and_telemetry() {
    let name = "D0411 Fixture Full Route Telemetry";
    let fixture = D0411Fixture::new(name, D0411Reply::AckOnly);
    let before = fixture.prewrite_evidence();
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();

    let closed = page.qa_telemetry();
    assert!(!closed.open && closed.route == ManagementRouteStage::Closed);
    assert!(!closed.loader_health.connected && !closed.loader_health.backend_health_verified);

    // 1. Open -> Select -> Update -> ZIP Picker -> StageVerifying -> StageReview.
    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    let rev_cancel = page.qa_telemetry();
    assert!(rev_cancel.open);
    assert_eq!(rev_cancel.route, ManagementRouteStage::StageReview);
    assert_eq!(rev_cancel.stage_operation, Some("upgrade"));
    assert!(rev_cancel.loader_health.connected && rev_cancel.loader_health.version_supported);
    assert_eq!(rev_cancel.loader_health.inconsistent_count, 0);
    assert!(!rev_cancel.loader_health.backend_health_verified);

    // 2. Activate native Cancel on StageReview; return cleanly to PluginDetail with zero writes.
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.default_focus());
    assert_eq!(focus.current, Some(qa_id(CANCEL)));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, true, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    let cancelled = page.qa_telemetry();
    assert_eq!(cancelled.route, ManagementRouteStage::PluginDetail);
    assert_eq!(cancelled.stage_operation, None);
    assert!(!cancelled.pending_upgrade_reconcile);
    assert_eq!(fixture.prewrite_evidence(), before);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);

    // 3. Re-select Update plugin -> ZIP Picker -> next.zip -> StageReview from the returned detail page.
    let entry_id = controls::selected_id(
        page.catalog.as_ref().unwrap().entries().iter().find(|e| e.name == name).unwrap(),
    );
    focus.current = Some(entry_id.with("update"));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    let picker_tel = page.qa_telemetry();
    assert_eq!(picker_tel.route, ManagementRouteStage::ZipPicker);
    assert_eq!(picker_tel.stage_operation, Some("upgrade"));

    let zip_idx = page.zip_picker.as_ref().unwrap().entries.iter().position(|i| i.name == "next.zip").unwrap();
    focus.current = Some(qa_id("decky-zip-picker-entry").with(zip_idx));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::StageVerifying);
    d0411_wait_preview_reply(&page).await;
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == CANCEL
    ));
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::StageReview);

    // 4. Confirm upgrade once on a later active frame -> ACK-only timeout -> disk restored.
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::StageApplying);
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    let outcome = page.qa_telemetry();
    assert_eq!(outcome.route, ManagementRouteStage::CatalogList);
    assert_eq!(outcome.notice, "disk_restored");
    assert_eq!(outcome.refresh_error, Some("timeout"));
    assert!(outcome.pending_upgrade_reconcile && !outcome.stage_synced);
    assert!(!outcome.loader_health.connected && !outcome.loader_health.backend_health_verified);
    assert!(outcome.loader_health.quarantined_count >= 1);

    // 5. Manual Refresh reconciles disk + Loader without claiming backend readiness.
    fixture.catalog_report_active.store(true, Ordering::Release);
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    let refreshed = page.qa_telemetry();
    assert_eq!(refreshed.notice, "disk_restored");
    assert_eq!(refreshed.refresh_error, None);
    assert!(refreshed.loader_health.connected && refreshed.loader_health.version_supported);
    assert_eq!(refreshed.loader_health.inconsistent_count, 0);
    assert!(!refreshed.loader_health.backend_health_verified && !refreshed.stage_synced);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn d0411_precondition_reject_clears_reconcile_trap_for_manual_refresh() {
    let name = "D0411 Fixture Precondition Refresh";
    let fixture = D0411Fixture::new(name, D0411Reply::SourceSettingsDisabled);
    let before = fixture.prewrite_evidence();
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();

    d0411_prepare_upgrade(&mut page, &ctx, &fixture).await;
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    assert_eq!(page.notice, Notice::StageFailed(StageFailure::PreconditionChanged));
    assert!(page.catalog.is_none());
    assert!(page.upgrade_refresh_target.is_none(), "pre-commit reject must not arm post-write reconcile");
    let after_reject = page.qa_telemetry();
    assert_eq!(after_reject.notice, "precondition_changed");
    assert!(!after_reject.pending_upgrade_reconcile);
    assert_eq!(fixture.prewrite_evidence(), before);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);

    // Manual Refresh afterwards reads the fresh Loader catalog cleanly (even when
    // Loader's live memory bit and saved disabled setting disagree) instead of
    // getting trapped in Notice::Unknown.
    fixture.catalog_report_active.store(true, Ordering::Release);
    fixture.catalog_saved_disabled.store(true, Ordering::Release);
    d0411_refresh_from_list(&mut page, &ctx, &backend).await;
    assert_eq!(page.notice, Notice::Ready);
    assert!(page.catalog.is_some());
    assert_eq!(page.refresh_error, None);
    let refreshed = page.qa_telemetry();
    assert!(refreshed.loader_health.connected && refreshed.loader_health.version_supported);
    assert_eq!(refreshed.loader_health.inconsistent_count, 1);
    assert!(!refreshed.loader_health.backend_health_verified);
    assert_eq!(
        page.catalog.as_ref().unwrap().state.plugin_loader_state(name, Some("1.0.0")),
        manage::PluginLoaderState::StateInconsistent {
            memory_disabled: false,
            saved_disabled: true,
        }
    );
    assert_eq!(fixture.prewrite_evidence(), before);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.restores.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn d0411_real_detail_rollback_button_routes_cancel_then_confirm_with_telemetry() {
    let name = "D0411 Fixture Real Detail Rollback";
    let fixture = D0411Fixture::new(name, D0411Reply::RollbackImport);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let lifecycle = fixture.lifecycle();
    // Seed a verified upgrade backup; all UI routing below goes through rendered rows.
    lifecycle
        .preview_upgrade_zip(&fixture.home.path().join("next.zip"), D0411_DIR)
        .unwrap()
        .commit_with_grants(Some(D0411_OWNER), &fixture.grants)
        .unwrap();
    let before_rollback = fixture.prewrite_evidence();
    fixture.catalog_report_active.store(true, Ordering::Release);

    let mut page = Management::default();
    page.open(&mut SectionState::default());
    page.grants.sync_owner(Some(D0411_OWNER));
    page.catalog = Some(fixture.catalog(&[]).await.unwrap());
    page.notice = Notice::Ready;

    // 1. Select plugin from CatalogList -> PluginDetail.
    let entry_id = controls::selected_id(
        page.catalog.as_ref().unwrap().entries().iter().find(|e| e.name == name).unwrap(),
    );
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(entry_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::PluginDetail);

    // 2. Activate rendered Roll back plugin button -> StageVerifying -> StageReview -> Cancel.
    focus.current = Some(entry_id.with("rollback"));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::StageVerifying);
    d0411_wait_preview_reply(&page).await;
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == CANCEL
    ));
    let review_tel = page.qa_telemetry();
    assert_eq!(review_tel.route, ManagementRouteStage::StageReview);
    assert_eq!(review_tel.stage_operation, Some("rollback"));

    focus.current = Some(page.default_focus());
    assert_eq!(focus.current, Some(qa_id(CANCEL)));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, true, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::PluginDetail);
    assert_eq!(fixture.prewrite_evidence(), before_rollback);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 0);

    // 3. Re-activate Roll back plugin -> Confirm on later active frame -> ReloadWrittenHealthUnknown.
    focus.current = Some(entry_id.with("rollback"));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    d0411_wait_preview_reply(&page).await;
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == CANCEL
    ));
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, true, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    let outcome = page.qa_telemetry();
    assert_eq!(outcome.notice, "backend_unknown");
    assert!(!outcome.stage_synced && !outcome.loader_health.backend_health_verified);
    assert!(outcome.loader_health.connected && outcome.loader_health.version_supported);
    assert_eq!(fixture.reloads.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.lifecycle().load_state().unwrap().plugins[name].active, fixture.previous);
}

#[tokio::test]
async fn d0411_loader_health_telemetry_json_contract_tracks_inconsistency_and_close() {
    let name = "D0411 Fixture Telemetry Json";
    let fixture = D0411Fixture::new(name, D0411Reply::Import);
    fixture.catalog_report_active.store(true, Ordering::Release);
    fixture.catalog_saved_disabled.store(true, Ordering::Release);

    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    page.catalog = Some(fixture.catalog(&[]).await.unwrap());
    page.notice = Notice::Ready;

    let serialized = serde_json::to_value(page.qa_telemetry()).unwrap();
    assert_eq!(serialized["open"], json!(true));
    assert_eq!(serialized["route"], json!("catalog_list"));
    assert_eq!(serialized["notice"], json!("ready"));
    assert_eq!(serialized["stage_operation"], Value::Null);
    assert_eq!(serialized["stage_synced"], json!(false));
    assert_eq!(serialized["pending_upgrade_reconcile"], json!(false));
    assert_eq!(serialized["refresh_error"], Value::Null);
    assert_eq!(serialized["loader_health"]["connected"], json!(true));
    assert_eq!(serialized["loader_health"]["loader_version"], json!("v3.3.1"));
    assert_eq!(serialized["loader_health"]["version_supported"], json!(true));
    assert_eq!(serialized["loader_health"]["total_plugins"], json!(2));
    assert_eq!(serialized["loader_health"]["enabled_plugins"], json!(1));
    assert_eq!(serialized["loader_health"]["inconsistent_count"], json!(1));
    assert_eq!(serialized["loader_health"]["backend_health_verified"], json!(false));
    let rendered = serialized.to_string();
    assert!(!rendered.contains(&fixture.home.path().to_string_lossy().to_string()));

    page.close();
    let closed = serde_json::to_value(page.qa_telemetry()).unwrap();
    assert_eq!(closed["open"], json!(false));
    assert_eq!(closed["route"], json!("closed"));
    assert_eq!(closed["loader_health"]["connected"], json!(false));
    assert_eq!(closed["loader_health"]["backend_health_verified"], json!(false));
}

#[tokio::test]
async fn d0411_stage_review_transition_and_protected_frame_always_request_repaint() {
    use crate::bigpicture::focus::Place;

    let name = "D0411 Fixture Repaint No Stall";
    let fixture = D0411Fixture::new(name, D0411Reply::Import);
    let ctx = d0411_ui_context();
    let backend = StageBackend::Isolated(Some(fixture.clone()));
    let mut page = Management::default();

    d0411_select_upgrade_zip(&mut page, &ctx, &fixture).await;
    d0411_wait_preview_reply(&page).await;

    let viewport = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(960.0, 920.0));
    let theme = ui::Theme::default();
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(qa_id("decky-manage-refresh"));

    // 1. If the worker's completion wakeup lands on a protected frame, the
    // verification screen must schedule an immediate follow-up repaint rather
    // than stalling indefinitely before collecting StageReview.
    let mut protected_nav = None;
    let mut protected_out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
        focus.begin_drawer(ui, None, true, |_| false, true);
        let mut rows = DrawerRows {
            ui, theme: &theme, focus: &mut focus, clip: viewport, span: viewport.x_range(),
            y: viewport.top() + 12.0, s: 1.0, active: false, place: Place::Page, open_style: true,
        };
        protected_nav = page.show_unconfirmed_stage(&mut rows, ui.ctx(), true);
    });
    crate::test_textures::finish_frame(&ctx, &mut protected_out);
    assert!(protected_nav.is_none());
    assert!(page.stage_pending.is_some() && page.stage_review.is_none());
    assert!(
        protected_out.viewport_output.values().any(|v| v.repaint_delay.is_zero()),
        "protected frame with pending stage must request an immediate repaint"
    );

    // 2. On the active frame that collects Prepared(Ok(plan)), show_unconfirmed_stage
    // transitions into StageReview AND requests an immediate repaint so the
    // confirm/cancel dialog paints on the very next frame without needing new input.
    let mut collect_nav = None;
    let mut collect_out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
        focus.begin_drawer(ui, None, true, |_| false, true);
        let mut rows = DrawerRows {
            ui, theme: &theme, focus: &mut focus, clip: viewport, span: viewport.x_range(),
            y: viewport.top() + 12.0, s: 1.0, active: true, place: Place::Page, open_style: true,
        };
        collect_nav = page.show_unconfirmed_stage(&mut rows, ui.ctx(), false);
    });
    crate::test_textures::finish_frame(&ctx, &mut collect_out);
    assert!(matches!(collect_nav, Some(Navigation::Focus(target)) if target == CANCEL));
    assert!(page.stage_review.is_some() && page.stage_pending.is_none());
    assert!(
        collect_out.viewport_output.values().any(|v| v.repaint_delay.is_zero()),
        "StageReview transition must request an immediate repaint so the confirm/cancel modal surfaces"
    );
    // Clean up review via native Cancel without touching disk.
    focus.current = Some(qa_id(CANCEL));
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend),
        Some(Navigation::Focus(target)) if target == BACK
    ));
}


fn w52_stage_error_page(scope: DetailStageScope) -> (Management, SectionState) {
    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    page.catalog = Some(w52_plugin_focus_catalog());
    page.notice = Notice::Ready;
    assert!(!page.sync_detail_stage_scope(Some(scope)));
    assert!(matches!(page.select_management_item(Selection::Loader(0)), Navigation::Focus(BACK)));
    (page, section)
}

// Draw the same detail content function used by Management::show_inner, not
// a duplicate message or surrogate row. Inspect both the actual text shape
// and the actual interactive Refresh rect under the Steam skin.
fn w52_stage_error_paint(page: &Management, expected: Option<&str>, scale: f32) {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;

    let ctx = d0411_ui_context();
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 920.0));
    let theme = ui::Theme::default();
    let target = controls::detail_refresh_id();
    let mut focus = Focus::default();
    focus.current = Some(target);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
        focus.begin_drawer(ui, None, false, |_| false, false);
        let mut rows = DrawerRows {
            ui, theme: &theme, focus: &mut focus,
            clip: viewport, span: viewport.x_range().shrink(16.0), y: 20.0,
            s: scale, active: true, place: Place::Page, open_style: true,
        };
        let (catalog, selected) = page.catalog.as_ref().zip(page.selected).unwrap();
        assert!(page.show_detail_content(&mut rows, catalog, selected, None).is_none());
        assert!(rows.focus.focused().is_some(), "real Refresh row retains its focus");
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    let refresh = ctx.read_response(target).expect("real Refresh interaction").rect;
    assert!(refresh.is_positive() && viewport.contains_rect(refresh));
    let digest = controls::message(Notice::StageFailed(StageFailure::DigestMismatch)).unwrap();
    let other = controls::message(Notice::StageFailed(StageFailure::Other)).unwrap();
    let shown: Vec<_> = out.shapes.iter().filter_map(|clipped| match &clipped.shape {
        egui::Shape::Text(text) if text.galley.text() == digest || text.galley.text() == other => {
            let rect = Rect::from_min_size(text.pos, text.galley.size());
            Some((text.galley.text(), rect, clipped.clip_rect))
        }
        _ => None,
    }).collect();
    if let Some(expected) = expected {
        assert_eq!(shown.len(), 1, "only the exact current selected-card reason");
        assert_eq!(shown[0].0, expected);
        let (_, rect, clip) = shown[0];
        assert!(rect.is_positive() && clip.contains_rect(rect) && viewport.contains_rect(rect));
        assert!(rect.bottom() < refresh.top(), "failure text does not cover Refresh");
    } else {
        assert!(shown.is_empty(), "retired reason must not paint on another card");
    }
}

#[tokio::test]
async fn w52_detail_stage_error_paints_picker_and_prepared_failure_without_write() {
    let scope = DetailStageScope { owner: 91, login: 7 };
    let (mut page, _) = w52_stage_error_page(scope);

    assert!(page.catalog.as_ref().unwrap().update_target(Some(0)).is_ok());
    // Actual picker entry, with an isolated open failure rather than a filesystem picker.
    assert!(matches!(page.open_upgrade_picker(|_| None), Some(Navigation::Focus(BACK))));
    assert!(page.zip_picker.is_none() && page.stage_pending.is_none() && page.stage_review.is_none());
    let other = controls::message(Notice::StageFailed(StageFailure::Other)).unwrap();
    assert_eq!(page.detail_stage_message(), Some(other));
    for scale in [1.0, 1.42, 1.5] {
        w52_stage_error_paint(&page, Some(other), scale);
    }

    // Another explicit attempt retires the earlier failure, then a real
    // collect_stage Prepared(Err) receipt becomes the only current reason.
    page.begin_detail_stage();
    assert!(page.detail_stage_message().is_none());
    let (tx, rx) = mpsc::channel();
    page.stage_pending = Some(StagePending {
        task: tokio::spawn(async {}), rx, writing: false, downloading: false,
    });
    tx.send(StageReply::Prepared(Err(staging::StageError::DigestMismatch))).unwrap();
    assert_eq!(page.collect_stage(12), Some(BACK));
    assert!(page.stage_pending.is_none() && page.stage_review.is_none());
    assert!(!page.stage_receipt.synced);
    assert_eq!(page.selected, Some(Selection::Loader(0)));
    assert_eq!(page.notice, Notice::StageFailed(StageFailure::DigestMismatch));
    let digest = controls::message(page.notice).unwrap();
    for scale in [1.0, 1.42, 1.5] {
        w52_stage_error_paint(&page, Some(digest), scale);
    }

    // A replaced manifest cannot satisfy the original exact identity even if
    // its selected ordinal and user are unchanged.
    page.catalog.as_mut().unwrap().entries[0].version = Some("2.0".into());
    assert!(page.detail_stage_message().is_none());
    w52_stage_error_paint(&page, None, 1.42);
    page.catalog = Some(w52_plugin_focus_catalog());
    page.select_management_item(Selection::Loader(1));
    assert!(page.detail_stage_error.is_none());
    assert_eq!(page.notice, Notice::Start);
    w52_stage_error_paint(&page, None, 1.5);
}

#[tokio::test]
async fn w52_detail_stage_error_uninstall_auto_return_once_and_scope_cancellation() {
    use crate::bigpicture::focus::{Focus, Place};
    let scope = DetailStageScope { owner: 91, login: 7 };
    let (mut page, mut section) = w52_stage_error_page(scope);
    section.focus.current = Some(controls::detail_refresh_id());
    page.begin_detail_stage();
    page.uninstall_return_pending = true;
    page.remember_list(&mut section);
    assert!(page.uninstall_origin_current());
    let (tx, rx) = mpsc::channel();
    page.stage_pending = Some(StagePending {
        task: tokio::spawn(async {}), rx, writing: false, downloading: false,
    });
    tx.send(StageReply::Prepared(Err(staging::StageError::DigestMismatch))).unwrap();
    let ctx = d0411_ui_context();
    let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 920.0));
    let theme = ui::Theme::default();
    let mut focus = Focus::default();
    focus.current = Some(qa_id(BACK));
    page.suppress = false;
    let mut nav = None;
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
        focus.begin_drawer(ui, None, false, |_| false, true);
        let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: viewport,
            span: viewport.x_range().shrink(16.0), y: 20.0, s: 1.0,
            active: true, place: Place::Page, open_style: true };
        let result = page.show_unconfirmed_stage(&mut rows, &ctx, false);
        if ctx.current_pass_index() == 0 {
            nav = result;
        }
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    assert!(matches!(nav, Some(Navigation::Back)));
    assert!(page.detail_stage_restore_on_back);
    assert!(page.back(&mut section));
    assert_eq!(page.selected, Some(Selection::Loader(0)));
    assert_eq!(section.focus.current, Some(controls::detail_refresh_id()));
    assert!(!page.detail_stage_restore_on_back);
    let digest = controls::message(Notice::StageFailed(StageFailure::DigestMismatch)).unwrap();
    assert_eq!(page.detail_stage_message(), Some(digest));
    w52_stage_error_paint(&page, Some(digest), 1.5);
    // The next real B (not the auto return) retires the same error.
    assert!(page.back(&mut section));
    assert!(page.selected.is_none() && page.detail_stage_error.is_none());
    assert_eq!(page.notice, Notice::Start);

    page.select_management_item(Selection::Loader(0));
    // The actual user Back wins before any queued preparation is collected.
    page.begin_detail_stage();
    let (tx, rx) = mpsc::channel();
    page.stage_pending = Some(StagePending {
        task: tokio::spawn(async {}), rx, writing: false, downloading: false,
    });
    assert!(page.back(&mut section));
    assert!(tx.send(StageReply::Prepared(Err(staging::StageError::DigestMismatch))).is_err());
    assert!(page.stage_pending.is_none() && page.detail_stage_error.is_none());
    page.select_management_item(Selection::Loader(0));
    assert!(matches!(page.open_upgrade_picker(|_| None), Some(Navigation::Focus(BACK))));
    assert!(page.detail_stage_message().is_some());
    assert!(!page.sync_detail_stage_scope(Some(DetailStageScope { login: 8, ..scope })));
    assert!(page.detail_stage_message().is_none());
    w52_stage_error_paint(&page, None, 1.42);
    assert!(matches!(page.open_upgrade_picker(|_| None), Some(Navigation::Focus(BACK))));
    assert!(page.detail_stage_message().is_some());
    assert!(!page.sync_detail_stage_scope(Some(DetailStageScope { owner: 92, login: 9 })));
    assert!(page.detail_stage_message().is_none());
    w52_stage_error_paint(&page, None, 1.0);

    // A genuinely disconnected pre-review worker uses the exact same safe
    // existing Other reason and does not start a new operation.
    page.begin_detail_stage();
    let (tx, rx) = mpsc::channel::<StageReply>();
    page.stage_pending = Some(StagePending {
        task: tokio::spawn(async {}), rx, writing: false, downloading: false,
    });
    drop(tx);
    assert_eq!(page.collect_stage(13), Some(BACK));
    assert_eq!(page.notice, Notice::StageFailed(StageFailure::Other));
    assert_eq!(page.detail_stage_message(), controls::message(page.notice));

    // New login while a pre-commit receiver is pending: revoke the old view.
    page.begin_detail_stage();
    let (tx, rx) = mpsc::channel();
    page.stage_pending = Some(StagePending {
        task: tokio::spawn(async {}), rx, writing: false, downloading: false,
    });
    assert!(page.sync_detail_stage_scope(Some(DetailStageScope { owner: 92, login: 10 })));
    assert!(tx.send(StageReply::Prepared(Err(staging::StageError::DigestMismatch))).is_err());
    assert!(page.stage_pending.is_none() && page.stage_review.is_none()
        && page.detail_stage_error.is_none() && page.selected.is_none());
    // No scoped presentation cleanup may replace an unrelated uncertain receipt.
    page.notice = Notice::Unknown;
    page.retire_detail_stage();
    assert_eq!(page.notice, Notice::Unknown);
}

#[tokio::test]
async fn stage_verifying_polls_boundedly_and_surfaces_timeout_without_stalling() {
    use crate::bigpicture::focus::Place;

    assert!(STAGE_STORE_DOWNLOAD_TIMEOUT >= Duration::from_secs(45));
    assert!(STAGE_ZIP_PREPARE_TIMEOUT >= Duration::from_secs(20));

    let ctx = d0411_ui_context();
    let mut section = SectionState::default();
    let mut page = Management::default();
    page.open(&mut section);

    let (tx, rx) = mpsc::channel();
    page.stage_pending = Some(StagePending {
        task: tokio::spawn(async {}),
        rx,
        writing: false,
        downloading: true,
    });
    page.suppress = false;

    let viewport = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(960.0, 920.0));
    let theme = ui::Theme::default();
    let mut focus = crate::bigpicture::focus::Focus::default();
    focus.current = Some(qa_id(BACK));

    // 1. While download/verify is still in progress on an active frame,
    // show_unconfirmed_stage schedules a bounded repaint so coalesced wakeups cannot stall.
    let mut active_out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
        focus.begin_drawer(ui, None, false, |_| false, true);
        let mut rows = DrawerRows {
            ui, theme: &theme, focus: &mut focus, clip: viewport, span: viewport.x_range(),
            y: viewport.top() + 12.0, s: 1.0, active: true, place: Place::Page, open_style: true,
        };
        assert!(page.show_unconfirmed_stage(&mut rows, ui.ctx(), false).is_none());
    });
    crate::test_textures::finish_frame(&ctx, &mut active_out);
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::StageVerifying);
    assert!(
        active_out.viewport_output.values().any(|v| v.repaint_delay <= STAGE_VERIFY_POLL_REPAINT),
        "active StageVerifying frame must schedule a bounded follow-up repaint"
    );

    // 2. When download/verify times out, collect_stage exits StageVerifying cleanly
    // into StageFailed(Other) rather than staying stuck or misreporting PreconditionChanged.
    tx.send(StageReply::Prepared(Err(staging::StageError::Io("verification timed out".into())))).unwrap();
    let mut done_nav = None;
    let mut done_out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
        focus.begin_drawer(ui, None, false, |_| false, true);
        let mut rows = DrawerRows {
            ui, theme: &theme, focus: &mut focus, clip: viewport, span: viewport.x_range(),
            y: viewport.top() + 12.0, s: 1.0, active: true, place: Place::Page, open_style: true,
        };
        done_nav = page.show_unconfirmed_stage(&mut rows, ui.ctx(), false);
    });
    crate::test_textures::finish_frame(&ctx, &mut done_out);
    assert!(matches!(done_nav, Some(Navigation::Focus(target)) if target == BACK));
    assert!(page.stage_pending.is_none());
    assert_eq!(page.notice, Notice::StageFailed(StageFailure::Other));
    assert_ne!(page.qa_telemetry().route, ManagementRouteStage::StageVerifying);
}

// ============================================================================
// P09b.06 / P09b.08: Live Loader-backed lifecycle tests on non-writable (0555)
// `plugins/` root simulating Odin 3 `root:root 0755` vs UID 1000 Aurora.
// ============================================================================

struct MockLoaderPlugin {
    name: String,
    version: String,
    dir_name: String,
}

struct MockLoaderState {
    plugins: Vec<MockLoaderPlugin>,
    plugin_order: Vec<String>,
    install_calls: usize,
    confirm_calls: usize,
    cancel_calls: usize,
    uninstall_calls: usize,
}

pub(super) struct LiveLoaderFixture {
    home: tempfile::TempDir,
    grants: D0411Grants,
    state: Mutex<MockLoaderState>,
}

impl Drop for LiveLoaderFixture {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let plugins_root = self.homebrew().join("plugins");
        let _ = fs::set_permissions(&plugins_root, fs::Permissions::from_mode(0o755));
        let _ = lock_health_guard().on_user_retry("AGY Vela Iso");
        quarantine_tokens().remove("AGY Vela Iso");
    }
}

fn p09b_fixture_zip(path: &Path, dir: &str, name: &str, version: &str, marker: &str) {
    let status = std::process::Command::new("python3")
        .args([
            "-I",
            "-B",
            "-c",
            r#"
import json, sys, zipfile
dest, directory, name, version, marker = sys.argv[1:]
with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED) as archive:
    archive.writestr(f"{directory}/plugin.json", json.dumps({"name": name, "api_version": 1, "flags": [], "author": "Aurora QA"}))
    archive.writestr(f"{directory}/package.json", json.dumps({"name": directory, "version": version, "marker": marker}))
    archive.writestr(f"{directory}/dist/index.js", f"export default {json.dumps(version + ':' + marker)};\n")
    archive.writestr(f"{directory}/main.py", "class Plugin:\n    async def _main(self):\n        return None\n")
"#,
        ])
        .arg(path)
        .args([dir, name, version, marker])
        .status()
        .unwrap();
    assert!(status.success(), "could not create p09b fixture ZIP");
}

fn mock_loader_extract_zip(zip_path: &Path, plugins_root: &Path, expected_sha256: &str) {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(zip_path).expect("mock root loader must read verified stage ZIP");
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    assert_eq!(actual, expected_sha256, "mock root loader sha256 check failed");
    let status = std::process::Command::new("python3")
        .args([
            "-I",
            "-B",
            "-c",
            "import sys, zipfile\nwith zipfile.ZipFile(sys.argv[1], 'r') as zf:\n    zf.extractall(sys.argv[2])\n",
        ])
        .arg(zip_path)
        .arg(plugins_root)
        .status()
        .unwrap();
    assert!(status.success(), "mock root loader failed to extract verified ZIP");
}

impl LiveLoaderFixture {
    fn new() -> Arc<Self> {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let homebrew = root.join("homebrew");
        let plugins_root = homebrew.join("plugins");
        fs::create_dir_all(&plugins_root).unwrap();
        fs::create_dir_all(homebrew.join("services")).unwrap();
        fs::write(homebrew.join("services/.loader.version"), "v3.3.1").unwrap();

        // Seed sibling plugin and read-only Odin3 NPU Power before locking `plugins/` to 0555.
        let sibling_dir = plugins_root.join("sibling-stable");
        fs::create_dir_all(sibling_dir.join("dist")).unwrap();
        fs::write(
            sibling_dir.join("plugin.json"),
            r#"{"name":"Sibling Stable","api_version":1,"flags":[],"author":"Aurora QA"}"#,
        )
        .unwrap();
        fs::write(sibling_dir.join("package.json"), r#"{"version":"9.0.0"}"#).unwrap();
        fs::write(sibling_dir.join("dist/index.js"), "export default 'sibling';").unwrap();

        let npu_dir = plugins_root.join("odin3-npu-power");
        fs::create_dir_all(npu_dir.join("dist")).unwrap();
        fs::write(
            npu_dir.join("plugin.json"),
            r#"{"name":"Odin3 NPU Power","api_version":1,"flags":[],"author":"Aurora QA"}"#,
        )
        .unwrap();
        fs::write(npu_dir.join("package.json"), r#"{"version":"0.1.1"}"#).unwrap();
        fs::write(npu_dir.join("dist/index.js"), "export default 'npu';").unwrap();

        // Create test ZIPs in scoped home root: v1, v2, and corrupt.
        p09b_fixture_zip(&root.join("agy-test-vela-iso-v1.zip"), "agy-test-vela-iso", "AGY Vela Iso", "0.25.1-iso", "v1");
        p09b_fixture_zip(&root.join("agy-test-vela-iso-v2.zip"), "agy-test-vela-iso", "AGY Vela Iso", "0.32.1-iso", "v2");
        fs::write(root.join("agy-test-vela-iso-corrupt.zip"), b"NOT-A-VALID-ZIP-CORRUPT-ARCHIVE-PAYLOAD").unwrap();

        // Simulate Odin 3 `root:root 0755` non-writable plugins root for UID 1000 Aurora!
        fs::set_permissions(&plugins_root, fs::Permissions::from_mode(0o555)).unwrap();

        let grants = D0411Grants::default();
        grants.0.lock().unwrap().push(grants::Entry {
            name: "Sibling Stable".into(),
            version: "9.0.0".into(),
            method: "fixture".into(),
            root: false,
            id: "22".repeat(32),
        });

        Arc::new(Self {
            home,
            grants,
            state: Mutex::new(MockLoaderState {
                plugins: vec![
                    MockLoaderPlugin {
                        name: "Sibling Stable".into(),
                        version: "9.0.0".into(),
                        dir_name: "sibling-stable".into(),
                    },
                    MockLoaderPlugin {
                        name: "Odin3 NPU Power".into(),
                        version: "0.1.1".into(),
                        dir_name: "odin3-npu-power".into(),
                    },
                ],
                plugin_order: vec!["Sibling Stable".into(), "Odin3 NPU Power".into()],
                install_calls: 0,
                confirm_calls: 0,
                cancel_calls: 0,
                uninstall_calls: 0,
            }),
        })
    }

    fn homebrew(&self) -> PathBuf {
        self.home.path().join("homebrew")
    }

    pub(super) fn lifecycle(&self) -> staging::PluginLifecycle {
        staging::PluginLifecycle::for_homebrew(&self.homebrew())
    }

    pub(super) fn accepts_zip(&self, zip: &Path) -> bool {
        let root = fs::canonicalize(self.home.path()).unwrap();
        validate_scoped_path(&root, zip).as_deref() == Some(zip)
    }

    fn snapshot_json(&self) -> Value {
        let st = self.state.lock().unwrap();
        let plugins: Vec<Value> = st
            .plugins
            .iter()
            .map(|p| json!({"name": p.name, "version": p.version, "load_type": 0, "disabled": false}))
            .collect();
        json!({
            "version": {"current": "v3.3.1"},
            "plugins": plugins,
            "pluginOrder": st.plugin_order,
            "hiddenPlugins": [],
            "disabled_plugins": [],
            "sortPlugins": false
        })
    }

    async fn serve_snapshot(
        peer: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        snap: &Value,
    ) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        for (route, args, result) in [
            ("updater/get_version_info", json!([]), &snap["version"]),
            ("loader/get_plugins", json!([]), &snap["plugins"]),
            ("utilities/settings/get", json!(["pluginOrder", []]), &snap["pluginOrder"]),
            ("utilities/settings/get", json!(["hiddenPlugins", []]), &snap["hiddenPlugins"]),
            ("utilities/settings/get", json!(["disabled_plugins", []]), &snap["disabled_plugins"]),
            ("utilities/settings/get", json!(["sortPlugins", false]), &snap["sortPlugins"]),
        ] {
            let raw = peer.next().await.unwrap().unwrap();
            let req: Value = serde_json::from_str(raw.to_text().unwrap()).unwrap();
            let id = req["id"].as_u64().unwrap();
            assert_eq!(req, json!({"type": 0, "id": id, "route": route, "args": args}));
            peer.send(Message::Text(json!({"type": 1, "id": id, "result": result}).to_string().into()))
                .await
                .unwrap();
            let ack = peer.next().await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"type": 3, "id": id}));
        }
    }

    pub(super) async fn loader_install(
        &self,
        artifact: &manage::VerifiedStageArtifact,
        view_active: impl Fn() -> bool,
    ) -> Result<manage::LoaderLifecycleReceipt, manage::LoaderDispatchError> {
        use futures_util::{SinkExt, StreamExt};
        use std::os::unix::fs::PermissionsExt;
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::{WebSocketStream, tungstenite::{Message, protocol::Role}};

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (c, s) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
        let mut client = WebSocketStream::from_raw_socket(c.unwrap(), Role::Client, None).await;
        let mut peer = WebSocketStream::from_raw_socket(s.unwrap().0, Role::Server, None).await;

        let before = self.snapshot_json();
        let plugins_root = self.homebrew().join("plugins");
        let dir_name = artifact.dir_name.clone();

        let server = async {
            Self::serve_snapshot(&mut peer, &before).await;
            let raw = peer.next().await.unwrap().unwrap();
            let req: Value = serde_json::from_str(raw.to_text().unwrap()).unwrap();
            let begin_id = req["id"].as_u64().unwrap();
            assert_eq!(req["route"], "utilities/install_plugin");
            let args = req["args"].as_array().unwrap();
            let uri = args[0].as_str().unwrap().to_owned();
            let name = args[1].as_str().unwrap().to_owned();
            let version = args[2].as_str().unwrap().to_owned();
            let hash = args[3].as_str().unwrap().to_owned();
            let install_type = args[4].as_i64().unwrap();
            assert!(uri.starts_with("file:///"));
            let req_id = format!("mock-req-{}", begin_id);
            {
                self.state.lock().unwrap().install_calls += 1;
            }
            peer.send(Message::Text(
                json!({
                    "type": 5,
                    "event": "loader/add_plugin_install_prompt",
                    "args": [name, version, req_id, hash, install_type]
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            peer.send(Message::Text(json!({"type": 1, "id": begin_id, "result": Value::Null}).to_string().into()))
                .await
                .unwrap();
            let ack = peer.next().await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"type": 3, "id": begin_id}));

            let raw2 = peer.next().await.unwrap().unwrap();
            let req2: Value = serde_json::from_str(raw2.to_text().unwrap()).unwrap();
            let dec_id = req2["id"].as_u64().unwrap();
            let route2 = req2["route"].as_str().unwrap();
            assert_eq!(req2["args"], json!([req_id]));
            if route2 == "utilities/cancel_plugin_install" {
                self.state.lock().unwrap().cancel_calls += 1;
                peer.send(Message::Text(json!({"type": 1, "id": dec_id, "result": Value::Null}).to_string().into()))
                    .await
                    .unwrap();
                let ack2 = peer.next().await.unwrap().unwrap();
                assert_eq!(serde_json::from_str::<Value>(ack2.to_text().unwrap()).unwrap(), json!({"type": 3, "id": dec_id}));
                return;
            }
            assert_eq!(route2, "utilities/confirm_plugin_install");
            let was_installed = {
                let mut st = self.state.lock().unwrap();
                st.confirm_calls += 1;
                st.plugins.iter().any(|p| p.name == name)
            };
            if was_installed {
                peer.send(Message::Text(
                    json!({"type": 5, "event": "loader/unload_plugin", "args": [name]})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            }
            // Simulate root PluginLoader unpacking the verified ZIP into `plugins_root`
            // and keeping `plugins_root` non-writable (0555) to UID 1000 Aurora afterwards.
            fs::set_permissions(&plugins_root, fs::Permissions::from_mode(0o755)).unwrap();
            let target_dir = plugins_root.join(&dir_name);
            if target_dir.exists() {
                fs::remove_dir_all(&target_dir).unwrap();
            }
            let zip_path = PathBuf::from(uri.strip_prefix("file://").unwrap());
            mock_loader_extract_zip(&zip_path, &plugins_root, &hash);
            fs::set_permissions(&plugins_root, fs::Permissions::from_mode(0o555)).unwrap();

            {
                let mut st = self.state.lock().unwrap();
                st.plugins.retain(|p| p.name != name);
                st.plugins.push(MockLoaderPlugin {
                    name: name.clone(),
                    version: version.clone(),
                    dir_name: dir_name.clone(),
                });
                if was_installed {
                    st.plugin_order.retain(|n| n != &name);
                } else {
                    st.plugin_order.push(name.clone());
                }
            }
            peer.send(Message::Text(
                json!({"type": 5, "event": "loader/import_plugin", "args": [name, version, 0, true, 15000]})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            peer.send(Message::Text(
                json!({"type": 5, "event": "loader/plugin_download_finish", "args": [name]})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            peer.send(Message::Text(json!({"type": 1, "id": dec_id, "result": Value::Null}).to_string().into()))
                .await
                .unwrap();
            let ack2 = peer.next().await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<Value>(ack2.to_text().unwrap()).unwrap(), json!({"type": 3, "id": dec_id}));

            let after = self.snapshot_json();
            Self::serve_snapshot(&mut peer, &after).await;
        };

        let run = manage::staged_loader_install_on(
            &mut client,
            artifact,
            super::super::loader::standard::InstallDecision::Confirm,
            Duration::from_secs(10),
            Duration::from_secs(2),
            view_active,
        );
        let (res, ()) = tokio::time::timeout(Duration::from_secs(12), async { tokio::join!(run, server) })
            .await
            .expect("mock loader install stalled");
        res
    }

    pub(super) async fn loader_uninstall(
        &self,
        plugin_name: &str,
        dir_name: &str,
        view_active: impl Fn() -> bool,
    ) -> Result<manage::LoaderLifecycleReceipt, manage::LoaderDispatchError> {
        use futures_util::{SinkExt, StreamExt};
        use std::os::unix::fs::PermissionsExt;
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::{WebSocketStream, tungstenite::{Message, protocol::Role}};

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (c, s) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
        let mut client = WebSocketStream::from_raw_socket(c.unwrap(), Role::Client, None).await;
        let mut peer = WebSocketStream::from_raw_socket(s.unwrap().0, Role::Server, None).await;

        let before = self.snapshot_json();
        let plugins_root = self.homebrew().join("plugins");

        let server = async {
            Self::serve_snapshot(&mut peer, &before).await;
            let raw = peer.next().await.unwrap().unwrap();
            let req: Value = serde_json::from_str(raw.to_text().unwrap()).unwrap();
            let id = req["id"].as_u64().unwrap();
            assert_eq!(req, json!({"type": 0, "id": id, "route": "utilities/uninstall_plugin", "args": [plugin_name]}));
            peer.send(Message::Text(
                json!({"type": 5, "event": "loader/unload_plugin", "args": [plugin_name]})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            fs::set_permissions(&plugins_root, fs::Permissions::from_mode(0o755)).unwrap();
            let target_dir = plugins_root.join(dir_name);
            if target_dir.exists() {
                fs::remove_dir_all(&target_dir).unwrap();
            }
            fs::set_permissions(&plugins_root, fs::Permissions::from_mode(0o555)).unwrap();
            {
                let mut st = self.state.lock().unwrap();
                st.uninstall_calls += 1;
                if let Some(existing) = st.plugins.iter().find(|p| p.name == plugin_name) {
                    assert_eq!(existing.dir_name, dir_name);
                }
                st.plugins.retain(|p| p.name != plugin_name);
                st.plugin_order.retain(|n| n != plugin_name);
            }
            peer.send(Message::Text(json!({"type": 1, "id": id, "result": Value::Null}).to_string().into()))
                .await
                .unwrap();
            let ack = peer.next().await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"type": 3, "id": id}));

            let after = self.snapshot_json();
            Self::serve_snapshot(&mut peer, &after).await;
        };

        let run = manage::staged_loader_uninstall_on(
            &mut client,
            plugin_name,
            dir_name,
            Duration::from_secs(10),
            view_active,
        );
        let (res, ()) = tokio::time::timeout(Duration::from_secs(12), async { tokio::join!(run, server) })
            .await
            .expect("mock loader uninstall stalled");
        res
    }

    pub(super) fn finalize_loader_tx(
        &self,
        prepared: staging::PreparedLoaderTx,
        owner: Option<u64>,
    ) -> Result<(staging::CommitOutcome, staging::DiskGeneration), staging::StageError> {
        prepared.finalize_after_loader(owner, &self.grants)
    }

    pub(super) fn catalog_with_snapshot(&self, state: manage::Snapshot, saved_order: &[String]) -> Catalog {
        let local = Inventory::scan_at(self.home.path());
        let staging = self.lifecycle().load_state().ok();
        Catalog::new(local, state, staging, saved_order)
    }

    pub(super) async fn catalog(&self, saved_order: &[String]) -> Option<Catalog> {
        let peer = manage::tests::d0411_inspect_on_loopback(&self.snapshot_json())
            .await
            .ok()?;
        Some(self.catalog_with_snapshot(peer, saved_order))
    }
}

#[tokio::test]
async fn p09b_live_loader_full_lifecycle_on_readonly_plugins_root() {
    let fixture = LiveLoaderFixture::new();
    let ctx = d0411_ui_context();
    let backend = StageBackend::LoaderLoopback(fixture.clone());
    let plugins_root = fixture.homebrew().join("plugins");
    let iso_dir = plugins_root.join("agy-test-vela-iso");
    let sibling_dir = plugins_root.join("sibling-stable");
    let npu_dir = plugins_root.join("odin3-npu-power");

    let sibling_digest_before = staging::compute_package_digest(&sibling_dir).unwrap();
    let npu_before = (
        fs::read(npu_dir.join("plugin.json")).unwrap(),
        fs::read(npu_dir.join("package.json")).unwrap(),
        fs::read(npu_dir.join("dist/index.js")).unwrap(),
    );

    // Sanity proof: UID 1000 Aurora CANNOT write directly into the 0555 plugins root!
    assert!(
        fs::create_dir(plugins_root.join("direct-write-must-fail")).is_err(),
        "test fixture must keep plugins/ non-writable to UID 1000"
    );

    let mut page = Management::default();
    let mut section = SectionState::default();
    page.open(&mut section);
    page.grants.sync_owner(Some(D0411_OWNER));
    page.catalog = Some(fixture.catalog(&[]).await.unwrap());
    page.notice = Notice::Ready;

    let mut focus = crate::bigpicture::focus::Focus::default();

    // ---- Step 1: Install v1 (`0.25.1-iso`) via Local ZIP -> StageReview (default Cancel!) -> Confirm ----
    focus.current = Some(qa_id("decky-manage-install-zip"));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::ZipPicker);
    let v1_idx = page
        .zip_picker
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .position(|e| e.name == "agy-test-vela-iso-v1.zip")
        .unwrap();
    focus.current = Some(qa_id("decky-zip-picker-entry").with(v1_idx));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    d0411_wait_preview_reply(&page).await;
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == CANCEL
    ));
    assert_eq!(page.default_focus(), qa_id(CANCEL));
    assert_eq!(page.qa_telemetry().route, ManagementRouteStage::StageReview);
    assert_eq!(page.qa_telemetry().stage_operation, Some("install"));

    // Confirm on a subsequent active frame.
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    let tel1 = page.qa_telemetry();
    assert_eq!(tel1.route, ManagementRouteStage::CatalogList);
    assert_eq!(tel1.notice, "stage_applied");
    assert!(tel1.stage_synced);
    assert!(!tel1.loader_health.backend_health_verified);
    assert!(iso_dir.is_dir());
    let v1_tree_digest = staging::compute_package_digest(&iso_dir).unwrap();
    assert!(fs::read_to_string(iso_dir.join("package.json")).unwrap().contains("0.25.1-iso"));
    assert_eq!(fixture.state.lock().unwrap().confirm_calls, 1);

    // Seed an Always-Allow grant for AGY Vela Iso to prove upgrade revokes ONLY target grants.
    fixture.grants.0.lock().unwrap().push(grants::Entry {
        name: "AGY Vela Iso".into(),
        version: "0.25.1-iso".into(),
        method: "fixture".into(),
        root: false,
        id: "11".repeat(32),
    });

    // ---- Step 2: Upgrade v1 -> v2 (`0.32.1-iso`) -> verified v1 backup saved + v2 installed ----
    let iso_entry_id = controls::selected_id(
        page.catalog
            .as_ref()
            .unwrap()
            .entries()
            .iter()
            .find(|e| e.name == "AGY Vela Iso")
            .unwrap(),
    );
    focus.current = Some(iso_entry_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    focus.current = Some(iso_entry_id.with("update"));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    let v2_idx = page
        .zip_picker
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .position(|e| e.name == "agy-test-vela-iso-v2.zip")
        .unwrap();
    focus.current = Some(qa_id("decky-zip-picker-entry").with(v2_idx));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    d0411_wait_preview_reply(&page).await;
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == CANCEL
    ));
    assert_eq!(page.qa_telemetry().stage_operation, Some("upgrade"));
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    let tel2 = page.qa_telemetry();
    assert_eq!(tel2.notice, "stage_applied");
    assert!(tel2.stage_synced);
    assert!(!tel2.loader_health.backend_health_verified);
    let v2_tree_digest = staging::compute_package_digest(&iso_dir).unwrap();
    assert_ne!(v2_tree_digest, v1_tree_digest);
    assert!(fs::read_to_string(iso_dir.join("package.json")).unwrap().contains("0.32.1-iso"));
    assert_eq!(fixture.state.lock().unwrap().confirm_calls, 2);
    // Target grant was revoked; sibling grant survived untouched.
    {
        let grants = fixture.grants.0.lock().unwrap();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].name, "Sibling Stable");
    }

    // ---- Step 3: Corrupt ZIP preflight rejection — v2 untouched & ZERO Loader calls! ----
    let iso_v2_entry_id = controls::selected_id(
        page.catalog
            .as_ref()
            .unwrap()
            .entries()
            .iter()
            .find(|e| e.name == "AGY Vela Iso")
            .unwrap(),
    );
    focus.current = Some(iso_v2_entry_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    focus.current = Some(iso_v2_entry_id.with("update"));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    let bad_idx = page
        .zip_picker
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .position(|e| e.name == "agy-test-vela-iso-corrupt.zip")
        .unwrap();
    focus.current = Some(qa_id("decky-zip-picker-entry").with(bad_idx));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    d0411_wait_preview_reply(&page).await;
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(page.notice, Notice::StageFailed(StageFailure::CorruptPackage));
    assert_eq!(page.qa_telemetry().notice, "stage_failed");
    assert!(page.stage_review.is_none());
    // Zero additional Loader calls and v2 files untouched!
    assert_eq!(fixture.state.lock().unwrap().install_calls, 2);
    assert_eq!(fixture.state.lock().unwrap().confirm_calls, 2);
    assert_eq!(staging::compute_package_digest(&iso_dir).unwrap(), v2_tree_digest);

    // ---- Step 4: Rollback v2 -> v1 using verified `.aurora-stage/backups/` via Loader RPC ----
    focus.current = Some(iso_v2_entry_id.with("rollback"));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    d0411_wait_preview_reply(&page).await;
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == CANCEL
    ));
    assert_eq!(page.default_focus(), qa_id(CANCEL));
    assert_eq!(page.qa_telemetry().stage_operation, Some("rollback"));
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    let tel4 = page.qa_telemetry();
    assert_eq!(tel4.notice, "stage_applied");
    assert!(tel4.stage_synced);
    assert!(!tel4.loader_health.backend_health_verified);
    assert_eq!(staging::compute_package_digest(&iso_dir).unwrap(), v1_tree_digest);
    assert!(fs::read_to_string(iso_dir.join("package.json")).unwrap().contains("0.25.1-iso"));
    assert_eq!(fixture.state.lock().unwrap().confirm_calls, 3);

    // ---- Step 5: Uninstall AGY Vela Iso via Loader RPC -> absent on disk & Loader ----
    let iso_v1_again_id = controls::selected_id(
        page.catalog
            .as_ref()
            .unwrap()
            .entries()
            .iter()
            .find(|e| e.name == "AGY Vela Iso")
            .unwrap(),
    );
    focus.current = Some(iso_v1_again_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    focus.current = Some(iso_v1_again_id.with("uninstall"));
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    d0411_wait_preview_reply(&page).await;
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == CANCEL
    ));
    assert_eq!(page.default_focus(), qa_id(CANCEL));
    assert_eq!(page.qa_telemetry().stage_operation, Some("uninstall"));
    focus.current = Some(page.stage_review.as_ref().unwrap().confirm_id);
    assert!(d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()).is_none());
    assert!(matches!(
        d0411_draw_stage_route(&mut page, &ctx, &mut focus, false, backend.clone()),
        Some(Navigation::Focus(target)) if target == BACK
    ));
    assert_eq!(d0411_collect(&mut page, ctx.cumulative_frame_nr()).await, BACK);
    let tel5 = page.qa_telemetry();
    assert_eq!(tel5.notice, "stage_applied");
    assert!(tel5.stage_synced);
    assert!(!iso_dir.exists());
    assert!(
        !page
            .catalog
            .as_ref()
            .unwrap()
            .entries()
            .iter()
            .any(|e| e.name == "AGY Vela Iso")
    );
    assert!(
        !fixture
            .lifecycle()
            .load_state()
            .unwrap()
            .plugins
            .contains_key("AGY Vela Iso")
    );
    assert_eq!(fixture.state.lock().unwrap().uninstall_calls, 1);

    // Sibling plugin, sibling grant, and read-only Odin3 NPU Power were NEVER modified!
    assert_eq!(staging::compute_package_digest(&sibling_dir).unwrap(), sibling_digest_before);
    assert_eq!(
        (
            fs::read(npu_dir.join("plugin.json")).unwrap(),
            fs::read(npu_dir.join("package.json")).unwrap(),
            fs::read(npu_dir.join("dist/index.js")).unwrap(),
        ),
        npu_before
    );
    assert_eq!(fixture.grants.0.lock().unwrap().len(), 1);
    assert_eq!(fixture.grants.0.lock().unwrap()[0].name, "Sibling Stable");
}

#[test]
fn w53_m29l_decky_filter_clipped_150_scale_reveals_only_and_blocks_same_frame_a_text() {
    use crate::bigpicture::focus::{Focus, Place};

    let ctx = d0411_ui_context();
    let theme = ui::Theme::default();
    let catalog = w52_plugin_focus_catalog();
    let search_id = controls::catalog_search_id();
    let text_id = search_id.with("query");
    let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(320.0, 2400.0));
    let mut focus = Focus::default();
    focus.current = Some(search_id);
    let mut search = controls::PluginSearch::fixture("Alpha");

    let mut textures = crate::test_textures::FrameTextures::default();
    let mut run_list = |ctx: &egui::Context,
                    focus: &mut Focus,
                    search: &mut controls::PluginSearch,
                    clip: egui::Rect,
                    active: bool,
                    press_a: bool,
                    events: Vec<egui::Event>| {
        let mut intent = None;
        let mut row_rect = None;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
            |ui| {
                focus.begin_drawer(ui, None, press_a, |_| false, false);
                let mut rows = DrawerRows {
                    ui,
                    theme: &theme,
                    focus,
                    clip,
                    span: screen.x_range().shrink(12.0),
                    y: 20.0,
                    s: 1.5,
                    active,
                    place: Place::Page,
                    open_style: true,
                };
                intent = controls::list(
                    &mut rows,
                    Notice::Ready,
                    None,
                    Some(&catalog),
                    true,
                    controls::UpdateCheckView { checking: false, failed: false, candidates: None },
                    controls::OverlapContext::default(),
                    search,
                );
                row_rect = rows.focus.focused().map(|(rect, _)| rect);
            },
        );
        textures.finish(&mut out);
        (intent, row_rect.expect("search row must be registered"))
    };

    // Frame 0: measure exact search row geometry at narrow 150% scale.
    let (intent, search_rect) = run_list(&ctx, &mut focus, &mut search, screen, true, false, Vec::new());
    assert!(intent.is_none());
    assert_eq!(search.query(), "Alpha");

    // Clip so only a 4px bottom sliver of the search row is visible.
    let sliver_clip = egui::Rect::from_min_max(
        egui::pos2(0.0, search_rect.bottom() - 4.0),
        egui::pos2(screen.right(), search_rect.bottom() + 480.0),
    );
    assert!(search_rect.intersect(sliver_clip).is_positive());
    assert!(!sliver_clip.contains_rect(search_rect));

    // Frame 1: clipped to a sliver + pad A + Text + IME in same frame.
    // Must only scroll-reveal, never acquire text focus, never edit or send SearchChanged.
    let (intent, _) = run_list(
        &ctx,
        &mut focus,
        &mut search,
        sliver_clip,
        true,
        true,
        vec![
            egui::Event::Text("x".into()),
            egui::Event::Ime(egui::ImeEvent::Commit("y".into())),
        ],
    );
    assert!(intent.is_none());
    assert_eq!(search.query(), "Alpha");
    assert!(focus.moved, "clipped pad A must request scroll reveal");
    assert!(!ctx.memory(|m| m.has_focus(text_id)));

    // Full clip containing the whole search row cleanly.
    let full_clip = egui::Rect::from_min_max(
        egui::pos2(0.0, (search_rect.top() - 16.0).max(0.0)),
        egui::pos2(screen.right(), search_rect.bottom() + 480.0),
    );
    assert!(full_clip.contains_rect(search_rect));

    // Frame 2: fully visible + pad A + Text in the SAME frame.
    // Focus enters after TextEdit so same-frame Text cannot mutate query or emit SearchChanged.
    let (intent, _) = run_list(
        &ctx,
        &mut focus,
        &mut search,
        full_clip,
        true,
        true,
        vec![egui::Event::Text("z".into())],
    );
    assert!(intent.is_none());
    assert_eq!(search.query(), "Alpha");
    assert!(ctx.memory(|m| m.has_focus(text_id)));

    // Frame 3: next frame on same route/visit with full visibility accepts fresh text.
    let (intent, _) = run_list(
        &ctx,
        &mut focus,
        &mut search,
        full_clip,
        true,
        false,
        vec![egui::Event::Text("!".into())],
    );
    assert!(matches!(intent, Some(controls::Intent::SearchChanged)));
    let edited_query = search.query().to_owned();
    assert!(edited_query.contains('!'));
    assert_ne!(edited_query, "Alpha");
    assert!(ctx.memory(|m| m.has_focus(text_id)));

    // Frame 4: list scrolls/scales so the already-focused search row is clipped to a 4px sliver.
    // Stale IME/Text focus must be revoked BEFORE TextEdit runs; query and result order stay intact.
    let (intent, _) = run_list(
        &ctx,
        &mut focus,
        &mut search,
        sliver_clip,
        true,
        false,
        vec![
            egui::Event::Text("q".into()),
            egui::Event::Ime(egui::ImeEvent::Commit("w".into())),
        ],
    );
    assert!(intent.is_none());
    assert_eq!(search.query(), edited_query);
    assert!(!ctx.memory(|m| m.has_focus(text_id)));

    // Frame 5: scrolled back into full view with NO fresh gesture; stray text is ignored.
    let (intent, _) = run_list(
        &ctx,
        &mut focus,
        &mut search,
        full_clip,
        true,
        false,
        vec![egui::Event::Text("k".into())],
    );
    assert!(intent.is_none());
    assert_eq!(search.query(), edited_query);
    assert!(!ctx.memory(|m| m.has_focus(text_id)));
}

#[test]
fn w53_m29l_decky_filter_inactive_cover_revokes_focus_and_preserves_catalog_and_store_queries() {
    use crate::bigpicture::focus::{Focus, Place};

    let ctx = d0411_ui_context();
    let theme = ui::Theme::default();
    let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(340.0, 760.0));
    let catalog_id = controls::catalog_search_id();
    let catalog_text_id = catalog_id.with("query");
    let store_id = qa_id("decky-store-search");
    let store_text_id = store_id.with("query");

    let mut focus = Focus::default();
    let mut catalog_search = controls::PluginSearch::fixture("Armada");
    let mut store_search = controls::PluginSearch::fixture("Vela");

    let mut textures = crate::test_textures::FrameTextures::default();
    let mut run_search = |ctx: &egui::Context,
                      focus: &mut Focus,
                      search: &mut controls::PluginSearch,
                      id: egui::Id,
                      active: bool,
                      press_a: bool,
                      events: Vec<egui::Event>| {
        let mut edited = false;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
            |ui| {
                focus.begin_drawer(ui, None, press_a, |_| false, false);
                let mut rows = DrawerRows {
                    ui,
                    theme: &theme,
                    focus,
                    clip: screen,
                    span: screen.x_range().shrink(12.0),
                    y: 40.0,
                    s: 1.5,
                    active,
                    place: Place::Page,
                    open_style: true,
                };
                edited = search.show(&mut rows, id);
            },
        );
        textures.finish(&mut out);
        edited
    };

    // Enter focus on Catalog search (Frame 0: pad A -> Frame 1: fresh text).
    focus.current = Some(catalog_id);
    assert!(!run_search(&ctx, &mut focus, &mut catalog_search, catalog_id, true, true, Vec::new()));
    assert!(ctx.memory(|m| m.has_focus(catalog_text_id)));
    assert!(run_search(
        &ctx,
        &mut focus,
        &mut catalog_search,
        catalog_id,
        true,
        false,
        vec![egui::Event::Text("2".into())],
    ));
    let catalog_after_edit = catalog_search.query().to_owned();
    assert!(catalog_after_edit.contains('2'));
    assert_ne!(catalog_after_edit, "Armada");
    assert_eq!(store_search.query(), "Vela");

    // Cover / deactivate (rows.active = false): must revoke old text focus immediately
    // BEFORE TextEdit, preserve local query, and ignore Text/IME.
    assert!(!run_search(
        &ctx,
        &mut focus,
        &mut catalog_search,
        catalog_id,
        false,
        false,
        vec![
            egui::Event::Text("blocked".into()),
            egui::Event::Ime(egui::ImeEvent::Commit("ime".into())),
        ],
    ));
    assert_eq!(catalog_search.query(), catalog_after_edit);
    assert!(!ctx.memory(|m| m.has_focus(catalog_text_id)));

    // Uncover cleanly (rows.active = true, no new gesture): stale Text must not edit.
    assert!(!run_search(
        &ctx,
        &mut focus,
        &mut catalog_search,
        catalog_id,
        true,
        false,
        vec![egui::Event::Text("stale".into())],
    ));
    assert_eq!(catalog_search.query(), catalog_after_edit);
    assert!(!ctx.memory(|m| m.has_focus(catalog_text_id)));

    // Switch to Store route: Store keeps and edits its own query independently.
    focus.current = Some(store_id);
    assert!(!run_search(
        &ctx,
        &mut focus,
        &mut store_search,
        store_id,
        true,
        true,
        vec![egui::Event::Text("ignored_same_frame".into())],
    ));
    assert_eq!(store_search.query(), "Vela");
    assert!(run_search(
        &ctx,
        &mut focus,
        &mut store_search,
        store_id,
        true,
        false,
        vec![egui::Event::Text("X".into())],
    ));
    let store_after_edit = store_search.query().to_owned();
    assert!(store_after_edit.contains('X'));
    assert_ne!(store_after_edit, "Vela");
    assert_eq!(catalog_search.query(), catalog_after_edit);
    assert!(ctx.memory(|m| m.has_focus(store_text_id)));

    // Return to Catalog after a visit gap, even if egui memory still held old focus.
    focus.current = Some(catalog_id);
    ctx.memory_mut(|m| m.request_focus(catalog_text_id));
    assert!(!run_search(
        &ctx,
        &mut focus,
        &mut catalog_search,
        catalog_id,
        true,
        false,
        vec![egui::Event::Text("ghost".into())],
    ));
    assert_eq!(catalog_search.query(), catalog_after_edit);
    assert!(!ctx.memory(|m| m.has_focus(catalog_text_id)));

    // Fresh focus return on Catalog edits Catalog only; Store query remains preserved.
    assert!(!run_search(&ctx, &mut focus, &mut catalog_search, catalog_id, true, true, Vec::new()));
    assert!(run_search(
        &ctx,
        &mut focus,
        &mut catalog_search,
        catalog_id,
        true,
        false,
        vec![egui::Event::Text("!".into())],
    ));
    assert!(catalog_search.query().contains('!'));
    assert_ne!(catalog_search.query(), catalog_after_edit);
    assert_eq!(store_search.query(), store_after_edit);
}

#[test]
fn m54d_decky_return_after_filtered_last_plugin_removal_avoids_recycled_name() {
    let mut catalog = w52_plugin_focus_catalog();
    let all = controls::PluginSearch::fixture("").filter();
    let selected = Selection::Loader(2);
    let old_id = selected.id(&catalog).unwrap();
    let anchor = CatalogOpener::capture(&catalog, selected, &all).unwrap();
    let prior_neighbor = Selection::Loader(1).id(&catalog).unwrap();
    catalog.entries.swap(0, 1);
    catalog.local.plugins.swap(0, 1);
    catalog.entries.remove(2);
    catalog.local.plugins.remove(2);
    // Reordering does not send Back to an old list index.
    assert_eq!(anchor.target(&catalog, &all), Some(prior_neighbor));
    assert_ne!(anchor.target(&catalog, &all), Some(old_id));
    let no_hits = controls::PluginSearch::fixture("nonexistent synthetic").filter();
    assert_eq!(anchor.target(&catalog, &no_hits), None);
    let mut page = Management::default();
    page.catalog = Some(catalog);
    page.catalog_opener = Some(anchor);
    page.catalog_search = controls::PluginSearch::fixture("nonexistent synthetic");
    assert_eq!(page.catalog_opener_target(), controls::catalog_search_id());
    page.catalog_search = controls::PluginSearch::fixture("");
    assert_eq!(page.catalog_opener_target(), prior_neighbor);
}
