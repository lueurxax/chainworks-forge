//! Native review history storage. SQLite owns public acceptance; PostgreSQL
//! owns immutable prepared history, and is never contacted under DbWriter.
pub mod backend;
pub mod bodies;
pub mod body_cache;
pub mod candidates;
pub mod cleanup;
pub mod decisions;
pub mod legacy;
pub mod recovery;
pub mod routes;
pub mod search;
pub mod validation_prefetch;

pub use backend::{
    backend_for, backend_for_conn, backend_is_production_verified,
    backend_is_production_verified_conn, initialize_backend, install_backend,
    install_verified_backend, is_fixture_backend, verify_backend,
};
pub use candidates::{Manifest, PreparedCandidate};
pub use routes::{freeze_route, route, set_route, Route};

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

pub const SQLITE_BACKEND: &str = "sqlite_indexed_v1";
pub const POSTGRES_BACKEND: &str = "postgresql_v1";
pub const REMOTE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);
pub const CANDIDATE_LEASE_MS: i64 = 60_000;

pub(crate) async fn bounded<T>(
    f: impl std::future::Future<Output = Result<T, sqlx::Error>>,
) -> anyhow::Result<T> {
    tokio::time::timeout(REMOTE_DEADLINE, f)
        .await
        .map_err(|_| StorageError::Unavailable)?
        .map_err(|_| StorageError::Unavailable.into())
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
