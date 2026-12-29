//! SQLite persistence for Skein. All host/group mutations run in immediate
//! transactions that also persist audit records, event outbox rows, and
//! idempotency results, giving the daemon crash-consistent write semantics.

mod audit;
mod credentials;
mod diagnostics;
mod events;
mod forward;
mod forward_traffic;
mod groups;
mod hosts;
pub mod import_export;
mod migrations;
mod network;
mod operations;
mod sessions;
mod settings;
mod sqlite;

pub use migrations::CURRENT_SCHEMA_VERSION;
pub use network::{StoredMeshGroup, StoredNetworkConfig, StoredNetworkServerTunnel};
pub use sessions::StoredSession;
pub use sqlite::SqliteStore;
