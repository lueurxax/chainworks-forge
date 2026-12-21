//! A frozen sandbox delivery can opt the file control into receiver-backed
//! publishing. An existing file snapshot with no declaration retains its adapter.
use super::ConnectPublishService;
use crate::side_effects::{DurableEffectCoordinator, ExecutorLease};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use domain::{run::DeliveryConfiguration, side_effect::EffectKind};
use serde::Deserialize;
use sqlx::PgPool;
use std::{future::Future, time::Duration};

#[derive(Clone, Copy, Default)]
pub(crate) struct ReleaseOptions {
    pub verified_sandbox: bool,
    build_budget: Option<i64>,
}

impl ReleaseOptions {
    pub fn from_frozen(raw: &str, config: &DeliveryConfiguration) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Sandbox {
            protocol: String,
            build_timeout_seconds: Option<i64>,
        }
        let mut raw = serde_json::from_str::<serde_json::Value>(raw)?;
        let Some(declaration) = raw.get_mut("sandbox_delivery") else {
            return Ok(Self::default());
        };
        let sandbox: Sandbox = serde_json::from_value(declaration.take())
            .context("invalid frozen sandbox_delivery configuration")?;
        ensure!(
            sandbox.protocol == "verified_v1",
            "unknown sandbox_delivery protocol"
        );
        ConnectPublishService::validate_verified_target(config)?;
        if let Some(seconds) = sandbox.build_timeout_seconds {
            ensure!(
                (1..=EffectKind::BuildArchive.deadline_seconds()).contains(&seconds),
                "sandbox_delivery build_timeout_seconds outside the native build budget"
            );
        }
        Ok(Self {
            verified_sandbox: true,
            build_budget: sandbox.build_timeout_seconds,
        })
    }

    pub fn deadline(self, kind: &EffectKind) -> DateTime<Utc> {
        let seconds = if *kind == EffectKind::BuildArchive {
            self.build_budget.unwrap_or_else(|| kind.deadline_seconds())
        } else {
            kind.deadline_seconds()
        };
        Utc::now() + chrono::Duration::seconds(seconds)
    }
}

/// Lease renewal and the job share a single absolute deadline. Neither a
/// renewal nor a slow cancellation read starts a new timeout window.
pub(crate) async fn run<T>(
    pool: &PgPool,
    coordinator: &DurableEffectCoordinator,
    lease: &mut ExecutorLease,
    kind: &EffectKind,
    deadline: DateTime<Utc>,
    operation: impl Future<Output = Result<T>>,
) -> Result<T> {
    let remaining = (deadline - Utc::now())
        .to_std()
        .context("native release deadline expired")?;
    let effect = lease.effect_id.clone();
    let owner = lease.owner_instance_id.clone();
    let cancellation = async {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM side_effects e
                 JOIN runs r ON r.id=e.run_id
                 JOIN agent_executions a ON a.id=e.agent_execution_id
                 WHERE e.id=$1 AND e.owner_instance_id=$2 AND e.status='executing'
                   AND a.status='running' AND r.status NOT IN ('cancelling','cancelled','failed','completed'))",
            )
            .bind(effect.as_ref())
            .bind(&owner)
            .fetch_one(pool)
            .await?;
            if !active {
                bail!("native release cancelled or ownership lost");
            }
        }
    };
    tokio::select! {
        biased;
        _ = tokio::time::sleep(remaining) => bail!("native release deadline expired"),
        result = cancellation => result,
        result = coordinator.run_with_lease_renewal(lease, kind, operation) => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn p117_verified_sandbox_requires_explicit_frozen_configuration() {
        let mut config = DeliveryConfiguration {
            repo_identifier: "local".into(),
            repo_root: "/repo".into(),
            base_branch: "main".into(),
            worktree_base_path: "/worktrees".into(),
            target_branch: "release/test".into(),
            release_mode: Some("sandbox".into()),
            release_target_id: Some("http://127.0.0.1:8123/upload".into()),
        };
        let legacy = serde_json::to_string(&config).unwrap();
        assert!(
            !ReleaseOptions::from_frozen(&legacy, &config)
                .unwrap()
                .verified_sandbox
        );

        for invalid in [
            json!(null),
            json!({}),
            json!({"protocol":"local"}),
            json!({"protocol":"verified_v1","other":true}),
            json!({"protocol":"verified_v1","build_timeout_seconds":0}),
            json!({"protocol":"verified_v1","build_timeout_seconds":7201}),
        ] {
            let raw = json!({"sandbox_delivery":invalid});
            assert!(ReleaseOptions::from_frozen(&raw.to_string(), &config).is_err());
        }
        let opt_in = json!({"sandbox_delivery":{"protocol":"verified_v1"}}).to_string();
        assert!(
            ReleaseOptions::from_frozen(&opt_in, &config)
                .unwrap()
                .verified_sandbox
        );
        config.release_mode = Some("staging".into());
        assert!(ReleaseOptions::from_frozen(&opt_in, &config).is_err());
        config.release_mode = Some("sandbox".into());
        config.release_target_id = Some("http://example.invalid:8123/upload".into());
        assert!(ReleaseOptions::from_frozen(&opt_in, &config).is_err());
    }
}
