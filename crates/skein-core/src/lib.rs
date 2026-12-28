//! Product-agnostic domain rules and application services shared by the
//! daemon, future GUI backend commands, and integration tests.

pub mod canonical;
pub mod credentials;
pub mod encoding;
pub mod forward;
pub mod model;
pub mod ports;
pub mod proxy;
pub mod redaction;
pub mod ring_buffer;
pub mod services;
pub mod settings;
pub mod sftp;
pub mod ssh;
pub mod validation;

pub use canonical::{canonical_json, request_hash};
pub use forward::{
    ForwardRuntimeConfig, RunningForward, check_local_port_available, start_forward,
};
pub use model::{GroupDraft, MutationContext};
pub use ports::{
    AuditEntry, AuditOutcome, AuditRepository, EventPublisher, GroupRepository, HealthRepository,
    HostRepository, MutationMeta, MutationOutcome, NoopEventPublisher, OperationRepository,
    SettingsRepository,
};
pub use services::{GroupService, HostService};
