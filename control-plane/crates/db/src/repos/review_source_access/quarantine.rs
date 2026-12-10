//! A mixed historical store is served only for authorized reads. Every runtime
//! connection denies changes to source tables, including sources added by later
//! migrations. The small writable set supports derived read caches and receipts.
use sqlx::{SqliteConnection, SqlitePool};

use super::AccessError;

pub const UNCONFINED_PROVIDER_SOURCE_CONFLICT: &str = "unconfined_provider_source_conflict";
const QUARANTINED: &str = "SELECT EXISTS(SELECT 1 FROM review_source_quarantine)";

pub async fn store_quarantined(pool: &SqlitePool) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(QUARANTINED).fetch_one(pool).await?)
}

pub(crate) async fn require_source_production(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    if sqlx::query_scalar(QUARANTINED).fetch_one(conn).await? {
        return Err(AccessError::UnconfinedProviderConflict.into());
    }
    Ok(())
}

pub(crate) async fn install_history_read_guards(
    conn: &mut SqliteConnection,
) -> Result<(), sqlx::Error> {
    if !sqlx::query_scalar::<_, bool>(QUARANTINED)
        .fetch_one(&mut *conn)
        .await?
    {
        return Ok(());
    }

    // The durable quarantine marker is immutable to these connections. TEMP
    // triggers cover every runtime connection without blocking a future schema
    // migration, which uses its own preflight pool before service begins.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_list WHERE schema='main' AND type='table' AND name NOT GLOB 'sqlite_*'"
    ).fetch_all(&mut *conn).await?;
    let mut guards = String::new();
    for table in tables {
        // SQLite tables are discovered from the migrated schema. Quote names as
        // identifiers, including quotes that might appear in a later migration.
        let name = table.replace('"', "\"\"");
        for change in ["INSERT", "UPDATE", "DELETE"] {
            let when = match (table.as_str(), change) {
                (
                    "review_context_snapshots"
                    | "review_context_page_objects"
                    | "review_context_snapshot_pages"
                    | "review_context_snapshot_commitments"
                    | "review_context_page_admissions"
                    | "p086_receipt_access_audit"
                    | "audit_log",
                    "INSERT",
                )
                | ("review_context_unsealed_snapshots", "DELETE")
                | ("review_storage_search_snapshots", "INSERT" | "DELETE")
                | ("review_storage_reader_pins", _) => continue,
                ("review_source_release_admissions", "INSERT") => {
                    "WHEN json_extract(NEW.recipient_json,'$.kind') IS NOT 'principal'"
                }
                _ => "",
            };
            use std::fmt::Write;
            writeln!(&mut guards,
                "CREATE TEMP TRIGGER \"history_{change}_{name}\" BEFORE {change} ON main.\"{name}\" {when}
                 BEGIN SELECT RAISE(ABORT,'unconfined_provider_source_conflict'); END;"
            ).expect("writing to a String");
        }
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(guards.as_str()))
        .execute(conn)
        .await?;
    Ok(())
}
