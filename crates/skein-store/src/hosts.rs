//! SQLite implementation of host configuration persistence.

use std::collections::HashMap;

use rusqlite::{
    Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter,
    types::Value as SqlValue,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use skein_core::{HostRepository, MutationMeta, MutationOutcome};
use skein_types::{
    CredentialRef, DeleteResult, ErrorCode, GroupRef, Host, HostDraft, HostId, HostKeyPolicy,
    HostListQuery, HostSort, Page, SkeinError, SkeinResult, SshAlgorithmPreferences,
    events::topics,
};

use crate::sqlite::{
    SqliteStore, insert_audit_in_tx, insert_event_in_tx, is_constraint_message,
    lookup_idempotency_connection, parse_timestamp, save_idempotency_connection, success_audit,
};

const HOST_SELECT: &str = "
    SELECT h.id, h.name, h.hostname, h.port, h.username, h.description,
           h.group_id, g.name, h.credential_ref, h.network_node_id,
           h.connect_timeout_ms, h.keepalive_interval_s, h.keepalive_max_misses,
           h.encoding, h.revision, h.created_at, h.updated_at,
           h.host_key_policy, h.known_hosts_path, h.host_key_pin,
           h.ssh_preferences_json, h.reconnect_enabled, h.reconnect_max_attempts,
           h.reconnect_initial_delay_ms, h.reconnect_max_delay_ms,
           h.jump_host_ids_json, h.proxy_url, h.proxy_credential_ref
    FROM hosts h
    LEFT JOIN groups g ON g.id = h.group_id
";

/// Decodes a host row, converting corrupt IDs/timestamps into internal errors
/// instead of panicking so GUI/CLI receive a structured failure.
fn decode_host_row(row: &Row<'_>, tags: Vec<String>) -> SkeinResult<Host> {
    let id_raw: String = row
        .get(0)
        .map_err(|error| SkeinError::internal(format!("read host id: {error}")))?;
    let id = HostId::parse(&id_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt host id in database: {error}")))?;
    let group_id_raw: Option<String> = row
        .get(6)
        .map_err(|error| SkeinError::internal(format!("read host group: {error}")))?;
    let group_name: Option<String> = row
        .get(7)
        .map_err(|error| SkeinError::internal(format!("read host group name: {error}")))?;
    let group = match (group_id_raw, group_name) {
        (Some(group_id), Some(name)) => Some(GroupRef {
            id: skein_types::GroupId::parse(&group_id)
                .map_err(|error| SkeinError::internal(format!("corrupt group id: {error}")))?,
            name,
        }),
        _ => None,
    };
    let credential_ref_raw: Option<String> = row
        .get(8)
        .map_err(|error| SkeinError::internal(format!("read credential_ref: {error}")))?;
    let credential_ref = credential_ref_raw
        .map(|raw| {
            CredentialRef::parse(&raw)
                .map_err(|error| SkeinError::internal(format!("corrupt credential_ref: {error}")))
        })
        .transpose()?;
    let network_node_id_raw: Option<String> = row
        .get(9)
        .map_err(|error| SkeinError::internal(format!("read network_node_id: {error}")))?;
    let network_node_id = network_node_id_raw
        .map(|raw| {
            skein_types::NodeId::parse(&raw)
                .map_err(|error| SkeinError::internal(format!("corrupt network_node_id: {error}")))
        })
        .transpose()?;
    let jump_host_ids_raw: String = row.get(25).map_err(row_error)?;
    let jump_host_ids: Vec<HostId> = serde_json::from_str(&jump_host_ids_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt jump_host_ids_json: {error}")))?;
    let proxy_url: Option<String> = row.get(26).map_err(row_error)?;
    let proxy_credential_ref_raw: Option<String> = row.get(27).map_err(row_error)?;
    let proxy_credential_ref = proxy_credential_ref_raw
        .map(|raw| {
            CredentialRef::parse(&raw).map_err(|error| {
                SkeinError::internal(format!("corrupt proxy_credential_ref: {error}"))
            })
        })
        .transpose()?;
    let created_at_raw: String = row.get(15).map_err(row_error)?;
    let updated_at_raw: String = row.get(16).map_err(row_error)?;
    let host_key_policy_raw: String = row.get(17).map_err(row_error)?;
    let host_key_policy = match host_key_policy_raw.as_str() {
        "strict" => HostKeyPolicy::Strict,
        "accept_new" => HostKeyPolicy::AcceptNew,
        "insecure" => HostKeyPolicy::Insecure,
        other => {
            return Err(SkeinError::internal(format!(
                "unknown stored host key policy: {other}"
            )));
        }
    };
    let ssh_preferences_json: String = row.get(20).map_err(row_error)?;
    let ssh_algorithms: SshAlgorithmPreferences = serde_json::from_str(&ssh_preferences_json)
        .map_err(|error| {
            SkeinError::internal(format!("invalid stored ssh preferences: {error}"))
        })?;

    Ok(Host {
        id,
        name: row.get(1).map_err(row_error)?,
        hostname: row.get(2).map_err(row_error)?,
        port: row.get(3).map_err(row_error)?,
        username: row.get(4).map_err(row_error)?,
        description: row.get(5).map_err(row_error)?,
        group,
        tags,
        credential_ref,
        network_node_id,
        proxy_url,
        proxy_credential_ref,
        jump_host_ids,
        connect_timeout_ms: row.get(10).map_err(row_error)?,
        keepalive_interval_s: row.get(11).map_err(row_error)?,
        keepalive_max_misses: row.get(12).map_err(row_error)?,
        encoding: row.get(13).map_err(row_error)?,
        host_key_policy,
        known_hosts_path: row.get(18).map_err(row_error)?,
        host_key_pin: row.get(19).map_err(row_error)?,
        ssh_algorithms,
        reconnect_enabled: row.get::<_, i64>(21).map_err(row_error)? != 0,
        reconnect_max_attempts: row.get(22).map_err(row_error)?,
        reconnect_initial_delay_ms: row.get(23).map_err(row_error)?,
        reconnect_max_delay_ms: row.get(24).map_err(row_error)?,
        revision: row.get::<_, i64>(14).map_err(row_error)?.max(0) as u64,
        created_at: parse_timestamp("host created_at", &created_at_raw)?,
        updated_at: parse_timestamp("host updated_at", &updated_at_raw)?,
    })
}

fn row_error(error: rusqlite::Error) -> SkeinError {
    SkeinError::internal(format!("read host row: {error}"))
}

fn load_host_tags(connection: &Connection, host_id: &HostId) -> SkeinResult<Vec<String>> {
    let mut statement = connection
        .prepare(
            "SELECT tag FROM host_tags WHERE host_id = ?1 ORDER BY position ASC, tag COLLATE NOCASE",
        )
        .map_err(|error| SkeinError::internal(format!("prepare tag lookup: {error}")))?;
    let rows = statement
        .query_map(params![host_id.as_str()], |row| row.get::<_, String>(0))
        .map_err(|error| SkeinError::internal(format!("query tags: {error}")))?;
    let mut tags = Vec::new();
    for tag in rows {
        tags.push(tag.map_err(|error| SkeinError::internal(format!("read tag: {error}")))?);
    }
    Ok(tags)
}

fn load_tags_by_host(
    connection: &Connection,
    host_ids: &[String],
) -> SkeinResult<HashMap<String, Vec<String>>> {
    if host_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = std::iter::repeat_n("?", host_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT host_id, tag FROM host_tags
         WHERE host_id IN ({placeholders})
         ORDER BY host_id ASC, position ASC, tag COLLATE NOCASE"
    );
    let mut statement = connection
        .prepare(&sql)
        .map_err(|error| SkeinError::internal(format!("prepare batch tag lookup: {error}")))?;
    let rows = statement
        .query_map(params_from_iter(host_ids.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|error| SkeinError::internal(format!("query batch tags: {error}")))?;
    let mut tags: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        let (host_id, tag) =
            row.map_err(|error| SkeinError::internal(format!("read batch tag: {error}")))?;
        tags.entry(host_id).or_default().push(tag);
    }
    Ok(tags)
}

pub(crate) fn load_host_by_id(connection: &Connection, id: &HostId) -> SkeinResult<Host> {
    let sql = format!("{HOST_SELECT} WHERE h.id = ?1");
    let mut statement = connection
        .prepare(&sql)
        .map_err(|error| SkeinError::internal(format!("prepare host lookup: {error}")))?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(|error| SkeinError::internal(format!("query host: {error}")))?;
    let Some(row) = rows
        .next()
        .map_err(|error| SkeinError::internal(format!("read host row: {error}")))?
    else {
        return Err(SkeinError::not_found(format!("host {id} not found")));
    };
    let tags = load_host_tags(connection, id)?;
    decode_host_row(row, tags)
}

pub(crate) fn replace_host_tags(
    transaction: &rusqlite::Transaction<'_>,
    host_id: &HostId,
    tags: &[String],
) -> SkeinResult<()> {
    transaction
        .execute(
            "DELETE FROM host_tags WHERE host_id = ?1",
            params![host_id.as_str()],
        )
        .map_err(|error| SkeinError::internal(format!("clear host tags: {error}")))?;
    for (position, tag) in tags.iter().enumerate() {
        transaction
            .execute(
                "INSERT INTO host_tags (host_id, tag, position) VALUES (?1, ?2, ?3)",
                params![host_id.as_str(), tag, position as i64],
            )
            .map_err(|error| SkeinError::internal(format!("insert host tag: {error}")))?;
    }
    Ok(())
}

fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn decode_cached<T: DeserializeOwned>(value: Value) -> SkeinResult<T> {
    serde_json::from_value(value).map_err(|error| {
        SkeinError::internal(format!("decode cached idempotent host result: {error}"))
    })
}

impl HostRepository for SqliteStore {
    fn lookup_idempotency(
        &self,
        key: &str,
        method: &str,
        request_hash: &str,
    ) -> SkeinResult<Option<Value>> {
        self.lookup_idempotency_shared(key, method, request_hash)
    }

    fn hosts_referencing_jump_host(&self, id: &HostId) -> SkeinResult<Vec<String>> {
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare(
                "SELECT h.id FROM hosts h
                 WHERE EXISTS (
                     SELECT 1 FROM json_each(h.jump_host_ids_json)
                     WHERE json_each.value = ?1
                 )
                 ORDER BY h.id",
            )
            .map_err(|error| SkeinError::internal(format!("prepare jump host lookup: {error}")))?;
        let rows = statement
            .query_map(params![id.as_str()], |row| row.get::<_, String>(0))
            .map_err(|error| {
                SkeinError::internal(format!("query jump host references: {error}"))
            })?;
        let mut references = Vec::new();
        for row in rows {
            references.push(row.map_err(|error| {
                SkeinError::internal(format!("read jump host reference: {error}"))
            })?);
        }
        Ok(references)
    }

    fn list_hosts(&self, query: &HostListQuery) -> SkeinResult<Page<Host>> {
        let connection = self.lock_connection()?;
        let mut conditions: Vec<String> = Vec::new();
        let mut sql_params: Vec<SqlValue> = Vec::new();

        if let Some(search) = &query.search {
            let pattern = format!("%{}%", escape_like(search));
            let clause = "(h.name LIKE ? ESCAPE '\\' OR h.hostname LIKE ? ESCAPE '\\'
                OR h.username LIKE ? ESCAPE '\\' OR COALESCE(h.description, '') LIKE ? ESCAPE '\\'
                OR COALESCE(g.name, '') LIKE ? ESCAPE '\\'
                OR EXISTS (
                    SELECT 1 FROM host_tags search_tags
                    WHERE search_tags.host_id = h.id AND search_tags.tag LIKE ? ESCAPE '\\'
                ))";
            conditions.push(clause.to_owned());
            for _ in 0..6 {
                sql_params.push(SqlValue::Text(pattern.clone()));
            }
        }
        if let Some(group_id) = &query.group_id {
            conditions.push("h.group_id = ?".to_owned());
            sql_params.push(SqlValue::Text(group_id.to_string()));
        }
        for tag in &query.tags {
            conditions.push(
                "EXISTS (
                    SELECT 1 FROM host_tags filter_tags
                    WHERE filter_tags.host_id = h.id AND filter_tags.tag = ? COLLATE NOCASE
                )"
                .to_owned(),
            );
            sql_params.push(SqlValue::Text(tag.clone()));
        }
        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };

        let count_sql = format!(
            "SELECT COUNT(*) FROM hosts h LEFT JOIN groups g ON g.id = h.group_id{where_clause}"
        );
        let total: i64 = connection
            .query_row(&count_sql, params_from_iter(sql_params.iter()), |row| {
                row.get(0)
            })
            .map_err(|error| SkeinError::internal(format!("count hosts: {error}")))?;

        let sort_column = match query.sort {
            HostSort::Name => "h.name COLLATE NOCASE",
            HostSort::Hostname => "h.hostname COLLATE NOCASE",
            HostSort::CreatedAt => "h.created_at",
            HostSort::UpdatedAt => "h.updated_at",
        };
        let direction = if query.descending { "DESC" } else { "ASC" };
        let data_sql = format!(
            "{HOST_SELECT}{where_clause} ORDER BY {sort_column} {direction}, h.id ASC LIMIT ? OFFSET ?"
        );
        let mut page_params = sql_params;
        page_params.push(SqlValue::Integer(i64::from(query.limit)));
        page_params.push(SqlValue::Integer(i64::from(query.offset)));

        let mut statement = connection
            .prepare(&data_sql)
            .map_err(|error| SkeinError::internal(format!("prepare host list: {error}")))?;
        let mut rows = statement
            .query(params_from_iter(page_params.iter()))
            .map_err(|error| SkeinError::internal(format!("query host list: {error}")))?;
        let mut decoded = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| SkeinError::internal(format!("read host list row: {error}")))?
        {
            let id_raw: String = row.get(0).map_err(row_error)?;
            let host = decode_host_row(row, Vec::new())?;
            decoded.push((id_raw, host));
        }
        drop(rows);
        drop(statement);

        let ids: Vec<String> = decoded.iter().map(|(id, _)| id.clone()).collect();
        let mut tags_by_host = load_tags_by_host(&connection, &ids)?;
        for (host_id, host) in &mut decoded {
            host.tags = tags_by_host.remove(host_id).unwrap_or_default();
        }

        Ok(Page {
            items: decoded.into_iter().map(|(_, host)| host).collect(),
            total: total as u32,
            limit: query.limit,
            offset: query.offset,
        })
    }

    fn get_host(&self, id: &HostId) -> SkeinResult<Host> {
        let connection = self.lock_connection()?;
        load_host_by_id(&connection, id)
    }

    fn create_host(
        &self,
        id: HostId,
        draft: HostDraft,
        meta: &MutationMeta,
    ) -> SkeinResult<MutationOutcome<Host>> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin create host: {error}")))?;
        let now = meta.at;

        if let Some(key) = &meta.idempotency_key
            && let Some(cached) = lookup_idempotency_connection(
                &transaction,
                key,
                &meta.method,
                &meta.request_hash,
                now,
            )?
        {
            let host: Host = decode_cached(cached)?;
            transaction
                .commit()
                .map_err(|error| SkeinError::internal(format!("commit replay: {error}")))?;
            return Ok(MutationOutcome {
                value: host,
                replayed: true,
                event: None,
            });
        }

        let created_at = crate::sqlite::format_timestamp(now);
        let ssh_preferences_json = serde_json::to_string(&draft.ssh_algorithms)
            .map_err(|error| SkeinError::internal(format!("serialize ssh preferences: {error}")))?;
        let jump_host_ids_json = serde_json::to_string(&draft.jump_host_ids)
            .map_err(|error| SkeinError::internal(format!("serialize jump_host_ids: {error}")))?;
        transaction
            .execute(
                "INSERT INTO hosts
                    (id, name, hostname, port, username, description, group_id,
                     credential_ref, network_node_id, jump_host_ids_json, proxy_url,
                     proxy_credential_ref, connect_timeout_ms,
                     keepalive_interval_s, keepalive_max_misses, encoding,
                     host_key_policy, known_hosts_path, host_key_pin, ssh_preferences_json,
                     reconnect_enabled, reconnect_max_attempts, reconnect_initial_delay_ms,
                     reconnect_max_delay_ms, revision, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                         ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24,
                         1, ?25, ?25)",
                params![
                    id.as_str(),
                    draft.name,
                    draft.hostname,
                    draft.port,
                    draft.username,
                    draft.description,
                    draft.group_id.as_ref().map(|group| group.as_str()),
                    draft.credential_ref.as_ref().map(|cred| cred.as_str()),
                    draft.network_node_id.as_ref().map(|node| node.as_str()),
                    jump_host_ids_json,
                    draft.proxy_url,
                    draft
                        .proxy_credential_ref
                        .as_ref()
                        .map(|cred| cred.as_str()),
                    draft.connect_timeout_ms,
                    draft.keepalive_interval_s,
                    draft.keepalive_max_misses,
                    draft.encoding,
                    draft.host_key_policy.as_str(),
                    draft.known_hosts_path,
                    draft.host_key_pin,
                    ssh_preferences_json,
                    draft.reconnect_enabled,
                    draft.reconnect_max_attempts,
                    draft.reconnect_initial_delay_ms,
                    draft.reconnect_max_delay_ms,
                    created_at,
                ],
            )
            .map_err(|error| {
                if is_constraint_message(&error, "FOREIGN KEY") {
                    SkeinError::validation("group_id does not exist")
                } else {
                    SkeinError::internal(format!("insert host: {error}"))
                }
            })?;
        replace_host_tags(&transaction, &id, &draft.tags)?;
        let host = load_host_by_id(&transaction, &id)?;
        let host_json = serde_json::to_value(&host)
            .map_err(|error| SkeinError::internal(format!("serialize host: {error}")))?;
        insert_audit_in_tx(
            &transaction,
            &success_audit(meta, "host", id.as_str(), skein_core::AuditOutcome::Success),
        )?;
        let event = insert_event_in_tx(
            &transaction,
            topics::HOST_CREATED,
            Some(id.as_str()),
            Some(&meta.request_id),
            host_json.clone(),
            now,
        )?;
        if let Some(key) = &meta.idempotency_key {
            save_idempotency_connection(
                &transaction,
                key,
                &meta.method,
                &meta.request_hash,
                &host_json,
                now,
            )?;
        }
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit create host: {error}")))?;
        Ok(MutationOutcome::fresh(host, Some(event)))
    }

    fn update_host(
        &self,
        id: &HostId,
        draft: HostDraft,
        expected_revision: u64,
        meta: &MutationMeta,
    ) -> SkeinResult<MutationOutcome<Host>> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin update host: {error}")))?;
        let now = meta.at;

        if let Some(key) = &meta.idempotency_key
            && let Some(cached) = lookup_idempotency_connection(
                &transaction,
                key,
                &meta.method,
                &meta.request_hash,
                now,
            )?
        {
            let host: Host = decode_cached(cached)?;
            transaction
                .commit()
                .map_err(|error| SkeinError::internal(format!("commit replay: {error}")))?;
            return Ok(MutationOutcome {
                value: host,
                replayed: true,
                event: None,
            });
        }

        let updated_at = crate::sqlite::format_timestamp(now);
        let ssh_preferences_json = serde_json::to_string(&draft.ssh_algorithms)
            .map_err(|error| SkeinError::internal(format!("serialize ssh preferences: {error}")))?;
        let jump_host_ids_json = serde_json::to_string(&draft.jump_host_ids)
            .map_err(|error| SkeinError::internal(format!("serialize jump_host_ids: {error}")))?;
        let changed = transaction
            .execute(
                "UPDATE hosts SET
                    name = ?1, hostname = ?2, port = ?3, username = ?4,
                    description = ?5, group_id = ?6, credential_ref = ?7,
                    network_node_id = ?8, jump_host_ids_json = ?9, proxy_url = ?10,
                    proxy_credential_ref = ?11, connect_timeout_ms = ?12,
                    keepalive_interval_s = ?13, keepalive_max_misses = ?14,
                    encoding = ?15, host_key_policy = ?16, known_hosts_path = ?17,
                    host_key_pin = ?18, ssh_preferences_json = ?19,
                    reconnect_enabled = ?20, reconnect_max_attempts = ?21,
                    reconnect_initial_delay_ms = ?22, reconnect_max_delay_ms = ?23,
                    revision = revision + 1, updated_at = ?24
                 WHERE id = ?25 AND revision = ?26",
                params![
                    draft.name,
                    draft.hostname,
                    draft.port,
                    draft.username,
                    draft.description,
                    draft.group_id.as_ref().map(|group| group.as_str()),
                    draft.credential_ref.as_ref().map(|cred| cred.as_str()),
                    draft.network_node_id.as_ref().map(|node| node.as_str()),
                    jump_host_ids_json,
                    draft.proxy_url,
                    draft
                        .proxy_credential_ref
                        .as_ref()
                        .map(|cred| cred.as_str()),
                    draft.connect_timeout_ms,
                    draft.keepalive_interval_s,
                    draft.keepalive_max_misses,
                    draft.encoding,
                    draft.host_key_policy.as_str(),
                    draft.known_hosts_path,
                    draft.host_key_pin,
                    ssh_preferences_json,
                    draft.reconnect_enabled,
                    draft.reconnect_max_attempts,
                    draft.reconnect_initial_delay_ms,
                    draft.reconnect_max_delay_ms,
                    updated_at,
                    id.as_str(),
                    expected_revision as i64,
                ],
            )
            .map_err(|error| {
                if is_constraint_message(&error, "FOREIGN KEY") {
                    SkeinError::validation("group_id does not exist")
                } else {
                    SkeinError::internal(format!("update host: {error}"))
                }
            })?;

        if changed == 0 {
            let current: Option<u64> = transaction
                .query_row(
                    "SELECT revision FROM hosts WHERE id = ?1",
                    params![id.as_str()],
                    |row| row.get::<_, i64>(0).map(|value| value.max(0) as u64),
                )
                .optional()
                .map_err(|error| SkeinError::internal(format!("read host revision: {error}")))?;
            return match current {
                None => Err(SkeinError::not_found(format!("host {id} not found"))),
                Some(current) => Err(revision_conflict(expected_revision, current)),
            };
        }

        replace_host_tags(&transaction, id, &draft.tags)?;
        let host = load_host_by_id(&transaction, id)?;
        let host_json = serde_json::to_value(&host)
            .map_err(|error| SkeinError::internal(format!("serialize host: {error}")))?;
        insert_audit_in_tx(
            &transaction,
            &success_audit(meta, "host", id.as_str(), skein_core::AuditOutcome::Success),
        )?;
        let event = insert_event_in_tx(
            &transaction,
            topics::HOST_UPDATED,
            Some(id.as_str()),
            Some(&meta.request_id),
            host_json.clone(),
            now,
        )?;
        if let Some(key) = &meta.idempotency_key {
            save_idempotency_connection(
                &transaction,
                key,
                &meta.method,
                &meta.request_hash,
                &host_json,
                now,
            )?;
        }
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit update host: {error}")))?;
        Ok(MutationOutcome::fresh(host, Some(event)))
    }

    fn delete_host(
        &self,
        id: &HostId,
        expected_revision: Option<u64>,
        meta: &MutationMeta,
    ) -> SkeinResult<MutationOutcome<DeleteResult>> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin delete host: {error}")))?;
        let now = meta.at;

        if let Some(key) = &meta.idempotency_key
            && let Some(cached) = lookup_idempotency_connection(
                &transaction,
                key,
                &meta.method,
                &meta.request_hash,
                now,
            )?
        {
            let result: DeleteResult = decode_cached(cached)?;
            transaction
                .commit()
                .map_err(|error| SkeinError::internal(format!("commit replay: {error}")))?;
            return Ok(MutationOutcome {
                value: result,
                replayed: true,
                event: None,
            });
        }

        let current: Option<u64> = transaction
            .query_row(
                "SELECT revision FROM hosts WHERE id = ?1",
                params![id.as_str()],
                |row| row.get::<_, i64>(0).map(|value| value.max(0) as u64),
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("read host revision: {error}")))?;
        let Some(current) = current else {
            return Err(SkeinError::not_found(format!("host {id} not found")));
        };
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict(expected, current));
        }

        transaction
            .execute("DELETE FROM hosts WHERE id = ?1", params![id.as_str()])
            .map_err(|error| SkeinError::internal(format!("delete host: {error}")))?;
        let result = DeleteResult {
            id: id.to_string(),
            deleted: true,
        };
        let result_json = serde_json::to_value(&result)
            .map_err(|error| SkeinError::internal(format!("serialize delete result: {error}")))?;
        insert_audit_in_tx(
            &transaction,
            &success_audit(meta, "host", id.as_str(), skein_core::AuditOutcome::Success),
        )?;
        let event = insert_event_in_tx(
            &transaction,
            topics::HOST_DELETED,
            Some(id.as_str()),
            Some(&meta.request_id),
            result_json.clone(),
            now,
        )?;
        if let Some(key) = &meta.idempotency_key {
            save_idempotency_connection(
                &transaction,
                key,
                &meta.method,
                &meta.request_hash,
                &result_json,
                now,
            )?;
        }
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit delete host: {error}")))?;
        Ok(MutationOutcome::fresh(result, Some(event)))
    }
}

fn revision_conflict(expected: u64, current: u64) -> SkeinError {
    SkeinError::new(
        ErrorCode::Conflict,
        format!("revision mismatch: expected {expected}, current {current}"),
    )
    .with_details(serde_json::json!({
        "expected_revision": expected,
        "current_revision": current,
    }))
}
