// boundary-no-op: waveaj-aj2 test-only consolidation and SQLite->PG drift cleanup; APIs and boundaries unchanged.
#[path = "p039_fixture/repository.rs"]
#[allow(dead_code)]
mod repository;
#[path = "p039_fixture/successor.rs"]
#[allow(dead_code)]
mod successor;
use repository::{git, git_commit, write_mk as write_file_mk};

use domain::agent::{AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement};
use domain::ids::{AgentExecutionId, RunId};
use domain::run_carry_forward::{canonical_digest, ContentDigest, EntryRole};
use domain::run_carry_forward_api::{CarryForwardEntryV1, HistoricalApprovalRelation, RunCarryForwardPreviewPageV1};
use engine::run_carry_forward::manifest::ManifestV1;
use engine::run_carry_forward::preview::{
    self as preview_types, preview, source_semantic_witness, verify_current_target, wire_manifest_entry, wire_page,
    InputReference, PreparedPlan, PreviewError, PreviewInput, PreviewOutcome, PreviewPage,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt, path::{Path, PathBuf}};

const PREPARE: &str = "state_7_implementation_started";
const REVIEW: &str = "state_4_proposal_reviewed";
const DRAFT: &str = "state_2_proposal_drafted";
const HISTORICAL_BACKLOG: &[u8] = b"schema_version: implementation_backlog_v1\nproposal_revision_id: p095-refined-v16\nstatus: ready_for_implementation\nbacklog_items:\n  - id: P095-IMPL-001\n    title: Durable causal ordinals\n    owner_class: reliability\n    description: Preserve event ordering across restarts.\n    state: open\n    extra_context: do not drop unresolved findings\n";

macro_rules! by_id { ($p:expr, $id:expr) => { $p.inputs().iter().find(|i| i.original_artifact_id == $id).unwrap() }; }
macro_rules! entry_rel { ($p:expr, $rel:expr) => { $p.plan().entries.iter().find(|e| e.key.relative_path == $rel).unwrap() }; }

fn wire_entry_val(entry: &impl serde::Serialize) -> Value {
    serde_json::to_value(wire_manifest_entry(&serde_json::to_value(entry).unwrap()).unwrap()).unwrap()
}

async fn count_table(pool: &PgPool, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}"))).fetch_one(pool).await.unwrap()
}

async fn seed_reserved_continuation(conn: &mut sqlx::PgConnection, src: &str, idea: &str, op: &str, succ: &str, journal: &str) {
    sqlx::query("INSERT INTO command_journal(id,command_type,payload_json,run_id,created_at) VALUES ($1,'ContinueBlocked','{}',$2,'2026-09-20')")
        .bind(journal).bind(src).execute(&mut *conn).await.unwrap();
    sqlx::query("INSERT INTO run_continuations(operation_id,source_run_id,idea_id,reserved_successor_run_id,caller_fingerprint,caller_request_id,intent_sha256,profile,plan_ref,plan_sha256,target_ref,source_witness_sha256,journal_id,created_at,updated_at,deadline_at) VALUES ($1,$2,$3,$4,'fixture',$5,$6,'implementation_restart_v1','plan',$7,'target',$8,$9,'2026-09-20','2026-09-20','2026-09-21')")
        .bind(op).bind(src).bind(idea).bind(succ).bind(uuid::Uuid::new_v4().to_string())
        .bind("a".repeat(64)).bind("b".repeat(64)).bind("c".repeat(64)).bind(journal)
        .execute(&mut *conn).await.unwrap();
    sqlx::query("INSERT INTO run_execution_fences(source_run_id,operation_id,generation,disposition,created_at) VALUES ($1,$2,1,'reserved','2026-09-20')")
        .bind(src).bind(op).execute(&mut *conn).await.unwrap();
}

struct Fixture { _temp: tempfile::TempDir, root: PathBuf, pool: PgPool, input: PreviewInput,
    failed_dispatch: bool, }

impl Fixture {
    async fn new() -> Self { Self::new_with_database(false).await }

    // A settled execution can outlive a failed dispatch. Use that terminal
    // case to vary the invocation record in provenance tests. A completed
    // queue receipt is immutable and must never be rewritten.
    async fn with_failed_dispatch() -> Self {
        let mut fixture = Self::new().await;
        fixture.failed_dispatch = true;
        fixture
    }

    async fn new_with_database(file_backed: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap().join("repo");
        fs::create_dir(&root).unwrap();
        let (old, catalog) = repository::install_restart_workflow(&root);
        fs::write(root.join(".gitignore"), ".chainworks/\n").unwrap();
        fs::write(root.join("product.txt"), "base\n").unwrap();
        repository::commit_fixture_base(&root, "base");
        fs::write(root.join("product.txt"), "dirty source\n").unwrap();
        let db_url = if file_backed { format!("{}", root.parent().unwrap().join("reopened.sqlite").display()) } else { "".into() };
        let pool = pg_fixture::registered(&db_url).await.unwrap();
        let (idea, run) = (uuid::Uuid::new_v4().to_string(), RunId::new());
        let meta = format!(".chainworks/runs/{run}");
        let meta_dir = root.join(&meta);
        let proposal = meta_dir.join("proposals/current/proposal.md");
        let prop_bytes = b"# Proposal\nPreserve current work.\n";
        write_file_mk(&proposal, prop_bytes);
        let deliv = repository::delivery_json("fixture-repository", &root, &root.parent().unwrap().join("not-created"));
        let head = repository::git_head(&root);
        repository::seed_blocked_run(&pool, &idea, run, &root, &root, &meta_dir, &meta, &old, &catalog, &deliv, &head).await;
        let proposal_id = uuid::Uuid::new_v4();
        let input = repository::preview_input(run, deliv, InputReference::Artifact { id: proposal_id }, Some(2));
        let f = Self { _temp: temp, root, pool, input, failed_dispatch: false };
        f.artifact(proposal_id, "proposal_current", "proposal_current", &proposal, prop_bytes).await;
        f
    }

    fn meta(&self, rel: &str) -> PathBuf { self.root.join(format!(".chainworks/runs/{}/{rel}", self.input.source_run_id)) }
    fn run_meta_dir(&self) -> PathBuf { self.root.join(format!(".chainworks/runs/{}", self.input.source_run_id)) }
    fn proposal_id(&self) -> uuid::Uuid {
        let InputReference::Artifact { id } = self.input.selection.proposal_input else { unreachable!() };
        id
    }
    async fn sql(&self, q: &'static str) { sqlx::query(q).execute(&self.pool).await.unwrap(); }

    async fn total_changes(&self) -> String {
        pg_test_support::scalar!(
            &self.pool,
            "SELECT md5(CONCAT_WS('#', \
                (SELECT COALESCE(string_agg(relation||':'||identity||':'||facts::text,'|' ORDER BY relation,identity),'') FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id')), \
                (SELECT COALESCE(string_agg(row_to_json(w)::text,'|' ORDER BY row_to_json(w)::text),'') FROM work_items w), \
                (SELECT COALESCE(string_agg(row_to_json(p)::text,'|' ORDER BY row_to_json(p)::text),'') FROM provider_sessions p), \
                (SELECT COALESCE(string_agg(row_to_json(l)::text,'|' ORDER BY row_to_json(l)::text),'') FROM session_lineages l), \
                (SELECT COALESCE(string_agg(row_to_json(g)::text,'|' ORDER BY row_to_json(g)::text),'') FROM session_generations g)))"
        )
    }

    async fn art_sha(&self, id: uuid::Uuid) -> Option<String> {
        pg_test_support::scalar!(&self.pool, "SELECT checksum_sha256 FROM artifacts WHERE id=$1", id.to_string())
    }

    async fn held(&self, code: Option<&str>) {
        match preview(&self.pool, self.input.clone()).await.unwrap() {
            PreviewOutcome::Held { holds } => {
                if let Some(exp) = code { assert!(holds.iter().any(|h| h.code.as_str() == exp), "{holds:?}"); }
            }
            other => panic!("expected Held({code:?}), got {other:?}"),
        }
    }

    async fn stale(&self) {
        assert!(matches!(preview(&self.pool, self.input.clone()).await.unwrap(), PreviewOutcome::Stale(_)));
    }
    async fn invalid(&self) {
        assert!(matches!(preview(&self.pool, self.input.clone()).await, Err(PreviewError::InvalidInput(_))));
    }

    async fn apply_target_snapshots(&self, plan: &workflow::plan::RunPlan) {
        sqlx::query("UPDATE runs SET workflow_snapshot_json=$1,catalog_snapshot_json=$2,workflow_snapshot_hash=$3,catalog_snapshot_hash=$4 WHERE id=$5")
            .bind(&plan.workflow_snapshot_json).bind(&plan.catalog_snapshot_json)
            .bind(&plan.workflow_snapshot_hash).bind(&plan.catalog_snapshot_hash)
            .bind(self.input.source_run_id.to_string()).execute(&self.pool).await.unwrap();
    }

    async fn artifact(&self, id: uuid::Uuid, name: &str, contract: &str, path: &Path, bytes: &[u8]) {
        repository::insert_artifact(&self.pool, id, self.input.source_run_id, "state_3_proposal_created", "proposal_writer", name, contract, path, bytes).await;
    }

    async fn page(&self) -> (PreviewPage, PreparedPlan) {
        match preview(&self.pool, self.input.clone()).await.unwrap() {
            PreviewOutcome::Page { page, prepared } => (page, prepared),
            result => panic!("expected inventory page, got {result:?}"),
        }
    }

    async fn frozen_plan(&self) -> workflow::plan::RunPlan {
        let run = db::repos::runs::find_by_id(&self.pool, self.input.source_run_id).await.unwrap().unwrap();
        workflow::compiler::compile_from_snapshot_json(run.workflow_snapshot_json.as_deref().unwrap(), run.catalog_snapshot_json.as_deref().unwrap(), run.agent_catalog_yaml_path.as_deref().unwrap()).unwrap()
    }

    async fn produced(&self, name: &str, stage_id: &str, bytes: &[u8], checksum: bool) -> uuid::Uuid {
        let plan = self.frozen_plan().await;
        let task = plan.states[stage_id].tasks.iter().find(|t| t.outputs.iter().any(|o| o == name)).unwrap();
        let rel = plan.artifact_paths[name].strip_prefix("${CHAINWORKS_META_ROOT:-.chainworks}/").unwrap();
        let path = self.run_meta_dir().join(rel);
        write_file_mk(&path, bytes);
        let id = uuid::Uuid::new_v4();
        let contract = task.output_schemas.get(name).map(|s| s.contract_id.clone()).unwrap_or_else(|| format!("{}.output", task.agent.provider));
        self.artifact(id, name, &contract, &path, bytes).await;
        let decl = json!([{"output_name": name, "target_path": path, "schema": task.output_schemas.get(name), "companion_output_name": null, "companion_path": null}]);
        self.bind_producer(id, stage_id, &task.agent.agent_id, &task.agent.provider, &task.task_name, decl, None).await;
        if task.outputs.iter().any(|o| !task.output_schemas.contains_key(o)) {
            pg_test_support::execute!(&self.pool, "UPDATE agent_execution_runtime_facts SET valid_required_outputs=0 WHERE agent_execution_id=(SELECT agent_execution_id FROM artifacts WHERE id=$1)", id.to_string());
        }
        if !checksum { pg_test_support::execute!(&self.pool, "UPDATE artifacts SET checksum_sha256=NULL WHERE id=$1", id.to_string()); }
        id
    }

    async fn bind_producer(&self, id: uuid::Uuid, stage_id: &str, agent: &str, provider: &str, task: &str, outputs: Value, dynamic: Option<Value>) {
        let stage = if stage_id == PREPARE {
            pg_test_support::scalar!(String; &self.pool, "SELECT id FROM stage_executions WHERE run_id=$1 AND stage_id=$2", self.input.source_run_id.to_string(), stage_id)
        } else { uuid::Uuid::new_v4().to_string() };
        let (execution, work) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        if stage_id != PREPARE {
            pg_test_support::execute!(&self.pool, "INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at,completed_at) SELECT $1,$2,$3,'Producer','completed',0,1,'2026-09-18T00:00:00Z','2026-09-18T01:00:00Z' WHERE NOT EXISTS (SELECT 1 FROM stage_executions WHERE id=$1)", &stage, self.input.source_run_id.to_string(), stage_id);
        }
        pg_test_support::execute!(&self.pool, "INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,completed_at,owner_kind,owner_id) VALUES ($1,$2,$3,$4,'completed','2026-09-18T00:00:00Z','2026-09-18T01:00:00Z','stage_execution',$5)", &execution, &stage, agent, provider, &stage);
        pg_test_support::execute!(&self.pool, "INSERT INTO agent_execution_runtime_facts(agent_execution_id,output_settlement,valid_required_outputs,created_at,updated_at) VALUES ($1,'valid_outputs_from_completed_execution',1,'2026-09-18','2026-09-18')", &execution);
        let mut payload = json!({"run_id":self.input.source_run_id,"stage_id":stage_id,"stage_execution_id":stage,"agent_id":agent,"provider":provider,"task_name":task,"declared_outputs":outputs,"p058_claimed":{"agent_execution_id":execution}});
        if let Some(dynamic) = dynamic { payload.as_object_mut().unwrap().extend(dynamic.as_object().unwrap().clone()); }
        pg_test_support::execute!(&self.pool, "INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES ($1,'invoke_agent',$2,'running',$3,$4,'2026-09-18','2026-09-18')", &work, payload.to_string(), self.input.source_run_id.to_string(), stage_id);
        let terminal = if self.failed_dispatch { "failed" } else { "completed" };
        pg_test_support::execute!(&self.pool, "UPDATE work_items SET status=$2,completed_at='2026-09-18T01:00:00Z' WHERE id=$1", &work, terminal);
        pg_test_support::execute!(&self.pool, "UPDATE artifacts SET stage_id=$1,agent_id=$2,provider=$3,agent_execution_id=$4 WHERE id=$5", stage_id, agent, provider, execution, id.to_string());
    }
}

fn review_summary(finding: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema_version":"proposal_review_summary_v2","pass":false,"average_score":7.0,"aggregate_score":7.0,
        "min_individual_score":7.0,"blocker_count":1,"blocking_issues":[finding],"summary":"Unresolved finding",
        "blocking_required_changes":[finding],"advisory_follow_ups":[],"recurring_themes":[],"decision":"revise"
    })).unwrap()
}

async fn review_generation(f: &Fixture, id: uuid::Uuid, raw: &Path, prev: Option<&str>, active: bool) -> String {
    let gen_id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,source_agent_execution_id,source_stage_execution_id,source_work_item_id,valid,source_generation_verified,output_settlement,supersedes_generation_id,created_at) SELECT $1,a.run_id,a.id,a.contract_id,a.name,$2,'revise','revise',e.id,e.stage_execution_id,w.id,1,1,'valid_outputs_from_completed_execution',$3,'2026-09-18' FROM artifacts a JOIN agent_executions e ON e.id=a.agent_execution_id JOIN work_items w ON forge.field(w.payload_json,'$.p058_claimed.agent_execution_id')=e.id WHERE a.id=$4")
        .bind(&gen_id).bind(raw.to_str().unwrap()).bind(prev).bind(id.to_string()).execute(&f.pool).await.unwrap();
    if active {
        pg_test_support::execute!(&f.pool, "INSERT INTO active_artifact_contracts(run_id,contract_id,generation_id,updated_at) SELECT run_id,contract_id,$1,'2026-09-18' FROM artifacts WHERE id=$2", &gen_id, id.to_string());
    }
    gen_id
}

fn tree(root: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<PathBuf, (u32, Vec<u8>)>) {
        for item in fs::read_dir(at).unwrap() {
            let p = item.unwrap().path();
            let md = p.symlink_metadata().unwrap();
            let bytes = if md.is_dir() { vec![] } else if md.is_symlink() { fs::read_link(&p).unwrap().as_os_str().as_encoded_bytes().to_vec() } else { fs::read(&p).unwrap() };
            out.insert(p.strip_prefix(root).unwrap().to_owned(), (md.permissions().mode(), bytes));
            if md.is_dir() { walk(root, &p, out); }
        }
    }
    let mut result = BTreeMap::new();
    walk(root, root, &mut result);
    result
}

async fn add_incoming_with_relation(f: &mut Fixture, role: &str, relation: Value) -> uuid::Uuid {
    let source = db::repos::runs::find_by_id(&f.pool, f.input.source_run_id).await.unwrap().unwrap();
    let ancestor = RunId::new();
    let anc_root = f.root.parent().unwrap().join(format!("ancestor-{ancestor}"));
    git(&f.root, &["worktree", "add", "--detach", anc_root.to_str().unwrap(), "HEAD"]);
    let (op, journal, input) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4());
    let artifact = f.proposal_id();
    pg_test_support::execute!(&f.pool, "UPDATE runs SET status='completed' WHERE id=$1", source.id.to_string());
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,worktree_root,chainworks_meta_root,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash,delivery_configuration_json,agent_catalog_yaml_path) VALUES ($1,$2,'blocked',$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
        .bind(ancestor.to_string()).bind(source.idea_id.to_string()).bind(&source.workflow_id).bind(&source.workflow_title)
        .bind(&source.workspace_root).bind(&source.artifact_root).bind("2026-09-20T00:00:00Z").bind(&source.current_state)
        .bind(anc_root.to_str().unwrap()).bind(&source.chainworks_meta_root).bind(&source.workflow_snapshot_json).bind(&source.catalog_snapshot_json)
        .bind(&source.workflow_snapshot_hash).bind(&source.catalog_snapshot_hash).bind(&source.delivery_configuration_json).bind(&source.agent_catalog_yaml_path)
        .execute(&f.pool).await.unwrap();
    pg_test_support::execute!(&f.pool, "UPDATE artifacts SET run_id=$1 WHERE id=$2", ancestor.to_string(), artifact.to_string());
    pg_test_support::execute!(&f.pool, "UPDATE stage_executions SET run_id=$1 WHERE id=(SELECT stage_execution_id FROM agent_executions WHERE id=(SELECT agent_execution_id FROM artifacts WHERE id=$2))", ancestor.to_string(), artifact.to_string());
    pg_test_support::execute!(&f.pool, "UPDATE work_items SET run_id=$1,payload_json=jsonb_set(payload_json::jsonb,'{run_id}',to_jsonb($2::text))::text WHERE forge.field(payload_json,'$.p058_claimed.agent_execution_id')=(SELECT agent_execution_id FROM artifacts WHERE id=$3)", ancestor.to_string(), ancestor.to_string(), artifact.to_string());
    let mut conn = f.pool.acquire().await.unwrap();
    seed_reserved_continuation(&mut conn, &ancestor.to_string(), &source.idea_id.to_string(), &op, &source.id.to_string(), &journal).await;
    drop(conn);
    pg_test_support::execute!(&f.pool, "UPDATE run_continuations SET phase='prepared',version=2,manifest_ref='manifest',manifest_sha256=$1 WHERE operation_id=$2", "d".repeat(64), &op);
    pg_test_support::execute!(&f.pool, "UPDATE run_execution_fences SET disposition='historical' WHERE operation_id=$1", &op);
    pg_test_support::execute!(&f.pool, "UPDATE run_continuations SET phase='activated',version=3,successor_run_id=reserved_successor_run_id WHERE operation_id=$1", &op);
    let denied = sqlx::query("UPDATE runs SET status='running' WHERE id=$1")
        .bind(ancestor.to_string()).execute(&f.pool).await.unwrap_err();
    assert!(denied.to_string().contains("source_continued"));
    pg_test_support::execute!(&f.pool, "UPDATE runs SET status='blocked' WHERE id=$1", source.id.to_string());
    let hash = f.art_sha(artifact).await.unwrap_or_else(|| {
        format!("{:x}", Sha256::digest(fs::read(f.run_meta_dir().join("proposals/current/proposal.md")).unwrap()))
    });
    let contract: String = pg_test_support::scalar!(&f.pool, "SELECT contract_id FROM artifacts WHERE id=$1", artifact.to_string());
    pg_test_support::execute!(&f.pool, "INSERT INTO run_continuation_inputs(input_id,operation_id,ordinal,successor_run_id,role,source_kind,source_id,source_run_id,original_artifact_id,source_schema,content_sha256,target_logical_name,target_relative_path,installed,historical_relation_json) VALUES ($1,$2,0,$3,$4,'artifact',$5,$6,$7,$8,$9,'proposal_current','proposals/current/proposal.md',1,$10)", input.to_string(), op, source.id.to_string(), role, artifact.to_string(), ancestor.to_string(), artifact.to_string(), contract, hash, relation.to_string());
    f.input.selection.proposal_input = InputReference::CarriedInput { id: input };
    input
}

#[tokio::test]
async fn p039_preview_read_only_witness_and_wire_contract() {
    // Read-only compilation, full plan digest, legacy unbound approval relation.
    let mut f = Fixture::new().await;
    let before = tree(f.root.parent().unwrap());
    let changes = f.total_changes().await;
    let (page, prepared) = f.page().await;
    assert_eq!((page.schema_version, prepared.target().plan.initial_state.as_str(), prepared.inputs().len(), prepared.inputs()[0].role, prepared.workspace().source()), ("run_carry_forward_preview_page_v1", "state_4_proposal_reviewed", 1, EntryRole::ExecutionSeed, f.root.as_path()));
    assert!(page.plan_summary.pending_checks.iter().any(|c| c == "worktree_base_writable"));
    assert_eq!(f.total_changes().await, changes);
    for table in ["run_continuations", "command_journal", "work_items", "run_continuation_approval_bindings"] {
        assert_eq!(count_table(&f.pool, table).await, 0, "{table}");
    }
    assert_eq!(count_table(&f.pool, "approvals").await, 1);
    assert_eq!(
        prepared.inputs()[0].historical_approval_relation,
        json!({"authority":"none","binding":"unproven","fresh_review_required":true})
    );
    let seed_entry = prepared.plan().entries.iter().find(|e| e.role == EntryRole::ExecutionSeed).unwrap();
    let CarryForwardEntryV1::ExecutionSeed(wire_seed) =
        wire_manifest_entry(&serde_json::to_value(seed_entry).unwrap()).unwrap()
    else {
        panic!("execution seed diagnostic missing");
    };
    assert_eq!(wire_seed.historical_approval_relation, HistoricalApprovalRelation::HistoricalBindingUnproven);
    let mut body = serde_json::to_value(prepared.plan()).unwrap();
    body.as_object_mut().unwrap().remove("plan_sha256");
    assert_eq!(canonical_digest(&body).unwrap(), prepared.plan().plan_sha256);
    assert_eq!(tree(f.root.parent().unwrap()), before);

    // Manifest entry converter rejects unknown fields and path escapes.
    let wire = wire_page(&page, &prepared).unwrap();
    for (entry, expected) in page.entries.iter().zip(wire.entries.as_slice()) {
        let value = serde_json::to_value(entry).unwrap();
        assert_eq!(wire_manifest_entry(&value).unwrap(), *expected);
        let mut bad = value.clone();
        bad["destination"] = json!("/not-authorized");
        assert!(wire_manifest_entry(&bad).is_err());
        let mut bad = value;
        bad["key"]["relative_path"] = json!("../not-authorized");
        assert!(wire_manifest_entry(&bad).is_err());
    }

    // Strict wire page uses observed witness and omits excluded hashes.
    fs::write(f.root.join(".DS_Store"), b"machine metadata").unwrap();
    f.input.selection.excluded_workspace_paths.insert(".DS_Store".into(), "machine metadata".into());
    f.input.limit = Some(500);
    let (page, prepared) = f.page().await;
    let wire = wire_page(&page, &prepared).unwrap();
    let stage: String = pg_test_support::scalar!(&f.pool, "SELECT id FROM stage_executions WHERE run_id=$1", f.input.source_run_id.to_string());
    assert_eq!(wire.plan_summary.source_witness.stage_execution_id.as_uuid().to_string(), stage);
    assert_eq!(wire.plan_summary.source_witness.head.as_str(), prepared.workspace().head());
    assert!(wire.plan_summary.source_witness.cursor.as_str().contains(PREPARE));
    assert!(wire.plan_summary.source_witness.journal_ids.as_slice().is_empty());
    assert_eq!(wire.entry_count.get() as usize, prepared.plan().entries.len());
    assert_eq!(wire.plan_sha256, page.plan_sha256);
    let encoded = serde_json::to_value(&wire).unwrap();
    let _: RunCarryForwardPreviewPageV1 = serde_json::from_value(encoded.clone()).unwrap();
    assert!(!encoded["plan_summary"]["source_witness"].to_string().contains(f.root.to_str().unwrap()));
    let excluded = encoded["entries"].as_array().unwrap().iter().find(|e| e["role"] == "excluded").unwrap();
    assert!(excluded.get("sha256").is_none() && excluded["reason"] == "excluded_machine_metadata");
    assert!(encoded["plan_summary"]["capability_delta"]["removed"].as_array().is_some_and(|v| !v.is_empty()));

    // Reserved source current-target check is read-only and rejects drift.
    let f = Fixture::new().await;
    let (_, prepared) = f.page().await;
    let source = db::repos::runs::find_by_id(&f.pool, f.input.source_run_id).await.unwrap().unwrap();
    let plan = serde_json::to_value(prepared.plan()).unwrap();
    let (op, succ, journal) = (uuid::Uuid::new_v4(), RunId::new(), uuid::Uuid::new_v4());
    let mut conn = f.pool.acquire().await.unwrap();
    seed_reserved_continuation(&mut conn, &source.id.to_string(), &source.idea_id.to_string(), &op.to_string(), &succ.to_string(), &journal.to_string()).await;
    drop(conn);
    f.held(None).await;
    let manifest: ManifestV1 = serde_json::from_value(json!({
        "schema_version":"run_carry_forward_manifest_v1","operation_id":op,"source_run_id":source.id,"reserved_successor_run_id":succ,"idea_id":source.idea_id,
        "plan_sha256":prepared.plan().plan_sha256,"source_witness_sha256":canonical_digest(&plan["source_witness"]).unwrap(),
        "source_semantic_sha256":prepared.source_witness().semantic_sha256,"plan":plan,"target":prepared.target(),
        "target_sha256":canonical_digest(prepared.target()).unwrap(),"original_workflow_sha256":prepared.plan().summary.target.workflow_snapshot_hash,
        "original_catalog_sha256":prepared.plan().summary.target.catalog_snapshot_hash,"definition_files_sha256":prepared.plan().summary.target.definition_files_sha256,
        "capability_delta_sha256":canonical_digest(&prepared.plan().summary.capability_delta).unwrap(),"unresolved_findings_sha256":canonical_digest(&json!([])).unwrap(),"preserved_bytes":0,
        "workspace":{"operation_root":f.root.parent().unwrap().join("not-created"),"source_root":f.root,"checkout_root":f.root,"preservation_root":f.root,"metadata_root":f.root,
            "head":prepared.workspace().head(),"pin_ref":"unused","source_witness_sha256":prepared.workspace().digest(),"preservation_manifest_sha256":prepared.workspace().digest(),"directory_identities":{},
            "checkout_index_sha256":ContentDigest::of(&fs::read(f.root.join(".git/index")).unwrap())},
        "files":[],"inputs":[],"input_provenance":[],"successor":source,"verified_at":"2026-09-20"
    })).unwrap();
    let before = tree(f.root.parent().unwrap());
    let changes = f.total_changes().await;
    verify_current_target(&f.pool, &manifest).await.unwrap();
    assert_eq!(changes, f.total_changes().await);
    assert_eq!(before, tree(f.root.parent().unwrap()));
    let mut corrupt = manifest.clone();
    corrupt.target_sha256 = ContentDigest::of(b"not the derived target");
    assert!(verify_current_target(&f.pool, &corrupt).await.is_err());
    let path = f.root.join("examples/workflows/current.yaml");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"\n# byte drift only\n");
    fs::write(path, bytes).unwrap();
    assert!(verify_current_target(&f.pool, &manifest).await.is_err());
}

#[tokio::test]
async fn p039_pagination_staleness_and_request_bounds() {
    // Full digest consistency across pages, plus informational timestamp vs semantic DB change.
    let mut f = Fixture::new().await;
    let (first, prepared) = f.page().await;
    assert!(first.entry_count > first.entries.len());
    assert_ne!(
        prepared.plan().summary.target.catalog_snapshot_hash,
        prepared.plan().summary.target.successor_catalog_snapshot_hash
    );
    let (digest, mut count, mut cursor) = (first.plan_sha256.clone(), first.entries.len(), first.next_cursor.clone());
    while let Some(next) = cursor {
        f.input.cursor = Some(next);
        f.input.limit = Some(500);
        let (page, _) = f.page().await;
        assert_eq!(page.plan_sha256, digest);
        count += page.entries.len();
        cursor = page.next_cursor;
    }
    assert_eq!(count, prepared.plan().entries.len());
    f.input.cursor = first.next_cursor.clone();
    f.input.limit = Some(2);
    pg_test_support::execute!(&f.pool, "UPDATE artifacts SET created_at='2026-09-21T00:00:00Z'");
    assert!(matches!(preview(&f.pool, f.input.clone()).await.unwrap(), PreviewOutcome::Page { .. }));

    // Each staleness trigger invalidates paging cursor.
    for trigger in ["workspace", "db_semantic", "generation", "skill", "target_yaml", "selection"] {
        let mut f = Fixture::new().await;
        let (page, prepared) = f.page().await;
        f.input.cursor = page.next_cursor;
        match trigger {
            "workspace" => fs::write(f.root.join("product.txt"), "changed since first page\n").unwrap(),
            "db_semantic" => f.sql("UPDATE ideas SET body='changed scope'").await,
            "generation" => {
                let id = f.proposal_id();
                pg_test_support::execute!(&f.pool, "INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,valid,created_at) VALUES ($1,$2,$3,'proposal_current','fixture','fixture','valid','valid',1,'2026-09-20')", uuid::Uuid::new_v4().to_string(), f.input.source_run_id.to_string(), id.to_string());
            }
            "skill" => {
                let skill = f.root.join("examples/agents/skills/code-implementation/SKILL.md");
                let mut text = fs::read_to_string(&skill).unwrap();
                text.push_str("\nAdditional current instruction.\n");
                fs::write(skill, text).unwrap();
            }
            "target_yaml" => {
                f.input.cursor = None;
                f.input.target.expected_workflow_snapshot_hash = Some(prepared.plan().summary.target.workflow_snapshot_hash.clone());
                f.input.cursor = f.page().await.0.next_cursor;
                let path = f.root.join("examples/workflows/current.yaml");
                let mut yaml: Value = serde_yaml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
                yaml["workflow"]["description"] = json!("changed current definition");
                fs::write(path, serde_yaml::to_string(&yaml).unwrap()).unwrap();
            }
            "selection" => f.input.selection.include_dirty_work = false,
            _ => unreachable!(),
        }
        f.stale().await;
    }

    // Request bounds, malformed cursors, and stale expected target hash.
    let mut f = Fixture::new().await;
    f.input.target.expected_workflow_snapshot_hash = Some(ContentDigest::of(b"old target"));
    f.held(Some("source_changed")).await;
    f.input.target.expected_workflow_snapshot_hash = None;
    for cursor in ["not a cursor".to_string(), "x".repeat(4097), "{}".into()] {
        f.input.cursor = Some(cursor);
        f.invalid().await;
    }
    f.input.cursor = None;
    for limit in [0, 501] {
        f.input.limit = Some(limit);
        f.invalid().await;
    }
    f.input.limit = None;
    f.input.selection.reference_inputs = (0..129).map(|_| InputReference::Artifact { id: uuid::Uuid::new_v4() }).collect();
    f.invalid().await;
    f.input.selection.reference_inputs.clear();
    f.input.profile = "x".repeat(1024 * 1024);
    f.invalid().await;
}

#[tokio::test]
async fn completed_dispatch_provenance_cannot_be_rewritten() {
    let f = Fixture::new().await;
    f.sql("DELETE FROM artifacts").await;
    f.produced("proposal_current", DRAFT, b"# Ordinary proposal\n", false).await;
    let error = sqlx::query(
        "UPDATE work_items SET payload_json='{}' WHERE kind='invoke_agent' AND status='completed'",
    )
    .execute(&f.pool)
    .await
    .unwrap_err();
    assert_eq!(error.as_database_error().unwrap().message(), "immutable_completion");
}

#[tokio::test]
async fn p039_plain_proposal_and_historical_fallback_provenance() {
    for checksum in [true, false] {
        let mut f = Fixture::new().await;
        f.sql("DELETE FROM artifacts").await;
        let id = f.produced("proposal_current", DRAFT, b"# Ordinary proposal\n", checksum).await;
        f.input.selection.proposal_input = InputReference::Artifact { id };
        let before = tree(&f.root);
        let (_, prepared) = f.page().await;
        let seed = &prepared.inputs()[0];
        assert_eq!(seed.original_artifact_id, id);
        assert!(seed.source_contract.ends_with(".output"));
        assert_eq!(seed.role, EntryRole::ExecutionSeed);
        assert_eq!((&seed.historical_approval_relation["binding"], &seed.historical_approval_relation["fresh_review_required"]), (&json!("unproven"), &json!(true)));
    assert_eq!(seed.historical_approval_relation["provenance"]["content_binding"], if checksum { "historical_checksum" } else { "fresh_observation_only" });
        assert_eq!(f.art_sha(id).await.is_some(), checksum);
        assert_eq!(before, tree(&f.root));
    }

    for sql in [
        "UPDATE artifacts SET agent_execution_id=NULL",
        "UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{task_name}','\"invented\"'::jsonb)::text",
        "UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{declared_outputs,0,target_path}','\"/tmp/unbound.md\"'::jsonb)::text",
        "UPDATE agent_execution_runtime_facts SET output_settlement='none'",
        "UPDATE artifacts SET provider='invented'",
    ] {
        let mut f = Fixture::with_failed_dispatch().await;
        f.sql("DELETE FROM artifacts").await;
        let id = f.produced("proposal_current", DRAFT, b"# Ordinary proposal\n", false).await;
        f.input.selection.proposal_input = InputReference::Artifact { id };
        f.sql(sql).await;
        f.held(None).await;
    }

    // Multiple plain generations cannot rebind old checksumless id.
    let mut f = Fixture::new().await;
    f.sql("DELETE FROM artifacts").await;
    let old = f.produced("proposal_current", DRAFT, b"# Old revision\n", false).await;
    f.produced("proposal_current", DRAFT, b"# New revision\n", false).await;
    f.input.selection.proposal_input = InputReference::Artifact { id: old };
    f.held(None).await;

    // Historical fallback requires exact frozen backend and claimed dispatch.
    let mut f = Fixture::with_failed_dispatch().await;
    f.sql("DELETE FROM artifacts").await;
    let plan = f.frozen_plan().await;
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    let catalog: Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    let target = if matches!(task.agent.provider.as_str(), "codex" | "codex_acp") { "claude_writer_high" } else { "codex_writer_high" };
    let profile = &catalog["backend_profiles"][target];
    let provider = profile["provider"].as_str().unwrap();
    assert_ne!(provider, task.agent.provider);
    let id = f.produced("proposal_current", "state_5_proposal_refined", b"# Historical fallback proposal\n", false).await;
    f.input.selection.proposal_input = InputReference::Artifact { id };
    let (execution, stage): (String, String) = sqlx::query_as("SELECT e.id,e.stage_execution_id FROM artifacts a JOIN agent_executions e ON e.id=a.agent_execution_id WHERE a.id=$1")
        .bind(id.to_string()).fetch_one(&f.pool).await.unwrap();
    let (work, raw): (String, String) = sqlx::query_as("SELECT id,payload_json FROM work_items WHERE forge.field(payload_json,'$.p058_claimed.agent_execution_id')=$1")
        .bind(&execution).fetch_one(&f.pool).await.unwrap();
    let failed = AgentExecutionId::new();
    pg_test_support::execute!(&f.pool, "INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,completed_at,owner_kind,owner_id) VALUES ($1,$2,$3,$4,'failed','2026-09-17T00:00:00Z','2026-09-17T01:00:00Z','stage_execution',$5)", failed.to_string(), &stage, &task.agent.agent_id, &task.agent.provider, &stage);
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(failed, chrono::Utc::now());
    facts.failure_kind = Some(AgentFailureKind::MissingRequiredOutputs);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    db::repos::agent_execution_runtime_facts::upsert(&f.pool, &facts).await.unwrap();
    let mut payload: Value = serde_json::from_str(&raw).unwrap();
    payload["provider"] = json!(provider);
    payload["task_outputs"] = json!(task.outputs);
    payload["backend_profile_id"] = json!(target);
    for key in ["model", "effort", "max_turns"] {
        payload[key] = profile[key].clone();
    }
    payload["provider_health_fallback"] = json!({"from_provider":task.agent.provider,"from_backend_profile_id":task.agent.backend_profile_id,"to_provider":provider,"to_backend_profile_id":target,"reason":"prior_run_local_provider_output_failure","failed_agent_execution_id":failed});
    pg_test_support::execute!(&f.pool, "UPDATE work_items SET payload_json=$1 WHERE id=$2", payload.to_string(), &work);
    pg_test_support::execute!(&f.pool, "UPDATE agent_executions SET provider=$1,model=$2 WHERE id=$3", provider, profile["model"].as_str(), &execution);
    pg_test_support::execute!(&f.pool, "UPDATE artifacts SET provider=$1,contract_id=$2 WHERE id=$3", provider, format!("{provider}.output"), id.to_string());
    let (_, prepared) = f.page().await;
    let seed = by_id!(prepared, id);
    assert_eq!(seed.source_schema_version, "legacy_plain_proposal_v1");
    assert_eq!(seed.historical_approval_relation["provenance"]["content_binding"], "fresh_observation_only");
    for ptr in ["/provider_health_fallback", "/backend_profile_id", "/p058_claimed/agent_execution_id"] {
        let mut changed = payload.clone();
        *changed.pointer_mut(ptr).unwrap() = json!("unbound");
        pg_test_support::execute!(&f.pool, "UPDATE work_items SET payload_json=$1 WHERE id=$2", changed.to_string(), &work);
        f.held(None).await;
        pg_test_support::execute!(&f.pool, "UPDATE work_items SET payload_json=$1 WHERE id=$2", payload.to_string(), &work);
    }
    assert!(f.art_sha(id).await.is_none());
}

#[tokio::test]
async fn p039_schemas_backlog_and_dynamic_reviewer_references() {
    // Exact human, decomposition, and audit finding schemas remain mandatory ReferenceOnly.
    let f = Fixture::new().await;
    let plan = f.frozen_plan().await;
    for (name, value) in [
        ("blocker_boundary_human_decision", json!({"schema_version":"blocker_boundary_human_decision_v1","decision_label":"followup_proposal","notes":"unresolved human boundary"})),
        ("proposal_decomposition_plan", json!({"schema_version":"proposal_decomposition_plan_v1","requires_split":true,"implementation_start_decision":"split_before_implementation","children":[{"title":"Preserve this scope"}]})),
        ("quality_gate_blocker_assessment", json!({"schema_version":"quality_gate_blocker_assessment_v1","blockers":[]})),
        ("blocker_boundary_status", json!({"schema_version":"blocker_boundary_status_v1","status":"blocked","assessment_generation_id":"generation-1","projection_integrity":"valid","followup_proposal_required":true,"has_release_blocking_external_blockers":true,"has_no_release_blocking_external_blockers":false,"workflow_route_hint":"human_boundary"})),
        ("blocker_boundary_approval_request", json!({"schema_version":"blocker_boundary_approval_request_v1","question":"How should this blocker be handled?","allowed_decisions":["followup_proposal"],"label_to_approval_state":{"followup_proposal":"granted"}})),
        ("followup_proposal_seed", json!({"schema_version":"followup_proposal_seed_v1","title":"Follow-up","problem":"Unresolved boundary","proposed_scope":"Separate change"})),
    ] {
        let rel = plan.artifact_paths[name].strip_prefix("${CHAINWORKS_META_ROOT:-.chainworks}/").unwrap();
        let path = f.run_meta_dir().join(rel);
        let bytes = serde_json::to_vec(&value).unwrap();
        write_file_mk(&path, &bytes);
        f.artifact(uuid::Uuid::new_v4(), name, value["schema_version"].as_str().unwrap(), &path, &bytes).await;
    }
    let audit_id = uuid::Uuid::new_v4();
    let audit_path = f.run_meta_dir().join("audit/proposal-vs-implementation.json");
    let audit_bytes = serde_json::to_vec(&json!({"status":"needs_code_fixes","matches_proposal":false,"missing_items":[],"extra_items":[],"defects":[{"owner":"human","description":"scope undecided"}],"required_fixes":["human decision"]})).unwrap();
    write_file_mk(&audit_path, &audit_bytes);
    f.artifact(audit_id, "audit_report", "audit_report_v1", &audit_path, &audit_bytes).await;
    let before = tree(&f.root);
    let (_, prepared) = f.page().await;
    assert_eq!(prepared.inputs().len(), 8);
    assert_eq!(prepared.inputs().iter().filter(|i| i.mandatory && i.role == EntryRole::ReferenceOnly).count(), 7);
    assert_eq!(by_id!(prepared, audit_id).immediate_source_run_id, f.input.source_run_id);
    assert_eq!(before, tree(&f.root));
    assert_eq!(count_table(&f.pool, "active_artifact_contracts").await, 0);

    // Reopened reader uses original frozen human schema, not current target catalog.
    let mut f = Fixture::new_with_database(true).await;
    let path = f.run_meta_dir().join("quality-gate/blocker-boundary-human-decision.json");
    let bytes = br#"{"schema_version":"blocker_boundary_human_decision_v1","decision_label":"followup_proposal","notes":"Keep unresolved boundary"}"#;
    write_file_mk(&path, bytes);
    let id = uuid::Uuid::new_v4();
    f.artifact(id, "blocker_boundary_human_decision", "blocker_boundary_human_decision_v1", &path, bytes).await;
    let old = by_id!(f.page().await.1, id).clone();
    let catalog = f.root.join("examples/agents/agents.yaml");
    let mut current: Value = serde_yaml::from_slice(&fs::read(&catalog).unwrap()).unwrap();
    current["contracts"].as_object_mut().unwrap().remove("blocker_boundary_human_decision_v1");
    fs::write(&catalog, serde_yaml::to_string(&current).unwrap()).unwrap();
    let database = f.root.parent().unwrap().join("reopened.sqlite");
    f.pool.close().await;
    f.pool = pg_fixture::registered(&format!("{}", database.display())).await.unwrap();
    let page = f.page().await.1;
    let input = by_id!(page, id);
    assert_eq!((&input.sha256, &input.source_contract, input.role, fs::read(input.source_path()).unwrap()), (&old.sha256, &old.source_contract, EntryRole::ReferenceOnly, bytes.to_vec()));
    let frozen: Value = serde_json::from_str(&f.frozen_plan().await.catalog_snapshot_json).unwrap();
    assert_eq!(frozen["contracts"]["blocker_boundary_human_decision_v1"]["required_fields"], json!(["schema_version", "decision_label"]));

    // P095 YAML backlog & plan reference-only; unknown/malformed backlog holds.
    for identity in [None, Some("implementation_backlog"), Some("implementation_backlog_v1")] {
        let f = Fixture::new().await;
        let id = f.produced("implementation_backlog", PREPARE, HISTORICAL_BACKLOG, false).await;
        if let Some(identity) = identity {
            pg_test_support::execute!(&f.pool, "UPDATE artifacts SET contract_id=$1 WHERE id=$2", identity, id.to_string());
        }
        f.produced("implementation_plan", PREPARE, b"# Historical plan\n", false).await;
        let before = tree(&f.root);
        let (_, prepared) = f.page().await;
        let backlog = by_id!(prepared, id);
        assert!(backlog.role == EntryRole::ReferenceOnly && backlog.mandatory);
        assert_eq!(backlog.source_schema_version, "legacy_implementation_backlog_v1");
        assert_eq!(fs::read(backlog.source_path()).unwrap(), HISTORICAL_BACKLOG);
        assert!(prepared.inputs().iter().any(|i| i.logical_name == "implementation_plan" && i.role == EntryRole::ReferenceOnly));
        assert_eq!(f.art_sha(id).await, None);
        assert_eq!(before, tree(&f.root));
    }
    for bytes in [
        b"schema_version: implementation_backlog_v2\nbacklog_items: []\n".as_slice(),
        b"schema_version: implementation_backlog_v1\nproposal_revision_id: v1\nstatus: ready_for_implementation\nbacklog_items: [{id: 1}]\n".as_slice(),
    ] {
        let f = Fixture::new().await;
        f.produced("implementation_backlog", PREPARE, bytes, true).await;
        f.held(None).await;
    }

    // Dynamic reviewer uses exact frozen binding and generated confined path.
    let f = Fixture::with_failed_dispatch().await;
    let plan = f.frozen_plan().await;
    let binding = plan.dynamic_candidate_bindings.iter().find(|b| b.agent_id == "proposal_reviewer_rust_architect").unwrap();
    let agent: workflow::plan::ResolvedAgent = serde_json::from_str(&binding.resolved_agent_snapshot_json).unwrap();
    let name = "proposal_review_rust_architect";
    assert!(!plan.artifact_paths.contains_key(name));
    let path = f.run_meta_dir().join("reviews/proposal/rust-architect.json");
    let bytes = serde_json::to_vec(&json!({"agent_id":agent.agent_id,"role":"rust_architect","score":7,"decision":"revise","verdict":"revise","summary":"Keep unresolved lifetime finding","issues":["OLD-RUST-1"],"blocking_issues":["OLD-RUST-1"],"non_blocking_issues":[],"suggestions":[],"assumptions":[]})).unwrap();
    write_file_mk(&path, &bytes);
    let id = uuid::Uuid::new_v4();
    f.artifact(id, name, "proposal_review_v1", &path, &bytes).await;
    let schema = json!({"contract_id":"proposal_review_v1","format":"json","machine_format":"json","validation_mode":"strict_structured","required_fields":["agent_id","role","score","decision","verdict","summary","issues","blocking_issues","non_blocking_issues","suggestions","assumptions"]});
    let decl = json!([{"output_name":name,"target_path":path,"schema":schema,"companion_output_name":null,"companion_path":null}]);
    let dyn_meta = json!({"p060_binding_id":binding.binding_id,"p060_plan_hash":"a".repeat(64),"p060_dynamic_phase":0,"task_inputs":plan.states[REVIEW].dynamic_parallel.as_ref().unwrap().inputs,"task_outputs":[name]});
    f.bind_producer(id, REVIEW, &agent.agent_id, &agent.provider, "dynamic_review_proposal_reviewer_rust_architect", decl, Some(dyn_meta)).await;
    let (work, raw): (String, String) = sqlx::query_as("SELECT id,payload_json FROM work_items WHERE forge.field(payload_json,'$.p060_binding_id')=$1")
        .bind(&binding.binding_id).fetch_one(&f.pool).await.unwrap();
    let page = f.page().await.1;
    let review = by_id!(page, id);
    assert!(review.mandatory && review.role == EntryRole::ReferenceOnly);
    assert_eq!(&*review.source_relative_path, "reviews/proposal/rust-architect.json");
    assert_eq!(fs::read(review.source_path()).unwrap(), bytes);
    assert_eq!(review.historical_approval_relation["provenance"]["dynamic_binding_id"], binding.binding_id);
    pg_test_support::execute!(&f.pool, "UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{p060_binding_id}','\"invented-binding\"'::jsonb)::text WHERE id=$1", &work);
    f.held(None).await;
    pg_test_support::execute!(&f.pool, "UPDATE work_items SET payload_json=$1 WHERE id=$2", &raw, &work);
    let arbitrary = path.with_file_name("arbitrary.json");
    fs::write(&arbitrary, &bytes).unwrap();
    let mut changed: Value = serde_json::from_str(&raw).unwrap();
    changed["declared_outputs"][0]["target_path"] = json!(arbitrary);
    pg_test_support::execute!(&f.pool, "UPDATE work_items SET payload_json=$1 WHERE id=$2", changed.to_string(), &work);
    pg_test_support::execute!(&f.pool, "UPDATE artifacts SET file_path=$1 WHERE id=$2", arbitrary.to_str().unwrap(), id.to_string());
    f.held(None).await;
}

/// The reader that recognised a plan or a backlog names itself in the preview.
/// The manifest must keep the contract that their producer declared.
#[tokio::test]
async fn p039_implementation_documents_of_a_file_run_can_be_prepared() {
    let f = Fixture::new().await;
    let documents = ["implementation_plan", "implementation_backlog"];
    f.produced(documents[0], PREPARE, b"# Historical plan\n", false).await;
    f.produced(documents[1], PREPARE, HISTORICAL_BACKLOG, false).await;
    let owned = f.root.parent().unwrap().join("not-created");
    fs::create_dir(&owned).unwrap();
    let (_, prepared) = f.page().await;
    let expected = documents.map(|name| {
        let input = prepared.inputs().iter().find(|i| i.logical_name == name).unwrap();
        (input.source_contract.clone(), input.sha256.clone())
    });
    let op = successor::prepare(&f.pool, f.input.source_run_id, prepared, owned, "preview-test", "fixture").await;
    let manifest = engine::run_carry_forward::read_verified_manifest(&op).await.unwrap();
    let carried = documents.map(|name| {
        let input = manifest.inputs.iter().find(|i| i.target_logical_name == name).unwrap();
        (input.source_schema.clone(), input.content_sha256.clone())
    });
    assert_eq!(carried, expected);
}

#[tokio::test]
async fn p039_review_generations_and_mixed_task_outputs() {
    // Repeated review generations preserve old bytes instead of relabeling current file.
    let f = Fixture::new().await;
    let (old_b, cur_b) = (review_summary("OLD-UNRESOLVED"), review_summary("NEW-UNRESOLVED"));
    let old = f.produced("proposal_review_summary", REVIEW, &old_b, true).await;
    let archive = f.meta("reviews/proposal/generations/first.json");
    write_file_mk(&archive, &old_b);
    let old_gen = review_generation(&f, old, &archive, None, false).await;
    let cur = f.produced("proposal_review_summary", REVIEW, &cur_b, true).await;
    pg_test_support::execute!(&f.pool, "UPDATE stage_executions SET iteration=1 WHERE id=(SELECT stage_execution_id FROM agent_executions WHERE id=(SELECT agent_execution_id FROM artifacts WHERE id=$1))", cur.to_string());
    let canonical = f.meta("reviews/proposal/summary.json");
    review_generation(&f, cur, &canonical, Some(&old_gen), true).await;
    let before = tree(&f.root);
    let (_, prepared) = f.page().await;
    let (old_in, cur_in) = (by_id!(prepared, old), by_id!(prepared, cur));
    assert_eq!((fs::read(old_in.source_path()).unwrap(), fs::read(cur_in.source_path()).unwrap()), (old_b, cur_b));
    assert_eq!((&old_in.historical_approval_relation["provenance"]["generation_selection"], &cur_in.historical_approval_relation["provenance"]["generation_selection"]), (&json!("preserved_historical_generation"), &json!("verified_active_canonical_generation")));
    assert!(old_in.mandatory && cur_in.mandatory);
    assert_eq!(before, tree(&f.root));
    fs::remove_file(&archive).unwrap();
    f.held(None).await;

    // Repeated review without immutable history remains held.
    let f = Fixture::new().await;
    let canonical = f.meta("reviews/proposal/summary.json");
    let old = f.produced("proposal_review_summary", REVIEW, &review_summary("OLD"), true).await;
    let gen_id = review_generation(&f, old, &canonical, None, false).await;
    let cur = f.produced("proposal_review_summary", REVIEW, &review_summary("NEW"), true).await;
    review_generation(&f, cur, &canonical, Some(&gen_id), true).await;
    f.held(None).await;

    // Mixed task structured reference uses per-output generation without global fact repair.
    let f = Fixture::with_failed_dispatch().await;
    let bytes = review_summary("KEEP-MIXED-FINDING");
    let id = f.produced("proposal_review_summary", REVIEW, &bytes, false).await;
    let plan = f.frozen_plan().await;
    let task = plan.states[REVIEW].tasks.iter().find(|t| t.task_name == "aggregate_proposal_reviews").unwrap();
    let meta = f.run_meta_dir();
    let mut outputs = Vec::new();
    for name in &task.outputs {
        let rel = plan.artifact_paths[name].strip_prefix("${CHAINWORKS_META_ROOT:-.chainworks}/").unwrap();
        let path = meta.join(rel);
        outputs.push(json!({"output_name":name,"target_path":path,"schema":task.output_schemas.get(name),"companion_output_name":null,"companion_path":null}));
        if name != "proposal_review_summary" {
            let sibling = uuid::Uuid::new_v4();
            let sbytes = match name.as_str() {
                "score_lift_backlog" => serde_json::to_vec(&json!({"review_pass_id":"pass-1","source_proposal_artifact":"proposal_current","items":[]})).unwrap(),
                "review_corpus_bundle_v2" => serde_json::to_vec(&json!({"selected_review_artifacts":[],"selected_reviewer_ids":[],"reviewer_count":0,"selection_plan_hash":"a".repeat(64),"selection_plan":{},"legacy_fixed_mode":false})).unwrap(),
                "proposal_fact_digest" => serde_json::to_vec(&json!({"proposal_revision_id":"revision-1","claims":[]})).unwrap(),
                _ => b"Historical sibling\n".to_vec(),
            };
            write_file_mk(&path, &sbytes);
            let contract = task.output_schemas.get(name).map(|s| s.contract_id.clone())
                .unwrap_or_else(|| format!("{}.output", task.agent.provider));
            f.artifact(sibling, name, &contract, &path, &sbytes).await;
            pg_test_support::execute!(&f.pool, "UPDATE artifacts SET stage_id=$1,agent_id=$2,provider=$3,agent_execution_id=(SELECT agent_execution_id FROM artifacts WHERE id=$4),checksum_sha256=NULL WHERE id=$5", REVIEW, &task.agent.agent_id, &task.agent.provider, id.to_string(), sibling.to_string());
            if domain::artifact_contracts::known_contract_id(&contract) {
                review_generation(&f, sibling, &path, None, true).await;
            }
        }
    }
    pg_test_support::execute!(&f.pool, "UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{declared_outputs}',$1::jsonb)::text", serde_json::to_string(&outputs).unwrap());
    f.sql("UPDATE agent_execution_runtime_facts SET valid_required_outputs=0").await;
    review_generation(&f, id, &meta.join("reviews/proposal/summary.json"), None, true).await;
    assert_eq!(fs::read(by_id!(f.page().await.1, id).source_path()).unwrap(), bytes);
    assert_eq!(pg_test_support::scalar!(i64; &f.pool, "SELECT valid_required_outputs FROM agent_execution_runtime_facts"), 0);
    f.sql("UPDATE artifact_contract_generations SET valid=0").await;
    f.held(None).await;
    f.sql("UPDATE artifact_contract_generations SET valid=1").await;
    f.sql("UPDATE agent_execution_runtime_facts SET failure_kind='output_validation_failed',output_settlement='none'").await;
    f.sql("UPDATE agent_executions SET status='failed'").await;
    f.held(None).await;
}

#[tokio::test]
async fn p039_holds_busy_witness_and_path_safety_matrix() {
    // Historical implementation grant required.
    for decision in [None, Some("rejected"), Some("expired")] {
        let f = Fixture::new().await;
        if let Some(d) = decision {
            pg_test_support::execute!(&f.pool, "UPDATE approvals SET decision=$1", d);
        } else {
            f.sql("DELETE FROM approvals").await;
        }
        f.held(None).await;
        f.pool.close().await;
    }

    // Table-driven single-hold scenarios.
    for (case, expected_code) in [
        ("missing_stage", "unsupported_frontier"),
        ("release_admission", "unsupported_frontier"),
        ("gate_topology", "unsupported_frontier"),
        ("bad_checksum", "artifact_provenance_invalid"),
        ("foreign_artifact", "artifact_provenance_invalid"),
        ("unknown_finding", "artifact_provenance_invalid"),
        ("generated_prefix", "unsafe_path"),
        ("symlink_target", "unsafe_path"),
        ("escape_target", "unsafe_path"),
        ("foreign_worktree", "unsafe_path"),
        ("unsettled_signal", "source_busy"),
        ("journals_over_128", "continuation_budget_exceeded"),
        ("oversized_artifact", "continuation_budget_exceeded"),
    ] {
        let mut f = Fixture::new().await;
        match case {
            "missing_stage" => f.sql("DELETE FROM stage_executions").await,
            "release_admission" => {
                pg_test_support::execute!(&f.pool, "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'state_11_manual_release','Release','completed','2026-09-20')", uuid::Uuid::new_v4().to_string(), f.input.source_run_id.to_string());
            }
            "gate_topology" => {
                let text: String = pg_test_support::scalar!(&f.pool, "SELECT workflow_snapshot_json FROM runs");
                let mut value: Value = serde_json::from_str(&text).unwrap();
                value["states"]["state_6_implementation_approval"]["transitions"][0]["when"] = json!("true");
                let text = serde_json::to_string(&value).unwrap();
                pg_test_support::execute!(&f.pool, "UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2", &text, format!("{:x}", Sha256::digest(text.as_bytes())));
            }
            "bad_checksum" => {
                let id = f.proposal_id();
                pg_test_support::execute!(&f.pool, "UPDATE artifacts SET checksum_sha256=$1 WHERE id=$2", "a".repeat(64), id.to_string());
            }
            "foreign_artifact" => f.input.selection.proposal_input = InputReference::Artifact { id: uuid::Uuid::new_v4() },
            "unknown_finding" => {
                let path = f.root.join(".chainworks/unknown.json");
                fs::write(&path, b"{}").unwrap();
                f.artifact(uuid::Uuid::new_v4(), "audit_report", "audit_report_v99", &path, b"{}").await;
            }
            "generated_prefix" => {
                fs::create_dir(f.root.join("target")).unwrap();
                fs::write(f.root.join("target/feature.rs"), "pub fn product() {}\n").unwrap();
                f.input.selection.excluded_workspace_paths.insert("target/feature.rs".into(), "generated prefix".into());
            }
            "symlink_target" => {
                std::os::unix::fs::symlink("current.yaml", f.root.join("examples/workflows/link.yaml")).unwrap();
                f.input.target.workflow_yaml_path = "examples/workflows/link.yaml".into();
            }
            "escape_target" => f.input.target.workflow_yaml_path = "examples/workflows/../../product.txt".into(),
            "foreign_worktree" => {
                let other = f.root.parent().unwrap().join("foreign");
                fs::create_dir(&other).unwrap();
                fs::write(other.join("foreign.txt"), "foreign\n").unwrap();
                git(&other, &["init", "-q"]);
                git(&other, &["add", "."]);
                git_commit(&other, "base");
                pg_test_support::execute!(&f.pool, "UPDATE runs SET worktree_root=$1 WHERE id=$2", other.to_str().unwrap(), f.input.source_run_id.to_string());
            }
            "unsettled_signal" => {
                let session = uuid::Uuid::new_v4().to_string();
                pg_test_support::execute!(&f.pool, "INSERT INTO provider_sessions(provider_session_id,run_id,provider,lifecycle_state,process_fate,created_at,updated_at) VALUES ($1,$2,'fixture','orphan_settled','absent_verified','2026-09-20','2026-09-20')", &session, f.input.source_run_id.to_string());
                pg_test_support::execute!(&f.pool, "INSERT INTO shutdown_signal_side_effects(signal_effect_id,provider_session_id,shutdown_epoch,process_id,process_start_identity,signal_kind,generation,intent_state) VALUES ($1,$2,1,123,'fixture','kill',1,'dispatching')", uuid::Uuid::new_v4().to_string(), session);
            }
            "journals_over_128" => {
                for _ in 0..129 {
                    pg_test_support::execute!(&f.pool, "INSERT INTO command_journal(id,command_type,payload_json,run_id,created_at) VALUES ($1,'fixture','{}',$2,'2026-09-20')", uuid::Uuid::new_v4().to_string(), f.input.source_run_id.to_string());
                }
            }
            "oversized_artifact" => {
                fs::OpenOptions::new().write(true)
                    .open(f.run_meta_dir().join("proposals/current/proposal.md")).unwrap()
                    .set_len(256 * 1024 * 1024 + 1).unwrap();
            }
            _ => unreachable!(),
        }
        f.held(Some(expected_code)).await;
        f.pool.close().await;
    }

    // Mediation-owned agents and indirect runtime invocations change semantic witness and block.
    let f = Fixture::new().await;
    let med = uuid::Uuid::new_v4().to_string();
    pg_test_support::execute!(&f.pool, "INSERT INTO lead_conflict_mediations(id,run_id,conflict_id,conflict_fingerprint,lead_agent_id,status,created_at,updated_at) VALUES ($1,$2,'conflict','fingerprint','lead_orchestrator','settled','2026-09-20','2026-09-20')", &med, f.input.source_run_id.to_string());
    let before = source_semantic_witness(&f.pool, f.input.source_run_id).await.unwrap();
    pg_test_support::execute!(&f.pool, "INSERT INTO agent_executions(id,agent_id,provider,status,started_at,owner_kind,owner_id,lead_mediation_record_id) VALUES ($1,'lead_orchestrator','fixture','running','2026-09-20','lead_conflict_mediation',$2,$3)", uuid::Uuid::new_v4().to_string(), &med, &med);
    assert_ne!(before, source_semantic_witness(&f.pool, f.input.source_run_id).await.unwrap());
    f.held(Some("source_busy")).await;
    f.pool.close().await;

    let f = Fixture::new().await;
    let exec = uuid::Uuid::new_v4().to_string();
    let stage: String = pg_test_support::scalar!(&f.pool, "SELECT id FROM stage_executions");
    pg_test_support::execute!(&f.pool, "INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,owner_kind,owner_id) VALUES ($1,$2,'code_writer','fixture','completed','2026-09-20','stage_execution',$3)", &exec, &stage, &stage);
    let before = source_semantic_witness(&f.pool, f.input.source_run_id).await.unwrap();
    pg_test_support::execute!(&f.pool, "INSERT INTO runtime_invocations(id,agent_execution_id,provider,status,started_at) VALUES ($1,$2,'fixture','running','2026-09-20')", uuid::Uuid::new_v4().to_string(), exec);
    assert_ne!(before, source_semantic_witness(&f.pool, f.input.source_run_id).await.unwrap());
    f.held(Some("source_busy")).await;
    f.pool.close().await;

    // Transaction witness excludes only exact owned operation and its journals.
    let f = Fixture::new().await;
    let mut conn = f.pool.acquire().await.unwrap();
    let before = db::repos::run_continuation_witness::observe(&mut conn, f.input.source_run_id, None).await.unwrap();
    let source = f.input.source_run_id.to_string();
    let idea: String = sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=$1").bind(&source).fetch_one(&mut *conn).await.unwrap();
    let (op, journal, cmd_j) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
    seed_reserved_continuation(&mut conn, &source, &idea, &op, &uuid::Uuid::new_v4().to_string(), &journal).await;
    sqlx::query("INSERT INTO command_journal(id,command_type,payload_json,run_id,created_at) VALUES ($1,'InspectContinuation','{}',$2,'2026-09-20')").bind(&cmd_j).bind(&source).execute(&mut *conn).await.unwrap();
    sqlx::query("INSERT INTO run_continuation_commands(caller_fingerprint,caller_request_id,command,intent_sha256,source_run_id,operation_id,result_json,created_at) VALUES ('fixture',$1,'runs.continuation_activate',$2,$3,$4,$5,'2026-09-20')")
        .bind(uuid::Uuid::new_v4().to_string()).bind("e".repeat(64)).bind(&source).bind(&op).bind(json!({"journal_id":cmd_j}).to_string()).execute(&mut *conn).await.unwrap();
    assert_ne!(before, db::repos::run_continuation_witness::observe(&mut conn, f.input.source_run_id, None).await.unwrap());
    assert_eq!(before, db::repos::run_continuation_witness::observe(&mut conn, f.input.source_run_id, Some(&op)).await.unwrap());
    assert!(db::repos::run_continuation_witness::observe(
        &mut conn,
        f.input.source_run_id,
        Some(&uuid::Uuid::new_v4().to_string())
    )
    .await
    .is_err());
    sqlx::query("INSERT INTO command_journal(id,command_type,payload_json,run_id,created_at) VALUES ($1,'Unrelated','{}',$2,'2026-09-20')").bind(uuid::Uuid::new_v4().to_string()).bind(&source).execute(&mut *conn).await.unwrap();
    assert_ne!(before, db::repos::run_continuation_witness::observe(&mut conn, f.input.source_run_id, Some(&op)).await.unwrap());
}

/// Preparing a previewed plan closes the idle agents of its source.
#[tokio::test]
async fn p039_ordinary_end_of_an_agent_keeps_the_previewed_source() {
    let f = Fixture::new().await;
    pg_test_support::execute!(&f.pool, "INSERT INTO provider_sessions(provider_session_id,run_id,provider,lifecycle_state,process_fate,created_at,updated_at) VALUES ('agent',$1,'fixture','live','running','2026-09-20','2026-09-20')", f.input.source_run_id.to_string());
    let live = source_semantic_witness(&f.pool, f.input.source_run_id).await.unwrap();
    for (state, fate, same) in [
        ("terminated_graceful", "absent_verified", true),
        ("terminated_by_kill", "absent_verified", true),
        ("self_exit_observed", "absent_verified", true),
        ("orphan_settled", "absent_verified", false),
        ("live", "identity_ambiguous", false),
    ] {
        pg_test_support::execute!(&f.pool, "UPDATE provider_sessions SET lifecycle_state=$1,process_fate=$2,process_fate_updated_at='2026-09-21' WHERE provider_session_id='agent'", state, fate);
        let ended = source_semantic_witness(&f.pool, f.input.source_run_id).await.unwrap();
        assert_eq!(ended == live, same, "{state} {fate}");
    }
}

#[tokio::test]
async fn p039_workspace_deletions_renames_and_preimages() {
    // Large streaming blob and empty-file deletion preimages.
    let f = Fixture::new().await;
    let large = vec![0u8; 17 * 1024 * 1024];
    fs::write(f.root.join("large.bin"), &large).unwrap();
    fs::write(f.root.join("empty.txt"), []).unwrap();
    git(&f.root, &["add", "large.bin", "empty.txt"]);
    git_commit(&f.root, "historical preimages");
    fs::remove_file(f.root.join("large.bin")).unwrap();
    fs::remove_file(f.root.join("empty.txt")).unwrap();
    let before = tree(&f.root);
    let (_, prepared) = f.page().await;
    for (name, bytes) in [("large.bin", large.as_slice()), ("empty.txt", &[][..])] {
        let entry = entry_rel!(prepared, name);
        assert_eq!(entry.sha256, Some(ContentDigest::of(bytes)));
        assert_eq!(entry.bytes, bytes.len() as u64);
        assert_eq!(&*entry.reason, "preserve_workspace_deletion");
        assert!(entry.workspace_entry.as_ref().unwrap().deleted);
        wire_entry_val(entry);
    }
    assert_eq!(before, tree(&f.root));

    // Deleted path wire entry hashes real HEAD preimage without restoring file.
    let f = Fixture::new().await;
    fs::remove_file(f.root.join("product.txt")).unwrap();
    let before = tree(f.root.parent().unwrap());
    let (_, prepared) = f.page().await;
    let entry = entry_rel!(prepared, "product.txt");
    assert!(entry.workspace_entry.as_ref().unwrap().deleted && entry.role == EntryRole::PreserveOnly);
    assert_eq!((entry.sha256.as_ref(), entry.bytes), (Some(&ContentDigest::of(b"base\n")), 5));
    assert_eq!((entry.source_contract.as_deref(), entry.source_schema_version.as_deref()), (Some("git_head_blob"), Some("workspace_deletion_preimage_v1")));
    assert_eq!(wire_entry_val(entry)["reason"], "preserve_workspace_deletion");
    assert_eq!(before, tree(f.root.parent().unwrap()));

    // Renamed paths and staged-only deletions keep every entry and index preimage.
    let f = Fixture::new().await;
    fs::rename(f.root.join("product.txt"), f.root.join("renamed.txt")).unwrap();
    git(&f.root, &["add", "--", "product.txt", "renamed.txt"]);
    fs::write(f.root.join("staged-only.txt"), b"only in preserved index\n").unwrap();
    git(&f.root, &["add", "--", "staged-only.txt"]);
    fs::remove_file(f.root.join("staged-only.txt")).unwrap();
    let before = tree(f.root.parent().unwrap());
    let (_, prepared) = f.page().await;
    for name in ["product.txt", "renamed.txt", "staged-only.txt"] {
        wire_entry_val(entry_rel!(prepared, name));
    }
    let index = entry_rel!(prepared, "staged-only.txt");
    assert_eq!(index.source_contract.as_deref(), Some("git_index_blob"));
    assert_eq!(index.sha256.as_ref(), Some(&ContentDigest::of(b"only in preserved index\n")));
    assert_eq!(before, tree(f.root.parent().unwrap()));
}

#[tokio::test]
async fn p039_carried_seed_and_linear_second_fork() {
    // Installed immediate carried seed keeps original provenance and enables linear second fork.
    let mut f = Fixture::new().await;
    let plan = f.page().await.1.target().plan.clone();
    let id = add_incoming_with_relation(&mut f, "execution_seed", json!({})).await;
    f.apply_target_snapshots(&plan).await;
    let (page, prepared) = f.page().await;
    assert_eq!((prepared.inputs().len(), &prepared.inputs()[0].reference, prepared.inputs()[0].ancestor_manifest_sha256.len(), page.plan_summary.source_run_id, count_table(&f.pool, "artifacts").await), (1, &InputReference::CarriedInput { id }, 1, f.input.source_run_id, 1));
    assert_ne!(prepared.inputs()[0].original_run_id, f.input.source_run_id);

    // Reference-only input cannot be presented as proposal seed.
    let mut f = Fixture::new().await;
    let plan = f.page().await.1.target().plan.clone();
    add_incoming_with_relation(&mut f, "reference_only", json!({})).await;
    f.apply_target_snapshots(&plan).await;
    f.held(Some("artifact_provenance_invalid")).await;

    // Installed plain seed retains fresh binding without backfilling historical checksum.
    let mut f = Fixture::with_failed_dispatch().await;
    f.sql("DELETE FROM artifacts").await;
    let artifact = f.produced("proposal_current", DRAFT, b"# Original plain seed\n", false).await;
    f.input.selection.proposal_input = InputReference::Artifact { id: artifact };
    let (_, original) = f.page().await;
    let (seed, plan) = (original.inputs()[0].clone(), original.target().plan.clone());
    add_incoming_with_relation(&mut f, "execution_seed", seed.historical_approval_relation.clone()).await;
    f.apply_target_snapshots(&plan).await;
    let (_, prepared) = f.page().await;
    let carried = &prepared.inputs()[0];
    assert_eq!((carried.original_artifact_id, &carried.sha256, &*carried.source_schema_version, &carried.historical_approval_relation["provenance"]["content_binding"], f.art_sha(artifact).await), (artifact, &seed.sha256, "legacy_plain_proposal_v1", &json!("fresh_observation_only"), None));
    fs::write(carried.source_path(), b"# Tampered copied seed\n").unwrap();
    f.held(None).await;
}

#[cfg(test)]
use db::test_postgres as pg_fixture;
