"""Only synthetic libtest streams. Run with python3 -I -B."""
import contextlib
import importlib.util
import io
from pathlib import Path
import re
import unittest

spec = importlib.util.spec_from_file_location("gate", Path(__file__).with_name("odin3-core-results.py"))
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


def fixture(names, ignored=()):
    names = list(names)
    count = len(names) + len(ignored)
    rows = [f"running {count} test" + ("s" if count != 1 else "")]
    rows.extend(f"test {n} ... ok" for n in names)
    rows.extend(f"test {n} ... ignored, private-marker" for n in ignored)
    rows.append(f"\ntest result: ok. {len(names)} passed; 0 failed; {len(ignored)} ignored; "
                "0 measured; 107 filtered out; finished in 0.02s\n")
    return ("\n" + "\n".join(rows) + "\n").encode()


class Results(unittest.TestCase):
    def check(self, suite, data, expected):
        stream = io.BytesIO(data)
        output = io.StringIO()
        with contextlib.redirect_stderr(output), contextlib.redirect_stdout(output):
            self.assertEqual(gate.main([suite], stream), expected)
        self.assertNotIn("private-marker", output.getvalue())
        if expected != 2:
            self.assertEqual(stream.tell(), len(data))
        return output.getvalue()

    def test_all_suites_and_unrelated_tests(self):
        for suite, required in gate.REQUIRED.items():
            self.check(suite, fixture(required), 0)
            extra = fixture(["extra", *reversed(required)], ["ignored_other"])
            self.check(suite, extra.replace(b"\n", b"\r\n"), 0)

    def test_should_panic_row_is_accepted(self):
        required = gate.REQUIRED["aurora"]
        rows = [f"running {len(required) + 1} tests"]
        rows.extend(f"test {n} ... ok" for n in required)
        rows.append("test odin_resume::transition_tests::rejects_bad_addr - should panic ... ok")
        rows.append(
            f"\ntest result: ok. {len(required) + 1} passed; 0 failed; 0 ignored; "
            "0 measured; 10 filtered out; finished in 0.02s\n"
        )
        self.check("aurora", ("\n" + "\n".join(rows) + "\n").encode(), 0)

    def test_drop_each_required_even_when_count_unchanged(self):
        for suite, required in gate.REQUIRED.items():
            for name in required:
                others = [x for x in required if x != name]
                self.assertIn(name, self.check(suite, fixture(others + [name + "_other"]), 1))
                self.assertIn(name, self.check(suite, fixture(others, [name]), 1))

    def test_w52_checked_new_synthetic_selectors_remain_in_existing_lanes(self):
        workflow = (Path(__file__).resolve().parents[1] / ".github/workflows/linux-arm64.yml").read_text(encoding="utf-8")
        flat = re.sub('\\\\\\n[ \\t]*', " ", workflow)
        core = re.search('(?m)^[ \\t]+core_filters=\\(([^)\\n]+)\\)[ \\t]*$', flat)
        desktop = re.search('(?m)^[ \\t]+checked aurora -p aurora --bin aurora -- ([^\\n]+)$', flat)
        self.assertIsNotNone(core)
        self.assertIsNotNone(desktop)
        self.assertIn('for pkg in local client depot; do', workflow)
        self.assertIn('checked "$pkg" -p "$pkg" --lib -- "${core_filters[@]}"', workflow)
        self.assertEqual(len(re.findall('(?m)^\\s+checked aurora -p aurora --bin aurora -- ', workflow)), 1)
        filters = {"core": core[1].split(), "aurora": desktop[1].split()}
        # Exact new fixture names, not an open-ended w52_ prefix.
        expected = {
            "core": (
                "w52_qam_group_routes_are_typed_and_fixed_and_response_is_exact",
                "w52_qam_group_real_row_ids_not_titles_and_verified_next",
                "w52_qam_group_empty_login_blocked_and_wrong_board_are_distinct",
                "w52_qam_group_overlay_actual_href_exactly_matches_positive_id",
                "w52_qam_group_thread_requires_board_op_reply_and_page_bound",
                "w52_qam_group_chrome_json_is_inert_and_bound_to_comment_container",
                "w52_qam_group_forged_structures_controls_and_limits_fail_closed",
                "w52_touch_sources_sparse_legacy_and_exact_scoped_readback",
                "w52_stick_ring_wire_slots_preserve_old_sparse_bindings_and_scoped_commands",
                "w52_fallback_quicktest_exact_roster_current_hold_release_and_expiry",
                "w52_fallback_quicktest_missing_ambiguous_disconnect_and_reopen_revoke",
                "w52_touch_sources_probe_count_click_slots_and_failed_sample",
                "w52_touch_sources_independent_release_failure_generation_and_program_slots",
                "w52_touch_sources_explicit_dual_modes_continuous_gain_manual_priority_and_lift",
                "w52_stick_ring_live_route_menu_gap_collision_and_receipt_gate",
                "w52_stick_ring_eight_directions_and_radial_hysteresis",
                "w52_stick_ring_dual_menu_retirement_requires_real_neutral",
                "w52_friend_groups_full_and_roster_arrive_in_either_order",
                "w52_friend_groups_unknown_empty_invalid_and_incremental_are_distinct",
                "w52_friend_groups_readd_never_revives_old_relation_including_pre_roster",
                "w52_friend_groups_old_scope_and_old_turn_cannot_restore_after_retirement",
                "w52_group_read_exact_wire_minimal_projection_never_defaults",
                "w52_group_read_envelope_and_parental_hints_are_only_revocation",
                "w52_group_read_explicit_one_shot_same_visit_url_and_local_gates",
                "w52_group_read_clock_reconnect_and_revoked_receipts_fail_closed",
                "w52_store_os_manual_resume_preserves_deadline_budget_projection_and_one_use",
                "w52_store_os_manual_resume_denials_expiry_and_exhausted_budget_are_terminal",
                "w52_store_os_resume_offer_is_current_and_consumed_once",
                "w52_profile_avatar_motion_witness_retires_on_same_account_and_transport_loss",
                "w52_media_lost_settles_pending_device_tickets_before_back_and_late_receipts",
                "w52_ready_manifest_exact_copy_uncached_same_shape_and_unknowns",
            ),
            "aurora": (
                "w52_friend_avatar_motion_save_readback_keeps_previous_on_failure",
                "w52_friend_avatar_motion_exact_eframe_storage_readback",
                "w52_chat_restore_pref_is_opt_in_typed_bounded_and_only_clears_owner",
                "w52_chat_restore_request_is_inert_until_fresh_roster_and_explicit_close",
                "w52_chat_restore_friend_removal_between_roster_receipts_retires_local_bookmark",
                "w52_chat_restore_relogin_raw_group_merge_and_permission_loss_do_not_revive",
                "w52_manual_clip_key_alternate_review_return_holds_original_expiry_and_default_unchanged",
                "w52_ready_read_cache_warms_unchanged_scan_and_expires_exactly",
                "w52_ready_old_scan_or_owner_receipt_never_publishes_or_starts_second_flight",
                "w52_ready_copy_volume_removal_duplicate_and_failed_read_fail_closed",
                "w52_ready_reader_is_bounded_and_retires_only_exact_active_rows",
                "w52_detail_pending_update_remains_unattributed_until_current_copy_tick",
                "w52_detail_integrity_is_independent_read_only_and_running_has_priority",
                "w52_micro_scope_accepts_the_real_login_sequence_and_rejects_reconnect_gap",
                "w52_micro_real_auth_retirement_clears_autoplay_tags_and_search_lease",
                "w52_theme_entry_real_reconnect_gap_and_late_shelf_reply_are_retired",
            ),
        }
        for suite, tests in expected.items():
            for name in tests:
                with self.subTest(suite=suite, name=name):
                    self.assertEqual(filters[suite].count(name), 1)
                    self.assertNotIn(name, filters["aurora" if suite == "core" else "core"])
        self.assertIn("bigpicture::", filters["aurora"])
        general = "builtin::store::tests::w52_saver_shot_general_receipt_requires_current_nonempty_known_descriptors"
        self.assertTrue(any(selector in general for selector in filters["aurora"]))
        self.assertNotIn("w52_", filters["core"])
        self.assertNotIn("w52_", filters["aurora"])
        self.assertNotIn("w52_saver_shot_general_", filters["aurora"])

    def test_tb0_five_artwork_boundaries_and_account_cases_stay_required(self):
        root = Path(__file__).resolve().parents[1]
        workflow = (root / ".github/workflows/linux-arm64.yml").read_text(encoding="utf-8")
        # Read the literal selectors used by the ARM64 job, not an invented
        # filter list. odin3-test-target.py passes these as libtest substrings.
        workflow = re.sub(r"\\\n[ \t]*", " ", workflow)
        client = re.search(r"(?m)^[ \t]+core_filters=\(([^)\n]+)\)[ \t]*$", workflow)
        desktop = re.search(r"(?m)^[ \t]+checked aurora -p aurora --bin aurora -- ([^\n]+)$", workflow)
        self.assertIsNotNone(client)
        self.assertIsNotNone(desktop)
        self.assertIn('for pkg in local client depot; do', workflow)
        self.assertTrue('checked "$pkg" -p "$pkg" --lib -- "${core_filters[@]}"' in workflow,
                        "client no longer uses the core selectors")
        filters = {"client": client[1].split(), "aurora": desktop[1].split()}

        cases = {
            # Localized cache and account-owned grid; Library/Home paint gates.
            ("aurora", "bigpicture::steam_ui::library::gap15::tests"): (
                "local_portrait_requires_portrait_art_for_the_same_app",
                "portrait_prefers_owner_then_exact_and_localized_disk_cache",
                "localized_header_cache_uses_exact_and_hashed_paths_before_english",
            ),
            ("aurora", "bigpicture::steam_ui::library::tests"): (
                "library_portrait_never_uses_cached_or_remote_header",
            ),
            ("aurora", "bigpicture::steam_ui::home::tests"): (
                "tb0_home_portrait_painter_uses_current_owner_without_wide_fallback",
            ),
            # Active language, image/image2x slot, and pregenerated fallback.
            ("client", "pics::tests"): (
                "artwork_language_changes_reuse_catalog_without_cross_locale_cache_keys",
                "artwork_image2x_stays_with_its_locale_and_slot",
                "artwork_raster_variants_preserve_locale_slot_and_migrate_the_old_projection",
                "legacy_art_without_language_uses_the_default",
            ),
            ("aurora", "image_cache::tests"): (
                "localized_art_waits_for_preferred_then_falls_back_using_real_url_keys",
                "localized_art_preserves_cache_only_and_rejects_unscoped_fallbacks",
                "localized_art_portrait_candidates_skip_wrong_shape_before_pregenerated_fallback",
            ),
            ("aurora", "bigpicture::screens"): (
                "recent_home_history_requires_the_active_owner_and_respects_hidden_apps",
                "social_presence_does_not_use_hidden_or_reconnecting_personas",
            ),
            ("aurora", "bigpicture::steam_ui::detail::tests"): (
                "cached_detail_achievement_art_matches_game_lock_and_visibility",
                "cached_detail_avatar_replaces_only_its_own_valid_hash",
                "detail_category_badges_only_include_known_present_metadata",
            ),
        }
        sources = {"client": "crates/client/src", "aurora": "apps/desktop/src"}
        # `library.rs` mounts gap15 with #[path = "gap15.rs"], so its source
        # lives one directory above the module path implied by its test names.
        path_overrides = {
            "bigpicture::steam_ui::library::gap15::tests": "bigpicture/steam_ui/gap15.rs",
        }
        for (suite, module), names in cases.items():
            path = path_overrides.get(
                module, module.removesuffix("::tests").replace("::", "/") + ".rs")
            source = (root / sources[suite] / path).read_text(encoding="utf-8")
            for name in names:
                exact = f"{module}::{name}"
                with self.subTest(suite=suite, exact=exact):
                    self.assertEqual(gate.REQUIRED[suite].count(exact), 1)
                    self.assertTrue(any(selector in exact for selector in filters[suite]))
                    self.assertRegex(source, rf"#\[test\]\s+fn\s+{re.escape(name)}\s*\(")

    def test_w121_mandatory_arm64_paths(self):
        for name in (
            "launch::runtime_config::w121_private_parent_edits_are_atomic_and_reset_preserves_display",
            "launch::private_arm64::tests::w124_private_arm64_requires_real_elf_machine_not_name_or_script",
            "session::odin_stop::tests::w130_pending_abort_requires_original_owner_worker_turn_and_one_user_action",
            "session::odin_stop::tests::w130_deferred_abort_only_on_fresh_verified_window_and_scoped_gate",
            "session::odin_stop::tests::w130_deferred_abort_drops_queued_or_retired_request_without_signalling",
            "launch::private_arm64::tests::w124_private_arm64_binding_rejects_tool_mount_digest_and_target_drift",
            "launch::private_arm64::tests::w124_private_arm64_command_identity_is_exact_not_substring",
            "session::qa_verify::tests::w124_display_sequence_is_the_consumed_success_only",
            "compat::tests::w124_local_selection_checked_private_write_and_readback",
            "launch::runtime_config::w124_bound_private_compat_read_requires_same_live_generation",
            "session::qa_verify::tests::w124_qa_verify_requires_accept_worker_emission_and_exact_token_once",
            "session::qa_verify::tests::w124_qa_verify_lost_old_request_cannot_poison_later_identity",
            "session::odin_tracking::tests::cancelled_launch_needs_new_owned_game_evidence_and_cannot_revive_a_terminal_ticket",
            "session::odin_tracking::tests::class_fallback_cannot_supply_a_direct_recovery_peer",
            "session::odin_observer::waiter_receipts::start_crossed_by_cancel_returns_ownership_for_fresh_proof",
            "session::odin_observer::waiter_receipts::scoped_start_and_terminal_reject_retired_or_replaced_run_even_for_same_app",
            "session::odin_observer::integration::queued_start_before_cancel_is_rechecked_and_an_exited_game_is_not_started",
            "launch::tests::p04b_lepton_armada_commandline_and_non_windows_compat_pin",
            "launch::tests::w126_lepton_alias_validates_same_user_unlinked_socket_and_path",
            "launch::tests::w126_lepton_alias_after_scope_preserves_wsi_explicit_env_and_other_launches",
            "download::failure::w127_worker_terminal_preserves_kind_even_for_identical_text",
            "launch::runtime_config::tests::w127_unknown_and_malformed_wine_are_not_a_silent_default",
            "launch::runtime_config::tests::w127_wine_version_survives_legacy_edits_and_clears_only_its_own_field",
            "launch::wine_version::tests::official_release_from_independent_sources_not_host_name",
            "launch::game_resolution::global_fallback_is_typed_and_explicit_game_policy_is_authoritative",
            "launch::game_resolution::selected_resolution_leaves_explicit_graphics_and_hdr_env_untouched",
            "launch::game_resolution::w181_resolution_prepares_real_game_argv_without_launching",
            "launch::game_resolution::w181_resolution_respects_internal_default_native_and_player_wrapper",
            "launch::game_resolution::odin_sway_parent_identity_is_independent_of_game_backend_and_old_aliases",
            "launch::game_resolution::odin_sway_saved_game_and_global_modes_preserve_exact_native_and_compat_command",
            "launch::game_resolution::odin_sway_legacy_socket_beats_alias_only_for_an_owned_wayland_parent",
            "launch::wine_version::tests::version_pin_never_selects_a_carrier_or_accepts_a_version_mismatch",
            "state::w127_typed_cancel_retires_only_its_transfer_and_failure_stays_failed",
            "download::lepton::tests::w127_graph_rejects_cross_depot_collision_cycles_and_linked_parents",
            "download::lepton::tests::w127_guest_rebases_absolute_and_rejects_escape_or_ambiguous_syntax",
            "download::lepton::tests::w127_repair_rejects_foreign_or_incomplete_acf_and_unpinned_cache",
            "download::lepton::native::tests::w127_native_readonly_partial_retry_and_idempotent_projected_link",
            "download::lepton::native::tests::w127_native_refuses_linked_ancestors_conflicts_and_same_name_aliases_before_write",
            "download::lepton::native::tests::w127_native_reject_parent_replaced_or_destination_raced_without_overwrite",
            "store::qa_transfers::tests::w121_private_parent_requires_live_generation_and_matching_app",
            "store::qa_transfers::tests::w121_private_parent_live_routes_never_touch_disk_or_exported_overrides",
            "session::qa_verify::tests::w121_qa_verify_correlates_unique_app_and_counts_fail_closed",
            "session::qa_verify::tests::w121_qa_verify_success_requires_complete_report_and_applied_ui",
        ):
            self.assertEqual(gate.REQUIRED["client"].count(name), 1, name)
        for name in (
            "bigpicture::qa_state::w46_layer_tests::qa_state_w120_g11_keyboard_public_focus_is_real_fresh_and_private_safe",
            "bigpicture::odin::game_keyboard::tests::w120_g11_editor_focus_privacy_and_cancel",
            "bigpicture::quick_access::decky::host::runtime::tests::store_shortcut_guard_is_host_owned_and_only_published_for_the_audited_document",
            "bigpicture::quick_access::decky::host::shortcuts::tests::w121_p04b_remove_preserves_unattributed_runtime_pins",
            "bigpicture::quick_access::decky::host::tests::w122_set_compat_tool_rpc_requires_checked_set_and_clear",
            "bigpicture::quick_access::decky::host::tests::w122_set_compat_tool_rpc_actual_private_scope_rejects_other_app_and_stale_seed",
            "bigpicture::quick_access::decky::tests::w122_stock_store_picker_private_home_boundary",
            "bigpicture::quick_access::decky::tests::w122_stock_store_picker_rejects_linked_and_stale_rows",
            "builtin::library::w121_verify_ui_receipt_tests::w121_verify_ui_rejects_stale_empty_and_incomplete_reports",
            "bigpicture::steam_ui::game_menus::tests::w121_verify_focus_requires_authorized_visible_registered_verify_action",
            "bigpicture::steam_ui::game_menus::tests::w121_verify_focus_reports_once_per_visit_without_replaying_busy_changes",
            "bigpicture::qa_download::w122_downloads::w122_downloads_projection_preserves_nulls_actual_bytes_and_private_lease_rotation",
            "bigpicture::qa_download::w122_downloads::w122_downloads_actual_painters_count_only_their_emitted_visible_rects",
            "bigpicture::screens::re5_download_tests::w122_downloads_producer_uses_popped_worker_not_first_pending_id",
            "bigpicture::qa_state::w114_downloads_observation_tests::w122_downloads_end_pass_drops_late_discard_and_never_replays_it",
            "bigpicture::qa_state::w114_downloads_observation_tests::w122_downloads_staging_refuses_sibling_discarded_hidden_late_and_foreign_frames",
            "bigpicture::qa_state::w114_downloads_observation_tests::w122_query_origin_rejects_foreign_covered_and_unadmitted_pages",
            "bigpicture::qa_state::w114_downloads_observation_tests::w122_query_origin_keeps_first_visible_pass_and_edges_only",
            "qa_present::tests::w123_clock_detail_requires_literal_opt_in_and_live_domain",
            "qa_present::tests::w123_earlier_request_bracket_does_not_rescue_invalid_legacy_presentation",
            "bigpicture::screens::library_search_entry::qa_tools::tests::w123_tools_only_fixed_owned_nonhidden_empty_query_source",
            "bigpicture::screens::library_search_entry::qa_tools::tests::w123_tools_retained_shapes_not_occluded_mutated_or_duplicated",
            "bigpicture::screens::library_search_entry::qa_tools::tests::w123_tools_final_root_and_discard",
            "bigpicture::screens::library_search_entry::qa_tools::tests::w123_tools_dedup_visit_and_axis",
            "bigpicture::steam_ui::game_menus::qa_tool_properties::tests::w123_properties_record_not_root_fallback",
            "bigpicture::steam_ui::game_menus::qa_tool_properties::tests::w123_properties_retained_root_only",
            "bigpicture::steam_ui::game_menus::qa_tool_properties::tests::w123_properties_edges_and_phase_binding",
            "bigpicture::screens::library_search_entry::qa_tools::tests::w124_deep_tools_chain_requires_prior_consecutive_same_scope",
            "bigpicture::screens::library_search_entry::qa_tools::tests::w124_deep_target_requires_real_retained_visible_grid_and_card",
            "bigpicture::screens::library_search_entry::qa_tools::tests::w124_deep_chain_crosses_partial_target_and_chrome_occluded_first_cell",
            "bigpicture::steam_ui::detail::qa_tool_detail::tests::w124_detail_identity_requires_exact_owned_nonhidden_tool",
            "bigpicture::steam_ui::detail::qa_tool_detail::tests::w124_detail_retained_gate_and_missing_button_do_not_imply_start_disabled",
            "bigpicture::steam_ui::detail::qa_tool_detail::tests::w124_detail_footprint_rejects_cover_clipping_and_duplicate",
            "bigpicture::steam_ui::game_menus::qa_tool_properties::tests::w124_one_registered_hop_only_and_no_neighbor_disclosure",
            "odin_sway::ipc::tests::w126_actual_menu_drop_restores_only_after_direct_focus_and_two_matching_trees",
            "odin_sway::ipc::tests::w126_menu_restore_rejects_foreign_layer_pid_reuse_extra_window_and_focus_fork",
            "odin_sway::ipc::tests::w126_original_home_matches_only_bound_game_and_rejects_title_gaps",
            "odin_sway::ipc::tests::w126_late_owned_game_promotes_once_without_another_event",
            "odin_sway::ipc::tests::w126_late_mapping_rejects_identity_focus_popup_and_revocation_before_commands",
            "odin_sway::ipc::tests::w126_known_early_reveal_without_label_retains_only_bounded_unissued_fallback",
            "bigpicture::screens::re5_download_tests::w127_pause_selects_one_mini_progress_not_two_active_bars",
            "bigpicture::screens::re5_download_tests::w127_width_is_linear_for_200ms_and_resets_across_discontinuities",
            "builtin::downloads::download_policy_tests::w127_cancel_is_neutral_but_an_ordinary_failure_with_the_same_text_is_not",
            "bigpicture::steam_skin_views::tests::w127_paused_header_draws_one_label_one_compact_track_and_no_active_fills",
            "bigpicture::quick_access::decky::wine_versions::tests::the_game_must_be_unambiguous",
            "bigpicture::quick_access::decky::wine_versions::tests::leaving_the_native_page_discards_a_pending_read_and_controller_activation",
            "bigpicture::quick_access::decky::wine_versions::tests::only_versions_from_an_explicit_host_can_be_selected",
            "bigpicture::guide_tests::w127_shortcut_home_return_requires_real_matching_exit_and_live_owner",
            "builtin::library::w127_shortcut_exit_receipt_only_for_confirmed_last_matching_serial",
            "lepton_repair::tests::explicit_maintenance_only",
            "lepton_repair::arm::tests::complete_inventory_or_refusal",
            "lepton_repair::arm::tests::cannot_hide_an_unmounted_or_second_install",
            "lepton_repair::arm::tests::shared_and_exclusive_inode_leases_do_not_overlap",
            "lepton_repair::arm::tests::related_processes_not_only_tool_appid",
            "odin_sway::ipc::tests::w130_titleless_home_is_complete_at_both_fullscreen_modes",
            "odin_sway::ipc::tests::w130_fullsize_home_never_gets_forced_fullscreen_or_foreign_focus",
            "odin_sway::ipc::tests::w130_empty_workspace_stacks_before_first_mapping_without_a_wrapper",
            "odin_sway::ipc::tests::w130_handoff_targets_only_the_new_window_even_when_it_disappears",
            "odin_sway::ipc::tests::w131_nested_exit_is_single_use_after_layer_release_and_cancels_on_new_claim",
            "odin_sway::ipc::tests::w131_nested_binding_rejects_foreign_output_client_and_focus_changes",
            "odin_sway::ipc::tests::w131_nested_focus_handoff_checks_both_seats_and_never_changes_geometry",
            "bigpicture::steam_ui::game_menus::w11_odin_resolution_never_uses_launcher_mode_as_game_readback",
            "odin_layer::navigation::tests::menu_navigation_only_decodes_twelve_actions_and_preserves_grant_history",
            "odin_layer::navigation::tests::native_navigation_refusal_distinguishes_denial_from_missing_reply",
            "odin_sway::tests::single_attempt_never_retries_or_falls_back",
            "odin_sway::tests::single_attempt_refuses_busy_or_foreign_seat",
            "odin_sway::tests::single_attempt_requires_explicit_private_drm",
            "odin_sway::drm_probe::tests::single_attempt_rejects_unknown_master_and_existing_leases",
            "bigpicture::odin::bridge::tests::menu_navigation_needs_confirmed_live_capture_before_map",
            "bigpicture::odin::plumber::tests::menu_navigation_programmatic_acquire_readback_and_loss",
            "odin_sway::tests::w130_titleless_stacks_opt_in_is_limited_to_the_bundled_rotation_compositor",
            "bigpicture::steam_ui::library::tests::w130_lepton_stop_cover_selects_button_pad_and_click_target_exact_launch",
            "bigpicture::steam_ui::library::tests::w130_lepton_stop_stale_focus_and_pending_never_restart_or_retarget",
            "builtin::library::lepton_stop::tests::lepton_stop_requires_original_shortcut_and_direct_script_operands",
            "builtin::library::lepton_stop::tests::lepton_stop_rejects_other_user_scope_parent_or_group",
            "builtin::library::lepton_stop::tests::lepton_stop_sends_once_never_turns_a_request_into_exit",
            "launch_popup::tests::w127_steam_abort_uses_one_instance_clock_and_consumes_early_back",
            "launch_popup::tests::odin_transport_reconnect_retires_pending_window_and_modal_until_fresh_turn",
            "launch_popup::tests::odin_transport_reconnect_rejects_stale_and_unverified_windows",
            "launch_popup::tests::odin_transport_reconnect_keeps_only_current_playing_generation",
            "lepton_repair::process::tests::session_role_requires_the_maintenance_login_ancestor",
            "lepton_repair::process::tests::protected_host_roles_have_independent_evidence",
            "lepton_repair::process::tests::related_workload_wins_over_host_role",
            "lepton_repair::process::tests::ambiguous_or_unbound_role_fails_closed",
            "lepton_repair::arm::tests::pinned_process_rejects_same_inode_or_missing_exe",
            "bigpicture::quick_access::decky::wine_versions::tests::custom_wrapper_blocks_setting_but_never_clearing_a_wine_version",
            "bigpicture::quick_access::decky::local_bridge::manager::tests::w124_failed_selection_task_invalidates_old_native_readback",
            "builtin::library::w124_verify_lifetime::w124_exact_request_recovery_and_stale_generation_never_consume_new_scope",
            "bigpicture::steam_ui::game_menus::qa_tool_properties::tests::w124_last_check_stale_copy_visit_and_replacement_never_match",
            "bigpicture::steam_ui::game_menus::qa_tool_properties::tests::w124_result_is_the_complete_actual_glyph_not_title_or_overlap",
            "bigpicture::quick_access::decky::local_bridge::wine_cellar::tests::w124_private_selection_readback_does_not_cache_or_equate_unknown_to_reset",
            "builtin::library::w124_verify_lifetime::scope_cleared_on_target_invalidation_and_report_replacement_only",
        ):
            self.assertEqual(gate.REQUIRED["aurora"].count(name), 1, name)

    def test_all_required_names_are_reachable_by_arm64_selectors(self):
        root = Path(__file__).resolve().parents[1]
        workflow = (root / ".github/workflows/linux-arm64.yml").read_text(encoding="utf-8")
        workflow = re.sub(r"\\\n[ \t]*", " ", workflow)
        rows = re.findall(r"(?m)^[ \t]+checked ([\w-]+) [^\n]+? -- ([^\n]+)$", workflow)
        self.assertEqual(len(rows), len(dict(rows)))
        selectors = {suite: flags.split() for suite, flags in rows}
        core = re.search(r"(?m)^[ \t]+core_filters=\(([^)\n]+)\)[ \t]*$", workflow)
        loop = re.search(r'(?m)^[ \t]+for pkg in ([^;\n]+); do\n[ \t]+'
                         r'checked "\$pkg" -p "\$pkg" --lib -- "\$\{core_filters\[@\]\}"$', workflow)
        self.assertIsNotNone(core)
        self.assertIsNotNone(loop)
        selectors.update((suite, core[1].split()) for suite in loop[1].split())
        self.assertEqual(set(selectors), set(gate.REQUIRED))
        for suite, names in gate.REQUIRED.items():
            self.assertEqual(len(names), len(set(names)))
            for name in names:
                with self.subTest(suite=suite, name=name):
                    self.assertTrue(any(f in name for f in selectors[suite]))

        # M18E selected 9908 passing ARM tests but omitted this Linux-capable
        # shell toast group, including the Windows-discovered regression.
        # Require the literal exact selectors on the checked aurora row;
        # a broad selector or a similarly named test is not this coverage.
        shell = (root / "apps/desktop/src/shell.rs").read_text(encoding="utf-8")
        for name in (
            "w52_global_toast_corner_uses_actual_header_first_row_switch_and_hud",
            "w52_empty_toast_stack_skips_policy_lookup_until_feedback_exists",
            "w52_notice_header_form_footprints_follow_current_viewport_pass",
        ):
            exact = f"shell::{name}"
            with self.subTest(suite="aurora", name=exact):
                self.assertEqual(selectors["aurora"].count(exact), 1)
                self.assertRegex(shell, rf"#\[cfg\(test\)\]\s+#\[test\]\s+fn\s+{re.escape(name)}\s*\(")

    def test_w113_w114_named_qa_evidence_is_required_and_selected(self):
        # Include the verified base and integrated Wave 114 receipts. Keep
        # this independent of gate.REQUIRED: a deleted requirement must fail.
        cases = {
            ("client", "launch::tests"): (
                "w114_private_qa_external_gate_is_fail_closed",
                "w114_external_gate_does_not_restrict_ordinary_launch",
            ),
            ("client", "ingame"): (
                "w114_qa_parent_wire_blocks_requests_and_all_stream_receipts_without_disabling_overlay",
                "w114_qa_parent_screenshot_permission_rejects_before_any_destination_or_writer",
            ),
            ("aurora", "bigpicture::qa_state::w114_downloads_observation_tests"): (
                "w114_downloads_draw_pass_requires_the_original_retained_root",
                "w114_downloads_absence_is_not_empty_and_eight_fields_are_exact",
                "w114_downloads_retires_hidden_duplicate_transition_and_private_receipts",
                "w114_downloads_async_and_layer_cannot_republish_retired_report",
            ),
            ("aurora", "bigpicture::screens::re5_download_tests"): (
                "w114_downloads_observation_refuses_options_and_action_transition_frames",
                "w114_downloads_observation_distinguishes_empty_active_and_paused_hero",
                "w114_downloads_observation_keeps_warning_policy_and_nonvisible_rows_independent",
            ),
            ("aurora", "bigpicture::screens::media::tests"): (
                "w114_steam_album_navigates_all_rows_and_bounds_work_to_the_viewport",
            ),
            ("aurora", "overlay"): (
                "w114_qa_sway_capture_flags_and_renderer_f12_mapping_are_blocked",
            ),
            ("aurora", "overlay::screenshot_receipts::tests"): (
                "w114_qa_receipts_and_targets_refuse_before_lookup_dispatch_or_late_result",
            ),
            ("aurora", "qa_pass::tests"): (
                "w114_root_swap_tracks_only_the_retained_egui_paint_and_never_reuses_it",
                "w114_root_swap_rejects_nested_nonroot_discard_and_counter_mismatch",
            ),
            ("aurora", "qa_root_observer::tests"): (
                "only_the_root_can_observe_and_registration_is_not_replaceable",
                "observations_bracket_the_supplied_swap_and_preserve_its_error",
                "sequences_are_increasing_and_exhaustion_never_reuses_an_id",
            ),
            ("aurora", "qa_present::tests"): (
                "w115_sample_requires_the_advertised_clock_and_same_manager_lifetime",
                "w115_presented_may_precede_swap_return_but_not_the_before_sample",
                "opted_in_guest_binds_only_presentation_even_with_repeated_output_globals",
                "registration_needs_verified_isolation_literal_opt_in_and_retained_loop",
                "failed_or_missing_swap_never_proves_a_presentation",
                "missing_receipt_holds_its_slot_and_late_terminal_keeps_its_key",
                "saturated_sink_records_loss_instead_of_waiting",
            ),
            ("aurora", "bigpicture::qa_cover::pass_trace::live"): (
                "actual_probe_keeps_anonymous_focus_even_when_legacy_id_is_private",
            ),
            ("aurora", "bigpicture::qa_cover::pass_trace::tests"): (
                "only_explicit_session_root_and_current_window_can_emit_once",
                "mixed_pass_or_other_route_is_not_a_cover_witness_and_overflow_is_explicit",
            ),
            ("aurora", "bigpicture::screens::library_search_entry::re5_search_geometry_tests"): (
                "search_go_to_store_keeps_text_without_counting_a_missing_header",
                "search_qa_probe_detects_actual_clipped_text_even_during_loading",
            ),
            ("aurora", "bigpicture::steam_ui::osk::tests"): (
                "w114_osk_idle_modifier_caption_matches_english_and_zh_pinyin_layouts",
                "w114_osk_heavy_theme_paints_only_idle_edits_with_true_regular_family",
                "w114_osk_idle_named_family_falls_back_in_bare_egui_context",
                "w114_osk_regular_family_retains_configured_custom_primary",
            ),
            ("ui", "widgets::cover_frost_tests"): (
                "w114_paint_cover_state_pending_then_ready_and_missing_uses_one_poll_per_paint",
            ),
            ("ui", "theme::tests"): (
                "w114_osk_regular_family_is_independent_of_default_heavy_weight",
                "w114_osk_regular_family_preserves_custom_faces_and_balanced_fallback",
            ),
            ("client", "session"): (
                "w113_handoff_replacement_rejects_older_cancel_but_allows_current_dialog_without_worker",
                "w113_isolated_launch_rejects_external_steam_without_changing_the_route",
            ),
            ("client", "session::w106_manual_download_catalog_tests"): (
                "w113_queue_isolation_blocks_new_automatic_work_without_promoting_saved_rows",
                "w113_manual_metadata_shape_rejects_bad_branch_and_base_depot",
                "w113_manual_metadata_bad_some_retries_good_some_and_has_bounded_exhaustion",
                "w113_manual_metadata_auth_wait_and_disconnect_are_not_exhaustion",
            ),
            ("client", "pics::tests"): (
                "w115_21074_previous_two_public_three_inline_reconfirm_once",
                "w115_same_batch_and_legacy_cache_do_not_supply_second_witness",
                "w115_poisoned_or_missing_retry_cannot_be_laundered_by_clean_denials",
                "w115_contrary_duplicate_or_zero_token_does_not_emit_clean_wire_proof",
                "w115_explicit_credential_denial_rejects_zero_incomplete_or_conflicting_token_rows",
                "w115_reconfirmed_rows_still_share_no_wipe_bound_and_nonempty_gate",
                "w115_main_two_complete_stalled_windows_reset_on_progress",
                "w113_unconfirmed_public_stub_survives_adaptive_empty_denial_and_no_wipe",
                "w113_public_stub_provenance_survives_refetch_migration_and_verified_revoke_only",
                "w113_protected_empty_denial_cannot_mask_no_host_backoff",
                "w113_no_host_backoff_uses_recent_windows_after_real_progress",
            ),
            ("client", "session::w114_private_qa_session_tests"): (
                "w114_qa_ipc_scope_never_converts_wrong_app_missing_path_or_identity_failure_into_normal_root",
                "w114_qa_ipc_requires_current_running_game_owner_and_launch_token",
                "w114_qa_ipc_allows_read_and_existing_auth_only_and_explicitly_denies_risky_mutations",
            ),
            ("client", "installscript::tests"): (
                "w114_private_qa_scope_and_declared_script_fail_closed_without_probing",
                "w114_private_qa_script_discovery_scans_all_vdfs_without_side_effects",
                "w114_private_qa_discovery_rejects_script_dirs_links_unknown_vdf_and_bounds",
                "w114_private_qa_vdf_uncertainty_is_not_a_negative_proof",
            ),
            ("client", "launch::linux::private_shim_tests"): (
                "empty_source_and_only_expected_regular_shim_files_are_required",
                "private_shim_never_accepts_a_shared_legacy_directory_or_extra_entry",
            ),
            ("client", "launch::odin_launch::tests"): (
                "private_prefix_probe_never_falls_back_to_an_existing_library_prefix",
                "private_registry_hardlinks_are_refused",
                "private_helper_and_game_env_are_child_only_and_rechecked_after_wrap",
                "private_play_rejects_custom_options_and_unreviewed_inherited_overrides",
                "private_proton_pins_arm_mode_after_normal_inheritance_and_rechecks_wrappers",
            ),
            ("client", "launch::linux::private_child_tests"): (
                "private_cache_must_be_explicit_after_wrapping",
                "a_writable_real_cwd_or_missing_mount_is_not_read_only",
            ),
            ("client", "download::tests"): (
                "w115_existing_stage_resume_only_for_cloud_without_transfer_or_play",
            ),
            ("depot", "install::owned_parts::tests"): (
                "w115_exact_existing_resume_rehashes_and_commits",
                "w115_missing_other_version_duplicate_and_lock_never_change_existing_bytes",
                "w115_wrong_journal_or_path_index_size_and_bitmap_fail_closed",
                "w115_stage_journal_part_links_tmp_extra_and_oversized_are_rejected",
                "w115_preflight_race_and_cancel_keep_original_journal_and_parts",
            ),
            ("client", "store::qa_transfers::tests"): (
                "play_id_requires_a_canonical_nonzero_decimal_u32",
                "private_play_requires_an_exclusive_scope_and_keeps_both_queue_modes",
                "private_play_rejects_invalid_requests_and_stale_entries_before_creation",
                "private_play_revalidates_pins_and_never_disables_itself_on_error",
                "w115_cloud_private_play_uses_the_locked_cloud_download_queue",
                "w115_plain_cloud_and_transfers_keep_their_download_routes",
                "cloud_only_keeps_the_download_queue_and_rejects_even_empty_overrides",
                "cloud_only_rejects_wrong_seed_alias_and_permission_changes",
                "requires_matched_seed_empty_private_library_and_exclusive_queue",
                "queue_rejects_aliases_and_keeps_its_original_directory",
                "session_lock_excludes_both_modes_with_independent_seed_fds_and_releases_on_drop_or_error",
            ),
            ("aurora", "startup_flag_tests"): (
                "w113_isolated_launch_skips_primary_forwarding_and_pending_update",
                "w114_qa_link_ingress_disables_forwarding_startup_uri_and_registration_gate",
            ),
            ("aurora", "app::qa_uri_ingress_tests"): (
                "w114_qa_and_preview_do_not_start_instance_listener_or_queue_startup_links",
            ),
            ("aurora", "builtin::downloads::held_ui"): (
                "w113_held_metadata_failure_retains_localized_reason_and_redacts_near_matches",
            ),
            ("aurora", "builtin::downloads::download_policy_tests"): (
                "w113_manual_metadata_failure_is_exact_and_localized_in_all_languages",
            ),
            ("aurora", "bigpicture::screens::re5_download_tests"): (
                "w113_queue_head_without_primary_inspects_even_while_another_game_downloads",
            ),
            ("aurora", "bigpicture"): (
                "w113_top_level_mt01_pose_scope_and_terminal_repaint_gate",
            ),
            ("aurora", "bigpicture::quick_access"): (
                "w113_qam_mt26_direction_deadline_and_exact_endpoints",
                "w113_qam_mt26_replays_shapes_only_with_fixed_viewport",
                "w113_qam_mt26_scope_retarget_and_no_wake_after_completion",
            ),
            ("aurora", "bigpicture::qa_cover::tests"): (
                "w113_hero_pass_keeps_only_emitted_layers_and_never_invents_cover_paints",
            ),
            ("aurora", "bigpicture::steam_ui::modals::zoo"): (
                "w113_d01_entrance_clock_has_exact_deadline_and_never_restarts_after_cover",
                "w114_d01_legacy_fallback_is_static_and_opt_in_waits_for_completed_entrance",
                "w114_d01_review_same_frame_gap_and_identity_changes_are_fail_closed",
            ),
            ("aurora", "bigpicture::steam_ui::modals::tests"): (
                "w114_d01_actual_review_blocks_until_a_completed_presentation_and_consumes_press",
                "w114_d01_cross_boundary_pointer_release_is_discarded_not_delayed",
                "w114_d01_reduced_motion_and_discarded_pass_still_require_review",
            ),
        }
        root = Path(__file__).resolve().parents[1]
        workflow = (root / ".github/workflows/linux-arm64.yml").read_text(encoding="utf-8")
        workflow = re.sub(r"\\\n[ \t]*", " ", workflow)
        client = re.search(r"(?m)^[ \t]+core_filters=\(([^)\n]+)\)[ \t]*$", workflow)
        desktop = re.search(r"(?m)^[ \t]+checked aurora -p aurora --bin aurora -- ([^\n]+)$", workflow)
        self.assertIsNotNone(client)
        self.assertIsNotNone(desktop)
        ui = re.search(r"(?m)^[ \t]+checked ui -p ui --lib -- ([^\n]+)$", workflow)
        self.assertIsNotNone(ui)
        self.assertIn("-p ui --lib --bin aurora --no-run", workflow)
        filters = {"client": client[1].split(), "depot": client[1].split(), "aurora": desktop[1].split(), "ui": ui[1].split()}
        for (suite, module), names in cases.items():
            for name in names:
                exact = f"{module}::{name}"
                with self.subTest(suite=suite, exact=exact):
                    self.assertEqual(gate.REQUIRED[suite].count(exact), 1)
                    self.assertTrue(any(selector in exact for selector in filters[suite]))
                    other = [n for n in gate.REQUIRED[suite] if n != exact]
                    # A similarly named or ignored test is not evidence.
                    self.assertIn(exact, self.check(suite, fixture(other + [exact + "_lookalike"]), 1))
                    self.assertIn(exact, self.check(suite, fixture(other, [exact]), 1))

    def test_controller_filter_gap(self):
        names = gate.REQUIRED["aurora"]
        missing = "builtin::settings_controller::explicit_controller_never_follows_a_reused_slot"
        self.assertIn(missing, self.check("aurora", fixture(set(names) - {missing}), 1))

    def test_failed_truncated_duplicate_and_zero(self):
        required = gate.REQUIRED["local"]
        good = fixture(required)
        wrong_count = good.replace(f"{len(required)} passed".encode(), f"{len(required)+1} passed".encode())
        self.assertNotEqual(good, wrong_count)
        for stream in (fixture([]), good + good, fixture(required * 2), good.split(b"test result")[0],
                       good.replace(b"... ok", b"... FAILED"), wrong_count,
                       good.replace(b"result: ok", b"result: FAILED"), good + b"private-marker\xff"):
            self.check("local", stream, 1)

    def test_isolated_requires_both_sides_and_rejects_device_claims(self):
        import json
        names = ["floating", "submit", "cancel", "stats", "leaderboard", "all", "drop",
                 "consume", "exchange", "properties"]
        good = dict(scope="isolated-native-loopback", schema="aurora.g11-g13.isolated.v1",
                    status="passed", reason="verified_fixture", device_acceptance=False,
                    live_steam_acceptance=False, physical_ime_verified=False,
                    rows={name: {"guest": True, "host": True} for name in names})
        encode = lambda r: json.dumps(r).encode()
        suite = "g11-g13-isolated"
        self.check(suite, encode(good), 0)
        for key in ["device_acceptance", "live_steam_acceptance", "physical_ime_verified"]:
            self.check(suite, encode(dict(good, **{key: True})), 1)
        for name in names:
            self.check(suite, encode(dict(good, rows={k:v for k,v in good["rows"].items() if k != name})), 1)
        for changed in [{"guest": False, "host": True}, {"guest": True, "host": 1}]:
            self.check(suite, encode(dict(good, rows=dict(good["rows"], submit=changed))), 1)
        for data in [b"", encode(good)+b"private-marker", (b" "*18000)+encode(good),
                     encode(good).replace(b'"status":', b'"status":"passed", "status":')]:
            self.check(suite, data, 1)

    def test_package_and_feature_are_not_interchangeable(self):
        self.check("local", fixture(gate.REQUIRED["depot"]), 1)
        self.check("steamclient", fixture(gate.REQUIRED["steamclient-standalone"]), 2)
        self.check("private-marker", b"", 2)


if __name__ == "__main__":
    unittest.main()
