//! Atomic application of a pre-validated host import plan.

use rusqlite::{TransactionBehavior, params};
use serde_json::json;
use skein_core::{AuditOutcome, MutationMeta};
use skein_types::{
    Group, GroupId, Host, HostDraft, HostId, HostImportRef, HostImportResult, HostImportWarning,
    ImportConflictPolicy, SkeinError, SkeinResult, events::topics,
};

use crate::groups::load_group_by_id;
use crate::hosts::{load_host_by_id, replace_host_tags};
use crate::sqlite::{
    SqliteStore, format_timestamp, insert_audit_in_tx, insert_event_in_tx, is_constraint_message,
    lookup_idempotency_connection, save_idempotency_connection, success_audit,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportWriteAction {
    Create,
    Update,
    Skip,
}

#[derive(Debug, Clone)]
pub struct GroupImportPlan {
    pub id: GroupId,
    pub name: String,
    pub description: Option<String>,
    pub sort_order: i32,
    pub action: ImportWriteAction,
    pub existing_revision: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct HostImportPlan {
    pub id: HostId,
    pub draft: HostDraft,
    pub action: ImportWriteAction,
    pub existing_revision: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct HostImportPlanBundle {
    pub conflict_policy: ImportConflictPolicy,
    pub groups: Vec<GroupImportPlan>,
    pub hosts: Vec<HostImportPlan>,
    pub warnings: Vec<HostImportWarning>,
    pub hosts_renamed: Vec<String>,
}

pub struct HostImportOutcome {
    pub result: HostImportResult,
    pub replayed: bool,
    pub events: Vec<skein_types::EventEnvelope>,
}

impl SqliteStore {
    pub fn apply_host_import(
        &self,
        bundle: &HostImportPlanBundle,
        meta: &MutationMeta,
    ) -> SkeinResult<HostImportOutcome> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin host import: {error}")))?;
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
            let result: HostImportResult = serde_json::from_value(cached).map_err(|error| {
                SkeinError::internal(format!("decode cached import result: {error}"))
            })?;
            transaction
                .commit()
                .map_err(|error| SkeinError::internal(format!("commit import replay: {error}")))?;
            return Ok(HostImportOutcome {
                result,
                replayed: true,
                events: Vec::new(),
            });
        }

        let mut events = Vec::new();
        let mut groups_created = 0_u32;
        let mut groups_updated = 0_u32;
        let mut hosts_created = Vec::new();
        let mut hosts_updated = Vec::new();
        let mut hosts_skipped = Vec::new();
        let timestamp = format_timestamp(now);

        for group in &bundle.groups {
            match group.action {
                ImportWriteAction::Skip => {}
                ImportWriteAction::Create => {
                    transaction
                        .execute(
                            "INSERT INTO groups
                                (id, name, description, sort_order, revision, created_at, updated_at)
                             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)",
                            params![
                                group.id.as_str(),
                                group.name,
                                group.description,
                                group.sort_order,
                                timestamp,
                            ],
                        )
                        .map_err(|error| import_group_error(error, "insert"))?;
                    let created = load_group_by_id(&transaction, &group.id)?;
                    events.push(insert_event_in_tx(
                        &transaction,
                        topics::GROUP_CREATED,
                        Some(group.id.as_str()),
                        Some(&meta.request_id),
                        group_payload(&created)?,
                        now,
                    )?);
                    groups_created += 1;
                }
                ImportWriteAction::Update => {
                    let expected = group.existing_revision.ok_or_else(|| {
                        SkeinError::internal("group import update is missing existing revision")
                    })?;
                    let changed = transaction
                        .execute(
                            "UPDATE groups SET
                                name = ?1, description = ?2, sort_order = ?3,
                                revision = revision + 1, updated_at = ?4
                             WHERE id = ?5 AND revision = ?6",
                            params![
                                group.name,
                                group.description,
                                group.sort_order,
                                timestamp,
                                group.id.as_str(),
                                expected as i64,
                            ],
                        )
                        .map_err(|error| import_group_error(error, "update"))?;
                    if changed == 0 {
                        return Err(SkeinError::conflict(format!(
                            "group {} changed during import",
                            group.id
                        )));
                    }
                    let updated = load_group_by_id(&transaction, &group.id)?;
                    events.push(insert_event_in_tx(
                        &transaction,
                        topics::GROUP_UPDATED,
                        Some(group.id.as_str()),
                        Some(&meta.request_id),
                        group_payload(&updated)?,
                        now,
                    )?);
                    groups_updated += 1;
                }
            }
        }

        for host in &bundle.hosts {
            match host.action {
                ImportWriteAction::Skip => hosts_skipped.push(host.draft.name.clone()),
                ImportWriteAction::Create => {
                    insert_import_host(&transaction, &host.id, &host.draft, &timestamp)?;
                    replace_host_tags(&transaction, &host.id, &host.draft.tags)?;
                    let created = load_host_by_id(&transaction, &host.id)?;
                    events.push(insert_event_in_tx(
                        &transaction,
                        topics::HOST_CREATED,
                        Some(host.id.as_str()),
                        Some(&meta.request_id),
                        host_payload(&created)?,
                        now,
                    )?);
                    hosts_created.push(HostImportRef {
                        id: host.id.clone(),
                        name: host.draft.name.clone(),
                    });
                }
                ImportWriteAction::Update => {
                    let expected = host.existing_revision.ok_or_else(|| {
                        SkeinError::internal("host import update is missing existing revision")
                    })?;
                    update_import_host(&transaction, &host.id, &host.draft, expected, &timestamp)?;
                    replace_host_tags(&transaction, &host.id, &host.draft.tags)?;
                    let updated = load_host_by_id(&transaction, &host.id)?;
                    events.push(insert_event_in_tx(
                        &transaction,
                        topics::HOST_UPDATED,
                        Some(host.id.as_str()),
                        Some(&meta.request_id),
                        host_payload(&updated)?,
                        now,
                    )?);
                    hosts_updated.push(HostImportRef {
                        id: host.id.clone(),
                        name: host.draft.name.clone(),
                    });
                }
            }
        }

        let result = HostImportResult {
            conflict_policy: bundle.conflict_policy,
            groups_created,
            groups_updated,
            hosts_created,
            hosts_updated,
            hosts_skipped,
            hosts_renamed: bundle.hosts_renamed.clone(),
            warnings: bundle.warnings.clone(),
        };
        let result_json = serde_json::to_value(&result)
            .map_err(|error| SkeinError::internal(format!("serialize import result: {error}")))?;
        insert_audit_in_tx(
            &transaction,
            &success_audit(meta, "import", "hosts", AuditOutcome::Success),
        )?;
        events.push(insert_event_in_tx(
            &transaction,
            topics::HOST_IMPORTED,
            None,
            Some(&meta.request_id),
            json!({ "result": result_json }),
            now,
        )?);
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
            .map_err(|error| SkeinError::internal(format!("commit host import: {error}")))?;

        Ok(HostImportOutcome {
            result,
            replayed: false,
            events,
        })
    }
}

fn insert_import_host(
    transaction: &rusqlite::Transaction<'_>,
    id: &HostId,
    draft: &HostDraft,
    timestamp: &str,
) -> SkeinResult<()> {
    let ssh_preferences_json = serde_json::to_string(&draft.ssh_algorithms)
        .map_err(|error| SkeinError::internal(format!("serialize ssh preferences: {error}")))?;
    let jump_host_ids_json = serde_json::to_string(&draft.jump_host_ids)
        .map_err(|error| SkeinError::internal(format!("serialize jump_host_ids: {error}")))?;
    transaction
        .execute(
            "INSERT INTO hosts
                (id, name, hostname, port, username, description, group_id,
                 credential_ref, network_node_id, jump_host_ids_json, proxy_url,
                 proxy_credential_ref, connect_timeout_ms, keepalive_interval_s,
                 keepalive_max_misses, encoding, host_key_policy, known_hosts_path,
                 host_key_pin, ssh_preferences_json, reconnect_enabled,
                 reconnect_max_attempts, reconnect_initial_delay_ms,
                 reconnect_max_delay_ms, revision, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                     ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, 1, ?25, ?25)",
            params![
                id.as_str(),
                draft.name,
                draft.hostname,
                draft.port,
                draft.username,
                draft.description,
                draft.group_id.as_ref().map(GroupId::as_str),
                draft.credential_ref.as_ref().map(|value| value.as_str()),
                draft.network_node_id.as_ref().map(|value| value.as_str()),
                jump_host_ids_json,
                draft.proxy_url,
                draft
                    .proxy_credential_ref
                    .as_ref()
                    .map(|value| value.as_str()),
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
                timestamp,
            ],
        )
        .map_err(|error| {
            if is_constraint_message(&error, "FOREIGN KEY") {
                SkeinError::validation("group_id does not exist")
            } else {
                SkeinError::internal(format!("insert imported host: {error}"))
            }
        })?;
    Ok(())
}

fn update_import_host(
    transaction: &rusqlite::Transaction<'_>,
    id: &HostId,
    draft: &HostDraft,
    expected_revision: u64,
    timestamp: &str,
) -> SkeinResult<()> {
    let ssh_preferences_json = serde_json::to_string(&draft.ssh_algorithms)
        .map_err(|error| SkeinError::internal(format!("serialize ssh preferences: {error}")))?;
    let jump_host_ids_json = serde_json::to_string(&draft.jump_host_ids)
        .map_err(|error| SkeinError::internal(format!("serialize jump_host_ids: {error}")))?;
    let changed = transaction
        .execute(
            "UPDATE hosts SET
                name = ?1, hostname = ?2, port = ?3, username = ?4, description = ?5,
                group_id = ?6, credential_ref = ?7, network_node_id = ?8,
                jump_host_ids_json = ?9, proxy_url = ?10, proxy_credential_ref = ?11,
                connect_timeout_ms = ?12, keepalive_interval_s = ?13,
                keepalive_max_misses = ?14, encoding = ?15, host_key_policy = ?16,
                known_hosts_path = ?17, host_key_pin = ?18, ssh_preferences_json = ?19,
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
                draft.group_id.as_ref().map(GroupId::as_str),
                draft.credential_ref.as_ref().map(|value| value.as_str()),
                draft.network_node_id.as_ref().map(|value| value.as_str()),
                jump_host_ids_json,
                draft.proxy_url,
                draft
                    .proxy_credential_ref
                    .as_ref()
                    .map(|value| value.as_str()),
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
                timestamp,
                id.as_str(),
                expected_revision as i64,
            ],
        )
        .map_err(|error| {
            if is_constraint_message(&error, "FOREIGN KEY") {
                SkeinError::validation("group_id does not exist")
            } else {
                SkeinError::internal(format!("update imported host: {error}"))
            }
        })?;
    if changed == 0 {
        return Err(SkeinError::conflict(format!(
            "host {id} changed during import"
        )));
    }
    Ok(())
}

fn group_payload(group: &Group) -> SkeinResult<serde_json::Value> {
    serde_json::to_value(group)
        .map_err(|error| SkeinError::internal(format!("serialize group: {error}")))
}

fn host_payload(host: &Host) -> SkeinResult<serde_json::Value> {
    serde_json::to_value(host)
        .map_err(|error| SkeinError::internal(format!("serialize host: {error}")))
}

fn import_group_error(error: rusqlite::Error, action: &str) -> SkeinError {
    if is_constraint_message(&error, "groups.name") {
        SkeinError::conflict("a group with this name already exists")
    } else {
        SkeinError::internal(format!("{action} imported group: {error}"))
    }
}
