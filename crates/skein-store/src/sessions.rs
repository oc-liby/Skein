//! Durable session checkpoints used to reconnect active PTY sessions after a
//! daemon crash. Secrets and terminal output never enter this table.

use chrono::{DateTime, Utc};
use rusqlite::params;
use skein_types::{HostId, SessionId, SkeinError, SkeinResult};

use crate::sqlite::{SqliteStore, format_timestamp, parse_timestamp};

#[derive(Debug, Clone)]
pub struct StoredSession {
    pub id: SessionId,
    pub host_id: HostId,
    pub term: String,
    pub cols: u16,
    pub rows: u16,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub encoding: String,
    pub output_buffer_bytes: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl SqliteStore {
    pub fn upsert_session_checkpoint(&self, checkpoint: &StoredSession) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        connection
            .execute(
                "INSERT INTO sessions
                    (id, host_id, term, cols, rows, pixel_width, pixel_height, encoding,
                     output_buffer_bytes, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    host_id = excluded.host_id,
                    term = excluded.term,
                    cols = excluded.cols,
                    rows = excluded.rows,
                    pixel_width = excluded.pixel_width,
                    pixel_height = excluded.pixel_height,
                    encoding = excluded.encoding,
                    output_buffer_bytes = excluded.output_buffer_bytes,
                    updated_at = excluded.updated_at",
                params![
                    checkpoint.id.as_str(),
                    checkpoint.host_id.as_str(),
                    checkpoint.term,
                    i64::from(checkpoint.cols),
                    i64::from(checkpoint.rows),
                    i64::from(checkpoint.pixel_width),
                    i64::from(checkpoint.pixel_height),
                    checkpoint.encoding,
                    i64::from(checkpoint.output_buffer_bytes),
                    format_timestamp(checkpoint.created_at),
                    format_timestamp(checkpoint.updated_at),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("save session checkpoint: {error}")))?;
        Ok(())
    }

    pub fn update_session_checkpoint_size(
        &self,
        id: &SessionId,
        cols: u16,
        rows: u16,
        pixel_width: u32,
        pixel_height: u32,
    ) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        connection
            .execute(
                "UPDATE sessions
                 SET cols = ?1, rows = ?2, pixel_width = ?3, pixel_height = ?4, updated_at = ?5
                 WHERE id = ?6",
                params![
                    i64::from(cols),
                    i64::from(rows),
                    i64::from(pixel_width),
                    i64::from(pixel_height),
                    format_timestamp(Utc::now()),
                    id.as_str(),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("update session checkpoint: {error}")))?;
        Ok(())
    }

    pub fn list_session_checkpoints(&self) -> SkeinResult<Vec<StoredSession>> {
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id, host_id, term, cols, rows, pixel_width, pixel_height,
                        encoding, output_buffer_bytes, created_at, updated_at
                 FROM sessions
                 ORDER BY created_at, id",
            )
            .map_err(|error| {
                SkeinError::internal(format!("prepare session checkpoint list: {error}"))
            })?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                ))
            })
            .map_err(|error| SkeinError::internal(format!("query session checkpoints: {error}")))?;
        let mut checkpoints = Vec::new();
        for row in rows {
            let (
                id,
                host_id,
                term,
                cols,
                rows,
                pixel_width,
                pixel_height,
                encoding,
                output_buffer_bytes,
                created_at,
                updated_at,
            ) = row.map_err(|error| {
                SkeinError::internal(format!("read session checkpoint: {error}"))
            })?;
            checkpoints.push(StoredSession {
                id: SessionId::parse(&id)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                host_id: HostId::parse(&host_id)
                    .map_err(|error| SkeinError::internal(error.to_string()))?,
                term,
                cols: u16::try_from(cols).map_err(|_| {
                    SkeinError::internal(format!("invalid stored session cols: {cols}"))
                })?,
                rows: u16::try_from(rows).map_err(|_| {
                    SkeinError::internal(format!("invalid stored session rows: {rows}"))
                })?,
                pixel_width: u32::try_from(pixel_width).map_err(|_| {
                    SkeinError::internal(format!(
                        "invalid stored session pixel_width: {pixel_width}"
                    ))
                })?,
                pixel_height: u32::try_from(pixel_height).map_err(|_| {
                    SkeinError::internal(format!(
                        "invalid stored session pixel_height: {pixel_height}"
                    ))
                })?,
                encoding,
                output_buffer_bytes: u32::try_from(output_buffer_bytes).map_err(|_| {
                    SkeinError::internal(format!(
                        "invalid stored session output_buffer_bytes: {output_buffer_bytes}"
                    ))
                })?,
                created_at: parse_timestamp("session created_at", &created_at)?,
                updated_at: parse_timestamp("session updated_at", &updated_at)?,
            });
        }
        Ok(checkpoints)
    }

    pub fn delete_session_checkpoint(&self, id: &SessionId) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        connection
            .execute("DELETE FROM sessions WHERE id = ?1", params![id.as_str()])
            .map_err(|error| SkeinError::internal(format!("delete session checkpoint: {error}")))?;
        Ok(())
    }
}
