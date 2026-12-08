//! Persistent SQLite session registry (`sqlx` 0.7).
//!
//! All list queries use keyset pagination (`WHERE state != 'closed' AND
//! session_id > ?1 ORDER BY session_id ASC LIMIT ?2`) backed by
//! `idx_sessions_state_id` — O(log N + limit), never `OFFSET`.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use protocol::{RecordingStatus, RecordingSummary, SessionId};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedRecording {
    pub session_id: SessionId,
    pub name: Option<String>,
    pub workspace: String,
    pub cast_path: String,
    pub status: RecordingStatus,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub max_cols: u16,
    pub max_rows: u16,
    pub size_bytes: u64,
    pub duration_ms: u64,
    pub created_at_ms: u64,
    pub ended_at_ms: Option<u64>,
}

impl PersistedRecording {
    pub fn to_summary(&self) -> RecordingSummary {
        RecordingSummary {
            session_id: self.session_id.clone(),
            name: self.name.clone(),
            workspace: self.workspace.clone(),
            status: self.status,
            initial_cols: self.initial_cols,
            initial_rows: self.initial_rows,
            max_cols: self.max_cols,
            max_rows: self.max_rows,
            size_bytes: self.size_bytes,
            duration_ms: self.duration_ms,
            created_at_ms: self.created_at_ms,
            ended_at_ms: self.ended_at_ms,
            truncated: self.status == RecordingStatus::Truncated,
        }
    }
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
        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS recordings (
                session_id    TEXT PRIMARY KEY,
                name          TEXT,
                workspace     TEXT NOT NULL,
                cast_path     TEXT NOT NULL,
                status        TEXT NOT NULL,
                initial_cols  INTEGER NOT NULL,
                initial_rows  INTEGER NOT NULL,
                max_cols      INTEGER NOT NULL,
                max_rows      INTEGER NOT NULL,
                size_bytes    INTEGER NOT NULL,
                duration_ms   INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                ended_at_ms   INTEGER
            );
            ",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_recordings_status_id ON recordings (status, session_id);",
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

    pub async fn insert_recording(&self, row: &PersistedRecording) -> Result<(), sqlx::Error> {
        tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query(
                r"
                INSERT INTO recordings
                    (session_id, name, workspace, cast_path, status,
                     initial_cols, initial_rows, max_cols, max_rows,
                     size_bytes, duration_ms, created_at_ms, ended_at_ms)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13);
                ",
            )
            .bind(row.session_id.as_str())
            .bind(row.name.as_deref())
            .bind(&row.workspace)
            .bind(&row.cast_path)
            .bind(row.status.as_str())
            .bind(i64::from(row.initial_cols))
            .bind(i64::from(row.initial_rows))
            .bind(i64::from(row.max_cols))
            .bind(i64::from(row.max_rows))
            .bind(i64::try_from(row.size_bytes).unwrap_or(i64::MAX))
            .bind(i64::try_from(row.duration_ms).unwrap_or(i64::MAX))
            .bind(i64::try_from(row.created_at_ms).unwrap_or(i64::MAX))
            .bind(
                row.ended_at_ms
                    .map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
            )
            .execute(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finalize_recording(
        &self,
        id: &SessionId,
        status: RecordingStatus,
        max_cols: u16,
        max_rows: u16,
        size_bytes: u64,
        duration_ms: u64,
        ended_at_ms: i64,
    ) -> Result<(), sqlx::Error> {
        tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query(
                r"
                UPDATE recordings
                SET status = ?1, max_cols = ?2, max_rows = ?3,
                    size_bytes = ?4, duration_ms = ?5, ended_at_ms = ?6
                WHERE session_id = ?7;
                ",
            )
            .bind(status.as_str())
            .bind(i64::from(max_cols))
            .bind(i64::from(max_rows))
            .bind(i64::try_from(size_bytes).unwrap_or(i64::MAX))
            .bind(i64::try_from(duration_ms).unwrap_or(i64::MAX))
            .bind(ended_at_ms)
            .bind(id.as_str())
            .execute(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
        Ok(())
    }

    /// Startup reconciliation for recordings left in `recording` state after an unclean shutdown.
    pub async fn reconcile_stale_recordings(
        &self,
        ended_at_ms: i64,
    ) -> Result<Vec<(SessionId, String)>, sqlx::Error> {
        let rows = tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query(
                "SELECT session_id, cast_path FROM recordings WHERE status = 'recording' LIMIT 1000;",
            )
            .fetch_all(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;

        let mut stale = Vec::with_capacity(rows.len());
        for r in rows {
            let sid: String = r.try_get("session_id")?;
            let path: String = r.try_get("cast_path")?;
            if let Ok(id) = SessionId::parse(&sid) {
                stale.push((id, path));
            }
        }
        if !stale.is_empty() {
            tokio::time::timeout(
                DB_OP_TIMEOUT,
                sqlx::query(
                    "UPDATE recordings SET status = 'completed', ended_at_ms = ?1 WHERE status = 'recording';",
                )
                .bind(ended_at_ms)
                .execute(&self.pool),
            )
            .await
            .map_err(|_| sqlx::Error::PoolTimedOut)??;
        }
        Ok(stale)
    }

    pub async fn update_recording_size(
        &self,
        id: &SessionId,
        size_bytes: u64,
    ) -> Result<(), sqlx::Error> {
        tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query("UPDATE recordings SET size_bytes = ?1 WHERE session_id = ?2;")
                .bind(i64::try_from(size_bytes).unwrap_or(i64::MAX))
                .bind(id.as_str())
                .execute(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
        Ok(())
    }

    pub async fn get_recording(
        &self,
        id: &SessionId,
    ) -> Result<Option<PersistedRecording>, sqlx::Error> {
        let row = tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query(
                r"
                SELECT session_id, name, workspace, cast_path, status,
                       initial_cols, initial_rows, max_cols, max_rows,
                       size_bytes, duration_ms, created_at_ms, ended_at_ms
                FROM recordings
                WHERE session_id = ?1;
                ",
            )
            .bind(id.as_str())
            .fetch_optional(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;

        row.as_ref().map(decode_recording_row).transpose()
    }

    /// Reverse-chronological keyset pagination using `UUIDv7` `session_id` primary key.
    /// Complexity: O(log N + limit).
    pub async fn list_recordings_page(
        &self,
        before: Option<&SessionId>,
        limit: usize,
    ) -> Result<Vec<PersistedRecording>, sqlx::Error> {
        let limit_i64 = i64::try_from(limit.clamp(1, crate::registry::MAX_PAGE)).unwrap_or(200);
        let rows = if let Some(cursor) = before {
            tokio::time::timeout(
                DB_OP_TIMEOUT,
                sqlx::query(
                    r"
                    SELECT session_id, name, workspace, cast_path, status,
                           initial_cols, initial_rows, max_cols, max_rows,
                           size_bytes, duration_ms, created_at_ms, ended_at_ms
                    FROM recordings
                    WHERE session_id < ?1
                    ORDER BY session_id DESC
                    LIMIT ?2;
                    ",
                )
                .bind(cursor.as_str())
                .bind(limit_i64)
                .fetch_all(&self.pool),
            )
            .await
            .map_err(|_| sqlx::Error::PoolTimedOut)??
        } else {
            tokio::time::timeout(
                DB_OP_TIMEOUT,
                sqlx::query(
                    r"
                    SELECT session_id, name, workspace, cast_path, status,
                           initial_cols, initial_rows, max_cols, max_rows,
                           size_bytes, duration_ms, created_at_ms, ended_at_ms
                    FROM recordings
                    ORDER BY session_id DESC
                    LIMIT ?1;
                    ",
                )
                .bind(limit_i64)
                .fetch_all(&self.pool),
            )
            .await
            .map_err(|_| sqlx::Error::PoolTimedOut)??
        };

        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            if let Ok(rec) = decode_recording_row(r) {
                out.push(rec);
            }
        }
        Ok(out)
    }

    pub async fn delete_recording(&self, id: &SessionId) -> Result<Option<String>, sqlx::Error> {
        let existing = self.get_recording(id).await?;
        let Some(rec) = existing else {
            return Ok(None);
        };
        tokio::time::timeout(
            DB_OP_TIMEOUT,
            sqlx::query("DELETE FROM recordings WHERE session_id = ?1;")
                .bind(id.as_str())
                .execute(&self.pool),
        )
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
        Ok(Some(rec.cast_path))
    }
}

fn decode_recording_row(r: &sqlx::sqlite::SqliteRow) -> Result<PersistedRecording, sqlx::Error> {
    let sid: String = r.try_get("session_id")?;
    let session_id = SessionId::parse(&sid)
        .map_err(|e| sqlx::Error::Decode(Box::new(std::io::Error::other(e.to_string()))))?;
    let status_raw: String = r.try_get("status")?;
    let initial_cols: i64 = r.try_get("initial_cols")?;
    let initial_rows: i64 = r.try_get("initial_rows")?;
    let max_cols: i64 = r.try_get("max_cols")?;
    let max_rows: i64 = r.try_get("max_rows")?;
    let size_bytes: i64 = r.try_get("size_bytes")?;
    let duration_ms: i64 = r.try_get("duration_ms")?;
    let created_at_ms: i64 = r.try_get("created_at_ms")?;
    let ended_at_ms: Option<i64> = r.try_get("ended_at_ms")?;

    Ok(PersistedRecording {
        session_id,
        name: r.try_get("name")?,
        workspace: r.try_get("workspace")?,
        cast_path: r.try_get("cast_path")?,
        status: RecordingStatus::parse(&status_raw),
        initial_cols: u16::try_from(initial_cols).unwrap_or(120),
        initial_rows: u16::try_from(initial_rows).unwrap_or(40),
        max_cols: u16::try_from(max_cols).unwrap_or(120),
        max_rows: u16::try_from(max_rows).unwrap_or(40),
        size_bytes: u64::try_from(size_bytes).unwrap_or(0),
        duration_ms: u64::try_from(duration_ms).unwrap_or(0),
        created_at_ms: u64::try_from(created_at_ms).unwrap_or(0),
        ended_at_ms: ended_at_ms.and_then(|v| u64::try_from(v).ok()),
    })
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
