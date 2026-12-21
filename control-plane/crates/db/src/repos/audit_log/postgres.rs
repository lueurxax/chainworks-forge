//! P081 rows and checkpoints share a per-store ordering lock. Admission is
//! retained across COMMIT, including when a caller disconnects during it.
use super::*;
use crate::{
    review_storage::bounded,
    session_store::{authority::native, Store},
};
use anyhow::ensure;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

async fn ordered(tx: &mut native::Tx) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':audit_log',0))")
        .bind(&tx.id)
        .execute(&mut *tx.pg)
        .await?;
    Ok(())
}

fn validate(e: &AuditEntry<'_>) -> Result<()> {
    let fits = |s: &str, n: usize| !s.contains('\0') && s.chars().count() <= n;
    let required = |s: &str, n: usize| !s.is_empty() && fits(s, n);
    // Keep the CHECK predicates from the original audit table even when
    // the historical materializer is absent.
    ensure!(
        required(e.id, 256)
            && required(e.request_id, 256)
            && required(e.event_type, 128)
            && required(e.action_attempted, 512)
            && required(e.fixture_version, 128)
            && !e.payload.is_empty()
            && !e.payload.contains('\0')
            && e.payload.len() <= MAX_PAYLOAD_BYTES
            && [
                e.principal_id,
                e.token_id,
                e.row_id,
                e.source_ip_hash_or_local_process_id,
                e.checkpoint_id
            ]
            .into_iter()
            .flatten()
            .all(|s| fits(s, 256))
            && [e.principal_class, e.env_gate_state]
                .into_iter()
                .flatten()
                .all(|s| fits(s, 64))
            && matches!(
                e.caller_class,
                None | Some(
                    "ui_operator"
                        | "agent_operator"
                        | "automation"
                        | "observer"
                        | "developer_break_glass"
                )
            )
            && matches!(
                e.transport,
                "graphql_query"
                    | "graphql_subscription"
                    | "graphql_mutation"
                    | "mcp_initialize"
                    | "mcp_tools_list"
                    | "mcp_tools_call"
                    | "debug_endpoint"
            )
            && matches!(e.decision, "allow" | "deny" | "redact" | "drop_resource")
            && matches!(
                e.denial_reason_code,
                None | Some(
                    "UNAUTHENTICATED"
                        | "AMBIGUOUS_CALLER"
                        | "CAPABILITY_OUT_OF_SCOPE"
                        | "NON_APPROVAL_MUTATION"
                        | "APPROVAL_NOT_ACTIONABLE"
                        | "OBSERVER_SCOPE"
                        | "BREAK_GLASS_DISABLED"
                        | "MATRIX_NO_ROW"
                        | "E_AUDIT_UNAVAILABLE"
                        | "E_FIXTURE_DIGEST_MISMATCH"
                        | "SQLITE_CONTENTION_RETRY_EXHAUSTED"
                        | "IDEMPOTENCY_CONFLICT"
                )
            )
            && matches!(
                e.boundary_policy_mode,
                "shadow" | "enforce" | "read_only_safe_mode" | "legacy_compat"
            ),
        "audit_row_invalid"
    );
    Ok(())
}

pub(crate) async fn append_in(tx: &mut native::Tx, e: &AuditEntry<'_>) -> Result<Value> {
    validate(e)?;
    let digest = validate_and_digest(e)?;
    ordered(tx).await?;
    let previous: Option<(i64, String)> = sqlx::query_as(
        "SELECT (facts->>'audit_order')::bigint,facts->>'row_hash' FROM public.publication_guards
         WHERE store_id=$1 AND relation='control_audit_log'
         ORDER BY (facts->>'audit_order')::bigint DESC LIMIT 1 FOR SHARE",
    )
    .bind(&tx.id)
    .fetch_optional(&mut *tx.pg)
    .await?;
    let (position, prev) = match previous {
        Some((last, hash)) => (
            last.checked_add(1).context("audit_order_exhausted")?,
            Some(hash),
        ),
        None => (1, None),
    };
    let hash = compute_row_hash(e, &digest, prev.as_deref().unwrap_or(""));
    let row = json!({
        "audit_order":position,"id":e.id,"request_id":e.request_id,"timestamp_ms":e.timestamp_ms,
        "event_type":e.event_type,"principal_id":e.principal_id,"principal_class":e.principal_class,
        "caller_class":e.caller_class,"token_id":e.token_id,"transport":e.transport,
        "action_attempted":e.action_attempted,"decision":e.decision,"denial_reason_code":e.denial_reason_code,
        "row_id":e.row_id,"env_gate_state":e.env_gate_state,
        "source_ip_hash_or_local_process_id":e.source_ip_hash_or_local_process_id,
        "boundary_policy_mode":e.boundary_policy_mode,"fixture_version":e.fixture_version,
        "payload_schema_version":1,"payload":e.payload,"payload_sha256":digest,
        "diagnostic_truncated":i64::from(e.diagnostic_truncated),"prev_hash":prev,"row_hash":hash,
        "checkpoint_id":e.checkpoint_id,"created_at_ms":e.created_at_ms
    });
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          VALUES($1,'control_audit_log',$2,$3::jsonb)",
    )
    .bind(&tx.id)
    .bind(e.id)
    .bind(row.to_string())
    .execute(&mut *tx.pg)
    .await?;
    Ok(row)
}

pub(crate) async fn append(mut tx: native::Tx, e: &AuditEntry<'_>, project: bool) -> Result<()> {
    let row = append_in(&mut tx, e).await?;
    tx.commit(None).await
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    checkpoint_id: String,
    checkpoint_seq: i64,
    covered_start_id: String,
    covered_end_id: String,
    covered_row_count: i64,
    previous_checkpoint_hash: Option<String>,
    checkpoint_hash: String,
    created_at_ms: i64,
}

impl Checkpoint {
    fn hash<'a>(&self, hashes: impl Iterator<Item = &'a str>) -> String {
        let mut h = Sha256::new();
        h.update(
            self.previous_checkpoint_hash
                .as_deref()
                .unwrap_or("")
                .as_bytes(),
        );
        for v in hashes {
            h.update(v.as_bytes());
        }
        let meta = format!(
            "{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}",
            self.checkpoint_id,
            self.checkpoint_seq,
            self.covered_start_id,
            self.covered_end_id,
            self.covered_row_count,
            self.created_at_ms
        );
        h.update(meta.as_bytes());
        bytes_to_hex(&h.finalize())
    }

    fn verify(&self, rows: &[VerifiableAuditRow]) -> AuditIntegrityState {
        if rows.is_empty() {
            return AuditIntegrityState::Degraded;
        }
        if self.covered_row_count != rows.len() as i64
            || rows[0].id != self.covered_start_id
            || rows[rows.len() - 1].id != self.covered_end_id
            || rows
                .iter()
                .any(|r| compute_row_hash_for_verification(r) != r.stored_row_hash)
            || rows
                .windows(2)
                .any(|p| p[1].prev_hash.as_deref() != Some(p[0].stored_row_hash.as_str()))
            || self.hash(rows.iter().map(|r| r.stored_row_hash.as_str())) != self.checkpoint_hash
        {
            return AuditIntegrityState::TamperSuspected;
        }
        AuditIntegrityState::Verified
    }

    async fn project(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        let cp = CheckpointEntry {
            checkpoint_id: &self.checkpoint_id,
            checkpoint_seq: self.checkpoint_seq,
            covered_start_id: &self.covered_start_id,
            covered_end_id: &self.covered_end_id,
            covered_row_count: self.covered_row_count,
            previous_checkpoint_hash: self.previous_checkpoint_hash.as_deref(),
            checkpoint_hash: &self.checkpoint_hash,
            created_at_ms: self.created_at_ms,
        };
        let rows: Vec<VerifiableAuditRow> = sqlx::query_as(VERIFY_ROWS)
            .bind(&self.covered_start_id)
            .bind(&self.covered_end_id)
            .fetch_all(&mut **tx)
            .await?;
        ensure!(
            self.verify(&rows) == AuditIntegrityState::Verified,
            "audit_checkpoint_projection_mismatch"
        );
        append_checkpoint_tx(tx, &cp).await?;
        let n = sqlx::query(
            "UPDATE audit_log SET checkpoint_id=$1
              WHERE rowid BETWEEN (SELECT rowid FROM audit_log WHERE id=$2)
                AND (SELECT rowid FROM audit_log WHERE id=$3) AND checkpoint_id IS NULL",
        )
        .bind(&self.checkpoint_id)
        .bind(&self.covered_start_id)
        .bind(&self.covered_end_id)
        .execute(&mut **tx)
        .await?;
        ensure!(
            n.rows_affected() == rows.len() as u64,
            "audit_checkpoint_projection_conflict"
        );
        Ok(())
    }
}

pub(crate) async fn checkpoint(mut tx: native::Tx, limit: i64, project: bool) -> Result<bool> {
    ordered(&mut tx).await?;
    let previous:Option<(String,i64,String)>=sqlx::query_as(
        "SELECT facts->>'checkpoint_hash',(facts->>'checkpoint_seq')::bigint,facts->>'covered_end_id'
           FROM public.publication_guards WHERE store_id=$1 AND relation='control_audit_log_checkpoints'
           ORDER BY (facts->>'checkpoint_seq')::bigint DESC LIMIT 1 FOR SHARE")
        .bind(&tx.id).fetch_optional(&mut *tx.pg).await?;
    let (prior, seq, last) = match previous {
        Some((hash, seq, id)) => {
            let last: i64 = sqlx::query_scalar(
                "SELECT (facts->>'audit_order')::bigint
                FROM public.publication_guards WHERE store_id=$1 AND relation='control_audit_log'
                   AND identity=$2 AND facts->>'id'=identity FOR SHARE",
            )
            .bind(&tx.id)
            .bind(&id)
            .fetch_one(&mut *tx.pg)
            .await?;
            (Some(hash), seq, last)
        }
        None => (None, 0, 0),
    };
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT (facts->>'audit_order')::bigint,facts::text
          FROM public.publication_guards WHERE store_id=$1 AND relation='control_audit_log'
             AND (facts->>'audit_order')::bigint>$2 AND facts->>'id'=identity
          ORDER BY (facts->>'audit_order')::bigint LIMIT 1000 FOR UPDATE",
    )
    .bind(&tx.id)
    .bind(last)
    .fetch_all(&mut *tx.pg)
    .await?;
    if rows.len() < limit.max(1) as usize {
        tx.pg.rollback().await?;
        return Ok(false);
    }
    let end = rows.last().context("missing_audit_window")?.0;
    let covered = rows
        .iter()
        .map(|(_, text)| serde_json::from_str::<VerifiableAuditRow>(text))
        .collect::<Result<Vec<_>, _>>()?;
    let mut cp = Checkpoint {
        checkpoint_id: uuid::Uuid::now_v7().to_string(),
        checkpoint_seq: seq.checked_add(1).context("audit_sequence_exhausted")?,
        covered_start_id: covered[0].id.clone(),
        covered_end_id: covered[covered.len() - 1].id.clone(),
        covered_row_count: covered.len() as i64,
        previous_checkpoint_hash: prior,
        checkpoint_hash: String::new(),
        created_at_ms: chrono::Utc::now().timestamp_millis(),
    };
    cp.checkpoint_hash = cp.hash(covered.iter().map(|r| r.stored_row_hash.as_str()));
    ensure!(
        cp.verify(&covered) == AuditIntegrityState::Verified,
        "audit_checkpoint_invalid"
    );
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
              VALUES($1,'control_audit_log_checkpoints',$2,$3::jsonb)",
    )
    .bind(&tx.id)
    .bind(&cp.checkpoint_id)
    .bind(serde_json::to_string(&cp)?)
    .execute(&mut *tx.pg)
    .await?;
    let n=sqlx::query("UPDATE public.publication_guards SET facts=facts||jsonb_build_object('checkpoint_id',$4::text)
         WHERE store_id=$1 AND relation='control_audit_log'
           AND (facts->>'audit_order')::bigint>$2 AND (facts->>'audit_order')::bigint<=$3
           AND facts->>'checkpoint_id' IS NULL")
        .bind(&tx.id).bind(last).bind(end).bind(&cp.checkpoint_id)
        .execute(&mut *tx.pg).await?;
    ensure!(
        n.rows_affected() == covered.len() as u64,
        "audit_checkpoint_conflict"
    );
    tx.commit(None).await?;
    Ok(true)
}


// Read only the latest window for runtime checks. The cold path already has
// the whole sealed image and also checks every retained row's content.
pub(crate) fn verify(rows: &[Value], cold: bool) -> Result<AuditIntegrityState> {
    let mut latest: Option<Checkpoint> = None;
    let mut checked = Vec::new();
    for row in rows {
        let facts = &row["facts"];
        match row["relation"].as_str() {
            Some("control_audit_log_checkpoints") => {
                let cp: Checkpoint = serde_json::from_value(facts.clone())?;
                ensure!(
                    row["identity"] == cp.checkpoint_id,
                    "audit_checkpoint_identity"
                );
                if latest
                    .as_ref()
                    .is_none_or(|old| cp.checkpoint_seq > old.checkpoint_seq)
                {
                    latest = Some(cp);
                }
            }
            Some("control_audit_log") => {
                ensure!(row["identity"] == facts["id"], "audit_row_identity");
                if cold {
                    let r = serde_json::from_value::<VerifiableAuditRow>(facts.clone())?;
                    ensure!(
                        compute_row_hash_for_verification(&r) == r.stored_row_hash,
                        "audit_row_content"
                    );
                }
                checked.push((
                    facts["audit_order"]
                        .as_i64()
                        .context("audit_order_required")?,
                    facts,
                ));
            }
            _ => (),
        }
    }
    checked.sort_unstable_by_key(|r| r.0);
    ensure!(
        checked.windows(2).all(|p| p[0].0 < p[1].0),
        "audit_order_conflict"
    );
    let Some(cp) = latest else {
        ensure!(
            checked.iter().all(|(_, v)| v["checkpoint_id"].is_null()),
            "audit_checkpoint_missing"
        );
        return Ok(AuditIntegrityState::NoCheckpoints);
    };
    let start = checked
        .iter()
        .position(|v| v.1["id"] == cp.covered_start_id)
        .context("audit_start_missing")?;
    let end = checked
        .iter()
        .position(|v| v.1["id"] == cp.covered_end_id)
        .context("audit_end_missing")?;
    ensure!(start <= end && end - start < 1000, "audit_checkpoint_range");
    ensure!(
        checked.iter().enumerate().all(|(i, (_, v))| {
            (start..=end).contains(&i) == (v["checkpoint_id"] == cp.checkpoint_id)
        }),
        "audit_checkpoint_membership"
    );
    let mut covered = Vec::new();
    for (_, v) in &checked[start..=end] {
        ensure!(
            v["checkpoint_id"] == cp.checkpoint_id,
            "audit_checkpoint_stamp"
        );
        covered.push(serde_json::from_value::<VerifiableAuditRow>((**v).clone())?);
    }
    Ok(cp.verify(&covered))
}

pub(crate) async fn verify_latest(store: &Store) -> Result<AuditIntegrityState> {
    let _admission = store.publication_read().await;
    native::require_confirmed(store)?;
    let mut tx = bounded(store.pg.begin()).await?;
    store.lock_pg(&mut tx).await?;
    let data: String=bounded(sqlx::query_scalar(
        "WITH cp AS MATERIALIZED(
            SELECT identity,relation,facts FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_audit_log_checkpoints'
             ORDER BY (facts->>'checkpoint_seq')::bigint DESC LIMIT 1
        ), window_rows AS (
            SELECT a.identity,a.relation,a.facts FROM public.publication_guards a CROSS JOIN cp
              JOIN public.publication_guards lo ON lo.store_id=$1 AND lo.relation='control_audit_log'
                   AND lo.identity=cp.facts->>'covered_start_id'
              JOIN public.publication_guards hi ON hi.store_id=$1 AND hi.relation='control_audit_log'
                   AND hi.identity=cp.facts->>'covered_end_id'
              WHERE a.store_id=$1 AND a.relation='control_audit_log'
                AND ((a.facts->>'audit_order')::bigint BETWEEN (lo.facts->>'audit_order')::bigint
                   AND (hi.facts->>'audit_order')::bigint OR a.facts->>'checkpoint_id'=cp.identity)
              LIMIT 1001
        )
        SELECT COALESCE(jsonb_agg(to_jsonb(t)),'[]'::jsonb)::text
          FROM (SELECT * FROM cp UNION ALL SELECT * FROM window_rows) t")
        .bind(&store.id).fetch_one(&mut *tx)).await?;
    let rows: Vec<Value> = serde_json::from_str(&data)?;
    // A readable but internally inconsistent proof requires safe mode.
    // Reserve Degraded for a failed read, not a bad checkpoint stamp.
    let state = verify(&rows, false).unwrap_or(AuditIntegrityState::TamperSuspected);
    tx.commit().await?;
    Ok(state)
}

pub(crate) async fn owner(pool: &PgPool) -> Result<Option<Arc<Store>>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(Some(store));
    }
    ensure!(
        !crate::session_store::bound(pool).await?,
        "audit_execution_owner_unavailable"
    );
    Ok(None)
}

pub(crate) async fn health(store: &Store) -> Result<AuditLogHealthSnapshot> {
    let _admission = store.publication_read().await;
    native::require_confirmed(store)?;
    let mut tx = bounded(store.pg.begin()).await?;
    store.lock_pg(&mut tx).await?;
    let cutoff = chrono::Utc::now().timestamp_millis() - RETENTION_MIN_MS;
    let (row_count,latest_row_id,last_write_ok_at_ms,latest_checkpoint_seq,latest_checkpoint_hash,
            cleanup_eligible_row_count,cleanup_protected_row_count,payload_used_bytes,writable,probe_successes):
            (i64,Option<String>,Option<i64>,Option<i64>,Option<String>,i64,i64,i64,bool,i64)=bounded(sqlx::query_as(
        "WITH audit AS MATERIALIZED(
            SELECT identity,(facts->>'created_at_ms')::bigint AS stamp,
                   (facts->>'audit_order')::bigint AS pos,
                   facts->>'checkpoint_id' AS checkpoint_id,
                   octet_length(facts->>'payload') AS bytes,
                   facts->>'event_type'='audit_budget_half_open_probe' AND facts->>'decision'='allow' AS probe
            FROM public.publication_guards WHERE store_id=$1 AND relation='control_audit_log'
         ), cp AS (
            SELECT identity,(facts->>'checkpoint_seq')::bigint AS seq,facts->>'checkpoint_hash' AS digest
              FROM public.publication_guards WHERE store_id=$1 AND relation='control_audit_log_checkpoints'
             ORDER BY seq DESC LIMIT 1
         )
         SELECT COUNT(*),(SELECT identity FROM audit ORDER BY stamp DESC,pos DESC LIMIT 1),
             MAX(stamp),(SELECT seq FROM cp),(SELECT digest FROM cp),
             COUNT(*) FILTER(WHERE stamp<$2 AND checkpoint_id<>(SELECT identity FROM cp)),
             COUNT(*) FILTER(WHERE stamp<$2 AND (checkpoint_id IS NULL OR checkpoint_id=(SELECT identity FROM cp))),
             COALESCE(SUM(bytes),0),
             current_setting('transaction_read_only')='off'
              AND has_table_privilege('public.publication_guards','INSERT')
              AND has_table_privilege('public.publication_guards','UPDATE'),
             LEAST(3::bigint,COUNT(*) FILTER(WHERE probe))
          FROM audit").bind(&store.id).bind(cutoff).fetch_one(&mut *tx)).await?;
    tx.commit().await?;
    Ok(health_report(
        row_count,
        latest_row_id,
        last_write_ok_at_ms,
        latest_checkpoint_seq,
        latest_checkpoint_hash,
        cleanup_eligible_row_count,
        cleanup_protected_row_count,
        payload_used_bytes,
        writable,
        probe_successes,
    ))
}

// Keep the newest checkpoint window verifiable through startup and preserve
// the append predecessor even when all other retained rows have expired.
pub(crate) async fn prune(
    mut tx: native::Tx,
    paired: bool,
    started: std::time::Instant,
) -> Result<u64> {
    let owner = tx.owner_store();
    let cutoff = chrono::Utc::now().timestamp_millis() - RETENTION_MIN_MS;
    ordered(&mut tx).await?;
    let removed=sqlx::query(
        "DELETE FROM public.publication_guards a WHERE a.store_id=$1 AND a.relation='control_audit_log'
         AND (a.facts->>'created_at_ms')::bigint<$2
         AND a.facts->>'checkpoint_id'<>(SELECT identity FROM public.publication_guards WHERE store_id=$1
           AND relation='control_audit_log_checkpoints' ORDER BY (facts->>'checkpoint_seq')::bigint DESC LIMIT 1)
         AND EXISTS (SELECT 1 FROM public.publication_guards c WHERE c.store_id=$1
           AND c.relation='control_audit_log_checkpoints' AND c.identity=a.facts->>'checkpoint_id')")
        .bind(&tx.id).bind(cutoff).execute(&mut *tx.pg).await?.rows_affected();
    if removed > 0 {
        tx.commit(None).await?;
    } else {
        tx.rollback().await?;
    }
    crate::metrics::record_p081_audit_budget_cleanup_duration(started.elapsed());
    after_cleanup(AuditTarget::Owner(&owner, paired)).await?;
    Ok(removed)
}
