use anyhow::{Context, Result};
use chrono::Utc;
use sqlx::{Row, Sqlite, SqlitePool, Transaction};

use domain::idea::{Idea, IdeaStatus};
use domain::ids::IdeaId;

use crate::writer::begin_registered_immediate_transaction;

pub async fn insert(pool: &SqlitePool, idea: &Idea) -> Result<()> {
    let id = idea.id.to_string();
    let status = idea.status.to_string();
    let created_at = idea.created_at.to_rfc3339();
    let archived_at = idea.archived_at.map(|t| t.to_rfc3339());

    crate::execute_repository_write!(
        pool,
        "ideas.insert",
        sqlx::query(
        r#"
        INSERT INTO ideas (id, title, body, workspace_root_path, project_key, status, created_at, archived_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        "#,
    )
        .bind(id)
        .bind(&idea.title)
        .bind(&idea.body)
        .bind(&idea.workspace_root_path)
        .bind(&idea.project_key)
        .bind(status)
        .bind(created_at)
        .bind(archived_at)
    )
    .context("insert idea")?;
    Ok(())
}

pub async fn insert_tx(tx: &mut Transaction<'_, Sqlite>, idea: &Idea) -> Result<()> {
    let id = idea.id.to_string();
    let status = idea.status.to_string();
    let created_at = idea.created_at.to_rfc3339();
    let archived_at = idea.archived_at.map(|t| t.to_rfc3339());

    sqlx::query(
        r#"
        INSERT INTO ideas (id, title, body, workspace_root_path, project_key, status, created_at, archived_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        "#,
    )
    .bind(id)
    .bind(&idea.title)
    .bind(&idea.body)
    .bind(&idea.workspace_root_path)
    .bind(&idea.project_key)
    .bind(status)
    .bind(created_at)
    .bind(archived_at)
    .execute(&mut **tx)
    .await
    .context("insert idea")?;
    Ok(())
}

pub async fn find_by_id(pool: &SqlitePool, id: IdeaId) -> Result<Option<Idea>> {
    let id_str = id.to_string();
    let row = sqlx::query(
        r#"SELECT id, title, body, workspace_root_path, project_key, status, created_at, archived_at
           FROM ideas WHERE id = ?1"#,
    )
    .bind(id_str)
    .fetch_optional(pool)
    .await
    .context("find idea by id")?;

    row.map(parse_idea_row).transpose()
}

pub async fn find_by_id_tx(tx: &mut Transaction<'_, Sqlite>, id: IdeaId) -> Result<Option<Idea>> {
    let id_str = id.to_string();
    let row = sqlx::query(
        r#"SELECT id, title, body, workspace_root_path, project_key, status, created_at, archived_at
           FROM ideas WHERE id = ?1"#,
    )
    .bind(id_str)
    .fetch_optional(&mut **tx)
    .await
    .context("find idea by id")?;

    row.map(parse_idea_row).transpose()
}

pub async fn list(pool: &SqlitePool, include_archived: bool) -> Result<Vec<Idea>> {
    selected(&mut *pool.acquire().await?, None, include_archived).await
}

pub(super) async fn selected(
    conn: &mut sqlx::SqliteConnection,
    id: Option<IdeaId>,
    include_archived: bool,
) -> Result<Vec<Idea>> {
    let select = "SELECT id, title, body, workspace_root_path, project_key, status, created_at, archived_at FROM ideas";
    let mut query = sqlx::QueryBuilder::<Sqlite>::new(select);
    if let Some(id) = id {
        query.push(" WHERE id=").push_bind(id.to_string());
    } else if !include_archived {
        query.push(" WHERE status != 'archived'");
    }
    query.push(" ORDER BY created_at DESC");
    query
        .build()
        .fetch_all(conn)
        .await
        .context("read selected ideas")?
        .into_iter()
        .map(idea_row)
        .collect()
}

/// Keyset traversal on the ideas primary key. Payloads are read only after the
/// selected IDs have passed the captured principal's origin policy.
pub(super) async fn candidate_ids(
    conn: &mut sqlx::SqliteConnection,
    id: Option<IdeaId>,
    include_archived: bool,
    after: &str,
    limit: i64,
) -> Result<Vec<IdeaId>> {
    let mut query = sqlx::QueryBuilder::<Sqlite>::new("SELECT id FROM ideas WHERE id>");
    query.push_bind(after);
    if let Some(id) = id {
        query.push(" AND id=").push_bind(id.to_string());
    } else if !include_archived {
        query.push(" AND status<>'archived'");
    }
    query.push(" ORDER BY id LIMIT ").push_bind(limit);
    query
        .build_query_scalar::<String>()
        .fetch_all(conn)
        .await?
        .into_iter()
        .map(|value| Ok(value.parse()?))
        .collect()
}

pub(super) async fn captured_rows(
    conn: &mut sqlx::SqliteConnection,
    ids: &[IdeaId],
) -> Result<Vec<(String, i64, Idea)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query("SELECT rowid AS insertion_order,id,title,body,workspace_root_path,project_key,status,created_at,archived_at
        FROM ideas WHERE id IN (SELECT value FROM json_each(?))")
        .bind(serde_json::to_string(ids)?).fetch_all(conn).await?
        .into_iter().map(|row| Ok((row.try_get("created_at")?,row.try_get("insertion_order")?,idea_row(row)?))).collect()
}

fn idea_row(r: sqlx::sqlite::SqliteRow) -> Result<Idea> {
    parse_idea_row(r)
}

pub async fn update_status(pool: &SqlitePool, id: IdeaId, status: IdeaStatus) -> Result<()> {
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "ideas.update_status",
            crate::write_class::WriteLane::CriticalBarrier,
            "ideas.update_status",
        ),
        "ideas.update_status",
    )
    .await?;
    update_status_tx(&mut tx, id, status).await?;
    tx.commit().await.context("commit update idea status")?;
    Ok(())
}

pub async fn update_status_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: IdeaId,
    status: IdeaStatus,
) -> Result<()> {
    let id_str = id.to_string();
    let status_str = status.to_string();
    let archived_at: Option<String> = if matches!(status, IdeaStatus::Archived) {
        Some(Utc::now().to_rfc3339())
    } else {
        None
    };

    sqlx::query(
        r#"UPDATE ideas SET status = ?1, archived_at = COALESCE(?2, archived_at) WHERE id = ?3"#,
    )
    .bind(status_str)
    .bind(archived_at)
    .bind(id_str)
    .execute(&mut **tx)
    .await
    .context("update idea status")?;
    Ok(())
}

include!(concat!(env!("OUT_DIR"), "/record-adapters/ideas.rs"));
