//! Persist the operator decision and the compact grant used at page release
//! with a single execution-frontier CAS. Never manufacture an attestation from
//! a success flag or treat a missing decision as disabled admission.
use super::{session_store, Admission, StorageError, CHECKED};
use crate::repos::review_source_access::policy_postgres::Replacement;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Placement,
    Search,
}

/// The attestation comes exclusively from the native verifier in the
/// engine, after budget, identity and behavioral checks have succeeded.
#[derive(Clone, Copy)]
pub enum Change<'a> {
    Disable(Target),
    Attest(Target, &'a Value),
}

/// Only the confirmed execution owner can change a release decision.
pub async fn commit_owned(
    pool: &PgPool,
    expected: i64,
    change: Change<'_>,
) -> Result<bool> {
    let store = session_store::get(pool).ok_or(StorageError::Unavailable)?;
    session_store::authority::native::policy::admission(Some(pool), &store, expected, change).await
}

pub(crate) fn initial() -> Value {
    Admission {
        revision: 0,
        enabled: false,
        reason: "native_proof_required".into(),
        proof_json: None,
        search_enabled: false,
        search_reason: "search_quality_proof_required".into(),
        search_proof_json: None,
    }.full()
}

/// Neither a stale search grant nor a missing disabled decision may
/// survive owner admission, backup rehearsal or installation.
pub(crate) fn verify_snapshot(guards: &[Value]) -> Result<()> {
    let mut full = None;
    let mut compact = None;
    for row in guards {
        let slot = match row["relation"].as_str() {
            Some("control_review_storage_admission") => &mut full,
            Some("review_storage_admission") => &mut compact,
            _ => continue,
        };
        ensure!(row["identity"] == "1" && slot.replace(&row["facts"]).is_none(),
                "invalid_admission_identity");
    }
    let facts = full.context("missing_admission_decision")?;
    let revision = facts["revision"].as_i64().filter(|v| *v >= 0)
        .context("invalid_admission_revision")?;
    ensure!(
        facts.as_object().is_some_and(|o| o.len() == 8)
            && facts["singleton"] == 1
            && matches!(facts["enabled"].as_i64(), Some(0 | 1))
            && facts["reason"].is_string()
            && facts["search_reason"].is_string()
            && ["proof_json", "search_proof_json"].iter().all(|k| {
                facts.get(*k).is_some_and(|p| p.is_null() || p.is_string())
            }),
        "invalid_admission_decision"
    );
    let consistent = match facts["search_enabled"].as_i64() {
        Some(0) => compact.is_none(),
        Some(1) => compact == Some(&json!({"singleton":1,"revision":revision,"search_enabled":1})),
        _ => false,
    };
    ensure!(consistent, "admission_grant_mismatch");
    Ok(())
}

impl Admission {
    fn full(&self) -> Value {
        json!({
            "singleton": 1, "revision": self.revision,
            "enabled": i64::from(self.enabled), "reason": self.reason,
            "proof_json": self.proof_json,
            "search_enabled": i64::from(self.search_enabled), "search_reason": self.search_reason,
            "search_proof_json": self.search_proof_json,
        })
    }

    fn grant(&self) -> Option<Value> {
        self.search_enabled.then(|| json!({
            "relation": "review_storage_admission", "identity": "1",
            "facts": {"singleton": 1, "revision": self.revision, "search_enabled": 1}
        }))
    }

    fn apply(&mut self, change: Change<'_>) -> Result<()> {
        self.revision = self.revision.checked_add(1).context("admission_revision_exhausted")?;
        match change {
            Change::Disable(Target::Placement) => {
                self.enabled = false;
                self.reason = "operator_disabled".into();
            }
            Change::Disable(Target::Search) => {
                self.search_enabled = false;
                self.search_reason = "operator_disabled".into();
            }
            Change::Attest(Target::Placement, proof) => {
                self.enabled = true;
                self.reason = "native_proof_verified".into();
                self.proof_json = Some(serde_json::to_string(proof)?);
            }
            Change::Attest(Target::Search, proof) => {
                self.search_enabled = true;
                self.search_reason = "search_quality_proof_verified".into();
                self.search_proof_json = Some(serde_json::to_string(proof)?);
            }
        }
        Ok(())
    }
}

pub(crate) async fn replace(
    conn: &mut PgConnection,
    store: &session_store::Store,
    expected: i64,
    change: Change<'_>,
) -> Result<Option<Replacement>> {
    let seq = store.execution_confirmed();
    // Final page delivery takes a shared row lock on this same frontier.
    let prior: String = sqlx::query_scalar(
        "SELECT token FROM public.execution_frontiers
         WHERE store_id=$1 AND applied_seq=$2 FOR UPDATE",
    )
    .bind(&store.id)
    .bind(seq)
    .fetch_one(&mut *conn)
    .await?;
    ensure!(prior == store.execution_token(),StorageError::Unavailable);
    let mut row: Admission = sqlx::query_as(CHECKED)
        .bind(&store.id)
        .bind(&store.digest)
        .bind(seq)
        .fetch_one(&mut *conn)
        .await?;
    if row.revision != expected {
        return Ok(None);
    }
    let old_grant = row.grant();
    let before = row.full();
    row.apply(change)?;
    let new_grant = row.grant();
    let after = row.full();
    let full = |facts: &Value| json!({
        "relation": "control_review_storage_admission", "identity": "1", "facts": facts
    });
    let mut mutations = Vec::new();
    if old_grant.is_some() || new_grant.is_some() {
        mutations.push((old_grant, new_grant));
    }
    mutations.push((Some(full(&before)), Some(full(&after))));
    let mut high = seq;
    let mut token = prior.clone();
    let mut edits = Vec::new();
    for (old, new) in mutations {
        high = high.checked_add(1).context("admission_sequence_exhausted")?;
        token = uuid::Uuid::new_v4().simple().to_string();
        edits.push(json!([high, token, "publication_guards", old, new]));
    }
    let applied: i64 = sqlx::query_scalar("SELECT public.commit_execution($1,$2,$3,$4,$5::jsonb)")
        .bind(&store.id)
        .bind(&store.digest)
        .bind(seq)
        .bind(&prior)
        .bind(serde_json::to_string(&edits)?)
        .fetch_one(conn)
        .await?;
    ensure!(applied == high, StorageError::Unavailable);

    Ok(Some(Replacement {
        version: row.revision,
        high,
        token,
        changed: true,
    }))
}
