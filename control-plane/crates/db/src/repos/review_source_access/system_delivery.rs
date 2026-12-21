//! Supplemental edges for native receipts come only from an atomic engine
//! publication. Provider-authored receipt JSON never establishes provenance.
use std::collections::BTreeMap;

use anyhow::Result;
use domain::{ids::RunId, review_context::SourceReference};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};

use super::{AccessError, SourceProvenance};

const PREFIX: &str = "@p113_system_delivery_receipt";


#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    purpose: String,
    receipt_sha256: String,
    source_count: usize,
    sources_sha256: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Edge {
    purpose: String,
    receipt_sha256: String,
    source_name: String,
}

#[derive(PartialEq, Eq)]
struct Row {
    name: String,
    kind: String,
    generation: Option<i64>,
    sha256: Option<String>,
    basis: String,
}

async fn context(
    conn: &mut PgConnection,
    run: RunId,
    generation: i64,
) -> Result<(i64, String)> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT g.base_generation,v.sha256 FROM workflow_output_generations g
         JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=g.run_id
         JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation AND v.name='delivery_receipt'
         WHERE g.run_id=$1 AND g.generation=$2 AND g.agent_execution_id IS NULL
         AND (SELECT COUNT(*) FROM (
             SELECT 1 FROM workflow_output_versions x
             WHERE x.run_id=g.run_id AND x.generation=g.generation
             ORDER BY x.name LIMIT 2
         ) siblings)=1",
    ).bind(run.to_string()).bind(generation).fetch_optional(&mut *conn).await?;
    row.ok_or_else(|| AccessError::NotFound.into())
}

fn normalize(
    run: RunId,
    generation: i64,
    base: i64,
    sources: &[SourceReference],
) -> Result<Vec<SourceReference>> {
    let mut exact = BTreeMap::new();
    for source in sources {
        source.validate().map_err(|_| AccessError::NotFound)?;
        if source.run_id != run
            || source.producing_generation >= generation
            || source.producing_generation > base
        {
            return Err(AccessError::NotFound.into());
        }
        let key = (source.name.clone(), source.producing_generation);
        if exact
            .insert(key, source.clone())
            .is_some_and(|previous| previous != *source)
        {
            return Err(AccessError::NotFound.into());
        }
    }
    Ok(exact.into_values().collect())
}

async fn rows(conn: &mut PgConnection, run: RunId, generation: i64) -> Result<Vec<Row>> {
    // At most one header and one edge per distinct prior version. Keep the
    // requested prefix tied to the measured fan-out in the same statement.
    let (count, max_row_bytes, available): (i64, i64, i64) = sqlx::query_as(
        "WITH edges AS MATERIALIZED (
             SELECT COUNT(*) AS n,
                    COALESCE(MAX(length(convert_to(basis_json,'UTF8'))+length(name)+COALESCE(length(source_sha256),0)),0)::bigint AS bytes
             FROM workflow_output_input_provenance WHERE run_id=$1 AND generation=$2
             AND (name='@p113_system_delivery_receipt' OR starts_with(name,'@p113_system_delivery_receipt/'))
         )
         SELECT n,bytes,(SELECT COUNT(*) FROM (
             SELECT 1 FROM workflow_output_versions WHERE run_id=$1 AND generation<$2
             ORDER BY generation,name LIMIT GREATEST(edges.n-1,0)
         ) prior) FROM edges",
    ).bind(run.to_string()).bind(generation).fetch_one(&mut *conn).await?;
    if count > available.saturating_add(1) || max_row_bytes > 8192 {
        return Err(AccessError::NotFound.into());
    }
    let values: Vec<(String, String, Option<i64>, Option<String>, String)> = sqlx::query_as(
        "SELECT name,kind,source_generation,source_sha256,basis_json FROM workflow_output_input_provenance
         WHERE run_id=$1 AND generation=$2 AND (name='@p113_system_delivery_receipt' OR starts_with(name,'@p113_system_delivery_receipt/'))
         ORDER BY length(name),name",
    ).bind(run.to_string()).bind(generation).fetch_all(&mut *conn).await?;
    if values.len() != count as usize {
        return Err(AccessError::NotFound.into());
    }
    Ok(values
        .into_iter()
        .map(|(name, kind, generation, sha256, basis)| Row {
            name,
            kind,
            generation,
            sha256,
            basis,
        })
        .collect())
}

fn encode(receipt_sha256: &str, sources: &[SourceReference]) -> Result<Vec<Row>> {
    let mut result = vec![Row {
        name: PREFIX.into(),
        kind: "missing_required".into(),
        generation: None,
        sha256: None,
        // This header is supplemental metadata, never a declared input whose
        // missing_required kind would be resolved by the normal input walker.
        basis: serde_json::to_string(&Manifest {
            purpose: "system_delivery_receipt_v1".into(),
            receipt_sha256: receipt_sha256.into(),
            source_count: sources.len(),
            sources_sha256: crate::evidence_spool::sha256_hex(&serde_json::to_vec(sources)?),
        })?,
    }];
    for (index, source) in sources.iter().enumerate() {
        result.push(Row {
            name: format!("{PREFIX}/{index:04}"),
            kind: "workflow_output".into(),
            generation: Some(source.producing_generation),
            sha256: Some(source.source_sha256.clone()),
            basis: serde_json::to_string(&Edge {
                purpose: "system_delivery_source_v1".into(),
                receipt_sha256: receipt_sha256.into(),
                source_name: source.name.clone(),
            })?,
        });
    }
    Ok(result)
}

/// Bind the engine's exact canonical review snapshot to a newly accepted native
/// receipt. Call in the same writer transaction as the sole system-produced
/// delivery_receipt generation; no public provider/tool entry accepts these rows.
pub async fn record_system_delivery_sources_tx(
    conn: &mut PgConnection,
    run: RunId,
    generation: i64,
    sources: &[SourceReference],
) -> Result<()> {
    anyhow::ensure!(
        conn.is_in_transaction(),
        "system receipt provenance requires a writer transaction"
    );
    let (base, receipt_sha256) = context(conn, run, generation).await?;
    let sources = normalize(run, generation, base, sources)?;
    for source in &sources {
        let actual: Option<String> = sqlx::query_scalar(
            "SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND generation=$2 AND name=$3",
        ).bind(run.to_string()).bind(source.producing_generation).bind(&source.name)
            .fetch_optional(&mut *conn).await?;
        if actual.as_deref() != Some(source.source_sha256.as_str()) {
            return Err(AccessError::NotFound.into());
        }
    }
    let expected = encode(&receipt_sha256, &sources)?;
    let existing = rows(conn, run, generation).await?;
    if !existing.is_empty() {
        // Existing immutable bindings permit exact response-loss retries only.
        if dependencies(
            conn,
            &SourceReference {
                run_id: run,
                name: "delivery_receipt".into(),
                producing_generation: generation,
                source_sha256: receipt_sha256,
            },
        )
        .await?
            != sources.into_iter().map(Into::into).collect::<Vec<_>>()
        {
            return Err(AccessError::NotFound.into());
        }
        return Ok(());
    }
    for row in expected {
        sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(run.to_string()).bind(generation).bind(row.name).bind(row.kind)
            .bind(row.generation).bind(row.sha256).bind(row.basis).execute(&mut *conn).await?;
    }
    Ok(())
}

pub(super) async fn dependencies(
    conn: &mut PgConnection,
    receipt: &SourceReference,
) -> Result<Vec<SourceProvenance>> {
    let entries = rows(conn, receipt.run_id, receipt.producing_generation).await?;
    if entries.is_empty()
        && super::legacy_artifact_access_allowed_conn(conn, receipt.run_id).await?
    {
        return Ok(vec![]);
    }
    let (base, actual_sha256) = context(conn, receipt.run_id, receipt.producing_generation).await?;
    verified(receipt,entries,base,&actual_sha256)
}

pub(super) async fn postgres(
    pg:&mut super::search_postgres::PostgresGraph<'_>, receipt:&SourceReference, base:i64, actual_sha256:&str,
)->Result<Vec<SourceProvenance>> {
    let run=receipt.run_id.to_string();
    let generation=receipt.producing_generation;
    let (count,max_row_bytes,available,sole):(i64,i64,i64,bool)=sqlx::query_as(
        "WITH edges AS MATERIALIZED (
           SELECT COUNT(*) AS n,
                  COALESCE(MAX(OCTET_LENGTH(basis_json)+LENGTH(name)+COALESCE(LENGTH(source_sha256),0)),0)::BIGINT AS bytes
           FROM public.workflow_output_input_provenance WHERE store_id=$1 AND run_id=$2 AND generation=$3
             AND (name=$4 OR STARTS_WITH(name,$4||'/'))
         )
         SELECT n,bytes,
           (SELECT COUNT(*) FROM (
              SELECT 1 FROM public.workflow_output_versions
              WHERE store_id=$1 AND run_id=$2 AND generation<$3
              ORDER BY generation,name LIMIT GREATEST(edges.n-1,0)
           ) prior),
           (SELECT COUNT(*)=1 FROM (
              SELECT 1 FROM public.workflow_output_versions
              WHERE store_id=$1 AND run_id=$2 AND generation=$3
              ORDER BY name LIMIT 2
           ) siblings)
         FROM edges")
        .bind(pg.store).bind(&run).bind(generation).bind(PREFIX).fetch_one(&mut *pg.conn).await?;
    if count==0 && pg.legacy_allowed(receipt.run_id).await? {
        return Ok(vec![]);
    }
    if !sole || count>available.saturating_add(1) || max_row_bytes>8192 {
        return Err(AccessError::NotFound.into());
    }
    let entries=sqlx::query_as::<_,(String,String,Option<i64>,Option<String>,String)>(
        "SELECT name,kind,source_generation,source_sha256,basis_json FROM public.workflow_output_input_provenance
         WHERE store_id=$1 AND run_id=$2 AND generation=$3 AND (name=$4 OR STARTS_WITH(name,$4||'/'))
         ORDER BY LENGTH(name),name COLLATE \"C\"")
        .bind(pg.store).bind(&run).bind(generation).bind(PREFIX).fetch_all(&mut *pg.conn).await?;
    if entries.len()!=count as usize {return Err(AccessError::NotFound.into());}
    let entries=entries.into_iter().map(|(name,kind,generation,sha256,basis)|Row{name,kind,generation,sha256,basis}).collect();
    verified(receipt,entries,base,actual_sha256)
}

fn verified(receipt:&SourceReference,entries:Vec<Row>,base:i64,actual_sha256:&str)->Result<Vec<SourceProvenance>>{
    let header = entries.first().ok_or(AccessError::NotFound)?;
    let manifest: Manifest =
        serde_json::from_str(&header.basis).map_err(|_| AccessError::NotFound)?;
    if header.name != PREFIX
        || header.kind != "missing_required"
        || header.generation.is_some()
        || header.sha256.is_some()
        || manifest.purpose != "system_delivery_receipt_v1"
        || manifest.receipt_sha256 != actual_sha256
        || entries.len().checked_sub(1) != Some(manifest.source_count)
    {
        return Err(AccessError::NotFound.into());
    }
    let mut sources = Vec::new();
    for (index, row) in entries.iter().skip(1).enumerate() {
        let edge: Edge = serde_json::from_str(&row.basis).map_err(|_| AccessError::NotFound)?;
        if row.name != format!("{PREFIX}/{index:04}")
            || row.kind != "workflow_output"
            || edge.purpose != "system_delivery_source_v1"
            || edge.receipt_sha256 != actual_sha256
        {
            return Err(AccessError::NotFound.into());
        }
        sources.push(SourceReference {
            run_id: receipt.run_id,
            name: edge.source_name,
            producing_generation: row.generation.ok_or(AccessError::NotFound)?,
            source_sha256: row.sha256.clone().ok_or(AccessError::NotFound)?,
        });
    }
    let normalized = normalize(receipt.run_id, receipt.producing_generation, base, &sources)?;
    if normalized != sources
        || manifest.sources_sha256
            != crate::evidence_spool::sha256_hex(&serde_json::to_vec(&sources)?)
    {
        return Err(AccessError::NotFound.into());
    }
    Ok(sources.into_iter().map(Into::into).collect())
}
