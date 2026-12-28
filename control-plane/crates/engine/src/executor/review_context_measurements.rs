use acp::prompt_observation::{PromptObserver, SendEvidence};
use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Instant,
};

use acp::ExecutionResult;
use anyhow::Result;
use db::repos::review_context::measurements::{CallResult, DeliverySample, ProviderCall};
use sqlx::PgPool;

pub(super) fn invocation_pass_id(
    payload: &serde_json::Value,
    task: &str,
    stage: Option<String>,
) -> Option<String> {
    if task == "aggregate_proposal_reviews" {
        return stage;
    }
    payload
        .pointer("/p113_review_context/review_pass_id")
        .or_else(|| payload.pointer("/reviewer_assignment_ref/review_pass_id"))
        .or_else(|| payload.pointer("/p113_reviewer_assignment/review_pass_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| task.starts_with("dynamic_review_").then_some(stage).flatten())
}

impl super::BackgroundExecutor {
    pub(super) async fn execute_measured_continuation(
        &self,
        continuation: &domain::continuation::ContinuationRecord,
        inputs: &super::ContinuationInputs,
        request: acp::ExecutionRequest,
    ) -> Result<ExecutionResult> {
        // A pre-ledger v1 execution retains its exact claimed invocation. Otherwise
        // use the primary call's original pass/generation even after a later retry.
        let original: Option<(Option<i64>, Option<String>)> = sqlx::query_as(
            "SELECT c.input_generation,c.review_pass_id FROM runs r
             LEFT JOIN review_provider_calls c ON c.run_id=r.id AND c.agent_execution_id=$1 AND c.call_key='primary'
             WHERE r.id=$2 AND (c.agent_execution_id IS NOT NULL OR forge.field(r.workflow_snapshot_json,'$.workflow.review_context_contract_version')='v1')",
        )
        .bind(&continuation.agent_execution_id)
        .bind(request.run_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some((generation, pass)) = original else {
            return self.acp.execute(request).await;
        };
        let call = ProviderCall {
            run_id: request.run_id,
            agent_execution_id: continuation.agent_execution_id.parse()?,
            input_generation: generation.or(inputs.input_generation),
            review_pass_id: pass.or_else(|| inputs.review_pass_id.clone()),
        };
        let key = format!("p086:{}", continuation.id);
        measured_call(
            &self.pool,
            Some(&call),
            &key,
            None,
            self.acp.execute(request),
        )
        .await?
    }
}

/// Return persistence errors separately from provider errors. A failed
/// validation, later repair, or restored submission cannot erase the original
/// observations or manufacture a billed model turn.
pub(super) async fn measured_call(
    pool: &PgPool,
    call: Option<&ProviderCall>,
    key: &str,
    package: Option<&DeliveryAttempt>,
    send: impl Future<Output = Result<ExecutionResult>>,
) -> Result<Result<ExecutionResult>> {
    let Some(call) = call else {
        return Ok(send.await);
    };
    call.begin(pool, key).await?;
    let meter = Arc::new(CallMeter {
        pool: pool.clone(),
        call: call.clone(),
        key: key.to_owned(),
        package: package.cloned(),
        observed: Mutex::new(Observation::default()),
    });
    let result = acp::prompt_observation::with_observer(meter.clone(), send).await;
    let observed = meter.observed.lock().unwrap().clone();
    let status = match (observed.confirmed, observed.attempted) {
        (Some(_), _) => "sent",
        (None, Some(_)) => "unknown",
        (None, None) => "not_sent",
    };
    let reported = result.as_ref().ok().and_then(|r| r.usage.as_ref());
    let partial = observed.usage.as_ref();
    let duration_us = observed
        .confirmed
        .map(|(at, _)| {
            i64::try_from(
                observed
                    .finished
                    .unwrap_or_else(Instant::now)
                    .saturating_duration_since(at.instant)
                    .as_micros(),
            )
        })
        .transpose()?;
    // The attempt returns to the queue with the same key. Its delivery sample
    // and its ledger row belong to the dispatch that eventually happens.
    let undecided = status == "not_sent"
        && result.as_ref().is_err_and(|error| {
            error.is::<crate::review_source_check::SourceCheckUnavailable>()
        });
    let sample = package.filter(|_| !undecided).and_then(|package| match observed.confirmed {
        Some((at, _)) if !observed.release_persisted => {
            Some(package.sample(key, at.wall_us, "released"))
        }
        None => Some(package.sample(
            key,
            chrono::Utc::now().timestamp_micros(),
            if status == "not_sent" {
                "preflight_hold"
            } else {
                "send_unknown"
            },
        )),
        _ => None,
    });
    let finish = call
        .finish(
            pool,
            key,
            CallResult {
                duration_us,
                send_state: status,
                sent_at_us: observed.confirmed.map(|(at, _)| at.wall_us),
                send_evidence: observed.confirmed.map(|(_, proof)| proof),
                provider_status: if observed.usage_checkpoint_failed {
                    "usage_checkpoint_failed".to_owned()
                } else if undecided {
                    db::repos::review_context::measurements::SOURCE_CHECK_UNAVAILABLE.to_owned()
                } else {
                    result
                        .as_ref()
                        .map(|r| r.status.to_string())
                        .unwrap_or_else(|_| "dispatch_error".into())
                },
                input_tokens: reported
                    .and_then(|u| u.input_tokens)
                    .or_else(|| partial.and_then(|u| u.input_tokens)),
                output_tokens: reported
                    .and_then(|u| u.output_tokens)
                    .or_else(|| partial.and_then(|u| u.output_tokens)),
                cached_input_tokens: reported
                    .and_then(|u| u.cached_input_tokens)
                    .or_else(|| partial.and_then(|u| u.cached_input_tokens)),
            },
            sample,
        )
        .await;
    if observed.usage_checkpoint_failed {
        let error = finish
            .err()
            .or_else(|| result.err())
            .unwrap_or_else(|| anyhow::anyhow!("provider usage checkpoint rejected"));
        return Err(error.context(UsageCheckpointFailure));
    }
    finish?;
    Ok(result)
}

#[derive(Clone, Copy)]
struct Timestamp {
    instant: Instant,
    wall_us: i64,
}
impl Timestamp {
    fn now() -> Self {
        Self {
            instant: Instant::now(),
            wall_us: chrono::Utc::now().timestamp_micros(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("review_usage_checkpoint_failed")]
pub(super) struct UsageCheckpointFailure;

#[derive(Default, Clone)]
struct Observation {
    attempted: Option<Timestamp>,
    confirmed: Option<(Timestamp, &'static str)>,
    finished: Option<Instant>,
    usage: Option<acp::UsageSnapshot>,
    release_persisted: bool,
    usage_checkpoint_failed: bool,
}

struct CallMeter {
    pool: PgPool,
    call: ProviderCall,
    key: String,
    package: Option<DeliveryAttempt>,
    observed: Mutex<Observation>,
}

#[async_trait::async_trait]
impl PromptObserver for CallMeter {
    fn sending(&self) {
        self.observed.lock().unwrap().attempted = Some(Timestamp::now());
    }
    async fn received_usage(&self, cumulative: &acp::UsageSnapshot) -> Result<()> {
        let dimensions =
            |u: &acp::UsageSnapshot| (u.input_tokens, u.output_tokens, u.cached_input_tokens);
        let counts = dimensions(cumulative);
        {
            let mut observed = self.observed.lock().unwrap();
            let previous = observed.usage.as_ref().map(dimensions);
            observed.usage = Some(cumulative.clone());
            if counts == (None, None, None) || previous == Some(counts) {
                return Ok(());
            }
        }
        if let Err(error) = self
            .call
            .checkpoint_usage(&self.pool, &self.key, counts.0, counts.1, counts.2)
            .await
        {
            self.observed.lock().unwrap().usage_checkpoint_failed = true;
            return Err(error.context(UsageCheckpointFailure));
        }
        Ok(())
    }
    fn finished(&self) {
        self.observed.lock().unwrap().finished = Some(Instant::now());
    }

    async fn sent(&self, evidence: SendEvidence) {
        let (at, proof) = {
            let mut observed = self.observed.lock().unwrap();
            if observed.confirmed.is_some() {
                return;
            }
            let event = match evidence {
                SendEvidence::Flushed => (Timestamp::now(), "prompt_flushed"),
                SendEvidence::AdapterResult => (
                    observed.attempted.unwrap_or_else(Timestamp::now),
                    "adapter_result",
                ),
            };
            observed.confirmed = Some(event);
            event
        };
        // The prompt is already on the wire. Keep reading usage even if the
        // live observation fails; finish persists the original timestamps.
        let sample = self
            .package
            .as_ref()
            .map(|p| p.sample(&self.key, at.wall_us, "released"));
        let saved = self
            .call
            .confirm_send(&self.pool, &self.key, at.wall_us, proof, sample)
            .await;
        match saved {
            Ok(()) => self.observed.lock().unwrap().release_persisted = true,
            Err(error) => {
                tracing::warn!(%error, "retrying ACP send observation at result settlement")
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct DeliveryAttempt {
    run: domain::ids::RunId,
    stage: String,
    execution: domain::ids::AgentExecutionId,
    started_at_us: Option<i64>,
}

impl DeliveryAttempt {
    pub(super) fn from_payload(
        run: domain::ids::RunId,
        execution: domain::ids::AgentExecutionId,
        payload: &serde_json::Value,
    ) -> Option<Self> {
        let stage = payload
            .pointer("/p113_review_context/stage_execution_id")?
            .as_str()?
            .to_owned();
        Some(Self {
            run,
            stage,
            execution,
            started_at_us: payload["p113_package_started_at_us"].as_i64(),
        })
    }
    pub(super) async fn observe(&self, pool: &PgPool, key: &str, outcome: &str) -> Result<()> {
        self.record(pool, key, chrono::Utc::now().timestamp_micros(), outcome)
            .await
    }
    pub(super) fn new_repair(&self) -> Self {
        Self {
            started_at_us: Some(chrono::Utc::now().timestamp_micros()),
            ..self.clone()
        }
    }
    fn sample<'a>(&'a self, key: &str, end: i64, outcome: &'a str) -> DeliverySample<'a> {
        DeliverySample {
            stage: &self.stage,
            key: format!("{}:{key}", self.execution),
            started_at_us: self.started_at_us,
            finished_at_us: end,
            outcome,
        }
    }
    async fn record(
        &self,
        pool: &PgPool,
        key: &str,
        finished_at_us: i64,
        outcome: &str,
    ) -> Result<()> {
        db::repos::review_context::measurements::observe_delivery(
            pool,
            self.run,
            &self.stage,
            &format!("{}:{key}", self.execution),
            self.started_at_us,
            finished_at_us,
            outcome,
        )
        .await
    }
}

pub(super) async fn verify_inputs(
    pool: &PgPool,
    run: domain::ids::RunId,
    handoff: &crate::review_context_handoff::WriterHandoff,
    attempt: Option<&DeliveryAttempt>,
) -> Result<Vec<acp::input_context::WorkflowInput>> {
    let inputs = crate::review_context_handoff::verified_inputs(pool, run, handoff).await;
    if inputs.is_err() {
        if let Some(attempt) = attempt {
            attempt
                .observe(pool, "primary", "verification_hold")
                .await?;
        }
    }
    inputs
}

pub(super) async fn admit_repair(
    pool: &PgPool,
    request: &acp::ExecutionRequest,
    payload: &serde_json::Value,
    package: Option<&DeliveryAttempt>,
    key: &str,
) -> Result<()> {
    let result =
        crate::review_context_settlement::admit_provider_context(pool, request, payload).await;
    if result.is_err() {
        if let Some(package) = package {
            package.observe(pool, key, "release_hold").await?;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::repos::review_source_access::{self, PolicyRule, Recipient};
    use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
    use serde_json::{json, Value};

    async fn fixture() -> Result<(PgPool, RunId, StageExecutionId, AgentExecutionId)> {
        fixture_on(crate::pg_fixture::registered("").await?).await
    }

    async fn fixture_on(
        pool: PgPool,
    ) -> Result<(PgPool, RunId, StageExecutionId, AgentExecutionId)> {
        let (idea, run, stage, exec) = (
            IdeaId::new(),
            RunId::new(),
            StageExecutionId::new(),
            AgentExecutionId::new(),
        );
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'review','review','now')",
        )
        .bind(idea.to_string())
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','test','test','now')")
            .bind(run.to_string()).bind(idea.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'refine','refine','running','2026-12-09T00:00:00Z')")
            .bind(stage.to_string()).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'writer','fixture','running','now')")
            .bind(exec.to_string()).bind(stage.to_string()).execute(&pool).await?;
        Ok((pool, run, stage, exec))
    }

    #[tokio::test]
    async fn review_context_repair_denial_records_complete_delivery_hold() -> Result<()> {
        let (pool, run, stage, exec) = fixture().await?;
        let request: acp::ExecutionRequest = serde_json::from_value(json!({
            "run_id":run,"stage_id":"refine","stage_execution_id":stage,"agent_id":"writer","agent_execution_id":exec,
            "provider":"fixture","workspace_root":"test","prompt":"repair"
        }))?;
        let recipient = Recipient::Agent {
            run_id: run,
            stage_execution_id: stage.to_string(),
            role_id: "writer".into(),
            agent_execution_id: exec.to_string(),
        };
        review_source_access::configure(
            &pool,
            run,
            0,
            &[PolicyRule {
                recipient,
                source_name: "denied".into(),
                allowed: false,
            }],
        )
        .await?;
        let started_at_us = chrono::Utc::now().timestamp_micros() - 500_000;
        let package = DeliveryAttempt {
            run,
            stage: stage.to_string(),
            execution: exec,
            started_at_us: Some(started_at_us),
        };
        for _ in 0..2 {
            let denied = admit_repair(
                &pool,
                &request,
                &Value::Null,
                Some(&package),
                "same-session",
            )
            .await
            .unwrap_err();
            assert!(denied.is::<review_source_access::AccessError>());
        }
        let snapshot = db::repos::review_context::readback_json(&pool, run).await?;
        let distribution = &snapshot["delivery_distribution"];
        assert_eq!(distribution["released"]["count"], 0);
        assert_eq!(distribution["held"]["count"], 1);
        assert_eq!(distribution["samples"][0]["outcome"], "release_hold");
        assert!(distribution["held"]["p95_us"].as_i64().unwrap() >= 500_000);
        assert_eq!(snapshot["provider_usage"]["call_count"], 0);
        Ok(())
    }

    #[tokio::test]
    async fn review_context_undecided_access_check_reopens_only_its_own_call() -> Result<()> {
        let (pool, run, stage, exec) = fixture().await?;
        let call = ProviderCall {
            run_id: run,
            agent_execution_id: exec,
            input_generation: Some(12),
            review_pass_id: Some("pass1".into()),
        };
        let package = DeliveryAttempt {
            run,
            stage: stage.to_string(),
            execution: exec,
            started_at_us: Some(chrono::Utc::now().timestamp_micros()),
        };
        let send = |error: anyhow::Error| {
            let (pool, call, package) = (&pool, &call, &package);
            async move {
                measured_call(pool, Some(call), "primary", Some(package), async { Err(error) }).await
            }
        };
        for _ in 0..2 {
            let withheld = send(crate::review_source_check::SourceCheckUnavailable::error()).await?;
            assert_eq!(withheld.unwrap_err().to_string(), "input_context_review_source_check_unavailable");
        }
        let v = db::repos::review_context::readback_json(&pool, run).await?;
        assert_eq!(v["provider_usage"]["dispatch_attempt_count"], 1);
        assert_eq!(v["provider_usage"]["not_sent_count"], 1);
        assert_eq!(v["provider_usage"]["call_count"], 0);
        assert_eq!(v["delivery_distribution"]["held"]["count"], 0);
        // Any other failure keeps the call closed until it is reconciled.
        assert!(send(anyhow::anyhow!("adapter launch failed")).await?.is_err());
        let error = send(anyhow::anyhow!("must not run")).await.unwrap_err();
        assert!(error.to_string().contains("already dispatched"), "{error:#}");
        Ok(())
    }

    #[cfg(unix)]
    async fn measured_transport(send_prompt: bool) -> Result<Value> {
        use acp::adapters::claude::ClaudeAgentAdapter;
        use std::{os::unix::fs::PermissionsExt, sync::Arc};
        let (pool, run, stage, exec) = fixture().await?;
        let temp = tempfile::tempdir()?;
        let script = temp.path().join("usage_then_eof");
        if send_prompt {
            std::fs::write(
                &script,
                r#"#!/usr/bin/env python3
import sys, json
for line in sys.stdin:
    msg=json.loads(line)
    method=msg.get("method")
    if method=="session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"usage-eof","update":{"sessionUpdate":"tool_call_update","rawOutput":{"token_count":90000,"output_tokens":88000}}}}),flush=True)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"kind":"usage","usage":{"input_tokens":37,"cached_input_tokens":9}}}}), flush=True)
        sys.exit(0)
    if "id" in msg:
        result={"protocolVersion":1} if method=="initialize" else {"sessionId":"usage-eof"}
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":result}),flush=True)
"#,
            )?;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))?;
        }
        let manager = acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
            ClaudeAgentAdapter::new_with_binary(script.to_string_lossy()),
        )]);
        let request: acp::ExecutionRequest = serde_json::from_value(
            json!({"run_id":run,"stage_id":"refine",
            "stage_execution_id":stage,"agent_id":"writer","agent_execution_id":exec,"provider":"claude",
            "workspace_root":temp.path(),"prompt":"Measure one turn"}),
        )?;
        let call = ProviderCall {
            run_id: run,
            agent_execution_id: exec,
            input_generation: Some(12),
            review_pass_id: Some("pass1".into()),
        };
        let package = DeliveryAttempt {
            run,
            stage: stage.to_string(),
            execution: exec,
            started_at_us: Some(chrono::Utc::now().timestamp_micros()),
        };
        let error = measured_call(
            &pool,
            Some(&call),
            "primary",
            Some(&package),
            manager.execute(request),
        )
        .await?
        .unwrap_err();
        if send_prompt {
            assert!(
                format!("{error:#}").contains("stdout closed"),
                "expected EOF after prompt: {error:#}"
            );
        }
        db::repos::review_context::readback_json(&pool, run).await
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn review_context_transport_launch_failure_does_not_count_a_turn_or_release() -> Result<()>
    {
        let v = measured_transport(false).await?;
        assert_eq!(v["provider_usage"]["call_count"], 0);
        assert_eq!(v["provider_usage"]["timed_calls"], 0);
        assert_eq!(v["delivery_distribution"]["released"]["count"], 0);
        assert_eq!(v["provider_usage"]["calls"][0]["send_state"], "not_sent");
        Ok(())
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn review_context_transport_retains_partial_usage_on_eof_after_prompt() -> Result<()> {
        let v = measured_transport(true).await?;
        let usage = &v["provider_usage"];
        assert_eq!(usage["input_tokens"], 37);
        assert_eq!(usage["cached_input_tokens"], 9);
        assert_eq!(usage["calls"][0]["output_tokens"], Value::Null);
        assert_eq!(usage["output_reported_calls"], 0);
        assert_eq!(usage["output_tokens"], Value::Null);
        assert_eq!(usage["call_count"], 1);
        assert_eq!(usage["timed_calls"], 1);
        assert_eq!(usage["calls"][0]["send_state"], "sent");
        assert_eq!(v["delivery_distribution"]["released"]["count"], 1);
        Ok(())
    }
    #[tokio::test]
    async fn review_context_transport_opaque_adapter_without_send_evidence_remains_unknown(
    ) -> Result<()> {
        struct NoReceipt;
        #[async_trait::async_trait]
        impl acp::adapters::AcpAdapter for NoReceipt {
            fn provider_name(&self) -> &str {
                "fixture"
            }
            async fn execute(&self, req: acp::ExecutionRequest) -> Result<ExecutionResult> {
                Ok(ExecutionResult::from_durable_submission(
                    req.agent_execution_id.unwrap(),
                ))
            }
        }
        let (pool, run, stage, exec) = fixture().await?;
        let temp = tempfile::tempdir()?;
        let manager = acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(NoReceipt)]);
        let request: acp::ExecutionRequest = serde_json::from_value(
            json!({"run_id":run,"stage_id":"refine",
            "stage_execution_id":stage,"agent_id":"writer","agent_execution_id":exec,"provider":"fixture",
            "workspace_root":temp.path(),"prompt":"An opaque adapter response"}),
        )?;
        let call = ProviderCall {
            run_id: run,
            agent_execution_id: exec,
            input_generation: Some(12),
            review_pass_id: Some("pass1".into()),
        };
        measured_call(&pool, Some(&call), "opaque", None, manager.execute(request)).await??;
        let usage = &db::repos::review_context::readback_json(&pool, run).await?["provider_usage"];
        assert_eq!(usage["unknown_send_count"], 1);
        assert_eq!(usage["call_count"], 0);
        assert_eq!(usage["timed_calls"], 0);
        Ok(())
    }

    #[cfg(unix)]
    mod crash {
        include!("review_context_usage_crash_tests.rs");
    }
}
