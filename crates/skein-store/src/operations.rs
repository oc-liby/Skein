//! SQLite persistence for asynchronous operations and operation events.

use chrono::Utc;
use rusqlite::{TransactionBehavior, params, params_from_iter, types::Value as SqlValue};
use skein_core::OperationRepository;
use skein_types::{
    EventEnvelope, Operation, OperationId, OperationList, OperationListQuery, OperationStatus,
    RequestId, SkeinError, SkeinResult,
};

use crate::sqlite::{
    SqliteStore, format_timestamp, insert_event_in_tx, parse_json_column, parse_optional_timestamp,
    parse_timestamp, serialize_json,
};

fn decode_operation_row(row: &rusqlite::Row<'_>) -> SkeinResult<Operation> {
    let id_raw: String = row
        .get(0)
        .map_err(|error| SkeinError::internal(format!("read operation id: {error}")))?;
    let id = OperationId::parse(&id_raw)
        .map_err(|error| SkeinError::internal(format!("corrupt operation id: {error}")))?;
    let status_raw: String = row
        .get(2)
        .map_err(|error| SkeinError::internal(format!("read operation status: {error}")))?;
    let status = match status_raw.as_str() {
        "queued" => OperationStatus::Queued,
        "running" => OperationStatus::Running,
        "succeeded" => OperationStatus::Succeeded,
        "failed" => OperationStatus::Failed,
        "cancelled" => OperationStatus::Cancelled,
        "interrupted" => OperationStatus::Interrupted,
        other => {
            return Err(SkeinError::internal(format!(
                "unknown stored operation status: {other}"
            )));
        }
    };
    let created_at_raw: String = row
        .get(9)
        .map_err(|error| SkeinError::internal(format!("read operation created_at: {error}")))?;
    let request_id_raw: Option<String> = row
        .get(8)
        .map_err(|error| SkeinError::internal(format!("read operation request_id: {error}")))?;
    let request_id = request_id_raw
        .map(|raw| {
            RequestId::parse(&raw)
                .map_err(|error| SkeinError::internal(format!("corrupt request id: {error}")))
        })
        .transpose()?;
    let result_value: Option<serde_json::Value> = parse_json_column(
        "operation result",
        row.get(6)
            .map_err(|error| SkeinError::internal(format!("read operation result: {error}")))?,
    )?;
    let error_value = parse_json_column(
        "operation error",
        row.get(7)
            .map_err(|error| SkeinError::internal(format!("read operation error: {error}")))?,
    )?;

    Ok(Operation {
        id,
        kind: row
            .get(1)
            .map_err(|error| SkeinError::internal(format!("read operation kind: {error}")))?,
        status,
        resource_id: row.get(3).map_err(|error| {
            SkeinError::internal(format!("read operation resource_id: {error}"))
        })?,
        progress: row
            .get(4)
            .map_err(|error| SkeinError::internal(format!("read operation progress: {error}")))?,
        message: row
            .get(5)
            .map_err(|error| SkeinError::internal(format!("read operation message: {error}")))?,
        result: result_value,
        error: error_value,
        request_id,
        created_at: parse_timestamp("operation created_at", &created_at_raw)?,
        started_at: parse_optional_timestamp(
            "operation started_at",
            row.get(10).map_err(|error| {
                SkeinError::internal(format!("read operation started_at: {error}"))
            })?,
        )?,
        finished_at: parse_optional_timestamp(
            "operation finished_at",
            row.get(11).map_err(|error| {
                SkeinError::internal(format!("read operation finished_at: {error}"))
            })?,
        )?,
    })
}

const OPERATION_SELECT: &str = "
    SELECT id, kind, status, resource_id, progress, message, result_json, error_json,
           request_id, created_at, started_at, finished_at
    FROM operations
";

impl OperationRepository for SqliteStore {
    fn create_operation(&self, operation: Operation) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        let result_json = operation
            .result
            .as_ref()
            .map(|value| serialize_json("operation result", value))
            .transpose()?;
        let error_json = operation
            .error
            .as_ref()
            .map(|error| serialize_json("operation error", error))
            .transpose()?;
        connection
            .execute(
                "INSERT INTO operations
                    (id, kind, status, resource_id, progress, message, result_json, error_json,
                     request_id, created_at, started_at, finished_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    operation.id.as_str(),
                    operation.kind,
                    operation.status.as_str(),
                    operation.resource_id,
                    operation.progress,
                    operation.message,
                    result_json,
                    error_json,
                    operation.request_id.as_ref().map(RequestId::as_str),
                    format_timestamp(operation.created_at),
                    operation.started_at.map(format_timestamp),
                    operation.finished_at.map(format_timestamp),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("insert operation: {error}")))?;
        Ok(())
    }

    fn get_operation(&self, id: &OperationId) -> SkeinResult<Operation> {
        let connection = self.lock_connection()?;
        let sql = format!("{OPERATION_SELECT} WHERE id = ?1");
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| SkeinError::internal(format!("prepare operation lookup: {error}")))?;
        let mut rows = statement
            .query(params![id.as_str()])
            .map_err(|error| SkeinError::internal(format!("query operation: {error}")))?;
        let Some(row) = rows
            .next()
            .map_err(|error| SkeinError::internal(format!("read operation row: {error}")))?
        else {
            return Err(SkeinError::new(
                skein_types::ErrorCode::NotFound,
                format!("operation {id} not found"),
            ));
        };
        decode_operation_row(row)
    }

    fn list_operations(&self, query: &OperationListQuery) -> SkeinResult<OperationList> {
        let connection = self.lock_connection()?;
        let (filter, mut sql_params): (String, Vec<SqlValue>) = match query.status {
            Some(status) => (
                " WHERE status = ?".to_owned(),
                vec![SqlValue::Text(status.as_str().to_owned())],
            ),
            None => (String::new(), Vec::new()),
        };
        let total: i64 = connection
            .query_row(
                &format!("SELECT COUNT(*) FROM operations{filter}"),
                params_from_iter(sql_params.iter()),
                |row| row.get(0),
            )
            .map_err(|error| SkeinError::internal(format!("count operations: {error}")))?;
        let sql = format!(
            "{OPERATION_SELECT}{filter} ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?"
        );
        sql_params.push(SqlValue::Integer(i64::from(query.limit)));
        sql_params.push(SqlValue::Integer(i64::from(query.offset)));
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| SkeinError::internal(format!("prepare operation list: {error}")))?;
        let mut rows = statement
            .query(params_from_iter(sql_params.iter()))
            .map_err(|error| SkeinError::internal(format!("query operation list: {error}")))?;
        let mut items = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| SkeinError::internal(format!("read operation list row: {error}")))?
        {
            items.push(decode_operation_row(row)?);
        }
        Ok(OperationList {
            items,
            total: total as u32,
            limit: query.limit,
            offset: query.offset,
        })
    }

    fn update_operation(&self, operation: &Operation) -> SkeinResult<()> {
        let connection = self.lock_connection()?;
        let result_json = operation
            .result
            .as_ref()
            .map(|value| serialize_json("operation result", value))
            .transpose()?;
        let error_json = operation
            .error
            .as_ref()
            .map(|error| serialize_json("operation error", error))
            .transpose()?;
        let changed = connection
            .execute(
                "UPDATE operations SET
                    status = ?1, resource_id = ?2, progress = ?3, message = ?4,
                    result_json = ?5, error_json = ?6, started_at = ?7, finished_at = ?8
                 WHERE id = ?9",
                params![
                    operation.status.as_str(),
                    operation.resource_id,
                    operation.progress,
                    operation.message,
                    result_json,
                    error_json,
                    operation.started_at.map(format_timestamp),
                    operation.finished_at.map(format_timestamp),
                    operation.id.as_str(),
                ],
            )
            .map_err(|error| SkeinError::internal(format!("update operation: {error}")))?;
        if changed == 0 {
            return Err(SkeinError::not_found(format!(
                "operation {} not found",
                operation.id
            )));
        }
        Ok(())
    }

    fn mark_interrupted_operations(&self) -> SkeinResult<u32> {
        let connection = self.lock_connection()?;
        let changed = connection
            .execute(
                "UPDATE operations
                 SET status = 'interrupted',
                     message = COALESCE(message, 'daemon restarted before operation completed'),
                     finished_at = ?1
                 WHERE status IN ('queued', 'running')",
                params![format_timestamp(Utc::now())],
            )
            .map_err(|error| {
                SkeinError::internal(format!("mark interrupted operations: {error}"))
            })?;
        Ok(changed as u32)
    }

    fn append_event(
        &self,
        topic: &str,
        resource_id: Option<&str>,
        request_id: Option<&RequestId>,
        payload: serde_json::Value,
    ) -> SkeinResult<EventEnvelope> {
        let mut connection = self.lock_connection()?;
        let now = Utc::now();
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| SkeinError::internal(format!("begin append event: {error}")))?;
        let event = insert_event_in_tx(&transaction, topic, resource_id, request_id, payload, now)?;
        transaction
            .commit()
            .map_err(|error| SkeinError::internal(format!("commit append event: {error}")))?;
        Ok(event)
    }
}
