//! Versioned, checksum-verified SQLite migrations.

use std::collections::HashMap;
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use skein_types::{SkeinError, SkeinResult};

pub const CURRENT_SCHEMA_VERSION: u32 = 12;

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
    Migration {
        version: 11,
        name: "network_mesh_groups",
        sql: include_str!("../migrations/0011_network_mesh_groups.sql"),
    },
    Migration {
        version: 12,
        name: "network_servers",
        sql: include_str!("../migrations/0012_network_servers.sql"),
    },
];

#[cfg(test)]
const PUBLISHED_VELA_MIGRATION_CHECKSUMS: [(&str, &str); 10] = [
    (
        "init",
        "54e4369d95e09bf8e5e76fab56de710817b2ed28314f1cc36f9590e01cde0932",
    ),
    (
        "ssh_core",
        "ca3d33a3b5f90b93f212ecdc4469298a17ef06163186027fa0d9178c9d201976",
    ),
    (
        "control_plane",
        "e6bfafa6a97d0ddb6a0b39482f6d712c1915fceb6d311c759e79bc7c3a81132e",
    ),
    (
        "network",
        "e7239919119d03123728b7df6adb279901b8a050629a9eafe4e12fe13fcf9950",
    ),
    (
        "forward",
        "e7603ce0d9066bf3e33678c91ddbcb956da69e38f953d997cdc02dfa12714714",
    ),
    (
        "network_failover",
        "c9502900b8cc82c3b3e222a1eca797d359e0922d4dc6e609d561e17219171e7f",
    ),
    (
        "sessions",
        "c3842aae0791adb7da5cdbec0e8dc7ca15bb3711f0cca76da13c8115bb60b491",
    ),
    (
        "service_target_binding",
        "af85c55e941c6aea81b07f76315f93281c50352fd5184cee3253263316e831c4",
    ),
    (
        "network_service_proxies",
        "a281a84e938275be4b40e968fab8bbb15d534fb18b1c2d2252f3cecaa31e6a03",
    ),
    (
        "forward_traffic",
        "8680a8b5bbb39cabb00ff78040057da206f289ed60a53ee575d09f5a9d28edc5",
    ),
];

#[cfg(test)]
const PUBLISHED_SKEIN_MIGRATION_CHECKSUMS: [(&str, &str); 2] = [
    (
        "network_mesh_groups",
        "753d546a93773ac7b5643e629b35a4955bf8685b7cf8107e1f5460af426daf23",
    ),
    (
        "network_servers",
        "cf5132c32ab5156415f7f0850d0d8625947f32db484f19d1515bebf059f391be",
    ),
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
            if stored_name != migration.name
                || !checksum_matches_legacy(migration.sql, stored_checksum)
            {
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

// Vela Windows builds embedded CRLF copies of some migrations; accept both
// line-ending forms while keeping the published SQL bytes unchanged.
fn checksum_matches_legacy(sql: &str, stored_checksum: &str) -> bool {
    if sha256_hex(sql) == stored_checksum {
        return true;
    }
    let lf = sql.replace("\r\n", "\n");
    if sha256_hex(&lf) == stored_checksum {
        return true;
    }
    sha256_hex(&lf.replace('\n', "\r\n")) == stored_checksum
}

pub(crate) fn db_error(context: &str, error: rusqlite::Error) -> SkeinError {
    SkeinError::internal(format!("database error while {context}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_migrations_match_published_checksums() {
        assert_eq!(
            MIGRATIONS.len(),
            PUBLISHED_VELA_MIGRATION_CHECKSUMS.len() + PUBLISHED_SKEIN_MIGRATION_CHECKSUMS.len()
        );
        for (migration, (name, expected_checksum)) in MIGRATIONS
            .iter()
            .take(PUBLISHED_VELA_MIGRATION_CHECKSUMS.len())
            .zip(PUBLISHED_VELA_MIGRATION_CHECKSUMS)
        {
            assert_eq!(migration.name, name);
            assert_eq!(
                sha256_hex(migration.sql),
                expected_checksum,
                "migration {} ({}) must remain byte-identical to the Vela f5c12dc source",
                migration.version,
                migration.name
            );
        }
        for (migration, (name, expected_checksum)) in MIGRATIONS
            .iter()
            .skip(PUBLISHED_VELA_MIGRATION_CHECKSUMS.len())
            .zip(PUBLISHED_SKEIN_MIGRATION_CHECKSUMS)
        {
            assert_eq!(migration.name, name);
            assert_eq!(
                sha256_hex(migration.sql),
                expected_checksum,
                "migration {} ({}) must remain byte-identical",
                migration.version,
                migration.name
            );
        }
    }

    #[test]
    fn migrates_legacy_schema_migrations_with_old_checksums() {
        let legacy_migrations = &MIGRATIONS[..PUBLISHED_VELA_MIGRATION_CHECKSUMS.len()];
        let lf_checksums = PUBLISHED_VELA_MIGRATION_CHECKSUMS
            .iter()
            .map(|(_, checksum)| (*checksum).to_owned())
            .collect::<Vec<_>>();
        let crlf_checksums = legacy_migrations
            .iter()
            .map(|migration| {
                let lf = migration.sql.replace("\r\n", "\n");
                sha256_hex(&lf.replace('\n', "\r\n"))
            })
            .collect::<Vec<_>>();
        let windows_mixed_checksums = lf_checksums
            .iter()
            .enumerate()
            .map(|(index, checksum)| {
                if index >= 7 {
                    crlf_checksums[index].clone()
                } else {
                    checksum.clone()
                }
            })
            .collect::<Vec<_>>();

        for (label, checksums) in [
            ("lf", lf_checksums),
            ("crlf", crlf_checksums),
            ("windows-mixed", windows_mixed_checksums),
        ] {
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
            for (migration, checksum) in legacy_migrations.iter().zip(&checksums) {
                connection.execute_batch(migration.sql).unwrap();
                connection
                    .execute(
                        "INSERT INTO schema_migrations (version, name, checksum, applied_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![
                            migration.version,
                            migration.name,
                            checksum,
                            "2026-12-28T15:37:50Z"
                        ],
                    )
                    .unwrap();
                connection
                    .pragma_update(None, "user_version", migration.version)
                    .unwrap();
            }

            migrate(&mut connection)
                .unwrap_or_else(|error| panic!("{label} legacy database failed: {error}"));

            let version: u32 = connection
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, CURRENT_SCHEMA_VERSION);
            let mesh_table: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'network_mesh_groups'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(mesh_table, 1);
            let servers_table: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table' AND name = 'network_servers'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(servers_table, 1);
        }
    }

    #[test]
    fn migrates_v11_database_to_v12_without_touching_network_mesh_state() {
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
        for migration in &MIGRATIONS[..11] {
            connection.execute_batch(migration.sql).unwrap();
            connection
                .execute(
                    "INSERT INTO schema_migrations (version, name, checksum, applied_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        migration.version,
                        migration.name,
                        sha256_hex(migration.sql),
                        "2026-12-29T00:00:00Z"
                    ],
                )
                .unwrap();
            connection
                .pragma_update(None, "user_version", migration.version)
                .unwrap();
        }
        connection
            .execute(
                "INSERT INTO network_mesh_groups
                    (id, network_id, group_id, group_name, node_ids_json, all_nodes, updated_at)
                 VALUES (1, 'net_00000000000000000000000000000001',
                         'ngrp_00000000000000000000000000000001', 'mesh-office',
                         '[\"node_00000000000000000000000000000001\"]', 0,
                         '2026-12-29T00:00:00Z')",
                [],
            )
            .unwrap();

        migrate(&mut connection).unwrap();

        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 12);
        let group_name: String = connection
            .query_row(
                "SELECT group_name FROM network_mesh_groups WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(group_name, "mesh-office");
        let servers_table: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'network_servers'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(servers_table, 1);
    }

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
