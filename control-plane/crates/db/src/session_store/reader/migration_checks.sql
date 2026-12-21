-- Check the same eight data invariants as the P083 migration descriptors.
-- The ledger is written at PostgreSQL provisioning after all eight checks pass.
WITH installed AS (
    SELECT identity::bigint AS version, facts->>'installed_on' AS installed_on, facts->>'sha256' AS checksum
    FROM public.publication_guards WHERE store_id=$1 AND relation='control_p083_migrations'
      AND facts->>'success'='1' AND facts->>'version'=identity
      AND (facts->>'execution_revision')::bigint=forge.revision()
), counts(version, violations) AS (
    SELECT 87, count(*) FROM public.publication_guards
    WHERE store_id=$1 AND relation='control_artifact_lineage' AND facts->>'artifact_role'='report'
      AND facts->>'active'='1' AND (facts->>'report_kind' IS NULL OR facts->>'report_kind' NOT IN
      ('proposal_current','proposal_revision_summary','proposal_feedback_coverage',
       'review_summary','run_report','release_receipt','evidence_pack'))
    UNION ALL
    SELECT 88, count(*) FROM (
        SELECT 1 FROM public.publication_guards
        WHERE store_id=$1 AND relation='control_command_idempotency'
        GROUP BY facts->>'principal_id', facts->>'request_id', facts->>'lease_generation'
        HAVING count(*)>1
    ) duplicate_leases
    UNION ALL
    SELECT 89, count(*) FROM public.publication_guards
    WHERE store_id=$1 AND relation='control_shutdown_interrupted_receipts'
      AND (facts->>'interrupted_state'='queued_no_signal') = (facts->>'queue_rank' IS NULL)
    UNION ALL
    SELECT 90, count(*) FROM (
        SELECT 1 FROM public.publication_guards
        WHERE store_id=$1 AND relation='control_cancel_late_output_overflow'
        GROUP BY facts->>'scope', facts->>'normalized_run_id', facts->>'normalized_provider_session_id',
                 facts->>'cancellation_epoch', facts->>'overflow_kind'
        HAVING count(*)>1
    ) duplicate_overflows
    UNION ALL
    SELECT 91, count(*) FROM public.publication_guards
    WHERE store_id=$1 AND relation='control_p083_enforcement_mode_transition_journal'
      AND facts->>'transition_state'='transitioning' AND facts->>'commit_marker' IS NOT NULL
    UNION ALL
    SELECT 92, count(*) FROM (
        SELECT identity FROM public.publication_guards
        WHERE store_id=$1 AND relation='control_durable_monotonic_clock_samples'
          AND facts->>'sample_state'='baseline'
        UNION ALL
        SELECT sample_id FROM public.execution_clock_baselines
        WHERE store_id=$1 AND sample_state='baseline'
    ) clocks
    UNION ALL
    SELECT 93, count(*) FROM public.provider_cancellation_intents
    WHERE store_id=$1 AND intent_state IN ('shutdown_started','settled') AND shutdown_epoch IS NULL
    UNION ALL
    SELECT 94, count(*) FROM public.publication_guards
    WHERE store_id=$1 AND relation='control_shutdown_signal_side_effects'
      AND facts->>'intent_state' NOT IN ('planned','dispatching','issued','observed','suppressed','identity_mismatch')
)
SELECT installed.version, installed.installed_on, counts.violations, installed.checksum
FROM installed JOIN counts USING(version) ORDER BY installed.version
