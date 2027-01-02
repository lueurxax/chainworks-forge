#[path = "../../../test-support/carry-forward/storage.rs"]
#[allow(dead_code)]
mod continuation_fixture;
use db::test_postgres as registered_pool;

use chrono::Utc;
use db::repos::run_continuations as c;
use domain::{
    approval::{Approval, ApprovalDecision},
    ids::{RunId, StageExecutionId},
    run::Run,
    run_carry_forward::{ApprovalEvidenceV1, ContentDigest},
};
use sqlx::PgPool;

async fn successor() -> (PgPool, Run, ApprovalEvidenceV1) {
    let pool = registered_pool::registered_pool().await;
    let source = RunId::new();
    let idea = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Idea','Body','2026-09-20T00:00:00Z')").bind(idea.to_string()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES ($1,$2,'blocked','workflow','Workflow','/source','/source/meta','2026-09-20T00:00:00Z')")
        .bind(source.to_string()).bind(idea.to_string()).execute(&pool).await.unwrap();
    let op = c::reserve(
        &pool,
        &continuation_fixture::reservation(source.to_string(), "fixture"),
    )
    .await
    .unwrap();
    let claim = c::claim_preparation(&pool).await.unwrap().unwrap();
    let prepared = continuation_fixture::finish_preparation(
        &pool,
        &op.operation_id,
        claim.generation,
        "materialize",
        "manifest.json",
    )
    .await;
    let run:Run=serde_json::from_value(serde_json::json!({
        "id":op.reserved_successor_run_id,"idea_id":idea,"status":"pending","workflow_id":"proposal_to_release",
        "workflow_title":"Current","workspace_root":"/repo","artifact_root":"/new/meta","chainworks_meta_root":"/new/meta","worktree_root":"/new/checkout",
        "started_at":"2026-09-20T00:00:00Z","current_state":"review","workflow_snapshot_hash":"e".repeat(64),"catalog_snapshot_hash":"f".repeat(64)
    })).unwrap();
    c::activate(
        &pool,
        &op.operation_id,
        prepared.version,
        &"d".repeat(64),
        &run,
    )
    .await
    .unwrap();
    let evidence = ApprovalEvidenceV1 {
        source_run_id: source,
        successor_run_id: run.id,
        manifest_sha256: ContentDigest::from_sha256_hex(&"d".repeat(64)).unwrap(),
        proposal_sha256: ContentDigest::of(b"proposal"),
        code_sha256: ContentDigest::of(b"code"),
        workflow_snapshot_hash: ContentDigest::from_sha256_hex(&"e".repeat(64)).unwrap(),
        catalog_snapshot_hash: ContentDigest::from_sha256_hex(&"f".repeat(64)).unwrap(),
        capability_delta_sha256: ContentDigest::of(b"delta"),
        unresolved_findings_sha256: ContentDigest::of(b"findings"),
    };
    (pool, run, evidence)
}

async fn stage(pool: &PgPool, run: RunId) -> StageExecutionId {
    let id = StageExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'implementation_gate','Gate','waiting_approval',$3)")
        .bind(id.to_string()).bind(run.to_string()).bind(Utc::now().to_rfc3339()).execute(pool).await.unwrap();
    // A request is bound only while its run is active at this very gate.
    sqlx::query("UPDATE runs SET current_state='implementation_gate',status='running' WHERE id=$1")
        .bind(run.to_string()).execute(pool).await.unwrap();
    id
}

fn approval(run: RunId) -> Approval {
    Approval {
        stage_id: "implementation_gate".into(),
        decision: ApprovalDecision::Requested,
        ..crate::test_records::test_approval(run)
    }
}

async fn seed_bound() -> (PgPool, Run, ApprovalEvidenceV1, StageExecutionId, Approval) {
    let (pool, run, evidence) = successor().await;
    let stage = stage(&pool, run.id).await;
    let approval = approval(run.id);
    db::repos::run_continuation_approvals::create(&pool, &approval, stage, &evidence)
        .await
        .unwrap();
    (pool, run, evidence, stage, approval)
}

async fn seed_granted() -> (PgPool, Run, ApprovalEvidenceV1, StageExecutionId, Approval) {
    let (pool, run, evidence, stage, approval) = seed_bound().await;
    db::repos::approvals::resolve(
        &pool,
        approval.id,
        ApprovalDecision::Granted,
        Utc::now(),
        None,
    )
    .await
    .unwrap();
    (pool, run, evidence, stage, approval)
}

async fn assert_resolution_rejected(
    pool: &PgPool,
    approval_id: domain::ids::ApprovalId,
    stage: StageExecutionId,
    evidence: &ApprovalEvidenceV1,
    context: &str,
) {
    let mut tx = db::writer::begin_repository_transaction(pool, "approvals.resolve")
        .await
        .unwrap();
    assert!(
        db::repos::run_continuation_approvals::validate_resolution_tx(
            &mut tx,
            approval_id,
            stage,
            evidence,
        )
        .await
        .is_err(),
        "{context}"
    );
    tx.rollback().await.unwrap();
}

async fn current_binding(
    pool: &PgPool,
    run_id: RunId,
) -> db::repos::run_continuation_approvals::BindingRecord {
    db::repos::run_continuation_approvals::current(pool, run_id, "implementation_gate")
        .await
        .unwrap()
        .unwrap()
}

async fn approval_decision(pool: &PgPool, id: domain::ids::ApprovalId) -> ApprovalDecision {
    db::repos::approvals::find_by_id(pool, id)
        .await
        .unwrap()
        .unwrap()
        .decision
}

async fn authorizes_granted(
    pool: &PgPool,
    run_id: RunId,
    stage: StageExecutionId,
    evidence: &ApprovalEvidenceV1,
) -> bool {
    db::repos::run_continuation_approvals::authorizes(
        pool,
        run_id,
        "implementation_gate",
        stage,
        evidence,
        ApprovalDecision::Granted,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn exact_binding_resolution_and_single_dispatch_consumption() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence, stage, approval) = seed_bound().await;
    let mut changed = evidence.clone();
    changed.code_sha256 = ContentDigest::of(b"changed");
    assert_resolution_rejected(&pool, approval.id, stage, &changed, "changed code").await;
    let mut tx = db::writer::begin_repository_transaction(&pool, "approvals.resolve").await.unwrap();
    b::validate_resolution_tx(&mut tx, approval.id, stage, &evidence).await.unwrap();
    db::repos::approvals::resolve_tx(&mut tx, approval.id, ApprovalDecision::Granted, Utc::now(), None).await.unwrap();
    tx.commit().await.unwrap();
    assert!(authorizes_granted(&pool, run.id, stage, &evidence).await);
    assert!(!authorizes_granted(&pool, run.id, StageExecutionId::new(), &evidence).await);
    b::consume(&pool, approval.id, stage, &evidence, "transition-1").await.unwrap();
    assert!(b::consume(&pool, approval.id, stage, &evidence, "transition-2").await.is_err());
    b::consume(&pool, approval.id, stage, &evidence, "transition-1").await.unwrap();
}

#[tokio::test]
async fn later_gate_supersedes_binding_without_rewriting_historical_decision() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence, old_stage, old) = seed_granted().await;
    let new_stage = stage(&pool, run.id).await;
    b::create(&pool, &approval(run.id), new_stage, &evidence).await.unwrap();
    assert_eq!(approval_decision(&pool, old.id).await, ApprovalDecision::Granted);
    assert!(!authorizes_granted(&pool, run.id, old_stage, &evidence).await);
    assert_resolution_rejected(&pool, old.id, old_stage, &evidence, "superseded gate").await;
    assert_eq!(
        pg_test_support::scalar!(i64; &pool, "SELECT COUNT(*) FROM run_continuation_approval_bindings WHERE status='current'"),
        1
    );
}

#[tokio::test]
async fn repair_holds_same_stage_terminal_or_nonterminal_prior_binding() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence, old_stage, old) = seed_bound().await;
    db::repos::approvals::resolve(&pool, old.id, ApprovalDecision::Rejected, Utc::now(), None).await.unwrap();
    let fresh = approval(run.id);
    assert!(b::repair_missing(&pool, &fresh, old_stage, &evidence).await.is_err(), "same-stage terminal binding must not be replaced");
    let new_stage = stage(&pool, run.id).await;
    assert!(b::repair_missing(&pool, &fresh, new_stage, &evidence).await.is_err(), "prior stage must be durably terminal");
    sqlx::query("UPDATE stage_executions SET status='completed' WHERE id=$1")
        .bind(old_stage.to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert!(b::repair_missing(&pool, &fresh, new_stage, &evidence).await.unwrap());
    assert!(!b::repair_missing(&pool, &approval(run.id), new_stage, &evidence).await.unwrap());
    assert_eq!(current_binding(&pool, run.id).await.approval_id, fresh.id.to_string());
    assert_eq!(approval_decision(&pool, old.id).await, ApprovalDecision::Rejected);
}

#[tokio::test]
async fn resolution_rechecks_frozen_policy_in_the_decision_transaction() {
    let (pool, run, evidence, stage, approval) = seed_bound().await;
    sqlx::query("UPDATE runs SET catalog_snapshot_hash=$1 WHERE id=$2")
        .bind("9".repeat(64))
        .bind(run.id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert_resolution_rejected(
        &pool,
        approval.id,
        stage,
        &evidence,
        "a fresh preflight must not authorize a changed frozen tuple at commit",
    )
    .await;
}

#[tokio::test]
async fn consumed_entry_without_started_execution_rejects_code_drift() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence, stage, approval) = seed_granted().await;
    b::consume(&pool, approval.id, stage, &evidence, "entry-1").await.unwrap();
    assert!(
        !authorizes_granted(&pool, run.id, stage, &evidence).await,
        "a consumed entry cannot authorize a later gate transition"
    );
    let mut changed = evidence.clone();
    changed.code_sha256 = ContentDigest::of(b"implementation after authorized entry");
    assert!(b::consume(&pool, approval.id, stage, &changed, "entry-1").await.is_err(), "snapshot authorization is not evidence of started execution");
    assert!(b::consume(&pool, approval.id, stage, &changed, "entry-2").await.is_err());
    changed.proposal_sha256 = ContentDigest::of(b"unreviewed scope");
    assert!(b::consume(&pool, approval.id, stage, &changed, "entry-1").await.is_err());
}

#[tokio::test]
async fn snapshot_admission_and_prompt_sent_cas_replay_keep_exact_identity() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence, gate, approval) = seed_granted().await;
    b::consume(&pool, approval.id, gate, &evidence, "entry").await.unwrap();
    let preparation = StageExecutionId::new();
    let execution = domain::ids::AgentExecutionId::new();
    let snapshot = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE runs SET current_state='prepare' WHERE id=$1")
        .bind(run.id.to_string()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'prepare','Prepare','running',$3)")
        .bind(preparation.to_string()).bind(run.id.to_string()).bind(&now).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,status,provider,started_at) VALUES ($1,$2,'fixture','running','fixture',$3)")
        .bind(execution.to_string()).bind(preparation.to_string()).bind(&now).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,provider,is_pinned,created_at) VALUES ($1,$2,'prepare','engine','approved_proposal','approved_proposal','markdown','/fixture/snapshot',$3,'engine',1,$4)")
        .bind(&snapshot).bind(run.id.to_string()).bind(evidence.proposal_sha256.as_str().trim_start_matches("sha256:")).bind(&now).execute(&pool).await.unwrap();
    macro_rules! pin { ($s:expr) => { b::pin_snapshot(&pool, approval.id, "entry", $s, "prepare") }; }
    let admit = || b::admit_execution(&pool, approval.id, "entry", &snapshot, preparation, execution, &evidence);
    macro_rules! sent { ($e:expr, $p:expr, $x:expr) => { b::record_prompt_sent(&pool, approval.id, $e, &snapshot, $p, $x) }; }
    pin!(&snapshot).await.unwrap();
    pin!(&snapshot).await.unwrap();
    assert!(pin!(&uuid::Uuid::new_v4().to_string()).await.is_err());
    assert!(sent!("entry", preparation, execution).await.is_err(), "PromptSent requires exact prior admission");
    pg_test_support::execute!(&pool, "UPDATE artifacts SET is_pinned=0 WHERE id=$1", &snapshot);
    assert!(admit().await.is_err(), "snapshot metadata changed after preflight must fail at admission commit");
    pg_test_support::execute!(&pool, "UPDATE artifacts SET is_pinned=1 WHERE id=$1", &snapshot);
    admit().await.unwrap();
    admit().await.unwrap();
    assert!(current_binding(&pool, run.id).await.first_execution_started_at.is_none());
    assert!(sent!("wrong-entry", preparation, execution).await.is_err());
    assert!(sent!("entry", preparation, domain::ids::AgentExecutionId::new()).await.is_err());
    sent!("entry", preparation, execution).await.unwrap();
    let started = current_binding(&pool, run.id).await;
    sent!("entry", preparation, execution).await.unwrap();
    assert_eq!(started.first_execution_started_at, current_binding(&pool, run.id).await.first_execution_started_at);
    assert!(sent!("entry", preparation, domain::ids::AgentExecutionId::new()).await.is_err());
    let mut changed = evidence.clone();
    changed.code_sha256 = ContentDigest::of(b"legitimate edits after PromptSent");
    assert!(sent!("entry", StageExecutionId::new(), execution).await.is_err(), "replay must retain the exact admitted stage owner");
    b::consume(&pool, approval.id, gate, &changed, "entry").await.unwrap();
    changed.proposal_sha256 = ContentDigest::of(b"unreviewed proposal");
    assert!(b::consume(&pool, approval.id, gate, &changed, "entry").await.is_err());
}

#[tokio::test]
async fn binding_insert_failure_rolls_back_approval_and_supersession() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence, _first_stage, first) = seed_bound().await;
    let next_stage = stage(&pool, run.id).await;
    let next = approval(run.id);
    let store_id: uuid::Uuid = sqlx::query_scalar::<_, String>("SELECT current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await
        .unwrap()
        .parse()
        .unwrap();
    let trig = format!("fail_binding_insert_{}", uuid::Uuid::new_v4().simple());
    let sql = format!(
        "CREATE FUNCTION {trig}_fn() RETURNS TRIGGER LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected binding write failure'; END; $$; \
         CREATE TRIGGER {trig} BEFORE INSERT ON public.publication_guards FOR EACH ROW WHEN (NEW.relation='run_continuation_approval_bindings' AND NEW.store_id='{store_id}') EXECUTE FUNCTION {trig}_fn();",
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&pool).await.unwrap();
    assert!(b::create(&pool, &next, next_stage, &evidence).await.is_err());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP TRIGGER {trig} ON public.publication_guards; DROP FUNCTION {trig}_fn();"
    )))
    .execute(&pool)
    .await
    .unwrap();
    assert!(db::repos::approvals::find_by_id(&pool, next.id).await.unwrap().is_none());
    assert_eq!(current_binding(&pool, run.id).await.approval_id, first.id.to_string());
}

#[tokio::test]
async fn resolution_rejects_every_changed_evidence_dimension() {
    let (pool, _run, evidence, stage, approval) = seed_bound().await;
    for dimension in 0..9 {
        let mut changed = evidence.clone();
        let digest = ContentDigest::of(b"different evidence");
        match dimension {
            0 => changed.source_run_id = RunId::new(),
            1 => changed.successor_run_id = RunId::new(),
            2 => changed.manifest_sha256 = digest,
            3 => changed.proposal_sha256 = digest,
            4 => changed.code_sha256 = digest,
            5 => changed.workflow_snapshot_hash = digest,
            6 => changed.catalog_snapshot_hash = digest,
            7 => changed.capability_delta_sha256 = digest,
            _ => changed.unresolved_findings_sha256 = digest,
        }
        assert_resolution_rejected(&pool, approval.id, stage, &changed, &format!("dimension {dimension}")).await;
    }
    assert_eq!(approval_decision(&pool, approval.id).await, ApprovalDecision::Requested);
}

#[tokio::test]
async fn newer_waiting_execution_invalidates_old_preflight_before_binding_creation() {
    let (pool, run, evidence, first_stage, approval) = seed_bound().await;
    let _next_stage = stage(&pool, run.id).await;
    assert_resolution_rejected(
        &pool,
        approval.id,
        first_stage,
        &evidence,
        "latest exact gate execution must be rechecked inside the decision transaction",
    )
    .await;
}

#[tokio::test]
async fn newer_gate_prevents_old_binding_creation() {
    let (pool, run, evidence) = successor().await;
    let first_stage = stage(&pool, run.id).await;
    let _next_stage = stage(&pool, run.id).await;
    let old = approval(run.id);
    assert!(
        db::repos::run_continuation_approvals::create(&pool, &old, first_stage, &evidence).await.is_err(),
        "a delayed creator must not bind an older gate execution"
    );
    assert!(db::repos::approvals::find_by_id(&pool, old.id).await.unwrap().is_none());
}

#[tokio::test]
async fn newer_gate_prevents_old_entry_consumption() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence, first_stage, old) = seed_granted().await;
    let _next_stage = stage(&pool, run.id).await;
    assert!(
        b::consume(&pool, old.id, first_stage, &evidence, "old-entry").await.is_err(),
        "a newer gate must invalidate an older dispatch preflight"
    );
    assert!(current_binding(&pool, run.id).await.consumed_transition_id.is_none());
}

#[tokio::test]
async fn concurrent_missing_request_repairs_publish_one_pending_generation() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence) = successor().await;
    let stage = stage(&pool, run.id).await;
    let (first, second) = (approval(run.id), approval(run.id));
    let (left, right) = tokio::join!(
        b::repair_missing(&pool, &first, stage, &evidence),
        b::repair_missing(&pool, &second, stage, &evidence),
    );
    assert_ne!(left.unwrap(), right.unwrap());
    let approvals = db::repos::approvals::list_by_run(&pool, run.id).await.unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].decision, ApprovalDecision::Requested);
    let binding = current_binding(&pool, run.id).await;
    assert_eq!(binding.generation, 1);
    assert_eq!(binding.approval_id, approvals[0].id.to_string());
}

#[tokio::test]
async fn missing_binding_with_existing_request_holds_without_replacement() {
    use db::repos::run_continuation_approvals as b;
    let (pool, run, evidence) = successor().await;
    let stage = stage(&pool, run.id).await;
    let orphan = approval(run.id);
    db::repos::approvals::insert(&pool, &orphan).await.unwrap();
    assert!(b::repair_missing(&pool, &approval(run.id), stage, &evidence).await.is_err());
    assert!(b::current(&pool, run.id, "implementation_gate").await.unwrap().is_none());
    let approvals = db::repos::approvals::list_by_run(&pool, run.id).await.unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, orphan.id);
    assert_eq!(approvals[0].decision, ApprovalDecision::Requested);
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;
