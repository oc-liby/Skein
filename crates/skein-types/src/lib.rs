//! Shared, dependency-light contracts for every Skein component.
//!
//! This crate deliberately avoids runtime, database, and transport dependencies
//! so the daemon, local CLI, GUI, node agent, and self-hosted server all speak
//! the same resource IDs, errors, events, and operation model.

pub mod audit;
pub mod credential;
pub mod diagnostics;
pub mod error;
pub mod events;
pub mod ids;
pub mod import_export;
pub mod model;
pub mod network;
pub mod operations;
pub mod rpc;
pub mod session;
pub mod settings;
pub mod sftp;
pub mod ssh;
pub mod version;

pub use audit::{AuditList, AuditOutcome, AuditQuery, AuditRecord};
pub use credential::{
    CredentialBundle, CredentialBundleImportParams, CredentialBundleImportResult,
    CredentialBundleKdf, CredentialExportParams, CredentialIdParams, CredentialImportParams,
    CredentialKind, CredentialList, CredentialMetadata, CredentialRefMapping,
    CredentialRotateParams, CredentialRotateResult, CredentialStatus, CredentialUpdateParams,
    VaultBackend,
};
pub use diagnostics::{
    DaemonDiagnostics, DatabaseDiagnostics, Diagnosis, EventDiagnostics, LogEntry, LogSummary,
    VaultDiagnostics,
};
pub use error::{ErrorCode, SkeinError, SkeinResult};
pub use events::{
    EventEnvelope, EventReplayParams, EventReplayResult, EventSubscribe, EventSubscribeResult,
};
pub use ids::{
    AuditId, CredentialRef, EventId, ForwardId, GroupId, HostId, NetworkGroupId, NetworkId,
    NetworkServerId, NodeId, OperationId, RequestId, ServiceId, SessionId, SubscriptionId,
    VirtualIpId,
};
pub use import_export::{
    ExportedGroup, ExportedHost, HOST_EXPORT_FORMAT, HOST_EXPORT_VERSION, HostExportDocument,
    HostExportParams, HostImportConflict, HostImportParams, HostImportPreview, HostImportRef,
    HostImportResult, HostImportWarning, ImportConflictPolicy, LEGACY_HOST_EXPORT_FORMAT,
};
pub use model::{
    DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_ENCODING, DEFAULT_KEEPALIVE_INTERVAL_S,
    DEFAULT_KEEPALIVE_MAX_MISSES, DEFAULT_SSH_PORT, DeleteResult, Group, GroupCreate, GroupList,
    GroupPatch, GroupRef, GroupUpdate, Host, HostCreate, HostDraft, HostListQuery, HostPatch,
    HostSort, HostUpdate, Page,
};
pub use network::{
    AgentConfig, CandidateAddr, CandidateKind, DirectMode, ForwardCreate, ForwardDeleteParams,
    ForwardIdParams, ForwardList, ForwardPatch, ForwardProtocol, ForwardSpec, ForwardStateEvent,
    ForwardStats, ForwardStatus, ForwardStatusParams, ForwardStatusSnapshot, ForwardTrafficEvent,
    ForwardTrafficHistory, ForwardTrafficHistoryParams, ForwardTrafficRetention,
    ForwardTrafficSample, ForwardUpdate, ForwardView, LoopbackProxyEvent, LoopbackProxyState,
    LoopbackProxyStatus, LoopbackServiceProxy, NetworkConfig, NetworkConnectParams,
    NetworkDirectModeParams, NetworkGroup, NetworkGroupCreateParams, NetworkGroupDeleteParams,
    NetworkGroupDeleteResult, NetworkGroupList, NetworkGroupListParams, NetworkGroupUpdateParams,
    NetworkMeshGroup, NetworkNodeList, NetworkRuntimeState, NetworkServer,
    NetworkServerCreateParams, NetworkServerDeleteResult, NetworkServerDeployParams,
    NetworkServerDeployResult, NetworkServerIdParams, NetworkServerList, NetworkServerNode,
    NetworkServerNodeList, NetworkServerNodesParams, NetworkServerUpdateParams, NetworkStatus,
    NetworkSummary, NetworkTestParams, NetworkTestResult, NetworkTokenCreateParams,
    NetworkTokenCreateResult, NodeAgentExportParams, NodeAgentExportResult, NodeDeployParams,
    NodeDeployResult, NodeEnrollParams, NodeEnrollResult, NodeInstallCommandParams,
    NodeInstallCommandResult, NodeListQuery, NodeRevokeParams, NodeRevokeResult, NodeServiceMode,
    NodeState, NodeStateChange, NodeStateEvent, PathChangeEvent, PathChangeKind, PathKind,
    PathMetrics, PeerPathState, RelayAllocation, RelayInfo, RelayTicketClaims, ServerEndpoints,
    ServerRole, ServiceCreate, ServiceDeleteParams, ServiceIdParams, ServiceList, ServicePatch,
    ServiceSpec, ServiceTargetBinding, ServiceUpdate, TargetPolicy, TransportProtocol,
    VirtualInterfaceState, VirtualIpAllocation, VirtualIpList, VirtualIpView, VirtualLanNetwork,
    validate_service_proxies,
};
pub use operations::{Operation, OperationList, OperationListQuery, OperationStatus};
pub use rpc::{
    BatchItem, BatchItemResult, BatchRequest, BatchResult, GroupDeleteParams, GroupIdParams,
    Health, HostDeleteParams, HostIdParams, OperationIdParams, OperationWaitParams, Request,
    Response, ResponseMeta, VersionInfo,
};
pub use session::{
    ExecResult, ExecStartParams, Session, SessionIdParams, SessionKind, SessionList,
    SessionOpenParams, SessionReadParams, SessionReadResult, SessionResizeParams,
    SessionSendParams, SessionSendResult, SessionStatus,
};
pub use settings::{SettingItem, SettingsGetParams, SettingsList, SettingsSetParams};
pub use sftp::{
    SftpEntry, SftpEntryType, SftpGetParams, SftpListParams, SftpListPreview, SftpListResult,
    SftpMkdirParams, SftpMkdirResult, SftpProgress, SftpPutParams, SftpTransferPreview,
    SftpTransferResult, TransferDirection, TransferVerifyMode,
};
pub use ssh::{HostKeyPolicy, SshAlgorithmPreferences};
