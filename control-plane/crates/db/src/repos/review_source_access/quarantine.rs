//! Reject every source operation in a quarantined execution namespace.
use sqlx::{PgConnection, PgPool};

use super::AccessError;

pub const UNCONFINED_PROVIDER_SOURCE_CONFLICT: &str = "unconfined_provider_source_conflict";
const QUARANTINED: &str = "SELECT EXISTS(SELECT 1 FROM review_source_quarantine)";

pub async fn store_quarantined(pool: &PgPool) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(QUARANTINED).fetch_one(pool).await?)
}

pub(crate) async fn require_source_production(conn: &mut PgConnection) -> anyhow::Result<()> {
    if sqlx::query_scalar(QUARANTINED).fetch_one(conn).await? {
        return Err(AccessError::UnconfinedProviderConflict.into());
    }
    Ok(())
}
