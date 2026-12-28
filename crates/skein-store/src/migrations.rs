//! Versioned, checksum-verified SQLite migrations.

use std::collections::HashMap;
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use skein_types::{SkeinError, SkeinResult};

pub const CURRENT_SCHEMA_VERSION: u32 = 10;

struct Migration {
    version: u32,
    name: &'static str,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "init",
        sql: include_str!("../migrations/0001_init.sql"),
    },
    Migration {
        version: 2,
        name: "ssh_core",
        sql: include_str!("../migrations/0002_ssh_core.sql"),
    },
    Migration {
        version: 3,
        name: "control_plane",
        sql: include_str!("../migrations/0003_control_plane.sql"),
    },
    Migration {
        version: 4,
        name: "network",
        sql: include_str!("../migrations/0004_network.sql"),
    },
    Migration {
        version: 5,
        name: "forward",
        sql: include_str!("../migrations/0005_forward.sql"),
    },
    Migration {
        version: 6,
        name: "network_failover",
        sql: include_str!("../migrations/0006_network_failover.sql"),
    },
    Migration {
        version: 7,
        name: "sessions",
        sql: include_str!("../migrations/0007_sessions.sql"),
    },
    Migration {
        version: 8,
        name: "service_target_binding",
        sql: include_str!("../migrations/0008_service_target_binding.sql"),
    },
    Migration {
        version: 9,
        name: "network_service_proxies",
        sql: include_str!("../migrations/0009_network_service_proxies.sql"),
    },
    Migration {
        version: 10,
        name: "forward_traffic",
        sql: include_str!("../migrations/0010_forward_traffic.sql"),
    },
];

pub fn configure_connection(connection: &Connection) -> SkeinResult<()> {
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(|error| db_error("set busy_timeout", error))?;
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;",
        )
        .map_err(|error| db_error("configure connection", error))?;
    Ok(())
}

pub fn migrate(connection: &mut Connection) -> SkeinResult<()> {
    configure_connection(connection)?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                checksum TEXT NOT NULL,
                applied_at TEXT NOT NULL
            );",
        )
        .map_err(|error| db_error("create schema_migrations", error))?;

    let applied = load_applied(connection)?;
    let mut latest = 0_u32;
    for migration in MIGRATIONS {
        let checksum = sha256_hex(migration.sql);
        if let Some((stored_name, stored_checksum)) = applied.get(&migration.version) {
            if stored_name != migration.name || stored_checksum != &checksum {
                return Err(SkeinError::internal(format!(
                    "migration {} checksum mismatch; database was created by an incompatible build",
                    migration.version
                )));
            }
            latest = latest.max(migration.version);
            continue;
        }

        let transaction = connection
            .transaction()
            .map_err(|error| db_error("begin migration", error))?;
        transaction
            .execute_batch(migration.sql)
            .map_err(|error| db_error("apply migration", error))?;
        transaction
            .execute(
                "INSERT INTO schema_migrations (version, name, checksum, applied_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    migration.version,
                    migration.name,
                    checksum,
                    Utc::now().to_rfc3339()
                ],
            )
            .map_err(|error| db_error("record migration", error))?;
        transaction
            .pragma_update(None, "user_version", migration.version)
            .map_err(|error| db_error("update user_version", error))?;
        transaction
            .commit()
            .map_err(|error| db_error("commit migration", error))?;
        latest = latest.max(migration.version);
    }

    if latest != CURRENT_SCHEMA_VERSION {
        return Err(SkeinError::internal(format!(
            "database schema version {latest} does not match supported version {CURRENT_SCHEMA_VERSION}"
        )));
    }
    Ok(())
}

fn load_applied(connection: &Connection) -> SkeinResult<HashMap<u32, (String, String)>> {
    let mut statement = connection
        .prepare("SELECT version, name, checksum FROM schema_migrations ORDER BY version")
        .map_err(|error| db_error("prepare migration lookup", error))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, u32>(0)?,
                (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
            ))
        })
        .map_err(|error| db_error("query migrations", error))?;
    let mut applied = HashMap::new();
    for row in rows {
        let (version, value) = row.map_err(|error| db_error("read migration", error))?;
        applied.insert(version, value);
    }
    Ok(applied)
}

pub(crate) fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

pub(crate) fn db_error(context: &str, error: rusqlite::Error) -> SkeinError {
    SkeinError::internal(format!("database error while {context}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_v8_network_config_to_v9_with_empty_proxy_allowlist() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure_connection(&connection).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE schema_migrations (
                    version INTEGER PRIMARY KEY NOT NULL,
                    name TEXT NOT NULL,
                    checksum TEXT NOT NULL,
                    applied_at TEXT NOT NULL
                );",
            )
            .unwrap();
        for migration in &MIGRATIONS[..8] {
            connection.execute_batch(migration.sql).unwrap();
            connection
                .execute(
                    "INSERT INTO schema_migrations (version, name, checksum, applied_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        migration.version,
                        migration.name,
                        sha256_hex(migration.sql),
                        Utc::now().to_rfc3339()
                    ],
                )
                .unwrap();
            connection
                .pragma_update(None, "user_version", migration.version)
                .unwrap();
        }
        connection
            .execute(
                "INSERT INTO network_configs
                    (id, network_id, node_name, coordination_url, direct_mode,
                     enable_tun, auto_connect, updated_at)
                 VALUES (1, 'net_00000000000000000000000000000001', 'legacy-node',
                         'quic://coordinator.example:4433', 'auto', 1, 0,
                         '2026-12-26T00:00:00Z')",
                [],
            )
            .unwrap();

        migrate(&mut connection).unwrap();

        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        let proxies: String = connection
            .query_row(
                "SELECT service_proxies_json FROM network_configs WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        assert_eq!(proxies, "[]");
    }
}
