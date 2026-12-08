# Coverage of the retired Xcode Headless I1 experiment

The [September live report](xcode-headless-i1-live-2026-09-19.md) records the observed Apple behavior. The [original Cargo example](https://github.com/lueurxax/chainworks-forge/tree/2481e3e52dd536c4497fc0ba583c8df2b2688b1d/control-plane/crates/acp/examples/xcode_headless_i1) contained 37 tests. Each row below names the working test that exercises the corresponding behavior or explains which experiment-only feature was retired. The current [runtime contract](../reference/xcode-headless-runtime.md) governs admission, dispatch and recovery.

## CLI and project selection

| I1 test | Current coverage and disposition |
| --- | --- |
| `i1_cli_does_not_accept_arbitrary_tool_calls` | `script_drift_and_raw_tools_never_dispatch` and `gate_schema_is_closed_and_argument_identity_is_exact` cover the production allowlist. The prepare/run/inspect argument grammar retired with the executable. |
| `i1_approval_binds_bytes_source_fixtures_and_stable_host` | `explicit_grant_is_durable_exact_and_revocation_invalidates_its_digest`, `runtime_commit_rejects_foreign_invocation_root_and_run` and `cold_start_installation_drift_never_opens_on_another_service` cover live grant and host identity. Hashing harness source and generated seed bytes was specific to approving a manual experiment. |
| `i1_prepare_is_local_and_record_path_cannot_be_redirected` | Retired with the probe’s private attempt manifest. Runtime admission uses a project grant and journalled intent. |
| `review_first_prepare_creates_missing_evidence_hierarchy` | Retired with the prepare subcommand’s local evidence directory. |
| `i1_fixture_has_a_macos_target_and_protects_all_seed_files` | Retired with the synthetic Xcode target, scheme and build settings. Production opens an existing project. |
| `i1_fixture_pair_has_distinct_markers_and_cannot_overwrite` | `runtime_routes_interleaved_reads_to_both_projects_across_reconnect_without_reopening` verifies distinct contents at the same path. Exclusive seed creation and digesting belonged to the fixture generator. |
| `i1_shared_read_only_uses_worktree` | `pinned_root_detects_replacement_and_missing_worktree` and `session_new_uses_shared_worktree_and_rejects_missing_required_root` exercise dedicated and shared read-only worktrees. |
| `i1_legacy_root_and_missing_roots` | `legacy_root_requires_only_the_selected_directory` exercises missing roots and read/write fallback. The probe rejected unknown strategy names at parsing. Production trust isolates them in `worktree_equivalence_does_not_cover_other_strategies_or_repository_roots`. |
| `i1_exact_immediate_project_and_ambiguity` | `immediate_discovery_requires_one_bundle_and_never_descends` and `malformed_missing_pid_and_escape_selectors_are_rejected` exercise zero/one/many immediate packages, explicit selection and escapes. |
| `i1_selection_rejects_linked_package_and_parent` | `symlinked_package_parent_or_metadata_cannot_escape_root` exercises discovery with a sole symlink, explicit selection, linked ancestors and linked metadata. |

## Host inspection and Apple tool contracts

| I1 test | Current coverage and disposition |
| --- | --- |
| `i1_status_uses_observed_nested_permission_flags` | `observed_status_uses_nested_flags_and_paths_not_workspace_ids` and `status_unknown_unsafe_stopped_and_duplicate_paths_fail_closed` cover the allowed combination and each denied flag. |
| `i1_status_rejects_missing_or_malformed_flags_without_flat_fallback` | `status_unknown_unsafe_stopped_and_duplicate_paths_fail_closed` also exercises absent, partial, mistyped and legacy flat permissions. |
| `i1_host_rejects_unavailable_or_changed_facts` | `observed_bundle_version_is_not_mcp_server_version`, `same_pid_with_reused_start_or_new_boot_is_not_same_generation` and the status test cover build, service, permissions and PID reuse. Closing the GUI IDE was a precondition of the experiment. |
| `i1_service_requires_independent_exact_identity` | `service_requires_exact_uid_install_and_unambiguous_native_identity` covers executable, UID, bundle, developer directory, process start and uniqueness. |
| `review_rejected_result_retains_bounded_shape_and_hash_only` | `envelopes_reject_malformed_errors_unsupported_content_and_disagreeing_text` checks the public error for a private payload. `preparation_failures_preserve_phase_without_raw_error_and_keep_unknown_holds` bounds diagnostics. The experiment’s rejected-payload hash retired with its evidence format. |
| `i1_optional_path_does_not_fabricate_mapping` | `open_requires_explicit_mapping_and_discards_validated_optional_metadata` and `incorrect_open_mapping_cannot_create_a_binding_or_clear_hold` require an explicit matching workspace path. |
| `i1_result_encodings_and_contradictions` | `envelopes_reject_malformed_errors_unsupported_content_and_disagreeing_text` checks structured results, contradictory text and malformed envelopes. The current contract requires structured content. |
| `i1_read_metadata_and_marker_are_exact` | `read_normalizes_closed_result_and_validates_cross_field_limits` rejects invalid counters, paths and sizes. The interleaved runtime reads distinguish two project-specific markers. The exact sentinel file layout belonged to the experiment. |
| `i1_schema_version_and_exact_arguments` | `initialization_requires_installed_protocol_server_and_tools_capability`, `admission_pins_both_schemas_rejects_duplicates_and_ignores_unadmitted_tools` and `read_arguments_inject_alias_and_never_forward_it_to_apple` cover the pinned contract and arguments. Domain reads the original `apple-contract.json` capture. |

## Controller and durable evidence

| I1 test | Current coverage and disposition |
| --- | --- |
| `review_real_storage_sync_faults_preserve_intent_and_stop_bytes` | `journal_failure_before_fence_sends_no_open`, `lost_dispatch_ack_revokes_preexisting_bindings_without_sending_open` and `outcome_commit_failure_never_returns_binding_or_replays_open` exercise the SQLite equivalents of the probe’s file-sync failures. |
| `i1_two_opens_and_explicit_reads_survive_reconnect_without_reopen` | `runtime_routes_interleaved_reads_to_both_projects_across_reconnect_without_reopening` checks two opens, two distinct bindings and A/B/A reads across connections. |
| `i1_failures_stop_dispatch_and_preserve_uncertainty` | `warm_preparation_failures_have_no_effect_attempt_and_do_not_dispatch`, `lost_open_response_preserves_hold_and_blocks_same_and_new_keys` and `changed_filesystem_identity_prevents_read_and_malformed_read_revokes_binding` cover failures before and after dispatch. |
| `i1_no_default_supported_verdict` | The I1 verdict retired. The release evaluator checks missing evidence and unresolved intents in `incomplete_checks_hold_and_cannot_be_promoted_by_manual_pass` and `dev_launch_denied_unknown_consent_and_unresolved_journal_count_hold`. |
| `i1_missing_mapping_and_public_redaction` | `incorrect_open_mapping_cannot_create_a_binding_or_clear_hold` and `raw_paths_tokens_payloads_and_escaping_evidence_paths_are_rejected_without_echo` cover failure to bind and private data in public output. The historical Partial verdict remains archived. |
| `review_mapping_deviation_is_durable_without_foreign_paths` | `incorrect_open_mapping_cannot_create_a_binding_or_clear_hold` checks the persisted unknown attempt, the redacted diagnostic, one dispatch and the surviving hold. The probe’s deviation JSON retired. |
| `i1_cancelled_open_leaves_durable_uncertainty_without_replay` | `cancelled_waiter_does_not_cancel_outcome_persistence` and `timeout_after_dispatch_is_unknown_and_shutdown_drains_the_driver` cover cancellation, late success, lost response and replay by a new controller. |
| `i1_generation_change_before_each_dispatch_never_reopens` | `generation_drift_before_or_after_open_and_read_stops_dispatch` injects a generation change before the fence and on both sides of open and read, then checks dispatch counts and holds. |
| `i1_intent_cannot_be_reissued_or_resumed` | `prepare_duplicate_preserves_original_invocation_and_nonce`, `concurrent_same_nonce_dispatch_returns_exactly_one_dispatch` and `startup_xcode_recovery_batches_101_attempts_and_preserves_holds` check journal identity, concurrent dispatch and crash recovery. |
| `i1_terminal_evidence_is_exclusive_and_private` | `complete_duplicate_cannot_resettle_or_authorize_resend` and `bootstrap_persists_restrictive_authority_and_pins_database_identity` check terminal state and private authority files. Probe-specific intent files retired. |

## Subprocess transport

| I1 test | Current coverage and disposition |
| --- | --- |
| `i1_private_transcript_keeps_complete_requests_and_tool_error_responses` | `two_pinned_pipes_handshake_and_read_both_workspaces_without_reopening` checks request bodies. `backend_errors_are_static_and_never_include_raw_payloads` and the domain envelope tests cover rejected responses. The private byte-for-byte transcript and its files belonged to the experiment. |
| `review_lost_malformed_and_cancelled_owned_processes_keep_uncertainty` | `owned_pipe_rejects_flood_oversize_malformed_or_eof_and_reaps`, `cancellation_mid_response_poisoned_stream_never_sends_another_call` and `lost_open_response_preserves_hold_and_blocks_same_and_new_keys` exercise child cleanup, stopped peers and the durable hold. |
| `review_partial_pipe_write_retains_intent_and_reaps_child` | `broken_pipe_after_request_prefix_is_never_retried_and_child_is_reaped` inspects the prefix of a real interrupted write and checks cleanup. The lost-response test checks the journal fence. |
| `review_pending_invalidation_prevents_write_and_survives_final_response` | `invalidation_already_queued_prevents_open_or_rejects_final_read_result` puts a schema change in the pipe before an open or directly after the final response. `incomplete_notification_after_result_uses_original_deadline` bounds a partial notification. `exhausted_queued_notification_budget_sends_zero_request_bytes` checks the limit before dispatch. |
| `i1_transport_rejects_oversized_line` | `framing_bounds_unterminated_lines_and_rejects_eof` and `owned_pipe_rejects_flood_oversize_malformed_or_eof_and_reaps` cover in-memory and subprocess frames. |
| `i1_transport_rejects_bad_envelopes` | `response_requires_unique_keys_exact_id_and_exclusive_result` tests version, envelope, conflicting fields and ID matching. |
| `i1_owned_fake_process_bounds_and_reaping` | `owned_pipe_rejects_flood_oversize_malformed_or_eof_and_reaps` checks real children. The pinned-pipe test checks the bridge environment. The probe’s exit-status report retired. |
| `i1_two_real_pipes_discover_and_read_without_reopen` | `two_pinned_pipes_handshake_and_read_both_workspaces_without_reopening` performs two handshakes, two opens and six reads over real pipes using the Apple contract. |
