//! Persistent SQLite session registry (`sqlx` 0.7).
//!
//! All list queries use keyset pagination (`WHERE state != 'closed' AND
//! session_id > ?1 ORDER BY session_id ASC LIMIT ?2`) backed by
//! `idx_sessions_state_id` — O(log N + limit), never `OFFSET`.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use protocol::SessionId;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};

use crate::registry::SessionState;

const MAX_CONNECTIONS: u32 = 8;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const DB_OP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct SessionDb {
    pool: SqlitePool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedSession {
    pub session_id: SessionId,
    pub name: Option<String>,
    pub workspace: String,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub state: SessionState,
    pub created_at_ms: i64,
}

impl SessionDb {
    /// Opens (creating if missing) the SQLite file in WAL mode and runs schema init.
    pub async fn open(path: &Path) -> Result<Self, sqlx::Error> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(BUSY_TIMEOUT);
        let pool = SqlitePoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .acquire_timeout(BUSY_TIMEOUT)
            .connect_with(opts)
            .await?;

        let db = Self { pool };
        db.init_schema().await?;
        Ok(db)
    }

    async fn init_schema(&self) -> Result<(), sqlx::Error> {
        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS sessions (
                session_id   TEXT PRIMARY KEY,
                name         TEXT,
                workspace    TEXT NOT NULL,
                initial_cols INTEGER NOT NULL,
                initial_rows INTEGER NOT NULL,
                state        TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                closed_at_ms  INTEGER
            );
            ",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_sessions_state_id ON sessions (state, session_id);",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn insert_session(&self, row: &PersistedSession) -> Result<(), sqlx::Error> {
        tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query(
                r"
                INSERT INTO sessions
                    (session_id, name, workspace, initial_cols, initial_rows, state, created_at_ms)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);
                ",
            )
            .bind(row.session_id.as_str())
            .bind(row.name.as_deref())
            .bind(&row.workspace)
            .bind(i64::from(row.initial_cols))
            .bind(i64::from(row.initial_rows))
            .bind(state_str(row.state))
            .bind(row.created_at_ms)
            .execute(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
        Ok(())
    }

    pub async fn set_state(&self, id: &SessionId, state: SessionState) -> Result<(), sqlx::Error> {
        tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query("UPDATE sessions SET state = ?1 WHERE session_id = ?2;")
                .bind(state_str(state))
                .bind(id.as_str())
                .execute(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
        Ok(())
    }

    pub async fn mark_closed(&self, id: &SessionId, closed_at_ms: i64) -> Result<(), sqlx::Error> {
        tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query(
                "UPDATE sessions SET state = 'closed', closed_at_ms = ?1 WHERE session_id = ?2;",
            )
            .bind(closed_at_ms)
            .bind(id.as_str())
            .execute(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
        Ok(())
    }

    /// Startup reconciliation: marks any non-closed rows from a previous run as
    /// closed. Returns how many rows were updated.
    pub async fn close_all_stale(&self, closed_at_ms: i64) -> Result<u64, sqlx::Error> {
        let res = tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query(
                "UPDATE sessions SET state = 'closed', closed_at_ms = ?1 WHERE state != 'closed';",
            )
            .bind(closed_at_ms)
            .execute(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
        Ok(res.rows_affected())
    }

    /// Keyset-paginated active sessions. O(log N + limit).
    pub async fn list_active_page(
        &self,
        after: Option<&SessionId>,
        limit: usize,
    ) -> Result<Vec<PersistedSession>, sqlx::Error> {
        let limit_i64 = i64::try_from(limit.clamp(1, crate::registry::MAX_PAGE)).unwrap_or(200);
        let cursor = after.map_or("", SessionId::as_str);
        let rows = tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query(
                r"
                SELECT session_id, name, workspace, initial_cols, initial_rows, state, created_at_ms
                FROM sessions
                WHERE state != 'closed' AND session_id > ?1
                ORDER BY session_id ASC
                LIMIT ?2;
                ",
            )
            .bind(cursor)
            .bind(limit_i64)
            .fetch_all(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let sid: String = r.try_get("session_id")?;
            let Ok(session_id) = SessionId::parse(&sid) else {
                continue;
            };
            let cols: i64 = r.try_get("initial_cols")?;
            let rows_i: i64 = r.try_get("initial_rows")?;
            let state_raw: String = r.try_get("state")?;
            out.push(PersistedSession {
                session_id,
                name: r.try_get("name")?,
                workspace: r.try_get("workspace")?,
                initial_cols: u16::try_from(cols).unwrap_or(120),
                initial_rows: u16::try_from(rows_i).unwrap_or(40),
                state: parse_state(&state_raw),
                created_at_ms: r.try_get("created_at_ms")?,
            });
        }
        Ok(out)
    }
}

const fn state_str(s: SessionState) -> &'static str {
    match s {
        SessionState::Starting => "starting",
        SessionState::Running => "running",
        SessionState::Closing => "closing",
    }
}

fn parse_state(s: &str) -> SessionState {
    match s {
        "starting" => SessionState::Starting,
        "closing" => SessionState::Closing,
        _ => SessionState::Running,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn inserts_paginates_and_reconciles() {
        let dir = std::env::temp_dir().join(format!("zc-db-{}", uuid::Uuid::now_v7().simple()));
        let db = SessionDb::open(&dir.join("test.db")).await.unwrap();

        for i in 1..=5u32 {
            let row = PersistedSession {
                session_id: SessionId::parse(&format!("{i:032x}")).unwrap(),
                name: Some(format!("s{i}")),
                workspace: "/tmp/w".into(),
                initial_cols: 120,
                initial_rows: 40,
                state: SessionState::Running,
                created_at_ms: i64::from(i),
            };
            db.insert_session(&row).await.unwrap();
        }
        let p1 = db.list_active_page(None, 3).await.unwrap();
        assert_eq!(p1.len(), 3);
        let p2 = db
            .list_active_page(Some(&p1[2].session_id), 3)
            .await
            .unwrap();
        assert_eq!(p2.len(), 2);
        assert_eq!(db.close_all_stale(99).await.unwrap(), 5);
        assert_eq!(db.list_active_page(None, 10).await.unwrap().len(), 0);

        let _ = std::fs::remove_dir_all(dir);
    }
}
