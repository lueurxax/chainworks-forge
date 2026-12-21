//! Guarded operator evidence from the same owner as the execution.
use super::Reader;
use crate::session_store::operator_owner;
use anyhow::{ensure, Context, Result};
use domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID;
use serde::de::DeserializeOwned;
use sqlx::{postgres::PgRow, Row, PgPool};

/// Keep conversion of ids, timestamps, contract enums and nested JSON in the
/// existing typed readers. Missing fields are errors on both storage shapes.
pub(crate) enum Record<'a> {
    Local(&'a PgRow),
    Facts(&'a serde_json::Value),
}

impl Record<'_> {
    pub(crate) fn field<T>(&self, name: &str) -> Result<T>
    where
        T: DeserializeOwned + sqlx::Type<sqlx::Postgres> + for<'r> sqlx::Decode<'r, sqlx::Postgres>,
    {
        match self {
            Self::Local(row) => Ok(row.try_get(name)?),
            Self::Facts(value) => {
                let field = value
                    .get(name)
                    .with_context(|| format!("missing control field {name}"))?;
                Ok(serde::Deserialize::deserialize(field)?)
            }
        }
    }
}

#[derive(sqlx::FromRow)]
pub struct Metadata {
    pub assessment: bool,
    pub rollout: bool,
    pub receipts: bool,
    pub effects: bool,
}

impl Reader {
    pub(crate) async fn operator(pool: &PgPool) -> Result<Option<Self>> {
        let Some(store) = operator_owner(pool).await? else {
            return Ok(None);
        };
        Ok(Some(Self::begin(&store).await?))
    }

    pub(crate) async fn run_metadata(
        mut self,
        ids: &[&str],
        operator: bool,
    ) -> Result<Vec<Metadata>> {
        let rows = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM public.publication_guards
                       WHERE store_id=$1 AND relation='control_artifact_contract_summaries'
                         AND facts->>'run_id'=r.id AND facts->>'contract_id'=$3
                         AND facts->>'is_active'='1') AS assessment,
                    $4 AND EXISTS(SELECT 1 FROM public.publication_guards
                       WHERE store_id=$1 AND facts->>'run_id'=r.id AND
                        (relation='control_p114_run_admissions' OR
                        (relation='control_rollout_contract_checks' AND facts->>'lifecycle_state'='terminal'))) AS rollout,
                    $4 AND EXISTS(SELECT 1 FROM public.publication_guards
                       WHERE store_id=$1 AND relation='control_code_writer_completion_receipt_links'
                         AND facts->>'run_id'=r.id) AS receipts,
                    $4 AND EXISTS(SELECT 1 FROM public.publication_guards
                       WHERE store_id=$1 AND relation='control_side_effects'
                         AND facts->>'run_id'=r.id) AS effects
             FROM unnest($2::text[]) WITH ORDINALITY AS r(id,ord) ORDER BY r.ord",
        )
        .bind(&self.id)
        .bind(ids)
        .bind(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID)
        .bind(operator)
        .fetch_all(&mut *self.tx)
        .await?;
        ensure!(rows.len() == ids.len(), "operator_metadata_count");
        Ok(rows)
    }

    pub(crate) async fn migrations(mut self) -> Result<Vec<(i64, String, i64, String)>> {
        Ok(sqlx::query_as(include_str!("migration_checks.sql"))
            .bind(&self.id)
            .fetch_all(&mut *self.tx)
            .await?)
    }

    pub(crate) async fn shutdown_rank(mut self, run: &str) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT (r.facts->>'queue_rank')::bigint
             FROM public.publication_guards r JOIN public.provider_sessions p
               ON p.store_id=r.store_id AND p.provider_session_id=r.facts->>'provider_session_id'
             WHERE r.store_id=$1 AND r.relation='control_shutdown_interrupted_receipts'
               AND p.run_id=$2 AND r.facts->>'interrupted_state'='queued_no_signal'
               AND r.facts->>'recovered_at' IS NULL AND r.facts->>'queue_rank' IS NOT NULL
             ORDER BY (r.facts->>'shutdown_epoch')::bigint DESC,
                      (r.facts->>'receipt_generation')::bigint DESC
             LIMIT 1",
        )
        .bind(&self.id)
        .bind(run)
        .fetch_optional(&mut *self.tx)
        .await?)
    }

    pub(crate) async fn overflows(
        mut self,
        run: &str,
    ) -> Result<Vec<crate::repos::cancel_late_output_overflow::CancelLateOutputOverflowRow>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT (facts || jsonb_build_object('projection_mutation_blocked',
                         (facts->>'projection_mutation_blocked')::bigint<>0))::text
             FROM public.publication_guards WHERE store_id=$1
               AND relation='control_cancel_late_output_overflow' AND facts->>'run_id'=$2
             ORDER BY (facts->>'latched_at') COLLATE \"C\"",
        )
        .bind(&self.id)
        .bind(run)
        .fetch_all(&mut *self.tx)
        .await?;
        rows.iter()
            .map(|row| Ok(serde_json::from_str(row)?))
            .collect()
    }

    pub(crate) async fn completion_receipts(
        mut self,
        run: &str,
        canonical: bool,
    ) -> Result<Vec<domain::code_writer_completion::CodeWriterCompletionReceiptReadback>> {
        let rows: Vec<String> = sqlx::query_scalar(include_str!("completion_receipts.sql"))
            .bind(&self.id)
            .bind(run)
            .bind(canonical)
            .fetch_all(&mut *self.tx)
            .await?;
        rows.iter()
            .map(|row| Ok(serde_json::from_str(row)?))
            .collect()
    }

    pub(crate) async fn terminal(mut self, run: &str) -> Result<Option<serde_json::Value>> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT facts::text FROM public.publication_guards WHERE store_id=$1
               AND relation='control_rollout_contract_checks' AND facts->>'run_id'=$2
               AND facts->>'lifecycle_state'='terminal'
             ORDER BY (facts->>'updated_at') COLLATE \"C\" DESC, identity COLLATE \"C\"
             LIMIT 1",
        )
        .bind(&self.id)
        .bind(run)
        .fetch_optional(&mut *self.tx)
        .await?;
        Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub(crate) async fn assessment(mut self, run: &str) -> Result<Option<serde_json::Value>> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT (SELECT facts::text FROM public.publication_guards WHERE store_id=$1
               AND relation='control_artifact_contract_summaries' AND facts->>'run_id'=$2
               AND facts->>'contract_id'=$3 AND facts->>'is_active'='1')",
        )
        .bind(&self.id)
        .bind(run)
        .bind(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID)
        .fetch_one(&mut *self.tx)
        .await?;
        Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub(crate) async fn unresolved(mut self, run: &str) -> Result<Vec<serde_json::Value>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT facts::text FROM public.publication_guards WHERE store_id=$1
               AND relation='control_side_effects' AND facts->>'run_id'=$2
               AND facts->>'status' IN ('prepared','executing','externally_observed',
                 'needs_reconciliation','conflict','unrecoverable')
             ORDER BY (facts->>'created_at') COLLATE \"C\", identity COLLATE \"C\"",
        )
        .bind(&self.id)
        .bind(run)
        .fetch_all(&mut *self.tx)
        .await?;
        rows.iter()
            .map(|row| Ok(serde_json::from_str(row)?))
            .collect()
    }
}
