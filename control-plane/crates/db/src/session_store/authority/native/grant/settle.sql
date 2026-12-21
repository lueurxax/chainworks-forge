-- The caller holds both run images and the progress row. Re-evaluate the
-- exact frozen plan, pending request and attempt on the *next* statement
-- snapshot. No preflight read may grant a different version of the stage.
WITH guards AS NOT MATERIALIZED (
 SELECT * FROM public.publication_guards WHERE store_id=$1
), selected AS MATERIALIZED (
 SELECT a.identity AS approval, s.identity AS stage
 FROM guards a
 JOIN guards b ON b.relation='approvals' AND b.identity=a.identity
 JOIN guards link ON link.relation='workflow_gate_approval_attempts' AND link.identity=a.identity
 JOIN guards s ON s.relation='control_stage_executions' AND s.identity=link.facts->>'stage_execution_id'
 JOIN guards t ON t.relation='stage_executions' AND t.identity=s.identity
 JOIN guards inbox ON inbox.relation='control_approval_inbox' AND inbox.identity=a.identity
 WHERE a.relation='control_approvals' AND a.identity=$2
 AND a.facts->>'id'=$2 AND b.facts->>'id'=$2 AND link.facts->>'approval_id'=$2
 AND a.facts->>'run_id'=$3 AND b.facts->>'run_id'=$3 AND inbox.facts->>'run_id'=$3
 AND a.facts->>'stage_id'=$4 AND b.facts->>'stage_id'=$4 AND inbox.facts->>'stage_id'=$4
 AND inbox.facts->>'approval_id'=$2 AND inbox.facts->>'requested_at'=a.facts->>'requested_at'
 AND a.facts->>'decision'='requested' AND b.facts->>'decision'='requested'
 AND a.facts->>'decided_at' IS NULL AND b.facts->>'decided_at' IS NULL
 AND a.facts->>'expires_at' IS NULL AND a.facts->>'repaired_at' IS NULL
 AND s.facts->>'id'=s.identity AND t.facts->>'id'=s.identity
 AND s.facts->>'run_id'=$3 AND t.facts->>'run_id'=$3
 AND s.facts->>'stage_id'=$4 AND t.facts->>'stage_id'=$4
 AND s.facts->>'status'='waiting_approval' AND t.facts->>'status'='waiting_approval'
 AND s.facts->>'stage_type'='manual_gate' AND t.facts->>'stage_type'='manual_gate'
 AND s.facts->>'iteration'=t.facts->>'iteration'
 AND s.facts->>'attempt_number'=t.facts->>'attempt_number'
 AND s.facts->>'completed_at' IS NULL AND t.facts->>'completed_at' IS NULL
 AND s.facts->>'settlement_kind' IS NULL
 AND s.identity=(SELECT n.identity FROM guards n JOIN guards seq ON seq.relation='stage_executions'
               AND seq.identity=n.identity
      WHERE n.relation='control_stage_executions' AND n.facts->>'run_id'=$3 AND n.facts->>'stage_id'=$4
      ORDER BY (n.facts->>'iteration')::bigint DESC,(n.facts->>'attempt_number')::bigint DESC,
               n.facts->>'started_at' COLLATE "C" DESC,(seq.facts->>'rowid')::bigint DESC LIMIT 1)
 AND NOT EXISTS (SELECT 1 FROM guards
    WHERE relation='review_source_quarantine' OR (facts->>'run_id'=$3 AND (
       (relation IN ('control_approvals','approvals') AND facts->>'decision' IN ('requested','pending') AND identity<>$2)
       OR (relation IN ('control_stage_executions','stage_executions') AND facts->>'status'='waiting_approval'
            AND identity<>s.identity))))
), changed AS (
 UPDATE public.publication_guards g SET facts=g.facts || CASE
   WHEN g.relation='control_approvals' THEN jsonb_build_object('decision','granted','decided_at',$5::text,
        'comment',coalesce($6::text,g.facts->>'comment'))
   WHEN g.relation='approvals' THEN jsonb_build_object('decision','granted','decided_at',$5::text)
   WHEN g.relation='control_stage_executions' THEN jsonb_build_object('status','completed',
        'settlement_kind','completed','completed_at',$5::text)
   WHEN g.relation='stage_executions' THEN jsonb_build_object('status','completed','completed_at',$5::text)
   ELSE jsonb_build_object('status','running') END
 FROM selected sel
 WHERE g.store_id=$1 AND (
    (g.relation IN ('control_runs','runs') AND g.identity=$3 AND g.facts->>'status'='waiting_approval')
    OR (g.relation IN ('control_approvals','approvals') AND g.identity=sel.approval AND g.facts->>'decision'='requested')
    OR (g.relation IN ('control_stage_executions','stage_executions') AND g.identity=sel.stage AND g.facts->>'status'='waiting_approval'))
 RETURNING sel.stage
)
SELECT stage FROM changed GROUP BY stage HAVING count(*)=6
