//! Persistence and integration ports consumed by domain services.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use vela_types::AuditOutcome;
use vela_types::{
    AuditId, DeleteResult, ErrorCode, EventEnvelope, Group, GroupId, GroupList, Host, HostDraft,
    HostId, HostListQuery, Operation, OperationId, OperationList, OperationListQuery, Page,
    RequestId, VelaResult,
};

use crate::model::GroupDraft;

#[derive(Debug, Clone)]
pub struct MutationMeta {
    pub method: String,
    pub request_id: RequestId,
    pub actor: String,
    pub idempotency_key: Option<String>,
    pub request_hash: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MutationOutcome<T> {
    pub value: T,
    pub replayed: bool,
    pub event: Option<EventEnvelope>,
}

impl<T> MutationOutcome<T> {
    pub fn fresh(value: T, event: Option<EventEnvelope>) -> Self {
        Self {
            value,
            replayed: false,
            event,
        }
    }
}

pub trait HostRepository: Send + Sync {
    /// Returns a previously stored idempotent result. Returns
    /// `idempotency_conflict` when the key exists with a different request.
    fn lookup_idempotency(
        &self,
        key: &str,
        method: &str,
        request_hash: &str,
    ) -> VelaResult<Option<Value>>;
    fn list_hosts(&self, query: &HostListQuery) -> VelaResult<Page<Host>>;
    fn get_host(&self, id: &HostId) -> VelaResult<Host>;
    fn create_host(
        &self,
        id: HostId,
        draft: HostDraft,
        meta: &MutationMeta,
    ) -> VelaResult<MutationOutcome<Host>>;
    fn update_host(
        &self,
        id: &HostId,
        draft: HostDraft,
        expected_revision: u64,
        meta: &MutationMeta,
    ) -> VelaResult<MutationOutcome<Host>>;
    fn delete_host(
        &self,
        id: &HostId,
        expected_revision: Option<u64>,
        meta: &MutationMeta,
    ) -> VelaResult<MutationOutcome<DeleteResult>>;
    fn hosts_referencing_jump_host(&self, _id: &HostId) -> VelaResult<Vec<String>> {
        Ok(Vec::new())
    }
}

pub trait GroupRepository: Send + Sync {
    fn lookup_idempotency(
        &self,
        key: &str,
        method: &str,
        request_hash: &str,
    ) -> VelaResult<Option<Value>>;
    fn list_groups(&self) -> VelaResult<GroupList>;
    fn get_group(&self, id: &GroupId) -> VelaResult<Group>;
    fn create_group(
        &self,
        id: GroupId,
        draft: GroupDraft,
        meta: &MutationMeta,
    ) -> VelaResult<MutationOutcome<Group>>;
    fn update_group(
        &self,
        id: &GroupId,
        draft: GroupDraft,
        expected_revision: u64,
        meta: &MutationMeta,
    ) -> VelaResult<MutationOutcome<Group>>;
    fn delete_group(
        &self,
        id: &GroupId,
        expected_revision: Option<u64>,
        meta: &MutationMeta,
    ) -> VelaResult<MutationOutcome<DeleteResult>>;
}

pub trait OperationRepository: Send + Sync {
    fn create_operation(&self, operation: Operation) -> VelaResult<()>;
    fn get_operation(&self, id: &OperationId) -> VelaResult<Operation>;
    fn list_operations(&self, query: &OperationListQuery) -> VelaResult<OperationList>;
    fn update_operation(&self, operation: &Operation) -> VelaResult<()>;
    fn mark_interrupted_operations(&self) -> VelaResult<u32>;
    fn append_event(
        &self,
        topic: &str,
        resource_id: Option<&str>,
        request_id: Option<&RequestId>,
        payload: Value,
    ) -> VelaResult<EventEnvelope>;
}

pub trait SettingsRepository: Send + Sync {
    fn get_setting(&self, key: &str) -> VelaResult<Option<Value>>;
}

pub trait HealthRepository: Send + Sync {
    fn schema_version(&self) -> VelaResult<u32>;
    fn event_seq(&self) -> VelaResult<u64>;
    fn count_running_operations(&self) -> VelaResult<u32>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: AuditId,
    pub ts: DateTime<Utc>,
    pub request_id: Option<RequestId>,
    pub actor: String,
    pub method: String,
    pub resource_type: Option<String>,
    pub resource_id: Option<String>,
    pub outcome: AuditOutcome,
    pub error_code: Option<ErrorCode>,
    pub idempotency_key: Option<String>,
    pub details: Option<Value>,
}

impl AuditEntry {
    pub fn new(actor: impl Into<String>, method: impl Into<String>) -> Self {
        Self {
            id: AuditId::new(),
            ts: Utc::now(),
            request_id: None,
            actor: actor.into(),
            method: method.into(),
            resource_type: None,
            resource_id: None,
            outcome: AuditOutcome::Success,
            error_code: None,
            idempotency_key: None,
            details: None,
        }
    }
}

pub trait AuditRepository: Send + Sync {
    fn record_audit(&self, entry: AuditEntry) -> VelaResult<()>;
}

pub trait EventPublisher: Send + Sync {
    fn publish(&self, event: EventEnvelope);
}

#[derive(Debug, Default)]
pub struct NoopEventPublisher;

impl EventPublisher for NoopEventPublisher {
    fn publish(&self, _event: EventEnvelope) {}
}
