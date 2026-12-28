//! SQLite persistence for credential metadata only. Secret material is kept
//! exclusively in the daemon's encrypted vault.

use rusqlite::types::Type;
use rusqlite::{Error as SqlError, OptionalExtension, params};
use skein_types::{
    CredentialKind, CredentialMetadata, CredentialRef, ErrorCode, HostId, SkeinError, SkeinResult,
};

use crate::sqlite::{SqliteStore, format_timestamp, parse_timestamp};

fn conversion_error(
    index: usize,
    error: impl std::error::Error + Send + Sync + 'static,
) -> SqlError {
    SqlError::FromSqlConversionFailure(index, Type::Text, Box::new(error))
}

fn decode_credential_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CredentialMetadata> {
    let id_raw: String = row.get(0)?;
    let id = CredentialRef::parse(&id_raw).map_err(|error| conversion_error(0, error))?;
    let kind_raw: String = row.get(1)?;
    let kind = match kind_raw.as_str() {
        "ssh_password" => CredentialKind::SshPassword,
        "ssh_private_key" => CredentialKind::SshPrivateKey,
        "ssh_key_passphrase" => CredentialKind::SshKeyPassphrase,
        "proxy_password" => CredentialKind::ProxyPassword,
        other => {
            return Err(conversion_error(
                1,
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("unknown stored credential kind: {other}"),
                ),
            ));
        }
    };
    let created_at_raw: String = row.get(4)?;
    let updated_at_raw: String = row.get(5)?;
    let created_at = parse_timestamp("credential created_at", &created_at_raw)
        .map_err(|error| conversion_error(4, error))?;
    let updated_at = parse_timestamp("credential updated_at", &updated_at_raw)
        .map_err(|error| conversion_error(5, error))?;
    Ok(CredentialMetadata {
        id,
        kind,
        label: row.get(2)?,
        fingerprint: row.get(3)?,
        created_at,
        updated_at,
    })
}

impl SqliteStore {
    pub fn list_credential_metadata(&self) -> SkeinResult<Vec<CredentialMetadata>> {
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id, kind, label, fingerprint, created_at, updated_at
                 FROM credentials
                 ORDER BY label COLLATE NOCASE ASC, id ASC",
            )
            .map_err(|error| SkeinError::internal(format!("prepare credential list: {error}")))?;
        let rows = statement
            .query_map([], decode_credential_row)
            .map_err(|error| SkeinError::internal(format!("query credentials: {error}")))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(
                row.map_err(|error| SkeinError::internal(format!("read credential row: {error}")))?,
            );
        }
        Ok(items)
    }

    pub fn get_credential_metadata(&self, id: &CredentialRef) -> SkeinResult<CredentialMetadata> {
        let connection = self.lock_connection()?;
        let row = connection
            .query_row(
                "SELECT id, kind, label, fingerprint, created_at, updated_at
                 FROM credentials WHERE id = ?1",
                params![id.as_str()],
                decode_credential_row,
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("query credential: {error}")))?;
        row.ok_or_else(|| {
            SkeinError::new(
                ErrorCode::CredentialNotFound,
                format!("credential {id} not found"),
            )
        })
    }

    pub fn insert_credential_metadata(&self, metadata: &CredentialMetadata) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        connection
            .execute(
                "INSERT INTO credentials
                    (id, kind, label, fingerprint, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    metadata.id.as_str(),
                    metadata.kind.as_str(),
                    metadata.label,
                    metadata.fingerprint,
                    format_timestamp(metadata.created_at),
                    format_timestamp(metadata.updated_at),
                ],
            )
            .map_err(|error| {
                SkeinError::internal(format!("insert credential metadata: {error}"))
            })?;
        Ok(())
    }

    pub fn insert_credential_metadata_batch(
        &self,
        items: &[CredentialMetadata],
    ) -> SkeinResult<()> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin credential import: {error}")))?;
        for metadata in items {
            transaction
                .execute(
                    "INSERT INTO credentials
                        (id, kind, label, fingerprint, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        metadata.id.as_str(),
                        metadata.kind.as_str(),
                        metadata.label,
                        metadata.fingerprint,
                        format_timestamp(metadata.created_at),
                        format_timestamp(metadata.updated_at),
                    ],
                )
                .map_err(|error| {
                    SkeinError::internal(format!("insert imported credential metadata: {error}"))
                })?;
        }
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit credential import: {error}")))?;
        Ok(())
    }

    pub fn update_credential_fingerprints(
        &self,
        items: &[(CredentialRef, Option<String>, chrono::DateTime<chrono::Utc>)],
    ) -> SkeinResult<()> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin credential rotation: {error}")))?;
        for (id, fingerprint, updated_at) in items {
            let changed = transaction
                .execute(
                    "UPDATE credentials SET fingerprint = ?1, updated_at = ?2 WHERE id = ?3",
                    params![fingerprint, format_timestamp(*updated_at), id.as_str()],
                )
                .map_err(|error| {
                    SkeinError::internal(format!("update rotated credential fingerprint: {error}"))
                })?;
            if changed == 0 {
                return Err(SkeinError::new(
                    ErrorCode::CredentialNotFound,
                    format!("credential {id} not found"),
                ));
            }
        }
        transaction.commit().map_err(|error| {
            SkeinError::internal(format!("commit credential rotation: {error}"))
        })?;
        Ok(())
    }

    pub fn update_credential_label(
        &self,
        id: &CredentialRef,
        label: &str,
        updated_at: chrono::DateTime<chrono::Utc>,
    ) -> SkeinResult<CredentialMetadata> {
        let connection = self.lock_connection()?;
        let changed = connection
            .execute(
                "UPDATE credentials SET label = ?1, updated_at = ?2 WHERE id = ?3",
                params![label, format_timestamp(updated_at), id.as_str()],
            )
            .map_err(|error| SkeinError::internal(format!("update credential label: {error}")))?;
        if changed == 0 {
            return Err(SkeinError::new(
                ErrorCode::CredentialNotFound,
                format!("credential {id} not found"),
            ));
        }
        drop(connection);
        self.get_credential_metadata(id)
    }

    pub fn delete_credential_metadata(&self, id: &CredentialRef) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        let changed = connection
            .execute(
                "DELETE FROM credentials WHERE id = ?1",
                params![id.as_str()],
            )
            .map_err(|error| {
                SkeinError::internal(format!("delete credential metadata: {error}"))
            })?;
        if changed == 0 {
            return Err(SkeinError::new(
                ErrorCode::CredentialNotFound,
                format!("credential {id} not found"),
            ));
        }
        Ok(())
    }

    pub fn hosts_referencing_credential(&self, id: &CredentialRef) -> SkeinResult<Vec<HostId>> {
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id FROM hosts
                 WHERE credential_ref = ?1 OR proxy_credential_ref = ?1
                 ORDER BY id ASC",
            )
            .map_err(|error| {
                SkeinError::internal(format!("prepare credential references: {error}"))
            })?;
        let rows = statement
            .query_map(params![id.as_str()], |row| row.get::<_, String>(0))
            .map_err(|error| {
                SkeinError::internal(format!("query credential references: {error}"))
            })?;
        let mut references = Vec::new();
        for row in rows {
            let raw = row.map_err(|error| {
                SkeinError::internal(format!("read credential reference: {error}"))
            })?;
            let host_id = HostId::parse(&raw).map_err(|error| {
                SkeinError::internal(format!("corrupt host id in credential reference: {error}"))
            })?;
            references.push(host_id);
        }
        Ok(references)
    }

    pub fn settings_referencing_credential(&self, id: &CredentialRef) -> SkeinResult<Vec<String>> {
        let connection = self.lock_connection()?;
        let encoded = serde_json::to_string(id.as_str()).map_err(|error| {
            SkeinError::internal(format!("serialize credential reference: {error}"))
        })?;
        let mut statement = connection
            .prepare("SELECT key FROM settings WHERE value_json = ?1 ORDER BY key ASC")
            .map_err(|error| {
                SkeinError::internal(format!("prepare setting credential references: {error}"))
            })?;
        let rows = statement
            .query_map(params![encoded], |row| row.get::<_, String>(0))
            .map_err(|error| {
                SkeinError::internal(format!("query setting credential references: {error}"))
            })?;
        let mut keys = Vec::new();
        for row in rows {
            keys.push(row.map_err(|error| {
                SkeinError::internal(format!("read setting credential reference: {error}"))
            })?);
        }
        Ok(keys)
    }
}
