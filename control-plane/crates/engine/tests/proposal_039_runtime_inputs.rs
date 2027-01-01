use db::repos::workflow_outputs; use domain::{ agent::{ AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement } , ids::{ AgentExecutionId,
StageExecutionId } , run::Run, run_carry_forward::EntryRole, } ; use engine::{ event_bus, executor::claim_next_invoke_agent_with_start, orchestrator::{
build_task_prompt_for_runtime, Orchestrator } , run_carry_forward::{ inputs::{ output_for_predicate, resolve_execution_input, resolve_task_inputs, InputOrigin,
OutputResolution, } , read_manifest, ManifestV1, } , work_queue::WorkQueue, } ; use serde_json::Value; use std::fs; #[allow (dead_code)] mod p039_fixture; use p039_fixture::Fixture; async fn
activated () -> (Fixture, ManifestV1, Run) { let f = Fixture::with_source_rename ("renamed.txt").await.with_rollout_seed ().await; let (svc, p, _, _, op) = f.
service_prepare ().await; let m = read_manifest (&op).await.unwrap (); let res = f.activate (&svc, &p, &op).await; assert_eq !(res ["status"], "accepted",
"{res:#}"); let run = db::repos::runs::find_by_id (&f.pool, m.successor.id).await.unwrap ().unwrap (); assert !(!m.workspace.checkout_root.join ("product.txt"
).exists ()); assert_eq !(fs::read (m.workspace.checkout_root.join ("renamed.txt")).unwrap (), b"dirty source\n"); (f, m, run) } fn orchestrator (pool : &sqlx::PgPool) -> Orchestrator { Orchestrator::new (pool.clone (), event_bus::new_bus (32), WorkQueue::new (pool.clone ())) }
/// Route the proposal writer of a successor and accept its answer.
async fn writer_answers (f : &Fixture, run : &Run, outputs : &[(&str, &str)]) -> (Value, AgentExecutionId) { pg_test_support::execute !(&f.pool,
"UPDATE runs SET current_state='state_5_proposal_refined' WHERE id=$1", run.id.to_string ()); orchestrator (&f.pool).advance_run (run.id).await.unwrap (); let
past = (chrono::Utc::now () - chrono::Duration::seconds (2)).to_rfc3339 (); pg_test_support::execute !(&f.pool,
"UPDATE work_items SET scheduled_at=$1 WHERE run_id=$2 AND kind='invoke_agent' AND status='pending'", past, run.id.to_string ()); let claimed =
claim_next_invoke_agent_with_start (&f.pool).await.unwrap ().unwrap (); let (agent, generation) = (claimed.agent_execution_id.to_string (), workflow_outputs::
current_generation (&f.pool, run.id).await.unwrap ()); pg_test_support::execute !(&f.pool,
"UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('workflow_data_plane','forge_api_v1','workflow_output_generation',$2::bigint,'workflow_output_execution',$3::text))::text WHERE id=$1"
, &claimed.work_item_id, generation, &agent); let item = db::repos::work_items::find_by_id (&f.pool, &claimed.work_item_id).await.unwrap ().unwrap (); let
payload : Value = serde_json::from_str (&item.payload_json).unwrap (); let mut answer : std::collections::BTreeMap < String, String > = payload [ "task_outputs"].as_array
().unwrap ().iter ().map (| name | (name.as_str ().unwrap ().to_owned (), "{}".to_owned ())).collect (); for (name, body) in outputs { assert !(answer.insert (name.to_string
(), body.to_string ()).is_some (), "{name}"); } workflow_outputs::commit (&f.pool, &workflow_outputs::CommitOutputs { run_id : run.id, stage_execution_id : &claimed.stage_execution_id.to_string
(), agent_execution_id : Some (&agent), expected_generation : generation, idempotency_key : &agent, inputs : &[], outputs : &answer, } ).await.unwrap (); (payload,
claimed.agent_execution_id) } async fn pred (f : &Fixture, run : &Run, m : &
ManifestV1, name : &str, ) -> anyhow::Result < OutputResolution > { output_for_predicate (&f.pool, run, name).await } async fn res_in (f : &
Fixture, run : &Run, m : &ManifestV1, name : &str, ) -> anyhow::Result < Option < engine::run_carry_forward::inputs::ResolvedInput >> {
resolve_execution_input (&f.pool, run, &m.target.plan, name).await } async fn insert_stage_and_agent (pool : &sqlx::PgPool, run_id : domain::ids::RunId,
stage_id : &str, label : &str, s_status : &str, agent_id : &str, provider : &str, a_status : &str, ) -> (StageExecutionId, AgentExecutionId) { let (stage,
agent, now) = (StageExecutionId::new (), AgentExecutionId::new (), chrono::Utc::now ().to_rfc3339 (), ); pg_test_support::execute !(pool,
"INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at,completed_at) VALUES ($1,$2,$3,$4,$5,0,1,$6,$7)", stage.
to_string (), run_id.to_string (), stage_id, label, s_status, &now, &now); pg_test_support::execute !(pool,
"INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,completed_at,owner_kind,owner_id) VALUES ($1,$2,$3,$4,$5,$6,$7,'stage_execution',$8)"
, agent.to_string (), stage.to_string (), agent_id, provider, a_status, &now, &now, stage.to_string ()); (stage, agent) } #[tokio::test] async fn
installed_seed_and_human_findings_reach_review_and_planner_without_output_authority () { let (f, m, run) = activated ().await; let mut task = m.target.plan.
states ["state_4_proposal_reviewed"].tasks [0].clone (); task.inputs = vec !["proposal_current".into (), "audit_report".into ()]; let before = pg_test_support
::scalar !(i64; &f.pool, "SELECT COUNT(*) FROM artifacts"); let ctx = resolve_task_inputs (&f.pool, &run, &m.target.plan, &task).await.unwrap ().unwrap ();
assert_eq !(ctx.inputs ["proposal_current"].as_ref ().unwrap ().origin, InputOrigin::ExecutionSeed); assert !(ctx.inputs ["audit_report"].is_none () && ctx.
references.len () == 1); assert !(ctx.references [0].content.contains ("scope undecided") && ctx.references [0].name.starts_with ("carry_forward_reference/")
&& ctx.references [0].origin == InputOrigin::ReferenceOnly); for name in ["proposal_current", "audit_report", "approved_proposal"] { assert !(matches !(
output_for_predicate (&f.pool, &run, name).await.unwrap (), OutputResolution::Missing)); } let idea = db::repos::ideas::find_by_id (&f.pool,
run.idea_id).await.unwrap ().unwrap (); let prompt = build_task_prompt_for_runtime (&f.pool, &task, &m.target.plan, &run, Some (&idea), None,  ).
await.unwrap (); assert !(prompt.contains ("carry_forward_reference/") && prompt.contains (
"not approval, waiver, gate evidence, or a current provider output")); let mut prun = run.clone (); prun.current_state = Some (
"state_7_implementation_started".into ()); let planner = &m.target.plan.states ["state_7_implementation_started"].tasks [0]; let ctx = resolve_task_inputs (&f.pool, &prun, &m.target.plan, planner).await.unwrap ().unwrap ();
assert !(ctx.references.len () == 1 && ctx.references [0].content.contains ("scope undecided")); assert !(build_task_prompt_for_runtime (&f.pool, planner, &m.target.plan, &prun, Some (&idea), None).await.unwrap ().contains ("carry_forward_reference/"));
assert_eq !(before, pg_test_support::scalar !(i64; &f.pool, "SELECT COUNT(*) FROM artifacts")); } #[tokio::test] async fn accepted_successor_output_wins_over_the_installed_seed () { let (f, m, run) = activated ().await; let task = &m.target.plan.states [
"state_4_proposal_reviewed"].tasks [0]; assert_eq !(res_in (&f, &run, &m, "proposal_current").await.unwrap ().unwrap ().origin, InputOrigin::ExecutionSeed);
assert !(matches !(pred (&f, &run, &m, "proposal_current").await.unwrap (), OutputResolution::Missing)); let fresh =
"# Fresh ordinary refinement\nProduced after activation.\n"; let (_, agent) = writer_answers (&f, &run, &[("proposal_current", fresh)]).await; let ctx =
resolve_task_inputs (&f.pool, &run, &m.target.plan, task).await.unwrap ().unwrap (); for input in [ctx.inputs ["proposal_current"].clone ().unwrap (), res_in (&f,
&run, &m, "proposal_current").await.unwrap ().unwrap ()] { assert_eq !((input.origin, input.content.as_str ()), (InputOrigin::ProviderOutput, fresh)); let
accepted = workflow_outputs::read_artifact_uri (&f.pool, run.id, &input.display_path).await.unwrap (); assert_eq !(accepted.agent_execution_id, Some ( agent.to_string
())); } assert !(matches !(pred (&f, &run, &m, "proposal_current").await.unwrap (), OutputResolution::Output (_))); } #[tokio::test] async fn ordinary_frozen_provider_fallback_output_is_a_successor_input () { let (f, m, run) = activated ().await; let st =
"state_5_proposal_refined"; let task = &m.target.plan.states [st].tasks [0]; let (_, failed) = insert_stage_and_agent (&f.pool, run.id,
"state_2_proposal_created", "Prior proposal", "failed", &task.agent.agent_id, &task.agent.provider, "failed", ).await; let mut facts =
AgentExecutionRuntimeFacts::defaults_for (failed, chrono::Utc::now ()); facts.failure_kind = Some (AgentFailureKind::MissingRequiredOutputs); facts.
output_settlement = AgentOutputSettlement::MissingRequiredOutputs; db::repos::agent_execution_runtime_facts::upsert (&f.pool, &facts).await.unwrap (); let body
= "# Proposal written by the authorized fallback\n"; let (payload, _) = writer_answers (&f, &run, &[("proposal_current", body)]).await; assert_ne !( payload ["provider"].as_str
().unwrap (), task.agent.provider); assert_eq !(payload ["provider_health_fallback"] ["failed_agent_execution_id"], failed. to_string ()); let res = res_in (&f,
&run, &m, "proposal_current").await.unwrap ().unwrap (); assert_eq !((res.origin, res.content.as_str ()), (InputOrigin:: ProviderOutput, body)); } #[tokio::test] async fn
installed_input_tamper_and_reference_alias_cannot_become_normal_input () { let (f, m, run) = activated ().await; let task = &m.target.plan.states [
"state_4_proposal_reviewed"].tasks [0]; let reference = p039_fixture::input_by_role (&m, EntryRole::ReferenceOnly); sqlx::query (
"UPDATE run_continuation_inputs SET target_relative_path='proposals/current/proposal.md' WHERE input_id=$1").bind (reference.input_id.to_string ()).execute (&
f.pool).await.err ().expect ("unique operation path"); pg_test_support::execute !(&f.pool,
"UPDATE run_continuation_inputs SET source_schema='unknown' WHERE input_id=$1", reference.input_id.to_string ()); assert !(resolve_task_inputs (&f.pool, &run,
&m.target.plan, task).await.is_err ()); } #[tokio::test] async fn uninstalled_seed_and_foreign_metadata_root_fail_closed () { let (f, m, run) = activated ().await; let seed = p039_fixture::
input_by_role (&m, EntryRole::ExecutionSeed); let sel = res_in (&f, &run, &m, "proposal_current").await.unwrap ().unwrap (); assert_eq !((sel.origin, sel.
content.as_bytes ()), (InputOrigin::ExecutionSeed, f.seed.as_slice ())); assert !(res_in (&f, &run, &m, "audit_report").await.unwrap ().is_none ()); let mut
wrong_root = run.clone (); wrong_root.chainworks_meta_root = Some (f.metadata.to_string_lossy ().into_owned ()); assert !(res_in (&f, &wrong_root, &m,
"proposal_current").await.is_err ()); pg_test_support::execute !(&f.pool,
"UPDATE run_continuation_inputs SET installed=0,successor_run_id=NULL WHERE input_id=$1", seed.input_id.to_string ()); assert !(res_in (&f, &run, &m,
"proposal_current").await.is_err ()); } #[tokio::test] async fn requested_valid_new_output_need_not_be_an_installed_logical_name () { let (f, m, run) = activated ().await; let name =
"proposal_revision_summary"; assert !(!m.inputs.iter ().any (| i | i.target_logical_name == name)); writer_answers (&f, &run, &[(name,
"Validated in the successor.")]).await; let mut task = m.target.plan.states ["state_7_implementation_started"].tasks [0].clone (); task.inputs = vec ![name.
into (), "approved_proposal".into ()]; let ctx = resolve_task_inputs (&f.pool, &run, &m.target.plan, &task).await.unwrap ().unwrap (); let input = ctx.inputs [name].as_ref
().unwrap (); assert_eq !((input.origin, input.content.as_str ()), (InputOrigin::ProviderOutput, "Validated in the successor.")); assert !(ctx. inputs ["approved_proposal"].is_none
()); } #[tokio::test] async fn mandatory_reference_is_hash_bound_and_never_silently_omitted () { for change in [
"UPDATE run_continuation_inputs SET content_sha256=repeat('0',64) WHERE input_id=$1",
"UPDATE run_continuation_inputs SET installed=0,successor_run_id=NULL WHERE input_id=$1", ] { let (f, m, run) = activated ().await; let task = &m.target.plan.
states ["state_4_proposal_reviewed"].tasks [0]; let reference = p039_fixture::input_by_role (&m, EntryRole::ReferenceOnly); resolve_task_inputs (&f.pool, & run,
&m.target.plan, task).await.unwrap (); sqlx::query (change).bind (reference.input_id.to_string ()).execute (&f.pool).await.unwrap (); assert !(
resolve_task_inputs (&f.pool, &run, &m.target.plan, task).await.is_err (), "{change}"); } }
