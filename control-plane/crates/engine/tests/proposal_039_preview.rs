// boundary-no-op: waveaj-aj2 test-only consolidation and SQLite->PG drift cleanup; APIs and boundaries unchanged.
#[path = "p039_fixture/repository.rs"]
#[allow(dead_code)]
mod repository;
#[path = "p039_fixture/successor.rs"]
#[allow(dead_code)]
mod successor;
use repository::{git, git_commit, write_mk as write_file_mk};

use domain::ids::RunId;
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
const HISTORICAL_BACKLOG: &str = "schema_version: implementation_backlog_v1\nproposal_revision_id: p095-refined-v16\nstatus: ready_for_implementation\nbacklog_items:\n  - id: P095-IMPL-001\n    title: Durable causal ordinals\n    owner_class: reliability\n    description: Preserve event ordering across restarts.\n    state: open\n    extra_context: do not drop unresolved findings\n";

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

struct Fixture { _temp: tempfile::TempDir, root: PathBuf, pool: PgPool, input: PreviewInput }

impl Fixture {
    async fn new() -> Self { Self::new_with_database(false).await }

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
        fs::create_dir_all(&meta_dir).unwrap();
        let deliv = repository::delivery_json("fixture-repository", &root, &root.parent().unwrap().join("not-created"));
        let head = repository::git_head(&root);
        repository::seed_blocked_run(&pool, &idea, run, &root, &root, &meta_dir, &meta, &old, &catalog, &deliv, &head).await;
        let proposal = repository::accept_records(&pool, run, &[("proposal_current", "proposal_current", "# Proposal\nPreserve current work.\n")]).await[0];
        let input = repository::preview_input(run, deliv, InputReference::Artifact { id: proposal }, Some(2));
        Self { _temp: temp, root, pool, input }
    }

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

    async fn accept(&self, name: &str, contract: &str, body: &str) -> uuid::Uuid {
        repository::accept_records(&self.pool, self.input.source_run_id, &[(name, contract, body)]).await[0]
    }

    /// The accepted version behind a source document, read from its address.
    async fn body(&self, input: &preview_types::CanonicalSourceInput) -> String {
        db::repos::workflow_outputs::read_artifact_uri(&self.pool, input.original_run_id, input.source_path().to_str().unwrap()).await.unwrap().content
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

}

fn review_summary(finding: &str) -> String {
    json!({
        "schema_version":"proposal_review_summary_v2","pass":false,"average_score":7.0,"aggregate_score":7.0,
        "min_individual_score":7.0,"blocker_count":1,"blocking_issues":[finding],"summary":"Unresolved finding",
        "blocking_required_changes":[finding],"advisory_follow_ups":[],"recurring_themes":[],"decision":"revise"
    }).to_string()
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
    // A carried version stays where it was accepted: in the ancestor.
    let own = f.proposal_id().to_string();
    let (address, contract): (String, String) = sqlx::query_as("SELECT file_path,contract_id FROM artifacts WHERE id=$1").bind(&own).fetch_one(&f.pool).await.unwrap();
    let body = db::repos::workflow_outputs::read_artifact_uri(&f.pool, source.id, &address).await.unwrap().content;
    pg_test_support::execute!(&f.pool, "DELETE FROM artifacts WHERE run_id=$1", source.id.to_string());
    pg_test_support::execute!(&f.pool, "UPDATE runs SET status='completed' WHERE id=$1", source.id.to_string());
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,worktree_root,chainworks_meta_root,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash,delivery_configuration_json,agent_catalog_yaml_path) VALUES ($1,$2,'blocked',$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
        .bind(ancestor.to_string()).bind(source.idea_id.to_string()).bind(&source.workflow_id).bind(&source.workflow_title)
        .bind(&source.workspace_root).bind(&source.artifact_root).bind("2026-09-20T00:00:00Z").bind(&source.current_state)
        .bind(anc_root.to_str().unwrap()).bind(&source.chainworks_meta_root).bind(&source.workflow_snapshot_json).bind(&source.catalog_snapshot_json)
        .bind(&source.workflow_snapshot_hash).bind(&source.catalog_snapshot_hash).bind(&source.delivery_configuration_json).bind(&source.agent_catalog_yaml_path)
        .execute(&f.pool).await.unwrap();
    let artifact = repository::accept_records(&f.pool, ancestor, &[("proposal_current", &contract, &body)]).await[0];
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
    let hash = format!("{:x}", Sha256::digest(&body));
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
    let mut relation = prepared.inputs()[0].historical_approval_relation.clone();
    let provenance = relation.as_object_mut().unwrap().remove("provenance").unwrap();
    assert_eq!(relation, json!({"authority":"none","binding":"unproven","fresh_review_required":true,"fresh_approval_required":true}));
    assert_eq!((&provenance["generation"], &provenance["content_binding"]), (&json!(1), &json!("historical_checksum")));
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
    let stage: String = pg_test_support::scalar!(&f.pool, "SELECT id FROM stage_executions WHERE run_id=$1 AND stage_id=$2", f.input.source_run_id.to_string(), PREPARE);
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
    for trigger in ["workspace", "db_semantic", "accepted_version", "generation", "skill", "target_yaml", "selection"] {
        let mut f = Fixture::new().await;
        let (page, prepared) = f.page().await;
        f.input.cursor = page.next_cursor;
        match trigger {
            "workspace" => fs::write(f.root.join("product.txt"), "changed since first page\n").unwrap(),
            "db_semantic" => f.sql("UPDATE ideas SET body='changed scope'").await,
            "accepted_version" => {
                f.accept("audit_report", "audit_report_v1", &json!({"status":"pass","matches_proposal":true,"missing_items":[],"extra_items":[],"defects":[],"required_fixes":[]}).to_string()).await;
            }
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
    let run = f.input.source_run_id.to_string();
    pg_test_support::execute!(&f.pool, "INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES ('work','invoke_agent',$1,'running',$2,$3,'2026-09-18','2026-09-18')", json!({"run_id":run,"stage_id":PREPARE}).to_string(), &run, PREPARE);
    f.sql("UPDATE work_items SET status='completed',completed_at='2026-09-18T01:00:00Z' WHERE id='work'").await;
    let error = sqlx::query(
        "UPDATE work_items SET payload_json='{}' WHERE kind='invoke_agent' AND status='completed'",
    )
    .execute(&f.pool)
    .await
    .unwrap_err();
    assert_eq!(error.as_database_error().unwrap().message(), "immutable_completion");
}

/// The generation that accepted a version is the evidence of its producer.
#[tokio::test]
async fn p039_accepted_version_proves_its_producer() {
    let mut f = Fixture::new().await;
    let id = f.accept("proposal_current", "control_plane.output", "# Ordinary proposal\n").await;
    f.input.selection.proposal_input = InputReference::Artifact { id };
    let before = tree(&f.root);
    let (_, prepared) = f.page().await;
    let seed = &prepared.inputs()[0];
    assert_eq!((seed.original_artifact_id, seed.role), (id, EntryRole::ExecutionSeed));
    assert_eq!((&*seed.source_contract, &*seed.source_schema_version), ("control_plane.output", "legacy_plain_proposal_v1"));
    assert_eq!((&seed.historical_approval_relation["binding"], &seed.historical_approval_relation["fresh_review_required"]), (&json!("unproven"), &json!(true)));
    let stage: String = pg_test_support::scalar!(&f.pool, "SELECT stage_execution_id FROM workflow_output_generations WHERE generation=2");
    let provenance = &seed.historical_approval_relation["provenance"];
    assert_eq!((&provenance["generation"], &provenance["stage_execution_id"], &provenance["content_binding"]), (&json!(2), &json!(stage), &json!("historical_checksum")));
    assert_eq!(f.body(seed).await, "# Ordinary proposal\n");
    assert_eq!(before, tree(&f.root));

    // A later version does not relabel the one that was selected.
    f.accept("proposal_current", "control_plane.output", "# New revision\n").await;
    let (_, prepared) = f.page().await;
    assert_eq!(f.body(by_id!(prepared, id)).await, "# Ordinary proposal\n");

    for sql in [
        "UPDATE artifacts SET stage_id='state_2_proposal_drafted'",
        "UPDATE artifacts SET agent_execution_id='other'",
        "UPDATE artifacts SET provider='invented'",
        "UPDATE artifacts SET checksum_sha256=NULL",
        "UPDATE artifacts SET size_bytes=size_bytes+1",
        "UPDATE artifacts SET file_path=replace(file_path,'/workflow-outputs/2/','/workflow-outputs/9/')",
    ] {
        let mut f = Fixture::new().await;
        let id = f.accept("proposal_current", "control_plane.output", "# Ordinary proposal\n").await;
        f.input.selection.proposal_input = InputReference::Artifact { id };
        pg_test_support::execute!(&f.pool, "INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,owner_kind,owner_id) SELECT 'other',id,'code_writer','fixture','completed','2026-09-20','stage_execution',id FROM stage_executions WHERE stage_id=$1", PREPARE);
        f.page().await;
        f.sql(sql).await;
        f.held(Some("artifact_provenance_invalid")).await;
    }
}

/// A source that kept a document in a file has nothing to carry.
#[tokio::test]
async fn p039_source_document_in_a_file_is_refused() {
    let bytes = b"# Proposal\nKept in a file.\n".as_slice();
    for selected in [true, false] {
        let mut f = Fixture::new().await;
        f.page().await;
        let path = f.run_meta_dir().join("kept.md");
        write_file_mk(&path, bytes);
        let id = uuid::Uuid::new_v4();
        let (name, contract) = if selected { ("proposal_current", "proposal_current") } else { ("implementation_plan", "control_plane.output") };
        repository::insert_artifact(&f.pool, id, f.input.source_run_id, PREPARE, "system", name, contract, &path, bytes).await;
        if selected { f.input.selection.proposal_input = InputReference::Artifact { id }; }
        f.held(Some("artifact_provenance_invalid")).await;
    }
}

#[tokio::test]
async fn p039_schemas_backlog_and_dynamic_reviewer_references() {
    // Exact human, decomposition, and audit finding schemas remain mandatory ReferenceOnly.
    let f = Fixture::new().await;
    for (name, value) in [
        ("blocker_boundary_human_decision", json!({"schema_version":"blocker_boundary_human_decision_v1","decision_label":"followup_proposal","notes":"unresolved human boundary"})),
        ("proposal_decomposition_plan", json!({"schema_version":"proposal_decomposition_plan_v1","requires_split":true,"implementation_start_decision":"split_before_implementation","children":[{"title":"Preserve this scope"}]})),
        ("quality_gate_blocker_assessment", json!({"schema_version":"quality_gate_blocker_assessment_v1","blockers":[]})),
        ("blocker_boundary_status", json!({"schema_version":"blocker_boundary_status_v1","status":"blocked","assessment_generation_id":"generation-1","projection_integrity":"valid","followup_proposal_required":true,"has_release_blocking_external_blockers":true,"has_no_release_blocking_external_blockers":false,"workflow_route_hint":"human_boundary"})),
        ("blocker_boundary_approval_request", json!({"schema_version":"blocker_boundary_approval_request_v1","question":"How should this blocker be handled?","allowed_decisions":["followup_proposal"],"label_to_approval_state":{"followup_proposal":"granted"}})),
        ("followup_proposal_seed", json!({"schema_version":"followup_proposal_seed_v1","title":"Follow-up","problem":"Unresolved boundary","proposed_scope":"Separate change"})),
    ] {
        f.accept(name, value["schema_version"].as_str().unwrap(), &value.to_string()).await;
    }
    let audit_id = f.accept("audit_report", "audit_report_v1", &json!({"status":"needs_code_fixes","matches_proposal":false,"missing_items":[],"extra_items":[],"defects":[{"owner":"human","description":"scope undecided"}],"required_fixes":["human decision"]}).to_string()).await;
    let before = tree(&f.root);
    let (_, prepared) = f.page().await;
    assert_eq!(prepared.inputs().len(), 8);
    assert_eq!(prepared.inputs().iter().filter(|i| i.mandatory && i.role == EntryRole::ReferenceOnly).count(), 7);
    assert_eq!(by_id!(prepared, audit_id).immediate_source_run_id, f.input.source_run_id);
    assert_eq!(before, tree(&f.root));
    assert_eq!(count_table(&f.pool, "active_artifact_contracts").await, 0);

    // Reopened reader uses original frozen human schema, not current target catalog.
    let mut f = Fixture::new_with_database(true).await;
    let bytes = r#"{"schema_version":"blocker_boundary_human_decision_v1","decision_label":"followup_proposal","notes":"Keep unresolved boundary"}"#;
    let id = f.accept("blocker_boundary_human_decision", "blocker_boundary_human_decision_v1", bytes).await;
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
    assert_eq!((&input.sha256, &input.source_contract, input.role, f.body(input).await), (&old.sha256, &old.source_contract, EntryRole::ReferenceOnly, bytes.to_owned()));
    let frozen: Value = serde_json::from_str(&f.frozen_plan().await.catalog_snapshot_json).unwrap();
    assert_eq!(frozen["contracts"]["blocker_boundary_human_decision_v1"]["required_fields"], json!(["schema_version", "decision_label"]));

    // P095 YAML backlog & plan reference-only; unknown/malformed backlog holds.
    for identity in ["codex_acp.output", "implementation_backlog", "implementation_backlog_v1"] {
        let f = Fixture::new().await;
        let id = f.accept("implementation_backlog", identity, HISTORICAL_BACKLOG).await;
        f.accept("implementation_plan", "codex_acp.output", "# Historical plan\n").await;
        let before = tree(&f.root);
        let (_, prepared) = f.page().await;
        let backlog = by_id!(prepared, id);
        assert!(backlog.role == EntryRole::ReferenceOnly && backlog.mandatory);
        assert_eq!(backlog.source_schema_version, "legacy_implementation_backlog_v1");
        assert_eq!(f.body(backlog).await, HISTORICAL_BACKLOG);
        assert!(prepared.inputs().iter().any(|i| i.logical_name == "implementation_plan" && i.role == EntryRole::ReferenceOnly));
        assert_eq!(before, tree(&f.root));
    }
    for bytes in [
        "schema_version: implementation_backlog_v2\nbacklog_items: []\n",
        "schema_version: implementation_backlog_v1\nproposal_revision_id: v1\nstatus: ready_for_implementation\nbacklog_items: [{id: 1}]\n",
    ] {
        let f = Fixture::new().await;
        f.accept("implementation_backlog", "codex_acp.output", bytes).await;
        f.held(Some("artifact_provenance_invalid")).await;
    }

    // The review of a dynamic reviewer is found by its contract.
    let f = Fixture::new().await;
    let plan = f.frozen_plan().await;
    let binding = plan.dynamic_candidate_bindings.iter().find(|b| b.agent_id == "proposal_reviewer_rust_architect").unwrap();
    let agent: workflow::plan::ResolvedAgent = serde_json::from_str(&binding.resolved_agent_snapshot_json).unwrap();
    let name = "proposal_review_rust_architect";
    assert!(!plan.artifact_paths.contains_key(name));
    let value = json!({"agent_id":agent.agent_id,"role":"rust_architect","score":7,"decision":"revise","verdict":"revise","summary":"Keep unresolved lifetime finding","issues":["OLD-RUST-1"],"blocking_issues":["OLD-RUST-1"],"non_blocking_issues":[],"suggestions":[],"assumptions":[]});
    let id = f.accept(name, "proposal_review_v1", &value.to_string()).await;
    let page = f.page().await.1;
    let review = by_id!(page, id);
    assert!(review.mandatory && review.role == EntryRole::ReferenceOnly);
    assert_eq!(f.body(review).await, value.to_string());
    let mut changed = value;
    changed.as_object_mut().unwrap().remove("blocking_issues");
    f.accept(name, "proposal_review_v1", &changed.to_string()).await;
    f.held(Some("artifact_provenance_invalid")).await;
}

/// The reader that recognised a plan or a backlog names itself in the preview.
/// The manifest must keep the contract that their producer declared.
#[tokio::test]
async fn p039_implementation_documents_can_be_prepared() {
    let f = Fixture::new().await;
    let documents = ["implementation_plan", "implementation_backlog"];
    f.accept(documents[0], "codex_acp.output", "# Historical plan\n").await;
    f.accept(documents[1], "codex_acp.output", HISTORICAL_BACKLOG).await;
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
async fn p039_review_generations_keep_their_own_content() {
    let f = Fixture::new().await;
    let (old_b, cur_b) = (review_summary("OLD-UNRESOLVED"), review_summary("NEW-UNRESOLVED"));
    let old = f.accept("proposal_review_summary", "proposal_review_summary_v2", &old_b).await;
    let cur = f.accept("proposal_review_summary", "proposal_review_summary_v2", &cur_b).await;
    let before = tree(&f.root);
    let (_, prepared) = f.page().await;
    let (old_in, cur_in) = (by_id!(prepared, old), by_id!(prepared, cur));
    assert_eq!((f.body(old_in).await, f.body(cur_in).await), (old_b, cur_b));
    assert!(old_in.mandatory && cur_in.mandatory);
    assert_eq!(before, tree(&f.root));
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
    ] {
        let mut f = Fixture::new().await;
        match case {
            "missing_stage" => { pg_test_support::execute!(&f.pool, "DELETE FROM stage_executions WHERE stage_id=$1", PREPARE); }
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
                f.accept("audit_report", "audit_report_v99", "{}").await;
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
    let stage: String = pg_test_support::scalar!(&f.pool, "SELECT id FROM stage_executions WHERE stage_id=$1", PREPARE);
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

    // A plain seed keeps its contract and its evidence through the fork.
    let mut f = Fixture::new().await;
    let artifact = f.accept("proposal_current", "control_plane.output", "# Original plain seed\n").await;
    f.input.selection.proposal_input = InputReference::Artifact { id: artifact };
    let (_, original) = f.page().await;
    let (seed, plan) = (original.inputs()[0].clone(), original.target().plan.clone());
    add_incoming_with_relation(&mut f, "execution_seed", seed.historical_approval_relation.clone()).await;
    f.apply_target_snapshots(&plan).await;
    let (_, prepared) = f.page().await;
    let carried = &prepared.inputs()[0];
    assert_eq!((&carried.sha256, &*carried.source_schema_version, &carried.historical_approval_relation), (&seed.sha256, "legacy_plain_proposal_v1", &seed.historical_approval_relation));
    assert_eq!(f.body(carried).await, "# Original plain seed\n");
}

#[cfg(test)]
use db::test_postgres as pg_fixture;
