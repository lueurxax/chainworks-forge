//! Detached PostgreSQL recovery. The administrative caller supplies the
//! provisioned database, trusted store identity, authenticated component
//! digest and private object roots. No connection or path comes from the
//! component. Reads and writes never select another storage backend.
use super::{
    capture_candidate_on, ensure_supported_disk, insert_candidate, sessions, sha256_hex,
    validate_candidate, CapturedCandidate, StorageError, BACKUP_WINDOW_MS,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
pub use sessions::native::Owner;
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

mod archive;
pub mod continuous;
mod objects;
pub use archive::{Archive, RecoveryWitness, Seal};

/// Store the returned point under independent operator custody. Recovery
/// accepts this only from the authenticated endpoint binding. The archive's
/// own head is never an authorization to install it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RecoveryPoint {
    pub owner: uuid::Uuid,
    pub seal: Seal,
    pub current: RecoveryWitness,
}

/// A newly provisioned namespace has no objects yet. Create the private
/// directory through the same no-follow walk used to restore pinned files.
pub async fn prepare_objects(objects: &Path) -> Result<()> {
    super::proof_files::private_root(objects).await?;
    ensure_supported_disk(objects)
}

pub(crate) async fn verify_objects(snapshot: &sessions::Snapshot, root: &Path) -> Result<()> {
    objects::verify(snapshot, root).await
}

pub async fn seal_owned(
    repository: &PgPool,
    path: &Path,
    previous: Option<&RecoveryPoint>,
) -> Result<RecoveryPoint> {
    let store = crate::session_store::get(repository).context("execution_owner_required")?;
    let owner = Owner::fresh(store.id.parse()?)?;
    let objects = crate::session_store::connection::objects(repository)?;
    let backup = crate::review_storage::backend::load_backup_session(repository)
        .await?
        .ok_or(StorageError::Unavailable)?;
    let id = store.id.parse()?;
    ensure!(
        previous.is_none_or(|point| point.owner == id),
        "archive_owner_changed"
    );
    let stream = Archive::new(path, &owner)?;
    if let Some(last) = previous {
        let folder = stream.lock(false, Some(&last.seal)).await?;
        let image = stream.verified(&folder, &last.seal).await?;
        ensure!(
            RecoveryWitness::from_image(&image.execution)? == last.current,
            "cold_authority_reconciliation_required"
        );
    }
    let (seal, current) = stream
        .seal_with_witness(&backup, &objects, previous.map(|p| &p.seal))
        .await?;
    Ok(RecoveryPoint {
        owner: id,
        seal,
        current,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    contract: String,
    execution: sessions::Snapshot,
    candidates: Vec<CapturedCandidate>,
}

const CONTRACT: &str = "postgresql_cold_execution_v1";

// A prepared payload is durable, even before an acceptance exists.
// Reservations carry the immutable request but their upload may not
// have finished. Only a complete upload can advance the preparation CAS.
fn remote_candidate_bytes(row: &serde_json::Value) -> Result<Option<u64>> {
    if row["state"] == "discarded" {
        return Ok(None);
    }
    let text = row["manifest_json"]
        .as_str()
        .context("missing_candidate_manifest")?;
    let manifest: super::Manifest = serde_json::from_str(text)?;
    ensure!(
        row["manifest_hash"] == sha256_hex(text.as_bytes())
            && row["run_id"] == manifest.run_id
            && row["expected_generation"] == manifest.expected_generation
            && manifest.backend == crate::review_storage::POSTGRES_BACKEND,
        "candidate_backend_mismatch"
    );
    ensure!(
        matches!(
            row["state"].as_str(),
            Some("accepted" | "reserved" | "prepared")
        ),
        "invalid_candidate_state"
    );
    if row["state"] == "reserved" {
        return Ok(None);
    }
    let mut bodies = manifest
        .outputs
        .iter()
        .filter(|(name, _)| crate::review_storage::is_review_output(name))
        .map(|(_, body)| body)
        .chain(manifest.decisions.values().map(|decision| &decision.body))
        .peekable();
    if bodies.peek().is_none() {
        return Ok(None);
    }
    let mut bytes = text.len() as u64;
    for body in bodies {
        bytes =
            bytes.saturating_add(u64::try_from(body.size_bytes).context("invalid_candidate_size")?);
    }
    Ok(Some(bytes))
}

impl Bundle {
    fn validate(&self, owner: &Owner) -> Result<()> {
        ensure!(self.contract == CONTRACT, "cold_contract_mismatch");
        sessions::native::validate(&self.execution, owner)?;
        let tables = &self.execution.tables;
        let mut accepted = BTreeMap::new();
        for row in &tables["publication_acceptances"] {
            let id = row["candidate_id"]
                .as_str()
                .context("missing_candidate_id")?;
            ensure!(accepted.insert(id, row).is_none(), "duplicate_acceptance");
        }
        let mut expected = BTreeMap::new();
        for row in &tables["publication_candidates"] {
            let id = row["candidate_id"]
                .as_str()
                .context("missing_candidate_id")?;
            let acceptance = accepted.remove(id);
            ensure!(
                (row["state"] == "accepted") == acceptance.is_some(),
                "acceptance_mismatch"
            );
            if let Some(a) = acceptance {
                ensure!(
                    ["run_id", "request_hash", "manifest_hash", "route_epoch"]
                        .iter()
                        .all(|k| a[*k] == row[*k]),
                    "acceptance_mismatch"
                );
            }
            if remote_candidate_bytes(row)?.is_some() {
                ensure!(
                    expected.insert(id, (row, acceptance)).is_none(),
                    "duplicate_candidate"
                );
            }
        }
        ensure!(accepted.is_empty(), "missing_accepted_candidate");
        let mut outputs = BTreeSet::new();
        let mut decisions = BTreeSet::new();
        for c in &self.candidates {
            validate_candidate(c)?;
            let (row, a) = expected
                .remove(c.candidate_id.as_str())
                .context("unexpected_candidate")?;
            ensure!(
                row["run_id"] == c.run_id
                    && row["request_hash"] == c.request_hash
                    && row["manifest_hash"] == c.manifest_hash
                    && row["manifest_json"] == c.manifest_json
                    && c.proofs.is_empty(),
                "candidate_manifest_mismatch"
            );
            for output in &c.outputs {
                ensure!(
                    output.body_ref.access_scope_id
                        == format!("workflow-output:{}/{}", c.run_id, output.name),
                    "publication_scope_mismatch"
                );
            }
            let Some(a) = a else { continue };
            let generation = a["generation"].as_i64().context("missing_generation")?;
            for output in &c.outputs {
                let b = &output.body_ref;
                outputs.insert(
                    serde_json::json!({
                        "candidate_id":c.candidate_id,"run_id":c.run_id,"generation":generation,
                        "name":output.name,"access_scope_id":b.access_scope_id,"sha256":b.sha256,
                        "size_bytes":b.size_bytes,"mime_type":b.mime_type
                    })
                    .to_string(),
                );
            }
            for d in &c.decisions {
                let b = &d.output.body_ref;
                decisions.insert(serde_json::json!({
                    "candidate_id":c.candidate_id,"run_id":c.run_id,"generation":generation,
                    "name":d.output.name,"decision_id":d.decision_id,"fragment_id":d.fragment_id,
                    "selector":d.selector,"source_sha256":d.source_sha256,
                    "access_scope_id":b.access_scope_id,"sha256":b.sha256,
                    "size_bytes":b.size_bytes,"mime_type":b.mime_type
                }).to_string());
            }
        }
        ensure!(expected.is_empty(), "missing_candidate_bytes");
        for (table, refs) in [
            ("publication_locations", outputs),
            ("publication_decisions", decisions),
        ] {
            ensure!(
                tables[table].len() == refs.len()
                    && tables[table].iter().all(|r| refs.contains(&r.to_string())),
                "publication_reference_mismatch"
            );
        }
        Ok(())
    }
}

async fn read(tx: &mut sqlx::PgConnection, owner: &Owner) -> Result<Bundle> {
    let execution = sessions::native::capture_locked(tx, owner).await?;
    owner.check_access(tx, &execution).await?;
    // Bound lookahead by both identity count and declared payload. A large
    // candidate travels alone. The manifest is a sizing hint only. The decoder
    // still checks every actual byte, decision and reference in this snapshot.
    const PAGE_BYTES: u64 = 1024 * 1024;
    let mut candidates = Vec::new();
    let mut ids = Vec::with_capacity(super::CAPTURE_PAGE);
    let mut bytes = 0u64;
    for row in &execution.tables["publication_candidates"] {
        let Some(size) = remote_candidate_bytes(row)? else {
            continue;
        };
        if !ids.is_empty()
            && (ids.len() == super::CAPTURE_PAGE || bytes.saturating_add(size) > PAGE_BYTES)
        {
            candidates.extend(super::capture_page(tx, &ids).await?);
            ids.clear();
            bytes = 0;
        }
        ids.push(
            row["candidate_id"]
                .as_str()
                .context("missing_candidate_id")?,
        );
        bytes = bytes.saturating_add(size);
    }
    if !ids.is_empty() {
        candidates.extend(super::capture_page(tx, &ids).await?);
    }
    Ok(Bundle {
        contract: CONTRACT.into(),
        execution,
        candidates,
    })
}

/// Only the fault-injection tests can export an image without advancing
/// the archive. A live capture keeps its pin through head publication.
#[cfg(test)]
pub(crate) async fn capture(
    session: &crate::review_storage::backend::BackupSession,
    owner: &Owner,
    objects: &Path,
    backup: &Path,
) -> Result<Vec<u8>> {
    let (bundle, mut pin) = capture_pinned(session, owner, objects, backup, None, None).await?;
    let bytes = tokio::task::spawn_blocking(move || serde_json::to_vec(&bundle)).await??;
    pin.confirm().await?;
    pin.release().await?;
    Ok(bytes)
}

async fn capture_pinned(
    session: &crate::review_storage::backend::BackupSession,
    owner: &Owner,
    objects: &Path,
    backup: &Path,
    folder: Option<&std::sync::Arc<super::proof_files::records::Locked>>,
    journal: Option<&continuous::Journal<'_>>,
) -> Result<(Bundle, sessions::ExecutionPin)> {
    let pg = &session.pool;
    ensure!(
        objects.is_absolute() && backup.is_absolute() && objects != backup,
        "invalid_backup_destination"
    );
    ensure_supported_disk(backup)?;
    let started = tokio::time::Instant::now();
    let mut pin = sessions::ExecutionPin::acquire(pg, owner.id()).await?;
    let bundle = tokio::time::timeout(
        Duration::from_millis(BACKUP_WINDOW_MS as u64),
        async {
            if journal.is_some() || folder.is_some_and(|dir| dir.lifecycle.is_some()) {
                // Both publishers retain a physical GC fence, independently of
                // the operator's durable freeze, deadline and promotion CAS.
                ensure!(folder.is_some_and(|dir| dir.object_pin.is_some()), "archive_gc_pin_missing");
                read(pin.pin_snapshot().await?, owner).await
            } else {
                // A standalone export has no GC pin. Keep the writer barrier.
                let mut tx = pin.read().await?;
                let bundle = read(&mut tx, owner).await?;
                tx.commit().await?;
                Ok(bundle)
            }
        },
    )
    .await
    .context("backup_window_expired")??;
    if journal.is_some_and(continuous::Journal::stopping) {
        pin.release().await?;
        return Err(continuous::StagingStopped.into());
    }
    let captured = tokio::time::Instant::now();
    let owner = owner.clone();
    let bundle = tokio::task::spawn_blocking(move || {
        bundle.validate(&owner)?;
        Ok::<_, anyhow::Error>(bundle)
    }).await??;
    if journal.is_some_and(continuous::Journal::stopping) {
        pin.release().await?;
        return Err(continuous::StagingStopped.into());
    }
    sessions::verify_temporary(pg, &bundle.execution).await?;
    let verified = tokio::time::Instant::now();
    if journal.is_some_and(continuous::Journal::stopping) {
        pin.release().await?;
        return Err(continuous::StagingStopped.into());
    }
    objects::copy_held(&bundle.execution, objects, &backup.join("workflow-objects"), folder).await?;
    tracing::info!(
        snapshot_ms = (captured - started).as_millis() as u64,
        rehearsal_ms = (verified - captured).as_millis() as u64,
        objects_ms = verified.elapsed().as_millis() as u64,
        "execution archive capture checked"
    );
    Ok((bundle, pin))
}

async fn install(conn: &mut PgConnection, owner: &Owner, bundle: &Bundle) -> Result<()> {
    crate::session_store::connection::require_revision(conn).await?;
    sessions::lock(conn, owner.id()).await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.session_stores WHERE store_id=$1)")
            .bind(owner.id())
            .fetch_one(&mut *conn)
            .await?;
    for c in &bundle.candidates {
        if !exists {
            // Candidate IDs are global. A collision, even with identical
            // bytes, must not attach an unrelated namespace's publication.
            ensure!(insert_candidate(conn, c).await?, "cold_candidate_conflict");
        }
        let actual = capture_candidate_on(conn, &c.candidate_id).await?;
        ensure!(
            serde_json::to_vec(&actual)? == serde_json::to_vec(c)?,
            StorageError::Integrity
        );
    }
    sessions::restore_locked(conn, &bundle.execution, false).await?;
    owner.check_access(conn, &bundle.execution).await
}

/// Single-image fault injection. Production recovery requires the chain and
/// the independent live authority witness before entering restore_verified.
#[cfg(test)]
pub(crate) async fn restore(
    pg: &PgPool,
    owner: &Owner,
    expected_sha256: &str,
    bytes: &[u8],
    backup: &Path,
    objects: &Path,
) -> Result<()> {
    ensure!(sha256_hex(bytes) == expected_sha256, "cold_digest_mismatch");
    let bundle: Bundle = serde_json::from_slice(bytes)?;
    restore_verified(pg, owner, bundle, backup, objects).await
}

/// Atomically install an empty namespace or confirm an exact retry. Staged
/// content-addressed files cannot become reachable before the database commit.
async fn restore_verified(
    pg: &PgPool,
    owner: &Owner,
    mut bundle: Bundle,
    backup: &Path,
    objects: &Path,
) -> Result<()> {
    ensure!(
        objects.is_absolute() && backup.is_absolute() && objects != backup,
        "invalid_restore_destination"
    );
    bundle.validate(owner)?;
    crate::session_store::connection::require_revision(&mut *pg.acquire().await?).await?;
    sessions::verify_temporary(pg, &bundle.execution).await?;
    prepare_objects(objects).await?;
    objects::copy(&bundle.execution, &backup.join("workflow-objects"), objects).await?;
    let mut tx = pg.begin().await?;
    sqlx::query("SET LOCAL synchronous_commit=on")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL search_path = pg_catalog, public, pg_temp")
        .execute(&mut *tx)
        .await?;
    // A verified event export is a derivative of the acceptance, its
    // immutable bodies and proofs. Its absolute path is meaningful on
    // the source machine only. Verify the signed original above, retain
    // every acceptance identity, and make the target re-export locally.
    // Retry must match this same image; an existing live owner that has
    // since advanced cannot be overwritten by a repeated cold install.
    let exports=bundle.execution.tables.get_mut("review_storage_event_archives")
        .context("missing_archive_inventory")?;
    for row in exports.iter_mut().filter(|row| !row["verified_at_ms"].is_null()) {
        for column in ["archive_path","manifest_hash","verified_at_ms"] {
            row[column]=serde_json::Value::Null;
        }
        row["next_attempt_ms"]=0.into();
    }
    exports.sort_by_cached_key(|row|row.to_string());
    install(&mut tx, owner, &bundle).await?;
    tx.commit().await?;
    Ok(())
}
