"""Read-only pre-application guard for the W63 Search review patch."""
from pathlib import Path
import subprocess
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
BP = ROOT / "apps/desktop/src/bigpicture"
SCREENS = BP / "screens.rs"
ENTRY = BP / "screens/library_search_entry.rs"
PROJECTION = BP / "screens/library_search_projection.rs"
STORE = ROOT / "apps/desktop/src/builtin/store.rs"
ROUTE = BP / "mod.rs"
PATCH = ROOT / "docs/w63-search-wiring.patch"

def read(path):
    return path.read_text(encoding="utf-8")

class SearchWiringPreflight(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.entry, cls.projection = read(ENTRY), read(PROJECTION)
        cls.screens, cls.store, cls.route = read(SCREENS), read(STORE), read(ROUTE)
        cls.patch = read(PATCH)

    def test_patch_applies_cleanly_but_is_not_applied(self):
        shared = {p.relative_to(ROOT).as_posix() for p in (SCREENS, STORE, ROUTE)}
        self.assertEqual(set(re.findall(r"^--- a/(.+)$", self.patch, re.M)), shared)
        self.assertEqual(set(re.findall(r"^\+\+\+ b/(.+)$", self.patch, re.M)), shared)
        self.assertEqual(len(re.findall(r"^@@ ", self.patch, re.M)), 9)
        subprocess.run(["git", "--no-optional-locks", "apply", "--check",
                        "--whitespace=error", str(PATCH)], cwd=ROOT, check=True)
        self.assertNotIn("mod library_search_entry;", self.screens)
        self.assertNotIn("pub(crate) fn search_for_view", self.store)
        self.assertNotIn("let leaving_search =", self.route)

    def test_real_native_route_and_unchanged_legacy(self):
        self.assertIn("Page::Search => search(bp, ui, f, top)", self.screens)
        self.assertIn("bp.open(Page::Search, f.now)", read(BP / "steam_ui/chrome.rs"))
        self.assertIn("let native = steam_skin.then(", self.patch)
        self.assertIn("return entry.draw(bp, ui, f, top, y, browse_hits,", self.patch)

    def test_same_query_and_source_identity(self):
        for anchor in ("self.query != query", "self.edit_epoch != edit_epoch",
                       "self.scope.shows(key.source)", "key.generation == self.generation",
                       "self.owner.as_ref() == Some(owner)"):
            self.assertIn(anchor, self.projection)
        self.assertIn("self.visit.key(Source::Library", self.entry)
        self.assertIn("self.visit.key(Source::Store", self.entry)
        self.assertIn("let submitted = bp.submitted == query", self.entry)
        self.assertIn("if !submitted", self.entry)
        self.assertIn("debounce_store_query", self.patch)

    def test_nonfabricated_library_sort_and_visibility(self):
        hits = self.screens.split("fn global_library_hits(", 1)[1].split("#[cfg(test)]", 1)[0]
        self.assertIn("rank_filtered_entries(raw, &mut rows", hits)
        self.assertIn("hidden.contains(&e.app_id)", hits)
        self.assertIn("lib.managed_hidden(self.owner.account, cx.state.steam_id)", self.entry)
        self.assertIn("global_library_hits_verified(bp, ui, f, &query, proof)", self.entry)

    def test_native_store_projection_and_statuses(self):
        for status in ("Loading", "Error", "Empty", "Partial", "Ready", "Unavailable"):
            self.assertIn("Projection::" + status, self.entry + self.projection)
        self.assertIn("rows.into_iter().filter(", self.projection)
        self.assertIn("!seen.insert(id)", self.projection)
        self.assertIn("store_projection(result, |item| item.app_id, |id| st.shown(id))", self.entry)
        self.assertIn("self.tv_search = None;", self.patch)
        self.assertIn("self.search_for(ctx, query)", self.patch)
        self.assertIn("self.sync_locale(ctx)", self.store)

    def test_existing_oskarbitration_and_back_anchor(self):
        self.assertIn("shelf_hit(browse", self.entry)
        self.assertIn("return_from_result && bp.focus.current.is_some()", self.entry)
        self.assertIn("let activate = browse && self.accepts_inputs()", self.entry)
        self.assertIn("native.as_ref().is_none_or(|entry| entry.accepts_inputs())", self.patch)
        self.assertIn("leaving_search || self.page() == Page::Search", self.patch)
        self.assertIn("fn toggle_osk_and_b_close_overlay_before_page_back", self.route)
        self.assertIn("if !bp.is_steam_skin() {", self.patch)

    def test_labels_all_four_existing_locales(self):
        keys = ("All", "Library", "Store", "Friends", "Unavailable", "Store unavailable",
                "Loading…", "No games found", "No matching games", "Offline",
                "Type a game's name", "Loading your library…", "The store didn't load",
                "Could not load library", "Try again")
        for lang in ("zh-CN", "es", "fr", "ru"):
            locale = read(ROOT / "crates/i18n/locales" / (lang + ".toml"))
            for key in keys:
                self.assertIn('"' + key + '" =', locale, (lang, key))

    def test_no_new_external_channel_or_mutation(self):
        for forbidden in ("Command::", "StoreClient::", "std::fs", "f.app.state.friends",
                          "send(", "https://", "http://"):
            self.assertNotIn(forbidden, self.entry + self.projection)
        self.assertIn("self.visit.scope == Scope::Friends", self.entry)
        self.assertIn('notice(ui, f, &mut y, t!("Unavailable"), false)', self.entry)

    def test_regression_fixtures_present_not_executed_by_this_script(self):
        names = re.findall(r"#\[test\]\s*fn (\w+)\(", self.projection)
        self.assertEqual(len(set(names)), 21)
        self.assertIn("fn search_route_stack_restores_query_scroll_and_result_focus()", self.patch)

    def test_partial_library_uses_real_catalog_completion_and_visibility_gate(self):
        self.assertIn("catalog_complete = f.app.state.apps.is_some()", self.entry)
        self.assertIn("visibility_ready", self.entry)
        section = self.projection.split("fn library_projection", 1)[1].split("fn store_source", 1)[0]
        self.assertLess(section.index("if !visibility_ready"), section.index("let Some(rows) = read_rows()"))
        self.assertIn("Projection::Partial(rows, if online", section)
        self.assertIn("Projection::Unavailable", section)
        self.assertIn("Projection::Ready(local) | Projection::Partial(local, _)", self.entry)
        self.assertIn('t!("Loading your library…")', self.entry)

    def test_store_slot_is_not_polled_during_debounce_or_absent_provider(self):
        self.assertIn("store_source(self.owner.can_read_store()", self.entry)
        self.assertIn("if !submitted", self.entry)
        self.assertIn("return (false, Projection::Loading)", self.entry)
        self.assertIn("with_provider().unwrap_or((false, Projection::Unavailable))", self.projection)
        self.assertIn("self.visit.observe_store(polled, &rows)", self.entry)
        self.assertIn("else if polled", self.projection)
        self.assertIn("Projection::Partial(items, PartialStatus::Loading)", self.projection)

    def test_idle_and_error_have_explicit_labels_without_raw_provider_diagnostics(self):
        self.assertIn("} else if query.is_empty()", self.entry)
        self.assertIn('t!("Type a game\'s name")', self.entry)
        self.assertIn("Projection::Error(_) => notice", self.entry)
        self.assertIn('t!("The store didn\'t load")', self.entry)
        self.assertNotIn("i18n::tr_dyn(&error)", self.entry)

    def test_retry_is_explicit_current_error_only_and_uses_existing_slot(self):
        self.assertIn("Projection::Error(_) => {", self.entry)
        self.assertIn('Id::unique(("bp-search-store-retry", key))', self.entry)
        self.assertIn("FocusAnchor::Retry(retry_key)", self.entry)
        self.assertIn("activate && hit.activated && bp.page() == Page::Search", self.entry)
        self.assertIn("bp.submitted == bp.query.trim()", self.entry)
        self.assertIn("self.store_retry_key() != Some(key) || !submitted || !owner.can_read_store()", self.projection)
        self.assertIn("self.store_failed = polled && matches!(result, Projection::Error(_))", self.projection)
        self.assertEqual(self.entry.count("search_store(st, cx, &query, fresh)"), 1)
        retry = self.projection.split("fn retry_store(", 1)[1].split("fn key(", 1)[0]
        self.assertIn("self.retire_store_slot();", retry)
        self.assertNotIn("search_store", retry)

    def test_store_retry_attempt_is_distinct_from_library_identity(self):
        self.assertIn("key.attempt == self.key(key.source, key.app).attempt", self.projection)
        self.assertIn("attempt: if source == Source::Store { self.store_attempt } else { 0 }", self.projection)
        self.assertIn("self.store_attempt = self.store_attempt.wrapping_add(1)", self.projection)
        self.assertIn("matches!(result, Projection::Unavailable) && self.store_issued", self.projection)

    def test_result_return_anchor_uses_real_identity_and_includes_clipped_rows(self):
        self.assertIn("FocusAnchor::Row(self.visit.key(Source::Library", self.entry)
        self.assertIn("FocusAnchor::Row(self.visit.key(Source::Store", self.entry)
        self.assertIn("focus_candidates[0] = local.iter().find_map", self.entry)
        self.assertIn("focus_candidates[1] = items.iter().find_map", self.entry)
        self.assertIn("self.visit.remember_focus(FocusAnchor::Row(identity));", self.entry)
        self.assertIn("visit.focus_anchor().is_some_and", self.entry)
        self.assertIn("bp.focus.moved = true", self.entry)
        self.assertIn("self.focus_anchor = None", self.projection)

    def test_retired_focus_gets_non_result_scope_and_does_not_replay_press(self):
        self.assertIn("actual.filter(|anchor| self.anchor_current(*anchor))", self.projection)
        self.assertIn("(retired && old_still_focused).then_some(self.scope)", self.projection)
        self.assertIn("if browse && bp.page() == Page::Search", self.entry)
        self.assertIn("focused == Some(focus_id(anchor))", self.entry)
        self.assertIn("self.visit.reconcile_focus(actual, old_still_focused)", self.entry)
        fallback = self.entry.split("self.visit.reconcile_focus(actual, old_still_focused)", 1)[1]
        self.assertIn("bp.focus.take_press()", fallback)
        self.assertIn('Id::unique(("bp-search-source", scope))', fallback)
        self.assertIn("bp.focus.redirect_direction(fallback)", fallback)

    def test_native_visibility_is_one_exact_provider_proof_and_cache_is_separate(self):
        self.assertIn("self.owner.account != cx.state.steam_id", self.entry)
        self.assertIn("lib.managed_hidden(self.owner.account, cx.state.steam_id)?.clone()", self.entry)
        self.assertIn("LibraryVisibility::new(cx.state.steam_id, lib.collections_rev(), hidden)", self.entry)
        self.assertIn("visibility.and_then(|proof| global_library_hits_verified", self.entry)
        self.assertIn("struct LibraryVisibility", self.projection)
        self.assertIn("std::sync::Arc<std::collections::BTreeSet<AppId>>", self.projection)
        self.assertIn("visibility.owner != f.app.state.steam_id", self.patch)
        self.assertIn("(raw.to_owned(), v.clone())", self.patch)
        self.assertIn("old == signature && old_proof == proof", self.patch)
        self.assertIn("proof.hidden.clone()", self.patch)
        self.assertIn('"bp-native-global-library-hits"', self.patch)
        self.assertIn("global_library_hits_impl(bp, ui, f, raw, None).unwrap_or_default()", self.patch)

    def test_missing_verified_library_read_is_unavailable_not_empty(self):
        section = self.projection.split("fn library_projection", 1)[1].split("fn store_source", 1)[0]
        self.assertIn("read_rows: impl FnOnce() -> Option<T>", section)
        self.assertIn("let Some(rows) = read_rows() else {", section)
        miss = section.split("let Some(rows) = read_rows() else {", 1)[1].split("};", 1)[0]
        self.assertIn("Projection::Unavailable", miss)
        self.assertIn("-> Option<GlobalSearchHits>", self.patch)
        self.assertIn("return Some(hits)", self.patch)

if __name__ == "__main__":
    unittest.main(verbosity=2)
