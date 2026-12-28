use super::*;
use crate::{
    review_storage::StorageError,
    writer::{QueuedTransactionAborted, QueuedTransactionDeadline},
};
use anyhow::Error;

#[test]
fn only_an_unanswered_check_is_unfinished() {
    let context = "review_source_access.admit_release";
    for error in [
        Error::new(StorageError::Unavailable),
        Error::new(QueuedTransactionDeadline::BeforeBegin { context }),
        Error::new(QueuedTransactionAborted::BeforeBegin { context }),
        Error::new(QueuedTransactionAborted::NotCommitted { context, outcome: "write_failed" }),
        Error::new(QueuedTransactionAborted::Rejected { context, reason: "shutdown_admission_denied" }),
        Error::new(sqlx::Error::PoolTimedOut),
        Error::new(sqlx::Error::PoolClosed),
        Error::new(sqlx::Error::Io(std::io::ErrorKind::ConnectionReset.into())),
    ] {
        assert!(unfinished_check(&error).is_some(), "{error:#}");
        assert!(unfinished_check(&error.context("outer")).is_some());
    }
    for error in [
        Error::new(AccessError::NotFound),
        Error::new(AccessError::UnconfinedProviderConflict),
        Error::new(AccessError::PolicyConflict),
        Error::new(AccessError::InvalidPolicy),
        Error::new(AccessError::StaleAuthorization),
        Error::new(AccessError::IntegrityMismatch),
        Error::new(StorageError::Missing),
        Error::new(StorageError::Integrity),
        Error::new(StorageError::RouteChanged),
        Error::new(StorageError::CandidateExpired),
        Error::new(sqlx::Error::RowNotFound),
        // The words alone are never enough.
        anyhow::anyhow!("storage_unavailable"),
        anyhow::anyhow!("DbWriter queued transaction {context} worker dropped before begin"),
    ] {
        assert!(unfinished_check(&error).is_none(), "{error:#}");
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn postgres_answers_and_silences_are_told_apart() -> Result<()> {
    let pool = crate::pg_fixture::open("").await?;
    let raised = |code: &str| format!("DO $$ BEGIN RAISE EXCEPTION 'review_secret' USING ERRCODE='{code}'; END $$");
    for (sql, class) in [
        ("SET statement_timeout=50; SELECT pg_sleep(5)".to_owned(), Some("cancelled")),
        ("SELECT pg_terminate_backend(pg_backend_pid())".to_owned(), Some("database")),
        (raised("55P03"), Some("database")),
        (raised("53300"), Some("database")),
        (raised("40001"), Some("serialization")),
        (raised("P0001"), None),
        (raised("23505"), None),
        ("SELECT missing_column FROM public.session_stores".to_owned(), None),
    ] {
        let mut conn = pool.acquire().await?.detach();
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
            .execute(&mut conn)
            .await
            .expect_err("the statement must fail");
        assert_eq!(unfinished_check(&error.into()), class, "{sql}");
    }
    Ok(())
}
