//! PostgreSQL owns native publications, including their original receipts.
//! Body placement is independent of the publication transaction.
pub mod accepted_list;
pub mod backend;
pub mod bodies;
pub mod body_cache;
pub mod candidates;
pub mod cleanup;
pub mod decisions;
pub mod lifecycle;
pub mod local_normalization;
mod publication;
#[cfg(test)]
pub(crate) use publication::physical_pause as restore_pause;
pub mod recovery;
pub mod repair;
pub mod routes;
pub mod search;
pub mod validation_prefetch;

pub use backend::{
    backend_for, backend_for_conn, backend_is_production_verified,
    backend_is_production_verified_conn, initialize_backend, install_backend,
    install_verified_backend, is_fixture_backend, verify_backend,
};
pub use candidates::{Manifest, PreparedCandidate};
pub use routes::{route, Route};

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("storage_unavailable")]
    Unavailable,
    #[error("accepted_data_missing")]
    Missing,
    #[error("integrity_mismatch")]
    Integrity,
    #[error("review_storage_route_changed")]
    RouteChanged,
    #[error("review_storage_candidate_expired")]
    CandidateExpired,
}

pub const POSTGRES_BACKEND: &str = "postgresql_v1";
pub const REMOTE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);
pub const CANDIDATE_LEASE_MS: i64 = 60_000;

/// Only fixed classes leave the storage layer. Database errors can carry
/// query text, source names and protected values.
pub(crate) fn failure_class(error: &sqlx::Error) -> &'static str {
    match error {
        sqlx::Error::RowNotFound => "row_missing",
        sqlx::Error::PoolClosed => "pool_closed",
        sqlx::Error::PoolTimedOut => "pool_wait",
        sqlx::Error::Io(_) => "transport",
        sqlx::Error::Database(e) => match e.code().as_deref() {
            Some("40001") => "serialization",
            Some("40P01") => "deadlock",
            Some("57014") => "cancelled",
            Some("23505") => "duplicate",
            _ => "database",
        },
        _ => "other",
    }
}

/// PostgreSQL never answered the statement: the connection, the server, its
/// resources or a lock gave out. A rejected value or a raised rule is an answer.
pub(crate) fn unanswered(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Io(_)
        | sqlx::Error::PoolClosed
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::WorkerCrashed => true,
        sqlx::Error::Database(e) => e.code().is_some_and(|code| {
            // Connection, rollback, resource, operator and system classes.
            code == "55P03" || matches!(code.get(..2), Some("08" | "40" | "53" | "57" | "58"))
        }),
        _ => false,
    }
}

/// Names why an operation ended before PostgreSQL answered it. `None` means it
/// did answer, or that nobody recognized the error. The class is fixed text.
pub fn unanswered_reason(error: &anyhow::Error) -> Option<&'static str> {
    use crate::writer::{QueuedTransactionAborted, QueuedTransactionDeadline};
    if let Some(storage) = error.downcast_ref::<StorageError>() {
        return storage.retryable().then(|| storage.code());
    }
    if let Some(driver) = error.downcast_ref::<sqlx::Error>() {
        return unanswered(driver).then(|| failure_class(driver));
    }
    if error.is::<QueuedTransactionDeadline>() || error.is::<tokio::time::error::Elapsed>() {
        return Some("deadline");
    }
    error
        .is::<QueuedTransactionAborted>()
        .then_some("writer_aborted")
}

#[track_caller]
pub(crate) fn bounded<T>(
    f: impl std::future::Future<Output = Result<T, sqlx::Error>>,
) -> impl std::future::Future<Output = anyhow::Result<T>> {
    let caller = std::panic::Location::caller();
    async move {
        let start = std::time::Instant::now();
        let reason = match tokio::time::timeout(REMOTE_DEADLINE, f).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(error)) => failure_class(&error),
            Err(_) => "deadline",
        };
        let module = caller.file().rsplit('/').next().unwrap_or("unknown");
        tracing::warn!(target:"db::pool", module, line=caller.line(), reason,
            elapsed_ms=start.elapsed().as_millis() as u64, "storage operation failed");
        Err(StorageError::Unavailable.into())
    }
}

/// Placement is limited to review history; a per-run review-storage route does
/// not move arbitrary workflow outputs or release receipts to PostgreSQL.
pub fn is_review_output(name: &str) -> bool {
    name.starts_with("proposal_review_")
        || name.starts_with("review_item_decision")
        || name.starts_with("review_decision_")
        || matches!(
            name,
            "review_corpus_bundle_v2"
                | "score_lift_backlog"
                | "reviewer_scope_plan"
                | "proposal_fact_digest"
                | "review_item_decisions"
        )
}
impl StorageError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable => "storage_unavailable",
            Self::Missing => "accepted_data_missing",
            Self::Integrity => "integrity_mismatch",
            Self::RouteChanged => "review_storage_route_changed",
            Self::CandidateExpired => "review_storage_candidate_expired",
        }
    }
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Unavailable)
    }
}
