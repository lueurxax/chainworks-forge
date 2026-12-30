#!/usr/bin/env python3
"""Run actual P117 owners; never promote design fixtures to acceptance evidence."""
from __future__ import annotations

import argparse
import hashlib
from p117_evidence import (source_manifest, manifest_digest, pin_candidate, obligations, relative_history, sha256)
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
import uuid
from p117_postgres import isolated_postgres

ROOT = Path(__file__).resolve().parents[1]
CONTRACT = ROOT / 'control-plane/contracts/rollout/versioned-workflow-api/rollout-contract.json'
TESTS = [
    ('declaration-owner', ['-p', 'engine', '--test', 'p117_rollout_declaration']),
    ('admission', ['-p', 'workflow', '--test', 'p117_admission']),
    ('profile-inventory', ['-p', 'workflow', '--example', 'p117_profiles']),
    ('bounded-writer', ['-p', 'acp', '--lib', 'adapters::ollama_text::']),
    ('provider-silence', ['-p', 'acp', '--test', 'integration', 'p117_']),
    ('physical-loss', ['-p', 'db', '--lib', 'operator_archive_and_physical_loss_restore_use_owned_paths_and_current_policy']),
    ('profile-adapters', ['-p', 'engine', '--test', 'p117_profile_adapters']),
    ('frozen-transport', ['-p', 'workflow', '--test', 'integration', 'p117_transport']),
    ('publication-release', ['-p', 'db', '--lib', 'human_files::release_tests::']),
    ('publication-store', ['-p', 'db', '--test', 'human_files']),
    ('workflow-output-store', ['-p', 'db', '--test', 'workflow_outputs']),
    ('export-ack', ['-p', 'db', '--lib', 'p117_required_export_ack']),
    ('proof-recovery', ['-p', 'db', '--lib', 'review_storage::recovery::proof_']),
    ('startup-replay', ['-p','db','--test','proposal_082_recovery_retry_matrix']),
    ('postgres-approval', ['-p', 'db', '--lib', 'p117_pg_gate']),
    ('postgres-receipt', ['-p', 'db', '--lib', 'postgres_history_has_one_live_body_and_a_verified_independent_archive']),
    ('frozen-plan-cache', ['-p', 'workflow', '--lib', 'compiler::snapshot_']),
    ('preset-surface-parity', ['-p', 'engine', '--test', 'cross_surface_parity',
                               'test_graphql_and_mcp_produce_identical_run_for_start_run']),
    ('preset-start', ['-p', 'engine', '--test', 'integration',
                      'test_start_run_persists_delivery_configuration_json']),
    ('preset-preflight', ['-p', 'engine', '--test', 'integration', 'delivery_preflight_']),
    ('preset-idea-authority', ['-p', 'mcp-server', '--test', 'review_evidence',
                               'p113_idea_seed_run_start_replays_and_new_requests_require_source_authority']),
    ('scheduler-refresh', ['-p', 'engine', '--test', 'proposal_061_backpressure', 'refresh']),
    ('scheduler-capacity', ['-p', 'engine', '--test', 'proposal_061_backpressure',
                            'p061_unpinned_scheduler_and_contention_matrix']),
    ('proof-http-boundary', ['-p', 'mcp-server', '--lib', 'p117_proof_http']),
    ('retained-draft-store', ['-p', 'db', '--test', 'p114_workflow_drafts']),
    ('retained-draft-executor', ['-p', 'engine', '--test', 'p114_executor']),
    ('human-http-boundary', ['-p', 'graphql-server', '--lib', 'human_files_http_boundary']),
    ('human-daemon-revocation', ['-p', 'daemon', '--test', 'review_context_quarantine', 'human_file_http_observes_principal_reload']),
    ('versioned-engine', ['-p', 'engine', '--lib', 'p117']),
    ('run-state-owner', ['-p', 'engine', '--lib', 'run_state_output_tests::']),
    ('input-preflight', ['-p', 'engine', '--lib', 'p049_input_preflight_failure_does_not_reuse_prior_escalation_trigger']),
    ('escalation-authority', ['-p', 'engine', '--lib', 'p058_escalation_retry_uses_durable_current_backend_profile_tier']),
    ('review-context-receipts', ['-p', 'engine', '--lib', 'review_context_receipt_tests']),
    ('reviewer-retry', ['-p', 'db', '--lib', 'invoke_pin_']),
    ('publication-barrier', ['-p', 'db', '--lib', 'bound_publication_reads']),
    ('gate-rejection', ['-p', 'engine', '--test', 'integration', 'rejected_manual_gate_ends_the_wait']),
    ('provider-fallback', ['-p', 'engine', '--lib', 'run_local_provider_health_fallback_uses_codex_after_claude']),
    ('dynamic-review', ['-p', 'engine', '--test', 'integration', 'p117_dynamic_review']),
    ('declared-file-index', ['-p', 'engine', '--test', 'integration',
                             'test_invoke_agent_persists_declared_machine_artifact_under_normalized_name']),
    ('legacy-transport-recovery', ['-p', 'engine', '--test', 'integration', 'p117_snapshotless']),
    ('rollback', ['-p', 'engine', '--test', 'integration', 'p117_rollback']),
    ('receiver-delivery', ['-p', 'engine', '--test', 'p117_receiver']),
    ('run-continuation', ['-p', 'engine', '--test', 'proposal_039_approval_runtime', 'versioned_']),
    ('release-recovery', ['-p', 'engine', '--test', 'release', 'versioned_']),
    ('mcp-versioned-read-write', ['-p', 'mcp-server', '--lib', 'p114_workflow_outputs_mcp']),
    ('mcp-live-p117-readback', ['-p', 'mcp-server', '--lib', 'p117_readback']),
    ('mcp-force-reconcile', ['-p', 'mcp-server', '--test', 'proposal_078_effects_tools', 'p117_connect_force_reconcile']),
    ('graphql-force-reconcile', ['-p', 'graphql-server', '--lib', 'p117_force_reconcile']),
]


# Every credited predicate names an actual libtest result in a specific target/log.
CASE_CHECKS = {
    'declaration-preflight-and-unproven-cutover': ([
        ('declaration-owner','p117_real_sidecar_enforce_preflight_passes_without_attesting_cutover'),
        ('frozen-transport','p117_transport_is_frozen_and_legacy_snapshots_keep_the_file_contract')],
        'Stock route handoff and qualified cutover observation'),
    'unsupported-binding-and-real-adapter-admission': ([
        ('admission','p117_both_executable_presets_admit_inline_idea_without_file_binding'),
        ('admission','p117_unknown_input_is_rejected_with_stage_name_and_reason'),
        ('admission','p117_unknown_output_is_rejected_before_provider_dispatch'),
        ('admission','p117_unknown_exists_binding_is_rejected'),
        ('admission','p117_conditional_retry_input_is_checked'),
        ('admission','p117_ollama_rejects_non_writer_and_ordinary_writer'),
        ('admission','p117_ollama_rejects_dynamic_and_escalation_profiles'),
        ('admission','p117_ollama_rejects_unpinned_or_incompatible_repair'),
        ('admission','p117_ollama_admits_only_bounded_targeted_repair'),
        ('admission','p117_ollama_preserves_frozen_file_bindings'),
        ('admission','p117_muse_new_run_and_frozen_writer_use_distinct_exact_pins'),
        ('bounded-writer','exact_frozen_catalog_rejects_retagging_or_duplicate_descriptors'),
        ('bounded-writer','bounded_http_has_exact_admission_order_and_no_tool_authority'),
        ('bounded-writer','bounded_http_does_not_dispatch_without_exact_model_catalog'),
        ('admission','p117_new_run_rejects_inherited_targeted_writer_without_enforced_permissions'),
        ('admission','p117_new_run_rejects_targeted_escalation_without_enforced_permissions'),
        ('admission','p117_production_repair_admission_preserves_ordinary_and_frozen_codex'),
        ('retained-draft-executor','p114_acceptance_redaction_permissions_and_initial_draft'),
        ('profile-inventory','p117_profile_matrix_covers_routes_and_real_adapters'),
        ('profile-adapters','p117_all_shipped_profiles_exchange_versioned_records_through_real_adapters'),
        ('admission','rejects_known_conditional_input_on_ordinary_task'),
        ('versioned-engine','p117_unopted_stock_writer_receives_conditional_input_from_exact_transition'),
        ('input-preflight','p049_input_preflight_failure_does_not_reuse_prior_escalation_trigger'),
        ('escalation-authority','p058_escalation_retry_uses_durable_current_backend_profile_tier'),
        ('admission','p117_unknown_failure_handler_input_is_checked')], 'Full installed adapter/profile matrix'),
    'whole-process-file-observer-calibration': ([
        ('versioned-engine','p117_boundary_missing_assessment_ignores_a_legacy_passing_file')],
        'Lossless process-tree observation including absent stat and unclassified paths on the stock route'),
    'atomic-triple-output-and-stale-competitor': ([
        ('versioned-engine','p117_only_frozen_missing_field_names_reach_the_retry_binding'),
        ('workflow-output-store','p117_proof_stream_exceeds_text_limit_and_survives_atomic_replay'),
        ('workflow-output-store','p117_proof_reclaimed_execution_transfers_only_submitted_bytes'),
        ('proof-recovery','cold_snapshot_proof_restore_reads_chunks_and_rechecks_revocation'),
        ('proof-recovery','proof_only_b_archive_restores_from_sidecar_without_original_raw_source'),
        ('proof-recovery','b_proof_archive_missing_refs_metadata_corruption_and_wrong_identity_hold'),
        ('proof-recovery','postgres_mixed_b_archive_recovers_actual_pg_rows_and_raw_proof_loss'),
        ('proof-recovery','postgres_proof_only_b_archive_restores_before_activation_and_missing_blob_holds'),
        ('proof-recovery','cancelled_proof_backup_retains_existing_lock_until_physical_copy_finishes'),
        ('workflow-output-store','p117_proof_headers_and_human_metadata_require_fresh_release'),
        ('workflow-output-store','p117_proof_interrupt_retry_and_wrong_execution_never_link_by_hash'),
        ('proof-http-boundary','p117_proof_http_requires_live_capabilities_and_pinned_source'),
        ('workflow-output-store','snapshot_bundle_cas_idempotency_scope_and_transaction_rollback'),
        ('retained-draft-executor','p114_acceptance_redaction_permissions_and_initial_draft'),
        ('retained-draft-executor','p114_repair_amendment_and_semantic_checks')],
        'Matched archived 9-ID repair, external wait and competing submission in the same trial'),
    'draft-and-accepted-response-crash-windows': ([
        ('mcp-versioned-read-write','p114_workflow_outputs_mcp_stages_privately_and_reads_verified_run_scoped_version'),
        ('retained-draft-executor','p114_restart_readset_and_retry_preservation'),
        ('retained-draft-executor','p114_repair_amendment_and_semantic_checks')],
        'Two archive crash windows and uninterrupted routes'),
    'approval-binding-and-external-reconciliation': ([
        ('versioned-engine','p117_verified_sandbox_requires_explicit_frozen_configuration'),
        ('review-context-receipts','review_context_native_file_receipt_preserves_snapshot_and_original_source_authorization'),
        ('review-context-receipts','review_context_native_receipt_partial_projection_failure_replays_accepted_bytes'),
        ('versioned-engine','p117_dropped_release_future_kills_descendant_holding_pipe_after_leader_exit'),
        ('release-recovery','versioned_file_control_expired_dispatch_reaches_no_receiver'),
        ('release-recovery','versioned_file_control_stale_settlement_rolls_back_both_outcomes'),
        ('release-recovery','versioned_file_control_p113_stale_settlement_preserves_receipt_frontier'),
        ('release-recovery','versioned_stalled_build_releases_capacity_and_reaps_process_group'),
        ('release-recovery','versioned_cancelled_build_releases_capacity_and_reaps_process_group'),
        ('release-recovery','versioned_matched_file_control_requires_receiver_acknowledgement'),
        ('versioned-engine','p117_boundary_approval_uses_exact_versions_without_workflow_files'),
        ('versioned-engine','p117_resume_post_approval_tasks_only_after_the_last_wait'),
        ('run-state-owner','run_state_rebuild_replaces_forged_or_missing_export_without_importing_it'),
        ('postgres-approval','p117_pg_gate_blocker_waits_only_for_a_landing_publication'),
        ('postgres-approval','p117_pg_gate_deadline_before_commit_is_retryable'),
        ('postgres-approval','p117_pg_gate_unanswered_commit_fences_the_owner'),
        ('postgres-approval','p117_pg_gate_requires_approval_pin_after_proposal_publication'),
        ('postgres-receipt','postgres_history_has_one_live_body_and_a_verified_independent_archive'),
        ('versioned-engine','p117_post_approval_absence_is_bound_to_both_verified_snapshots_and_stage'),
        ('versioned-engine','p117_post_approval_legacy_file_run_never_reuses_snapshot_absence'),
        ('versioned-engine','p117_post_approval_contention_and_eviction_use_the_compiler'),
        ('frozen-plan-cache','repeated_frozen_plan_reuses_compilation_and_returns_independent_values'),
        ('frozen-plan-cache','invalid_frozen_contract_still_fails_after_a_valid_plan_was_compiled'),
        ('frozen-plan-cache','concurrent_frozen_replays_return_equal_independent_plans'),
        ('frozen-plan-cache','encoded_budget_and_duplicate_keys_do_not_expand_retention'),
        ('scheduler-refresh','p117_empty_queue_refresh_keeps_active_max_and_validates_running_work'),
        ('scheduler-capacity','p061_unpinned_scheduler_and_contention_matrix'),
        ('release-recovery','versioned_connect_lost_acknowledgement_holds_without_another_upload'),
        ('versioned-engine','p117_approval_rejection_and_new_grant_follow_their_own_gate_attempts'),
        ('release-recovery','versioned_replay_rejects_republished_identical_git_or_connect_inputs'),
        ('release-recovery','versioned_settled_archive_is_available_for_first_upload_after_restart'),
        ('mcp-live-p117-readback','p117_readback_public_start_and_receipt_generation_after_finalizer'),
        ('receiver-delivery','p117_connect_sends_real_bytes_and_requires_receiver_acknowledgement'),
        ('mcp-force-reconcile','p117_connect_force_reconcile_preserves_original_effect'),
        ('graphql-force-reconcile','p117_force_reconcile_returns_the_verified_settlement_tool')],
        'Complete stock route and pinned external receiver across two restarts'),
    'human-files-lazy-authorization-and-old-links': ([
        ('publication-store','pinned_approval_survives_restart_and_machine_output_growth'),
        ('publication-store','large_publication_list_reads_only_reachable_sources'),
        ('publication-release','open_metadata_and_inline_text_hide_stale_read_snapshot'),
        ('human-http-boundary','human_files_http_boundary_separates_reports_and_downloads_only_the_selected_part'),
        ('human-http-boundary','human_files_http_boundary_reports_hide_denials_and_surface_receipt_outage'),
        ('human-http-boundary','human_files_http_boundary_diagnostic_requires_bound_producer_and_fresh_policy'),
        ('human-daemon-revocation','human_file_http_observes_principal_reload_on_the_normal_daemon')],
        'Full UI and list read-cost measurements'),
    'required-api-read-outage': ([
        ('versioned-engine','p117_required_read_outage_preserves_exact_generation_and_blocks_boundary'),
        ('versioned-engine','p117_right_operand_requires_readable_record_and_field'),
        ('versioned-engine','p117_branch_uses_one_frontier_for_operator_override_and_accepted_records')],
        'Operator-visible reason and calibrated observation of attempted file operations'),
    'relative-and-absolute-command-latency': ([], 'Preregistered paired DB1 workload'),
    'wal-search-catchup-and-exact-read': ([], 'Marked command and authorized search catch-up'),
    'load-restart-and-command-replay-integrity': ([
        ('startup-replay','p082_r01_startup_requeue_crash_replay_requeues_same_generation'),
        ('startup-replay','p082_r16_startup_requeue_exhausted_non_replay_holds_without_duplicating_work'),
        ('startup-replay','p082_r03_stage_recovery_snapshot_json_accessor_reads_readback'),
        ('startup-replay','p082_r05_xcode_payload_claude_default_not_standard_stale_within_grace'),
        ('startup-replay','p082_readback_accessor_tolerates_malformed_mutable_json_columns'),
        ('startup-replay','p117_startup_requeue_rejects_an_unrelated_repair_without_overwriting_it'),
        ('workflow-output-store','snapshot_bundle_cas_idempotency_scope_and_transaction_rollback')],
        'Loaded process restart, redelivery and pinned receipt comparison'),
    'rollback-preserves-frozen-modes-and-history': ([
        ('rollback','p117_rollback_stops_new_admission_and_preserves_both_snapshots'),
        ('legacy-transport-recovery','p117_snapshotless_run_keeps_file_transport_before_current_api_admission'),
        ('versioned-engine','p117_legacy_file_gate_requires_the_decision_of_its_own_attempt'),
        ('admission','p114_atomic_control_compiles_independently_of_strict_api_admission'),
        ('frozen-transport','p117_transport_is_frozen_and_legacy_snapshots_keep_the_file_contract')],
        'Close new experimental admissions while file and API runs coexist and recheck all history'),
}


def case_evidence(checks):
    declared = json.loads((CONTRACT.parent / 'failure-cases.fixture.json').read_text())
    ids = [row['case_id'] for row in declared['cases']]
    if declared.get('fixture_kind') != 'design_expectation' or len(ids) != len(set(ids)) or set(ids) != set(CASE_CHECKS):
        raise ValueError('design case identities differ from the native owner mapping')
    executed = {row['id']: row for row in checks}
    result = []
    for case in declared['cases']:
        predicates = []
        expected, remaining = CASE_CHECKS[case['case_id']]
        for owner, name in expected:
            check = executed.get(owner, {})
            matches = [test for test in check.get('passed_tests', []) if test.split('::')[-1] == name]
            matched = matches[0] if check.get('exit_code') == 0 and len(matches) == 1 else None
            predicates.append({'check':owner, 'expected_test':name, 'executed_test':matched,
                               'status':'passed' if matched else 'not_proven'})
        result.append({'case_id':case['case_id'], 'criteria':case['proposal_criteria'], 'predicates':predicates,
                       'remaining':remaining, 'native_regressions':'partial' if any(r['executed_test'] for r in predicates) else 'not_proven',
                       'full_acceptance':'not_proven'})
    return result


def write(path: Path, payload: dict) -> None:
    temp = path.with_suffix(path.suffix + '.tmp')
    temp.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + '\n')
    temp.replace(path)


# scripts/embed-control-plane-daemon.sh ships this profile. Every acceptance
# trial measures the daemon an operator runs, not its unoptimized test build.
BUILD_PROFILE = ('--release',)


def run(command: list[str], cwd: Path, log: Path) -> dict:
    started = time.monotonic()
    with log.open('wb') as output:
        try:
            status = subprocess.run(command, cwd=cwd, stdout=output, stderr=subprocess.STDOUT).returncode
        except OSError as error:
            output.write(str(error).encode()+b'\n')
            status = 127
    text = log.read_text(errors='replace')
    summaries = [int(n) for n in re.findall(r'^test result: (?:ok|FAILED)\. (\d+) passed', text, re.MULTILINE)]
    # Python verifier tests also exercise captured Rust harness transcripts.
    # Only the actual outer suite contributes to the owner's executed count.
    python_suite = re.findall(r'^Ran (\d+) tests? in [0-9.]+s$', text, re.MULTILINE)
    if python_suite:
        summaries = [int(python_suite[-1])]
    for line in text.splitlines()[-8:]:
        print(line[:1024], flush=True)
    return {'command': command, 'exit_code': status,
            'elapsed_seconds': round(time.monotonic() - started, 3), 'log': str(log),
            'log_sha256': hashlib.sha256(log.read_bytes()).hexdigest(),
            'passed_tests': [] if python_suite else re.findall(r'^test (\S+) \.\.\. ok$', text, re.MULTILINE),
            'harness_pass_counts': summaries, 'executed_tests': summaries[-1] if summaries else 0}


def main() -> int:
    if sys.argv[1:2] == ['--assess']:
        from p117_readiness import main as assess
        return assess(sys.argv[1:])
    parser = argparse.ArgumentParser(description=__doc__)
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument('--behavioral-only', action='store_true', help='run native owners (default)')
    scope.add_argument('--acceptance-trials', '--full-acceptance', action='store_true',
                       help='collect partial acceptance trials; qualified cutover evidence remains separate')
    parser.add_argument('--out', type=Path)
    parser.add_argument('--binary', type=Path)
    parser.add_argument('--archives', type=Path, default=os.environ.get('CHAINWORKS_P117_ARCHIVES'))
    args = parser.parse_args()
    parent = Path(os.environ.get('CHAINWORKS_GATE_REPORT_DIR', '/private/tmp/chainworks-p117-gate'))
    out = (args.out or parent / ('p117-' + time.strftime('%Y%m%dT%H%M%SZ', time.gmtime()) + '-' + uuid.uuid4().hex[:8])).expanduser().resolve()
    supplied = args.binary.expanduser().resolve() if args.binary else None
    archives = args.archives.expanduser().resolve() if args.archives else None
    out.mkdir(parents=True, exist_ok=False)
    initial = source_manifest()
    write(out/'source-manifest.json', initial)
    report = {'schema_version':'p117_native_gate_report_v2', 'scope':'acceptance_trials' if args.acceptance_trials else 'behavioral',
              'source_sha256':manifest_digest(initial), 'behavioral_status':'running', 'full_cutover_status':'hold',
              'acceptance_trial_status':'not_run', 'checks':[], 'obligations':obligations(),
              'historical_relative_retry':relative_history(), 'behavioral_failures':[], 'trial_failures':[]}
    destination = out / 'report.json'

    def save():
        report['missing_acceptance'] = [key for key, row in report['obligations'].items() if row['status'] != 'passed']
        write(destination, report)

    def stopped(number, frame):
        raise SystemExit('stopped by ' + signal.Signals(number).name)

    # A plain SIGTERM would skip the report below and leave PostgreSQL running.
    previous = signal.signal(signal.SIGTERM, stopped)
    try:
        return collect(args, out, supplied, archives, report, save)
    except BaseException as error:
        # An aborted gate states so. A report left at "running" looks alive forever.
        for field in ('behavioral_status', 'acceptance_trial_status'):
            if report[field] == 'running':
                report[field] = 'interrupted'
        report['interrupted_by'] = ': '.join(filter(None, (type(error).__name__, str(error))))
        save()
        raise
    finally:
        signal.signal(signal.SIGTERM, previous)


def collect(args, out, supplied, archives, report, save) -> int:
    save()
    print(f'P117 reports: {out}', flush=True)
    for name, command in [
        ('declaration',[str(ROOT/'scripts/lint-rollout-contract'),str(CONTRACT)]),
        ('receiver-oracle',[sys.executable,'-E','-B',str(ROOT/'scripts/tests/p117-receiver-test.py')]),
        ('gate-evidence',[sys.executable,'-E','-B',str(ROOT/'scripts/tests/p117_gate_evidence_test.py')]),
        ('response-oracle',[sys.executable,'-E','-B',str(ROOT/'scripts/tests/p117_response_test.py')]),
        ('load-oracle',[sys.executable,'-E','-B',str(ROOT/'scripts/tests/p117_load_test.py')]),
        ('readiness-oracle',[sys.executable,'-E','-B',str(ROOT/'scripts/tests/p117_readiness_test.py')]),
        ('route-journal-oracle',[sys.executable,'-E','-B',str(ROOT/'scripts/tests/p117_route_journal_test.py')]),
        ('file-trace-oracle',[sys.executable,'-E','-B',str(ROOT/'scripts/tests/p117_file_trace_test.py')]),
        ('editor-protocol',[sys.executable,'-E','-B',str(ROOT/'scripts/tests/p117_study_protocol_test.py')]),
    ]:
        result = run(command, ROOT, out / f'{name}.log')
        report['checks'].append({'id':name,**result})
        if result['exit_code']:
            report['behavioral_failures'].append(name)
    with isolated_postgres(out):
        for name, arguments in TESTS:
            print(f'P117 native check: {name}', flush=True)
            extra = ['--show-output'] if name in ('profile-adapters','publication-store') else []
            if name in ('postgres-approval', 'postgres-receipt', 'proof-recovery', 'physical-loss', 'reviewer-retry',
                        'publication-barrier'):
                extra.append('--include-ignored')
            threads = 1 if name in ('proof-recovery', 'startup-replay') else 2
            result = run([str(ROOT/'scripts/cargo-managed'),'test','--locked','--offline',*arguments,'--',f'--test-threads={threads}',*extra],
                         ROOT/'control-plane',out/f'{name}.log')
            report['checks'].append({'id':name,**result})
            if result['exit_code'] or not result['passed_tests'] or result['executed_tests'] == 0:
                report['behavioral_failures'].append(name)
            save()
    report['case_evidence'] = case_evidence(report['checks'])
    for case in report['case_evidence']:
        for predicate in case['predicates']:
            if not predicate['executed_test']:
                report['behavioral_failures'].append('missing_test:'+predicate['expected_test'])
    report['native_source_sha256'] = manifest_digest(source_manifest())
    report['final_source_sha256'] = report['native_source_sha256']
    if report['native_source_sha256'] != report['source_sha256']:
        report['behavioral_failures'].append('source_changed_during_native_checks')
    report['behavioral_status'] = 'fail' if report['behavioral_failures'] else 'pass'
    save()
    if args.acceptance_trials and not report['behavioral_failures']:
        report['acceptance_trial_status'] = 'running'
        save()
        try:
            build = run([str(ROOT/'scripts/cargo-managed'),'build',*BUILD_PROFILE,'--locked','--offline','--message-format=json',
                         '-p','daemon','--bin','control-plane'], ROOT/'control-plane',out/'current-daemon-build.log')
            report['checks'].append({'id':'current-daemon-build',**build})
            if build['exit_code']:
                raise ValueError('current daemon build failed')
            artifacts = set()
            for line in Path(build['log']).read_text().splitlines():
                if not line.startswith('{'):
                    continue
                message = json.loads(line)
                if (message.get('reason') == 'compiler-artifact' and message['target']['name']=='control-plane'
                        and 'bin' in message['target']['kind'] and message.get('executable')):
                    artifacts.add(Path(message['executable']).resolve())
            if len(artifacts) != 1:
                raise ValueError('expected one Cargo-reported daemon executable')
            built, = artifacts
            candidate = pin_candidate(built, supplied, out/'control-plane')
            report['daemon_binary_sha256'] = sha256(candidate)
            command = [sys.executable,'-E','-B',str(ROOT/'scripts/p117_acceptance.py'),'--binary',str(candidate),
                       '--sha256',report['daemon_binary_sha256'],'--out',str(out/'acceptance'),
                       '--source-sha256',report['source_sha256'], '--build-artifact',str(built)]
            if archives:
                command += ['--archives',str(archives)]
            result = run(command, ROOT, out/'acceptance.log')
            report['checks'].append({'id':'current-binary-acceptance-trials',**result})
            measured = json.loads((out/'acceptance/summary.json').read_text())
            if set(measured['obligations']) != set(report['obligations']):
                raise ValueError('trial report omitted obligation identities')
            report['acceptance_trials'] = measured
            report['obligations'] = measured['obligations']
            report['trial_failures'].extend(measured['failed_trials'])
            if result['exit_code'] not in (0,2):
                report['trial_failures'].append('acceptance_trial_execution_failed')
        except (OSError,ValueError,KeyError) as error:
            report['trial_failures'].append(str(error))
        report['acceptance_trial_status'] = 'failed' if report['trial_failures'] else 'partial'
        report['final_source_sha256'] = manifest_digest(source_manifest())
        if report['final_source_sha256'] != report['native_source_sha256']:
            report['trial_failures'].append('source_changed_during_acceptance_trials')
            report['acceptance_trial_status'] = 'failed'
    save()
    print(f"P117 behavioral {report['behavioral_status']}, acceptance trials {report['acceptance_trial_status']}, full cutover hold. {out / 'report.json'}", flush=True)
    if report['behavioral_failures'] or report['trial_failures']:
        return 1
    return 2 if args.acceptance_trials else 0


if __name__ == '__main__':
    raise SystemExit(main())
