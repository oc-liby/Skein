use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::Value;
use skein_types::{
    DeleteResult, ErrorCode, EventEnvelope, ForwardId, ForwardProtocol, ForwardSpec,
    ForwardStateEvent, ForwardStatus, NetworkId, NodeId, RequestId, ServiceId, ServiceSpec,
    ServiceTargetBinding, SkeinError, SkeinResult, TargetPolicy, events::topics,
};

use crate::sqlite::{
    SqliteStore, format_timestamp, insert_event_in_tx, is_constraint_message, parse_timestamp,
};

const SERVICE_SELECT: &str = "
    SELECT id, network_id, name, node_id, protocol, remote_virtual_ip,
           remote_port, policy_json, revision, created_at, updated_at,
           target_binding_json
    FROM services
";

const FORWARD_SELECT: &str = "
    SELECT id, name, service_id, network_id, node_id, protocol, bind_address,
           local_port, remote_virtual_ip, remote_port, enabled, status,
           max_connections, idle_timeout_ms, allow_non_loopback,
           last_error_json, revision, created_at, updated_at,
           target_binding_json
    FROM forwards
";

fn row_error(context: &str, error: rusqlite::Error) -> SkeinError {
    SkeinError::internal(format!("read {context} row: {error}"))
}

fn decode_service_row(row: &Row<'_>) -> SkeinResult<ServiceSpec> {
    let id_raw: String = row.get(0).map_err(|error| row_error("service", error))?;
    let id = ServiceId::parse(&id_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt service id: {error}")))?;
    let network_raw: String = row.get(1).map_err(|error| row_error("service", error))?;
    let network_id = NetworkId::parse(&network_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt service network id: {error}")))?;
    let node_raw: String = row.get(3).map_err(|error| row_error("service", error))?;
    let node_id = NodeId::parse(&node_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt service node id: {error}")))?;
    let protocol_raw: String = row.get(4).map_err(|error| row_error("service", error))?;
    let protocol = ForwardProtocol::parse(&protocol_raw).ok_or_else(|| {
        SkeinError::internal(format!("unknown stored service protocol `{protocol_raw}`"))
    })?;
    let policy_raw: String = row.get(7).map_err(|error| row_error("service", error))?;
    let policy: TargetPolicy = serde_json::from_str(&policy_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt service policy: {error}")))?;
    let binding_raw: String = row.get(11).map_err(|error| row_error("service", error))?;
    let target_binding: ServiceTargetBinding =
        serde_json::from_str(&binding_raw).map_err(|error| {
            SkeinError::internal(format!("corrupt service target binding: {error}"))
        })?;
    let created_raw: String = row.get(9).map_err(|error| row_error("service", error))?;
    let updated_raw: String = row.get(10).map_err(|error| row_error("service", error))?;
    Ok(ServiceSpec {
        id,
        network_id,
        name: row.get(2).map_err(|error| row_error("service", error))?,
        node_id,
        protocol,
        remote_virtual_ip: row.get(5).map_err(|error| row_error("service", error))?,
        remote_port: row
            .get::<_, i64>(6)
            .map_err(|error| row_error("service", error))?
            .clamp(0, i64::from(u16::MAX)) as u16,
        policy,
        target_binding,
        revision: row
            .get::<_, i64>(8)
            .map_err(|error| row_error("service", error))?
            .max(0) as u64,
        created_at: parse_timestamp("service created_at", &created_raw)?,
        updated_at: parse_timestamp("service updated_at", &updated_raw)?,
    })
}

fn decode_forward_row(row: &Row<'_>) -> SkeinResult<ForwardSpec> {
    let id_raw: String = row.get(0).map_err(|error| row_error("forward", error))?;
    let id = ForwardId::parse(&id_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt forward id: {error}")))?;
    let service_raw: String = row.get(2).map_err(|error| row_error("forward", error))?;
    let service_id = ServiceId::parse(&service_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt forward service id: {error}")))?;
    let network_raw: String = row.get(3).map_err(|error| row_error("forward", error))?;
    let network_id = NetworkId::parse(&network_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt forward network id: {error}")))?;
    let node_raw: String = row.get(4).map_err(|error| row_error("forward", error))?;
    let node_id = NodeId::parse(&node_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt forward node id: {error}")))?;
    let protocol_raw: String = row.get(5).map_err(|error| row_error("forward", error))?;
    let protocol = ForwardProtocol::parse(&protocol_raw).ok_or_else(|| {
        SkeinError::internal(format!("unknown stored forward protocol `{protocol_raw}`"))
    })?;
    let status_raw: String = row.get(11).map_err(|error| row_error("forward", error))?;
    let status = ForwardStatus::parse(&status_raw).ok_or_else(|| {
        SkeinError::internal(format!("unknown stored forward status `{status_raw}`"))
    })?;
    let last_error_raw: Option<String> =
        row.get(15).map_err(|error| row_error("forward", error))?;
    let last_error = last_error_raw
        .map(|raw| {
            serde_json::from_str::<SkeinError>(&raw).map_err(|error| {
                SkeinError::internal(format!("corrupt forward last_error: {error}"))
            })
        })
        .transpose()?;
    let created_raw: String = row.get(17).map_err(|error| row_error("forward", error))?;
    let updated_raw: String = row.get(18).map_err(|error| row_error("forward", error))?;
    let binding_raw: String = row.get(19).map_err(|error| row_error("forward", error))?;
    let target_binding: ServiceTargetBinding =
        serde_json::from_str(&binding_raw).map_err(|error| {
            SkeinError::internal(format!("corrupt forward target binding: {error}"))
        })?;
    Ok(ForwardSpec {
        id,
        name: row.get(1).map_err(|error| row_error("forward", error))?,
        network_id,
        service_id,
        node_id,
        protocol,
        bind_address: row.get(6).map_err(|error| row_error("forward", error))?,
        local_port: row
            .get::<_, i64>(7)
            .map_err(|error| row_error("forward", error))?
            .clamp(0, i64::from(u16::MAX)) as u16,
        remote_virtual_ip: row.get(8).map_err(|error| row_error("forward", error))?,
        remote_port: row
            .get::<_, i64>(9)
            .map_err(|error| row_error("forward", error))?
            .clamp(0, i64::from(u16::MAX)) as u16,
        target_binding,
        enabled: row
            .get::<_, i64>(10)
            .map_err(|error| row_error("forward", error))?
            != 0,
        status,
        max_connections: row
            .get::<_, i64>(12)
            .map_err(|error| row_error("forward", error))?
            .max(0) as u32,
        idle_timeout_ms: row
            .get::<_, i64>(13)
            .map_err(|error| row_error("forward", error))?
            .max(0) as u64,
        allow_non_loopback: row
            .get::<_, i64>(14)
            .map_err(|error| row_error("forward", error))?
            != 0,
        last_error,
        revision: row
            .get::<_, i64>(16)
            .map_err(|error| row_error("forward", error))?
            .max(0) as u64,
        created_at: parse_timestamp("forward created_at", &created_raw)?,
        updated_at: parse_timestamp("forward updated_at", &updated_raw)?,
    })
}

fn load_service(connection: &Connection, id: &ServiceId) -> SkeinResult<ServiceSpec> {
    let sql = format!("{SERVICE_SELECT} WHERE id = ?1");
    let mut statement = connection
        .prepare(&sql)
        .map_err(|error| SkeinError::internal(format!("prepare service lookup: {error}")))?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(|error| SkeinError::internal(format!("query service: {error}")))?;
    let Some(row) = rows
        .next()
        .map_err(|error| SkeinError::internal(format!("read service row: {error}")))?
    else {
        return Err(SkeinError::not_found(format!("service {id} not found")));
    };
    decode_service_row(row)
}

fn load_forward(connection: &Connection, id: &ForwardId) -> SkeinResult<ForwardSpec> {
    let sql = format!("{FORWARD_SELECT} WHERE id = ?1");
    let mut statement = connection
        .prepare(&sql)
        .map_err(|error| SkeinError::internal(format!("prepare forward lookup: {error}")))?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(|error| SkeinError::internal(format!("query forward: {error}")))?;
    let Some(row) = rows
        .next()
        .map_err(|error| SkeinError::internal(format!("read forward row: {error}")))?
    else {
        return Err(SkeinError::not_found(format!("forward {id} not found")));
    };
    decode_forward_row(row)
}

fn decode_services(connection: &Connection, sql: &str) -> SkeinResult<Vec<ServiceSpec>> {
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| SkeinError::internal(format!("prepare service list: {error}")))?;
    let mut rows = statement
        .query([])
        .map_err(|error| SkeinError::internal(format!("query service list: {error}")))?;
    let mut items = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|error| SkeinError::internal(format!("read service list: {error}")))?
    {
        items.push(decode_service_row(row)?);
    }
    Ok(items)
}

fn decode_forwards(connection: &Connection, sql: &str) -> SkeinResult<Vec<ForwardSpec>> {
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| SkeinError::internal(format!("prepare forward list: {error}")))?;
    let mut rows = statement
        .query([])
        .map_err(|error| SkeinError::internal(format!("query forward list: {error}")))?;
    let mut items = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|error| SkeinError::internal(format!("read forward list: {error}")))?
    {
        items.push(decode_forward_row(row)?);
    }
    Ok(items)
}

fn revision_conflict(entity: &str, expected: u64, current: u64) -> SkeinError {
    SkeinError::new(
        ErrorCode::Conflict,
        format!("{entity} revision mismatch: expected {expected}, current {current}"),
    )
    .with_details(serde_json::json!({
        "expected_revision": expected,
        "current_revision": current,
    }))
}

fn event_value<T: serde::Serialize>(context: &str, value: &T) -> SkeinResult<Value> {
    serde_json::to_value(value)
        .map_err(|error| SkeinError::internal(format!("serialize {context}: {error}")))
}

impl SqliteStore {
    pub fn list_services(&self) -> SkeinResult<Vec<ServiceSpec>> {
        let connection = self.lock_connection()?;
        decode_services(
            &connection,
            &format!("{SERVICE_SELECT} ORDER BY name COLLATE NOCASE ASC, id ASC"),
        )
    }

    pub fn get_service(&self, id: &ServiceId) -> SkeinResult<ServiceSpec> {
        let connection = self.lock_connection()?;
        load_service(&connection, id)
    }

    pub fn find_service_by_name(
        &self,
        network_id: &NetworkId,
        name: &str,
    ) -> SkeinResult<Option<ServiceSpec>> {
        let connection = self.lock_connection()?;
        let sql =
            format!("{SERVICE_SELECT} WHERE network_id = ?1 AND name = ?2 COLLATE NOCASE LIMIT 1");
        let mut statement = connection.prepare(&sql).map_err(|error| {
            SkeinError::internal(format!("prepare service name lookup: {error}"))
        })?;
        let mut rows = statement
            .query(params![network_id.as_str(), name])
            .map_err(|error| SkeinError::internal(format!("query service name: {error}")))?;
        let Some(row) = rows
            .next()
            .map_err(|error| SkeinError::internal(format!("read service name row: {error}")))?
        else {
            return Ok(None);
        };
        decode_service_row(row).map(Some)
    }

    pub fn insert_service(
        &self,
        spec: &ServiceSpec,
        request_id: Option<&RequestId>,
    ) -> SkeinResult<(ServiceSpec, EventEnvelope)> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin service create: {error}")))?;
        let policy_json = serde_json::to_string(&spec.policy)
            .map_err(|error| SkeinError::internal(format!("serialize service policy: {error}")))?;
        let target_binding_json = serde_json::to_string(&spec.target_binding)
            .map_err(|error| SkeinError::internal(format!("serialize target binding: {error}")))?;
        transaction
            .execute(
                "INSERT INTO services
                    (id, network_id, name, node_id, protocol, remote_virtual_ip,
                     remote_port, policy_json, target_binding_json, revision, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?10)",
                params![
                    spec.id.as_str(),
                    spec.network_id.as_str(),
                    spec.name,
                    spec.node_id.as_str(),
                    spec.protocol.as_str(),
                    spec.remote_virtual_ip,
                    spec.remote_port,
                    policy_json,
                    target_binding_json,
                    format_timestamp(spec.created_at),
                ],
            )
            .map_err(|error| {
                if is_constraint_message(&error, "UNIQUE") {
                    SkeinError::conflict(format!(
                        "service name `{}` already exists in network {}",
                        spec.name, spec.network_id
                    ))
                    .with_details(serde_json::json!({ "reason": "service_name_conflict" }))
                } else {
                    SkeinError::internal(format!("insert service: {error}"))
                }
            })?;
        let created = load_service(&transaction, &spec.id)?;
        let event = insert_event_in_tx(
            &transaction,
            topics::SERVICE_CREATED,
            Some(spec.id.as_str()),
            request_id,
            event_value("service created event", &created)?,
            Utc::now(),
        )?;
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit service create: {error}")))?;
        Ok((created, event))
    }

    pub fn update_service(
        &self,
        spec: &ServiceSpec,
        expected_revision: u64,
        request_id: Option<&RequestId>,
    ) -> SkeinResult<(ServiceSpec, EventEnvelope)> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin service update: {error}")))?;
        let policy_json = serde_json::to_string(&spec.policy)
            .map_err(|error| SkeinError::internal(format!("serialize service policy: {error}")))?;
        let target_binding_json = serde_json::to_string(&spec.target_binding)
            .map_err(|error| SkeinError::internal(format!("serialize target binding: {error}")))?;
        let now = Utc::now();
        let changed = transaction
            .execute(
                "UPDATE services SET
                    name = ?1, node_id = ?2, protocol = ?3,
                    remote_virtual_ip = ?4, remote_port = ?5, policy_json = ?6,
                    target_binding_json = ?7, revision = revision + 1, updated_at = ?8
                 WHERE id = ?9 AND revision = ?10",
                params![
                    spec.name,
                    spec.node_id.as_str(),
                    spec.protocol.as_str(),
                    spec.remote_virtual_ip,
                    spec.remote_port,
                    policy_json,
                    target_binding_json,
                    format_timestamp(now),
                    spec.id.as_str(),
                    expected_revision as i64,
                ],
            )
            .map_err(|error| {
                if is_constraint_message(&error, "UNIQUE") {
                    SkeinError::conflict(format!(
                        "service name `{}` already exists in network {}",
                        spec.name, spec.network_id
                    ))
                    .with_details(serde_json::json!({ "reason": "service_name_conflict" }))
                } else {
                    SkeinError::internal(format!("update service: {error}"))
                }
            })?;
        if changed == 0 {
            let current: Option<u64> = transaction
                .query_row(
                    "SELECT revision FROM services WHERE id = ?1",
                    params![spec.id.as_str()],
                    |row| row.get::<_, i64>(0).map(|value| value.max(0) as u64),
                )
                .optional()
                .map_err(|error| SkeinError::internal(format!("read service revision: {error}")))?;
            return match current {
                None => Err(SkeinError::not_found(format!(
                    "service {} not found",
                    spec.id
                ))),
                Some(current) => Err(revision_conflict("service", expected_revision, current)),
            };
        }
        let updated = load_service(&transaction, &spec.id)?;
        let event = insert_event_in_tx(
            &transaction,
            topics::SERVICE_UPDATED,
            Some(spec.id.as_str()),
            request_id,
            event_value("service updated event", &updated)?,
            now,
        )?;
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit service update: {error}")))?;
        Ok((updated, event))
    }

    pub fn services_referenced_by_forwards(&self, id: &ServiceId) -> SkeinResult<Vec<String>> {
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare("SELECT id FROM forwards WHERE service_id = ?1 ORDER BY id")
            .map_err(|error| {
                SkeinError::internal(format!("prepare service references: {error}"))
            })?;
        let rows = statement
            .query_map(params![id.as_str()], |row| row.get::<_, String>(0))
            .map_err(|error| SkeinError::internal(format!("query service references: {error}")))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|error| {
                SkeinError::internal(format!("read service reference: {error}"))
            })?);
        }
        Ok(items)
    }

    pub fn delete_service(
        &self,
        id: &ServiceId,
        expected_revision: Option<u64>,
        request_id: Option<&RequestId>,
    ) -> SkeinResult<(DeleteResult, EventEnvelope)> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin service delete: {error}")))?;
        let current: Option<u64> = transaction
            .query_row(
                "SELECT revision FROM services WHERE id = ?1",
                params![id.as_str()],
                |row| row.get::<_, i64>(0).map(|value| value.max(0) as u64),
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("read service revision: {error}")))?;
        let Some(current) = current else {
            return Err(SkeinError::not_found(format!("service {id} not found")));
        };
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict("service", expected, current));
        }
        transaction
            .execute("DELETE FROM services WHERE id = ?1", params![id.as_str()])
            .map_err(|error| {
                if is_constraint_message(&error, "FOREIGN KEY") {
                    SkeinError::conflict(format!("service {id} is still used by a forward"))
                        .with_details(serde_json::json!({ "reason": "service_in_use" }))
                } else {
                    SkeinError::internal(format!("delete service: {error}"))
                }
            })?;
        let result = DeleteResult {
            id: id.to_string(),
            deleted: true,
        };
        let event = insert_event_in_tx(
            &transaction,
            topics::SERVICE_DELETED,
            Some(id.as_str()),
            request_id,
            event_value("service deleted event", &result)?,
            Utc::now(),
        )?;
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit service delete: {error}")))?;
        Ok((result, event))
    }

    pub fn list_forwards(&self) -> SkeinResult<Vec<ForwardSpec>> {
        let connection = self.lock_connection()?;
        decode_forwards(
            &connection,
            &format!("{FORWARD_SELECT} ORDER BY created_at ASC, id ASC"),
        )
    }

    pub fn list_enabled_forwards(&self) -> SkeinResult<Vec<ForwardSpec>> {
        let connection = self.lock_connection()?;
        decode_forwards(
            &connection,
            &format!("{FORWARD_SELECT} WHERE enabled = 1 ORDER BY created_at ASC, id ASC"),
        )
    }

    pub fn get_forward(&self, id: &ForwardId) -> SkeinResult<ForwardSpec> {
        let connection = self.lock_connection()?;
        load_forward(&connection, id)
    }

    pub fn find_forward_by_bind(
        &self,
        protocol: ForwardProtocol,
        bind_address: &str,
        local_port: u16,
        exclude: Option<&ForwardId>,
    ) -> SkeinResult<Option<ForwardSpec>> {
        let connection = self.lock_connection()?;
        let sql = format!(
            "{FORWARD_SELECT}
             WHERE protocol = ?1 AND local_port = ?2 AND bind_address = ?3
             LIMIT 2"
        );
        let mut statement = connection.prepare(&sql).map_err(|error| {
            SkeinError::internal(format!("prepare forward bind lookup: {error}"))
        })?;
        let mut rows = statement
            .query(params![protocol.as_str(), local_port, bind_address])
            .map_err(|error| SkeinError::internal(format!("query forward bind: {error}")))?;
        let mut items = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| SkeinError::internal(format!("read forward bind: {error}")))?
        {
            let spec = decode_forward_row(row)?;
            if exclude.is_some_and(|id| id == &spec.id) {
                continue;
            }
            items.push(spec);
        }
        Ok(items.into_iter().next())
    }

    pub fn forwards_on_port(
        &self,
        protocol: ForwardProtocol,
        local_port: u16,
        exclude: Option<&ForwardId>,
    ) -> SkeinResult<Vec<ForwardSpec>> {
        let connection = self.lock_connection()?;
        let sql = format!("{FORWARD_SELECT} WHERE protocol = ?1 AND local_port = ?2 ORDER BY id");
        let mut statement = connection.prepare(&sql).map_err(|error| {
            SkeinError::internal(format!("prepare forward port lookup: {error}"))
        })?;
        let mut rows = statement
            .query(params![protocol.as_str(), local_port])
            .map_err(|error| SkeinError::internal(format!("query forward port: {error}")))?;
        let mut items = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| SkeinError::internal(format!("read forward port: {error}")))?
        {
            let spec = decode_forward_row(row)?;
            if exclude.is_some_and(|id| id == &spec.id) {
                continue;
            }
            items.push(spec);
        }
        Ok(items)
    }

    pub fn insert_forward(
        &self,
        spec: &ForwardSpec,
        request_id: Option<&RequestId>,
    ) -> SkeinResult<(ForwardSpec, EventEnvelope)> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin forward create: {error}")))?;
        let last_error_json = spec
            .last_error
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| SkeinError::internal(format!("serialize forward error: {error}")))?;
        let target_binding_json = serde_json::to_string(&spec.target_binding)
            .map_err(|error| SkeinError::internal(format!("serialize target binding: {error}")))?;
        transaction
            .execute(
                "INSERT INTO forwards
                    (id, name, service_id, network_id, node_id, protocol, bind_address,
                     local_port, remote_virtual_ip, remote_port, target_binding_json, enabled, status,
                     max_connections, idle_timeout_ms, allow_non_loopback,
                     last_error_json, revision, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                         ?13, ?14, ?15, ?16, ?17, 1, ?18, ?18)",
                params![
                    spec.id.as_str(),
                    spec.name,
                    spec.service_id.as_str(),
                    spec.network_id.as_str(),
                    spec.node_id.as_str(),
                    spec.protocol.as_str(),
                    spec.bind_address,
                    spec.local_port,
                    spec.remote_virtual_ip,
                    spec.remote_port,
                    target_binding_json,
                    i64::from(spec.enabled),
                    spec.status.as_str(),
                    spec.max_connections,
                    spec.idle_timeout_ms as i64,
                    i64::from(spec.allow_non_loopback),
                    last_error_json,
                    format_timestamp(spec.created_at),
                ],
            )
            .map_err(|error| {
                if is_constraint_message(&error, "FOREIGN KEY") {
                    SkeinError::not_found(format!("service {} not found", spec.service_id))
                } else if is_constraint_message(&error, "UNIQUE") {
                    SkeinError::conflict("forward name or local bind already exists").with_details(
                        serde_json::json!({
                            "reason": "forward_conflict",
                            "bind_address": spec.bind_address,
                            "local_port": spec.local_port,
                            "protocol": spec.protocol.as_str(),
                        }),
                    )
                } else {
                    SkeinError::internal(format!("insert forward: {error}"))
                }
            })?;
        let created = load_forward(&transaction, &spec.id)?;
        let event = insert_event_in_tx(
            &transaction,
            topics::FORWARD_CREATED,
            Some(spec.id.as_str()),
            request_id,
            event_value("forward created event", &created)?,
            Utc::now(),
        )?;
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit forward create: {error}")))?;
        Ok((created, event))
    }

    pub fn update_forward(
        &self,
        spec: &ForwardSpec,
        expected_revision: u64,
        request_id: Option<&RequestId>,
    ) -> SkeinResult<(ForwardSpec, EventEnvelope)> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin forward update: {error}")))?;
        let last_error_json = spec
            .last_error
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| SkeinError::internal(format!("serialize forward error: {error}")))?;
        let target_binding_json = serde_json::to_string(&spec.target_binding)
            .map_err(|error| SkeinError::internal(format!("serialize target binding: {error}")))?;
        let now = Utc::now();
        let changed = transaction
            .execute(
                "UPDATE forwards SET
                    name = ?1, service_id = ?2, network_id = ?3, node_id = ?4,
                    protocol = ?5, bind_address = ?6, local_port = ?7,
                    remote_virtual_ip = ?8, remote_port = ?9, target_binding_json = ?10,
                    enabled = ?11, status = ?12, max_connections = ?13,
                    idle_timeout_ms = ?14, allow_non_loopback = ?15,
                    last_error_json = ?16, revision = revision + 1, updated_at = ?17
                 WHERE id = ?18 AND revision = ?19",
                params![
                    spec.name,
                    spec.service_id.as_str(),
                    spec.network_id.as_str(),
                    spec.node_id.as_str(),
                    spec.protocol.as_str(),
                    spec.bind_address,
                    spec.local_port,
                    spec.remote_virtual_ip,
                    spec.remote_port,
                    target_binding_json,
                    i64::from(spec.enabled),
                    spec.status.as_str(),
                    spec.max_connections,
                    spec.idle_timeout_ms as i64,
                    i64::from(spec.allow_non_loopback),
                    last_error_json,
                    format_timestamp(now),
                    spec.id.as_str(),
                    expected_revision as i64,
                ],
            )
            .map_err(|error| {
                if is_constraint_message(&error, "FOREIGN KEY") {
                    SkeinError::not_found(format!("service {} not found", spec.service_id))
                } else if is_constraint_message(&error, "UNIQUE") {
                    SkeinError::conflict("forward name or local bind already exists").with_details(
                        serde_json::json!({
                            "reason": "forward_conflict",
                            "bind_address": spec.bind_address,
                            "local_port": spec.local_port,
                            "protocol": spec.protocol.as_str(),
                        }),
                    )
                } else {
                    SkeinError::internal(format!("update forward: {error}"))
                }
            })?;
        if changed == 0 {
            let current: Option<u64> = transaction
                .query_row(
                    "SELECT revision FROM forwards WHERE id = ?1",
                    params![spec.id.as_str()],
                    |row| row.get::<_, i64>(0).map(|value| value.max(0) as u64),
                )
                .optional()
                .map_err(|error| SkeinError::internal(format!("read forward revision: {error}")))?;
            return match current {
                None => Err(SkeinError::not_found(format!(
                    "forward {} not found",
                    spec.id
                ))),
                Some(current) => Err(revision_conflict("forward", expected_revision, current)),
            };
        }
        let updated = load_forward(&transaction, &spec.id)?;
        let event = insert_event_in_tx(
            &transaction,
            topics::FORWARD_UPDATED,
            Some(spec.id.as_str()),
            request_id,
            event_value("forward updated event", &updated)?,
            now,
        )?;
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit forward update: {error}")))?;
        Ok((updated, event))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_forward_state(
        &self,
        id: &ForwardId,
        enabled: Option<bool>,
        status: ForwardStatus,
        last_error: Option<&SkeinError>,
        reason: Option<&str>,
        bump_revision: bool,
        request_id: Option<&RequestId>,
    ) -> SkeinResult<Option<(ForwardSpec, EventEnvelope)>> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin forward state: {error}")))?;
        let existing = load_forward(&transaction, id)?;
        let next_enabled = enabled.unwrap_or(existing.enabled);
        let unchanged = existing.enabled == next_enabled
            && existing.status == status
            && existing.last_error.as_ref() == last_error;
        if unchanged {
            transaction
                .commit()
                .map_err(|error| SkeinError::internal(format!("commit forward state: {error}")))?;
            return Ok(None);
        }
        let last_error_json = last_error
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| SkeinError::internal(format!("serialize forward error: {error}")))?;
        let now = Utc::now();
        let revision_sql = if bump_revision {
            "revision = revision + 1,"
        } else {
            ""
        };
        let sql = format!(
            "UPDATE forwards SET enabled = ?1, status = ?2, last_error_json = ?3,
                {revision_sql} updated_at = ?4 WHERE id = ?5"
        );
        transaction
            .execute(
                &sql,
                params![
                    i64::from(next_enabled),
                    status.as_str(),
                    last_error_json,
                    format_timestamp(now),
                    id.as_str(),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("update forward state: {error}")))?;
        let updated = load_forward(&transaction, id)?;
        let event_payload = ForwardStateEvent {
            forward_id: updated.id.clone(),
            service_id: updated.service_id.clone(),
            node_id: updated.node_id.clone(),
            previous: Some(existing.status),
            status,
            reason: reason.map(str::to_owned),
            last_error: last_error.cloned(),
            occurred_at: now,
        };
        let event = insert_event_in_tx(
            &transaction,
            topics::FORWARD_STATE,
            Some(id.as_str()),
            request_id,
            event_value("forward state event", &event_payload)?,
            now,
        )?;
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit forward state: {error}")))?;
        Ok(Some((updated, event)))
    }

    pub fn delete_forward(
        &self,
        id: &ForwardId,
        expected_revision: Option<u64>,
        request_id: Option<&RequestId>,
    ) -> SkeinResult<(DeleteResult, EventEnvelope)> {
        let mut connection = self.lock_connection()?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin forward delete: {error}")))?;
        let current: Option<u64> = transaction
            .query_row(
                "SELECT revision FROM forwards WHERE id = ?1",
                params![id.as_str()],
                |row| row.get::<_, i64>(0).map(|value| value.max(0) as u64),
            )
            .optional()
            .map_err(|error| SkeinError::internal(format!("read forward revision: {error}")))?;
        let Some(current) = current else {
            return Err(SkeinError::not_found(format!("forward {id} not found")));
        };
        if let Some(expected) = expected_revision
            && expected != current
        {
            return Err(revision_conflict("forward", expected, current));
        }
        transaction
            .execute("DELETE FROM forwards WHERE id = ?1", params![id.as_str()])
            .map_err(|error| SkeinError::internal(format!("delete forward: {error}")))?;
        let result = DeleteResult {
            id: id.to_string(),
            deleted: true,
        };
        let event = insert_event_in_tx(
            &transaction,
            topics::FORWARD_DELETED,
            Some(id.as_str()),
            request_id,
            event_value("forward deleted event", &result)?,
            Utc::now(),
        )?;
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit forward delete: {error}")))?;
        Ok((result, event))
    }
}
