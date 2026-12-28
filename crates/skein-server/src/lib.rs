//! Self-hosted coordination/relay server configuration and protocol contracts.
//!
//! M3 implements the runtime coordination signaling listener, mTLS/QUIC with
//! TCP fallback, enrollment, relay ticket issuance, and the transparent relay
//! data plane. M5 adds multi-region scheduling, fleet-wide policy, and
//! production hardening.

pub mod admin;
pub mod bootstrap;
pub mod ca_cutover;
pub mod cluster;
pub mod config;
pub mod coordination;
pub mod metrics;
pub mod observability;
pub mod quickstart;
pub mod relay;
pub mod runtime;
pub mod shared_state;
pub mod store;
pub mod telemetry;

pub use admin::AdminClient;
pub use bootstrap::{
    CertRotateOptions, CertRotateResult, CertRotationKind, ServerInitOptions, ServerInitResult,
    ServerPaths, init_server, rotate_certificate,
};
pub use ca_cutover::{
    CA_CUTOVER_SCHEMA_VERSION, CaCutoverPhase, CaCutoverState, CaCutoverStatus,
    DEFAULT_CA_CUTOVER_GRACE_SECONDS, MAX_CA_CUTOVER_GRACE_SECONDS, begin_ca_cutover,
    ca_cutover_status, complete_ca_cutover, load_ca_cutover_state, node_trust_bundle,
    promote_ca_cutover, rollback_ca_cutover,
};
pub use cluster::{RelayLoadRecord, WeakState, WeakStateStatus, open_weak_state, select_relay};
pub use config::{
    CoordinationConfig, EffectiveServerPlan, LimitsConfig, ObservabilityConfig, RelayConfig,
    RemoteRelayConfig, RolloutConfig, ServerConfig, SharedStateConfig, TlsConfig, effective_plan,
    example_config, load_config, validate_server_config,
};
pub use quickstart::{
    BackgroundLaunch, QuickstartHost, QuickstartOptions, QuickstartPlatform, QuickstartReport,
    default_quickstart_data_dir, prepare_quickstart, prepare_quickstart_with_host,
    spawn_background_server,
};
pub use runtime::{ReloadReport, RuntimeControl, ServerRuntime};
pub use store::ServerStore;
pub use telemetry::TraceRecorder;
