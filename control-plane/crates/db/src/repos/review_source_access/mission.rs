//! Bind implicit Idea context to the actual delivery and frozen producer role.
//! Returned output bytes never declare their own authority.
use super::{AccessError, SourceProvenance};
use anyhow::Result;
use domain::{
    ids::{IdeaId, RunId},
    snapshot_integrity::{verify_complete_pair_v1, SnapshotIntegrityV1},
};
use sqlx::PgConnection;
use std::collections::BTreeMap;

#[derive(Copy, Clone, PartialEq, Eq)]
enum WorktreeUse {
    Repository,
    Optional,
    Required,
}

pub(super) struct Contract {
    pub(super) seed: SourceProvenance,
    protected: bool,
    worktree_roles: BTreeMap<String, WorktreeUse>,
    all_provider_prompts: bool,
    legacy_owners: BTreeMap<String, String>,
    legacy_claims: BTreeMap<String, bool>,
}

impl Contract {
    pub(super) async fn load(conn: &mut PgConnection, run: RunId) -> Result<Self> {
        type Row = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            bool,
        );
        let (idea,workflow,catalog,workflow_hash,catalog_hash,protected):Row = sqlx::query_as(
            "SELECT idea_id,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash, (EXISTS(SELECT 1 FROM review_source_access_policies p WHERE p.run_id=runs.id)
              OR EXISTS(SELECT 1 FROM review_item_revisions i WHERE i.run_id=runs.id)
              OR EXISTS(SELECT 1 FROM review_scope_plans s WHERE s.run_id=runs.id)
              OR EXISTS(SELECT 1 FROM review_context_snapshots cs WHERE cs.run_id=runs.id)) FROM runs WHERE id=$1",
        ).bind(run.to_string()).fetch_optional(&mut *conn).await?.ok_or(AccessError::NotFound)?;
        Self::from_snapshot(
            run,
            idea,
            workflow,
            catalog,
            workflow_hash,
            catalog_hash,
            protected,
        )
    }

    pub(super) fn from_snapshot(
        run: RunId,
        idea: String,
        workflow: Option<String>,
        catalog: Option<String>,
        workflow_hash: Option<String>,
        catalog_hash: Option<String>,
        protected: bool,
    ) -> Result<Self> {
        let mut result = Self {
            seed: SourceProvenance::IdeaSeed {
                run_id: run,
                idea_id: idea.parse::<IdeaId>().map_err(|_| AccessError::NotFound)?,
            },
            protected,
            worktree_roles: BTreeMap::new(),
            all_provider_prompts: false,
            legacy_owners: BTreeMap::new(),
            legacy_claims: BTreeMap::new(),
        };
        let pair = match verify_complete_pair_v1(
            workflow.as_deref(),
            catalog.as_deref(),
            workflow_hash.as_deref(),
            catalog_hash.as_deref(),
        ) {
            SnapshotIntegrityV1::Absent => return Ok(result),
            SnapshotIntegrityV1::Invalid(_) => return Err(AccessError::NotFound.into()),
            SnapshotIntegrityV1::Verified(pair) => pair,
        };
        let catalog: serde_json::Value =
            serde_json::from_str(pair.catalog_json).map_err(|_| AccessError::NotFound)?;
        let catalog = catalog.as_object().ok_or(AccessError::NotFound)?;
        let extension = catalog.get("chainworks_compiled");
        match catalog.get("catalog_snapshot_format_version") {
            None if extension.is_none() => {}
            Some(v) if v.as_u64() == Some(1) && extension.is_none() => {}
            Some(v) if v.as_u64() == Some(2) => {
                let ext = extension
                    .and_then(|v| v.as_object())
                    .ok_or(AccessError::NotFound)?;
                if ext.len() != 3
                    || ext.get("schema_version").and_then(|v| v.as_u64()) != Some(1)
                    || ext.get("mission_context_version").and_then(|v| v.as_str())
                        != Some("agent_mission_context_v1")
                    || !ext.get("skill_bundles").is_some_and(|v| v.is_object())
                {
                    return Err(AccessError::NotFound.into());
                }
                result.all_provider_prompts = true;
            }
            _ => return Err(AccessError::NotFound.into()),
        }
        let workflow: serde_json::Value =
            serde_json::from_str(pair.workflow_json).map_err(|_| AccessError::NotFound)?;
        // Original admission evidence is also captured from pre-128 stores. The
        // persisted review records above and either frozen workflow representation
        // identify protected history without depending on later migration views.
        result.protected |= !workflow["review_context_contract_version"].is_null()
            || !workflow["workflow"]["review_context_contract_version"].is_null();
        let states = workflow
            .get("states")
            .and_then(|v| v.as_object())
            .ok_or(AccessError::NotFound)?;
        let initial = workflow
            .get("initial_state")
            .and_then(|v| v.as_str())
            .ok_or(AccessError::NotFound)?;
        if !states.contains_key(initial) || !catalog.get("agents").is_some_and(|v| v.is_array()) {
            return Err(AccessError::NotFound.into());
        }
        if !result.all_provider_prompts {
            for agent in catalog["agents"].as_array().ok_or(AccessError::NotFound)? {
                let role = agent["id"].as_str().ok_or(AccessError::NotFound)?;
                let policy = &agent["worktree_policy"];
                if !policy.is_null() && (!policy.is_object() || !policy["strategy"].is_string()) {
                    return Err(AccessError::NotFound.into());
                }
                let writer = match policy.get("write_enabled") {
                    None => false,
                    Some(value) => value.as_bool().ok_or(AccessError::NotFound)?,
                };
                let strategy = policy
                    .get("strategy")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_str().ok_or(AccessError::NotFound))
                    .transpose()?;
                let required = domain::execution_root::requires_worktree(strategy)
                    || (!writer
                        && strategy.is_none()
                        && domain::execution_root::implicit_implementation_reader(role));
                let usage = if required {
                    WorktreeUse::Required
                } else if writer || role == "code_writer" {
                    WorktreeUse::Optional
                } else {
                    WorktreeUse::Repository
                };
                result.worktree_roles.insert(role.into(), usage);
            }
            for (id, state) in states {
                if state.get("run").is_none_or(|v| v.is_null())
                    && state.get("run_after_approval").is_none_or(|v| v.is_null())
                {
                    if let Some(owner) = state.get("owner").and_then(|v| v.as_str()) {
                        result.legacy_owners.insert(id.clone(), owner.into());
                    }
                }
            }
        }
        Ok(result)
    }

    pub(super) async fn provider_seed(
        &mut self,
        conn: &mut PgConnection,
        run: RunId,
        stage_execution: &str,
        stage: &str,
        role: &str,
        execution: &str,
    ) -> Result<Option<&SourceProvenance>> {
        self.provider_seed_graph(
            &mut super::GraphReader::Local(&mut super::Reader::direct(conn)),
            run,
            stage_execution,
            stage,
            role,
            execution,
        )
        .await
    }

    pub(super) async fn provider_seed_graph(
        &mut self,
        reader: &mut super::GraphReader<'_, '_>,
        run: RunId,
        stage_execution: &str,
        stage: &str,
        role: &str,
        execution: &str,
    ) -> Result<Option<&SourceProvenance>> {
        if matches!(
            role,
            "commit_and_push_to_github" | "build_archive_and_push_connect"
        ) {
            return Ok(None);
        }
        if self.all_provider_prompts
            || self
                .legacy_owners
                .get(stage)
                .is_some_and(|owner| owner == role)
        {
            return Ok(Some(&self.seed));
        }
        // Old flat invocations can predate the frozen snapshot quartet. Only
        // an engine-owned claim for this precise execution can add provenance.
        // The owner enqueue path records the stage name and empty inputs/outputs.
        let carries_seed = if let Some(value) = self.legacy_claims.get(execution) {
            *value
        } else {
            // WorktreeProvisioner names the execution root and branch from the Idea title.
            // A legacy producer can receive that value in the cwd, task header, source
            // guidance or output path. Trust only the original engine-owned claim for
            // this actor. A replaced claim cannot disprove a frozen worktree assignment.
            let usage = self.worktree_roles.get(role).copied();
            let possible = match usage {
                Some(usage) => usage != WorktreeUse::Repository,
                None => {
                    self.protected
                        || domain::execution_root::implicit_implementation_reader(role)
                        || role == "code_writer"
                }
            };
            let required = usage == Some(WorktreeUse::Required);
            // The execution and original claim identify the same durable session
            // generation. Its cwd and the rendered task header must agree on the
            // repository root. A later stage can provision a worktree at any time.
            // If several claims exist, a single exposed or ambiguous claim governs.
            let claimed = match reader {
                super::GraphReader::Postgres(pg) => sqlx::query_scalar::<_,Option<bool>>(r#"
                SELECT BOOL_OR(CASE
                  WHEN w.kind IS DISTINCT FROM 'invoke_agent' OR w.stage_id IS DISTINCT FROM $4
                    OR w.payload_json::JSONB->>'agent_id' IS DISTINCT FROM $5
                    OR w.payload_json::JSONB->>'stage_execution_id' IS DISTINCT FROM $2 THEN TRUE
                  WHEN (w.payload_json::JSONB->'task_inputs') ?| ARRAY['input.idea','idea']
                    OR (w.payload_json::JSONB->>'task_name'=w.stage_id
                     AND w.payload_json::JSONB->'task_inputs'='[]'::JSONB
                     AND w.payload_json::JSONB->'task_outputs'='[]'::JSONB) THEN TRUE
                  WHEN $7 OR w.payload_json::JSONB->>'worktree_strategy' IN ('dedicated','shared_implementation_worktree') THEN TRUE
                  WHEN STRPOS(w.payload_json::JSONB->>'prompt',CHR(10)||'Worktree root: ')>0
                    OR STRPOS(w.payload_json::JSONB->>'prompt',CHR(10)||'Implementation worktree root: ')>0
                    OR STRPOS(w.payload_json::JSONB->>'prompt',CHR(10)||'Implementation worktree: ')>0 THEN TRUE
                  WHEN $6 OR (w.payload_json::JSONB->>'worktree_write_enabled')::BOOLEAN THEN
                    CASE WHEN ($8 OR (w.payload_json::JSONB->>'worktree_write_enabled')::BOOLEAN)
                     AND STRPOS(w.payload_json::JSONB->>'prompt',CHR(10)||'Workspace root: '||(r.facts->>'workspace_root')||CHR(10))>0
                     AND EXISTS(SELECT 1 FROM public.publication_guards a
                       JOIN public.session_generations g ON g.store_id=a.store_id AND g.id=a.facts->>'session_generation_id'
                        AND g.id=c.facts->>'current_session_generation_id'
                       JOIN public.session_lineages l ON l.store_id=g.store_id AND l.id=g.lineage_id
                        AND l.id=a.facts->>'session_lineage_id' AND l.run_id=$1
                       WHERE a.store_id=c.store_id AND a.relation='control_agent_executions'
                        AND a.identity=$3 AND a.facts->>'id'=a.identity AND a.facts->>'stage_execution_id'=$2
                        AND a.facts->>'agent_id'=$5 AND g.invocation_owner_key<>''
                        AND g.invocation_owner_key=a.facts->>'invocation_owner_key'
                        AND g.working_directory<>'' AND g.working_directory=r.facts->>'workspace_root')
                     THEN FALSE ELSE TRUE END
                  ELSE FALSE END)
                FROM public.publication_guards c
                JOIN public.publication_guards r ON r.store_id=c.store_id AND r.relation='control_runs'
                 AND r.identity=$1 AND r.facts->>'id'=r.identity
                LEFT JOIN public.work_items w ON w.store_id=c.store_id AND w.id=c.facts->>'source_work_item_id' AND w.run_id=$1
                WHERE c.store_id=$9 AND c.relation='control_artifact_source_generation_claims'
                  AND c.facts->>'run_id'=$1 AND c.facts->>'owner_kind'='stage_execution' AND c.facts->>'owner_id'=$2
                  AND c.facts->>'stage_execution_id'=$2 AND c.facts->>'agent_execution_id'=$3"#)
                .bind(run.to_string()).bind(stage_execution).bind(execution).bind(stage).bind(role)
                .bind(possible).bind(required).bind(usage == Some(WorktreeUse::Optional))
                .bind(pg.store).fetch_one(&mut *pg.conn).await?,
                super::GraphReader::Local(reader) => sqlx::query_scalar::<_, Option<bool>>(r#"
                SELECT BOOL_OR(CASE
                  WHEN NOT forge.valid_json(w.payload_json) THEN TRUE
                  WHEN w.kind IS DISTINCT FROM 'invoke_agent' OR w.stage_id IS DISTINCT FROM $4
                    OR forge.field(w.payload_json,'$.agent_id') IS DISTINCT FROM $5
                    OR forge.field(w.payload_json,'$.stage_execution_id') IS DISTINCT FROM $2 THEN TRUE
                  WHEN EXISTS(SELECT 1 FROM forge.entries(w.payload_json,'$.task_inputs') WHERE value IN ('input.idea','idea'))
                    OR (forge.field(w.payload_json,'$.task_name')=w.stage_id
                        AND forge.field(w.payload_json,'$.task_inputs')='[]' AND forge.field(w.payload_json,'$.task_outputs')='[]') THEN TRUE
                  WHEN $7 OR forge.field(w.payload_json,'$.worktree_strategy') IN ('dedicated','shared_implementation_worktree') THEN TRUE
                  WHEN strpos(forge.field(w.payload_json,'$.prompt'),chr(10)||'Worktree root: ')>0
                    OR strpos(forge.field(w.payload_json,'$.prompt'),chr(10)||'Implementation worktree root: ')>0
                    OR strpos(forge.field(w.payload_json,'$.prompt'),chr(10)||'Implementation worktree: ')>0 THEN TRUE
                  WHEN $6 OR (w.payload_json::jsonb->>'worktree_write_enabled')::boolean THEN
                    CASE WHEN ($8 OR (w.payload_json::jsonb->>'worktree_write_enabled')::boolean)
                      AND strpos(forge.field(w.payload_json,'$.prompt'),chr(10)||'Workspace root: '||r.workspace_root||chr(10))>0
                      AND EXISTS(
                        SELECT 1 FROM agent_executions a
                        JOIN session_generations g ON g.id=a.session_generation_id AND g.id=c.current_session_generation_id
                        JOIN session_lineages l ON l.id=g.lineage_id AND l.id=a.session_lineage_id AND l.run_id=c.run_id
                        WHERE a.id=c.agent_execution_id AND a.stage_execution_id=c.stage_execution_id AND a.agent_id=$5
                          AND g.invocation_owner_key<>'' AND g.invocation_owner_key=a.invocation_owner_key
                          AND g.working_directory<>'' AND g.working_directory=r.workspace_root
                      ) THEN FALSE ELSE TRUE END
                  ELSE FALSE END)
                FROM artifact_source_generation_claims c
                JOIN runs r ON r.id=c.run_id
                LEFT JOIN work_items w ON w.id=c.source_work_item_id AND w.run_id=c.run_id
                WHERE c.run_id=$1 AND c.owner_kind='stage_execution' AND c.owner_id=$2
                  AND c.stage_execution_id=$2 AND c.agent_execution_id=$3"#)
                .bind(run.to_string()).bind(stage_execution).bind(execution).bind(stage).bind(role)
                .bind(possible).bind(required).bind(usage == Some(WorktreeUse::Optional)).fetch_one(reader.connection()).await?,
            };
            let value = claimed.unwrap_or(possible);
            self.legacy_claims.insert(execution.into(), value);
            value
        };
        Ok(carries_seed.then_some(&self.seed))
    }
}
