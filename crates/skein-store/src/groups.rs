//! SQLite implementation of host-group persistence.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde_json::Value;
use skein_core::{GroupDraft, GroupRepository, MutationMeta, MutationOutcome};
use skein_types::{
    DeleteResult, ErrorCode, Group, GroupId, GroupList, SkeinError, SkeinResult, events::topics,
};

use crate::sqlite::{
    SqliteStore, format_timestamp, insert_audit_in_tx, insert_event_in_tx, is_constraint_message,
    lookup_idempotency_connection, parse_timestamp, save_idempotency_connection, success_audit,
};

const GROUP_SELECT: &str = "
    SELECT g.id, g.name, g.description, g.sort_order,
           (SELECT COUNT(*) FROM hosts h WHERE h.group_id = g.id) AS host_count,
           g.revision, g.created_at, g.updated_at
    FROM groups g
";

fn decode_group_row(row: &rusqlite::Row<'_>) -> SkeinResult<Group> {
    let id_raw: String = row
        .get(0)
        .map_err(|error| SkeinError::internal(format!("read group id: {error}")))?;
    let id = GroupId::parse(&id_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt group id: {error}")))?;
    let created_at_raw: String = row
        .get(6)
        .map_err(|error| SkeinError::internal(format!("read group created_at: {error}")))?;
    let updated_at_raw: String = row
        .get(7)
        .map_err(|error| SkeinError::internal(format!("read group updated_at: {error}")))?;
    Ok(Group {
        id,
        name: row
            .get(1)
            .map_err(|error| SkeinError::internal(format!("read group name: {error}")))?,
        description: row
            .get(2)
            .map_err(|error| SkeinError::internal(format!("read group description: {error}")))?,
        sort_order: row
            .get(3)
            .map_err(|error| SkeinError::internal(format!("read group sort_order: {error}")))?,
        host_count: row
            .get(4)
            .map_err(|error| SkeinError::internal(format!("read group host_count: {error}")))?,
        revision: row
            .get::<_, i64>(5)
            .map_err(|error| SkeinError::internal(format!("read group revision: {error}")))?
            .max(0) as u64,
        created_at: parse_timestamp("group created_at", &created_at_raw)?,
        updated_at: parse_timestamp("group updated_at", &updated_at_raw)?,
    })
}

pub(crate) fn load_group_by_id(connection: &Connection, id: &GroupId) -> SkeinResult<Group> {
    let sql = format!("{GROUP_SELECT} WHERE g.id = ?1");
    let mut statement = connection
        .prepare(&sql)
        .map_err(|error| SkeinError::internal(format!("prepare group lookup: {error}")))?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(|error| SkeinError::internal(format!("query group: {error}")))?;
    let Some(row) = rows
        .next()
        .map_err(|error| SkeinError::internal(format!("read group row: {error}")))?
    else {
        return Err(SkeinError::not_found(format!("group {id} not found")));
    };
    decode_group_row(row)
}

fn decode_cached<T: DeserializeOwned>(value: Value) -> SkeinResult<T> {
    serde_json::from_value(value).map_err(|error| {
        SkeinError::internal(format!("decode cached idempotent group result: {error}"))
    })
}

fn map_group_write_error(error: rusqlite::Error, action: &str) -> SkeinError {
    if is_constraint_message(&error, "groups.name") {
        SkeinError::new(ErrorCode::Conflict, "a group with this name already exists")
    } else {
        SkeinError::internal(format!("{action} group: {error}"))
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

impl GroupRepository for SqliteStore {
    fn lookup_idempotency(
        &self,
        key: &str,
        method: &str,
        request_hash: &str,
    ) -> SkeinResult<Option<Value>> {
        self.lookup_idempotency_shared(key, method, request_hash)
    }

    fn list_groups(&self) -> SkeinResult<GroupList> {
        let connection = self.lock_connection()?;
        let sql = format!("{GROUP_SELECT} ORDER BY g.sort_order ASC, g.name COLLATE NOCASE ASC");
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| SkeinError::internal(format!("prepare group list: {error}")))?;
        let mut rows = statement
            .query([])
            .map_err(|error| SkeinError::internal(format!("query group list: {error}")))?;
        let mut items = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| SkeinError::internal(format!("read group list row: {error}")))?
        {
            items.push(decode_group_row(row)?);
        }
        Ok(GroupList { items })
    }

    fn get_group(&self, id: &GroupId) -> SkeinResult<Group> {
        let connection = self.lock_connection()?;
        load_group_by_id(&connection, id)
    }

    fn create_group(
        &self,
        id: GroupId,
        draft: GroupDraft,
        meta: &MutationMeta,
    ) -> SkeinResult<MutationOutcome<Group>> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin create group: {error}")))?;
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
            let group: Group = decode_cached(cached)?;
            transaction
                .commit()
                .map_err(|error| SkeinError::internal(format!("commit replay: {error}")))?;
            return Ok(MutationOutcome {
                value: group,
                replayed: true,
                event: None,
            });
        }

        let ts = format_timestamp(now);
        transaction
            .execute(
                "INSERT INTO groups (id, name, description, sort_order, revision, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)",
                params![
                    id.as_str(),
                    draft.name,
                    draft.description,
                    draft.sort_order,
                    ts
                ],
            )
            .map_err(|error| map_group_write_error(error, "insert"))?;
        let group = load_group_by_id(&transaction, &id)?;
        let group_json = serde_json::to_value(&group)
            .map_err(|error| SkeinError::internal(format!("serialize group: {error}")))?;
        insert_audit_in_tx(
            &transaction,
            &success_audit(
                meta,
                "group",
                id.as_str(),
                skein_core::AuditOutcome::Success,
            ),
        )?;
        let event = insert_event_in_tx(
            &transaction,
            topics::GROUP_CREATED,
            Some(id.as_str()),
            Some(&meta.request_id),
            group_json.clone(),
            now,
        )?;
        if let Some(key) = &meta.idempotency_key {
            save_idempotency_connection(
                &transaction,
                key,
                &meta.method,
                &meta.request_hash,
                &group_json,
                now,
            )?;
        }
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit create group: {error}")))?;
        Ok(MutationOutcome::fresh(group, Some(event)))
    }

    fn update_group(
        &self,
        id: &GroupId,
        draft: GroupDraft,
        expected_revision: u64,
        meta: &MutationMeta,
    ) -> SkeinResult<MutationOutcome<Group>> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin update group: {error}")))?;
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
            let group: Group = decode_cached(cached)?;
            transaction
                .commit()
                .map_err(|error| SkeinError::internal(format!("commit replay: {error}")))?;
            return Ok(MutationOutcome {
                value: group,
                replayed: true,
                event: None,
            });
        }

        let changed = transaction
            .execute(
                "UPDATE groups SET name = ?1, description = ?2, sort_order = ?3,
                        revision = revision + 1, updated_at = ?4
                 WHERE id = ?5 AND revision = ?6",
                params![
                    draft.name,
                    draft.description,
                    draft.sort_order,
                    format_timestamp(now),
                    id.as_str(),
                    expected_revision as i64,
                ],
            )
            .map_err(|error| map_group_write_error(error, "update"))?;
        if changed == 0 {
            let current: Option<u64> = transaction
                .query_row(
                    "SELECT revision FROM groups WHERE id = ?1",
                    params![id.as_str()],
                    |row| row.get::<_, i64>(0).map(|value| value.max(0) as u64),
                )
                .optional()
                .map_err(|error| SkeinError::internal(format!("read group revision: {error}")))?;
            return match current {
                None => Err(SkeinError::not_found(format!("group {id} not found"))),
                Some(current) => Err(revision_conflict(expected_revision, current)),
            };
        }

        let group = load_group_by_id(&transaction, id)?;
        let group_json = serde_json::to_value(&group)
            .map_err(|error| SkeinError::internal(format!("serialize group: {error}")))?;
        insert_audit_in_tx(
            &transaction,
            &success_audit(
                meta,
                "group",
                id.as_str(),
                skein_core::AuditOutcome::Success,
            ),
        )?;
        let event = insert_event_in_tx(
            &transaction,
            topics::GROUP_UPDATED,
            Some(id.as_str()),
            Some(&meta.request_id),
            group_json.clone(),
            now,
        )?;
        if let Some(key) = &meta.idempotency_key {
            save_idempotency_connection(
                &transaction,
                key,
                &meta.method,
                &meta.request_hash,
                &group_json,
                now,
            )?;
        }
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit update group: {error}")))?;
        Ok(MutationOutcome::fresh(group, Some(event)))
    }

    fn delete_group(
        &self,
        id: &GroupId,
        expected_revision: Option<u64>,
        meta: &MutationMeta,
    ) -> SkeinResult<MutationOutcome<DeleteResult>> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin delete group: {error}")))?;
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
                "SELECT revision FROM groups WHERE id = ?1",
                params![id.as_str()],
                |row| row.get::<_, i64>(0).map(|value| value.max(0) as u64),
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("read group revision: {error}")))?;
        let Some(current) = current else {
            return Err(SkeinError::not_found(format!("group {id} not found")));
        };
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict(expected, current));
        }
        let affected_hosts: u32 = transaction
            .query_row(
                "SELECT COUNT(*) FROM hosts WHERE group_id = ?1",
                params![id.as_str()],
                |row| row.get(0),
            )
            .map_err(|error| SkeinError::internal(format!("count group hosts: {error}")))?;

        transaction
            .execute("DELETE FROM groups WHERE id = ?1", params![id.as_str()])
            .map_err(|error| SkeinError::internal(format!("delete group: {error}")))?;
        let result = DeleteResult {
            id: id.to_string(),
            deleted: true,
        };
        let result_json = serde_json::to_value(&result)
            .map_err(|error| SkeinError::internal(format!("serialize delete result: {error}")))?;
        let event_payload = serde_json::json!({
            "id": id.as_str(),
            "deleted": true,
            "ungrouped_hosts": affected_hosts,
        });
        insert_audit_in_tx(
            &transaction,
            &success_audit(
                meta,
                "group",
                id.as_str(),
                skein_core::AuditOutcome::Success,
            ),
        )?;
        let event = insert_event_in_tx(
            &transaction,
            topics::GROUP_DELETED,
            Some(id.as_str()),
            Some(&meta.request_id),
            event_payload,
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
            .map_err(|error| SkeinError::internal(format!("commit delete group: {error}")))?;
        Ok(MutationOutcome::fresh(result, Some(event)))
    }
}
