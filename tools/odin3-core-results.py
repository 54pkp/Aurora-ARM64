"""Check one package/target's plain libtest stdout. Never echo the stream."""
import re
import sys

REQUIRED = {
    "steamclient-default": [
        "input::tests::maps_pad_to_actions",
        "input::native_right::mailbox::tests::latest_once_no_replay_or_post_stop",
        "input::native_right::mailbox::tests::delayed_reply_cannot_revive_seat",
        "input::native_right::mailbox::tests::sdk_does_not_wait_for_worker_io_and_eof_retires_sample",
        "input::native_right::wire::tests::synthetic_reader_end_to_end_release_focus_disconnect_and_replacement",
        "input::native_right::wire::tests::read_round_trip_identity_neutral_manual_and_loss",
    ],
    "store": [
        "events::news_locale_prefers_interface_then_english_and_handles_sparse_images"
    ],
    "local": [
        "manage::w112_zero_byte_digest_requires_exact_empty_content",
        "manage::w112_only_equivalent_zero_byte_overlaps_are_deduplicated",
        "manage::tests::w112_manifest_zero_byte_records_must_be_explicit_and_chunkless",
        "manage::tests::w112_verify_steam_zero_byte_manifest_and_reject_nonempty_or_bad_digest",
        "manage::tests::restore_rollback_leaves_replaced_public_names_untouched",
        "media_manager::tests::w115_media_payload_rejects_unassembled_segments_and_truncated_containers",
        "media_manager::tests::w116_media_payload_requires_indexed_or_fragment_samples_not_one_byte_mdat"
    ],
    "depot": [
        "install::owned_parts::tests::w115_exact_existing_resume_rehashes_and_commits",
        "install::owned_parts::tests::w115_missing_other_version_duplicate_and_lock_never_change_existing_bytes",
        "install::owned_parts::tests::w115_wrong_journal_or_path_index_size_and_bitmap_fail_closed",
        "install::owned_parts::tests::w115_stage_journal_part_links_tmp_extra_and_oversized_are_rejected",
        "install::owned_parts::tests::w115_preflight_race_and_cancel_keep_original_journal_and_parts",
        "manifest::tests::steampipe_empty_regular_files_require_an_explicit_size_before_projection",
        "manifest::audit::tests::steampipe_empty_digest_requires_exact_eof_and_a_valid_regular_chunkless_layout",
        "manifest::audit::tests::steampipe_zero_sentinel_is_never_a_nonempty_digest",
        "install::security_tests::steampipe_empty_files_install_and_skip_both_valid_digest_encodings",
        "install::owned_parts::tests::steampipe_zero_file_resumes_and_commits_then_verifies_as_intact",
        "install::owned_parts::tests::lost_media_and_changed_destination_fail_before_publication"
    ],
    "net": [
        "connection::tests::cm_stages_distinguish_a_stalled_dial_from_a_stalled_upgrade",
        "connection::tests::cm_stages_preserve_proxy_errors_and_leave_retry_to_the_caller",
    ],
    "ui": [
        "widgets::cover_frost_tests::w119_cover_retry_episode_is_scoped_to_context_and_actual_texture_uri",
        "widgets::cover_frost_tests::w119_cover_resident_hint_tracks_original_animation_uri",
        "widgets::cover_frost_tests::w114_paint_cover_state_pending_then_ready_and_missing_uses_one_poll_per_paint",
        "theme::tests::w114_osk_regular_family_is_independent_of_default_heavy_weight",
        "theme::tests::w114_osk_regular_family_preserves_custom_faces_and_balanced_fallback",
    ],
    "client": [
        "ipc::right_transport::tests::linux_native_right_unix_current_process_samples_and_timeout",
        "ipc::right_transport::tests::linux_native_right_unix_layout_change_retires_reader",
        "ipc::right_transport::tests::linux_native_right_unix_revoke_wakes_idle_reader",
        "ipc::right_transport::tests::linux_native_right_unix_sdk_worker_retires_after_revoke",
        "voice::local_monitor::tests::w52_local_mic_handoff_revokes_actor_and_needs_fresh_gesture_after_occupancy",
        "voice::tests::w52_local_monitor_deferred_ring_expires_and_never_replays_retired_invite",
        "voice::tests::w52_monitor_handoff_ring_engine_require_release_and_use_current_output_without_retargeting",
        "pads::odin_gyro::analog_consumer::native_sample_rejects_revoked_settings_before_ttl",
        "pads::odin_gyro::analog_consumer::tests::native_sample_to_real_wire_and_getter_contract_without_transport_io",
        "pads::odin_gyro::analog_consumer::tests::native_physical_or_remapped_pair_wins_through_release",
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
        "download::tests::w115_existing_stage_resume_only_for_cloud_without_transfer_or_play",
        "detail_social::tests::w118_detail_social_news_language_keeps_platform_scope_across_dispatch",
        "pics::tests::w115_21074_previous_two_public_three_inline_reconfirm_once",
        "pics::tests::w115_same_batch_and_legacy_cache_do_not_supply_second_witness",
        "pics::tests::w115_poisoned_or_missing_retry_cannot_be_laundered_by_clean_denials",
        "pics::tests::w115_contrary_duplicate_or_zero_token_does_not_emit_clean_wire_proof",
        "pics::tests::w115_explicit_credential_denial_rejects_zero_incomplete_or_conflicting_token_rows",
        "pics::tests::w115_reconfirmed_rows_still_share_no_wipe_bound_and_nonempty_gate",
        "pics::tests::w115_main_two_complete_stalled_windows_reset_on_progress",
        "launch::tests::w114_private_qa_external_gate_is_fail_closed",
        "launch::tests::w114_external_gate_does_not_restrict_ordinary_launch",
        "ingame::w114_qa_parent_wire_blocks_requests_and_all_stream_receipts_without_disabling_overlay",
        "ingame::w114_qa_parent_screenshot_permission_rejects_before_any_destination_or_writer",
        # W113/W114: exact successful rows, not just a nonempty filtered pass.
        "session::w113_handoff_replacement_rejects_older_cancel_but_allows_current_dialog_without_worker",
        "session::w113_isolated_launch_rejects_external_steam_without_changing_the_route",
        "session::w106_manual_download_catalog_tests::w113_queue_isolation_blocks_new_automatic_work_without_promoting_saved_rows",
        "session::w106_manual_download_catalog_tests::w113_manual_metadata_shape_rejects_bad_branch_and_base_depot",
        "session::w106_manual_download_catalog_tests::w113_manual_metadata_bad_some_retries_good_some_and_has_bounded_exhaustion",
        "session::w106_manual_download_catalog_tests::w113_manual_metadata_auth_wait_and_disconnect_are_not_exhaustion",
        "pics::tests::w113_unconfirmed_public_stub_survives_adaptive_empty_denial_and_no_wipe",
        "pics::tests::w113_public_stub_provenance_survives_refetch_migration_and_verified_revoke_only",
        "pics::tests::w113_protected_empty_denial_cannot_mask_no_host_backoff",
        "pics::tests::w113_no_host_backoff_uses_recent_windows_after_real_progress",
        "session::w114_private_qa_session_tests::w114_qa_ipc_scope_never_converts_wrong_app_missing_path_or_identity_failure_into_normal_root",
        "session::w114_private_qa_session_tests::w114_qa_ipc_requires_current_running_game_owner_and_launch_token",
        "session::w114_private_qa_session_tests::w114_qa_ipc_allows_read_and_existing_auth_only_and_explicitly_denies_risky_mutations",
        "installscript::tests::w114_private_qa_scope_and_declared_script_fail_closed_without_probing",
        "installscript::tests::w114_private_qa_script_discovery_scans_all_vdfs_without_side_effects",
        "installscript::tests::w114_private_qa_discovery_rejects_script_dirs_links_unknown_vdf_and_bounds",
        "installscript::tests::w114_private_qa_vdf_uncertainty_is_not_a_negative_proof",
        "launch::linux::private_shim_tests::empty_source_and_only_expected_regular_shim_files_are_required",
        "launch::linux::private_shim_tests::private_shim_never_accepts_a_shared_legacy_directory_or_extra_entry",
        "launch::odin_launch::tests::private_prefix_probe_never_falls_back_to_an_existing_library_prefix",
        "launch::odin_launch::tests::private_registry_hardlinks_are_refused",
        "launch::odin_launch::tests::private_helper_and_game_env_are_child_only_and_rechecked_after_wrap",
        "launch::odin_launch::tests::private_play_rejects_custom_options_and_unreviewed_inherited_overrides",
        "launch::odin_launch::tests::private_proton_pins_arm_mode_after_normal_inheritance_and_rechecks_wrappers",
        "launch::linux::private_child_tests::private_cache_must_be_explicit_after_wrapping",
        "launch::linux::private_child_tests::a_writable_real_cwd_or_missing_mount_is_not_read_only",
        "store::qa_transfers::tests::play_id_requires_a_canonical_nonzero_decimal_u32",
        "store::qa_transfers::tests::private_play_requires_an_exclusive_scope_and_keeps_both_queue_modes",
        "store::qa_transfers::tests::private_play_rejects_invalid_requests_and_stale_entries_before_creation",
        "store::qa_transfers::tests::private_play_revalidates_pins_and_never_disables_itself_on_error",
        "store::qa_transfers::tests::w115_cloud_private_play_uses_the_locked_cloud_download_queue",
        "store::qa_transfers::tests::w115_plain_cloud_and_transfers_keep_their_download_routes",
        "store::qa_transfers::tests::cloud_only_keeps_the_download_queue_and_rejects_even_empty_overrides",
        "store::qa_transfers::tests::cloud_only_rejects_wrong_seed_alias_and_permission_changes",
        "store::qa_transfers::tests::requires_matched_seed_empty_private_library_and_exclusive_queue",
        "store::qa_transfers::tests::queue_rejects_aliases_and_keeps_its_original_directory",
        "store::qa_transfers::tests::session_lock_excludes_both_modes_with_independent_seed_fds_and_releases_on_drop_or_error",
        "session::cart_scope::tests::disconnected_cart_is_redacted_and_old_edits_cannot_follow_the_user",
        "session::login_owner_must_match_and_old_denials_do_not_forget_new_sign_ins",
        "state::group_tests::achievement_snapshots_survive_read_errors_but_not_identity_changes",
        "session::inventory_scope::tests::inventory_write_ticket_only_once_even_after_an_uncertain_reply",
        "session::inventory_scope::tests::inventory_write_sale_cannot_survive_wallet_replacement",
        "session::login_events::tests::pending_saves_retire_even_when_the_same_account_signs_in_again",
        "session::workshop_commands_and_replies_are_bound_to_the_connection",
        "workshop::workshop_details_must_belong_to_the_requested_game",
        "launch::odin_native::tests::only_recognized_dynamic_arm_interpreter_is_probed",
        "launch::odin_wrapper::tests::p10_checked_composition_isolates_steam_shortcut_and_plain_child_commands",
        "launch::tests::vela_launch_imports_only_fixed_qadsh29_scalars_in_either_prefix_form",
        "launch::tests::vela_launch_rejects_ambiguous_and_out_of_domain_imports",
        "market::tests::n0708_synthetic_cookie_success_without_wallet_assignment_keeps_fees_unavailable",
        "market::tests::n0708_one_preview_keeps_first_rejection_and_next_explicit_quote_is_fresh",
        "market::tests::n0708_session_is_retried_before_quote_and_stale_result_cannot_clear_newer_web",
        "pics::tests::artwork_language_changes_reuse_catalog_without_cross_locale_cache_keys",
        "pics::tests::artwork_image2x_stays_with_its_locale_and_slot",
        "pics::tests::artwork_raster_variants_preserve_locale_slot_and_migrate_the_old_projection",
        "pics::tests::legacy_art_without_language_uses_the_default",
        "workshop::legacy_tests::l11_08_legacy_stream_cut_resumes_with_etag_range_and_publishes_atomically",
        "workshop::tests::l11_08_depot_interrupted_update_preserves_old_files_and_resumes_from_sirpart",
        "workshop::tests::l11_08_sync_isolates_item_and_cdn_failures_while_preserving_siblings_and_gaps",
    ],
    "aurora": [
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
        "bigpicture::qa_state::w114_downloads_observation_tests::w114_downloads_draw_pass_requires_the_original_retained_root",
        "bigpicture::qa_state::w114_downloads_observation_tests::w114_downloads_absence_is_not_empty_and_eight_fields_are_exact",
        "bigpicture::qa_state::w114_downloads_observation_tests::w114_downloads_retires_hidden_duplicate_transition_and_private_receipts",
        "bigpicture::qa_state::w114_downloads_observation_tests::w114_downloads_async_and_layer_cannot_republish_retired_report",
        "bigpicture::screens::re5_download_tests::w114_downloads_observation_refuses_options_and_action_transition_frames",
        "bigpicture::screens::re5_download_tests::w114_downloads_observation_distinguishes_empty_active_and_paused_hero",
        "bigpicture::screens::re5_download_tests::w114_downloads_observation_keeps_warning_policy_and_nonvisible_rows_independent",
        "bigpicture::screens::media::tests::w114_steam_album_navigates_all_rows_and_bounds_work_to_the_viewport",
        "overlay::w114_qa_sway_capture_flags_and_renderer_f12_mapping_are_blocked",
        "overlay::screenshot_receipts::tests::w114_qa_receipts_and_targets_refuse_before_lookup_dispatch_or_late_result",
        "qa_pass::tests::w114_root_swap_tracks_only_the_retained_egui_paint_and_never_reuses_it",
        "qa_pass::tests::w114_root_swap_rejects_nested_nonroot_discard_and_counter_mismatch",
        "qa_root_observer::tests::only_the_root_can_observe_and_registration_is_not_replaceable",
        "qa_root_observer::tests::observations_bracket_the_supplied_swap_and_preserve_its_error",
        "qa_root_observer::tests::sequences_are_increasing_and_exhaustion_never_reuses_an_id",
        "qa_present::tests::registration_needs_verified_isolation_literal_opt_in_and_retained_loop",
        "qa_present::tests::failed_or_missing_swap_never_proves_a_presentation",
        "qa_present::tests::missing_receipt_holds_its_slot_and_late_terminal_keeps_its_key",
        "qa_present::tests::saturated_sink_records_loss_instead_of_waiting",
        "qa_present::tests::w115_sample_requires_the_advertised_clock_and_same_manager_lifetime",
        "qa_present::tests::w115_presented_may_precede_swap_return_but_not_the_before_sample",
        "qa_present::tests::opted_in_guest_binds_only_presentation_even_with_repeated_output_globals",
        "bigpicture::steam_ui::detail::tests::w115_detail_reveal_tracks_four_pinned_tab_hits_and_body_clip_from_real_draw",
        "bigpicture::steam_ui::detail::tests::w115_detail_final_focus_edge_caps_at_body_not_outer_view",
        "bigpicture::screens::re5_download_tests::w116_downloads_transition_paints_neutral_and_preserves_exact_empty_golden",
        "bigpicture::screens::re5_download_tests::w116_downloads_transition_reacquires_hero_only_from_current_worker_and_real_receipt",
        "bigpicture::screens::re5_download_tests::w118_downloads_header_uses_locale_density_and_single_draw_state",
        "bigpicture::steam_ui::osk::tests::w118_osk_plain_regular_does_not_change_heavy_dual_legends_or_the_unlabeled_space",
        "bigpicture::steam_ui::home::tests::w119_home_hero_rapid_pending_selections_keep_the_original_resident_mesh",
        "bigpicture::steam_ui::home::hero_motion::tests::w119_home_hero_pending_reverse_does_not_rewrite_an_inflight_outgoing_pose",
        "odin_sway::ipc::tests::w119_re8_part_e_launch_receipt_requires_popup_acceptance_and_exact_readback",
        "bigpicture::level_hud::tests::w120_steam_volume_root_and_passive_frames_move_ink_not_the_surface",
        "bigpicture::level_hud::tests::w120_volume_popin_keeps_position_when_reversing_and_brightness_uses_legacy_clock",
        "bigpicture::osk::tests::w120_default_launcher_shine_begins_on_pointer_press_and_never_restarts_on_release",
        "bigpicture::osk::tests::w120_default_launcher_trackpad_shine_obeys_new_press_and_reduced_motion",
        "bigpicture::pin_modal::tests::w120_pin_unreviewed_pad_drops_entry_and_submission_but_keeps_erase_and_cancel",
        "bigpicture::quick_access::w120_mt39_qam_host_levels_do_not_share_focus_when_reusing_the_same_row",
        "bigpicture::quick_access::host_controls::w120_mt39_muted_host_readout_keeps_its_step_and_focus_on_the_live_painter",
        "bigpicture::steam_ui::game_menus::tests::w20_uninstall_review_records_only_explicit_focused_unlocked_confirm",
        "bigpicture::steam_ui::game_menus::tests::w120_uninstall_entrance_keeps_cancel_live_but_never_replays_early_submit",
        "bigpicture::quick_access::w120_qam_mt27_icon_focus_obeys_320ms_bezier_and_stops_waking",
        "bigpicture::quick_access::w120_qam_mt27_retargets_without_jump_and_disables_stale_motion",
        "bigpicture::settings::dropdowns::w120_mt39_settings_wide_focus_preserves_the_real_track_and_disabled_state",
        "bigpicture::steam_skin_overlay::tests::four_corner_stack_reserves_fixed_slots_and_never_moves_across_rows",
        "bigpicture::steam_skin_overlay::tests::four_corner_stack_stays_inside_and_reduced_motion_only_disables_travel",
        "bigpicture::steam_skin_overlay::tests::w120_game_toast_draws_css_entry_then_only_fades_and_sleeps_during_hold",
        "bigpicture::steam_ui::detail::tests::w120_detail_cloud_pulse_starts_at_the_visible_icon_and_resets_when_covered",
        "bigpicture::steam_ui::detail::tests::w120_detail_cloud_status_is_typed_and_never_infers_transfer_direction",
        "bigpicture::steam_ui::detail::tests::w120_detail_playbar_transition_reaches_210ms_and_snaps_when_motion_is_off",
        "bigpicture::steam_ui::detail_body_paint::detail_material_tests::w120_detail_playbar_material_has_glow_fallback_and_high_contrast_endpoints",
        "bigpicture::steam_ui::library::tests::w120_re9_library_live_tab_switches_and_shortcuts_survive_exit_and_enter",
        "bigpicture::steam_ui::library::tests::w120_re9_library_ready_glow_fades_actual_texture_then_idles_without_reusing_old_ink",
        "bigpicture::steam_ui::modals::tests::w120_d01_confirm_content_entrance_keeps_single_full_backdrop_and_review_gate",
        "bigpicture::steam_ui::modals::tests::w120_pin_entrance_moves_only_masked_content_and_requires_a_fresh_click",
        "bigpicture::steam_ui::primitives::tests::w120_dialog_button_press_is_40_ms_and_does_not_move_input_bounds",
        "bigpicture::steam_ui::primitives::tests::w120_slider_focus_pop_is_edge_triggered_and_preserves_travel",
        "bigpicture::steam_ui::primitives::tests::w120_toggle_rail_is_distinct_from_elastic_thumb_and_clipped_at_eased_edge",
        "bigpicture::steam_ui::qam::quick_settings::tests::w120_mt39_live_quick_settings_knobs_keep_independent_focus_and_step_geometry",
        "bigpicture::w120_top_level_mt01_hidden_enter_does_not_evict_visible_outgoing_on_retarget",
        "bigpicture::w120_top_level_mt01_repaint_deadline_is_shared_with_the_css_timeline",
        "shell::tests::w120_shell_only_steam_game_mode_moves_the_real_redacted_toast",
        "bigpicture::steam_skin_switch::tests::re8_g1_production_policy_rejects_explicit_legacy_skin_requests",
        "bigpicture::steam_skin_views::tests::w115_re8_downloads_graph_wrapper_owns_mask_and_svg_units",
        "bigpicture::steam_skin_views::tests::w115_re8_downloads_paused_hero_uses_same_button_with_play_vector",
        "bigpicture::steam_ui::home::tests::w115_home_glow_waits_for_authoritative_art_and_rejects_wrong_aspect",
        "bigpicture::steam_ui::home::tests::w115_home_window_blur_holds_live_hero_without_retarget_or_neighbor_prefetch",
        "bigpicture::steam_ui::home::tests::w115_home_live_hero_motion_reaches_production_painter_and_settles",
        "bigpicture::steam_ui::library::tests::w115_library_painter_preserves_cdn_then_generated_portrait_chain",
        "bigpicture::screens::media::tests::w115_media_cross_page_merge_is_contiguous_and_keeps_the_viewer_owner_bound",
        "bigpicture::screens::media::tests::w115_media_cloud_advances_through_filtered_empty_pages_and_stops_at_error_or_budget",
        "bigpicture::screens::media::tests::w115_media_primary_album_requires_payload_before_listing_or_decoding_a_clip",
        "bigpicture::screens::re5_download_tests::w115_downloads_top_handles_pending_worker_and_transition_without_false_idle",
        "bigpicture::screens::re5_download_tests::w115_downloads_remote_unknown_is_not_a_measured_empty_list",
        "bigpicture::qa_cover::pass_trace::live::actual_probe_keeps_anonymous_focus_even_when_legacy_id_is_private",
        "bigpicture::qa_cover::pass_trace::tests::only_explicit_session_root_and_current_window_can_emit_once",
        "bigpicture::qa_cover::pass_trace::tests::mixed_pass_or_other_route_is_not_a_cover_witness_and_overflow_is_explicit",
        "bigpicture::screens::library_search_entry::re5_search_geometry_tests::search_go_to_store_keeps_text_without_counting_a_missing_header",
        "bigpicture::screens::library_search_entry::re5_search_geometry_tests::search_qa_probe_detects_actual_clipped_text_even_during_loading",
        "bigpicture::steam_ui::osk::tests::w114_osk_idle_modifier_caption_matches_english_and_zh_pinyin_layouts",
        "bigpicture::steam_ui::osk::tests::w114_osk_heavy_theme_paints_only_idle_edits_with_true_regular_family",
        "bigpicture::steam_ui::osk::tests::w114_osk_idle_named_family_falls_back_in_bare_egui_context",
        "bigpicture::steam_ui::osk::tests::w114_osk_regular_family_retains_configured_custom_primary",
        # W113/W114: exact successful rows, not just a nonempty filtered pass.
        "startup_flag_tests::w113_isolated_launch_skips_primary_forwarding_and_pending_update",
        "startup_flag_tests::w114_qa_link_ingress_disables_forwarding_startup_uri_and_registration_gate",
        "app::qa_uri_ingress_tests::w114_qa_and_preview_do_not_start_instance_listener_or_queue_startup_links",
        "builtin::downloads::held_ui::w113_held_metadata_failure_retains_localized_reason_and_redacts_near_matches",
        "builtin::downloads::download_policy_tests::w113_manual_metadata_failure_is_exact_and_localized_in_all_languages",
        "bigpicture::screens::re5_download_tests::w113_queue_head_without_primary_inspects_even_while_another_game_downloads",
        "bigpicture::w113_top_level_mt01_pose_scope_and_terminal_repaint_gate",
        "bigpicture::quick_access::w113_qam_mt26_direction_deadline_and_exact_endpoints",
        "bigpicture::quick_access::w113_qam_mt26_replays_shapes_only_with_fixed_viewport",
        "bigpicture::quick_access::w113_qam_mt26_scope_retarget_and_no_wake_after_completion",
        "bigpicture::qa_cover::tests::w113_hero_pass_keeps_only_emitted_layers_and_never_invents_cover_paints",
        "bigpicture::steam_ui::modals::zoo::w113_d01_entrance_clock_has_exact_deadline_and_never_restarts_after_cover",
        "bigpicture::steam_ui::modals::zoo::w114_d01_legacy_fallback_is_static_and_opt_in_waits_for_completed_entrance",
        "bigpicture::steam_ui::modals::zoo::w114_d01_review_same_frame_gap_and_identity_changes_are_fail_closed",
        "bigpicture::steam_ui::modals::tests::w114_d01_actual_review_blocks_until_a_completed_presentation_and_consumes_press",
        "bigpicture::steam_ui::modals::tests::w114_d01_cross_boundary_pointer_release_is_discarded_not_delayed",
        "bigpicture::steam_ui::modals::tests::w114_d01_reduced_motion_and_discarded_pass_still_require_review",
        "odin_qa_persistence::normal_and_preview_paths_stay_independent_and_invalid_qa_never_falls_back",
        "odin_qa_persistence::requires_preseeded_private_copy_and_autosaves_follow_only_the_pinned_inode",
        "bigpicture::steam_ui::home::hero_motion::custom::tests::w112_hero_actual_apng_webp_frames_and_static_policy",
        "bigpicture::steam_ui::home::hero_motion::custom::tests::w112_hero_custom_resolves_the_exact_owner_and_app_only",
        "bigpicture::steam_ui::home::hero_motion::tests::w112_hero_stops_after_two_cycles_and_keeps_bottom_left_anchor",
        "bigpicture::steam_ui::home::tests::w112_hero_three_nodes_waits_then_crossfades_and_suppresses_hidden_preload",
        "bigpicture::steam_ui::modals::tests::w112_d01_confirm_and_pin_submit_one_real_blur_before_one_veil",
        "launch_popup::tests::re8_steam_failure_modal_uses_d01_backdrop_23262e_card_and_white_focus_button",
        "odin_sway::ipc::tests::w112_sw08_only_an_empty_focused_workspace_can_be_primed_and_ack_is_not_proof",
        "odin_sway::ipc::tests::w112_sw05_drop_gate_requires_real_previous_mode_exact_game_and_workspace",
        "odin_sway::ipc::tests::w112_sw05_observer_layout_only_after_drop_and_readback_no_duplicate",
        "odin_sway::ipc::tests::w112_sw05_rejected_or_bad_geometry_ack_is_not_verified_and_never_retried",
        "builtin::settings_controller::explicit_controller_never_follows_a_reused_slot",
        "builtin::settings_controller::layout_requests_and_editor_do_not_cross_login_boundaries",
        "builtin::settings_account::family_access_tests::family_switch_clears_confirmations_and_late_notices",
        "builtin::store::more::cart_review_tests::browser_review_is_explicit_current_cancelable_and_single_use",
        "bigpicture::odin::game_keyboard::tests::g11_name_and_chat_confirm_english_or_pinyin_once",
        "bigpicture::odin::tests::g11_game_back_cancels_exact_name_or_chat_request_before_frame",
        "bigpicture::handoff::tests::out_of_order_and_duplicate_releases_do_not_authorize_steam",
        "builtin::library::themed_library_tests::shortcut_prefix_choice_is_bound_to_the_selected_entry_and_session",
        "builtin::inventory::market::write_tests::exact_review_only_once",
        "offline_ui::pending_saves_survive_a_missing_catalog_without_exposing_other_logins",
        "bigpicture::quick_access::decky::grants::tests::default_local_policy_has_no_plugin_name_version_or_root_manifest",
        "bigpicture::quick_access::decky::loader::standard::tests::wave51_default_full_local_allow_dispatches_every_method_identity_and_root",
        "bigpicture::quick_access::decky::loader::standard::tests::wave51_default_full_local_allow_covers_legacy_cross_plugin_and_allowlisted_routes",
        "bigpicture::quick_access::decky::loader::standard::tests::wave51_strict_consent_keeps_legacy_access_and_rejects_default_allow_ticket",
        "bigpicture::quick_access::decky::host::runtime::tests::wave51_default_full_local_allow_gate_requires_bridge_owner_session_and_non_strict_consent",
        "bigpicture::quick_access::decky::tests::wave52_default_auto_disclosure_covers_vela_clash_and_tech_without_ask",
        "bigpicture::quick_access::decky::tests::wave52_default_unknown_npu_version_is_ready_but_strict_keeps_pin",
        "bigpicture::quick_access::decky::host::tests::wave52_collection_preview_does_not_revoke_document_token_bridge_eligibility",
        "bigpicture::quick_access::decky::host::runtime::tests::wave52_default_full_local_allow_with_preview_keeps_bridge_owner_session_gates",
        "bigpicture::quick_access::decky::loader::standard::tests::wave52_default_unknown_npu_version_is_allowed_but_strict_keeps_pin",
        "bigpicture::quick_access::decky::collection_preview::tests::p08_category_only_filter_preserves_members_selection_and_import_plan",
        "bigpicture::quick_access::decky::grants::tests::local_action_permit_is_single_use_context_bound_and_revocation_aware",
        "bigpicture::quick_access::decky::loader::standard::tests::local_action_permit_is_spent_once_and_duplicates_or_revocation_never_reach_the_loader",
        "bigpicture::qa_state::workshop_qa_tests::workshop_qa_respects_private_and_overlay_gates",
        "bigpicture::screens::workshop::tests::workshop_qa_focus_tracks_confirm_and_return",
        "bigpicture::system::armada_power::tests::parallel_armada_profile_requests_are_isolated",
        "bigpicture::quick_access::decky::grants::tests::wave50_lsfg_snapshot_identity_is_exact",
        "bigpicture::quick_access::decky::host::runtime::tests::wave50_lsfg_snapshot_is_current_game_only",
        "bigpicture::quick_access::decky::host::runtime::tests::wave50_lsfg_snapshot_policy_is_strict_and_context_bound",
        "bigpicture::quick_access::decky::host::runtime::tests::wave50_lsfg_snapshot_revalidates_after_await",
        "bigpicture::quick_access::decky::host::runtime::tests::wave50_lsfg_telemetry_is_field_whitelisted",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_review_cancel_preserves_disk_and_saved_grants",
        "bigpicture::quick_access::decky::management::tests::d0411_back_drops_queued_zip_review_before_return_to_catalog",
        "bigpicture::quick_access::decky::management::tests::d0411_back_retires_pending_preview_receiver_before_worker_returns",
        "bigpicture::quick_access::decky::management::tests::d0411_manual_rollback_keeps_health_unknown_across_catalog_refresh",
        "bigpicture::quick_access::decky::management::tests::d0411_manual_rollback_timeout_hides_stale_catalog_without_reversing_disk",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_ack_import_readback_keeps_backend_health_unknown_and_isolated",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_ack_only_restores_the_witnessed_disk_backup_without_replay",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_stale_generation_and_wrong_backup_do_not_restore_disk",
        "bigpicture::quick_access::decky::management::tests::d0411_isolated_stage_never_falls_back_when_configuration_is_missing",
        "bigpicture::quick_access::decky::local_bridge::manager::tests::wine_cellar_connection_review_never_forwards_a_valid_install_task",
        "bigpicture::screens::workshop::tests::workshop_detail_local_install_copy_follows_inventory_evidence_only",
        "bigpicture::quick_access::plan_a_pinned_qam_fades_keep_focused_edge_rows_readable",
        "bigpicture::steam_ui::home::tests::w52i_odin_home_zh_tab_ink_and_addons_share_stable_hits",
        "bigpicture::steam_ui::home::tests::w52i_odin_home_zh_overflow_keeps_elided_ink_out_of_dot_lane",
        "bigpicture::steam_skin_switch::tests::steam_fallback_controls_use_small_radius_without_changing_panel_or_aurora_radius",
        "bigpicture::steam_ui::osk::tests::touched_cap_uses_reference_tokens_without_recoloring_other_states_or_presets",
        "bigpicture::steam_ui::osk::tests::reference_shift_ink_distinguishes_one_shot_symbols_and_auxiliary_hints",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_disk_like_catalog_cannot_override_loader_disabled_setting",
        "bigpicture::screens::recent_home_history_requires_the_active_owner_and_respects_hidden_apps",
        "bigpicture::screens::social_presence_does_not_use_hidden_or_reconnecting_personas",
        "bigpicture::steam_ui::detail::tests::cached_detail_achievement_art_matches_game_lock_and_visibility",
        "bigpicture::steam_ui::detail::tests::cached_detail_avatar_replaces_only_its_own_valid_hash",
        "bigpicture::steam_ui::detail::tests::detail_category_badges_only_include_known_present_metadata",
        "bigpicture::steam_ui::library::gap15::tests::local_portrait_requires_portrait_art_for_the_same_app",
        "bigpicture::steam_ui::library::gap15::tests::portrait_prefers_owner_then_exact_and_localized_disk_cache",
        "bigpicture::steam_ui::library::gap15::tests::localized_header_cache_uses_exact_and_hashed_paths_before_english",
        "bigpicture::steam_ui::library::tests::library_portrait_never_uses_cached_or_remote_header",
        "image_cache::tests::localized_art_waits_for_preferred_then_falls_back_using_real_url_keys",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_back_after_disk_publish_retires_the_old_view",
        "image_cache::tests::localized_art_preserves_cache_only_and_rejects_unscoped_fallbacks",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_late_loader_readback_is_not_published_or_replayed",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_opt_in::turnip_opt_in_default_no_native_proof_and_wrong_sheet_do_not_admit_io",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_opt_in::turnip_opt_in_rejects_write_legacy_wrong_target_and_client_scope",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_opt_in::turnip_opt_in_rejects_missing_or_changed_verified_scope_at_all_phases",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_opt_in::turnip_opt_in_consumes_once_and_drops_timeout_cancellation_or_replaced_result",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_opt_in::turnip_opt_in_accepts_only_current_game_finite_existing_projection",
        "bigpicture::steam_ui::home::tests::tb0_home_portrait_painter_uses_current_owner_without_wide_fallback",
        "bigpicture::quick_access::tb2_qam_overlay_matches_golden_hierarchy_with_unchanged_notch_centers",
        "bigpicture::steam_ui::detail::tests::tb2_detail_tab_pill_matches_dom_metrics_without_shrinking_hit_height",
        "bigpicture::steam_ui::game_menus::tests::tb2_property_language_narrow_well_keeps_half_for_the_label",
        "bigpicture::settings::steam_theme_nav::settings_pages::tests::ui_w06_steam_routes_follow_captured_groups_without_pc_destinations",
        "bigpicture::settings::steam_theme_nav::settings_pages::tests::ui_w06_rail_geometry_keeps_group_gaps_and_reveals_scrolled_selection",
        "bigpicture::quick_access::tb2_qam_stock_switch_caption_preserves_focus_and_high_contrast",
        "bigpicture::quick_access::decky::host::runtime::tests::p02b05_qa_support_classes_never_coerce_or_unwrap_a_result",
        "bigpicture::quick_access::decky::host::runtime::tests::p02b05_qa_drops_foreign_stale_and_duplicate_receipts",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_ingress::tests::turnip_ingress_release_is_unchanged_even_for_exact_read",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_ingress::tests::turnip_ingress_reservation_never_normalizes_a_write_or_missing_metadata",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_ingress::tests::turnip_ingress_reservation_requires_live_owner_and_matching_running_and_viewed_game",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_opt_in::turnip_ingress_fixture_denies_unverified_or_declined_review_before_io",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_opt_in::turnip_ingress_fixture_uses_actual_fence_at_content_and_delivery",
        "bigpicture::quick_access::decky::host::runtime::turnip_read_opt_in::turnip_opt_in_rejects_clock_reversals_without_restoring_used_review",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_post_confirm_readback_requires_matching_local_catalog",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_manual_refresh_reconciles_disk_and_loader_without_replaying",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_confirm_stale_loader_source_never_publishes_or_reloads",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_confirm_disabled_loader_source_never_publishes_or_reloads",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_post_publish_source_change_prevents_reload_and_only_restores_disk",
        "bigpicture::quick_access::decky::loader::manage::tests::d0411_staged_upgrade_preflight_lifecycle_event_invalidates_before_reload",
        "bigpicture::quick_access::decky::loader::manage::tests::d0411_upgrade_disk_gate_rejects_lifecycle_event_on_dispatch_socket",
        "bigpicture::quick_access::decky::loader::manage::tests::d0411_upgrade_retired_view_after_disk_gate_does_not_dispatch",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_dispatch_socket_disk_witness_refuses_superseding_bytes_or_generation",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_owner_change_cancels_original_review_without_writes",
        "bigpicture::quick_access::decky::management::tests::d0411_zip_owner_change_after_publish_retires_old_reload",
        "bigpicture::steam_skin_settings::tests::launcher_settings_dividers_align_to_unzoomed_page_padding",
        "bigpicture::steam_ui::chrome::status_flow::tests::optional_cells_at_logical_dpi_fit_without_a_resolution_or_skin_cutoff",
        "bigpicture::steam_ui::chrome::footer_flow::tests::live_edges_follow_logical_room_and_actual_text_not_reference_offsets",
        "bigpicture::steam_ui::chrome::footer_flow::tests::every_localized_hint_keeps_its_own_target_on_overflow",
        "image_cache::tests::localized_art_portrait_candidates_skip_wrong_shape_before_pregenerated_fallback",
        "bigpicture::quick_access::decky::loader::standard::tests::p09b07_vela_install_prompt_multiplexes_confirm_and_cancel_without_deadlock",
        "bigpicture::quick_access::decky::loader::standard::tests::p09b07_install_prompt_rejects_expired_duplicate_wrong_session_and_npu",
        "bigpicture::quick_access::decky::loader::standard::tests::qa_agy007_default_mode_timeout_ceilings_and_concurrent_store_rpcs",
        "bigpicture::quick_access::decky::loader::standard::tests::qa_agy007_default_mode_single_rpc_timeout_keeps_session_alive_and_acks_late_reply",
        "bigpicture::quick_access::decky::host::runtime::tests::emulation_shortcut_guard_requires_exact_verified_original_document",
    ],
    "video": [
        "tests::empty_decode_cannot_loop_or_report_success",
        "live::tests::broadcast_eof_distinguishes_failure_replay_and_close"
    ],
    "plugins": [
        "tests::failed_initialization_discards_uncommitted_work"
    ],
    "steamclient-standalone": [
        "ipc::odin_guest_accepts_only_the_host_loopback_format"
    ]
}
ISOLATED_CHILD = "ipc::right_transport::tests::linux_native_right_isolated_guest"
ROW = re.compile(rb"test (\S+)(?: - should panic)? \.\.\. (ok|FAILED|ignored(?:, .*)?)")
END = re.compile(rb"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; \d+ measured; \d+ filtered out; finished in .+")


def check(suite, stream):
    missing = set(REQUIRED[suite])
    seen = set()
    state = "start"
    passed = ignored = total = 0
    for raw in stream:
        line = raw.rstrip(b"\r\n")
        if state == "invalid" or not line:
            continue  # Always drain the pipe, including failures.
        if state == "start" and re.fullmatch(rb"running \d{1,9} tests?", line):
            total = int(line.split()[1])
            state = "rows"
        elif state == "rows" and (row := ROW.fullmatch(line)):
            name = row[1].decode("ascii", "replace")
            if suite == "client" and name == ISOLATED_CHILD:
                state = "invalid"
                continue
            if name in REQUIRED[suite]:
                if name in seen:
                    state = "invalid"
                    continue
                seen.add(name)
            if row[2] == b"ok":
                passed += 1
                missing.discard(name)
            elif row[2].startswith(b"ignored"):
                ignored += 1
            else:
                state = "invalid"
        elif state == "rows" and (end := END.fullmatch(line)):
            valid = (passed + ignored == total and end[1] == str(passed).encode()
                     and end[2] == str(ignored).encode())
            state = "done" if valid else "invalid"
        else:
            state = "invalid"
    if state != "done":
        print(suite, "invalid or failed libtest run", file=sys.stderr)
        return 1
    for name in sorted(missing):
        print(suite, "required test did not pass:", name, file=sys.stderr)
    return int(bool(missing))


def check_isolated(stream):
    """Validate the isolated ABI report; never upgrade it to device/online proof."""
    import json
    names = {"floating", "submit", "cancel", "stats", "leaderboard",
             "all", "drop", "consume", "exchange", "properties"}
    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError("duplicate")
            result[key] = value
        return result
    try:
        data = stream.read(16385)
        oversized = len(data) > 16384
        while stream.read(65536):
            oversized = True
        if oversized:
            raise ValueError("oversized")
        r = json.loads(data, object_pairs_hook=unique)
        rows = r["rows"]
        ok = (r["schema"] == "aurora.g11-g13.isolated.v1"
              and r["scope"] == "isolated-native-loopback" and r["status"] == "passed"
              and r["reason"] == "verified_fixture" and r["device_acceptance"] is False
              and r["live_steam_acceptance"] is False and r["physical_ime_verified"] is False
              and type(rows) is dict and set(rows) == names
              and all(type(v) is dict and set(v) == {"guest", "host"}
                      and v["guest"] is True and v["host"] is True for v in rows.values()))
    except (ValueError, TypeError, KeyError, RecursionError):
        ok = False
    if not ok:
        print("isolated G11/G13 evidence incomplete or invalid", file=sys.stderr)
    return int(not ok)


def main(args, stream):
    if args == ["g11-g13-isolated"]:
        return check_isolated(stream)
    if len(args) != 1 or args[0] not in REQUIRED:
        print("Select one suite:", *REQUIRED, file=sys.stderr)
        return 2
    return check(args[0], stream)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:], sys.stdin.buffer))
