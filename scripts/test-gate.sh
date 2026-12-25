#!/usr/bin/env bash
set -euo pipefail

# Route before cache/bootstrap work. Authentication and authority live on the socket server.
if [[ -n "${CHAINWORKS_XCODE_SHIM_SOCKET:-}" || -n "${CHAINWORKS_XCODE_SHIM_TOKEN_ID:-}" || -n "${CHAINWORKS_XCODE_SHIM_TOKEN:-}" ]]; then
  if [[ -z "${CHAINWORKS_XCODE_SHIM_SOCKET:-}" || -z "${CHAINWORKS_XCODE_SHIM_TOKEN_ID:-}" || -z "${CHAINWORKS_XCODE_SHIM_TOKEN:-}" || "${CHAINWORKS_XCODE_SHIM_DIR:-}" != /* || ! -x "${CHAINWORKS_XCODE_SHIM_DIR:-}/chainworks-test-gate" ]]; then
    printf '%s\n' 'xcode_gate_shim_credentials_or_executable_missing' >&2
    exit 126
  fi
  exec "$CHAINWORKS_XCODE_SHIM_DIR/chainworks-test-gate" "$@"
fi

if [[ "${1:-}" == coverage ]]; then
  shift
  exec "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/scripts/with-build-scratch" coverage "$@"
fi

DEFAULT_ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -n "${CHAINWORKS_TEST_GATE_ROOT_DIR:-}" ]]; then
  ROOT_DIR="$(cd "$CHAINWORKS_TEST_GATE_ROOT_DIR" && pwd)"
else
  ROOT_DIR="$DEFAULT_ROOT_DIR"
fi
# The daemon owns this exact entry process. Keep that PID in the scratch
# supervisor so cancellation reaches the entire registered session even
# while Bash is waiting for a foreground stage.
if [[ "${1:-}" == review-storage && -n "${CHAINWORKS_REVIEW_STORAGE_CONTAINER_OWNER:-}" ]]; then
  if [[ -z "${CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES:-}" ]]; then
    echo "Missing review storage attestation owner" >&2
    exit 1
  fi
  if [[ "${CHAINWORKS_GATE_ACTIVE:-0}" != 1 ]]; then
    exec "$DEFAULT_ROOT_DIR/scripts/with-build-scratch" gate -- "$DEFAULT_ROOT_DIR/scripts/test-gate.sh" "$@"
  fi
fi
export CHAINWORKS_P041_HELPERS="$ROOT_DIR/scripts/parity"
export P041_GATE_OWNER_PID="$$"
if [[ -f "$ROOT_DIR/scripts/cargo-cache-env.sh" ]]; then
  CHAINWORKS_CARGO_CACHE_REPO_ROOT="$ROOT_DIR"
  CHAINWORKS_CARGO_WRAPPER=0
  # shellcheck source=scripts/cargo-cache-env.sh
  source "$ROOT_DIR/scripts/cargo-cache-env.sh"
fi
if [[ "${CHAINWORKS_GATE_ACTIVE:-0}" != 1 && -x "$ROOT_DIR/scripts/maybe-clean-build-caches.sh" ]]; then
  "$ROOT_DIR/scripts/maybe-clean-build-caches.sh"
fi

chainworks_test_gate_cargo_target_dir() {
  if declare -F chainworks_gate_cargo_target_dir >/dev/null 2>&1; then
    chainworks_gate_cargo_target_dir "$1"
    return 0
  fi

  local requested="${1:-}"
  if [[ -z "$requested" ]]; then
    requested="${HOME:-$ROOT_DIR}/Library/Caches/Chainworks Forge/cargo-target"
  fi
  case "$requested" in
    target|target/*|control-plane/target|control-plane/target/*|*/control-plane/target|*/control-plane/target/*)
      local suffix="${requested#*/control-plane/target/}"
      if [[ "$suffix" == "$requested" ]]; then
        suffix="${requested#target/}"
      fi
      if [[ -z "$suffix" || "$suffix" == "$requested" || "$suffix" == "." ]]; then
        suffix="default"
      fi
      local safe_suffix
      safe_suffix="$(printf '%s' "$suffix" | sed -E 's#[/[:space:]]+#-#g; s#[^A-Za-z0-9._-]#_#g; s#^[-.]+##; s#[-.]+$##')"
      printf '%s/%s\n' "${CHAINWORKS_GATE_CARGO_TARGET_ROOT:-${HOME:-$ROOT_DIR}/Library/Caches/Chainworks Forge/cargo-target/gates}" "${safe_suffix:-default}"
      ;;
    *)
      printf '%s\n' "$requested"
      ;;
  esac
}

cargo() {
  if [[ "${CHAINWORKS_TEST_GATE_REMAP_CARGO_TARGET_DIR:-1}" =~ ^(1|true|TRUE|yes|YES)$ && -n "${CARGO_TARGET_DIR:-}" ]]; then
    local remapped_target
    remapped_target="$(chainworks_test_gate_cargo_target_dir "$CARGO_TARGET_DIR")"
    if [[ "$remapped_target" != "$CARGO_TARGET_DIR" ]]; then
      mkdir -p "$remapped_target"
      CARGO_TARGET_DIR="$remapped_target" command cargo "$@"
      return $?
    fi
  fi
  command cargo "$@"
}

materialize_historical_migrations() {
  (
    cd "$ROOT_DIR/control-plane"
    cargo run --quiet --locked -p db --bin materialize-migrations
  )
}

PROJECT_PATH="$ROOT_DIR/Chainworks Forge.xcodeproj"
SCHEME_NAME="Chainworks Forge"

engine_integration_source_paths() {
  local entrypoint="$ROOT_DIR/control-plane/crates/engine/tests/integration.rs"
  local included
  printf '%s\n' "$entrypoint"
  # Inspect only feature files included by the integration target.
  while IFS= read -r included; do
    printf '%s/%s\n' "${entrypoint%/*}" "$included"
  done < <(sed -nE 's@^include!\("(integration/[[:alnum:]_]+\.rs)"\);$@\1@p' "$entrypoint")
}

engine_integration_source_has() {
  local needle="$1"
  local source
  while IFS= read -r source; do
    if grep -q -- "$needle" "$source"; then
      return 0
    fi
  done < <(engine_integration_source_paths)
  return 1
}

HOST_ARCH="$(uname -m)"
case "$HOST_ARCH" in
  arm64|x86_64)
    DESTINATION="platform=macOS,arch=$HOST_ARCH"
    ;;
  *)
    DESTINATION="platform=macOS"
    ;;
esac
TMP_BASE="${CHAINWORKS_GATE_REPORT_DIR:-${TMPDIR:-/tmp}/chainworks-test-gates}"
GATE_SCRATCH="${CHAINWORKS_GATE_SCRATCH:-$TMP_BASE}"
TEST_PLANS_DIR="$ROOT_DIR/TestPlans"
UNSIGNED_BUILD_ARGS=(
  CODE_SIGNING_ALLOWED=NO
  CODE_SIGNING_REQUIRED=NO
  CODE_SIGN_IDENTITY=
  ENABLE_DEBUG_DYLIB=NO
)

P077_ROLLOUT_EVIDENCE_PATH="docs/reference/p077-rollout-dependency-evidence.md"
P077_UI_EVIDENCE_PATH="docs/reference/p077-closeout-readiness-ui-evidence.md"

FAST_TESTS=(
  "Chainworks ForgeTests/Proposal081ApprovalActionAttemptStoreTests"
  "Chainworks ForgeTests/ArtifactPathClipboardTests"
  "Chainworks ForgeTests/CodexModelVariantTruthTests"
  "Chainworks ForgeTests/ForgeGlassTests"
  "Chainworks ForgeTests/P089TempArtifactInventoryTests"
  "Chainworks ForgeTests/ProcessSupportTests"
  "Chainworks ForgeTests/ProjectRootPolicyTests"
  "Chainworks ForgeTests/Proposal031ThinGraphQLReadBoundaryTests"
  "Chainworks ForgeTests/Proposal046Tests"
  "Chainworks ForgeTests/Proposal058Tests"
  "Chainworks ForgeTests/Proposal079ContractRepairReadbackTests"
  "Chainworks ForgeTests/P111ProviderSettingsMigrationTests"
  "Chainworks ForgeTests/P111AntigravityProviderSetupTests"
  "Chainworks ForgeTests/Proposal086ContinuationReadbackTests"
  "Chainworks ForgeTests/Proposal103LiveAgentTimelineTests"
  "Chainworks ForgeTests/RuntimeTimelineSubscriptionRecoveryTests"
  "Chainworks ForgeTests/StewardConfigDefaultsTests"
)

UI_SMOKE_TESTS=(
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testApprovalInboxReachable"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testApprovalGateViewSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testCompletedRunExportHubSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testStartRunSheetUI"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testLiveRuntimeUnavailableShowsRecoveryGuidance"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testRunProgressViewSurface"
)

P077_UI_TESTS=(
  "Chainworks ForgeTests/Proposal031ThinGraphQLReadBoundaryTests"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal077CloseoutReadinessRuntimeAccessibilityProof"
)

PROPOSAL_006_TESTS=(
  "Chainworks ForgeTests/ProviderPlatformTests"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProviderSettingsWizardFlowSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProviderSettingsExportSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testPilotReadinessRefreshSurface"
)

PROPOSAL_012_TESTS=(
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testRuntimeAssistantSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testWorkflowMapSurfaceShowsAfterRunStart"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testReleaseGateSurfaceShowsDecisionContextActions"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal012AppendixAMinWindowOwnersAt1024x768"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal012AdopterSliceAccessibilityProof"
)

PROPOSAL_013_TESTS=(
  "Chainworks ForgeTests/Proposal013Tests"
  "Chainworks ForgeTests/RuntimeSessionBridgeTests"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal013AppProofSurface"
)

PROPOSAL_014_TESTS=(
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal014ShellBrandHeaderVisible"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal014ForegroundBannerVisible"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testApprovalGateViewSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testRunProgressViewSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testLiveRuntimeUnavailableShowsRecoveryGuidance"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProviderSettingsWizardFlowSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProviderSettingsExportSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testPilotReadinessRefreshSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testRuntimeAssistantSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testWorkflowMapSurfaceShowsAfterRunStart"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testReleaseGateSurfaceShowsDecisionContextActions"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal012AppendixAMinWindowOwnersAt1024x768"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal012AdopterSliceAccessibilityProof"
)

PROPOSAL_015_NON_UI_TESTS=(
  "Chainworks ForgeTests/Proposal015Tests"
  "Chainworks ForgeTests/RuntimeSessionBridgeTests"
)

PROPOSAL_017_SWIFT_TESTS=(
  "Chainworks ForgeTests/Proposal017Tests"
)

PROPOSAL_018_TESTS=(
  "Chainworks ForgeTests/AgentSessionTests"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests"
)

PROPOSAL_019_TESTS=(
  "Chainworks ForgeTests/Proposal019Tests"
  "Chainworks ForgeTests/RuntimeSessionBridgeTests"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests"
  "Chainworks ForgeTests/OrchestratorTests"
)

PROPOSAL_022_TESTS=(
  "Chainworks ForgeTests/Proposal022Tests"
  "Chainworks ForgeTests/Proposal022ScaffoldingTests"
)

PROPOSAL_024_TESTS=(
  "Chainworks ForgeTests/Proposal024RunSurfaceTests"
  "Chainworks ForgeTests/RunArtifactHierarchyBuilderTests"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal012AppendixAMinWindowOwnersAt1024x768"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testCompletedRunExportHubSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testRunProgressViewSurface"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal024FocusedTimelineInspectorSurface"
)

PROPOSAL_025_TESTS=(
  "Chainworks ForgeTests/Proposal025Tests"
  "Chainworks ForgeTests/RuntimeSessionBridgeTests"
  "Chainworks ForgeTests/Chainworks_ForgeTests"
)

PROPOSAL_026_TESTS=(
  "Chainworks ForgeTests/Proposal026Tests"
  "Chainworks ForgeTests/RuntimeSessionBridgeTests"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests"
  "Chainworks ForgeTests/ProviderPlatformTests"
)

PROPOSAL_027_TESTS=(
  "Chainworks ForgeTests/Proposal027Tests"
)

PROPOSAL_029_TESTS=(
  "Chainworks ForgeTests/Proposal029Tests"
  "Chainworks ForgeTests/Proposal026Tests"
  "Chainworks ForgeTests/ProviderPlatformTests"
)

PROPOSAL_032_TESTS=(
  "Chainworks ForgeTests/Proposal032Tests"
  "Chainworks ForgeTests/ResumeManagerTests"
  "Chainworks ForgeTests/RecoveryCoordinatorTests"
  "Chainworks ForgeTests/WorkflowMapProjectionTests"
)

PROPOSAL_033_TESTS=(
  "Chainworks ForgeTests/Proposal033Tests"
  "Chainworks ForgeTests/RuntimeSessionBridgeTests"
  "Chainworks ForgeTests/LiveACPConnectionProofTests"
  "Chainworks ForgeTests/MVPGoldenRunTests"
  "Chainworks ForgeTests/ProviderPlatformTests"
)

PROPOSAL_036_TESTS=(
  "Chainworks ForgeTests/Proposal036UXConsolidationTests"
  "Chainworks ForgeTests/Proposal031ThinGraphQLReadBoundaryTests"
  "Chainworks ForgeTests/RunTimelineInspectorViewTests"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal036NavigationShellParity"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal036DefinitionsSegmentedWrapper"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal036RunsApprovalTimelineAndSettingsReadinessFlow"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal036IdeasDeepLinkToRunsFlow"
)

PROPOSAL_093_TESTS=(
  "Chainworks ForgeTests/RuntimeTimelineSubscriptionRecoveryTests"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testRuntimeTimelineAppendsChunksIntoOneLiveResponse()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testRuntimeTimelineBufferKeepsStableResponseIdentityWhileAppendingChunks()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testRuntimeTimelineCollapsesChunksOnlyAfterResponseEndsIntoSummaryCard()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testRuntimeTimelineTruncatedRawDetailDoesNotClaimFullAvailability()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testTimelineRowsUseP093ExpandableCardContract()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093RuntimeReadbackRequestsOwnedTimelineFields()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093RuntimeTimelineMissingRawDetailBytesStaysNil()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093SwiftResolvesRawDetailOnlyThroughDaemonResolver()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093TimelineUsesNewestFirstOrderAndAgentSelector()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093FormatterEnforcesBudgetsAndLRUCache()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093FormatterBudgetFallsBackWithInjectedClock()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093FormatterHandlesFencedBlocksAndJSON()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093CollapsedStreamingResponseUsesMetadataOnlyBody()"
  "Chainworks ForgeTests/Proposal036UXConsolidationTests/testP093RawDetailHandleIsNotResolvedThroughSwiftFilesystem()"
  "Chainworks ForgeTests/Proposal031ThinGraphQLReadBoundaryTests"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal093TimelineCardExpansionRemoteProof"
)

PROPOSAL_103_TESTS=(
  "Chainworks ForgeTests/Proposal103LiveAgentTimelineTests"
  "Chainworks ForgeTests/RuntimeTimelineSubscriptionRecoveryTests"
  "Chainworks ForgeTests/Proposal031ThinGraphQLReadBoundaryTests"
  "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal103TimelineStageLanesRemoteProof"
)

PROPOSAL_086_SWIFT_TESTS=(
  "Chainworks ForgeTests/Proposal086ContinuationReadbackTests"
)

PROPOSAL_079_SWIFT_TESTS=(
  "Chainworks ForgeTests/Proposal079ContractRepairReadbackTests"
)

PROPOSAL_046_SWIFT_TESTS=(
  "Chainworks ForgeTests/Proposal046Tests"
)

PROPOSAL_037_TESTS=(
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorFailClosesACPProposalReviewReadLoopStallsBeforeWatchdogAndEmitsDurableFailureEvidence()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/acpProposalReviewerReadLoopStallFailsEarlyWithDurableFailureEvidence()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorSurfacesWatchdogFirstProgressHangsWithoutPerformingRetryLineageItself()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorFailsClosedWhenMutatingToolSuccessProducesNoFilesystemSideEffect()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorRetriesCodexACPAfterRunawayGuardrailTrips()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorRetriesCodexACPAfterOversizedRawToolPayloadGuardrailTrips()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorRetriesCodexACPAfterRuntimeHomeGrowthGuardrailTrips()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorRetriesCodexACPAfterSessionHistoryTokenBudgetTrips()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorPreservesCodexACPSessionReuseScopeInsteadOfForcingNone()"
  "Chainworks ForgeTests/RuntimeAgentExecutorTests/executorRetriesSilentCodexEOFBeforeFinalResultWithAFreshSession()"
  "Chainworks ForgeTests/OrchestratorTests/sequentialWatchdogFailuresCreateDurableSameStageRetryLineageBeforeSucceeding()"
  "Chainworks ForgeTests/OrchestratorTests/downstreamStageMaterializationIsDurablyVisibleBeforeFirstAgentResult()"
  "Chainworks ForgeTests/OrchestratorTests/sequentialAgentExecutionIsDurablyVisibleBeforeFirstAgentResult()"
  "Chainworks ForgeTests/OrchestratorTests/parallelAgentExecutionsAreDurablyVisibleBeforeFirstAgentResult()"
  "Chainworks ForgeTests/OrchestratorTests/orchestratorCreatesTheCursorScheduledStageIterationInsteadOfReusingAStaleRunningStage()"
  "Chainworks ForgeTests/OrchestratorTests/implementationPartialArtifactSetRecoversFailedCodeWriterIntoContinuePath()"
  "Chainworks ForgeTests/ResumeManagerTests/executionServiceDoesNotReconcileImmediatelyAfterAllFanoutReviewersSettle()"
  "Chainworks ForgeTests/ResumeManagerTests/executionServiceReconcilesExpiredPostFanoutSettlement()"
  "Chainworks ForgeTests/ResumeManagerTests/executionServiceDoesNotReconcileFreshStartedDownstreamStageBeforeFirstAgentWork()"
  "Chainworks ForgeTests/ResumeManagerTests/executionServiceReconcilesTrulyStaleStartedDownstreamStageAfterExtendedGrace()"
  "Chainworks ForgeTests/ResumeManagerTests/executionServiceDoesNotReconcileNewlyStartedStageFromPreviousSessionClose()"
  "Chainworks ForgeTests/ResumeManagerTests/executionServiceDoesNotReconcileWhileParallelStageAgentsAreStillRunning()"
  "Chainworks ForgeTests/ResumeManagerTests/executionServiceReconcilesTrulyStaleRunningAgentStageAfterExtendedGrace()"
  "Chainworks ForgeTests/RecoveryCoordinatorTests"
  "Chainworks ForgeTests/Proposal013Tests"
  "Chainworks ForgeTests/Proposal019Tests"
  "Chainworks ForgeTests/LiveProposalWorkflowTests"
  "Chainworks ForgeTests/WorkflowMapProjectionTests"
  "Chainworks ForgeTests/RunTimelineInspectorViewTests"
)

PROPOSAL_084_SWIFT_TESTS=(
  "Chainworks ForgeTests/Proposal084Tests"
)

PROPOSAL_085_SWIFT_TESTS=(
  "Chainworks ForgeTests/Proposal085Tests"
)

PROPOSAL_081_SWIFT_TESTS=(
  "Chainworks ForgeTests/Proposal081ApprovalActionAttemptStoreTests"
  "Chainworks ForgeTests/Proposal081GraphQLRedactionTests"
)

# P080 Rust unit tests (db + mcp-server + graphql-server)
PROPOSAL_080_RUST_TESTS=(
  "db p080_seed_rollout_control_inserts_all_classes"
  "db p080_seed_rollout_control_is_idempotent"
  "db p080_rollout_control_includes_detection_only_class"
  "db p080_classify_empty_db_returns_zero"
  "db p080_list_readback_page_empty_returns_empty"
  "db p080_get_readback_missing_returns_none"
  "db p080_get_rollout_control_returns_seeded_row"
  "db p080_redaction_catches_embedded_secret_matrix"
  "db p080_dedup_entry_roundtrip"
  "db p080_insert_reconciliation_event_basic"
  "db p080_repair_idempotency_key_uses_daemon_hmac_tuple"
  "db p080_live_loop_repair_path_stale_suspected_to_repaired"
  "db p080_auto_repair_promoted_stale_rows_repairs_acp_and_scheduler"
  "db p080_seed_rollout_control_partial_rows_fail_closed"
  "db p080_validate_rollout_control_completeness_pass"
  "db p080_validate_rollout_control_completeness_missing_class_fails"
  "db p080_run_report_section_redacts_stored_readback_rows"
  "db p080_reconciliation_summary_counts_repaired_via_decision_column"
  "mcp-server p080_http_rejects_duplicate_keys_before_jsonrpc_last_wins_parse"
  "mcp-server p080_http_rejects_duplicate_keys_before_auth_and_with_escaped_method"
  "mcp-server p080_duplicate_key_scanner_canonicalizes_unicode_escaped_keys"
  "mcp-server p080_tools_list_omits_codex_aliases_when_rollout_control_unreadable"
  "mcp-server p080_codex_alias_names_are_identified_for_rollout_fail_closed_filtering"
  "mcp-server p080_clear_permanent_hold_uses_p080_specific_dedup_not_generic_precheck"
  "mcp-server p080_tool_specs_publish_closed_input_output_error_schemas"
  "mcp-server p080_diagnostics_get_returns_rollout_disabled_in_phase_0"
  "mcp-server p080_diagnostics_get_returns_empty_page_when_detection_only_enabled"
  "mcp-server p080_diagnostics_get_cursor_pages_forward"
  "mcp-server p080_diagnostics_get_rejects_malformed_cursor"
  "mcp-server p080_diagnostics_get_rejects_unknown_nested_filter_field"
  "mcp-server p080_diagnostics_get_rejects_invalid_filter_instead_of_broadening"
  "mcp-server p080_schema_version_required_returns_error"
  "mcp-server p080_reconcile_diagnose_only_returns_diagnosed"
  "mcp-server p080_diagnose_only_preserves_public_safe_hash_and_repair_key"
  "mcp-server p080_reconcile_request_rejects_unknown_nested_target_field"
  "mcp-server p080_reconcile_repair_if_safe_returns_rollout_disabled"
  "mcp-server p080_diagnose_only_rejects_dedup_key"
  "mcp-server p080_clear_permanent_hold_returns_action_disabled"
  "mcp-server p080_repair_if_safe_rollout_disabled_returns_rollout_disabled"
  "mcp-server p080_repair_if_safe_rollout_enabled_stale_returns_diagnosed"
  "mcp-server p080_repair_if_safe_phase2_requeues_acp_startup_stale"
  "mcp-server p080_repair_if_safe_dedup_replay_returns_same_response"
  "mcp-server p080_diagnose_only_populates_repair_predicate_hash_for_stale_row"
  "mcp-server p080_repair_if_safe_scheduler_ownership_drift_requeues_in_phase3"
  "mcp-server p080_repair_if_safe_scheduler_ownership_drift_phase2_rejects_before_mutation"
  "mcp-server p080_repair_if_safe_predicate_hash_changes_when_work_item_witness_changes"
  "mcp-server p080_repair_if_safe_dedup_conflict_returns_idempotency_conflict"
  "mcp-server p080_dedup_repair_phase1_returns_rollout_disabled"
  "mcp-server p080_diagnostics_get_is_read_only"
  "mcp-server p080_repair_if_safe_phase1_rollout_disabled_before_fence_check"
  "mcp-server p080_read_only_operator_can_call_diagnose_only"
  "mcp-server p080_read_only_operator_rejected_for_repair_if_safe"
  "mcp-server p080_missing_live_disable_row_returns_live_disabled"
  "mcp-server p080_deleted_live_disable_row_fails_closed"
  "graphql-server p080_graphql_read_only_operator_surface_policy_query_denied"
)

P060_PROPOSAL_REVISION_ID="P060-r16-2026-04-22"
PROPOSAL_060_CONTROL_ARTIFACT_DIR="docs/proposals/060-control-artifacts"
PROPOSAL_060_CONTROL_ARTIFACT_SPECS=(
  "proposal-060-baseline|proposal-review-baseline.v1.json|proposal_review_baseline_v1"
  "proposal-060-storage|storage-compatibility-matrix.v1.json|storage_compatibility_matrix_v1"
  "proposal-060-router-fixtures|routing-contract-fixtures.v1.json|routing_contract_fixtures_v1"
  "proposal-060-snapshot-inventory|frozen-snapshot-helper-inventory.v1.json|frozen_snapshot_helper_inventory_v1"
  "proposal-060-fixed-quartet|fixed-quartet-inventory.v1.json|hardcoded_fixed_quartet_inventory_v1"
  "proposal-060-ticket-map|implementation-ticket-map.v1.json|implementation_ticket_map_v1"
  "proposal-060-calibration|routing-calibration-report.v1.json|routing_calibration_report_v1"
)

# PROPOSAL_029_MCP_TESTS must be the *exact* inventory from P029 §9.1 — no
# elided and no added tests without a proposal amendment. Useful adjacent
# guards (mutation_name_converter_covers_command_mutations,
# mcp_tool_converter_covers_registered_tools,
# test_mcp_resource_uri_parser_maps_templates_at_server_boundary,
# principal_carries_typed_capability_sets,
# typed_filters_and_resource_match_share_principal_sets,
# test_principals_path_rejects_empty_env) are NOT listed here on purpose —
# they are kept alive via the workspace regression run at the end of this
# gate and in their owning proposal's test lanes, not here.

# PROPOSAL_042_TESTS is the authoritative focused inventory for the
# daemon lifecycle / supervision / packaging surface. Rust-side only in
# this iteration — the Swift-side client + diagnostics bundle tests from
# §10.2's "Client-side lifecycle consumption + local diagnostics" block
# depend on Xcode build-phase work (embedding the daemon binary, adding
# SMAppService integration) and will be wired in when that lands. The
# current Rust inventory covers: lifecycle types, lifecycle reporter,
# migration preflight three-branch classification + backup, PID lock
# (three-case algorithm), crash-budget (with degraded-serve entry),
# failed-serve mode, /health vs /ready status-code matrix, and packaging
# MODE dispatch + port allocation + build-sha writer.
PROPOSAL_042_TESTS=(
  # Lifecycle types (§4.1)
  "domain daemon_lifecycle_state_serializes_snake_case"
  "domain daemon_lifecycle_state_predicates"
  "domain degraded_kind_and_failure_kind_are_disjoint_type_level"
  "domain daemon_status_initial_has_no_failure"
  "domain daemon_status_failure_invariant_catches_violations"
  "domain failure_reason_backup_path_round_trips_through_json"
  "domain daemon_status_omits_empty_degraded_and_none_failure_in_json"

  # Lifecycle reporter (§5.1)
  "engine set_state_broadcasts_new_snapshot"
  "engine set_ready_populates_started_at_once"
  "engine raise_degraded_idempotent_on_same_kind"
  "engine clear_last_degraded_returns_to_ready"
  "engine set_failed_populates_failure_and_clears_degraded"
  "engine ready_clears_prior_failure_field"

  # /health vs /ready status-code matrix (§5.2 / §5.3)
  "graphql-server test_health_endpoint_returns_200_when_ready"
  "graphql-server test_health_endpoint_returns_200_in_degraded"
  "graphql-server test_health_endpoint_returns_503_only_when_starting_failed_or_shutdown"
  "graphql-server test_ready_endpoint_returns_200_only_when_ready"
  "graphql-server test_ready_endpoint_returns_503_in_degraded"
  "graphql-server test_daemon_status_failure_field_populated_only_when_failed"

  # daemonStatus GraphQL query + daemonStatusChanged subscription (§5.2)
  "graphql-server test_daemon_status_query_includes_build_sha_and_schema_versions"
  "graphql-server daemon_status_query_is_operator_only"
  "graphql-server daemon_status_query_populates_failure_field_when_failed"
  "graphql-server daemon_status_changed_subscription_receives_transitions"
  "graphql-server test_daemon_status_changed_subscription_auth_required"
  "graphql-server test_daemon_status_changed_subscription_rejects_non_operator_principal"

  # Supervisor PID lock + crash budget (§6.1 / §6.2)
  "daemon pid_lock_acquires_on_fresh_path"
  "daemon pid_lock_drop_removes_file_and_releases_flock"
  "daemon pid_lock_rejects_duplicate_live_holder"
  "daemon pid_lock_reclaims_stale_file_after_crash"
  "daemon crash_budget_absent_file_is_clean"
  "daemon crash_budget_single_crash_is_warn"
  "daemon crash_budget_five_crashes_in_60s_is_exhausted"
  "daemon crash_budget_stale_window_is_window_expired"
  "daemon record_crash_after_window_expiry_starts_new_window"
  "daemon reset_crash_budget_removes_file_idempotently"

  # Packaging mode + paths + port fallback + build-sha (§7)
  "daemon mode_from_env_var_variants"
  "daemon mode_is_packaged_predicate"
  "daemon resolve_paths_packaged_app_uses_application_support"
  "daemon enforce_loopback_rewrites_packaged_non_loopback"
  "daemon enforce_loopback_leaves_dev_mode_alone"
  "daemon bind_with_fallback_writes_daemon_port_file"
  "daemon write_build_sha_creates_file_with_content"

  # Migration preflight + backup (§8)
  "db run_preflight_missing_db_clean_installs_and_applies_all"
  "db run_preflight_zero_byte_db_clean_installs_and_applies_all"
  "db run_preflight_existing_db_without_tracker_fails_closed"
  "db run_preflight_applied_equals_binary_is_noop"
  "db run_preflight_subset_classifies_correctly_and_writes_backup"
  "db run_preflight_newer_than_binary_fails_closed"
  "db run_preflight_interleaved_divergence_fails_closed"
  "db binary_schema_version_matches_migrator_max"
  "db classify_memory_db_is_missing_or_zero_byte"
  "db classify_missing_file_is_clean_install"
  "db classify_zero_byte_file_is_clean_install"
  "db classify_populated_no_tracker_is_existing_without_tracker"
  "db classify_fully_migrated_is_tracked_equal"

  # Failed-serve mode (§8.7 / §6.2)
  "daemon test_failed_serve_health_returns_503_with_failure"
  "daemon test_failed_serve_ready_returns_503_with_failure"
  "daemon test_failed_serve_mutation_refused_with_typed_envelope"
  "daemon test_failed_serve_daemon_status_query_resolves_with_snapshot"
  "daemon test_failed_serve_non_status_query_refused_with_typed_envelope"
  "daemon test_failed_serve_listener_variant_binds_and_serves_status"

  # FailureKind round-trip (§4.1 / §8.4 AC-12)
  "daemon test_failure_migration_failed_round_trips_through_health_and_status"
  "daemon test_failure_schema_newer_than_binary_round_trips"
  "daemon test_failure_backup_failed_round_trips"
  "daemon test_failure_crash_loop_budget_exhausted_round_trips"
  "daemon test_failure_reentering_ready_clears_failure_and_preserves_started_at"

  # main.rs §8.4 migration-error → lifecycle FailureKind mapping
  "daemon map_migration_error_covers_every_variant"
  "daemon map_migration_error_lock_failed_extracts_backup_path_when_present"
  "daemon map_migration_error_lock_failed_without_backup_hint_has_none"

  # main.rs §6.3 shutdown drain protocol (DrainOutcome three-case matrix)
  "daemon shutdown_drain_completes_within_deadline_exits_zero"
  "daemon shutdown_drain_exceeds_deadline_reports_timeout"
  "daemon shutdown_serve_returning_before_signal_reports_serve_first"

  # main.rs §9.1 log sink routing (file vs stderr by mode)
  "daemon packaged_mode_with_log_path_would_install_rolling_appender"
  "daemon dev_mode_has_no_log_path_so_stderr_is_used"

  # §9.2 log redaction policy (bearer tokens + home-absolute paths)
  "daemon redact_bearer_replaces_canonical_header"
  "daemon redact_bearer_is_case_insensitive_on_bearer_literal"
  "daemon redact_bearer_keeps_non_matching_text"
  "daemon redact_message_replaces_home_with_tilde"
  "daemon redact_message_handles_bearer_and_home_together"
  "daemon redact_message_empty_home_leaves_paths_unchanged"
  "daemon redact_message_no_secrets_is_identity"
  "daemon redact_message_unicode_stays_valid"

  # §9.2 AC-14 write-time global redactor (RedactingMakeWriter).
  "daemon redacting_writer_strips_bearer_token_before_writing"
  "daemon redacting_writer_replaces_home_prefix_before_writing"
  "daemon redacting_make_writer_factory_threads_home_to_each_writer"
  "daemon redacting_writer_passes_through_binary_bytes_unchanged"

  # §9.2 R11 expanded redaction: principal_token + packaged DB path.
  "daemon redact_principal_token_query_pair"
  "daemon redact_principal_token_case_insensitive"
  "daemon redact_principal_token_without_value_still_tagged"
  "daemon redact_principal_token_leaves_prose_like_names_alone"
  "daemon redact_packaged_db_absolute_path"
  "daemon redact_packaged_db_tilde_path"
  "daemon redact_packaged_db_basename_after_scheme"
  "daemon redact_packaged_db_basename_leaves_identifier_like_prose_alone"
  "daemon redact_message_handles_bearer_principal_and_db_together"

  # §9.1 R11 log retention: 50 MB total / 7 days / 5 files caps.
  "daemon age_cap_deletes_files_older_than_seven_days"
  "daemon count_cap_keeps_newest_five"
  "daemon size_cap_drops_oldest_when_over_max_total_bytes"
  "daemon live_file_is_never_considered_for_deletion"
  "daemon sweep_is_idempotent_and_noop_on_clean_dir"
  "daemon missing_directory_returns_empty_report_without_panicking"
  "daemon unrelated_files_in_log_dir_are_ignored"

  # §9.4 R12 OPS-001 build SHA resolution: compile-time + runtime
  # fallback. Prevents the packaged daemon from reporting `dev` when
  # the Xcode embed script forgot to export GIT_SHA before cargo build.
  "daemon write_build_sha_value_roundtrips_caller_supplied_sha"
  "daemon resolved_build_sha_honors_runtime_override_and_dev_fallback"

  # §7 R13 OPS-002 packaged cwd contract: `main.rs` chdirs to $HOME
  # only in packaged modes; dev/test/mcp keep the launcher cwd.
  "daemon packaged_cwd_target_returns_home_for_packaged_modes"
  "daemon packaged_cwd_target_is_none_for_non_packaged_modes"
  "daemon packaged_cwd_target_is_none_when_home_is_unknown"

  # §8.4 R13 OPS-001: `ApplyFailed` on the tracked-subset branch
  # preserves the already-created backup path so
  # `DaemonStatus.failure.backup_path` surfaces in operator UI.
  "daemon map_migration_error_apply_failed_extracts_backup_path_when_present"
  "daemon map_migration_error_apply_failed_without_backup_hint_stays_none"

  # §8.7 R13 API-001 / API-002: failed-serve now enforces bearer auth
  # on `/graphql` and returns JSON-RPC-shaped `-32000` on `/mcp`.
  "daemon test_failed_serve_graphql_rejects_missing_authorization"
  "daemon test_failed_serve_graphql_rejects_unknown_bearer_token"
  "daemon test_failed_serve_mcp_returns_jsonrpc_error_with_request_id"
  "daemon test_failed_serve_mcp_notification_returns_202"

  # §9.3 R12 API-001 request-id in error envelopes. The "span visible
  # in logs" contract is covered by the layered `tracing` primitives
  # used in `request_id::layer` (info_span + Instrument + fmt::json)
  # and documented at the test module's tail in
  # crates/graphql-server/src/request_id.rs; no unit test fires here
  # because the `tracing` callsite cache is process-global and flakes
  # under `cargo test --workspace`.
  "mcp-server test_mcp_http_error_includes_request_id_in_error_data"
  "mcp-server test_mcp_http_parse_error_includes_request_id"

  # §9.3 R12 API-002 request-id through artifacts.override_contract.
  "mcp-server artifacts_override_contract_attaches_ambient_mcp_request_id_to_journal"

  # §9.3 request-id correlation: middleware + MCP task-local +
  # cross-surface propagation into command_journal.request_id.
  "graphql-server middleware_generates_fresh_uuid_when_header_absent"
  "graphql-server middleware_passes_through_safe_header_value"
  "graphql-server middleware_overrides_unsafe_header_with_fresh_id"
  "graphql-server is_safe_request_id_limits_length_and_charset"
  "mcp-server mcp_caller_is_unscoped_outside_request_body"
  "mcp-server mcp_caller_picks_up_scoped_request_id"
  "mcp-server scope_request_id_none_is_transparent"
  "graphql-server inbound_request_id_propagates_through_graphql_into_command_journal"
  "graphql-server missing_inbound_request_id_still_produces_and_persists_a_fresh_uuid"
  "graphql-server request_id_propagates_through_graphql_and_mcp_and_journal"
)

require_p077_rollout_dependency_evidence() {
  local evidence_file="$ROOT_DIR/$P077_ROLLOUT_EVIDENCE_PATH"
  [[ -f "$evidence_file" ]] || die "Missing P077 rollout/dependency evidence: $P077_ROLLOUT_EVIDENCE_PATH"

  local required_patterns=(
    "dependency | owner | pass_rule | proof | fallback | waiver_authority | evidence_status"
    "metric | numerator | denominator | threshold | owner | source | go_no_go_action"
    "false_ready_prevented"
    "post_release_closeout_gap_reversals"
    "false_blocks"
    "pause_to_action"
    "code_writer_loops_avoided"
    "rollback_trigger_false_blocks"
    "rollback_trigger_closeout_gap_reversal"
    "rollback_action"
    "p077_rollout_metric_events"
    "p077_rollout_decisions"
    "p077_rollout_advisory_migrations"
    "decision_type"
    "cohort"
    "eligible_closeouts"
    "primary_metric_values_json"
    "diagnostic_metric_snapshot_json"
    "dependency_checklist_snapshot_id"
    "fingerprint_p95_threshold_ms"
    "measurement_window"
    "waivers_json"
    "next_review_date"
    "readiness_links_json"
    "rollback_execution_fixture"
    "in_flight_policy"
    "neutral_observation_rule"
  )

  local pattern
  for pattern in "${required_patterns[@]}"; do
    if ! grep -Fq "$pattern" "$evidence_file"; then
      die "P077 rollout/dependency evidence is missing required field: $pattern"
    fi
  done
}

require_p077_ui_evidence() {
  local evidence_file="$ROOT_DIR/$P077_UI_EVIDENCE_PATH"
  [[ -f "$evidence_file" ]] || die "Missing P077 UI evidence: $P077_UI_EVIDENCE_PATH"

  local required_patterns=(
    "readiness_state | tone_token | icon | typography | surface | breakpoint_behavior | interaction"
    "contrast_decision"
    "measured_contrast_ratio"
    "cardElevated"
    "compactCapsule"
    "High Contrast"
    "Reduce Transparency"
    "Differentiate Without Color"
    "compactActivationAccessibilityLabel"
    "diagnosticsAccessibilityLabel"
    "copyFailureFallbackText"
    "voiceOverAnnouncementPolicy"
    "p077-closeout-readiness-announcement-priority"
    "keyboardTraversalOrder"
    "recoveryLifecycleText"
    "recoveryLifecycleAcknowledgementText"
    "recoveryLifecycleCorrelationText"
    "recoveryLifecycleFreshnessBudgetText"
    "recoveryLifecycleActionRows"
    "recoveryLifecycleCopyTemplate"
    "p077-closeout-readiness-recovery-copy-template"
    "backlinkRouteLabel"
    "p077-closeout-readiness-compact-action"
    "p077-closeout-readiness-compact-status"
    "p077-closeout-readiness-return"
    "proposal-077-ui"
  )

  local pattern
  for pattern in "${required_patterns[@]}"; do
    if ! grep -Fq "$pattern" "$evidence_file"; then
      die "P077 UI evidence is missing required field: $pattern"
    fi
  done
}

PROPOSAL_054_SWIFT_TESTS=(
  "Chainworks ForgeTests/Proposal025Tests/implementationSelfAssessmentAdapterDerivesBlockedVerificationStatus()"
  "Chainworks ForgeTests/Proposal025Tests/implementationSelfAssessmentAdapterPrefersEmbeddedCanonicalReviewSummary()"
  "Chainworks ForgeTests/Proposal025Tests/implementationSelfAssessmentAdapterPrefersRunCanonicalProjection()"
  "Chainworks ForgeTests/Proposal025Tests/implementationSelfAssessmentProjectionExposesTransitionStatusesFromCanonicalSummaries()"
  "Chainworks ForgeTests/Proposal025Tests/implementationSelfAssessmentProjectionIgnoresRawV2Artifacts()"
  "Chainworks ForgeTests/FullMVPDeliveryTests"
  "Chainworks ForgeTests/RunPlanCompilerTests"
  "Chainworks ForgeTests/TransitionEvaluatorTests"
  "Chainworks ForgeTests/OrchestratorTests"
)

PROPOSAL_061_TESTS=(
  "provider"
  "capacity"
  "start_run_closes_journal_with_run_wake_and_scheduler_refresh"
  "approve_and_reject_stage_close_journal_with_stage_mutation_and_scheduler_refresh"
  "approve_retry_cancel_p95_latency_stays_below_two_seconds_under_twenty_active_fake_agents"
  "cancel_run_closes_journal_with_cancellation_settlement_and_scheduler_refresh"
  "reset_session_closes_journal_with_repair_wake_and_scheduler_refresh"
  "startup_repair_blocks_stale_running_stage_enqueues_wake_and_scheduler_refresh"
  "retry_stage_injected_crashes_roll_back_and_startup_repair_clears_stale_running_executions"
  "invoke_agent_claim_skips_provider_at_capacity_and_claims_next_eligible_provider"
  "invoke_agent_capacity_precheck_reports_when_all_pending_work_is_blocked"
  "invoke_agent_claim_prefers_least_recently_served_run_within_candidate_window"
  "retry_stage_capacity_refresh_clears_superseded_invoke_backpressure"
  "work_queue_refresh_publishes_scheduler_backpressure_domain_event_on_transition"
  "host_interruption_records_epoch_cancels_execution_and_requeues_invoke_work"
  "host_interruption_late_output_from_superseded_attempt_cannot_promote_over_retry_generation"
  "host_interruption_requires_runtime_cleanup_before_retry_enqueue"
  "host_interruption_retry_does_not_consume_provider_quota_budget"
  "active_and_blocked_run_targets_are_preserved"
  "terminal_run_cleanup_preserves_worktree_sources_artifacts_and_databases"
  "terminal_run_cleanup_skips_unmanaged_worktree_targets"
  "stale_unreferenced_acp_home_is_removed"
)

PROPOSAL_065_TESTS=(
  "domain retry_instruction"
  "engine command_journal_redact"
  "engine proposal_065_operator_retry_instruction"
  "mcp-server tools::stages"
)

PROPOSAL_029_MCP_TESTS=(
  # Principal table bootstrap (auth/tests/principals_bootstrap.rs)
  "auth test_principals_file_created_with_owner_only_permissions"
  "auth test_principals_bootstrap_token_logged_once_on_first_start"
  "auth test_principals_daemon_refuses_empty_principals_file"

  # Transport auth — MCP HTTP (mcp-server/src/http.rs)
  "mcp-server test_mcp_http_rejects_missing_authorization_header"
  "mcp-server test_mcp_http_rejects_unknown_bearer_token"

  # Transport auth — MCP stdio (daemon/tests/mcp_stdio.rs)
  "daemon test_mcp_stdio_rejects_first_frame_other_than_initialize"
  "daemon test_mcp_stdio_rejects_initialize_without_principal_token"
  "daemon test_mcp_stdio_rejects_initialize_with_unknown_principal_token"
  "daemon test_mcp_stdio_binds_principal_for_session_lifetime"
  "daemon test_mcp_stdio_rejects_reinitialize_mid_session"

  # Transport auth — GraphQL (graphql-server/src/server.rs)
  "graphql-server test_graphql_rejects_missing_authorization_header"
  "graphql-server test_graphql_rejects_unknown_bearer_token"
  "graphql-server test_graphql_mutation_reads_principal_from_context"
  "graphql-server test_graphql_observer_class_cannot_invoke_approval_mutation"
  "graphql-server test_graphql_ws_rejects_missing_connection_init_auth"
  "graphql-server test_graphql_ws_rejects_unknown_connection_init_token"
  "graphql-server test_graphql_ws_accepts_valid_connection_init_token"

  # MCP capability filtering (mcp-server/src/server.rs :: p029_capability_tests)
  "mcp-server test_mcp_tools_list_filtered_for_operator"
  "mcp-server test_mcp_tools_list_filtered_for_agent"
  "mcp-server test_mcp_tools_list_filtered_for_observer"
  "mcp-server test_mcp_tools_call_denied_returns_method_not_found"
  "mcp-server test_mcp_resources_list_is_capability_filtered"
  "mcp-server test_mcp_resources_read_denied_returns_not_found"

  # MCP Steward capability policy
  "mcp-server test_mcp_tools_list_includes_steward_trio_for_operator"
  "mcp-server test_mcp_tools_list_includes_steward_readers_for_observer"
  "mcp-server test_mcp_tools_list_excludes_steward_entirely_for_agent"
  "mcp-server test_mcp_tools_call_steward_run_analysis_denied_for_observer_returns_method_not_found"
  "mcp-server test_mcp_tools_call_steward_run_analysis_denied_for_agent_returns_method_not_found"
  "mcp-server test_mcp_resources_list_includes_steward_analysis_template_for_operator_and_observer"
  "mcp-server test_mcp_resources_list_excludes_steward_analysis_template_for_agent"
  "mcp-server test_mcp_resources_read_steward_analysis_denied_for_agent_returns_not_found"

  # Command journal audit rows (engine/tests/command_journal_audit.rs)
  "engine test_command_journal_row_has_caller_mcp_for_runs_start"
  "engine test_command_journal_row_has_caller_mcp_for_approvals_resolve"
  "engine test_command_journal_row_has_caller_mcp_for_steward_run_analysis"
  "engine test_command_journal_row_has_caller_graphql_for_start_run"
  "engine test_command_journal_row_has_caller_graphql_for_approve_stage"
  "engine test_command_journal_caller_columns_nullable_for_pre_p029_rows"

  # Command journal redaction matrix §8.1 (engine/src/command_journal_redact.rs)
  "engine test_redact_start_run_redacts_delivery_configuration_json"
  "engine test_redact_start_run_preserves_ids_and_paths"
  "engine test_redact_approve_stage_redacts_comment"
  "engine test_redact_approve_stage_preserves_run_and_stage_ids"
  "engine test_redact_reject_stage_redacts_comment"
  "engine test_redact_reject_stage_preserves_run_and_stage_ids"
  "engine test_redact_retry_stage_redacts_operator_instruction"
  "engine test_redact_retry_stage_preserves_structural_fields_without_instruction"
  "engine test_redact_cancel_run_preserves_run_id"
  "engine test_redact_reset_session_preserves_all_fields"
  "engine test_redact_run_steward_analysis_preserves_reason_and_artifact_base"
  "engine test_redaction_matrix_covers_all_command_variants"

  # journal_id surfacing on MCP (mcp-server/src/server.rs :: tests)
  "mcp-server test_mcp_tools_call_response_includes_journal_id_in_content_text"
  "mcp-server test_mcp_read_only_tool_response_omits_journal_id"
  "mcp-server test_mcp_steward_run_analysis_response_includes_journal_id"
  "mcp-server test_mcp_steward_list_analyses_response_omits_journal_id"
  "mcp-server test_mcp_steward_get_analysis_response_omits_journal_id"

  # journal_id surfacing on GraphQL (graphql-server/src/schema.rs :: tests)
  # startRun/retryStage/cancelRun moved to MCP; journalId on those covered by mcp-server tests above
  "graphql-server test_graphql_approve_stage_returns_payload_with_approval_and_journal_id"
  "graphql-server test_response_omits_journal_id_when_capability_check_fails"

  # GraphQL delivery preflight contract §4.4.b (formerly graphql_start_run_blocked_payload_contract_tests)
  "graphql-server delivery_preflight_graphql_readback_tests"

  # Cross-surface parity (engine/tests/cross_surface_parity.rs)
  "engine test_graphql_and_mcp_produce_identical_run_for_start_run"

  # Dogfood .mcp.json + CLAUDE.md consistency (daemon/tests/dogfood_config.rs)
  "daemon test_dogfood_mcp_json_contains_chainworks_server_with_auth_header"
  "daemon test_dogfood_claude_md_matches_committed_mcp_json"
)

DEFAULT_REMOTE_UI_TEST_HOSTS=("SMacBook.local" "SMacBook")
LAST_BUILD_DERIVED_DATA_PATH=""

log() {
  printf '==> %s\n' "$*"
}

gate_check() {
  python3 "$ROOT_DIR/scripts/gate_check.py" --root "$ROOT_DIR" "$@"
}

run_pinned_cargo_tests() {
  local gate_label="$1"
  shift
  local tmp_log spec crate test_name
  tmp_log="$(mktemp)"
  for spec in "$@"; do
    crate="${spec%% *}"
    test_name="${spec#* }"
    : >"$tmp_log"
    if ! cargo test -p "$crate" "$test_name" -- --nocapture 2>&1 | tee -a "$tmp_log"; then
      echo "$gate_label: FAIL — $crate::$test_name returned a non-zero exit"
      rm -f "$tmp_log"
      return 1
    fi
    if ! grep -E "^test ([A-Za-z0-9_]+::)*${test_name}[[:space:]]" "$tmp_log" >/dev/null; then
      echo "$gate_label: FAIL — no test named '$test_name' produced output in crate '$crate' (renamed, deleted, or typo'd?)"
      rm -f "$tmp_log"
      return 1
    fi
  done
  rm -f "$tmp_log"
}

run_nonempty_cargo_test() {
  local label="$1"
  shift
  local output status
  set +e
  output=$(cargo test "$@" 2>&1)
  status=$?
  set -e
  printf '%s\n' "$output"
  if [[ "$status" -ne 0 ]]; then
    return "$status"
  fi
  if ! printf '%s\n' "$output" | grep -Eq '^running [1-9][0-9]* tests?$'; then
    echo "FAILED: $label cargo test filter selected zero tests: cargo test $*" >&2
    return 1
  fi
}

run_remote_ui_or_local_tests() {
  local gate_name="$1"
  local remote_msg="$2"
  shift 2
  if is_approved_remote_ui_host; then
    prepare_codesign_keychain
    run_targeted_tests "$gate_name" "$@"
  else
    run_non_ui_targeted_gate "$gate_name" "$@"
    log "$remote_msg"
  fi
}

p041_run_fixture_phase() {
  local phase_label="$1" step_name="$2" step_surface="$3" deadline_secs="$4"
  shift 4
  local fixture_id
  for fixture_id in proposal-loop-basic implementation-refine-review approval-pause-resume retry-recovery-flow cancelled-or-blocked-run terminal-report-evidence projection-readback-surface; do
    echo "[INFO] [phase: ${phase_label}] fixture=${fixture_id} deadline=${deadline_secs}s"
    p041_update_current_step "$step_name" "$step_surface" || return $?
    p041_update_lease_heartbeat || return $?
    if [[ -n "$step_surface" ]]; then
      P041_ONLY_FIXTURE="$fixture_id" P041_STEP_FIXTURE="$fixture_id" P041_STEP_SURFACE="$step_surface" P041_COMMAND_DEADLINE_SECONDS="$deadline_secs" \
        p041_supervised_run "$@" || exit $?
    else
      P041_ONLY_FIXTURE="$fixture_id" P041_STEP_FIXTURE="$fixture_id" P041_COMMAND_DEADLINE_SECONDS="$deadline_secs" \
        p041_supervised_run "$@" || exit $?
    fi
  done
}

p041_prefixed_run() {
  local status
  set +e
  "$@" 2>&1 | while IFS= read -r line; do
    case "$line" in
      \[INFO\]*|\[PASS\]*|\[WARN\]*|\[FAIL\]*)
        printf '%s\n' "$line"
        ;;
      *)
        printf '[INFO] %s\n' "$line"
        ;;
    esac
  done
  status=${PIPESTATUS[0]}
  set -e
  return "$status"
}

p041_supervised_run() {
  local _args_json
  _args_json="$(python3 -c 'import json, sys; print(json.dumps(sys.argv[1:]))' "$@")"
  P041_SUPERVISED_ARGS_JSON="$_args_json" python3 - <<'PY'
import json
import os
import select
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

args = json.loads(os.environ["P041_SUPERVISED_ARGS_JSON"])
if not args:
    raise SystemExit("p041_supervised_run: missing command")

_base_dir = Path.cwd()
if (_base_dir / "control-plane").is_dir():
    _base_dir = _base_dir / "control-plane"
control_root = _base_dir / "target/parity-control"
lease_path = control_root / "lease.json"
current_step_path = control_root / "current-step.json"
interruption_marker_path = control_root / "interruption-marker.json"
timeout_marker_path = control_root / "timeout-marker.json"
publication_current_root = _base_dir / "target/parity/publication/current"

def _prefix(line: str) -> None:
    line = line.rstrip("\n")
    if line.startswith(("[INFO]", "[PASS]", "[WARN]", "[FAIL]")):
        print(line, flush=True)
    else:
        print(f"[INFO] {line}", flush=True)

def _target_boundary_is_safe(path: Path) -> bool:
    target = _base_dir / "target"
    try:
        if target.is_symlink():
            return False
        if path.is_symlink():
            return False
        anchor = target.resolve()
        resolved = path.resolve()
        return str(resolved).startswith(str(anchor))
    except OSError:
        return False

sys.path.insert(0, os.environ["CHAINWORKS_P041_HELPERS"])
import p041_control

def _atomic_json(path: Path, value: dict) -> None:
    if not _target_boundary_is_safe(path):
        raise SystemExit(f"proposal-041: refusing write outside control-plane/target: {path}")
    p041_control.atomic_json(path, value)

def _read_json(path: Path):
    try:
        return json.loads(path.read_text())
    except (FileNotFoundError, json.JSONDecodeError, OSError):
        return None

def _write_lease_pgid(pgid: int) -> None:
    lease = _read_json(lease_path)
    if not lease:
        return
    lease["pgid"] = pgid
    lease["heartbeat_unix_ms"] = int(time.time() * 1000)
    lease["control_sequence"] = int(lease.get("control_sequence", 0)) + 1
    _atomic_json(lease_path, lease)

def _write_current_step(pgid=None) -> None:
    step = _read_json(current_step_path) or {
        "schema_version": "parity-control-current-step.v1",
        "generation": os.environ.get("P041_PUBLICATION_GENERATION_ID", ""),
        "fixture": None,
        "step": os.environ.get("P041_STEP_NAME", "supervised_command"),
        "surface": os.environ.get("P041_STEP_SURFACE") or None,
        "mode": "gate",
        "elapsed_ms": 0,
    }
    step["heartbeat_unix_ms"] = int(time.time() * 1000)
    step["command"] = args
    step["deadline_at_unix_ms"] = int(os.environ.get("P041_GATE_DEADLINE_UNIX_MS", "0") or 0)
    if pgid is not None:
        step["pgid"] = pgid
    _atomic_json(current_step_path, step)

def _write_timeout_marker(pgid, descendant_absent: bool) -> None:
    _atomic_json(timeout_marker_path, p041_control.timeout_marker(
        os.environ.get("P041_PUBLICATION_GENERATION_ID", ""), descendant_absent,
        os.environ.get("P041_STEP_FIXTURE") or None,
        os.environ.get("P041_STEP_SURFACE") or None, pgid,
    ))

def _write_interruption_marker(pgid, descendant_absent: bool, signal_name: str) -> None:
    _atomic_json(interruption_marker_path, p041_control.interruption_marker(
        os.environ.get("P041_PUBLICATION_GENERATION_ID", ""), signal_name, pgid, descendant_absent,
    ))

def _write_status_publication(status: str, reason: str) -> None:
    generation_id = os.environ.get("P041_PUBLICATION_GENERATION_ID", "")
    if not generation_id:
        return
    provenance = {
        "commit_sha": os.environ.get("P041_GIT_COMMIT_SHA", "interrupted-before-provenance"),
        "tree_id": os.environ.get("P041_GIT_TREE_ID", "interrupted-before-provenance"),
        "tree_clean": os.environ.get("P041_GIT_TREE_CLEAN") == "true",
        "status_snapshot_sha256": os.environ.get("P041_GIT_STATUS_SNAPSHOT_SHA256", "interrupted-before-provenance"),
        "status_snapshot_line_count": int(os.environ.get("P041_GIT_STATUS_SNAPSHOT_LINE_COUNT", "1") or 1),
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "gate": "./scripts/test-gate.sh proposal-041",
    }
    detail, row = p041_control.pre_cleanup_publication(generation_id, provenance)
    detail.update(overall_status=status, publication_state="diagnostic_blocked",
                  fixtures=[], blocking_reasons=[reason])
    row.update(validation_status=status, publication_state="diagnostic_blocked")
    _atomic_json(publication_current_root / "p031-p041-parity-evidence.json", detail)
    _atomic_json(publication_current_root / "p031-phase-0-manifest-row.json", row)

global_deadline_ms = int(os.environ.get("P041_GATE_DEADLINE_UNIX_MS", "0") or 0)
command_deadline_seconds = int(os.environ.get("P041_COMMAND_DEADLINE_SECONDS", "0") or 0)
deadline_candidates = [value for value in [global_deadline_ms] if value > 0]
if command_deadline_seconds > 0:
    deadline_candidates.append(int(time.time() * 1000) + command_deadline_seconds * 1000)
deadline_ms = min(deadline_candidates) if deadline_candidates else 0
drain_seconds = int(os.environ.get("P041_DRAIN_GRACE_SECONDS", "30") or 30)
if deadline_ms and int(time.time() * 1000) >= deadline_ms:
    _write_timeout_marker(None, True)
    _write_status_publication("blocked_timeout", "gate_deadline_expired_before_command_start")
    raise SystemExit("proposal-041: gate deadline expired before starting command")

interrupted_signal = None

def _handle_signal(signum, _frame):
    global interrupted_signal
    interrupted_signal = signal.Signals(signum).name

signal.signal(signal.SIGINT, _handle_signal)
signal.signal(signal.SIGTERM, _handle_signal)

process = subprocess.Popen(
    args,
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
    text=True,
    bufsize=1,
    start_new_session=True,
)
pgid = os.getpgid(process.pid)
_write_lease_pgid(pgid)
_write_current_step(pgid)

timed_out = False
try:
    assert process.stdout is not None
    while True:
        ready, _, _ = select.select([process.stdout], [], [], 0.25)
        if ready:
            line = process.stdout.readline()
            if line:
                _prefix(line)
        rc = process.poll()
        if rc is not None:
            for line in process.stdout:
                _prefix(line)
            raise SystemExit(rc)
        if deadline_ms and int(time.time() * 1000) >= deadline_ms:
            timed_out = True
            break
        if interrupted_signal is not None:
            break
except KeyboardInterrupt:
    interrupted_signal = "SIGINT"

if timed_out or interrupted_signal is not None:
    try:
        os.killpg(pgid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    deadline = time.time() + drain_seconds
    while time.time() < deadline:
        if process.poll() is not None:
            break
        time.sleep(0.1)
    descendant_absent = process.poll() is not None
    if not descendant_absent:
        try:
            os.killpg(pgid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        descendant_absent = process.poll() is not None
    if interrupted_signal is not None:
        _write_interruption_marker(pgid, descendant_absent, interrupted_signal)
        _write_status_publication("blocked_interrupted", "gate_interrupted_by_signal")
        _prefix(
            f"[WARN] proposal-041: command interrupted by {interrupted_signal}; pgid={pgid} "
            f"descendant_absent={str(descendant_absent).lower()}"
        )
        raise SystemExit(130 if interrupted_signal == "SIGINT" else 143)
    _write_timeout_marker(pgid, descendant_absent)
    _write_status_publication("blocked_timeout", "gate_or_command_deadline_expired")
    _prefix(
        f"[FAIL] proposal-041: command timed out; pgid={pgid} "
        f"descendant_absent={str(descendant_absent).lower()}"
    )
    raise SystemExit(124)
PY
}

# Refresh parity-control/lease.json heartbeat_unix_ms and increment control_sequence.
# Called between cargo phases so a live-but-stalled owner can be detected (Section 6.3
# A1/A2 freshness rule).  Reads the existing lease, bumps control_sequence, updates
# heartbeat_unix_ms, and atomically writes it back with the same durable contract.
p041_update_lease_heartbeat() {
  python3 -c "
import ctypes, ctypes.util, json, os, sys, tempfile, time
from pathlib import Path

ctrl = Path('target/parity-control')
target = Path('target')
anchor = (Path.cwd() / 'target').resolve()
if target.is_symlink():
    raise SystemExit('proposal-041: target is a symlink; refusing parity-control heartbeat write')
if ctrl.exists() and (ctrl.is_symlink() or not str(ctrl.resolve()).startswith(str(anchor))):
    raise SystemExit('proposal-041: target/parity-control boundary check failed before heartbeat write')
lease_path = ctrl / 'lease.json'
if not lease_path.exists():
    sys.exit(0)  # No lease yet; nothing to refresh.
try:
    lease = json.loads(lease_path.read_text())
except (json.JSONDecodeError, OSError):
    sys.exit(0)  # Unreadable; leave as-is; reclaim logic handles on next startup.

lease['heartbeat_unix_ms'] = int(time.time() * 1000)
lease['control_sequence'] = int(lease.get('control_sequence', 1)) + 1

sys.path.insert(0, os.environ['CHAINWORKS_P041_HELPERS'])
import p041_control
p041_control.atomic_json(lease_path, lease)

"
}

# Write parity-control/current-step.json with the full durable atomic write
# contract (Section 6.3): same-dir tempfile, F_FULLFSYNC on Darwin, atomic
# rename, parent-dir fsync. Replaces bare os.fsync+os.replace inline blocks.
# Args: $1=step_name $2=surface_name_or_empty
p041_update_current_step() {
  local _step="$1" _surface="${2:-}"
  P041_STEP_NAME="$_step" P041_STEP_SURFACE="$_surface" python3 -c "
import ctypes, ctypes.util, json, os, sys, tempfile, time
from pathlib import Path

def _atomic_current_step(ctrl, step, surface):
    target_root = Path('target')
    anchor = (Path.cwd() / 'target').resolve()
    if target_root.is_symlink():
        raise SystemExit('proposal-041: target is a symlink; refusing current-step write')
    if ctrl.exists() and (ctrl.is_symlink() or not str(ctrl.resolve()).startswith(str(anchor))):
        raise SystemExit('proposal-041: target/parity-control boundary check failed before current-step write')
    ctrl.mkdir(parents=True, exist_ok=True)
    data = {
        'schema_version': 'parity-control-current-step.v1',
        'generation': os.environ.get('P041_PUBLICATION_GENERATION_ID', ''),
        'fixture': None,
        'step': step,
        'surface': surface if surface else None,
        'mode': 'gate',
        'elapsed_ms': 0,
        'heartbeat_unix_ms': int(time.time() * 1000),
    }
    target = ctrl / 'current-step.json'
    sys.path.insert(0, os.environ['CHAINWORKS_P041_HELPERS'])
    import p041_control
    p041_control.atomic_json(target, data)

_atomic_current_step(
    Path('target/parity-control'),
    os.environ.get('P041_STEP_NAME', ''),
    os.environ.get('P041_STEP_SURFACE', ''),
)
"
}

should_use_unsigned_ui_tests() {
  local configured="${CHAINWORKS_USE_UNSIGNED_UI_TESTS:-}"
  if [[ -n "$configured" ]]; then
    [[ "$configured" == "1" ]]
    return
  fi

  if [[ -n "${SSH_CONNECTION:-}" ]]; then
    return 1
  fi

  return 0
}

should_use_adhoc_ui_tests() {
  [[ "${CHAINWORKS_USE_ADHOC_UI_TESTS:-0}" == "1" ]]
}

append_xcodebuild_signing_args() {
  local gate_name="${1:-}"
  local includes_ui="${2:-0}"
  local hosted_tests="${3:-0}"

  if [[ "$includes_ui" == "1" ]] && should_use_adhoc_ui_tests; then
    printf '%s\0' \
      CODE_SIGNING_ALLOWED=YES \
      CODE_SIGNING_REQUIRED=NO \
      CODE_SIGN_IDENTITY=- \
      CODE_SIGN_STYLE=Manual \
      DEVELOPMENT_TEAM=
    return 0
  fi

  if [[ "$hosted_tests" == "1" && "${CHAINWORKS_USE_UNSIGNED_HOSTED_TESTS:-1}" != "1" ]]; then
    printf '%s\0' ENABLE_DEBUG_DYLIB=NO
    return 0
  fi

  if [[ "$includes_ui" == "1" ]] && ! should_use_unsigned_ui_tests; then
    return 0
  fi

  if [[ "$gate_name" == "full" ]] && ! should_use_unsigned_ui_tests; then
    return 0
  fi

  printf '%s\0' "${UNSIGNED_BUILD_ARGS[@]}"
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

latest_crash_log() {
  python3 - "${HOME:-}/Library/Logs/DiagnosticReports" <<'PY' || true
import os
import sys

directory = sys.argv[1]
try:
    entries = os.scandir(directory)
except OSError:
    raise SystemExit(0)

latest_path = None
latest_mtime = -1.0
with entries:
    for entry in entries:
        name = entry.name
        if not (name.startswith("Chainworks Forge-") and name.endswith(".ips")):
            continue
        try:
            mtime = entry.stat().st_mtime
        except OSError:
            continue
        if mtime > latest_mtime:
            latest_mtime = mtime
            latest_path = entry.path
if latest_path:
    print(latest_path)
PY
}

normalize_host() {
  printf '%s' "$1" | tr '[:upper:]' '[:lower:]' | sed 's/^[[:space:]]*//; s/[[:space:]]*$//'
}

approved_remote_ui_hosts() {
  if [[ -n "${CHAINWORKS_REMOTE_UI_TEST_HOSTS:-}" ]]; then
    IFS=',' read -r -a hosts <<<"$CHAINWORKS_REMOTE_UI_TEST_HOSTS"
    printf '%s\n' "${hosts[@]}"
  else
    printf '%s\n' "${DEFAULT_REMOTE_UI_TEST_HOSTS[@]}"
  fi
}

gate_requires_remote_ui_host() {
  case "${1:-}" in
    ui-smoke|p111-ui|proposal-006|p006|proposal-012|p012|proposal-013|p013|proposal-014|p014|proposal-015|p015|proposal-022|p022|proposal-024|p024|proposal-036|p036|proposal-077-ui|p077-ui|proposal-093|p093|proposal-103|p103|proposal-117-ui|full)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

should_wrap_gate_in_terminal_gui_session() {
  local gate_name="${1:-}"
  gate_requires_remote_ui_host "$gate_name" || return 1
  [[ -n "${SSH_CONNECTION:-}" ]] || return 1
  [[ "${CHAINWORKS_GUI_SESSION_WRAPPED:-0}" != "1" ]] || return 1
  command -v open >/dev/null 2>&1 || return 1
  return 0
}

emit_forwarded_chainworks_env() {
  local key
  local -a allowed_chainworks_env=(
    CHAINWORKS_REMOTE_UI_TEST_HOSTS
	    CHAINWORKS_USE_UNSIGNED_UI_TESTS
    CHAINWORKS_USE_ADHOC_UI_TESTS
	    CHAINWORKS_GUI_GATE_TIMEOUT_SECONDS
    CHAINWORKS_CODESIGN_KEYCHAIN
    CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON
    FORGE_BUILD_OPENSSL_PREFIX
    TEST_RUNNER_CHAINWORKS_P111_UI_FIXTURE_PATH
	    CHAINWORKS_P013_UI_SUCCESS_GRACE_SECONDS
    CHAINWORKS_P013_UI_HARD_TIMEOUT_SECONDS
    CHAINWORKS_P015_UI_SUCCESS_GRACE_SECONDS
    CHAINWORKS_P015_UI_HARD_TIMEOUT_SECONDS
    CHAINWORKS_P022_UI_SUCCESS_GRACE_SECONDS
    CHAINWORKS_P022_UI_HARD_TIMEOUT_SECONDS
  )

  for key in "${allowed_chainworks_env[@]}"; do
    if [[ -n ${!key+x} ]]; then
      printf 'export %s=%q\n' "$key" "${!key}"
    fi
  done

  if [[ -n ${USE_TEST_PLANS+x} ]]; then
    printf 'export %s=%q\n' "USE_TEST_PLANS" "$USE_TEST_PLANS"
  fi
}

run_gate_in_terminal_gui_session() {
  local gate_name="$1"
  local stamp command_path log_path rc_path resolved_unsigned_ui_tests
  stamp="$(make_stamp)"
	  command_path="$TMP_BASE/${gate_name}-${stamp}-gui.command"
	  log_path="$TMP_BASE/${gate_name}-${stamp}-gui.log"
	  rc_path="$TMP_BASE/${gate_name}-${stamp}-gui.rc"
	  mkdir -p "$TMP_BASE"
	  chmod 700 "$TMP_BASE" 2>/dev/null || true

	  if should_use_unsigned_ui_tests; then
	    resolved_unsigned_ui_tests=1
	  else
	    resolved_unsigned_ui_tests=0
	  fi
	  if [[ -n ${CHAINWORKS_CODESIGN_KEYCHAIN_PASSWORD+x} ]]; then
	    prepare_codesign_keychain
	  fi

	  {
    printf '#!/bin/zsh\n'
    printf 'cd %q || exit 97\n' "$ROOT_DIR"
    printf 'export CHAINWORKS_GUI_SESSION_WRAPPED=1\n'
    printf 'export CHAINWORKS_USE_UNSIGNED_UI_TESTS=%q\n' "$resolved_unsigned_ui_tests"
    printf 'trap "" HUP\n'
    emit_forwarded_chainworks_env
    printf 'nohup ./scripts/test-gate.sh %q > %q 2>&1\n' "$gate_name" "$log_path"
    printf 'printf %%s \"$?\" > %q\n' "$rc_path"
  } >"$command_path"
  chmod +x "$command_path"

  log "Re-executing gate '$gate_name' in Terminal GUI session"
  open -a Terminal "$command_path" >/dev/null 2>&1

  local offset=0
  local start_epoch timeout_seconds now size rc_value
  start_epoch="$(date +%s)"
  timeout_seconds="${CHAINWORKS_GUI_GATE_TIMEOUT_SECONDS:-7200}"

  while true; do
    if [[ -f "$log_path" ]]; then
      size="$(wc -c <"$log_path" | tr -d '[:space:]')"
      if [[ -n "$size" ]] && (( size > offset )); then
        tail -c "+$((offset + 1))" "$log_path"
        offset="$size"
      fi
    fi

    if [[ -f "$rc_path" ]]; then
      rc_value="$(cat "$rc_path")"
      return "${rc_value:-1}"
    fi

    now="$(date +%s)"
    if (( now - start_epoch >= timeout_seconds )); then
      printf 'error: terminal GUI session timed out after %ss for gate %s\n' "$timeout_seconds" "$gate_name" >&2
      return 124
    fi

    sleep 2
  done
}

observed_host_names() {
  {
    hostname 2>/dev/null || true
    scutil --get LocalHostName 2>/dev/null || true
    scutil --get ComputerName 2>/dev/null || true
  } | while IFS= read -r host; do
    host="$(normalize_host "$host")"
    [[ -n "$host" ]] && printf '%s\n' "$host"
  done | awk '!seen[$0]++'
}

default_codesign_keychain() {
  local test_keychain="$HOME/Library/Keychains/test.keychain-db"
  local login_keychain="$HOME/Library/Keychains/login.keychain-db"
  if [[ -n "${CHAINWORKS_CODESIGN_KEYCHAIN:-}" ]]; then
    printf '%s\n' "$CHAINWORKS_CODESIGN_KEYCHAIN"
  elif [[ -f "$test_keychain" ]]; then
    printf '%s\n' "$test_keychain"
  else
    printf '%s\n' "$login_keychain"
  fi
}

prepare_codesign_keychain() {
  if should_use_unsigned_ui_tests || should_use_adhoc_ui_tests; then
    return 0
  fi

  local keychain password
  local login_keychain system_keychain
  local -a search_list
  keychain="$(default_codesign_keychain)"
  password="${CHAINWORKS_CODESIGN_KEYCHAIN_PASSWORD:-}"
  login_keychain="$HOME/Library/Keychains/login.keychain-db"
  system_keychain="/Library/Keychains/System.keychain"

  [[ -f "$keychain" ]] || return 0

  search_list=("$keychain")
  if [[ -f "$login_keychain" && "$login_keychain" != "$keychain" ]]; then
    search_list+=("$login_keychain")
  fi
  if [[ -f "$system_keychain" ]]; then
    search_list+=("$system_keychain")
  fi

  security list-keychains -d user -s "${search_list[@]}" >/dev/null
  security default-keychain -d user -s "$keychain" >/dev/null

  if [[ -z "$password" ]]; then
    security show-keychain-info "$keychain" >/dev/null 2>&1 || \
      die "codesign keychain is locked: $keychain. Set CHAINWORKS_CODESIGN_KEYCHAIN_PASSWORD for remote UI gates."
    return 0
  fi

  log "Unlocking codesign keychain: $keychain"
  security unlock-keychain -p "$password" "$keychain"
  security set-keychain-settings -lut 21600 "$keychain"
  security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
}

require_remote_ui_host() {
  local approved observed host
  approved=()
  while IFS= read -r host; do
    approved+=("$host")
  done < <(
    approved_remote_ui_hosts \
      | while IFS= read -r host; do
          printf '%s\n' "$(normalize_host "$host")"
        done \
      | awk '!seen[$0]++'
  )

  observed=()
  while IFS= read -r host; do
    observed+=("$host")
  done < <(observed_host_names)

  for host in "${observed[@]}"; do
    local allowed
    for allowed in "${approved[@]}"; do
      if [[ "$host" == "$allowed" ]]; then
        return 0
      fi
    done
  done

  printf 'error: UI tests are remote-only and may not run on this host.\n' >&2
  printf 'approved remote hosts: %s\n' "$(IFS=', '; printf '%s' "${approved[*]}")" >&2
  printf 'observed host names: %s\n' "$(IFS=', '; printf '%s' "${observed[*]}")" >&2
  exit 3
}

is_approved_remote_ui_host() {
  local approved host allowed
  approved=()
  while IFS= read -r host; do
    approved+=("$host")
  done < <(
    approved_remote_ui_hosts \
      | while IFS= read -r host; do
          printf '%s\n' "$(normalize_host "$host")"
        done \
      | awk '!seen[$0]++'
  )

  while IFS= read -r host; do
    for allowed in "${approved[@]}"; do
      if [[ "$host" == "$allowed" ]]; then
        return 0
      fi
    done
  done < <(observed_host_names)

  return 1
}

check_idle_environment() {
  local mode="${1:-strict}"
  local matches
  matches="$(
    {
      ps -axo pid=,comm=,args= \
        | awk -v mode="$mode" '
            {
              pid = $1
              comm = $2
              $1 = ""
              $2 = ""
              sub(/^[[:space:]]+/, "", $0)
              args = $0

              if (comm ~ /^(xcodebuild|xctest|XCTest|debugserver)$/) {
                print pid " " args
                next
              }

              if (mode == "strict" && args ~ /Chainworks Forge\.app\/Contents\/MacOS\/Chainworks Forge/) {
                print pid " " args
              }
            }
          '
    } || true
  )"
  if [[ -n "$matches" ]]; then
    printf 'Refusing to start gate while test/app processes are already running:\n%s\n' "$matches" >&2
    exit 2
  fi
}

guard_direct_run_insertion() {
  # Retired: the SwiftData `Run` model and `RunRepository` were removed when live
  # execution/persistence moved to the Rust control-plane. The operator app is now a
  # GraphQL read shell, so the ARCH-002 "sole Run creator" invariant no longer applies.
  # Kept as a no-op so existing gate call sites remain valid.
  :
}

guard_portability_paths() {
  log "Guard: portability-sensitive sources avoid hardcoded user paths"
  gate_check guard-portability-paths
}

guard_xcode_cargo_cache_policy() {
  log "Guard: Xcode Rust builds use shared Cargo cache policy"
  gate_check guard-xcode-cargo-cache-policy
}

guard_plan_tag_sync() {
  log "Guard: test-plan selectedTests match Swift Testing tags"
  gate_check guard-plan-tag-sync
}

guard_proposal_number_hygiene() {
  log "Guard: proposal number uniqueness and ROADMAP link integrity"
  gate_check guard-proposal-number-hygiene
}

proposal060_canonical_gate_name() {
  case "${1:-}" in
    proposal-060|p060) printf '%s\n' "proposal-060" ;;
    proposal-060-baseline|p060-baseline) printf '%s\n' "proposal-060-baseline" ;;
    proposal-060-storage|p060-storage) printf '%s\n' "proposal-060-storage" ;;
    proposal-060-router-fixtures|p060-router-fixtures) printf '%s\n' "proposal-060-router-fixtures" ;;
    proposal-060-snapshot-inventory|p060-snapshot-inventory) printf '%s\n' "proposal-060-snapshot-inventory" ;;
    proposal-060-fixed-quartet|p060-fixed-quartet) printf '%s\n' "proposal-060-fixed-quartet" ;;
    proposal-060-ticket-map|p060-ticket-map) printf '%s\n' "proposal-060-ticket-map" ;;
    proposal-060-calibration|p060-calibration) printf '%s\n' "proposal-060-calibration" ;;
    *) return 1 ;;
  esac
}

proposal060_control_artifact_spec_for_gate() {
  local canonical_gate="$1"
  local spec gate
  for spec in "${PROPOSAL_060_CONTROL_ARTIFACT_SPECS[@]}"; do
    gate="${spec%%|*}"
    if [[ "$gate" == "$canonical_gate" ]]; then
      printf '%s\n' "$spec"
      return 0
    fi
  done
  return 1
}

run_proposal060_control_artifact_gate() {
  local gate_name canonical_gate spec filename expected_schema artifact_path filename_and_schema
  gate_name="$1"
  canonical_gate="$(proposal060_canonical_gate_name "$gate_name")" || die "unknown Proposal 060 gate: $gate_name"
  spec="$(proposal060_control_artifact_spec_for_gate "$canonical_gate")" || die "no Proposal 060 artifact spec for gate: $canonical_gate"

  filename_and_schema="${spec#*|}"
  filename="${filename_and_schema%%|*}"
  expected_schema="${filename_and_schema#*|}"
  artifact_path="$ROOT_DIR/$PROPOSAL_060_CONTROL_ARTIFACT_DIR/$filename"

  if [[ ! -f "$artifact_path" ]]; then
    die "$canonical_gate: missing control artifact $artifact_path"
  fi

  run_proposal060_validate_control_artifact_gate "$canonical_gate"
}

run_proposal060_validate_control_artifact_gate() {
  local gate_name canonical_gate spec filename expected_schema artifact_path validator_path filename_and_schema
  gate_name="$1"
  canonical_gate="$(proposal060_canonical_gate_name "$gate_name")" || die "unknown Proposal 060 gate: $gate_name"
  spec="$(proposal060_control_artifact_spec_for_gate "$canonical_gate")" || die "no Proposal 060 artifact spec for gate: $canonical_gate"

  filename_and_schema="${spec#*|}"
  filename="${filename_and_schema%%|*}"
  expected_schema="${filename_and_schema#*|}"
  artifact_path="$ROOT_DIR/$PROPOSAL_060_CONTROL_ARTIFACT_DIR/$filename"
  validator_path="$DEFAULT_ROOT_DIR/scripts/proposal060_control_artifact_gate.py"

  log "Proposal 060 control artifact gate: $canonical_gate"
  if [[ ! -f "$artifact_path" ]]; then
    die "$canonical_gate: missing control artifact $artifact_path"
  fi
  if [[ ! -f "$validator_path" ]]; then
    die "Proposal 060 validator helper missing: $validator_path"
  fi

  python3 "$validator_path" "$artifact_path" "$expected_schema" "$P060_PROPOSAL_REVISION_ID" "$canonical_gate"
  log "Proposal 060 control artifact gate passed: $canonical_gate"
}

run_proposal060_all_control_artifacts() {
  local spec gate
  log "Proposal 060 wrapper gate: Phase 0a/0b control artifacts"
  for spec in "${PROPOSAL_060_CONTROL_ARTIFACT_SPECS[@]}"; do
    gate="${spec%%|*}"
    run_proposal060_control_artifact_gate "$gate"
  done
  log "Proposal 060 wrapper gate passed"
}

make_stamp() {
  date +"%Y%m%d-%H%M%S"
}

run_build() {
  local gate_name="$1"
  local configuration="${2:-Debug}"
  local stamp derived_data
  local -a signing_args=() product_args=()
  stamp="$(make_stamp)"
  derived_data="$GATE_SCRATCH/${gate_name}-${stamp}-DerivedData"
  LAST_BUILD_DERIVED_DATA_PATH="$derived_data"
  mkdir -p "$TMP_BASE"
  while IFS= read -r -d '' arg; do
    signing_args+=("$arg")
  done < <(append_xcodebuild_signing_args "$gate_name" "0")
  if [[ "$gate_name" == build && -n "${CHAINWORKS_BUILD_PRODUCTS_DIR:-}" ]]; then
    [[ "$CHAINWORKS_BUILD_PRODUCTS_DIR" == /* ]] || die "CHAINWORKS_BUILD_PRODUCTS_DIR must be absolute"
    mkdir -p "$CHAINWORKS_BUILD_PRODUCTS_DIR"
    product_args+=("SYMROOT=$CHAINWORKS_BUILD_PRODUCTS_DIR" "DEBUG_INFORMATION_FORMAT=dwarf-with-dsym")
  fi
  log "Build gate: $gate_name"
  xcodebuild \
    -project "$PROJECT_PATH" \
    -scheme "$SCHEME_NAME" \
    -configuration "$configuration" \
    -destination "$DESTINATION" \
    -derivedDataPath "$derived_data" \
    -resultBundlePath "$TMP_BASE/${gate_name}-${stamp}-build.xcresult" \
    ${signing_args[@]+"${signing_args[@]}"} \
    ${product_args[@]+"${product_args[@]}"} \
    build
}

run_app_proof() {
  local prop_num="$1" derived_data="$2" timeout_seconds="$3"
  shift 3
  local stamp app_binary result_path log_path pid app_status
  stamp="$(make_stamp)"
  app_binary="$derived_data/Build/Products/Debug/Chainworks Forge.app/Contents/MacOS/Chainworks Forge"
  result_path="$TMP_BASE/proposal-${prop_num}-app-proof-${stamp}.json"
  log_path="$TMP_BASE/proposal-${prop_num}-app-proof-${stamp}.log"

  [[ -x "$app_binary" ]] || die "Proposal ${prop_num} app proof binary not found: $app_binary"

  log "App proof gate: proposal-${prop_num}"
  rm -f "$result_path" "$log_path"

  env \
    CHAINWORKS_IN_MEMORY_STORE=1 \
    "CHAINWORKS_P${prop_num}_APP_PROOF_RESULT_PATH=$result_path" \
    "$@" \
    "$app_binary" >"$log_path" 2>&1 &
  pid=$!

  local deadline=$((SECONDS + timeout_seconds))
  while kill -0 "$pid" 2>/dev/null; do
    if (( SECONDS >= deadline )); then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      printf 'Proposal %s app proof timed out after %s seconds.\n' "$prop_num" "$timeout_seconds" >&2
      if [[ -f "$log_path" ]]; then
        printf '%s\n' '--- app proof log ---' >&2
        cat "$log_path" >&2
      fi
      exit 1
    fi
    sleep 1
  done

  wait "$pid"
  app_status=$?
  if [[ $app_status -ne 0 ]]; then
    printf 'Proposal %s app proof process exited with status %s.\n' "$prop_num" "$app_status" >&2
    if [[ -f "$log_path" ]]; then
      printf '%s\n' '--- app proof log ---' >&2
      cat "$log_path" >&2
    fi
    exit 1
  fi

  [[ -f "$result_path" ]] || {
    printf 'Proposal %s app proof did not produce result JSON at %s.\n' "$prop_num" "$result_path" >&2
    if [[ -f "$log_path" ]]; then
      printf '%s\n' '--- app proof log ---' >&2
      cat "$log_path" >&2
    fi
    exit 1
  }

  gate_check app-proof "$prop_num" "$result_path"
}

run_proposal022_app_proof() {
  run_app_proof "022" "$1" "${CHAINWORKS_P022_APP_PROOF_TIMEOUT_SECONDS:-90}" \
    CHAINWORKS_FIXTURE_MODE=proposal022_feedback_cycle CHAINWORKS_P022_APP_PROOF_AUTORUN=1
}

run_proposal015_app_proof() {
  run_app_proof "015" "$1" "${CHAINWORKS_P015_APP_PROOF_TIMEOUT_SECONDS:-90}" \
    CHAINWORKS_P015_APP_PROOF_AUTORUN=1
}

run_test_plan() {
  local gate_name="$1"
  local plan_name="$2"

  local stamp derived_data result_bundle
  local -a signing_args=()
  stamp="$(make_stamp)"
  derived_data="$GATE_SCRATCH/${gate_name}-${stamp}-DerivedData"
  result_bundle="$TMP_BASE/${gate_name}-${stamp}.xcresult"
  mkdir -p "$TMP_BASE"
  while IFS= read -r -d '' arg; do
    signing_args+=("$arg")
  done < <(append_xcodebuild_signing_args "$gate_name" "1")

  log "Test gate (test plan): $gate_name — plan=$plan_name"
  xcodebuild test \
    -project "$PROJECT_PATH" \
    -scheme "$SCHEME_NAME" \
    -destination "$DESTINATION" \
    -testPlan "$plan_name" \
    -parallel-testing-enabled NO \
    -maximum-parallel-testing-workers 1 \
    -derivedDataPath "$derived_data" \
    -resultBundlePath "$result_bundle" \
    ${signing_args[@]+"${signing_args[@]}"}
  assert_xcresult_has_tests "$gate_name" "$result_bundle"
  log "Result bundle: $result_bundle"
}

assert_xcresult_has_tests() {
  local gate_name="$1"
  local result_bundle="$2"

  if [[ ! -d "$result_bundle" ]]; then
    die "Test gate $gate_name did not produce result bundle: $result_bundle"
  fi

  if [[ "$gate_name" == p111-ui ]]; then
    /usr/bin/xcrun xcresulttool get test-results summary --path "$result_bundle" --format json \
      | python3 -c '
import json
import sys

expected = {
    "totalTestCount": 2,
    "passedTests": 2,
    "skippedTests": 0,
    "failedTests": 0,
    "expectedFailures": 0,
    "result": "Passed",
}
try:
    result = json.load(sys.stdin)
except ValueError:
    sys.exit("P111 UI result summary is malformed")
if not isinstance(result, dict):
    sys.exit("P111 UI result summary must be an object")
mismatched = [
    key for key, value in expected.items()
    if type(result.get(key)) is not type(value) or result[key] != value
]
if mismatched:
    sys.exit("P111 UI result fields missing or unexpected: " + ", ".join(mismatched))
' || die "Test gate p111-ui requires two passing tests with zero skips, failures, or expected failures: $result_bundle"
    return
  fi

  local total_count
  total_count="$(/usr/bin/xcrun xcresulttool get test-results summary --path "$result_bundle" --format json 2>/dev/null \
    | python3 -c 'import json,sys; data=json.load(sys.stdin); print(data.get("totalTestCount", 0))' 2>/dev/null || true)"
  if [[ -z "$total_count" ]]; then
    die "Test gate $gate_name could not read test count from result bundle: $result_bundle"
  fi
  if [[ "$total_count" == "0" ]]; then
    die "Test gate $gate_name executed 0 tests according to result bundle: $result_bundle"
  fi
}

prepare_test_source_snapshot() {
  local gate_name="$1"
  local stamp="$2"
  local snapshot="$GATE_SCRATCH/source-snapshot"
  local -a source_files=(
    "Chainworks Forge/Views/RunsHomeView.swift"
    "Chainworks Forge/Models/RunsWorkbenchPresentationModel.swift"
    "Chainworks Forge/Support/P031ThinGraphQLReadBoundary.swift"
    "docs/evidence/macos-operator-navigation/dogfood-validation-2026-05-21.json"
    "docs/evidence/macos-operator-navigation/remote-ui-accessibility-proof-2026-05-21.json"
    "docs/evidence/macos-operator-navigation/rollout-readback-live-2026-05-21.json"
  )

  rm -rf "$snapshot"
  mkdir -p "$snapshot"

  local rel_path dest_dir
  for rel_path in "${source_files[@]}"; do
    dest_dir="$snapshot/$(dirname "$rel_path")"
    mkdir -p "$dest_dir"
    cp "$ROOT_DIR/$rel_path" "$snapshot/$rel_path"
  done

  printf '%s\n' "$snapshot"
}

run_targeted_tests() {
  local gate_name="$1"
  shift

  local stamp derived_data result_bundle log_path source_snapshot automation_log_path previous_automation_log_path
  local -a signing_args=()
  stamp="$(make_stamp)"
  derived_data="$GATE_SCRATCH/${gate_name}-${stamp}-DerivedData"
  result_bundle="$TMP_BASE/${gate_name}-${stamp}.xcresult"
  log_path="$TMP_BASE/${gate_name}-${stamp}.log"
  mkdir -p "$TMP_BASE"
  source_snapshot="$(prepare_test_source_snapshot "$gate_name" "$stamp")"

  local cmd=(
    env
    "CHAINWORKS_TEST_SOURCE_ROOT=$source_snapshot"
    xcodebuild
    test
    -project "$PROJECT_PATH"
    -scheme "$SCHEME_NAME"
    -destination "$DESTINATION"
    -parallel-testing-enabled NO
    -maximum-parallel-testing-workers 1
    -derivedDataPath "$derived_data"
  )

  if [[ "$gate_name" == proposal-117-ui && -n "${FORGE_BUILD_OPENSSL_PREFIX:-}" ]]; then
    [[ "$FORGE_BUILD_OPENSSL_PREFIX" == /* && -f "$FORGE_BUILD_OPENSSL_PREFIX/lib/libcrypto.3.dylib" ]] ||
      die "FORGE_BUILD_OPENSSL_PREFIX must contain an OpenSSL 3 build"
    cmd+=("FORGE_BUILD_OPENSSL_PREFIX=$FORGE_BUILD_OPENSSL_PREFIX")
  fi

  local includes_ui=0

  local test_id
  for test_id in "$@"; do
    cmd+=("-only-testing:$test_id")
    if [[ "$test_id" == Chainworks\ ForgeUITests/* ]]; then
      includes_ui=1
    fi
  done

  while IFS= read -r -d '' arg; do
    signing_args+=("$arg")
  done < <(append_xcodebuild_signing_args "$gate_name" "$includes_ui" "1")

  if [[ $includes_ui -eq 0 ]]; then
    cmd+=("-resultBundlePath" "$result_bundle")
    cmd+=(${signing_args[@]+"${signing_args[@]}"})
    cmd+=("-skip-testing:Chainworks ForgeUITests")
  else
    automation_log_path="$TMP_BASE/${gate_name}-${stamp}-automation.log"
    previous_automation_log_path="${CHAINWORKS_UI_AUTOMATION_LOG_PATH:-}"
    export CHAINWORKS_UI_AUTOMATION_LOG_PATH="$automation_log_path"
    cmd+=(${signing_args[@]+"${signing_args[@]}"})
    if [[ "$gate_name" != "proposal-013-ui" ]]; then
      cmd+=("-resultBundlePath" "$result_bundle")
    fi
  fi

  log "Test gate: $gate_name"
  if [[ "$gate_name" == "proposal-013-ui" || "$gate_name" == "proposal-015-ui" || "$gate_name" == "proposal-022-ui" ]]; then
    # This lane currently hangs on the approved host after it has already
    # printed a successful XCTest summary. Run it through a narrow watchdog
    # that only accepts success after the canonical pass markers.
    local watchdog_status=0
    python3 - "$gate_name" "$log_path" "${cmd[@]}" <<'PY' || watchdog_status=$?
import os
import select
import signal
import subprocess
import sys
import time
from pathlib import Path

gate_name = sys.argv[1]
log_path = sys.argv[2]
cmd = sys.argv[3:]
automation_log_path = Path(os.environ.get("CHAINWORKS_UI_AUTOMATION_LOG_PATH", "/tmp/chainworks-ui-automation.log"))

def dump_automation_log():
    if not automation_log_path.exists():
        return
    try:
        lines = automation_log_path.read_text(encoding="utf-8", errors="replace").splitlines()
    except Exception as exc:
        print(f"warning: failed to read UI automation log {automation_log_path}: {exc}", file=sys.stderr)
        return

    tail = lines[-80:]
    if not tail:
        return
    print(f"--- UI automation log tail: {automation_log_path} ---", file=sys.stderr)
    for line in tail:
        print(line, file=sys.stderr)

if gate_name == "proposal-013-ui":
    marker_test_passed = "Test Case '-[Chainworks_ForgeUITests.Chainworks_ForgeUITests testProposal013AppProofSurface]' passed"
    suite_markers = ("Executed 1 test, with 0 failures", "** TEST SUCCEEDED **")
    success_label = "Proposal 013 UI watchdog"
    grace_seconds = float(os.environ.get("CHAINWORKS_P013_UI_SUCCESS_GRACE_SECONDS", "15"))
    hard_timeout_seconds = float(os.environ.get("CHAINWORKS_P013_UI_HARD_TIMEOUT_SECONDS", "1800"))
elif gate_name == "proposal-022-ui":
    marker_test_passed = "Test Case '-[Chainworks_ForgeUITests.Chainworks_ForgeUITests testProposal022AppProofSurface]' passed"
    suite_markers = ("Executed 1 test, with 0 failures", "** TEST SUCCEEDED **")
    success_label = "Proposal 022 gate watchdog"
    grace_seconds = float(os.environ.get("CHAINWORKS_P022_UI_SUCCESS_GRACE_SECONDS", "10"))
    hard_timeout_seconds = float(os.environ.get("CHAINWORKS_P022_UI_HARD_TIMEOUT_SECONDS", "1800"))
elif gate_name == "proposal-015-ui":
    marker_test_passed = "Test Case '-[Chainworks_ForgeUITests.Chainworks_ForgeUITests testProposal015SkillVisibilityProofSurface]' passed"
    suite_markers = ("Executed 1 test, with 0 failures", "** TEST SUCCEEDED **")
    success_label = "Proposal 015 UI watchdog"
    grace_seconds = float(os.environ.get("CHAINWORKS_P015_UI_SUCCESS_GRACE_SECONDS", "15"))
    hard_timeout_seconds = float(os.environ.get("CHAINWORKS_P015_UI_HARD_TIMEOUT_SECONDS", "1800"))
else:
    raise SystemExit(f"unsupported watchdog gate: {gate_name}")

test_passed = False
suite_passed = False
success_at = None
start = time.time()
known_failure_markers = (
    "before establishing connection",
    "Early unexpected exit",
    "signal kill",
)

def abort_watchdog(signum, _frame):
    raise SystemExit(128 + signum)

for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
    signal.signal(signum, abort_watchdog)

with open(log_path, "w", encoding="utf-8") as log:
    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
        start_new_session=True,
    )
    try:
        while True:
            ready, _, _ = select.select([proc.stdout], [], [], 0.5)
            line = proc.stdout.readline() if ready else ""
            if line:
                sys.stdout.write(line)
                sys.stdout.flush()
                log.write(line)
                log.flush()
                if marker_test_passed in line:
                    test_passed = True
                if any(marker in line for marker in suite_markers):
                    suite_passed = True
                if any(marker in line for marker in known_failure_markers):
                    print(f"error: {success_label} saw known launch failure marker", file=sys.stderr)
                    dump_automation_log()
                    try:
                        os.killpg(proc.pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                    time.sleep(2)
                    if proc.poll() is None:
                        try:
                            os.killpg(proc.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    raise SystemExit(65)
                if test_passed and suite_passed and success_at is None:
                    success_at = time.time()
                continue

            if proc.poll() is not None:
                if proc.returncode != 0:
                    dump_automation_log()
                raise SystemExit(proc.returncode)

            now = time.time()
            if success_at is not None and now - success_at >= grace_seconds:
                try:
                    os.killpg(proc.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                time.sleep(2)
                if proc.poll() is None:
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                print(f"==> {success_label}: xcodebuild hung after successful proof; terminating stale process and accepting gate")
                raise SystemExit(0)

            if now - start >= hard_timeout_seconds:
                try:
                    os.killpg(proc.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                time.sleep(2)
                if proc.poll() is None:
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                dump_automation_log()
                print(f"error: {success_label} hit hard timeout before success markers", file=sys.stderr)
                raise SystemExit(124)

    finally:
        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
                proc.wait(timeout=2)
            except ProcessLookupError:
                pass
            except subprocess.TimeoutExpired:
                pass
        # A detached watchdog session can still have children after its leader exits.
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait()
        try:
            proc.stdout.close()
        except Exception:
            pass
PY
    log "Watchdog log: $log_path"
    local derived_result
    derived_result="$(find "$derived_data/Logs/Test" -name '*.xcresult' -print 2>/dev/null | sort | tail -1 || true)"
    if [[ -n "$derived_result" && ! -e "$result_bundle" ]]; then
      mv "$derived_result" "$result_bundle"
    fi
    if [[ -d "$result_bundle" ]]; then
      log "Result bundle: $result_bundle"
    fi
    if [[ "$watchdog_status" -ne 0 ]]; then
      return "$watchdog_status"
    fi
  else
    "${cmd[@]}" | tee "$log_path"
    if grep -q "Executed 0 tests" "$log_path" \
      && ! grep -Eq "Executed [1-9][0-9]* tests?|Test run with [1-9][0-9]* tests?" "$log_path"; then
      die "Test gate $gate_name executed 0 tests"
    fi
    assert_xcresult_has_tests "$gate_name" "$result_bundle"
    log "xcodebuild log: $log_path"
    log "Result bundle: $result_bundle"
  fi

  if [[ $includes_ui -eq 1 ]]; then
    if [[ -n "$previous_automation_log_path" ]]; then
      export CHAINWORKS_UI_AUTOMATION_LOG_PATH="$previous_automation_log_path"
    else
      unset CHAINWORKS_UI_AUTOMATION_LOG_PATH
    fi
  fi
}

run_split_targeted_gate() {
  local gate_name="$1"
  shift

  local non_ui_tests=()
  local ui_tests=()
  local test_id
  for test_id in "$@"; do
    if [[ "$test_id" == Chainworks\ ForgeUITests/* ]]; then
      ui_tests+=("$test_id")
    else
      non_ui_tests+=("$test_id")
    fi
  done

  if [[ ${#non_ui_tests[@]} -gt 0 ]]; then
    run_targeted_tests "${gate_name}-non-ui" "${non_ui_tests[@]}"
  fi

  if [[ ${#ui_tests[@]} -gt 0 ]]; then
    run_targeted_tests "${gate_name}-ui" "${ui_tests[@]}"
  fi
}

run_non_ui_targeted_gate() {
  local gate_name="$1"
  shift

  local non_ui_tests=()
  local test_id
  for test_id in "$@"; do
    if [[ "$test_id" != Chainworks\ ForgeUITests/* ]]; then
      non_ui_tests+=("$test_id")
    fi
  done

  if [[ ${#non_ui_tests[@]} -gt 0 ]]; then
    run_targeted_tests "${gate_name}-non-ui" "${non_ui_tests[@]}"
  fi
}

run_full_suite() {
  local stamp derived_data result_bundle
  local -a signing_args=()
  stamp="$(make_stamp)"
  derived_data="$GATE_SCRATCH/full-${stamp}-DerivedData"
  result_bundle="$TMP_BASE/full-${stamp}.xcresult"
  mkdir -p "$TMP_BASE"
  while IFS= read -r -d '' arg; do
    signing_args+=("$arg")
  done < <(append_xcodebuild_signing_args "full" "1")

  log "Full gate: xcodebuild test"
  xcodebuild \
    test \
    -project "$PROJECT_PATH" \
    -scheme "$SCHEME_NAME" \
    -destination "$DESTINATION" \
    -parallel-testing-enabled NO \
    -maximum-parallel-testing-workers 1 \
    -derivedDataPath "$derived_data" \
    -resultBundlePath "$result_bundle" \
    ${signing_args[@]+"${signing_args[@]}"}
  log "Result bundle: $result_bundle"
}

print_usage() {
  cat <<'EOF'
Usage: ./scripts/test-gate.sh <gate>

Available gates:
  list            Show available gates
  coverage REPORT_DIR -- COMMAND...
                  Run a complete coverage job and keep its reports
  guardrails      Run cheap source-tree guardrails only
  build [Debug|Release]  Build the app only (default: Debug)
  fast            Guardrails + build + high-ROI unit/runtime tests
  ui-smoke        Focused operator-shell UI smoke tests
  proposal-006    Proposal 006 settings/provider/readiness gate
  proposal-013    Proposal 013 contract/evidence/recovery gate
  proposal-014    Proposal 014 design-system and brand adoption gate
  proposal-015    Proposal 015 skill resolution and runtime injection gate
  proposal-017    Workflow authority, conflict truth, and lead mediation gate (retained alias)
  proposal-018    Proposal 018 session lineage reuse and operator reset gate
  proposal-019    Proposal 019 context-strategy framework gate
  proposal-022    Proposal 022 feedback fidelity score lift and rereview proof gate
  proposal-024    Proposal 024 run-surface information architecture gate
  proposal-025    Proposal 025 per-agent MCP policy and runtime validation gate
  proposal-026    Proposal 026 ACP-first runtime transport and Goose decoupling gate
  proposal-027    Proposal 027 Rust+SQLite local control-plane extraction gate
  proposal-027r   Proposal 027 unified read-only JSON/markdown rendering gate (legacy renderer)
  proposal-029    Proposal 029 second-wave ACP runtime profiles gate
  proposal-029-mcp  Proposal 029 MCP northbound auth and capability gate
  proposal-031,p031  Thin GraphQL-only UI inventory/static guard/write-path guide gate
  proposal-036,p036  UX Consolidation and Navigation Simplification gate
  proposal-093,p093  Live Agent Timeline UX and readability gate
  proposal-103,p103  Proposal 103 Live Agent Timeline UX and readability gate
  proposal-072,p072  UI action boundary gate: approval-only GraphQL UI mutations and MCP-only command routing
  proposal-077,p077  Proposal 077 closeout readiness gates (Rust domain/db/engine plus GraphQL/MCP readback parity; UI remote evidence separate)
  proposal-077-ui,p077-ui  Proposal 077 remote macOS compact/focus/backlink/accessibility runtime proof
  proposal-078,p078  Proposal 078 durable side-effect ledger gate (migration, CAS races, preflight, MCP tools)
  proposal-079|p079  Proposal 079 contract-aware output repair and provider fallback gate
  p079-swift-readback  Proposal 079 Swift DTO/presenter readback decode gate
  p111-ownership   Selected sibling/stale review isolation and coherent ownership readback
  p111-ui          Remote P111 historical repair, protected settings, and Antigravity diagnostics proof
  p111-settings    P111 provider settings migration and failure-preservation tests
  p111-swift       P111 provider setup, settings migration, and repair readback tests
  p111-catalog     P111 production catalog admission, policy chains, and frozen routing tests
  proposal-031-readiness,p031-readiness  Thin UI closeout readiness gate
  proposal-032    Proposal 032 atomic transition settlement and durable resume cursor gate
  proposal-033    Proposal 033 ACP-only runtime architecture gate
  proposal-037    Proposal 037 ACP execution supervision and idle watchdog gate
  proposal-039-i1,p039-i1  Provider-free carry-forward core experiment (not production migration)
  proposal-039,p039       Full offline carry-forward integration gate (no live admission)
  proposal-041    Proposal 041 server parity harness and behavioral diff gate
  proposal-042    Proposal 042 daemon lifecycle / supervision / packaging gate (Rust)
  proposal-042-swift  Proposal 042 Swift-side gate (DaemonLifecycleClient + DiagnosticsBundle + PackagedBinary)
  proposal-042-packaging  Proposal 042 release-host packaging lane (codesign/notarize/Gatekeeper)
  proposal-043    Proposal 043 GraphQL projection read contract gate
  proposal-044    Proposal 044 post-approval task execution and release gate completion gate
  proposal-045    Proposal 045 deterministic release operations gate
  proposal-047    Proposal 047 control-plane workspace verification gate
  proposal-048    Proposal 048 evidence/preflight/MCP resolution gate
  proposal-049    Proposal 049 steward analysis system gate
  proposal-050    Proposal 050 per-run workspace isolation gate
  p051-scaffold   Proposal 051 scaffold gate for shared Xcode MCP bridge pool substrate
  proposal-051|p051  Proposal 051 shared Xcode MCP bridge pool fixture/readback gate
  proposal-053    Proposal 053 bounded ACP artifact discovery gate
  proposal-057    Proposal 057 canonical artifact contracts and run-state projection gate
  proposal-058    Proposal 058 ACP failure classification, artifact ownership, and escalation schema gate
  proposal-060|p060  Proposal 060 Phase 0a/0b control artifact wrapper gate
  proposal-060-baseline|p060-baseline
                  Proposal 060 proposal-review baseline control artifact gate
  proposal-060-storage|p060-storage
                  Proposal 060 storage compatibility control artifact gate
  proposal-060-router-fixtures|p060-router-fixtures
                  Proposal 060 routing contract fixtures control artifact gate
  proposal-060-snapshot-inventory|p060-snapshot-inventory
                  Proposal 060 frozen snapshot inventory control artifact gate
  proposal-060-fixed-quartet|p060-fixed-quartet
                  Proposal 060 fixed quartet inventory control artifact gate
  proposal-060-ticket-map|p060-ticket-map
                  Proposal 060 implementation ticket map control artifact gate
  proposal-060-calibration|p060-calibration
                  Proposal 060 routing calibration control artifact gate
  proposal-061    Proposal 061 SQLite write serialization and scheduler backpressure gate
  proposal-064|p064  Proposal 064 Phase 0 main-sync and knowledge readback contract gate
  proposal-065|p065  Proposal 065 operator retry instruction contract gate
  proposal-066|p066  Proposal 066 Phase 0 toolchain cache mapping scaffold gate
  proposal-075|p075  Proposal 075 Phase 1 local persistence write budget scaffold gate
  proposal-076|p076  Proposal 076 auto-retry observation ledger schema and fixture proof gate
  proposal-054|p054  Proposal 054 implementation completeness and handoff contract gate
  proposal-054-v1-retirement|p054-v1-retirement
                  Proposal 054 release-cut check for zero active non-terminal v1-only runs
  proposal-084|p084  Proposal 084 executable rollout gates and observability contract gate
  proposal-080|p080  Proposal 080 continuous stale execution reconciliation — DB + MCP + GraphQL unit tests
  proposal-081|p081  Proposal 081 Phase 1 boundary-first API and auth contract matrix gate
  proposal-082|p082  Proposal 082 recovery and retry state-machine matrix proof gate
  proposal-083|p083  Execution-truth ownership proof gate (retained historical alias)
  proposal-085|p085  Proposal 085 thin-client read-model parity and affordance contract gate
  proposal-086|p086|p086-continuation-preflight
                  Proposal 086 Phase 0 preflight: migration shape, MCP/artifact schemas, and Rust unit tests
  p086-continuation-readback
                  Proposal 086 Phase 1 readback gate: operator readback fixture field coverage
  p086-continuation-negative-fixtures
                  Proposal 086 Phase 2 hold-condition gate: all negative fixtures present and not placeholder
  p086-continuation-operator-report
                  Proposal 086 Phase 1 operator-report gate: operator report field coverage
  proposal-087|p087  Proposal 087 read-path liveness and storage tiering gate
  agent-context-skills  Provider-free mission context, frozen Agent Skills, and source-inventory gate
  review-context      Versioned review provenance, independent decisions, authorized evidence and handoff gate
  review-storage      PostgreSQL installation, authority, recovery, search and 20 load windows
  execution-isolation Native execution-scoped source confinement, broker and restart proof
  proposal-117|p117   Versioned workflow API native checks and partial acceptance trials
  proposal-117-ui    Remote Files dashboard, selected version and withdrawal
  proposal-117-swift Human Files and report metadata Swift client tests
  proposal-114|p114   Retained proposal drafts, bounded repair, recovery and bundle-publication gate
  codex-planned-variant-slice
                  Pinned Codex model/effort admission, ACP, readback, and SwiftUI label gate
  xcode-headless-shim  Offline canonical shim route, socket authority, and temp-process fixtures
  xcode-headless-catalog  Canonical catalog permissions and direct-command scanner fixtures
  xcode-headless-project-trust  Offline project-trust admission fixtures
  xcode-authority-recovery  Offline persistent identity, authority recovery, and hold protection
  xcode-headless-host-startup  Offline opt-in service-startup policy fixtures
  proposal-094|p094  Proposal 094 workflow-owned blocker-boundary contract/readback gate
  proposal-096|p096  Proposal 096 bounded tool output and safe-search guard retained alias gate
  proposal-089|p089  Retired Junie canary alias; see docs/evidence/junie-canary-archive.md
  proposal-089-temp-inventory|p089-temp-inventory
                  Proposal 089 managed temporary artifact inventory smoke gate (read-only inventory, disabled-mode, contract fixtures, mutation guard)
  proposal-090|p090  Completion-contract fixture and Rust regression gate
  proposal-091|p091  Retained P091 targeted retry authority runtime proof gate
  proposal-046|p046  Proposal 046 session GraphQL observability gate (read-only queries, subscription, authorization, redaction)
  proposal-092|p092  Retained historical alias for P092 retry payload target invariants runtime proof gate
  full            Full xcodebuild test sign-off gate
EOF
}

BEFORE_CRASH_LOG="$(latest_crash_log)"
trap '
  status=$?
  after_crash_log="$(latest_crash_log)"
  if [[ $status -ne 0 ]]; then
    if [[ -n "$after_crash_log" && "$after_crash_log" != "$BEFORE_CRASH_LOG" ]]; then
      printf "Latest new crash log: %s\n" "$after_crash_log" >&2
    fi
  fi
' EXIT

GATE="${1:-list}"

if [[ "$GATE" == p111-ui && ! -f "${TEST_RUNNER_CHAINWORKS_P111_UI_FIXTURE_PATH:-}" ]]; then
  die "p111-ui requires TEST_RUNNER_CHAINWORKS_P111_UI_FIXTURE_PATH to name a prepared isolated daemon fixture file"
fi

if should_wrap_gate_in_terminal_gui_session "$GATE"; then
  run_gate_in_terminal_gui_session "$GATE"
  exit $?
fi

# Restore retained operator evidence before any source-only gate reads or lints it.
case "$GATE" in
  proposal-039|p039|proposal-103|p103|proposal-046|p046|\
  proposal-076|p076|proposal-080|p080|proposal-084|p084|\
  proposal-081|p081|proposal-078|p078|proposal-079|p079|\
  proposal-083|p083|proposal-085|p085|proposal-087|p087|\
  proposal-086|p086|p086-continuation-preflight|\
  p086-continuation-readback|p086-continuation-operator-report|\
  proposal-089-temp-inventory|p089-temp-inventory)
    "$ROOT_DIR/scripts/materialize-frozen-fixtures"
    ;;
esac

case "$GATE" in
  proposal-039|p039)
    log "P039: isolated provider-free integration; no live daemon, production DB or Apple calls"
    export RUST_MIN_STACK=8388608
    python3 -B "$ROOT_DIR/scripts/test-p039-coverage.py"
    p039_log="$(mktemp "${TMPDIR:-/tmp}/p039-test-results.XXXXXX")"
    log "P039 test events: $p039_log"
    export CHAINWORKS_AUTO_CACHE_CLEANUP=0
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-target/p039-integration}")"
    (
      cd "$ROOT_DIR/control-plane"
      unset CHAINWORKS_TOOLCHAIN_HOME
      cargo test --locked --offline -p domain --test proposal_039_contracts --test proposal_039_wire --test proposal_039_preview_hold
      cargo test --locked --offline -p workflow --test proposal_039_profile
      cargo test --locked --offline -p acp --lib adapters::p039_metadata_tests::
      cargo test --locked --offline -p db --test proposal_039_migration_backup --test proposal_039_history_migration --test proposal_039_storage --test proposal_039_fence_coverage --test proposal_039_checked --test proposal_039_inputs --test proposal_039_approval_bindings --test proposal_039_atomicity --test proposal_039_metrics --test proposal_039_queue_progress
      cargo test --locked --offline -p db --lib operation_registry::
      cargo test --locked --offline -p engine --test proposal_039_inventory --test proposal_039_materialize --test proposal_039_experiment --test proposal_039_preview --test proposal_039_worker --test proposal_039_finalize --test proposal_039_large_history --test proposal_039_service --test proposal_039_fences --test proposal_039_readback --test proposal_039_runtime_inputs --test proposal_039_approval_runtime --test proposal_039_headless_admission --test proposal_039_launch --test proposal_039_policy
      cargo test --locked --offline -p engine --lib run_carry_forward::
      cargo test --locked --offline -p engine --lib p039_
      cargo test --locked --offline -p engine --test agent_context_skills invoke_agent_producer_manifest_is_closed_and_each_guard_is_mutation_sensitive -- --exact
      cargo test --locked --offline -p auth --lib p039_
      cargo test --locked --offline -p mcp-server --lib p039_
      cargo test --locked --offline -p mcp-server --test proposal_039_mcp
      cargo test --locked --offline -p graphql-server --test proposal_039_readback
      cargo test --locked --offline -p daemon --bin control-plane p039_
    ) 2>&1 | tee "$p039_log"
    python3 -B "$ROOT_DIR/scripts/check-p039-coverage.py" "$p039_log"
    "$ROOT_DIR/scripts/lint-rollout-contract" "$ROOT_DIR/docs/evidence/rollout-contract/p039-rollout-contract.json"
    ;;
  proposal-039-i1|p039-i1)
    log "P039 I1: disposable repositories and SQLite only; no production admission"
    export CHAINWORKS_AUTO_CACHE_CLEANUP=0
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-target/p039-i1}")"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --locked --offline -p domain --test proposal_039_contracts
      cargo test --locked --offline -p workflow --test proposal_039_profile
      cargo test --locked --offline -p engine --lib run_carry_forward::
      cargo test --locked --offline -p engine --test proposal_039_inventory --test proposal_039_materialize --test proposal_039_experiment
    )
    ;;
  xcode-headless-host-startup)
    log "Headless host startup gate: offline policy fixtures only"
    export CHAINWORKS_AUTO_CACHE_CLEANUP=0
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-target/xcode-headless-host-startup}")"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --locked --offline -p acp --lib xcode_headless_host::tests::startup_
    )
    ;;
  xcode-authority-recovery)
    log "Xcode authority recovery: disposable identity, enrollment, inspection, and hold fixtures"
    export RUST_MIN_STACK=8388608
    export CHAINWORKS_AUTO_CACHE_CLEANUP=0
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-target/xcode-authority-recovery}")"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --locked --offline -p acp --lib xcode_ -- --test-threads=1
      cargo test --locked --offline -p acp --test xcode_authority_recovery --test xcode_coordinator --test xcode_project_trust
      cargo test --locked --offline -p daemon --lib xcode_ -- --test-threads=1
      cargo test --locked --offline -p daemon --bin control-plane xcode_ -- --test-threads=1
      cargo test --locked --offline -p db --test xcode_effect_attempts
      cargo test --locked --offline -p engine --test xcode_effect_journal
    )
    ;;
  xcode-headless-project-trust)
    log "Headless project trust gate: offline admission, recovery, and readback fixtures"
    export CHAINWORKS_AUTO_CACHE_CLEANUP=0
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-target/xcode-headless-project-trust}")"
    (
      cd "$ROOT_DIR/control-plane"
      status=0
      cargo test --locked --offline -p acp --test xcode_project_trust || status=$?
      cargo test --locked --offline -p engine --test xcode_project_trust_admission || status=$?
      cargo test --locked --offline -p engine --test xcode_headless_preparation || status=$?
      cargo test --locked --offline -p engine --lib prelaunch || status=$?
      cargo test --locked --offline -p graphql-server -p mcp-server --lib --no-fail-fast xcode_headless_preflight_readback || status=$?
      exit "$status"
    )
    ;;
  xcode-headless-catalog)
    log "Headless catalog gate: frozen permissions and canonical command signals"
    export CHAINWORKS_AUTO_CACHE_CLEANUP=0
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-target/xcode-headless-catalog}")"
    (
      cd "$ROOT_DIR/control-plane"
      status=0
      cargo test --locked --offline -p workflow --test xcode_headless_catalog || status=$?
      cargo test --locked --offline -p workflow --lib direct_command::tests || status=$?
      cargo test --locked --offline -p workflow --test agent_context_skills security_and_prepush_migration_preserves_complete_before_state || status=$?
      exit "$status"
    )
    ;;
  xcode-headless-shim)
    log "Headless shim gate: offline fixtures only; no Apple tools or IDE"
    export CHAINWORKS_AUTO_CACHE_CLEANUP=0
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-target/xcode-headless-shim}")"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --locked --offline -p acp --test xcode_headless_gate
      cargo test --locked --offline -p acp --lib xcode_shim::tests
      cargo test --locked --offline -p daemon xcode_shim_socket::tests
    )
    ;;
  list|-h|--help)
    print_usage
    ;;
  guardrails)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    guard_xcode_cargo_cache_policy
    "$ROOT_DIR/scripts/tests/cache-lifecycle-test.sh"
    "$ROOT_DIR/scripts/tests/build-scratch-test.sh"
    guard_plan_tag_sync
    guard_proposal_number_hygiene
    "$ROOT_DIR/scripts/check-boundary-coverage.sh"
    ;;
  build)
    build_configuration="${2-Debug}"
    if (( $# > 2 )); then
      die "Usage: ./scripts/test-gate.sh build [Debug|Release]"
    fi
    case "$build_configuration" in
      Debug|Release) ;;
      *) die "Build configuration must be Debug or Release" ;;
    esac
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "build" "$build_configuration"
    ;;
  fast)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "fast"
    run_targeted_tests "fast" "${FAST_TESTS[@]}"
    ;;
  ui-smoke)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    run_targeted_tests "ui-smoke" "${UI_SMOKE_TESTS[@]}"
    ;;
  proposal-006|p006)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    if [[ "${USE_TEST_PLANS:-}" == "1" ]] && [[ -f "$TEST_PLANS_DIR/ProviderGate.xctestplan" ]]; then
      run_test_plan "proposal-006" "ProviderGate"
    else
      run_targeted_tests "proposal-006" "${PROPOSAL_006_TESTS[@]}"
    fi
    ;;
  proposal-012|p012)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    run_targeted_tests "proposal-012" "${PROPOSAL_012_TESTS[@]}"
    ;;
  proposal-013|p013)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_split_targeted_gate "proposal-013" "${PROPOSAL_013_TESTS[@]}"
    ;;
  proposal-014|p014)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    run_targeted_tests "proposal-014" "${PROPOSAL_014_TESTS[@]}"
    ;;
  proposal-015|p015)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-015"
    run_targeted_tests "proposal-015-non-ui" "${PROPOSAL_015_NON_UI_TESTS[@]}"
    run_proposal015_app_proof "$LAST_BUILD_DERIVED_DATA_PATH"
    ;;
  proposal-017|p017)
    log "Workflow conflict gate: workflow authority, conflict truth, and lead mediation"
    materialize_historical_migrations
    check_idle_environment allow_app

    # Phase 0 Contract Freeze: verify existence of required backend artifacts
    log "Verifying Phase 0 backend contract artifacts..."
    required_artifacts=(
      "docs/reference/workflow-conflict-evidence/phase-0-approval-mediation-contract.json"
      "docs/reference/workflow-conflict-evidence/phase-0-mediation-execution-identity-contract.md"
      "docs/reference/workflow-conflict-evidence/phase-0-work-item-execution-owner-contract.json"
      "docs/reference/workflow-conflict-evidence/phase-0-phase-b-lead-resolver.json"
      "docs/reference/workflow-conflict-evidence/phase-0-settlement-service-boundary.md"
      "docs/reference/workflow-conflict-evidence/phase-0-artifact-manifest.json"
    )
    for art in "${required_artifacts[@]}"; do
      if [[ ! -f "$ROOT_DIR/$art" ]]; then
        die "Missing required Phase 0 artifact: $art"
      fi
    done
    gate_check p017 "$(engine_integration_source_paths)"

    run_targeted_tests "proposal-017-swift" "${PROPOSAL_017_SWIFT_TESTS[@]}"
    (
      cd "$ROOT_DIR/control-plane"
      export CARGO_TARGET_DIR=target/proposal-017-gate
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
      # Phase A: Workflow authority and conflict truth
      cargo test -p workflow proposal_017_ -- --test-threads=1 --nocapture
      cargo test -p workflow --test proposal_017_evidence_gate -- --test-threads=1 --nocapture
      cargo test -p domain --test proposal_017_workflow_conflict -- --test-threads=1 --nocapture
      cargo test -p db --test proposal_017_workflow_conflict_persistence -- --test-threads=1 --nocapture
      cargo test -p mcp-server proposal_017_ -- --test-threads=1 --nocapture
      cargo test -p graphql-server proposal_017_ -- --test-threads=1 --nocapture

      # Phase B/C: Lead mediation and owner-aware execution
      cargo test -p engine proposal_017_ -- --test-threads=1 --nocapture
      cargo test -p engine p017_mediation_ -- --test-threads=1 --nocapture
    )

    log "Workflow conflict gate passed"
    ;;
  proposal-018|p018)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-018"
    run_targeted_tests "proposal-018" "${PROPOSAL_018_TESTS[@]}"
    ;;
  proposal-019|p019)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-019"
    run_targeted_tests "proposal-019" "${PROPOSAL_019_TESTS[@]}"
    ;;
  proposal-022|p022)
    check_idle_environment strict
    require_remote_ui_host
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-022"
    run_split_targeted_gate "proposal-022" "${PROPOSAL_022_TESTS[@]}"
    run_proposal022_app_proof "$LAST_BUILD_DERIVED_DATA_PATH"
    ;;
  proposal-024|p024)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-024"
    run_split_targeted_gate "proposal-024" "${PROPOSAL_024_TESTS[@]}"
    ;;
  proposal-025|p025)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    guard_portability_paths
    run_build "proposal-025"
    run_targeted_tests "proposal-025" "${PROPOSAL_025_TESTS[@]}"
    ;;
  proposal-026|p026)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-026"
    run_targeted_tests "proposal-026" "${PROPOSAL_026_TESTS[@]}"
    ;;
  proposal-027|p027)
    log "Proposal 027 control-plane gate: Rust+SQLite daemon test suite"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --workspace 2>&1
    )
    log "Proposal 027 control-plane gate passed"
    ;;
  proposal-027r|p027r)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-027r"
    run_targeted_tests "proposal-027r" "${PROPOSAL_027_TESTS[@]}"
    ;;
  proposal-029|p029)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-029"
    run_targeted_tests "proposal-029" "${PROPOSAL_029_TESTS[@]}"
    ;;
  proposal-029-mcp|p029-mcp)
    log "Proposal 029-MCP control-plane gate: auth + capability + audit"
    log "  running ${#PROPOSAL_029_MCP_TESTS[@]} focused tests from §9.1 inventory"
    (
      cd "$ROOT_DIR/control-plane"
      # Per §9.1 gate-wrapper rule: every test in the inventory must run
      # and pass. Drift (rename/delete/typo) must fail the gate — we enforce
      # this by post-checking each cargo invocation for a matching
      # `test <name>` line. A final workspace regression run follows, but
      # is NOT a substitute for the enumerated inventory.
      #
      # Cleanup is explicit (no EXIT trap) so the subshell cannot emit any
      # trailing noise after the "gate passed" log line.
      run_pinned_cargo_tests "proposal-029-mcp" "${PROPOSAL_029_MCP_TESTS[@]}"
      RUST_MIN_STACK=8388608 cargo test --workspace -- --test-threads=4 2>&1
    )
    log "Proposal 029-MCP control-plane gate passed"
    ;;
  proposal-032|p032)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-032"
    run_targeted_tests "proposal-032" "${PROPOSAL_032_TESTS[@]}"
    ;;
  proposal-033|p033)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    log "Prerequisite: proposal-029 gate (second-wave ACP)"
    run_targeted_tests "proposal-029-prereq" "${PROPOSAL_029_TESTS[@]}"
    run_build "proposal-033"
    run_targeted_tests "proposal-033" "${PROPOSAL_033_TESTS[@]}"
    ;;
  proposal-036|p036)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-036"
    run_remote_ui_or_local_tests "proposal-036" "proposal-036 UI smoke is remote-only; run the same gate on test@SMacBook.local for UI proof" "${PROPOSAL_036_TESTS[@]}"
    ;;
  proposal-093|p093)
    check_idle_environment allow_app
    guard_direct_run_insertion
    run_build "proposal-093"
    run_remote_ui_or_local_tests "proposal-093" "proposal-093 UI smoke is remote-only; run the same gate on test@SMacBook.local for UI proof" "${PROPOSAL_093_TESTS[@]}"
    (cd "$ROOT_DIR/control-plane" && cargo test -p graphql-server runtime_timeline_p093 --quiet)
    ;;
  proposal-103|p103)
    check_idle_environment allow_app
    guard_direct_run_insertion
    run_build "proposal-103"
    log "Proposal 103 gate: validating rollout contract and documentary fixtures"
    "$ROOT_DIR/scripts/lint-rollout-contract" "$ROOT_DIR/docs/evidence/rollout-contract/p103-rollout-contract.json"
    python3 "$ROOT_DIR/scripts/validate-p103-fixtures.py"
    log "Proposal 103: documentary and contract validation passed"
    log "Proposal 103: verifying timeline presentation model and workbench view are strictly read-only"
    gate_check p103
    log "Proposal 103: running targeted Swift tests"
    run_remote_ui_or_local_tests "proposal-103" "proposal-103 UI proof is remote-only; run the same gate on test@SMacBook.local for UI proof" "${PROPOSAL_103_TESTS[@]}"
    ;;
  proposal-046|p046)
    log "Proposal 046 control-plane gate: session GraphQL observability (read-only queries, subscription, authorization, redaction)"
    log "Proposal 046: verifying no root-level output artifacts are present"
    for output_artifact in CHAINWORKS_OUTPUT chainworks_output.json tmp_chainworks_output.json; do
      if [[ -e "$ROOT_DIR/$output_artifact" ]]; then
        log "ERROR: stale output artifact exists outside the canonical meta-root: $ROOT_DIR/$output_artifact"
        exit 1
      fi
    done
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p graphql-server --test proposal_046_session_graphql -- --test-threads=1 --nocapture
    )
    log "Proposal 046: running pinned retry-policy unit tests"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p graphql-server --lib -- p046_ --nocapture
      cargo test -p db --lib -- p046_ --nocapture
    )
    log "Proposal 046 phase 1+2: verifying rollout contract fixture structure"
    P046_READBACK="$ROOT_DIR/docs/evidence/rollout-contract/operator-readback/p046-session-graphql-full-surface.fixture.json"
    if [[ ! -f "$P046_READBACK" ]]; then
      log "ERROR: rollout readback fixture missing: $P046_READBACK"
      exit 1
    fi
    log "Proposal 046: rollout readback fixture present"
    log "Proposal 046: verifying negative fixtures exist"
    P046_NEG_DIR="$ROOT_DIR/docs/evidence/rollout-contract/negative"
    P046_REQUIRED_NEGATIVES=(
      "p046-appkit-owns-graphql-task.json"
      "p046-authorization-recheck-transient-open.json"
      "p046-disabled-schema-client-unguarded.json"
      "p046-imprecise-connection-schema.graphql"
      "p046-missing-parent-run-authorization.json"
      "p046-missing-run-filter-subscription.json"
      "p046-raw-sensitive-generation-fields.graphql"
      "p046-reset-mutation-present.graphql"
      "p046-resync-churn.json"
      "p046-reversible-derived-reference.json"
      "p046-revoked-subscription-principal.json"
      "p046-slow-consumer-no-disconnect.json"
      "p046-swiftdata-persistence-leak.json"
      "p046-unbounded-metric-labels.json"
      "p046-unbounded-session-events.graphql"
      "p046-unbounded-sqlite-retry.json"
      "p046-unknown-event-type-redaction.json"
      "p046-unredacted-event-details.json"
    )
    for neg_fixture in "${P046_REQUIRED_NEGATIVES[@]}"; do
      if [[ ! -f "$P046_NEG_DIR/$neg_fixture" ]]; then
        log "ERROR: required negative fixture missing: $P046_NEG_DIR/$neg_fixture"
        exit 1
      fi
    done
    log "Proposal 046: all negative fixtures present"
    log "Proposal 046: verifying P046 metric inventory in source"
    P046_METRICS=(
      "session_graphql_query_total"
      "session_graphql_query_duration_seconds"
      "session_graphql_sqlite_retry_total"
      "session_graphql_sqlite_retry_exhausted_total"
      "session_status_subscription_event_total"
      "session_status_subscription_emit_lag_seconds"
      "session_status_subscription_lag_total"
      "session_status_subscription_slow_consumer_disconnect_total"
      "session_health_warning_total"
      "session_event_redaction_total"
      "session_graphql_disabled_schema_guard_total"
      "session_graphql_reset_mutation_guard_total"
      "session_graphql_observability_query_success_rate"
    )
    for metric in "${P046_METRICS[@]}"; do
      # session_graphql_sqlite_retry_total and session_graphql_sqlite_retry_exhausted_total are
      # db-crate-owned per the approved architecture contract (db::p046_retry). Search db/src/ too.
      if ! grep -rq "$metric" \
            "$ROOT_DIR/control-plane/crates/graphql-server/src/" \
            "$ROOT_DIR/control-plane/crates/graphql-server/src/types/" \
            "$ROOT_DIR/control-plane/crates/db/src/" \
            2>/dev/null; then
        log "ERROR: P046 metric '$metric' not found in graphql-server or db source"
        exit 1
      fi
    done
    log "Proposal 046: metric inventory check passed"
    log "Proposal 046: running Swift guardrail tests"
    run_targeted_tests "proposal-046-swift" "${PROPOSAL_046_SWIFT_TESTS[@]}"
    gate_check p046
    log "Proposal 046 gate passed"
    ;;
  proposal-037|p037)
    check_idle_environment allow_app
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "proposal-037"
    run_split_targeted_gate "proposal-037" "${PROPOSAL_037_TESTS[@]}"
    ;;
  proposal-041|p041)
    echo "[INFO] Proposal 041 control-plane gate: server parity harness, golden fixtures, and behavioral diff"
    export P041_GATE_DEADLINE_SECONDS="${P041_GATE_DEADLINE_SECONDS:-1500}"
    export P041_DRAIN_GRACE_SECONDS="${P041_DRAIN_GRACE_SECONDS:-30}"
    export P041_REPLAY_DEADLINE_SECONDS="${P041_REPLAY_DEADLINE_SECONDS:-60}"
    export P041_READBACK_DEADLINE_SECONDS="${P041_READBACK_DEADLINE_SECONDS:-30}"
    export P041_SHADOW_DEADLINE_SECONDS="${P041_SHADOW_DEADLINE_SECONDS:-60}"
    _p041_deadline_now="$(date +%s)"
    export P041_GATE_DEADLINE_UNIX_MS="$(( (_p041_deadline_now + P041_GATE_DEADLINE_SECONDS) * 1000 ))"
    _p041_cap_idx=0
    for fixture_id in \
      proposal-loop-basic \
      implementation-refine-review \
      approval-pause-resume \
      retry-recovery-flow \
      cancelled-or-blocked-run \
      terminal-report-evidence \
      projection-readback-surface; do
      _p041_cap_idx=$((_p041_cap_idx + 1))
      echo "[INFO] [${_p041_cap_idx}/7] validate-capture ${fixture_id}"
      P041_STEP_FIXTURE="$fixture_id" \
      P041_COMMAND_DEADLINE_SECONDS="$P041_REPLAY_DEADLINE_SECONDS" \
        p041_supervised_run "$ROOT_DIR/scripts/parity/capture-golden-run.sh" "$fixture_id" --validate || exit $?
      echo "[PASS] [${_p041_cap_idx}/7] validate-capture ${fixture_id}"
    done
    (
      cd "$ROOT_DIR/control-plane"
      # Capture git provenance once before any replay work begins (Section 6.2/6.3).
      # Exported as P041_GIT_* env vars so cargo test can embed the same provenance
      # in per-fixture server-replay.json and behavioral-diff-report.json artifacts.
      if ! _p041_commit=$(git rev-parse HEAD 2>/dev/null); then
        echo "[FAIL] proposal-041: unable to capture git HEAD provenance" >&2
        exit 1
      fi
      if ! _p041_tree=$(git rev-parse 'HEAD^{tree}' 2>/dev/null); then
        echo "[FAIL] proposal-041: unable to capture git tree provenance" >&2
        exit 1
      fi
      if ! _p041_status=$(git status --porcelain=v1 --untracked-files=all 2>/dev/null); then
        echo "[FAIL] proposal-041: unable to capture git status snapshot" >&2
        exit 1
      fi
      _p041_clean=$([ -z "$_p041_status" ] && echo true || echo false)
      _p041_line_count=$(printf '%s' "$_p041_status" | awk 'NF { count += 1 } END { print count + 0 }')
      # sha256: prefer shasum (macOS), fall back to sha256sum (Linux)
      if _p041_sha256=$(printf '%s' "$_p041_status" | shasum -a 256 2>/dev/null | cut -d' ' -f1); then
        :
      elif _p041_sha256=$(printf '%s' "$_p041_status" | sha256sum 2>/dev/null | cut -d' ' -f1); then
        :
      else
        echo "[FAIL] proposal-041: unable to hash git status snapshot" >&2
        exit 1
      fi
      if [ -z "$_p041_commit" ] || [ -z "$_p041_tree" ] || [ -z "$_p041_sha256" ]; then
        echo "[FAIL] proposal-041: captured git provenance is incomplete" >&2
        exit 1
      fi
      export P041_GIT_COMMIT_SHA="$_p041_commit"
      export P041_GIT_TREE_ID="$_p041_tree"
      export P041_GIT_TREE_CLEAN="$_p041_clean"
      export P041_GIT_STATUS_SNAPSHOT_LINE_COUNT="$_p041_line_count"
      export P041_GIT_STATUS_SNAPSHOT_SHA256="$_p041_sha256"
      # Generate a unique publication_generation_id for this gate run.
      # Exported so all cargo test binaries embed the same generation ID in their
      # artifacts (server-replay.json, behavioral-diff-report.json, row/detail).
      _p041_gen_ts=$(date -u '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null || echo "ts-unknown")
      _p041_gen_rand=$(od -vAn -N4 -tx4 /dev/urandom 2>/dev/null | tr -d ' \n' | cut -c1-8 \
                       || printf '%08x' $((RANDOM * RANDOM % 0xffffffff)))
      export P041_PUBLICATION_GENERATION_ID="p041-${_p041_gen_ts}-${_p041_gen_rand}"
      echo "[INFO] p041 generation ${P041_PUBLICATION_GENERATION_ID}"
      p041_prefixed_run python3 - <<'PY' &&
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

generation_id = os.environ["P041_PUBLICATION_GENERATION_ID"]
commit_sha = os.environ["P041_GIT_COMMIT_SHA"]
tree_id = os.environ["P041_GIT_TREE_ID"]
tree_clean = os.environ["P041_GIT_TREE_CLEAN"] == "true"
status_sha = os.environ["P041_GIT_STATUS_SNAPSHOT_SHA256"]
status_lines = int(os.environ["P041_GIT_STATUS_SNAPSHOT_LINE_COUNT"])
now_ms = int(time.time() * 1000)
now_iso = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())

parity_root = Path("target/parity")
control_root = Path("target/parity-control")
current_root = parity_root / "publication/current"
generation_root = parity_root / "publication/generations" / generation_id

# Symlink boundary hardening (SEC-P041-003): reject before any mkdir/write if
# target, parity_root, or control_root is a symlink or resolves outside
# control-plane/target/. This keeps publication writes and pruning from escaping
# the expected tree.
_target_anchor = Path("target").resolve()
def _validate_p041_target_boundary(_check_path: Path, _label: str) -> None:
    if Path("target").is_symlink():
        raise SystemExit(
            "proposal-041: target is a symlink; refusing to write parity artifacts "
            "through a redirected root (SEC-P041-003)."
        )
    if _check_path.is_symlink():
        raise SystemExit(
            f"proposal-041: {_label} is a symlink; refusing to write parity artifacts "
            f"to a redirected root (SEC-P041-003). Remove the symlink and rerun."
        )
    _resolved_check = _check_path.resolve()
    if not str(_resolved_check).startswith(str(_target_anchor)):
        raise SystemExit(
            f"proposal-041: {_label} resolves to {_resolved_check}, which is outside "
            f"control-plane/target/; refusing to write (SEC-P041-003)."
        )

for _check_path, _label in (
    (parity_root, "target/parity"),
    (control_root, "target/parity-control"),
    (current_root, "target/parity/publication/current"),
    (generation_root, "target/parity/publication/generations/<generation>"),
):
    _validate_p041_target_boundary(_check_path, _label)

sys.path.insert(0, os.environ["CHAINWORKS_P041_HELPERS"])
import p041_control

for root in (parity_root, control_root, current_root, generation_root):
    root.mkdir(parents=True, exist_ok=True)
for root in (parity_root, control_root):
    p041_control.init_root(root)

def _get_process_birth_unix_ms(pid: int):
    return p041_control.process_birth(pid)

def atomic_json(path, value):
    _validate_p041_target_boundary(path.parent, f"{path.parent}")
    p041_control.atomic_json(path, value)

provenance = {
    "commit_sha": commit_sha,
    "tree_id": tree_id,
    "tree_clean": tree_clean,
    "status_snapshot_sha256": status_sha,
    "status_snapshot_line_count": status_lines,
    "generated_at": now_iso,
    "gate": "./scripts/test-gate.sh proposal-041",
}
detail, row = p041_control.pre_cleanup_publication(generation_id, provenance)

def _publish_blocked_manual_recovery(reason: str) -> None:
    """Publish blocked_manual_recovery runtime row+detail to current/ before an early exit.

    Proposal Section 6.3 requires the CLI and runtime detail artifact to surface the
    unresolved owner state so downstream consumers (p031-thin-ui-gate.py) do not continue
    trusting stale current/ artifacts as if they were authoritative.
    """
    _mr_detail = dict(detail)
    _mr_detail["overall_status"] = "blocked_manual_recovery"
    _mr_detail["publication_state"] = "diagnostic_blocked"
    _mr_detail["blocking_reasons"] = [reason]
    _mr_row = dict(row)
    _mr_row["validation_status"] = "blocked_manual_recovery"
    _mr_row["publication_state"] = "diagnostic_blocked"
    try:
        atomic_json(current_root / "p031-p041-parity-evidence.json", _mr_detail)
        atomic_json(current_root / "p031-phase-0-manifest-row.json", _mr_row)
    except OSError as _pub_err:
        print(f"[WARN] proposal-041: unable to publish blocked_manual_recovery artifacts: {_pub_err}")

# Reclaim check: inspect existing lease and reclaim-marker before proceeding.
# Implements proposal Section 6.3 reclaim matrix (Cases A/B/C/D).
_reclaim_marker_path = control_root / "reclaim-marker.json"
_existing_lease_path = control_root / "lease.json"
_release_marker_path = control_root / "release-marker.json"
_deadline_ms = int(os.environ.get("P041_GATE_DEADLINE_UNIX_MS", "0") or 0)

def _remaining_deadline_ms() -> int:
    if _deadline_ms <= 0:
        return 120_000
    return max(0, _deadline_ms - int(time.time() * 1000))

def _freshness_window_ms() -> int:
    remaining = _remaining_deadline_ms()
    if remaining <= 0:
        return 1_000
    return max(1_000, min(120_000, remaining // 4))

def _pgid_has_observable_descendants(pgid: int, owner_pid: int = 0) -> bool:
    if pgid <= 0:
        return False
    try:
        out = subprocess.check_output(
            ["ps", "-axo", "pid=,pgid="],
            stderr=subprocess.DEVNULL,
            text=True,
        )
    except Exception:
        return True
    own_pid = os.getpid()
    for line in out.splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        try:
            pid = int(parts[0])
            proc_pgid = int(parts[1])
        except ValueError:
            continue
        if proc_pgid == pgid and pid not in {own_pid, owner_pid}:
            return True
    return False

def _preserved_generation_root(gen_id: str):
    candidate = Path("target/parity/publication/generations") / gen_id
    return str(candidate) if candidate.exists() else None

def _write_reclaim_marker(abandoned_lease, overall_status, observation_count, freshness_window_ms,
                          missing_pgid_metadata, observable_descendants, diagnostic_message):
    old_gen = abandoned_lease.get("publication_generation_id", "unknown")
    owner = dict(abandoned_lease)
    for key in ("pid", "process_birth_unix_ms", "pgid", "heartbeat_unix_ms", "control_sequence"):
        owner[key] = int(abandoned_lease.get(key, 0) or 0)
    owner.update(hostname=abandoned_lease.get("hostname", "unknown"), publication_generation_id=old_gen)
    marker = p041_control.reclaim_marker(owner, overall_status, _preserved_generation_root(old_gen),
                                        observation_count, freshness_window_ms, missing_pgid_metadata,
                                        observable_descendants, diagnostic_message)
    atomic_json(_reclaim_marker_path, marker)

if _reclaim_marker_path.exists():
    try:
        _rm = json.loads(_reclaim_marker_path.read_text())
        if _rm.get("overall_status") == "blocked_manual_recovery":
            # Publish blocked_manual_recovery to current/ so downstream consumers see the
            # real state rather than stale artifacts from the last completed run.
            _publish_blocked_manual_recovery("blocked_manual_recovery_reclaim_marker_present")
            print(
                f"[FAIL] proposal-041: found blocked_manual_recovery reclaim marker "
                f"at {_reclaim_marker_path}. Manual recovery required before rerun. "
                f"Inspect: abandoned_generation_id={_rm.get('abandoned_generation_id')} "
                f"owner_pid={_rm.get('owner_pid')} "
                f"preserved_generation_root={_rm.get('preserved_generation_root')}",
                file=sys.stderr,
            )
            raise SystemExit(
                "proposal-041: blocked_manual_recovery; remove reclaim-marker.json "
                "after resolving the stale owner"
            )
        # reclaim_allowed or unknown status: proceed (existing reclaim was documented)
    except (json.JSONDecodeError, OSError) as _reclaim_err:
        # Unreadable reclaim marker — fail closed per Section 6.3.
        _publish_blocked_manual_recovery("unreadable_reclaim_marker")
        print(
            f"[FAIL] proposal-041: reclaim-marker.json exists but is unreadable "
            f"({_reclaim_err}). Remove or repair {_reclaim_marker_path} before retrying.",
            file=sys.stderr,
        )
        raise SystemExit(
            "proposal-041: unreadable reclaim-marker.json; fail-closed "
            "(remove and rerun after verifying no active gate processes remain)"
        )

if _existing_lease_path.exists():
    try:
        _old_lease = json.loads(_existing_lease_path.read_text())
        _old_pid = int(_old_lease.get("pid", 0))
        _old_gen = _old_lease.get("publication_generation_id", "unknown")
        _old_birth_ms = int(_old_lease.get("process_birth_unix_ms", 0))
        _old_pgid = int(_old_lease.get("pgid", 0))
        _old_heartbeat_ms = int(_old_lease.get("heartbeat_unix_ms", 0))
        _old_seq = int(_old_lease.get("control_sequence", 0))

        # Check if old owner PID is still alive.
        _pid_alive = False
        if _old_pid:
            try:
                os.kill(_old_pid, 0)
                _pid_alive = True
            except (OSError, ProcessLookupError):
                pass

        if _pid_alive:
            # Verify birth time to distinguish a recycled PID from the original owner.
            _current_birth_ms = _get_process_birth_unix_ms(_old_pid)
            if _current_birth_ms is None:
                _write_reclaim_marker(_old_lease, "blocked_manual_recovery", 1, 0,
                                      _old_pgid <= 0, True, "Native process identity is unavailable.")
                _publish_blocked_manual_recovery("unknown_native_owner_identity")
                raise SystemExit("proposal-041: native owner identity unavailable; fail-closed")
            _birth_matches = (
                _old_birth_ms > 0
                and abs(_old_birth_ms - _current_birth_ms) < 5000
            )
            if _birth_matches:
                _window_ms = _freshness_window_ms()
                time.sleep(_window_ms / 1000.0)
                try:
                    _latest_lease = json.loads(_existing_lease_path.read_text())
                except (json.JSONDecodeError, OSError):
                    _publish_blocked_manual_recovery("unreadable_lease_after_stall_observation")
                    raise SystemExit("proposal-041: lease unreadable after Case A observation")
                _latest_heartbeat = int(_latest_lease.get("heartbeat_unix_ms", 0) or 0)
                _latest_seq = int(_latest_lease.get("control_sequence", 0) or 0)
                if p041_control.owner_stalled(_old_heartbeat_ms, _old_seq, _latest_heartbeat, _latest_seq):
                    _observable = _pgid_has_observable_descendants(_old_pgid, _old_pid)
                    _write_reclaim_marker(
                        _old_lease,
                        "blocked_manual_recovery",
                        2,
                        _window_ms,
                        _old_pgid <= 0,
                        _observable,
                        "Case A2: owner PID alive but heartbeat and control_sequence were unchanged across two observations.",
                    )
                    _publish_blocked_manual_recovery("case_a2_stalled_owner_requires_manual_recovery")
                    print(
                        f"[FAIL] proposal-041: gate owner PID {_old_pid} stalled "
                        f"for {_window_ms}ms (Case A2). Written blocked_manual_recovery "
                        f"marker at {_reclaim_marker_path}.",
                        file=sys.stderr,
                    )
                    raise SystemExit("proposal-041: stalled active gate owner (Case A2); fail-closed")
                # Case A: owner alive but fresh — fail closed as in-progress.
                atomic_json(current_root / "p031-p041-parity-evidence.json", detail)
                atomic_json(current_root / "p031-phase-0-manifest-row.json", row)
                print(
                    f"[FAIL] proposal-041: gate owner PID {_old_pid} is alive and fresh "
                    f"(Case A). Wait for the active run to complete. "
                    f"heartbeat_unix_ms={_latest_heartbeat} control_sequence={_latest_seq}",
                    file=sys.stderr,
                )
                raise SystemExit("proposal-041: active gate owner still running (Case A); fail-closed")
            # PID alive but birth time does not match: OS recycled the PID.
            # Fall through to PID-gone reclaim handling below.
            _pid_alive = False

        # PID is gone or recycled. Apply Cases B/C/D using pgid descendant proof.
        if _old_pgid <= 0:
            _write_reclaim_marker(
                _old_lease,
                "blocked_manual_recovery",
                1,
                0,
                True,
                False,
                "Case B: owner PID gone but process-group metadata is missing; descendant absence cannot be proven.",
            )
            _publish_blocked_manual_recovery("case_b_missing_pgid_metadata")
            print(
                f"[FAIL] proposal-041: previous owner PID {_old_pid} is gone but "
                f"lease for generation {_old_gen} has no pgid metadata (Case B). "
                f"Written blocked_manual_recovery marker at {_reclaim_marker_path}.",
                file=sys.stderr,
            )
            raise SystemExit("proposal-041: missing pgid metadata (Case B); fail-closed")
        _observable_descendants = _pgid_has_observable_descendants(_old_pgid, _old_pid)
        if p041_control.reclaim_decision(False, _old_pgid > 0, not _observable_descendants) != "reclaim_allowed":
            _write_reclaim_marker(
                _old_lease,
                "blocked_manual_recovery",
                1,
                0,
                False,
                True,
                "Case C: owner PID gone but process-group descendants are still observable.",
            )
            _publish_blocked_manual_recovery("case_c_observable_descendants")
            print(
                f"[FAIL] proposal-041: previous owner PID {_old_pid} is gone but "
                f"pgid {_old_pgid} still has observable descendants (Case C).",
                file=sys.stderr,
            )
            raise SystemExit("proposal-041: observable descendants (Case C); fail-closed")
        _write_reclaim_marker(
            _old_lease,
            "reclaim_allowed",
            1,
            0,
            False,
            False,
            "Case D: owner PID gone, pgid metadata present, and descendant absence proven.",
        )
        print(
            f"[INFO] proposal-041: reclaimed generation {_old_gen} "
            f"(Case D: owner PID {_old_pid} gone, pgid {_old_pgid} descendant absence proven)"
        )

    except SystemExit:
        raise
    except (json.JSONDecodeError, OSError) as _lease_err:
        # Unreadable lease — fail closed per Section 6.3.
        _publish_blocked_manual_recovery("unreadable_lease")
        print(
            f"[FAIL] proposal-041: lease.json exists but is unreadable ({_lease_err}). "
            f"Remove or repair {_existing_lease_path} before retrying.",
            file=sys.stderr,
        )
        raise SystemExit(
            "proposal-041: unreadable lease.json; fail-closed (remove and rerun)"
        )

own_pid = int(os.environ["P041_GATE_OWNER_PID"])
own_birth_ms = _get_process_birth_unix_ms(own_pid)
if own_birth_ms is None:
    _publish_blocked_manual_recovery("own_native_identity_unavailable")
    raise SystemExit("proposal-041: own native process identity unavailable; fail-closed")
own_pgid = os.getpgrp()
lease = p041_control.lease_record(own_pid, own_birth_ms, socket.gethostname(), commit_sha, tree_id, generation_id)
lease.update(pgid=own_pgid, heartbeat_unix_ms=now_ms, control_sequence=1)

current_step = {
    "schema_version": "parity-control-current-step.v1",
    "generation": generation_id,
    "fixture": None,
    "step": "pre_cleanup_publication",
    "surface": None,
    "mode": "gate",
    "elapsed_ms": 0,
    "heartbeat_unix_ms": now_ms,
}
atomic_json(current_root / "p031-p041-parity-evidence.json", detail)
atomic_json(current_root / "p031-phase-0-manifest-row.json", row)
atomic_json(generation_root / "p031-p041-parity-evidence.json", detail)
atomic_json(generation_root / "p031-phase-0-manifest-row.json", row)
atomic_json(control_root / "lease.json", lease)
atomic_json(control_root / "current-step.json", current_step)
print("[INFO] runtime publication revoked_for_rerun current generation updated")
PY
      echo "[INFO] [phase: prebuild] compiling P041 test binaries before per-fixture deadlines" &&
      p041_update_current_step 'prebuild' '' &&
      p041_update_lease_heartbeat &&
      p041_supervised_run cargo test -p engine --test proposal_041_parity --no-run &&
      p041_supervised_run cargo test -p graphql-server --lib --no-run &&
      p041_supervised_run cargo test -p mcp-server --lib --no-run &&
      echo "[INFO] [phase: fixture-inventory] validating all 7 fixture schemas and required elements" &&
      p041_update_current_step 'fixture_inventory' '' &&
      p041_update_lease_heartbeat &&
      p041_supervised_run cargo test -p engine --test proposal_041_parity proposal_041_fixture_inventory_and_schema_contract -- --exact --nocapture &&
      echo "[INFO] [phase: offline-replay] replaying all 7 fixtures into generation-scoped SQLite databases" &&
      p041_run_fixture_phase "offline-replay" "offline_replay" "" "$P041_REPLAY_DEADLINE_SECONDS" \
        cargo test -p engine --test proposal_041_parity proposal_041_offline_replay_emits_behavioral_diff_reports -- --exact --nocapture &&
      echo "[INFO] [phase: shadow-validation] checking live-shadow side-effect policy for all 7 fixtures" &&
      p041_run_fixture_phase "shadow-validation" "shadow_validation" "" "$P041_SHADOW_DEADLINE_SECONDS" \
        cargo test -p engine --test proposal_041_parity proposal_041_shadow_side_effect_policy_is_fail_closed -- --exact --nocapture &&
      echo "[INFO] [phase: graphql-readback] reading back all 7 fixtures through GraphQL parity surface" &&
      p041_run_fixture_phase "graphql-readback" "graphql_readback" "graphql_readback" "$P041_READBACK_DEADLINE_SECONDS" \
        cargo test -p graphql-server --lib proposal_041_graphql_readback_parity_surfaces -- --nocapture &&
      echo "[INFO] [phase: mcp-readback] reading back all 7 fixtures through MCP parity surfaces" &&
      p041_run_fixture_phase "mcp-readback" "mcp_report_readback" "mcp_report_readback" "$P041_READBACK_DEADLINE_SECONDS" \
        cargo test -p mcp-server --lib proposal_041_report_resource_readback_parity_surface -- --nocapture &&
      echo "[INFO] [phase: handoff-artifact] validating P031 handoff artifact contract" &&
      p041_update_lease_heartbeat &&
      p041_supervised_run cargo test -p engine --test proposal_041_parity proposal_041_handoff_artifact_contract_is_ready -- --exact --nocapture &&
      echo "[INFO] [phase: runtime-publication] computing and writing final runtime row and detail artifacts" &&
      p041_update_current_step 'runtime_publication' '' &&
      p041_update_lease_heartbeat &&
      p041_supervised_run cargo test -p engine --test proposal_041_parity proposal_041_runtime_publication_contract_is_valid -- --exact --nocapture &&
      p041_prefixed_run gate_check p041-post-publish
    )
    echo "[PASS] Proposal 041 control-plane gate: ready_same_tree_verified"
    ;;
  proposal-043|p043)
    log "Proposal 043 control-plane gate: GraphQL projection read contract"
    (
      cd "$ROOT_DIR"
      cd control-plane
      CARGO_TARGET_DIR=target/proposal-043-gate cargo test -p graphql-server --lib proposal_043_ -- --test-threads=1 --nocapture
      cd "$ROOT_DIR"
      gate_check p043
    )
    log "Proposal 043 control-plane gate passed"
    ;;
  proposal-031|p031)
    log "Thin UI gate: GraphQL-only inventory/static guard/write-path guide"
    "$0" proposal-043

    python3 "$ROOT_DIR/scripts/p031-thin-ui-gate.py" --repo-root "$ROOT_DIR"

    (
      cd "$ROOT_DIR/control-plane"
      CARGO_TARGET_DIR=target/proposal-031-gate cargo test -p graphql-server --lib proposal_031_ -- --test-threads=1 --nocapture
      CARGO_TARGET_DIR=target/proposal-031-gate cargo test -p graphql-server --test proposal_031_authorization -- --test-threads=1 --nocapture
    )

    (
      cd "$ROOT_DIR"
      gate_check p031
    )
    log "Thin UI gate passed"
    ;;
  proposal-072|p072)
    log "UI action boundary gate: approval-only GraphQL UI mutation boundary"
    "$0" proposal-031

    run_targeted_tests "proposal-072-swift" \
      "Chainworks ForgeTests/Proposal031ThinGraphQLReadBoundaryTests"

    (
      cd "$ROOT_DIR/control-plane"
      CARGO_TARGET_DIR=target/proposal-072-gate cargo test -p domain operator_action_routing -- --nocapture
      CARGO_TARGET_DIR=target/proposal-072-gate cargo test -p auth v2_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-072-gate cargo test -p auth is_mutation_allowed_by_surface_policy_checks -- --nocapture
      CARGO_TARGET_DIR=target/proposal-072-gate cargo test -p graphql-server approve_approval -- --test-threads=1 --nocapture
      CARGO_TARGET_DIR=target/proposal-072-gate cargo test -p graphql-server reject_approval -- --test-threads=1 --nocapture
      CARGO_TARGET_DIR=target/proposal-072-gate cargo test -p graphql-server ui_principals_denied_non_approval_mutations -- --test-threads=1 --nocapture
      CARGO_TARGET_DIR=target/proposal-072-gate cargo test -p graphql-server legacy_default_operator_denied_non_approval_mutations -- --test-threads=1 --nocapture
      CARGO_TARGET_DIR=target/proposal-072-gate cargo test -p graphql-server missing_graphql_surface_policy_principals_denied_non_approval_mutations -- --test-threads=1 --nocapture
    )

    (
      cd "$ROOT_DIR"
      gate_check p072
    )

    log "UI action boundary gate passed"
    ;;
  proposal-031-readiness|p031-readiness)
    log "Thin UI readiness gate: closeout evidence"
    "$0" proposal-031

    (
      cd "$ROOT_DIR"
      git ls-files --error-unmatch docs/evidence/p031-runtime/report-payload-live-evidence-2026-04-25.json >/dev/null
      git ls-files --error-unmatch docs/evidence/p031-runtime/p031-runtime-ui-chainworks-restored-db-degraded-sanitized-2026-04-24.png >/dev/null
      gate_check p031-readiness
    )
    log "Thin UI readiness gate passed"
    ;;
  proposal-044|p044)
    log "Proposal 044 control-plane gate: post-approval + N-phase + end-state"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --workspace 2>&1
    )
    log "Proposal 044 control-plane gate passed"
    ;;
  proposal-045|p045)
    log "Proposal 045 control-plane gate: deterministic release operations"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p engine --test integration test_start_run_persists_delivery_configuration_json -- --exact --nocapture &&
      cargo test -p engine --test release -- --nocapture &&
      cargo test -p graphql-server -- --nocapture &&
      cargo test -p mcp-server -- --nocapture
    )
    log "Proposal 045 control-plane gate passed"
    ;;
  proposal-047|p047)
    log "Proposal 047 control-plane gate: Rust workspace test suite"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --workspace 2>&1
    )
    log "Proposal 047 control-plane gate passed"
    ;;
  proposal-048|p048)
    log "Proposal 048 control-plane gate: evidence packs, delivery preflight, and MCP resolution"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p db --test integration proposal_048_persistence_fields_round_trip -- --exact --nocapture &&
      cargo test -p engine --test integration delivery_preflight -- --nocapture &&
      cargo test -p graphql-server --lib delivery_preflight_graphql_readback_tests -- --nocapture &&
      cargo test -p mcp-server --lib delivery_preflight_mcp_readback_tests -- --nocapture &&
      cargo test -p acp --test integration mcp_servers_session_new_serialization_tests -- --exact --nocapture &&
      cargo test -p engine --test integration mcp_resolution_persistence_tests -- --nocapture &&
      cargo test -p engine failed_stage_evidence_packet_tests -- --nocapture &&
      cargo test -p mcp-server --lib reports_failed_stage_evidence_contract_tests -- --nocapture &&
      cargo test -p mcp-server --lib report_resource_decodes_failed_stage_evidence_payload -- --nocapture &&
      cargo test -p graphql-server --lib graphql_start_run_blocked_payload_contract_tests -- --nocapture &&
      cargo test -p graphql-server --lib execution_mcp_truth_contract_tests -- --nocapture &&
      cargo test -p mcp-server --lib reports_mcp_resolution_truth_tests -- --nocapture &&
      cargo test -p mcp-server --lib report_resource_exposes_mcp_execution_truth -- --nocapture
	    )
	    log "Proposal 048 control-plane gate passed"
	    ;;
	  proposal-049|p049)
    log "Proposal 049 control-plane gate: steward analysis system"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p workflow steward_metadata_contract_tests -- --nocapture &&
      cargo test -p db steward -- --nocapture &&
      cargo test -p daemon steward_runtime_bootstrap_tests -- --nocapture &&
      cargo test -p engine steward -- --nocapture &&
      cargo test -p engine test_start_run_persists_delivery_configuration_json -- --exact --nocapture &&
      cargo test -p graphql-server steward_graphql -- --nocapture &&
      cargo test -p mcp-server steward_mcp -- --nocapture
    )
    log "Proposal 049 control-plane gate passed"
    ;;
  proposal-050|p050)
    log "Proposal 050 control-plane gate: per-run workspace isolation"
    (
      cd "$ROOT_DIR/control-plane"
      export CARGO_TARGET_DIR=target/proposal-050-gate
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
      # Focused P050 proof inventory
      cargo test -p engine --test integration test_resolve_path_template_uses_run_meta_root -- --exact --nocapture &&
      cargo test -p engine --test integration test_resolve_path_template_null_meta_root_uses_template_default -- --exact --nocapture &&
      cargo test -p engine --test integration test_resolve_path_template_does_not_consult_process_env_for_runs -- --exact --nocapture &&
      cargo test -p engine --test integration test_normalize_path_for_worktree_skips_meta_root_paths -- --exact --nocapture &&
      cargo test -p engine --test integration test_normalize_path_for_worktree_still_normalizes_source_paths -- --exact --nocapture &&
      cargo test -p engine --test integration test_exists_checks_per_run_meta_root -- --exact --nocapture &&
      cargo test -p engine --test integration test_artifact_field_reads_per_run_meta_root -- --exact --nocapture &&
      cargo test -p engine --test integration test_execution_request_carries_chainworks_meta_root -- --exact --nocapture &&
      cargo test -p engine --test integration test_normalize_artifacts_ignores_stale_flat_artifact_root_for_post_p050_runs -- --exact --nocapture &&
      cargo test -p engine --test integration test_normalize_artifacts_uses_run_scoped_source_dir_for_post_p050_runs -- --exact --nocapture &&
      cargo test -p engine --test integration test_normalize_artifacts_preserves_flat_root_fallback_for_null_legacy_runs -- --exact --nocapture &&
      cargo test -p engine --test integration test_mcp_runs_get_exposes_chainworks_meta_root -- --exact --nocapture &&
      cargo test -p engine --test integration test_mcp_runs_list_projection_exposes_chainworks_meta_root -- --exact --nocapture &&
      cargo test -p engine --test integration test_runs_start_does_not_accept_chainworks_meta_root_override -- --exact --nocapture &&
      cargo test -p engine --test integration test_new_run_gets_isolated_meta_root -- --exact --nocapture &&
      cargo test -p engine --test integration test_stale_workspace_artifacts_not_visible_to_new_run -- --exact --nocapture &&
      cargo test -p engine --test integration test_prompt_input_paths_point_to_per_run_meta_root -- --exact --nocapture &&
      cargo test -p engine --test integration test_run_serde_includes_chainworks_meta_root -- --exact --nocapture &&
      cargo test -p engine --lib orchestrator::tests::declared_output_keeps_path_already_resolved_under_post_isolation_meta_root -- --exact --nocapture &&
      cargo test -p engine --lib orchestrator::tests::declared_output_rebases_safe_frozen_legacy_path_into_post_isolation_meta_root -- --exact --nocapture &&
      # GraphQL readback proof (P050 §2f AC-12)
      cargo test -p graphql-server test_graphql_run_exposes_chainworks_meta_root -- --nocapture &&
      # Full workspace regression
      mkdir -p "$ROOT_DIR/reports/test-gates"
      workspace_log="$ROOT_DIR/reports/test-gates/proposal-050-workspace.log"
      printf 'Running P050 full workspace regression; log: %s\n' "$workspace_log"
      : >"$workspace_log"
      for package in domain db acp auth engine graphql-server mcp-server workflow daemon; do
        printf ' [%s]' "$package"
        {
          printf '\n=== cargo test -p %s ===\n' "$package"
          cargo test -p "$package" -- --test-threads=1
        } >>"$workspace_log" 2>&1 || {
          tail -200 "$workspace_log" >&2
          exit 1
        }
      done
      printf '\n'
      if ! grep -q 'test_claude_adapter_receives_chainworks_meta_root_env ... ok' "$workspace_log"; then
        printf 'P050 full workspace regression did not include the Claude CHAINWORKS_META_ROOT env proof\n' >&2
        exit 1
      fi
      printf 'P050 full workspace regression log: %s\n' "$workspace_log"
    )
    log "Proposal 050 control-plane gate passed"
    ;;
  p051-scaffold)
    log "Proposal 051 scaffold gate: shared Xcode MCP bridge pool substrate"
    gate_check p051-scaffold
    (
      cd "$ROOT_DIR/control-plane"
      export CARGO_TARGET_DIR=target/proposal-051-scaffold-gate
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
      cargo test -p workflow --test integration p051_ -- --nocapture &&
      cargo test -p db --test integration proposal_051_xcode_runtime_observation -- --nocapture &&
      cargo test -p acp --test integration brokered_xcode_probe_accepts_http_but_requires_lease_conversion -- --exact --nocapture &&
      cargo test -p acp --test integration xcode_mcp_bridge_pool_ -- --nocapture &&
      cargo test -p acp --test integration runtime_manager_attaches_brokered_xcode_http_lease_before_session_new -- --exact --nocapture &&
      cargo test -p engine --test integration xcode_broker_fail_closed_observation_is_persisted_from_acp_sink -- --exact --nocapture &&
      cargo check -p graphql-server &&
      cargo check -p mcp-server
    )
    log "Proposal 051 scaffold gate passed"
    ;;
  proposal-051|p051)
    log "Proposal 051 gate: shared Xcode MCP bridge pool"
    "$0" p051-scaffold
    (
      cd "$ROOT_DIR/control-plane"
      export CARGO_TARGET_DIR=target/proposal-051-gate
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
      cargo test -p domain --test artifact_contracts -- --nocapture &&
      cargo test -p workflow --test integration p051_ -- --nocapture &&
      cargo test -p db --test integration proposal_051_xcode_runtime_observation -- --nocapture &&
      cargo test -p domain --test xcode_contract -- --nocapture &&
      cargo test -p domain --test xcode_runtime -- --nocapture &&
      cargo test -p acp --lib xcode_target::tests -- --nocapture &&
      cargo test -p acp --lib xcode_broker::tests::headless_ -- --nocapture &&
      cargo test -p acp --lib xcode_headless_host::tests -- --nocapture &&
      cargo test -p engine --test xcode_headless_preparation -- --nocapture &&
      cargo test -p acp --lib xcode_headless_transport::tests -- --nocapture &&
      cargo test -p acp --test xcode_headless_host -- --nocapture &&
      cargo test -p acp --test integration xcode_mcp_bridge_pool_ -- --nocapture &&
      cargo test -p engine --test integration xcode_broker_fail_closed_observation_is_persisted_from_acp_sink -- --exact --nocapture &&
      cargo check -p graphql-server &&
      cargo check -p mcp-server
    )
    run_targeted_tests "proposal-051-swift" \
      "Chainworks ForgeTests/RunTimelineInspectorViewTests" \
      "Chainworks ForgeTests/DaemonLifecycleClientTests"
    log "Proposal 051 gate passed"
    ;;
  proposal-057|p057)
    log "Proposal 057 control-plane gate: canonical artifact contracts and run-state projection"
    mkdir -p "$ROOT_DIR/reports/test-gates"
    log "P057 P037 prerequisite evidence is control-plane-only: failed/partial provider settlement is proved by the P057-local engine degraded-output tests."
    "$0" proposal-043
    "$0" proposal-050
    (
      cd "$ROOT_DIR/control-plane"
      export CARGO_TARGET_DIR=target/proposal-057-gate
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
      cargo test -p domain --test proposal_057_contracts -- --test-threads=1 --nocapture &&
      cargo test -p workflow proposal_057_ -- --test-threads=1 --nocapture &&
      cargo test -p db --test proposal_057_contracts -- --test-threads=1 --nocapture &&
      cargo test -p engine proposal_057_ -- --test-threads=1 --nocapture &&
      cargo test -p graphql-server --test proposal_057_contracts -- --test-threads=1 --nocapture &&
      cargo test -p mcp-server --test proposal_057_contracts -- --test-threads=1 --nocapture
    )
    gate_check p057
    log "Proposal 057 control-plane gate passed"
    ;;
  proposal-053|p053)
    log "Proposal 053 control-plane gate: bounded ACP artifact discovery"
    gate_check p053
    (
      cd "$ROOT_DIR/control-plane"
      export CARGO_TARGET_DIR=target/proposal-053-gate
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
      cargo test -p domain discovery::tests::generated_state_denylist_matches_p053_roots -- --exact --nocapture &&
      cargo test -p domain discovery::tests::proposal_053_operation_recorder_observes_bounded_discovery_without_generated_state_reads -- --exact --nocapture &&
      cargo test -p domain discovery::tests::proposal_053_gate_uses_discovery_filesystem_trait_fake -- --exact --nocapture &&
      cargo test -p domain discovery::tests::proposal_053_operation_recorder_orders_metadata_before_file_read -- --exact --nocapture &&
      cargo test -p domain discovery::tests::expected_output_spec_serializes_p053_policy_fields -- --exact --nocapture &&
      cargo test -p domain bounded_pre_prompt_metadata -- --nocapture &&
      cargo test -p domain proposal_053_bounded_meta_root -- --nocapture &&
      cargo test -p domain proposal_053_legacy_broad_discovery -- --nocapture &&
      cargo test -p db proposal_053_discovery_diagnostics --test proposal_053_discovery_diagnostics -- --nocapture &&
      cargo test -p workflow proposal_053_output_policies -- --nocapture &&
      cargo test -p workflow proposal_053_legacy_broad_discovery_policy -- --nocapture &&
      cargo test -p acp caps_declared_payload_before_settlement -- --nocapture &&
      cargo test -p acp proposal_053_acp_prompt_metadata_uses_discovery_filesystem_fake --lib -- --nocapture &&
      cargo test -p acp test_claude_adapter_keeps_legacy_broad_discovery_disabled_by_default --test integration -- --nocapture &&
      cargo test -p acp test_claude_adapter_executes_subprocess_and_returns_artifacts --test integration -- --nocapture &&
      cargo test -p engine expected_output_specs -- --nocapture &&
      cargo test -p engine direct_file_ref_tests --lib -- --nocapture &&
      cargo test -p engine run_state_output_tests --lib -- --nocapture &&
      cargo test -p engine runtime_invocation_contract_ --lib -- --nocapture &&
      cargo test -p engine proposal_053_must_produce_does_not_accept_unchanged_existing_output --lib -- --nocapture &&
      cargo test -p engine proposal_053_bounded_meta_root_artifact_paths_are_supplemental_only --lib -- --nocapture &&
      cargo test -p engine proposal_053_engine_settlement_uses_discovery_filesystem_fake_for_exact_path --lib -- --nocapture &&
      cargo test -p engine proposal_053_engine_stale_detection_uses_discovery_filesystem_fake --lib -- --nocapture &&
      cargo test -p engine proposal_053_bounded_meta_root_uses_discovery_filesystem_fake --lib -- --nocapture &&
      cargo test -p engine proposal_053_git_manifest_runner -- --nocapture &&
      cargo test -p engine proposal_053_declared_manifest_preserves_agent_authored_file -- --nocapture &&
      cargo test -p engine test_retry_stage_legacy_discovery_override_validation_failure_leaves_no_journal --test integration -- --nocapture &&
      cargo test -p graphql-server proposal_053_agent_execution_projects_discovery_reconciliation_pending --test proposal_058_runtime_facts -- --nocapture &&
      cargo test -p mcp-server proposal_053_reports_get_projects_discovery_reconciliation_pending --test proposal_058_runtime_facts -- --nocapture
    )
    log "Proposal 053 control-plane gate passed"
    ;;
  proposal-058|p058)
    log "Proposal 058 gate: ACP failure classification, escalation schema, readback parity, and governed macOS read surface"
    run_targeted_tests "proposal-058-swift" "Chainworks ForgeTests/Proposal058Tests"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p domain --lib escalation::tests -- --test-threads=1 --nocapture &&
      cargo test -p workflow --lib escalation_policy::tests -- --test-threads=1 --nocapture &&
      cargo test -p domain --test proposal_058_runtime_facts -- --test-threads=1 --nocapture &&
      cargo test -p engine proposal_058 --lib -- --test-threads=1 --nocapture &&
      cargo test -p engine p058_v1_ --lib -- --test-threads=1 --nocapture &&
      cargo test -p db --test proposal_058_runtime_facts -- --test-threads=1 --nocapture &&
      cargo test -p db --test proposal_058_claim_start -- --test-threads=1 --nocapture &&
      cargo test -p engine --test proposal_058_claim_start -- --test-threads=1 --nocapture &&
      cargo test -p engine --test proposal_058_deadline_resume -- --test-threads=1 --nocapture &&
      cargo test -p graphql-server --test proposal_058_runtime_facts -- --test-threads=1 --nocapture &&
      cargo test -p mcp-server --test proposal_058_runtime_facts -- --test-threads=1 --nocapture &&
      cargo test -p engine --test proposal_058_escalation_schema -- --test-threads=1 --nocapture &&
      cargo test -p workflow --test proposal_058_escalation_policy_schema -- --test-threads=1 --nocapture &&
      cargo test -p db proposal_058_required_metric_names_are_declared --lib -- --test-threads=1 --nocapture &&
      cargo test -p mcp-server runs_get_returns_escalation_readback --lib -- --test-threads=1 --nocapture &&
      cargo test -p mcp-server runs_get_escalation_readback_event_payload_json_roundtrip --lib -- --test-threads=1 --nocapture &&
      cargo test -p mcp-server runs_get_agent_principal_receives_summary_only_readback --lib -- --test-threads=1 --nocapture &&
      cargo test -p mcp-server build_escalation_readback_truncates_events_beyond_cap --lib -- --test-threads=1 --nocapture &&
      cargo test -p db payload_json_shape --lib -- --test-threads=1 --nocapture &&
      cargo check -p engine &&
      cargo check -p graphql-server &&
      cargo check -p mcp-server
    )
    gate_check p058
    log "Proposal 058 control-plane gate passed"
    ;;
  proposal-060|p060)
    run_proposal060_all_control_artifacts
    log "Proposal 060 Rust gate: Phase 1 + Phase 2 + Phase 3 focused tests"
    (
      cd "$ROOT_DIR/control-plane"
      export CARGO_TARGET_DIR=target/proposal-060-gate
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
      cargo test -p domain --lib routing -- --test-threads=1 --nocapture
      cargo test -p engine --lib proposal_review_router -- --test-threads=1 --nocapture
      cargo test -p engine --lib command_handler::tests::p060 -- --test-threads=1 --nocapture
      cargo test -p engine --test integration test_start_run_persists_delivery_configuration_json -- --test-threads=1 --nocapture
      cargo test -p engine --test integration p060_legacy_and_shadow_modes_dispatch_fixed_quartet_on_dynamic_workflow -- --test-threads=1 --nocapture
      cargo test -p graphql-server --lib start_run_accepts_delivery_configuration_json -- --test-threads=1 --nocapture
      cargo test -p mcp-server --lib runs_start_persists_delivery_configuration_json -- --test-threads=1 --nocapture
      cargo test -p workflow --test integration p060 -- --test-threads=1 --nocapture
    )
    xcodebuild test -project "$ROOT_DIR/Chainworks Forge.xcodeproj" -scheme "Chainworks Forge" -destination "platform=macOS" -only-testing:"Chainworks ForgeTests/ProposalReviewRoutingTests" CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY=

    # Phase 3 closure guards (audit ARCH/OPS-style).
    # These die before the gate exits if any of the Phase 3 contracts
    # have been removed even if a copycat test still passes structurally.
    log "Verifying P060 Phase 3 closure surfaces..."
    P060_AUTHORIZER_FILE="$ROOT_DIR/control-plane/crates/domain/src/routing.rs"
    P060_ORCHESTRATOR_FILE="$ROOT_DIR/control-plane/crates/engine/src/orchestrator.rs"
    if ! grep -q "RoutingEvidenceProjectionAuthorizer" "$P060_AUTHORIZER_FILE"; then
      die "P060 Phase 3: missing RoutingEvidenceProjectionAuthorizer in domain::routing"
    fi
    if ! grep -q "PrincipalClassDebugRoutingHook" "$P060_AUTHORIZER_FILE"; then
      die "P060 Phase 3: missing PrincipalClassDebugRoutingHook trait in domain::routing"
    fi
    if ! grep -q "CHAINWORKS_OPERATOR_DEBUG_ROUTING_EVIDENCE" "$P060_AUTHORIZER_FILE"; then
      die "P060 Phase 3: authorizer missing CHAINWORKS_OPERATOR_DEBUG_ROUTING_EVIDENCE env gate"
    fi
    if ! grep -q "resolve_effective_routing_mode" "$P060_AUTHORIZER_FILE"; then
      die "P060 Phase 3: missing resolve_effective_routing_mode in domain::routing"
    fi
    if ! grep -q "CHAINWORKS_P060_ROUTING_MODE_OVERRIDE" "$P060_AUTHORIZER_FILE"; then
      die "P060 Phase 3: feature-flag env name CHAINWORKS_P060_ROUTING_MODE_OVERRIDE missing"
    fi
    if ! grep -q "is_shadow" "$P060_ORCHESTRATOR_FILE"; then
      die "P060 Phase 3: orchestrator missing shadow-mode dispatch handling"
    fi
    if ! grep -q "shadow_succeeded\|shadow_failed" "$P060_ORCHESTRATOR_FILE"; then
      die "P060 Phase 3: orchestrator missing shadow_succeeded/shadow_failed RoutingCompleted labels"
    fi
    if ! grep -q "resolve_effective_routing_mode" "$P060_ORCHESTRATOR_FILE"; then
      die "P060 Phase 3: orchestrator does not consult resolve_effective_routing_mode"
    fi
    # Phase 3 closure tests: at least one test name per contract must exist.
    P060_DOMAIN_TEST_PATTERNS=(
      "routing_evidence_projection_authorizer_default_is_redacted"
      "routing_evidence_projection_authorizer_full_preserves_fields"
      "routing_evidence_projection_authorizer_redacts_for_non_operators"
      "routing_evidence_projection_authorizer_grants_operator_with_env"
      "resolve_effective_routing_mode_no_env_returns_per_run_mode"
      "resolve_effective_routing_mode_env_legacy_overrides_dynamic"
      "resolve_effective_routing_mode_env_shadow_overrides_legacy"
      "resolve_effective_routing_mode_unrecognized_env_falls_back_to_per_run"
    )
    for t in "${P060_DOMAIN_TEST_PATTERNS[@]}"; do
      if ! grep -q "$t" "$P060_AUTHORIZER_FILE"; then
        die "P060 Phase 3: closure test '$t' missing from domain::routing tests"
      fi
    done
    log "Proposal 060 gate passed"
    ;;
  proposal-060-baseline|p060-baseline|proposal-060-storage|p060-storage|proposal-060-router-fixtures|p060-router-fixtures|proposal-060-snapshot-inventory|p060-snapshot-inventory|proposal-060-fixed-quartet|p060-fixed-quartet|proposal-060-ticket-map|p060-ticket-map|proposal-060-calibration|p060-calibration)
    run_proposal060_control_artifact_gate "$GATE"
    ;;
  proposal-061|p061)
    log "Proposal 061 control-plane gate: provider normalization and capacity defaults"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p domain "${PROPOSAL_061_TESTS[0]}" -- --nocapture
      cargo test -p workflow proposal_061_catalog --test integration -- --nocapture
      cargo test -p db proposal_061_hot_index_query_plans_use_indexes_at_fixture_scale -- --nocapture
      for test_name in "${PROPOSAL_061_TESTS[@]:1}"; do
        cargo test -p engine "$test_name" -- --nocapture
      done
      cargo test -p graphql-server proposal_061 -- --nocapture
      cargo test -p mcp-server proposal_061 -- --nocapture
    )
    log "Proposal 061 control-plane gate passed"
    ;;
  proposal-064|p064)
    log "Proposal 064 Phase 0 gate: main-sync and knowledge readback contracts"
    gate_check p064
    (
      cd "$ROOT_DIR/control-plane"
      export CARGO_TARGET_DIR=target/proposal-064-gate
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
      cargo test -p domain main_sync -- --nocapture &&
      cargo test -p engine main_sync_fixtures -- --nocapture &&
      cargo test -p mcp-server p064_operator_tools_are_registered_but_hidden_until_modes_enable_runtime -- --nocapture &&
      cargo test -p mcp-server test_mcp_tools_call_denied_returns_method_not_found -- --nocapture &&
      cargo test -p graphql-server proposal_064_run_query_exposes_sync_and_capsule_readback -- --nocapture
    )
    log "Proposal 064 Phase 0 gate passed"
    ;;
  proposal-065|p065)
    log "Proposal 065 control-plane gate: operator retry instruction contract"
    (
      cd "$ROOT_DIR/control-plane"
      # R11 speed-up: per-crate batching
      for spec in "${PROPOSAL_065_TESTS[@]}"; do
        crate="${spec%% *}"
        test_name="${spec#* }"
        log "proposal-065: focused crate=$crate test=$test_name"
        if ! cargo test -p "$crate" "$test_name" -- --nocapture; then
          echo "proposal-065: FAIL — $crate::$test_name returned a non-zero exit"
          exit 1
        fi
      done
    )
    log "Proposal 065 control-plane gate passed"
    ;;
  proposal-066|p066)
    log "Proposal 066 Phase 0 gate: toolchain cache mapping scaffold"

    # T06 — Swift scan guardrail: ToolchainMappingReadAdapter must exist and be the
    # sole owner of toolchain policy decoding. Consumer files must not access
    # .toolchainCachePolicy directly (that field is declared in AgentCatalog.swift
    # and decoded only through ToolchainMappingReadAdapter).
    log "P066 T06: Swift scan — ToolchainMappingReadAdapter ownership guardrail"
    ADAPTER_FILE="$ROOT_DIR/Chainworks Forge/Engine/ToolchainMappingReadAdapter.swift"
    if [ ! -f "$ADAPTER_FILE" ]; then
      die "P066 T06: ToolchainMappingReadAdapter.swift missing — must exist before Phase 1"
    fi
    CONSUMER_FILES=(
      "$ROOT_DIR/Chainworks Forge/Engine/RunPlanCompiler.swift"
      "$ROOT_DIR/Chainworks Forge/Engine/ExecutionService.swift"
      "$ROOT_DIR/Chainworks Forge/Engine/RunReportBuilder.swift"
      "$ROOT_DIR/Chainworks Forge/Engine/RunComparisonService.swift"
    )
    for f in "${CONSUMER_FILES[@]}"; do
      if [ ! -f "$f" ]; then
        die "P066 T06: expected consumer file missing: $f"
      fi
      # Consumer files must not directly access .toolchainCachePolicy on a decoded
      # AgentDefinition outside of ToolchainMappingReadAdapter.swift itself.
      # The pattern to forbid is direct property access like `agent.toolchainCachePolicy`
      # or `.toolchainCachePolicy` in these operator-facing service files.
      if grep -qE '\.toolchainCachePolicy\b' "$f"; then
        die "P066 T06: $f directly accesses .toolchainCachePolicy — route through ToolchainMappingReadAdapter instead"
      fi
    done
    log "P066 T06: Swift scan passed — ToolchainMappingReadAdapter is sole bridge"

    (
      cd "$ROOT_DIR/control-plane"
      log "P066: workflow crate — YAML schema, compatibility gates, snapshot types"
      cargo test -p workflow --test proposal_066_toolchain_cache_policy -- --nocapture

      log "P066: domain crate — toolchain failure kinds"
      cargo test -p domain --lib toolchain:: -- --nocapture

      log "P066: db crate — migration 037 and diagnostics column"
      cargo test -p db --test proposal_066_toolchain_cache_mapping -- --nocapture

      log "P066: graphql-server crate — northbound synthesis (active, disabled, legacy)"
      cargo test -p graphql-server --test proposal_066_toolchain_mapping -- --nocapture

      log "P066: mcp-server crate — northbound synthesis (active, disabled, legacy)"
      cargo test -p mcp-server --test proposal_066_toolchain_mapping -- --nocapture

      log "P066 T17/T18: graphql-server — startupRecoverySummary.toolchainCache and toolchainCacheHousekeepingSummary"
      cargo test -p graphql-server --test proposal_066_cleanup_readbacks -- --nocapture

      log "P066 T22: graphql-server — migration drill (≥10 legacy NULL rows + ≥10 post-migration rows)"
      cargo test -p graphql-server --test proposal_066_migration_drill -- --nocapture

      log "P066 T10/T11/T12/T13: acp crate — toolchain mapper, host-executor rewriting, Go env, lease"
      cargo test -p acp --test proposal_066_toolchain_mapper -- --nocapture

      log "P066 T13: acp crate — per-run Xcode lease unit tests"
      cargo test -p acp --lib toolchain_lease -- --nocapture

      log "P066 T14: engine crate — startup recovery toolchain sweep (Go orphan reclaim + Xcode quarantine)"
      cargo test -p engine --test proposal_066_toolchain_recovery -- --nocapture

      log "P066 T19: engine crate — housekeeping pruning of terminal run-scoped Xcode roots"
      cargo test -p engine --test proposal_066_toolchain_housekeeping -- --nocapture
    )
    log "Proposal 066 Phase 0 gate passed"
    ;;
  proposal-042|p042)
    log "Proposal 042 control-plane gate: Rust focused + Swift focused + workspace regression"
    log "  running ${#PROPOSAL_042_TESTS[@]} focused Rust tests from the §10.2 Layer A inventory"
    log "  Swift focused lane composes with Rust lane per §10.3; release"
    log "  readiness additionally requires proposal-042-packaging on the release host."
    # R11 speed-up: two structural changes keep the gate's contract
    # intact while cutting wall time roughly in half on typical
    # workstations.
    #
    #   1. Per-crate batching. The old loop issued one
    #      `cargo test -p <crate> <name>` per inventory entry (~112
    #      invocations) — each one relinks the test binary for its
    #      crate even when the test itself is a microsecond. We now
    #      group entries by crate and pass every test name to a single
    #      invocation: `cargo test -p <crate> name1 name2 …`. Cargo
    #      OR-combines positional args as filters, so semantics are
    #      identical. The §10.3 strict post-check (every named test
    #      must produce output) runs against the combined log
    #      afterward, so rename/typo/delete still fails the gate.
    #
    #   2. Parallel Swift lane + workspace regression. The focused
    #      Rust loop must finish first (its strict check is the
    #      shape-enforcing layer). Once that completes, `cargo test
    #      --workspace` and `"$0" proposal-042-swift` are launched in
    #      parallel. They use disjoint caches (cargo target/ vs the
    #      Swift gate's `-derivedDataPath`) so file contention is
    #      minimal. Both must succeed for the gate to pass.
    rust_gate_stamp="$(date -u +%Y%m%dT%H%M%SZ)"
    focused_log="${TMP_BASE}/p042-focused-${rust_gate_stamp}.log"
    workspace_log="${TMP_BASE}/p042-workspace-${rust_gate_stamp}.log"
    swift_parallel_log="${TMP_BASE}/p042-swift-parallel-${rust_gate_stamp}.log"
    swift_parallel_exit="${TMP_BASE}/p042-swift-parallel-${rust_gate_stamp}.exit"
    workspace_exit="${TMP_BASE}/p042-workspace-${rust_gate_stamp}.exit"
    mkdir -p "$TMP_BASE"
    : >"$focused_log"

    # R13 diagnostic (see follow-up thread): sharing `control-plane/target`
    # with other agents' `cargo` processes (e.g. Codex running its own
    # proposal gate in the same checkout) produces `rustc` processes that
    # hang at 0% CPU — mid-compile fingerprints collide, the artifact lock
    # stays stale after an external SIGKILL, and subsequent `cargo build`
    # attempts wait indefinitely. The operator's own workaround was a
    # dedicated `CARGO_TARGET_DIR`. We bake that into the gate: every
    # `proposal-042|p042` run uses `target/p042-gate` (matching the
    # `target/proposal-NNN-gate` naming other proposals already use).
    # First run on a fresh host is a cold compile; subsequent runs reuse
    # the cache and stay under ~3 min. Critically, no other agent can
    # pollute this target dir.
    p042_cargo_target="$ROOT_DIR/control-plane/target/p042-gate"
    export CARGO_TARGET_DIR="$p042_cargo_target"
    log "  gate-owned CARGO_TARGET_DIR: $p042_cargo_target"

    # ── 1. Per-crate batched focused run ────────────────────────────
    #
    # Collect unique crate names in first-appearance order without
    # using associative arrays — macOS ships bash 3.2 which does not
    # support `declare -A`. O(n²) here is trivial (≲700 iterations)
    # and keeps the script runnable on unmodified macOS.
    p042_crates=()
    for spec in "${PROPOSAL_042_TESTS[@]}"; do
      c="${spec%% *}"
      already_seen=0
      for existing in "${p042_crates[@]:-}"; do
        if [[ "$existing" == "$c" ]]; then
          already_seen=1
          break
        fi
      done
      if [[ "$already_seen" == "0" ]]; then
        p042_crates+=("$c")
      fi
    done
    (
      cd "$ROOT_DIR/control-plane"
      for crate in "${p042_crates[@]}"; do
        # Gather this crate's tests from the flat inventory. The
        # positional args cargo test accepts are OR-combined filters,
        # so passing all names in one invocation has identical
        # semantics to the old per-test loop — we just pay the
        # relink cost once per crate instead of once per test.
        tests=()
        for spec in "${PROPOSAL_042_TESTS[@]}"; do
          if [[ "${spec%% *}" == "$crate" ]]; then
            tests+=("${spec#* }")
          fi
        done
        log "proposal-042: focused crate=$crate tests=${#tests[@]}"
        # `cargo test` takes at most one positional TESTNAME filter;
        # additional filters go to the test binary AFTER the `--`.
        # libtest treats multiple positional args as OR-combined
        # substring filters, so passing every inventory name in one
        # invocation runs exactly that subset.
        if ! cargo test -p "$crate" -- --nocapture "${tests[@]}" 2>&1 | tee -a "$focused_log"; then
          echo "proposal-042: FAIL — focused cargo test for $crate returned a non-zero exit"
          exit 1
        fi
      done
    ) || exit 1

    # Strict post-check: every inventory entry must have produced a
    # matching `^test …::<name>` output line. Renames/typos/deletions
    # fail the gate here, before the parallel regression launches.
    for spec in "${PROPOSAL_042_TESTS[@]}"; do
      crate="${spec%% *}"
      test_name="${spec#* }"
      if ! grep -E "^test ([A-Za-z0-9_]+::)*${test_name}[[:space:]]" "$focused_log" >/dev/null; then
        echo "proposal-042: FAIL — no test named '$test_name' (crate '$crate') produced output (renamed, deleted, or typo'd?)"
        exit 1
      fi
    done
    log "proposal-042: focused inventory (${#PROPOSAL_042_TESTS[@]} tests across ${#p042_crates[@]} crates) passed"

    # ── 2. Parallel Swift lane + workspace regression ────────────────
    #
    # Launch the workspace regression in the background and the Swift
    # lane in the foreground so the script keeps showing live
    # `xcodebuild` output. `wait` below rendezvous back with the
    # workspace process; both exits must be 0.
    log "proposal-042: launching workspace regression + Swift lane in parallel"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --workspace
    ) >"$workspace_log" 2>&1 &
    workspace_pid=$!

    # Swift lane runs in foreground so the operator sees progress. We
    # capture its exit status into an adjacent file.
    if "$0" proposal-042-swift 2>&1 | tee "$swift_parallel_log"; then
      echo 0 >"$swift_parallel_exit"
    else
      echo 1 >"$swift_parallel_exit"
    fi

    # Rendezvous with workspace regression.
    if wait "$workspace_pid"; then
      echo 0 >"$workspace_exit"
    else
      echo 1 >"$workspace_exit"
    fi

    swift_rc="$(cat "$swift_parallel_exit")"
    ws_rc="$(cat "$workspace_exit")"
    if [[ "$ws_rc" != "0" ]]; then
      echo "proposal-042: FAIL — cargo test --workspace exited $ws_rc"
      echo "  workspace log tail:"
      tail -30 "$workspace_log"
      exit 1
    fi
    if [[ "$swift_rc" != "0" ]]; then
      echo "proposal-042: FAIL — proposal-042-swift exited $swift_rc"
      echo "  swift lane log tail:"
      tail -30 "$swift_parallel_log"
      exit 1
    fi
    log "Proposal 042 control-plane gate passed"
    ;;
  proposal-042-swift|p042-swift)
    # P042 Swift-side focused lane: runs the three XCTest suites that
    # cover `DaemonLifecycleClient`, `DiagnosticsBundle`, and the
    # packaged-binary presence check. Requires Xcode + the `Chainworks
    # Forge` scheme. `PackagedBinaryTests` skips on dev builds; run it
    # under the Release configuration as part of the packaging lane.
    #
    # R10 READY-002: use a gate-owned `-derivedDataPath` so a
    # concurrent Xcode.app session or cargo process can't lock the
    # shared `Chainworks_Forge-*` DerivedData and spoil the build.
    # The directory is stamped with a timestamp so successive gate
    # runs don't trample each other either.
    log "Proposal 042 Swift gate: DaemonLifecycleClient + DiagnosticsBundle + PackagedBinary"
    swift_gate_stamp="$(date -u +%Y%m%dT%H%M%SZ)"
    swift_gate_derived_data="${GATE_SCRATCH}/p042-swift-${swift_gate_stamp}-DerivedData"
    swift_signing_args=()
    while IFS= read -r -d '' arg; do
      swift_signing_args+=("$arg")
    done < <(append_xcodebuild_signing_args "proposal-042-swift" "0")
    mkdir -p "$swift_gate_derived_data"
    log "  gate-owned DerivedData: $swift_gate_derived_data"
    (
      cd "$ROOT_DIR"
      xcodebuild test \
        -scheme "Chainworks Forge" \
        -destination 'platform=macOS,arch=arm64' \
        -configuration Debug \
        -derivedDataPath "$swift_gate_derived_data" \
        -resultBundlePath "$TMP_BASE/p042-swift-${swift_gate_stamp}.xcresult" \
        ${swift_signing_args[@]+"${swift_signing_args[@]}"} \
        -only-testing:"Chainworks ForgeTests/DaemonLifecycleClientTests" \
        -only-testing:"Chainworks ForgeTests/DiagnosticsBundleTests" \
        -only-testing:"Chainworks ForgeTests/PackagedBinaryTests" \
        -only-testing:"Chainworks ForgeTests/SupervisorTests" \
        -only-testing:"Chainworks ForgeTests/CrashBudgetResetTests" \
        2>&1
    )
    log "Proposal 042 Swift gate passed"
    ;;
  proposal-042-packaging|p042-packaging)
    # P042 §10.5 release-host lane. Implements the proposal's full
    # packaging scope (R11 READY-002 / REQ-017): build the Release
    # archive if one is not supplied, export it, validate signing /
    # authority / notarization / Gatekeeper, verify the Team ID
    # matches the release-host-owned allow list, and run a
    # launch-to-Ready proof on the packaged daemon. Each run writes an
    # evidence log under `docs/evidence/042-local-daemon-lifecycle/`
    # so a release can be audited after the fact.
    #
    # Safety interlock: the lane refuses to run unless the release
    # host explicitly opts in via `scripts/packaging.env` (see
    # `scripts/packaging.env.example` for the template). A developer
    # workstation that runs `./scripts/test-gate.sh proposal-042-packaging`
    # gets a clear "not on a release host" message and exit 2.
    packaging_env_file="$ROOT_DIR/scripts/packaging.env"
    if [[ ! -f "$packaging_env_file" ]]; then
      log "proposal-042-packaging: not on a release host"
      log "  scripts/packaging.env is missing. Copy scripts/packaging.env.example"
      log "  to scripts/packaging.env on the release host and fill in the"
      log "  P042_EXPECTED_TEAM_ID + notarization credentials."
      log "  On a developer workstation this is expected; run proposal-042"
      log "  for the Rust-side contract instead."
      exit 2
    fi
    # shellcheck disable=SC1090
    set -a
    . "$packaging_env_file"
    set +a
    if [[ "${P042_PACKAGING_RELEASE_HOST:-}" != "1" ]]; then
      log "proposal-042-packaging: not on a release host"
      log "  P042_PACKAGING_RELEASE_HOST must be '1' in scripts/packaging.env."
      exit 2
    fi
    if [[ -z "${P042_EXPECTED_TEAM_ID:-}" ]]; then
      echo "proposal-042-packaging: FAIL — P042_EXPECTED_TEAM_ID missing from packaging.env"
      exit 1
    fi

    evidence_dir="$ROOT_DIR/docs/evidence/042-local-daemon-lifecycle"
    mkdir -p "$evidence_dir"
    evidence_stamp="$(date -u +%Y%m%dT%H%M%SZ)"
    evidence_log="$evidence_dir/release-gate-${evidence_stamp}.log"
    log "proposal-042-packaging: writing evidence to $evidence_log"
    {
      echo "P042 §10.5 release packaging evidence"
      echo "timestamp_utc=$evidence_stamp"
      echo "git_sha=$(git -C "$ROOT_DIR" rev-parse HEAD 2>/dev/null || echo unknown)"
      echo "expected_team_id=${P042_EXPECTED_TEAM_ID}"
    } >"$evidence_log"

    # ── 1. Build + export the Release archive (unless supplied) ────────
    bundle="${P042_SIGNED_APP_BUNDLE:-}"
    if [[ -z "$bundle" ]]; then
      log "proposal-042-packaging: archiving fresh Release build"
      archive_stamp="${TMP_BASE}/p042-packaging-${evidence_stamp}"
      archive_path="${archive_stamp}/Chainworks Forge.xcarchive"
      export_dir="${archive_stamp}/Export"
      export_opts="${archive_stamp}/ExportOptions.plist"
      mkdir -p "$archive_stamp"
      cat >"$export_opts" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>developer-id</string>
  <key>teamID</key><string>${P042_EXPECTED_TEAM_ID%%,*}</string>
  <key>signingStyle</key><string>manual</string>
</dict>
</plist>
PLIST
      {
        echo ""
        echo "=== archive ==="
        /usr/bin/xcodebuild archive \
          -project "$PROJECT_PATH" \
          -scheme "$SCHEME_NAME" \
          -configuration Release \
          -derivedDataPath "$GATE_SCRATCH/packaging-DerivedData" \
          -archivePath "$archive_path" 2>&1
        echo ""
        echo "=== exportArchive ==="
        /usr/bin/xcodebuild -exportArchive \
          -archivePath "$archive_path" \
          -exportPath "$export_dir" \
          -exportOptionsPlist "$export_opts" 2>&1
      } >>"$evidence_log" 2>&1
      bundle="$export_dir/Chainworks Forge.app"
      if [[ ! -d "$bundle" ]]; then
        echo "proposal-042-packaging: FAIL — export did not produce .app bundle at $bundle" | tee -a "$evidence_log"
        exit 1
      fi
    else
      echo "using pre-supplied bundle=$bundle" >>"$evidence_log"
    fi
    daemon_bin="$bundle/Contents/MacOS/chainworks-forge-daemon"
    if [[ ! -x "$daemon_bin" ]]; then
      echo "proposal-042-packaging: FAIL — embedded daemon binary missing or not executable: $daemon_bin" | tee -a "$evidence_log"
      exit 1
    fi
    daemon_catalog="$bundle/Contents/Resources/agents.yaml"
    if [[ ! -f "$daemon_catalog" ]]; then
      echo "proposal-042-packaging: FAIL — embedded daemon agent catalog missing: $daemon_catalog" | tee -a "$evidence_log"
      exit 1
    fi

    # ── 2. Code signing + authority match ─────────────────────────────
    log "proposal-042-packaging: verifying bundle $bundle"
    {
      echo ""
      echo "=== codesign --verify --deep --strict (app) ==="
      /usr/bin/codesign --verify --deep --strict --verbose=4 "$bundle" 2>&1 || true
      echo ""
      echo "=== codesign -dvvv (app) ==="
      /usr/bin/codesign -dvvv "$bundle" 2>&1 || true
      echo ""
      echo "=== codesign -dvvv (daemon) ==="
      /usr/bin/codesign -dvvv "$daemon_bin" 2>&1 || true
    } >>"$evidence_log" 2>&1
    if ! /usr/bin/codesign --verify --deep --strict "$bundle"; then
      echo "proposal-042-packaging: FAIL — codesign --verify --deep --strict rejected the bundle" | tee -a "$evidence_log"
      exit 1
    fi
    app_authority="$(/usr/bin/codesign -dvvv "$bundle" 2>&1 | grep -E '^Authority=Developer ID Application' | head -1)"
    daemon_authority="$(/usr/bin/codesign -dvvv "$daemon_bin" 2>&1 | grep -E '^Authority=Developer ID Application' | head -1)"
    if [[ -z "$app_authority" ]]; then
      echo "proposal-042-packaging: FAIL — app bundle lacks Developer ID Application authority" | tee -a "$evidence_log"
      exit 1
    fi
    if [[ "$app_authority" != "$daemon_authority" ]]; then
      echo "proposal-042-packaging: FAIL — embedded daemon authority differs from app bundle" | tee -a "$evidence_log"
      printf "  app:    %s\n  daemon: %s\n" "$app_authority" "$daemon_authority" | tee -a "$evidence_log"
      exit 1
    fi

    # ── 3. Team ID allow-list match ───────────────────────────────────
    actual_team_id="$(/usr/bin/codesign -dvvv "$bundle" 2>&1 | awk -F'=' '/^TeamIdentifier=/ { print $2 }' | head -1)"
    echo "actual_team_id=$actual_team_id" >>"$evidence_log"
    if [[ -z "$actual_team_id" ]]; then
      echo "proposal-042-packaging: FAIL — could not read TeamIdentifier from signed bundle" | tee -a "$evidence_log"
      exit 1
    fi
    IFS=',' read -ra allowed_ids <<<"$P042_EXPECTED_TEAM_ID"
    team_id_ok=0
    for allowed in "${allowed_ids[@]}"; do
      if [[ "$actual_team_id" == "$allowed" ]]; then
        team_id_ok=1
        break
      fi
    done
    if [[ "$team_id_ok" != "1" ]]; then
      echo "proposal-042-packaging: FAIL — actual Team ID '$actual_team_id' not in P042_EXPECTED_TEAM_ID='$P042_EXPECTED_TEAM_ID'" | tee -a "$evidence_log"
      exit 1
    fi

    # ── 4. Notarization + Gatekeeper ──────────────────────────────────
    if ! /usr/bin/stapler validate "$bundle" >>"$evidence_log" 2>&1; then
      echo "proposal-042-packaging: FAIL — notarization staple missing or invalid" | tee -a "$evidence_log"
      exit 1
    fi
    if ! /usr/sbin/spctl --assess --type execute --verbose=4 "$bundle" >>"$evidence_log" 2>&1; then
      echo "proposal-042-packaging: FAIL — Gatekeeper rejected the bundle" | tee -a "$evidence_log"
      exit 1
    fi
    # Fetch notarization log if a submission id was supplied.
    if [[ -n "${P042_NOTARIZATION_SUBMISSION_ID:-}" \
       && -n "${P042_NOTARIZATION_APPLE_ID:-}" \
       && -n "${P042_NOTARIZATION_TEAM_ID:-}" \
       && -n "${P042_NOTARIZATION_PASSWORD_KEYCHAIN_PROFILE:-}" ]]; then
      {
        echo ""
        echo "=== notarytool log ==="
        /usr/bin/xcrun notarytool log "$P042_NOTARIZATION_SUBMISSION_ID" \
          --apple-id "$P042_NOTARIZATION_APPLE_ID" \
          --team-id "$P042_NOTARIZATION_TEAM_ID" \
          --keychain-profile "$P042_NOTARIZATION_PASSWORD_KEYCHAIN_PROFILE" 2>&1 || true
      } >>"$evidence_log" 2>&1
    fi

    # ── 5. Launch-to-Ready proof ──────────────────────────────────────
    # Spawn the packaged app, wait for the daemon to bind and report
    # `state == ready`, then terminate cleanly. A stalled Ready window
    # is the most common real-world ship blocker — the unit tests
    # prove the lifecycle types, this step proves the packaged daemon
    # actually reaches Ready end-to-end.
    log "proposal-042-packaging: launch-to-Ready proof"
    port_file="$HOME/Library/Application Support/Chainworks Forge/daemon.port"
    # Remove any stale port file so we can tell this run apart from a
    # previous sessions' residue.
    rm -f "$port_file"
    /usr/bin/open -a "$bundle"
    launched_at=$(date +%s)
    port=""
    for _ in $(seq 1 60); do
      if [[ -f "$port_file" ]]; then
        port="$(tr -d '[:space:]' <"$port_file")"
        break
      fi
      sleep 1
    done
    if [[ -z "$port" ]]; then
      echo "proposal-042-packaging: FAIL — daemon.port never appeared within 60s of app launch" | tee -a "$evidence_log"
      /usr/bin/osascript -e 'tell application "Chainworks Forge" to quit' >/dev/null 2>&1 || true
      exit 1
    fi
    echo "daemon_port=$port" >>"$evidence_log"
    ready_ok=0
    for _ in $(seq 1 30); do
      health="$(/usr/bin/curl -sf "http://127.0.0.1:${port}/health" || true)"
      if [[ "$health" == *'"state":"ready"'* ]] || [[ "$health" == *'"ready":true'* ]]; then
        ready_ok=1
        break
      fi
      sleep 1
    done
    echo "health_response=${health:-<empty>}" >>"$evidence_log"
    /usr/bin/osascript -e 'tell application "Chainworks Forge" to quit' >/dev/null 2>&1 || true
    if [[ "$ready_ok" != "1" ]]; then
      echo "proposal-042-packaging: FAIL — daemon did not reach state=ready within 30s" | tee -a "$evidence_log"
      exit 1
    fi
    launch_elapsed=$(( $(date +%s) - launched_at ))
    echo "launch_to_ready_elapsed_seconds=$launch_elapsed" >>"$evidence_log"

    echo "OVERALL=PASS" >>"$evidence_log"
    log "proposal-042-packaging: signing + Team ID + notarization + Gatekeeper + launch-to-Ready checks passed"
    log "proposal-042-packaging: evidence written to $evidence_log"
    ;;
  proposal-054|p054)
    log "Proposal 054 gate: implementation completeness and handoff contract"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p domain --test artifact_contracts -- --nocapture &&
      cargo test -p db --test integration artifact_contract_summary -- --nocapture &&
      cargo test -p db --test integration v1_fallback_retirement_check -- --nocapture &&
      cargo test -p workflow --test integration p054 -- --nocapture &&
      cargo test -p engine contracts::tests::validate_output_rejects_invalid_nested_v2_self_assessment_fields --lib -- --nocapture &&
      cargo test -p engine --test integration test_invoke_agent_imports_implementation_self_assessment_summary -- --exact --nocapture &&
      cargo test -p engine --test integration blocked_implementation_assessment_synthesizes_release_hold_review_summary -- --exact --nocapture &&
      cargo test -p graphql-server run_query_exposes_implementation_self_assessment_summary -- --nocapture &&
      cargo test -p mcp-server runs_get_returns_implementation_self_assessment_summary -- --nocapture &&
      cargo test -p mcp-server runs_get_includes_implementation_self_assessment_summary -- --nocapture
    )
    run_targeted_tests "proposal-054" "${PROPOSAL_054_SWIFT_TESTS[@]}"
    log "Proposal 054 gate passed"
    ;;
  proposal-075|p075)
    log "Proposal 075 gate: local persistence write budget, evidence spooling, and fail-closed registry"
    materialize_historical_migrations

    log "P075: db crate persistence contract tests (write_class, writer, allowlist, registry, spool refs)"
    (
      cd "$ROOT_DIR/control-plane"

      log "P075: write_class types — WriteClass, WriteOperation, WriteResult, SpoolWriteOutcome"
      cargo test -p db write_class:: -- --nocapture

      log "P075: writer — DbWriter constants, lane order, bounded executor, coalescing, shutdown"
      cargo test -p db writer:: -- --nocapture

      log "P075: bypass_allowlist — parser, expiry, canonical file"
      cargo test -p db bypass_allowlist:: -- --nocapture

      log "P075: operation_registry — parser, validation, canonical file"
      cargo test -p db operation_registry:: -- --nocapture

      log "P075: evidence_spool_refs — migration + repo round-trips, CHECK constraints"
      cargo test -p db repos::evidence_spool_refs:: -- --nocapture

      log "P075: db crate full regression (all db tests must pass)"
      cargo test -p db -- --nocapture

      log "P075: production Class B projections use coalescing and Class D telemetry exposes drop counters"
      cargo test -p db p075_projection_rebuild_uses_production_class_b_coalescing --test integration -- --nocapture
      cargo test -p db class_d_telemetry_drop_counter_is_observable_via_storage_health --test proposal_075_dbwriter -- --nocapture
      cargo test -p db class_d_rollup_producer_persists_bounded_snapshot_and_purges_retention --test proposal_075_dbwriter -- --nocapture
      cargo test -p db class_d_duplicate_window_rollups_merge_counters_and_max_gauges --test proposal_075_dbwriter -- --nocapture

      log "P075: engine producer adoption — failed-stage evidence spools full packet and stores compact SQLite pointer"
      cargo test -p engine failed_stage_evidence_packet_tests -- --nocapture

      log "P075: daemon startup orphan sweep wiring"
      cargo test -p daemon storage_startup -- --nocapture

      log "P075: GraphQL typed storageHealth contract"
      cargo test -p graphql-server proposal_075_storage_health_is_typed_graphql_contract -- --nocapture
      cargo test -p graphql-server proposal_075_storage_health_reads_live_dbwriter_heartbeat -- --nocapture

      log "P075: auth capability boundary for operator-only storage diagnostics"
      cargo test -p auth sec004_observer_cannot_access_mcp_storage_diagnostics -- --nocapture

      log "P075: MCP storage diagnostics parameter semantics"
      cargo test -p mcp-server storage::tests:: -- --nocapture

      log "P075: MCP storage typed error contract (invalid_input, stale, unavailable, maintenance_disabled, unauthorized)"
      cargo test -p mcp-server storage::tests::reconcile_evidence_orphans_returns_invalid_input -- --nocapture
      cargo test -p mcp-server storage::tests::storage_health_returns_typed_stale_error -- --nocapture
      cargo test -p mcp-server storage::tests::reconcile_evidence_orphans_returns_maintenance_disabled -- --nocapture
      cargo test -p mcp-server storage::tests::typed_error_helper_produces_correct_shape -- --nocapture
      cargo test -p mcp-server proposal_075_storage_tool_dispatch -- --nocapture
    )

    # Fail-closed contract check: allowlist and operation registry must be present,
    # parseable, complete, non-expired for the current P075 closeout phase, and
    # every non-test db/src WriteOperation literal must be registered.
    P075_ALLOWLIST="$ROOT_DIR/control-plane/crates/db/write-bypass-allowlist.toml"
    P075_REGISTRY="$ROOT_DIR/control-plane/crates/db/write-operation-registry.toml"
    if [ ! -f "$P075_ALLOWLIST" ]; then
      die "P075: write-bypass-allowlist.toml missing at $P075_ALLOWLIST"
    fi
    if [ ! -f "$P075_REGISTRY" ]; then
      die "P075: write-operation-registry.toml missing at $P075_REGISTRY"
    fi
    gate_check p075 "$P075_ALLOWLIST" "$P075_REGISTRY"

    log "Proposal 075 gate passed"
    ;;
  proposal-076|p076)
    # P076 fixture/contract/runtime proof gate.
    # Proves: fixture presence, required field coverage, closed P076 enum domains,
    # observe-only policy, 6 required top-level path echoes, version_negotiation
    # shape, JSON-RPC error envelope for unsupported_version, budget_ref_v1 and
    # observation_summary_v1 shapes, observation_id format, rollup dedupe proof,
    # degraded-success/no_observation_history coverage, and negative fixture integrity
    # (invalid enum rejection, missing required field, unknown field in closed schema).
    log "Proposal 076 auto-retry observation ledger schema and fixture gate"
    gate_check p076
    if ! rg -q "automation.auto_retry.latest" "$ROOT_DIR/control-plane/crates/mcp-server/src"; then
      printf 'proposal-076: missing production automation.auto_retry.latest MCP readback tool\n' >&2
      exit 1
    fi
    if [[ ! -x "$ROOT_DIR/scripts/chainworks/auto_retry_rollup.py" ]]; then
      printf 'proposal-076: missing auto-retry rollup tooling\n' >&2
      exit 1
    fi
    if [[ ! -x "$ROOT_DIR/scripts/chainworks/auto_retry_observe.py" ]]; then
      printf 'proposal-076: missing observe-only auto-retry poll writer\n' >&2
      exit 1
    fi
    if rg -q "stages_retry|stages\\.retry|runs_retry|tools/call|stages\\.approve|approvals\\.approve" "$ROOT_DIR/scripts/chainworks/auto_retry_observe.py"; then
      printf 'proposal-076: observe-only poll writer must not contain retry/recovery/approval dispatch hooks\n' >&2
      exit 1
    fi
    tmp_p076="$(mktemp -d "${TMPDIR:-/tmp}/p076-rollup.XXXXXX")"
    mkdir -p "$tmp_p076/automation"
    printf '%s\n' '{"schema_version":"auto-retry-observation.v1","observation_id":"ar_obs_20260523T100000Z_a1b2c3d4e5f6","observed_at":"2026-05-23T10:00:00Z","blocked_runs":[{"run_id":"run-a","stage_id":"state_9","blocker_signature_id":"sig-p076","blocker_class":"substantive_output_contract","policy_decision":"observe_only","retry_action":"none","retry_result":"not_attempted","failure_summary":"missing output","next_systemic_action":"inspect contract"}]}' '{"schema_version":"auto-retry-observation.v1","observation_id":"ar_obs_20260523T100100Z_b1b2c3d4e5f6","observed_at":"2026-05-23T10:01:00Z","blocked_runs":[{"run_id":"run-b","stage_id":"state_9","blocker_signature_id":"sig-p076","blocker_class":"substantive_output_contract","policy_decision":"observe_only","retry_action":"none","retry_result":"not_attempted","failure_summary":"missing output","next_systemic_action":"inspect contract"}]}' > "$tmp_p076/automation/auto-retry-observations.jsonl"
    CHAINWORKS_META_ROOT="$tmp_p076" python3 "$ROOT_DIR/scripts/chainworks/auto_retry_rollup.py" --write-markdown >/dev/null
    :
    tmp_p076_observe="$(mktemp -d "${TMPDIR:-/tmp}/p076-observe.XXXXXX")"
    cat > "$tmp_p076_observe/blocked-runs.json" <<'JSON'
[
  {
    "run_id": "run-p076-writer-001",
    "stage_id": "state_9_implementation_reviewed",
    "blocker_class": "substantive_output_contract",
    "blocker_signature_id": "sig-p076-writer",
    "failure_class": "missing_required_output",
    "failure_summary": "required output missing",
    "safe_retry": true,
    "retry_action": "recommend_retry",
    "retry_result": "not_attempted",
    "policy_decision": "observe_only",
    "next_systemic_action": "inspect contract"
  },
  {
    "run_id": "run-p076-human-gate-001",
    "stage_id": "state_5_approval",
    "blocker_class": "human_gate",
    "blocker_signature_id": "sig-p076-human-gate",
    "status_before": "waiting_approval",
    "safe_retry": false,
    "retry_action": "none",
    "retry_result": "not_allowed",
    "policy_decision": "human_gate",
    "next_systemic_action": "wait for human approval"
  }
]
JSON
    CHAINWORKS_META_ROOT="$tmp_p076_observe" python3 "$ROOT_DIR/scripts/chainworks/auto_retry_observe.py" --blocked-runs-json "$tmp_p076_observe/blocked-runs.json" >/dev/null
    gate_check p076-runtime "$tmp_p076" "$tmp_p076_observe"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p mcp-server p076_auto_retry_latest -- --nocapture
    )
    log "Proposal 076 gate passed"
    ;;
  proposal-080|p080)
    log "Proposal 080 gate: continuous stale execution reconciliation — DB, MCP, and GraphQL unit tests"
    (
      cd "$ROOT_DIR/control-plane"
      # Verify migration file exists
      if [[ ! -f "crates/db/migrations/086_p080_stale_execution_reconciliation.sql" ]]; then
        echo "FAIL: missing control-plane/crates/db/migrations/086_p080_stale_execution_reconciliation.sql"
        exit 1
      fi
      # Verify the principal_class CHECK constraint matches the approved proposal vocabulary:
      # ck_p080_dedup_principal_class must admit 'operator' and 'read_only_operator' only.
      if ! grep -q "read_only_operator" "crates/db/migrations/086_p080_stale_execution_reconciliation.sql"; then
        echo "FAIL: migration must use approved principal_class IN ('operator','read_only_operator') (proposal line 513)"
        exit 1
      fi
      if grep -q "'agent'" "crates/db/migrations/086_p080_stale_execution_reconciliation.sql"; then
        echo "FAIL: migration must not admit 'agent' in ck_p080_dedup_principal_class"
        exit 1
      fi
      python3 "$ROOT_DIR/scripts/materialize-p080-negative-fixtures.py"
      gate_check p080
      cargo build -p db -p mcp-server -p graphql-server 2>&1
      run_pinned_cargo_tests "proposal-080" "${PROPOSAL_080_RUST_TESTS[@]}"
    )
    log "Proposal 080 gate passed"
    ;;
  proposal-054-v1-retirement|p054-v1-retirement)
    if [[ -z "${DATABASE_URL:-}" ]]; then
      printf 'error: DATABASE_URL is required for proposal-054-v1-retirement\n' >&2
      exit 2
    fi
    log "Proposal 054 v1 fallback retirement release-cut check"
    (
      cd "$ROOT_DIR/control-plane"
      cargo run -p db --bin p054_v1_retirement_check
    )
    log "Proposal 054 v1 fallback retirement check passed"
    ;;
  proposal-084|p084)
    log "Proposal 084 gate: executable rollout gates and observability contract"
    materialize_historical_migrations
    gate_check p084
    log "Proposal 084 gate: Rust rollout-contract preflight and migration regressions"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p engine rollout_contract_preflight --lib
      cargo test -p db rollout_contract_checks --lib
      cargo test -p db run_preflight_missing_db_clean_installs_and_applies_all
      cargo test -p db binary_schema_version_matches_migrator_max
    )
    run_targeted_tests "proposal-084" "${PROPOSAL_084_SWIFT_TESTS[@]}"
    log "Proposal 084 gate passed"
    ;;
  proposal-081|p081)
    log "Proposal 081 gate: boundary-first API and auth contract matrix (Phase 1+2)"
    materialize_historical_migrations

    log "P081: boundary coverage guardrail"
    "$ROOT_DIR/scripts/check-boundary-coverage.sh"

    gate_check p081 fixtures
    log "P081: auth crate boundary module unit tests"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p auth boundary:: -- --nocapture
    )

    log "P081: auth crate CallerClass and CallerContext unit tests (Phase 2)"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p auth caller_class -- --nocapture
    )

    log "P081: db crate audit_log repo unit tests"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p db repos::audit_log:: -- --nocapture
      cargo test -p db metrics::tests::proposal_081_required_metric_names_are_declared_and_recordable -- --nocapture
      cargo test -p db repos::audit_log::tests::append_and_health_roundtrip -- --nocapture
      cargo test -p db repos::audit_log::tests::p081_audit_budget_warning_and_safe_mode_emit_runtime_readback_and_metrics -- --nocapture
      cargo test -p db repos::audit_log::tests::p081_audit_budget_recovery_exits_after_cleanup_and_half_open_probes -- --nocapture
    )

    log "P081: rollout metric labels and native-delivery semantics are gate-owned"
    gate_check p081 metrics

    gate_check p081 migrations
    log "P081: schema_version 3 bootstrap and unknown-version rejection tests (Phase 2)"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p auth bootstrap_emits_schema_version_3 -- --nocapture
      cargo test -p auth v3_principal_table_rejects_unknown_schema_version -- --nocapture
      cargo test -p auth v3_principal_table_derives_caller_class_not_stored -- --nocapture
      cargo test -p auth p081_principals_file_rejects_hard_links_and_non_private_parent_dir -- --nocapture
    )

    log "P081: bounded GraphQL/MCP boundary runtime and operator alert readback tests"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p graphql-server proposal_081_boundary_runtime_graphql_readback_is_bounded -- --nocapture
      cargo test -p graphql-server proposal_081_operator_alerts_surface_safe_mode_without_raw_audit_rows -- --nocapture
      cargo test -p graphql-server proposal_081_observer_operator_alerts_redact_fields_without_graphql_errors -- --nocapture
      cargo test -p graphql-server proposal_081_subscription_runtime_readback_exposes_cursor_gap_contract -- --nocapture
      cargo test -p graphql-server proposal_081_runtime_subscription_payload_carries_cursor_generation_and_gap -- --nocapture
      cargo test -p graphql-server proposal_081_audit_budget_safe_mode_denies_approval_mutation -- --nocapture
      cargo test -p graphql-server proposal_081_websocket_policy_reload_close_contract_is_explicit -- --nocapture
      cargo test -p graphql-server test_graphql_ws_rejects_missing_connection_init_auth -- --nocapture
      cargo test -p graphql-server test_graphql_ws_rejects_non_ui_caller_with_forbidden_close -- --nocapture
      RUST_MIN_STACK=8388608 cargo test -p mcp-server proposal_081_runtime_health_includes_boundary_runtime_readback -- --nocapture
      RUST_MIN_STACK=8388608 cargo test -p mcp-server proposal_081_operator_alerts_list_exposes_safe_mode_alert -- --nocapture
    )

    log "P081: production daemon injects BoundaryPolicy through explicit constructors"
    gate_check p081 daemon

    log "P081: daemon shutdown drain reliability tests"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test -p daemon shutdown_drain_completes_within_deadline_exits_zero -- --nocapture
      cargo test -p daemon shutdown_drain_exceeds_deadline_reports_timeout -- --nocapture
    )

    log "P081: MCP state-changing ideas.create is command-journaled and idempotency-linked"
    (
      cd "$ROOT_DIR/control-plane"
      RUST_MIN_STACK=8388608 cargo test -p mcp-server p081_ideas_create_records_command_journal_and_idempotency_linkage -- --nocapture
      RUST_MIN_STACK=8388608 cargo test -p mcp-server p081_ideas_create_idempotency_replay_does_not_duplicate_command_commit -- --nocapture
      RUST_MIN_STACK=8388608 cargo test -p mcp-server p081_idempotency_storage_unavailable_fails_closed_with_sqlite_contention_code -- --nocapture
      RUST_MIN_STACK=8388608 cargo test -p mcp-server p081_idempotency_pending_sentinel_recovers_committed_unack_without_reexecution -- --nocapture
      RUST_MIN_STACK=8388608 cargo test -p mcp-server proposal_081_audit_budget_safe_mode_denies_state_changing_mcp_call -- --nocapture
    )

    log "P081: macOS accessibility contract source coverage"
    gate_check p081 a11y

    log "P081: Swift approval action attempt idempotency store"
    run_targeted_tests "proposal-081-swift" "${PROPOSAL_081_SWIFT_TESTS[@]}"

    log "Proposal 081 boundary-first API/auth gate passed"
    ;;
  full)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    guard_direct_run_insertion
    run_build "full"
    if [[ "${USE_TEST_PLANS:-1}" == "1" ]] && [[ -f "$TEST_PLANS_DIR/FullGate.xctestplan" ]]; then
      run_test_plan "full" "FullGate"
    else
      run_full_suite
    fi
    ;;
  proposal-077|p077)
    # P077 closeout readiness gate: Rust domain/db/engine unit and proof-gate
    # tests plus GraphQL/MCP readback parity through the shared accessor.
    # NOT covered: macOS UI/accessibility remote-host evidence.
    # See docs/reference/test-gates.md for narrowed coverage statement.
    require_p077_rollout_dependency_evidence
    require_p077_ui_evidence
    log "Proposal 077 closeout readiness gate (Rust domain/db/engine + GraphQL/MCP parity)"
    (
      cd "$ROOT_DIR/control-plane"
      CARGO_TARGET_DIR=target/proposal-077-gate cargo test -p domain proposal_077_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-077-gate cargo test -p db closeout_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-077-gate cargo test -p db p077_rollout -- --nocapture
      CARGO_TARGET_DIR=target/proposal-077-gate cargo test -p engine proposal_077_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-077-gate cargo test -p graphql-server --test proposal_077_closeout_readback_parity -- --nocapture
      CARGO_TARGET_DIR=target/proposal-077-gate cargo test -p mcp-server --test proposal_077_closeout_readback_parity -- --nocapture
      CARGO_TARGET_DIR=target/proposal-077-gate cargo test --test p077_proof_gate -- --nocapture
    )
    log "Proposal 077 closeout readiness gate passed"
    ;;
  proposal-077-ui|p077-ui)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    require_p077_ui_evidence
    if [[ -n "$BEFORE_CRASH_LOG" ]]; then
      log "Latest crash log before run: $BEFORE_CRASH_LOG"
    else
      log "No prior Chainworks Forge crash logs found"
    fi
    run_targeted_tests "proposal-077-ui" "${P077_UI_TESTS[@]}"
    log "Proposal 077 remote macOS closeout-readiness UI gate passed"
    ;;
  proposal-078|p078)
    # P078 durable side-effect ledger gate.
    # Uses local/fake effect adapters. Must not perform live git pushes,
    # Connect uploads, notarization, production daemon startup, simulator runs,
    # or UI smoke tests.
    log "Proposal 078 durable side-effect ledger gate"
    (
      cd "$ROOT_DIR/control-plane"
      CARGO_TARGET_DIR=target/proposal-078-gate cargo test -p domain proposal_078_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-078-gate cargo test -p db proposal_078_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-078-gate cargo test -p engine --lib proposal_078_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-078-gate cargo test -p engine --test proposal_058_claim_start proposal_078_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-078-gate cargo test -p engine --test release -- --nocapture
      CARGO_TARGET_DIR=target/proposal-078-gate cargo test -p mcp-server proposal_078_ -- --nocapture
    )
    gate_check p078
    log "Proposal 078 durable side-effect ledger gate passed"
    ;;
  proposal-079|p079)
    log "Proposal 079 contract-aware output repair and provider fallback gate"
    gate_check p079
    (
      cd "$ROOT_DIR/control-plane"
      P079_CARGO_TARGET_DIR="${CHAINWORKS_PROPOSAL_079_CARGO_TARGET_DIR:-target/proposal-079-gate}"
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p domain output_contract_repair -- --nocapture
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p db proposal_079_required_metric_names_are_declared_and_recordable -- --nocapture
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p db output_contract_repair -- --nocapture
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p db --test proposal_079_output_contract_repair -- --nocapture
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p engine --lib p079 -- --nocapture
      p079_boundary_log="$(mktemp)"
      for test_name in advisory_output_repair_records_skip_without_second_provider_prompt advisory_completion_repair_preserves_prompt_artifacts_and_attempted_receipt fixture_output_repair_records_retirement_without_second_prompt; do
        CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p engine --test integration "$test_name" -- --exact --nocapture 2>&1 | tee "$p079_boundary_log"
        grep -Eq "^test ${test_name} \.\.\. ok$" "$p079_boundary_log" || die "P079 boundary test did not run: $test_name"
      done
      rm -f "$p079_boundary_log"
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p acp --lib p079 -- --nocapture
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p acp --test integration p079 -- --nocapture
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p graphql-server --lib p079 -- --nocapture
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p mcp-server --lib p079 -- --nocapture
      CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" cargo test -p mcp-server --test proposal_058_runtime_facts p079_sec -- --nocapture
    )
    run_targeted_tests "p079-swift-readback" "${PROPOSAL_079_SWIFT_TESTS[@]}"
    log "Proposal 079 contract-aware output repair gate passed"
    ;;
  p111-ownership)
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_P111_OWNERSHIP_CARGO_TARGET_DIR:-target/p111-r1-ownership}")"
    (
      cd "$ROOT_DIR/control-plane"
      p111_test_name=p111_selected_reviewers_settle_only_their_current_declared_output
      cargo test --locked --offline -p engine --test integration "$p111_test_name" -- --exact --nocapture \
        | awk -v test_name="$p111_test_name" '
          $0 == "test " test_name " ... ok" { named_passes++ }
          /^test result:/ {
            summaries++
            valid_summary = $0 ~ /^test result: ok[.] 1 passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out; finished in [0-9]+[.][0-9]+s$/
          }
          { print; fflush() }
          END {
            if (named_passes != 1 || summaries != 1 || !valid_summary) exit 1
          }
        ' || die "Test gate p111-ownership requires $p111_test_name to pass with zero failures or ignored tests"
    )
    ;;
  p111-ui)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    run_targeted_tests "p111-ui" "Chainworks ForgeUITests/Chainworks_ForgeUITests/testP111HistoricalGeminiRepairReadback" "Chainworks ForgeUITests/Chainworks_ForgeUITests/testP111ProtectedSettingsStartupAndAntigravityDiagnostics"
    ;;
  p111-catalog)
    log "P111 catalog admission, policy chains, and frozen routing gate"
    export CARGO_TARGET_DIR
    CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_P111_CATALOG_CARGO_TARGET_DIR:-target/p111-catalog}")"
    (
      cd "$ROOT_DIR/control-plane"
      cargo test --locked --offline --no-fail-fast -p workflow --test codex_planned_variant --test agent_context_skills
    )
    ;;
  p111-swift)
    log "P111 provider setup, settings migration, and repair readback gate"
    run_targeted_tests "p111-swift" "Chainworks ForgeTests/P111AntigravityProviderSetupTests" "Chainworks ForgeTests/P111ProviderSettingsMigrationTests" "Chainworks ForgeTests/Proposal079ContractRepairReadbackTests"
    ;;
  p111-settings)
    log "P111 provider settings migration gate"
    run_targeted_tests "p111-settings" "Chainworks ForgeTests/P111ProviderSettingsMigrationTests"
    ;;
  p079-swift-readback)
    log "Proposal 079 Swift DTO/presenter readback gate"
    run_targeted_tests "p079-swift-readback" "${PROPOSAL_079_SWIFT_TESTS[@]}"
    log "Proposal 079 Swift DTO/presenter readback gate passed"
    ;;
  proposal-088|p088)
    log "Proposal 088 gate: code-writer completion handoff and diagnostics"
    gate_check p088 "$(engine_integration_source_paths)"
    (
      cd control-plane
      CARGO_TARGET_DIR=target/proposal-088-gate cargo test -p acp proposal_088_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-088-gate cargo test -p domain proposal_088_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-088-gate cargo test -p db proposal_088_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-088-gate cargo test -p engine proposal_088_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-088-gate cargo test -p graphql-server proposal_088_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-088-gate cargo test -p mcp-server proposal_088_ -- --nocapture
    )
    log "Proposal 088 gate passed"
    ;;
  proposal-089|p089)
    log "Proposal 089 Junie canary is retired. See docs/evidence/junie-canary-archive.md for the original proof."
    exit 2
    ;;
  proposal-090|p090)
    log "Proposal 090 gate: completion-contract fixtures and Rust regressions"
    if [[ "${CHAINWORKS_PROPOSAL_090_LIVE:-0}" == "1" ]]; then
      log "Proposal 090 live Junie canary is retired. See docs/evidence/junie-canary-archive.md for the original proof."
      exit 2
    fi
    gate_check p090
    (
      cd "$ROOT_DIR/control-plane"
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p db proposal_090_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p acp --lib transport::tests::proposal_089_completion_capture_uses_assistant_text_chunks_not_tool_or_thought_chunks -- --exact --nocapture
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p acp --lib transport::tests::proposal_090_provider_authored_failure_envelope_is_not_extracted_as_output -- --exact --nocapture
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p acp --lib manager::tests::retired_providers_cannot_start_even_when_adapters_are_registered -- --exact --nocapture
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p acp --lib manager::tests::retired_reuse_request_preserves_identity_errors_and_live_claude_session -- --exact --nocapture
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p engine proposal_090_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p engine --test integration legacy_queued_junie_preserves_startup_error_receipt_in_db_and_file -- --exact --nocapture
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p graphql-server --test proposal_088_code_writer_completion_readback -- --nocapture
      CARGO_TARGET_DIR=target/proposal-090-gate cargo test -p mcp-server --test proposal_088_code_writer_completion_readback -- --nocapture
    )
    log "Proposal 090 gate passed"
    ;;
  proposal-091|p091)
    log "P091 retained gate: targeted retry authority evidence inventory and runtime proof"
    gate_check p091
    log "Proposal 091 runtime authority tests"
    (
      cd "$ROOT_DIR/control-plane"
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p domain --lib retry_authority
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p db --lib p091_
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p db --test proposal_091_retry_authority
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p engine --test integration p091_
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p engine --test integration test_retry_stage_creates_new_attempt_and_skips_old
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p engine --test integration test_retry_stage_with_agent_execution_id_schedules_single_invoke_attempt
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p graphql-server --lib run_query_exposes_p091_retry_authority_history_and_repair_readback
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p mcp-server --test proposal_091_retry_authority_readback -- --list | grep -q "retry_authority_history_and_current_readback_include_active_authority"
      CARGO_TARGET_DIR=target/proposal-091-gate cargo test -p mcp-server --test proposal_091_retry_authority_readback retry_authority_history_and_current_readback_include_active_authority
    )
    log "Proposal 091 gate passed"
    ;;
  proposal-092|p092)
    log "Proposal 092 retained gate: retry payload target invariants runtime proof"
    gate_check p092
    log "Proposal 092 retained runtime authority payload tests"
    (
      cd "$ROOT_DIR/control-plane"
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p domain --lib retry_authority
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p db p092_post_invoke -- --nocapture
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p db p091_post_invoke_authority_target_mismatch_fails_closed -- --nocapture
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p db --test proposal_092_retry_payload_recovery -- --nocapture
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p engine auto_contract_output_retry_schedules_targeted_fallback_before_stage_blocks -- --nocapture
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p engine --test integration test_retry_stage_with_agent_execution_id_schedules_single_invoke_attempt -- --nocapture
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p engine --test integration p092_ -- --nocapture
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p graphql-server --lib run_query_exposes_p091_retry_authority_history_and_repair_readback -- --nocapture
      CARGO_TARGET_DIR=target/proposal-092-gate cargo test -p mcp-server --test proposal_091_retry_authority_readback retry_authority_history_and_current_readback_include_active_authority -- --nocapture
      CARGO_TARGET_DIR=target/proposal-092-gate cargo check -p daemon
    )
    log "Proposal 092 retained gate passed"
    ;;
  proposal-083|p083)
    log "Execution-truth retained gate: proposal-083|p083 alias validates migrations, repos, metrics, engine, and rollback-disposition"
    materialize_historical_migrations
    gate_check p083 corpus
    (
      cd "$ROOT_DIR/control-plane"
      # DB layer: migration integration tests and P083 bounded-metric unit tests
      CARGO_TARGET_DIR=target/proposal-083-gate cargo test -p db --test proposal_083_migrations -- --test-threads=1 --nocapture &&
      CARGO_TARGET_DIR=target/proposal-083-gate cargo check -p db &&
      # Engine layer: shutdown recovery classification and command-idempotency repo tests
      CARGO_TARGET_DIR=target/proposal-083-gate cargo test -p engine p083 -- --test-threads=1 --nocapture &&
      CARGO_TARGET_DIR=target/proposal-083-gate cargo test -p engine shutdown -- --test-threads=1 --nocapture &&
      # Daemon layer: monotonic clock baseline logic
      CARGO_TARGET_DIR=target/proposal-083-gate cargo check -p daemon &&
      # GraphQL/MCP layer: rollback disposition validation and schema compile check
      CARGO_TARGET_DIR=target/proposal-083-gate cargo check -p graphql-server &&
      CARGO_TARGET_DIR=target/proposal-083-gate cargo check -p mcp-server &&
      CARGO_TARGET_DIR=target/proposal-083-gate cargo test -p domain p083_ -- --nocapture &&
      CARGO_TARGET_DIR=target/proposal-083-gate cargo test -p graphql-server approval_mutations -- --nocapture &&
      CARGO_TARGET_DIR=target/proposal-083-gate cargo test -p mcp-server p083_mcp_ -- --nocapture
    )
    "$ROOT_DIR/scripts/lint-rollout-contract" "$ROOT_DIR/docs/evidence/083/rollout-contract-v1.json"
    gate_check p083
    log "Execution-truth retained gate passed"
    ;;
  proposal-086|p086|p086-continuation-preflight)
    log "Proposal 086 Phase 0 preflight: migration shape, MCP/artifact schemas, and Rust unit tests"
    materialize_historical_migrations
    gate_check p086 preflight
    log "Proposal 086 Rust unit tests"
    PROPOSAL_086_CARGO_TARGET_DIR="${CHAINWORKS_PROPOSAL_086_CARGO_TARGET_DIR:-target/proposal-086-gate}"
    (
      cd "$ROOT_DIR/control-plane"
      CARGO_TARGET_DIR="$PROPOSAL_086_CARGO_TARGET_DIR" cargo test -p domain "continuation"
      CARGO_TARGET_DIR="$PROPOSAL_086_CARGO_TARGET_DIR" cargo test -p acp claude_resurrection
      CARGO_TARGET_DIR="$PROPOSAL_086_CARGO_TARGET_DIR" cargo test -p acp claude_session_store
      CARGO_TARGET_DIR="$PROPOSAL_086_CARGO_TARGET_DIR" cargo test -p db --test proposal_086_continuation_lifecycle
      CARGO_TARGET_DIR="$PROPOSAL_086_CARGO_TARGET_DIR" cargo test -p engine --lib p086
      CARGO_TARGET_DIR="$PROPOSAL_086_CARGO_TARGET_DIR" cargo test -p mcp-server "tools::agents"
      CARGO_TARGET_DIR="$PROPOSAL_086_CARGO_TARGET_DIR" cargo test -p graphql-server --test proposal_086_continuation_readback
      CARGO_TARGET_DIR="$PROPOSAL_086_CARGO_TARGET_DIR" cargo test -p daemon --test proposal_086_mcp_continuation_live_reuse -- --test-threads=1
    )
    log "Proposal 086 Swift readback tests"
    PROPOSAL_086_PREBUILT_DAEMON="$(chainworks_test_gate_cargo_target_dir "$PROPOSAL_086_CARGO_TARGET_DIR")/debug/control-plane"
    if [[ ! -x "$PROPOSAL_086_PREBUILT_DAEMON" ]]; then
      die "proposal-086: expected prebuilt control-plane daemon at $PROPOSAL_086_PREBUILT_DAEMON"
    fi
    PREVIOUS_CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON="${CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON:-}"
    export CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON="$PROPOSAL_086_PREBUILT_DAEMON"
    run_targeted_tests "proposal-086-swift-readback" "${PROPOSAL_086_SWIFT_TESTS[@]}"
    if [[ -n "$PREVIOUS_CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON" ]]; then
      export CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON="$PREVIOUS_CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON"
    else
      unset CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON
    fi
    log "Proposal 086 Phase 0 preflight gate passed"
    ;;
  p086-continuation-readback)
    log "Proposal 086 Phase 1 readback gate: operator readback fixture field coverage"
    gate_check p086 readback
    log "Proposal 086 Phase 1 readback gate passed"
    ;;
  p086-continuation-negative-fixtures)
    log "Proposal 086 Phase 2 hold-condition gate: all negative fixtures present and not placeholder"
    gate_check p086 negative
    log "Proposal 086 Phase 2 negative fixtures gate passed"
    ;;
  p086-continuation-operator-report)
    log "Proposal 086 Phase 1 operator-report gate: operator report field coverage"
    gate_check p086 operator-report
    log "Proposal 086 Phase 1 operator report gate passed"
    ;;
  proposal-085|p085)
    log "Proposal 085 gate: thin-client read-model parity and affordance contract"
    gate_check p085
    (
      cd control-plane
      CARGO_TARGET_DIR=target/proposal-085-gate cargo test -p graphql-server --lib proposal_085_ -- --test-threads=1 --nocapture
    )
    run_targeted_tests "proposal-085" "${PROPOSAL_085_SWIFT_TESTS[@]}"
    log "Proposal 085 gate passed"
    ;;
  proposal-087|p087)
    log "Proposal 087 gate: read-path liveness and storage tiering"
    materialize_historical_migrations
    gate_check p087 migrations
    (
      cd "$ROOT_DIR/control-plane"
      export RUST_MIN_STACK=8388608
      export CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_PROPOSAL_087_CARGO_TARGET_DIR:-target/proposal-087-gate}")"
      run_p087_cargo_test() { run_nonempty_cargo_test "P087" "$@"; }

      # P087 Backend: Test CAS repair/audit, hot-read circuit, metrics, invalidation, and auth/tool registry.
      run_p087_cargo_test -p db proposal_087 -- --nocapture
      run_p087_cargo_test -p mcp-server proposal_087 -- --nocapture
      run_p087_cargo_test -p mcp-server runs_get_and_list_expose_p077_documented_and_legacy_closeout_summary_names -- --nocapture
      run_p087_cargo_test -p mcp-server proposal_088_mcp_runs_get_and_list_expose_implementation_completion -- --nocapture
      run_p087_cargo_test -p auth proposal_087 -- --nocapture
      run_p087_cargo_test -p engine --test integration proposal_087 -- --nocapture
      run_p087_cargo_test -p graphql-server --lib storage_health_v1 -- --nocapture
      run_p087_cargo_test -p graphql-server --lib proposal_087 -- --nocapture
    )
    # P087 UI: Verify projection lag tokens in the Swift read model.
    gate_check p087
    log "Proposal 087 gate passed"
    ;;
  proposal-082|p082)
    log "Proposal 082 gate: recovery and retry state-machine matrix"
    P082_GATE_SCENARIOS=(
      P082-R01 P082-R02 P082-R03 P082-R04 P082-R05 P082-R06 P082-R07 P082-R08 P082-R09
      P082-R10 P082-R11 P082-R12 P082-R13 P082-R14 P082-R15 P082-R16 P082-R17
    )
    P082_GATE_SCENARIO_RECORDED="|"
    p082_emit_gate_result_metric() {
      local scenario_id="$1"
      local status="$2"
      # P082 approved emission site: the proposal-082 gate harness emits
      # p082_recovery_matrix_gate_result_total{scenario_id,status} after each
      # scenario assertion group. Keep the line OpenMetrics-shaped so gate logs
      # can be scraped without coupling runtime readback accessors to gate state.
      printf 'p082_recovery_matrix_gate_result_total{scenario_id="%s",status="%s"} 1\n' "$scenario_id" "$status"
      case "$P082_GATE_SCENARIO_RECORDED" in
        *"|$scenario_id|"*) ;;
        *) P082_GATE_SCENARIO_RECORDED="${P082_GATE_SCENARIO_RECORDED}${scenario_id}|" ;;
      esac
    }
    p082_emit_gate_results_from_cargo_output() {
      local output="$1"
      local output_file
      output_file="$(mktemp "${TMPDIR:-/tmp}/p082-gate-output.XXXXXX")"
      printf '%s\n' "$output" >"$output_file"
      p082_emit_gate_results_from_cargo_output_file "$output_file"
      rm -f "$output_file"
    }
    p082_emit_gate_results_from_cargo_output_file() {
      local output_file="$1"
      local line scenario_id raw_status metric_status key
      local seen="|"
      while IFS= read -r line; do
        if [[ "$line" =~ ^test[[:space:]].*p082_r(0[1-9]|1[0-7])_[^[:space:]]*[[:space:]]\.\.\.[[:space:]](ok|FAILED|ignored)([[:space:]]|$) ]]; then
          scenario_id="P082-R${BASH_REMATCH[1]}"
          raw_status="${BASH_REMATCH[2]}"
        elif [[ "$line" =~ ^test[[:space:]]([^[:space:]]+)[[:space:]]\.\.\.[[:space:]](ok|FAILED|ignored)([[:space:]]|$) ]]; then
          raw_status="${BASH_REMATCH[2]}"
          # Native lifecycle proofs predate the numbered P082 selector vocabulary.
          case "${BASH_REMATCH[1]##*::}" in
            test_cancel_run_phase1_cancels_agent_executions_and_running_work_items) scenario_id="P082-R12" ;;
            p082_cancel_run_with_unresolved_side_effect_stays_cancelling_until_reconciled) scenario_id="P082-R13" ;;
            *) continue ;;
          esac
        else
          continue
        fi
        # Static proof fragments retained: "ok": "passed", "FAILED": "failed", "ignored": "interrupted".
        case "$raw_status" in
          ok) metric_status="passed" ;;
          FAILED) metric_status="failed" ;;
          ignored) metric_status="interrupted" ;;
          *) continue ;;
        esac
        key="${scenario_id}:${metric_status}"
        case "$seen" in
          *"|$key|"*) ;;
          *)
            seen="${seen}${key}|"
            p082_emit_gate_result_metric "$scenario_id" "$metric_status"
            ;;
        esac
      done < "$output_file"
    }
    p082_emit_interrupted_gate_results() {
      local exit_status=$?
      if [[ "$exit_status" -ne 0 ]]; then
        local scenario_id
        for scenario_id in "${P082_GATE_SCENARIOS[@]}"; do
          if [[ "$P082_GATE_SCENARIO_RECORDED" != *"|$scenario_id|"* ]]; then
            p082_emit_gate_result_metric "$scenario_id" "interrupted"
          fi
        done
      fi
    }
    trap p082_emit_interrupted_gate_results EXIT
    python3 "$ROOT_DIR/scripts/materialize-p082-fixture.py"
    # Run the static fixture/matrix contract checks before the focused Rust
    # suites so missing or malformed rollout evidence fails the active gate.
    gate_check p082 "$(engine_integration_source_paths)"
    (
      cd "$ROOT_DIR/control-plane"
      p082_cargo_target="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_PROPOSAL_082_CARGO_TARGET_DIR:-target/proposal-082}")"
      run_p082_cargo_test() {
        local output_file status
        output_file="$(mktemp "${TMPDIR:-/tmp}/p082-cargo-output.XXXXXX")"
        set +e
        CARGO_TARGET_DIR="$p082_cargo_target" cargo test "$@" 2>&1 | tee "$output_file"
        status=${PIPESTATUS[0]}
        set -e
        p082_emit_gate_results_from_cargo_output_file "$output_file"
        if [ "$status" -ne 0 ]; then
          rm -f "$output_file"
          return "$status"
        fi
        if ! grep -Eq '^running [1-9][0-9]* tests?$' "$output_file"; then
          echo "FAILED: P082 cargo test filter selected zero tests: cargo test $*" >&2
          rm -f "$output_file"
          return 1
        fi
        rm -f "$output_file"
      }
      run_p082_cargo_test -p domain --lib recovery_matrix:: -- --nocapture
      run_p082_cargo_test -p domain --test proposal_082_recovery_retry_matrix -- --nocapture
      run_p082_cargo_test -p db --test proposal_082_recovery_retry_matrix -- --nocapture
      run_p082_cargo_test -p engine --test proposal_082_recovery_retry_matrix -- --nocapture
      run_p082_cargo_test -p engine --test integration p082_ -- --nocapture
      run_p082_cargo_test -p engine --test integration test_cancel_run_phase1_cancels_agent_executions_and_running_work_items -- --exact --nocapture
      run_p082_cargo_test -p engine --test integration test_cancel_run_finalize_closes_live_session_via_runtime_manager -- --nocapture
      run_p082_cargo_test -p auth live_principal_source_revalidates_revoked_disabled_and_rescoped_credentials -- --nocapture
      run_p082_cargo_test -p mcp-server p082_ -- --nocapture
      run_p082_cargo_test -p mcp-server sec_high_001_mcp_http_observes_live_principal_revocation -- --nocapture
      run_p082_cargo_test -p daemon --test mcp_stdio sec_high_001_mcp_stdio_revalidates_session_after_principal_ -- --nocapture
      run_p082_cargo_test -p graphql-server sec_high_001_graphql_http_observes_live_principal_updates -- --nocapture
      run_p082_cargo_test -p daemon sec_high_001_failed_serve_observes_live_principal_revocation -- --nocapture
      run_p082_cargo_test -p mcp-server --test proposal_082_recovery_readback -- --nocapture
    )
    log "Proposal 082 gate passed"
    ;;
  codex-planned-variant-slice)
    check_idle_environment allow_app
    log "Codex planned variant slice: policy, admission, ACP, readback, and shared Swift presentation"
    export CHAINWORKS_XCODE_CARGO_TARGET_DIR
    CHAINWORKS_XCODE_CARGO_TARGET_DIR="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_CODEX_VARIANT_CARGO_TARGET_DIR:-target/codex-planned-variant-slice}")"
    export CARGO_TARGET_DIR="$CHAINWORKS_XCODE_CARGO_TARGET_DIR"
    gate_check codex-variant
    run_targeted_tests \
      "codex-planned-variant-slice-swift" \
      "Chainworks ForgeTests/CodexModelVariantTruthTests"
    (
      cd "$ROOT_DIR/control-plane"
      run_codex_variant_cargo_test() { run_nonempty_cargo_test "Codex planned variant" "$@"; }

      run_codex_variant_cargo_test -p domain --test codex_model_variant_policy -- --nocapture
      run_codex_variant_cargo_test -p workflow --lib new_run_source_reader_ -- --nocapture
      run_codex_variant_cargo_test -p workflow --test codex_planned_variant -- --nocapture
      run_codex_variant_cargo_test -p workflow --test snapshot_integrity -- --nocapture
      run_codex_variant_cargo_test -p engine --test agent_context_skills production_start_run_ -- --nocapture
      run_codex_variant_cargo_test -p engine --test agent_context_skills production_codex_variant_bridge_serializes_all_admitted_rows -- --nocapture
      run_codex_variant_cargo_test -p engine --test agent_context_skills persisted_snapshot_quartet_ -- --nocapture
      run_codex_variant_cargo_test -p acp --lib codex_effort_inputs_enter_exactly_one_lane -- --nocapture
      run_codex_variant_cargo_test -p acp --test integration codex_policy_effort_ -- --nocapture
      run_codex_variant_cargo_test -p acp --test integration codex_closed_effort_table_serializes_exactly_one_wire_lane -- --nocapture
      run_codex_variant_cargo_test -p graphql-server --lib tampered_snapshot_quartet -- --nocapture
      run_codex_variant_cargo_test -p graphql-server --lib hash_valid_uncompileable_snapshot_fails_closed_in_both_public_plan_resolvers -- --nocapture
      run_codex_variant_cargo_test -p graphql-server --lib active_agent_provider_normalization_ -- --nocapture
      run_codex_variant_cargo_test -p graphql-server --lib p036_run_stage_topology_ -- --nocapture
    )
    log "Codex planned variant slice gate passed"
    ;;
  proposal-117|p117)
    bash "$ROOT_DIR/scripts/p117-gate.sh" "${@:2}"
    ;;
  proposal-117-ui)
    check_idle_environment strict
    require_remote_ui_host
    prepare_codesign_keychain
    (
      # The server owns a disposable PostgreSQL database. Its only loopback route
      # accepts the exact three GraphQL operations observed by this test.
      control="$(mktemp -d "$GATE_SCRATCH/p117-ui.XXXXXX")"
      fixture_log="$TMP_BASE/p117-mixed-files-server.log"
      export PATH="$HOME/.cargo/bin:$PATH"
      export CHAINWORKS_P117_UI_CONTROL="$control"
      export CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=1
      export CHAINWORKS_AUTO_CACHE_CLEANUP=0
      python3 -E -B "$ROOT_DIR/scripts/p117_postgres.py" "$control" \
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline --manifest-path "$ROOT_DIR/control-plane/Cargo.toml" \
        -p graphql-server --lib p117_mixed_files_ui_session -- --ignored --nocapture > "$fixture_log" 2>&1 &
      fixture_pid=$!
      trap 'touch "$control/stop"; wait "$fixture_pid" || true' EXIT
      until [[ -s "$control/ready" ]]; do
        if ! kill -0 "$fixture_pid" 2>/dev/null; then
          tail -32 "$fixture_log"
          die "P117 server did not start"
        fi
        sleep 1
      done
      TEST_RUNNER_CHAINWORKS_P117_UI_SESSION="$(cat "$control/ready")"
      export TEST_RUNNER_CHAINWORKS_P117_UI_SESSION
      run_targeted_tests proposal-117-ui "Chainworks ForgeUITests/Chainworks_ForgeUITests/testProposal117FilesLoadOnlyOnSelectionAndRespectWithdrawal"
      touch "$control/stop"
      rc=0
      wait "$fixture_pid" || rc=$?
      trap - EXIT
      tail -14 "$fixture_log"
      [[ "$rc" == 0 ]] && grep -q '^test result: ok. 1 passed' "$fixture_log" || die "P117 server observations incomplete"
    )
    ;;
  proposal-117-swift)
    export CHAINWORKS_TEST_GATE_BUILD_JOBS="${CHAINWORKS_TEST_GATE_BUILD_JOBS:-2}"
    export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
    run_targeted_tests proposal-117-swift "Chainworks ForgeTests/Proposal031ThinGraphQLReadBoundaryTests"
    ;;
  proposal-114|p114)
    export RUST_MIN_STACK=8388608
    log "Proposal 114: declaration schema and synthetic readback parity (not live acceptance)"
    python3 "$ROOT_DIR/scripts/validate-p114-fixtures.py" --self-test
    (
      cd "$ROOT_DIR/control-plane"
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p workflow --test p114_refinement_binding -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p db --test p114_workflow_drafts -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p db --test p114_rollout_upgrade -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p db --lib p114_bundle_tests -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p acp --lib p114_stock_backend -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p acp --lib adapters::ollama_text -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p acp --test p114_ollama_text -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p acp --lib p114_readonly_provider_denies_shell_copy_symlink_and_inherited_write_attempts -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p acp --test p114_manager_permissions -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --lib proposal_process::tests -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --lib p114_rollout -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --lib p114_native_source_tests -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --lib p114_cohort -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --lib proposal_refinement -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --lib proposal_draft_repair -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --lib proposal_semantic_checks -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --lib review_context_release_checks_copied_source_after_revocation -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --test p114_file_bundle -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --test p114_file_control_crash -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --test p114_executor -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --features p114-crash-proof --test p114_executor p114_native_owned_crash_cutpoints -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p engine --test p114_acceptance_replay -- --nocapture
      "$ROOT_DIR/scripts/cargo-managed" test --locked --offline -p mcp-server --lib p114 -- --nocapture
    )
    log "Proposal 114 behavioral gate passed; paired and heldout live acceptance remain separate"
    ;;
  execution-isolation)
    python3 "$ROOT_DIR/scripts/execution-isolation-gate.py" "${@:2}"
    ;;
  review-storage)
    bash "$ROOT_DIR/scripts/review-storage-gate.sh"
    ;;
  review-context)
    bash "$ROOT_DIR/scripts/review-context-gate.sh"
    ;;
  agent-context-skills)
    log "Agent context and skills gate: provider-free frozen context, bundle, and enqueue proofs"
    # agent_context_skills_provider_free_command_allowlist: python3 and managed cargo tests only
    gate_check agent-context-skills
    (
      cd "$ROOT_DIR/control-plane"
      agent_context_cargo_target="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_AGENT_CONTEXT_SKILLS_CARGO_TARGET_DIR:-target/agent-context-skills}")"
      CARGO_TARGET_DIR="$agent_context_cargo_target" cargo test -p workflow skill_bundle::tests:: --lib -- --nocapture
      CARGO_TARGET_DIR="$agent_context_cargo_target" cargo test -p workflow --test agent_context_skills -- --nocapture
      CARGO_TARGET_DIR="$agent_context_cargo_target" cargo test -p engine --test agent_context_skills -- --nocapture
      CARGO_TARGET_DIR="$agent_context_cargo_target" cargo test -p engine --test proposal_058_deadline_resume -- --test-threads=1 --nocapture
      CARGO_TARGET_DIR="$agent_context_cargo_target" cargo test -p engine agent_context_ --lib -- --nocapture
      CARGO_TARGET_DIR="$agent_context_cargo_target" cargo test -p engine proposal_058_lead_mediation_replaces_complete_source_agent_authority --lib -- --nocapture
      CARGO_TARGET_DIR="$agent_context_cargo_target" cargo test -p engine p058_escalation_retry_uses_durable_current_backend_profile_tier --lib -- --nocapture
      CARGO_TARGET_DIR="$agent_context_cargo_target" cargo test -p engine p058_v1_ --lib -- --nocapture
    )
    log "Agent context and skills gate passed"
    ;;
  proposal-094|p094)
    log "Proposal 094 gate: workflow-owned blocker-boundary contract/readback"
    gate_check p094 "$(engine_integration_source_paths)"
    (
      cd "$ROOT_DIR/control-plane"
      p094_cargo_target="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_PROPOSAL_094_CARGO_TARGET_DIR:-target/proposal-094}")"
      export CARGO_TARGET_DIR="$p094_cargo_target"
      run_p094_cargo_test() { run_nonempty_cargo_test "P094" "$@"; }
      run_p094_cargo_test -p domain proposal_094 --test proposal_057_contracts -- --nocapture
      run_p094_cargo_test -p db proposal_094 --test proposal_057_contracts -- --nocapture
      run_p094_cargo_test -p engine quality_gate_boundary --lib -- --nocapture
      run_p094_cargo_test -p engine proposal_094_links_boundary_approval_request_to_created_approval --lib -- --nocapture
      run_p094_cargo_test -p engine proposal_094_no_progress_verification_is_server_owned_from_prior_boundary_truth --lib -- --nocapture
      run_p094_cargo_test -p workflow proposal_094 --test integration -- --nocapture
      run_p094_cargo_test -p engine proposal_094_path_templates_do_not_double_nest_run_meta_root --test integration -- --nocapture
      run_p094_cargo_test -p mcp-server proposal_094 --test proposal_057_contracts -- --nocapture
      run_p094_cargo_test -p graphql-server proposal_094 --test proposal_057_contracts -- --nocapture
    )
    log "Proposal 094 gate passed"
    ;;
  proposal-096|p096)
    log "Proposal 096 gate: bounded tool output and safe-search guard retained alias"
    gate_check p096
    (
      cd "$ROOT_DIR/control-plane"
      p096_cargo_target="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_PROPOSAL_096_CARGO_TARGET_DIR:-target/proposal-096-gate}")"
      export CARGO_TARGET_DIR="$p096_cargo_target"
      run_p096_cargo_test() { run_nonempty_cargo_test "P096" "$@"; }

      run_p096_cargo_test -p domain tool_policy -- --nocapture
      run_p096_cargo_test -p acp permission_preflight_denies_broad_rg_with_typed_error -- --nocapture
      run_p096_cargo_test -p acp codex_local_activity_classifies_cumulative_tool_output_budget -- --nocapture
      run_p096_cargo_test -p acp codex_local_activity_classifies_wrapper_truncation_marker_as_budget_exceeded -- --nocapture
      run_p096_cargo_test -p acp safe_search_wrapper -- --nocapture
      run_p096_cargo_test -p engine bounded_tool_output_classifies_before_provider_internal_fallback -- --nocapture
      run_p096_cargo_test -p engine tool_output_budget_failure_requires_session_invalidation -- --nocapture
      run_p096_cargo_test -p mcp-server proposal_096_runtime_health_includes_tool_output_guard -- --nocapture
    )
    log "Proposal 096 gate passed"
    ;;
  proposal-089-temp-inventory|p089-temp-inventory)
    # Managed Temporary Artifact Inventory gate
	    log "Proposal 089-temp-inventory gate: managed temporary artifact inventory smoke (read-only, disabled-mode, contract fixtures, mutation guard, scanner)"
	    (
	      cd "$ROOT_DIR/control-plane"
	      p089_cargo_target="$(chainworks_test_gate_cargo_target_dir "${CHAINWORKS_PROPOSAL_089_CARGO_TARGET_DIR:-target/p089-temp-inventory-gate}")"
	      CARGO_TARGET_DIR="$p089_cargo_target" cargo test -p domain p089_temp_inventory_ -- --nocapture
	      CARGO_TARGET_DIR="$p089_cargo_target" cargo test -p mcp-server --lib "tools::scanner::tests" -- --nocapture
	      CARGO_TARGET_DIR="$p089_cargo_target" cargo test -p mcp-server --lib "tools::temp_artifacts::tests" -- --nocapture
	      CARGO_TARGET_DIR="$p089_cargo_target" cargo test -p mcp-server --lib "tools::reports::tests::p089" -- --nocapture
	      CARGO_TARGET_DIR="$p089_cargo_target" cargo test -p graphql-server --lib "p089_" -- --nocapture
	      CARGO_TARGET_DIR="$p089_cargo_target" cargo test -p db --lib "metrics::tests::proposal_089" -- --nocapture
	    )
    CHAINWORKS_USE_UNSIGNED_HOSTED_TESTS=1 run_targeted_tests \
      "p089-temp-inventory-swift" \
      "Chainworks ForgeTests/P089TempArtifactInventoryTests"
    gate_check p089-temp-inventory
    # Adoption metric from rollout_contract_v1: p089_temp_inventory_smoke_gate_pass_total{status}.
    # Emitted only on the success path, mirroring the existing p082 gate-result harness
    # pattern (OpenMetrics-shaped line scraped from gate logs; the script's own
    # non-zero exit on an earlier failed step is the "fail" signal for this gate,
    # consistent with how every other gate in this script reports failure).
    printf 'p089_temp_inventory_smoke_gate_pass_total{status="pass"} 1\n'
    log "Proposal 089-temp-inventory gate passed"
    ;;
  *)
    print_usage >&2
    die "Unknown gate: $GATE"
    ;;
esac
