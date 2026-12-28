//! Read-only, secret-free SQLite diagnostics snapshot.

use rusqlite::Connection;
use skein_types::{DatabaseDiagnostics, SkeinError, SkeinResult};

use crate::CURRENT_SCHEMA_VERSION;
use crate::sqlite::SqliteStore;

impl SqliteStore {
    pub fn database_diagnostics(&self, redacted_path: &str) -> SkeinResult<DatabaseDiagnostics> {
        let connection = self.lock_connection()?;
        let schema_version: u32 = pragma_u64(&connection, "user_version")? as u32;
        let journal_mode: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .map_err(|error| SkeinError::internal(format!("read journal mode: {error}")))?;
        let foreign_keys = pragma_u64(&connection, "foreign_keys")? != 0;
        let page_count = pragma_u64(&connection, "page_count")?;
        let page_size = pragma_u64(&connection, "page_size")?;
        Ok(DatabaseDiagnostics {
            path: redacted_path.to_owned(),
            ok: schema_version == CURRENT_SCHEMA_VERSION,
            schema_version,
            journal_mode,
            foreign_keys,
            size_bytes: page_count.saturating_mul(page_size),
            hosts: count_table(&connection, "hosts")?,
            groups: count_table(&connection, "groups")?,
            credentials: count_table(&connection, "credentials")?,
            operations_total: count_table(&connection, "operations")?,
            operations_running: count_where(
                &connection,
                "operations",
                "status IN ('queued', 'running')",
            )?,
            events_total: count_table(&connection, "event_log")?,
            audit_total: count_table(&connection, "audit_log")?,
            idempotency_records: count_table(&connection, "idempotency_records")?,
        })
    }
}

fn pragma_u64(connection: &Connection, pragma: &str) -> SkeinResult<u64> {
    connection
        .query_row(&format!("PRAGMA {pragma}"), [], |row| row.get::<_, i64>(0))
        .map(|value| value.max(0) as u64)
        .map_err(|error| SkeinError::internal(format!("read PRAGMA {pragma}: {error}")))
}

fn count_table(connection: &Connection, table: &str) -> SkeinResult<u64> {
    connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get::<_, i64>(0)
        })
        .map(|value| value.max(0) as u64)
        .map_err(|error| SkeinError::internal(format!("count {table}: {error}")))
}

fn count_where(connection: &Connection, table: &str, condition: &str) -> SkeinResult<u64> {
    connection
        .query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE {condition}"),
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|value| value.max(0) as u64)
        .map_err(|error| SkeinError::internal(format!("count {table} rows: {error}")))
}
