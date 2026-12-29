export type SkeinErrorCode =
  | "invalid_request"
  | "method_not_found"
  | "validation_failed"
  | "unauthorized"
  | "auth_failed"
  | "permission_denied"
  | "protocol_unsupported"
  | "not_found"
  | "conflict"
  | "idempotency_conflict"
  | "credential_not_found"
  | "operation_not_cancellable"
  | "timeout"
  | "cancelled"
  | "rate_limited"
  | "unavailable"
  | "host_key_unknown"
  | "host_key_mismatch"
  | "integrity_mismatch"
  | "internal";

export interface SkeinError {
  code: SkeinErrorCode | string;
  message: string;
  retryable: boolean;
  details?: unknown;
  request_id?: string;
}

export interface ResponseMeta {
  server_version: string;
  protocol_version: number;
  duration_ms: number;
  dry_run: boolean;
  idempotent_replay: boolean;
}

export interface RpcOutcome<T> {
  result: T;
  operation_id?: string | null;
  meta: ResponseMeta;
}

export interface BridgeStatus {
  daemon_connected: boolean;
  event_stream_connected: boolean;
  state: "connecting" | "connected" | "disconnected" | "reconnecting" | string;
  endpoint: string;
  data_dir: string;
  target_kind?: "local" | "wsl" | string;
  distribution?: string | null;
  reconnect_attempts: number;
  last_error?: SkeinError | null;
  daemon_version?: string | null;
  daemon_pid?: number | null;
  protocol_version?: number | null;
  last_event_seq: number;
  last_connected_at?: string | null;
  active_connections?: number | null;
  running_operations?: number | null;
}

export interface WslDistributionStatus {
  name: string;
  state: string;
  wsl_version?: number | null;
  is_default: boolean;
  running: boolean;
  installed?: boolean | null;
  installed_version?: string | null;
  version_matches?: boolean | null;
  client_running: boolean;
  endpoint?: string | null;
  pid?: number | null;
  data_dir?: string | null;
  message?: string | null;
}

export interface WslOverview {
  supported: boolean;
  available: boolean;
  version: string;
  distributions: WslDistributionStatus[];
  error?: string | null;
}

export interface WslSyncOptions {
  credentials: boolean;
  hosts: boolean;
  servers: boolean;
  direction: "to_wsl" | "from_wsl";
}

export interface WslSyncResult {
  direction: "to_wsl" | "from_wsl";
  credentials_imported: number;
  credentials_skipped: number;
  hosts_created: number;
  hosts_updated: number;
  hosts_skipped: number;
  servers_created: number;
  servers_updated: number;
  servers_skipped: number;
  warnings: string[];
}

export interface DaemonLaunchStatus {
  running: boolean;
  version?: string | null;
  service_installed: boolean;
  service_active: boolean;
  launch_mode: "running" | "service" | "direct" | "unavailable" | string;
  binary_path?: string | null;
  autostart_enabled: boolean;
  autostart_supported: boolean;
  data_dir: string;
  endpoint: string;
  message?: string | null;
}

export interface DaemonStartResult {
  started: boolean;
  already_running: boolean;
  launch_mode: string;
  pid?: number | null;
  binary_path?: string | null;
  message: string;
}

export interface AutostartStatus {
  enabled: boolean;
  supported: boolean;
  path: string;
  message?: string | null;
}

export interface ResyncNotice {
  reason: string;
  seq: number;
}

export interface StorageHealth {
  ok: boolean;
  schema_version: number;
}

export interface Health {
  status: string;
  version: string;
  api_version: string;
  protocol_version: number;
  pid: number;
  uptime_s: number;
  storage: StorageHealth;
  active_connections: number;
  event_seq: number;
  running_operations: number;
  capabilities: string[];
  metrics_listen?: string | null;
}

export interface VersionInfo {
  product: string;
  version: string;
  api_version: string;
  ipc_protocol_min: number;
  ipc_protocol_max: number;
  agent_protocol_min: number;
  agent_protocol_max: number;
  methods: string[];
  features: string[];
}

export interface GroupRef {
  id: string;
  name: string;
}

export interface Group {
  id: string;
  name: string;
  description?: string | null;
  sort_order: number;
  host_count: number;
  revision: number;
  created_at: string;
  updated_at: string;
}

export interface GroupCreate {
  name: string;
  description?: string | null;
  sort_order?: number;
}

export interface GroupPatch {
  name?: string;
  description?: string | null;
  sort_order?: number;
}

export interface GroupList {
  items: Group[];
}

export type HostKeyPolicy = "strict" | "accept_new" | "insecure";

export interface SshAlgorithmPreferences {
  kex: string[];
  ciphers: string[];
  macs: string[];
  host_key_algorithms: string[];
}

export interface Host {
  id: string;
  name: string;
  hostname: string;
  port: number;
  username: string;
  description?: string | null;
  group?: GroupRef | null;
  tags: string[];
  credential_ref?: string | null;
  network_node_id?: string | null;
  proxy_url?: string | null;
  proxy_credential_ref?: string | null;
  jump_host_ids?: string[];
  connect_timeout_ms: number;
  keepalive_interval_s: number;
  keepalive_max_misses: number;
  encoding: string;
  host_key_policy: HostKeyPolicy;
  known_hosts_path?: string | null;
  host_key_pin?: string | null;
  ssh_algorithms: SshAlgorithmPreferences;
  reconnect_enabled: boolean;
  reconnect_max_attempts: number;
  reconnect_initial_delay_ms: number;
  reconnect_max_delay_ms: number;
  revision: number;
  created_at: string;
  updated_at: string;
}

export interface HostCreate {
  name: string;
  hostname: string;
  port: number;
  username: string;
  description?: string | null;
  group_id?: string | null;
  tags: string[];
  credential_ref?: string | null;
  network_node_id?: string | null;
  proxy_url?: string | null;
  proxy_credential_ref?: string | null;
  jump_host_ids: string[];
  connect_timeout_ms: number;
  keepalive_interval_s: number;
  keepalive_max_misses: number;
  encoding: string;
  host_key_policy: HostKeyPolicy;
  known_hosts_path?: string | null;
  host_key_pin?: string | null;
  ssh_algorithms: SshAlgorithmPreferences;
  reconnect_enabled: boolean;
  reconnect_max_attempts: number;
  reconnect_initial_delay_ms: number;
  reconnect_max_delay_ms: number;
}

export type HostPatch = Partial<
  Omit<HostCreate, "name" | "hostname" | "username" | "port">
> & {
  name?: string;
  hostname?: string;
  username?: string;
  port?: number;
  description?: string | null;
  group_id?: string | null;
  credential_ref?: string | null;
  network_node_id?: string | null;
  proxy_url?: string | null;
  proxy_credential_ref?: string | null;
  known_hosts_path?: string | null;
  host_key_pin?: string | null;
};

export type HostSort = "name" | "hostname" | "created_at" | "updated_at";

export interface HostListQuery {
  search?: string | null;
  group_id?: string | null;
  tags?: string[];
  limit?: number;
  offset?: number;
  sort?: HostSort;
  descending?: boolean;
}

export interface Page<T> {
  items: T[];
  total: number;
  limit: number;
  offset: number;
}

export interface DeleteResult {
  id: string;
  deleted: boolean;
}

export type CredentialKind =
  | "ssh_password"
  | "ssh_private_key"
  | "ssh_key_passphrase"
  | "proxy_password";

export interface CredentialMetadata {
  id: string;
  kind: CredentialKind;
  label: string;
  fingerprint?: string | null;
  created_at: string;
  updated_at: string;
}

export interface CredentialList {
  items: CredentialMetadata[];
}

export interface CredentialStatus {
  backend: "os_keychain" | "encrypted_file" | string;
  available: boolean;
  description: string;
  kek_rotated_at?: string | null;
}

export interface CredentialRotateResult {
  rotated_deks: number;
  rotated_kek: boolean;
  rotated_ids: string[];
  dry_run: boolean;
}

export interface CredentialBundleKdf {
  algorithm: string;
  salt: string;
  memory_kib: number;
  iterations: number;
  parallelism: number;
}

export interface CredentialBundle {
  schema: string;
  kdf: CredentialBundleKdf;
  cipher: string;
  nonce: string;
  ciphertext: string;
  ciphertext_sha256: string;
  item_count: number;
}

export interface CredentialRefMapping {
  source_ref: string;
  imported_ref: string;
  kind: CredentialKind;
  label: string;
}

export interface CredentialBundleImportResult {
  imported: CredentialMetadata[];
  mappings: CredentialRefMapping[];
  dry_run: boolean;
}

export type SessionStatus =
  | "created"
  | "connecting"
  | "authenticating"
  | "connected"
  | "reconnecting"
  | "closed"
  | "failed";

export type SessionKind = "ssh" | "local";

export interface Session {
  id: string;
  kind: SessionKind;
  host_id?: string | null;
  host_name: string;
  hostname: string;
  port: number;
  username: string;
  shell?: string | null;
  title: string;
  status: SessionStatus;
  encoding: string;
  term: string;
  cols: number;
  rows: number;
  output_buffer_bytes: number;
  output_start_offset: number;
  output_end_offset: number;
  output_buffered_bytes: number;
  output_dropped_bytes: number;
  output_seq: number;
  reconnect_attempts: number;
  created_at: string;
  updated_at: string;
  connected_at?: string | null;
  disconnected_at?: string | null;
  closed_at?: string | null;
  last_error?: string | null;
  host_key_fingerprint?: string | null;
  credential_ref?: string | null;
}

export interface SessionOpenParams {
  kind?: SessionKind;
  host_id?: string | null;
  shell?: string | null;
  args?: string[];
  cwd?: string | null;
  cols?: number;
  rows?: number;
  term?: string;
  encoding?: string | null;
  output_buffer_bytes?: number;
  pixel_width?: number;
  pixel_height?: number;
}

export interface SessionList {
  items: Session[];
}

export interface SessionReadParams {
  id: string;
  offset?: number | null;
  max_bytes?: number;
}

export interface SessionReadResult {
  session_id: string;
  offset: number;
  next_offset: number;
  oldest_offset: number;
  latest_offset: number;
  data: string;
  bytes: number;
  encoding: string;
  truncated: boolean;
}

export interface SessionSendResult {
  session_id: string;
  bytes: number;
  sent: boolean;
}

export interface SessionOutputPayload {
  session_id: string;
  seq: number;
  offset: number;
  bytes: number;
  encoding: string;
  data: string;
  gap_bytes?: number;
}

export type OperationStatus =
  | "queued"
  | "running"
  | "succeeded"
  | "failed"
  | "cancelled"
  | "interrupted";

export interface Operation {
  id: string;
  kind: string;
  status: OperationStatus;
  resource_id?: string | null;
  progress?: number | null;
  message?: string | null;
  result?: unknown;
  error?: SkeinError | null;
  request_id?: string | null;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
}

export interface OperationList {
  items: Operation[];
  total: number;
  limit: number;
  offset: number;
}

export interface ExecResult {
  host_id?: string;
  session_id?: string;
  exit_status?: number;
  signal?: string;
  stdout: string;
  stderr: string;
  stdout_bytes: number;
  stderr_bytes: number;
  stdout_truncated: boolean;
  stderr_truncated: boolean;
  truncated: boolean;
  duration_ms: number;
  encoding: string;
  route?: string[];
}

export interface EventEnvelope {
  seq: number;
  id: string;
  ts: string;
  topic: string;
  resource_id?: string | null;
  request_id?: string | null;
  payload: unknown;
  ephemeral?: boolean;
}

export interface EventReplayResult {
  events: EventEnvelope[];
  requested_after_seq: number;
  latest_seq: number;
  oldest_available_seq?: number | null;
  next_after_seq: number;
  has_more: boolean;
  resync_required: boolean;
}

export type TransferDirection = "put" | "get";
export type TransferVerifyMode = "size" | "sha256";
export type SftpEntryType = "file" | "directory" | "symlink" | "other";

export interface SftpEntry {
  name: string;
  type: SftpEntryType;
  path: string;
  size?: number | null;
  permissions?: number | null;
  permissions_text?: string | null;
  mtime?: string | null;
  uid?: number | null;
  gid?: number | null;
}

export interface SftpListParams {
  host_id?: string | null;
  session_id?: string | null;
  path?: string;
  max_entries?: number | null;
  timeout_ms?: number | null;
}

export interface SftpListPreview {
  host_id?: string | null;
  session_id?: string | null;
  path: string;
  max_entries: number;
  timeout_ms: number;
  dry_run?: boolean;
}

export interface SftpListResult {
  host_id?: string | null;
  session_id?: string | null;
  path: string;
  entries: SftpEntry[];
  total_entries: number;
  returned_entries: number;
  max_entries: number;
  truncated: boolean;
}

export interface SftpPutParams {
  host_id?: string | null;
  session_id?: string | null;
  local_path: string;
  remote_path: string;
  max_bytes?: number | null;
  chunk_size_bytes?: number | null;
  verify?: TransferVerifyMode | null;
  resume?: boolean;
  overwrite?: boolean;
  rate_limit_bps?: number | null;
}

export interface SftpGetParams {
  host_id?: string | null;
  session_id?: string | null;
  remote_path: string;
  local_path: string;
  max_bytes?: number | null;
  chunk_size_bytes?: number | null;
  verify?: TransferVerifyMode | null;
  resume?: boolean;
  overwrite?: boolean;
  rate_limit_bps?: number | null;
}

export interface SftpTransferPreview {
  direction: TransferDirection;
  host_id?: string | null;
  session_id?: string | null;
  local_path: string;
  remote_path: string;
  local_size_bytes?: number | null;
  max_bytes: number;
  chunk_size_bytes: number;
  verify: TransferVerifyMode;
  resume: boolean;
  overwrite: boolean;
  rate_limit_bps?: number | null;
}

export interface SftpTransferResult {
  direction: TransferDirection;
  host_id?: string | null;
  session_id?: string | null;
  local_path: string;
  remote_path: string;
  file_bytes: number;
  resumed_bytes: number;
  transferred_bytes: number;
  sha256: string;
  verified_by: TransferVerifyMode;
  chunk_size_bytes: number;
  duration_ms: number;
  completed_at: string;
}

export interface SftpProgress {
  operation_id: string;
  direction: TransferDirection;
  host_id?: string | null;
  session_id?: string | null;
  local_path: string;
  remote_path: string;
  transferred_bytes: number;
  total_bytes: number;
  percent: number;
}

export interface SettingItem {
  key: string;
  value: unknown;
  default_value: unknown;
  is_default: boolean;
  sensitive: boolean;
  description: string;
  updated_at?: string | null;
}

export interface SettingsList {
  items: SettingItem[];
}

export type AuditOutcome = "success" | "failure" | "replayed" | "dry_run";

export interface AuditRecord {
  id: string;
  ts: string;
  request_id?: string | null;
  actor: string;
  method: string;
  resource_type?: string | null;
  resource_id?: string | null;
  outcome: AuditOutcome;
  error_code?: string | null;
  idempotency_key?: string | null;
  details?: unknown;
}

export interface AuditQuery {
  method?: string | null;
  resource_type?: string | null;
  resource_id?: string | null;
  outcome?: AuditOutcome | null;
  actor?: string | null;
  request_id?: string | null;
  since?: string | null;
  until?: string | null;
  limit?: number;
  offset?: number;
}

export interface AuditList {
  items: AuditRecord[];
  total: number;
  limit: number;
  offset: number;
}

export interface HostExportDocument {
  format: string;
  version: number;
  exported_at: string;
  groups?: Array<Record<string, unknown>>;
  hosts?: Array<Record<string, unknown>>;
}

export type ImportConflictPolicy = "fail" | "skip" | "overwrite" | "rename";

export interface HostImportParams {
  document: HostExportDocument;
  conflict_policy?: ImportConflictPolicy;
  allow_missing_credentials?: boolean;
}

export interface HostImportConflict {
  kind: string;
  name: string;
  id?: string | null;
  resolution: string;
}

export interface HostImportWarning {
  code: string;
  message: string;
  host?: string | null;
}

export interface HostImportRef {
  id: string;
  name: string;
}

export interface HostImportPreview {
  dry_run: boolean;
  conflict_policy: ImportConflictPolicy;
  groups_to_create: number;
  groups_updated: number;
  hosts_to_create: string[];
  hosts_updated: string[];
  hosts_skipped: string[];
  hosts_renamed: string[];
  conflicts: HostImportConflict[];
  warnings: HostImportWarning[];
  would_fail: boolean;
}

export interface HostImportResult {
  conflict_policy: ImportConflictPolicy;
  groups_created: number;
  groups_updated: number;
  hosts_created: HostImportRef[];
  hosts_updated: HostImportRef[];
  hosts_skipped: string[];
  hosts_renamed: string[];
  warnings: HostImportWarning[];
}

export interface LogEntry {
  ts: string;
  level: string;
  target: string;
  message: string;
}

export interface LogSummary {
  captured_entries: number;
  error_count: number;
  warn_count: number;
  recent: LogEntry[];
}

export interface Diagnosis {
  generated_at: string;
  product: string;
  version: string;
  api_version: string;
  ipc_protocol_min: number;
  ipc_protocol_max: number;
  agent_protocol_min: number;
  agent_protocol_max: number;
  daemon: {
    pid: number;
    uptime_s: number;
    active_connections: number;
    running_operations: number;
    endpoint: string;
  };
  database: {
    path: string;
    ok: boolean;
    schema_version: number;
    journal_mode: string;
    foreign_keys: boolean;
    size_bytes: number;
    hosts: number;
    groups: number;
    credentials: number;
    operations_total: number;
    operations_running: number;
    events_total: number;
    audit_total: number;
    idempotency_records: number;
  };
  vault: {
    backend: string;
    available: boolean;
    description: string;
  };
  events: {
    latest_seq: number;
    oldest_retained_seq?: number | null;
    retained_count: number;
    retention_max_rows: number;
    retention_max_age_hours: number;
    subscribers: number;
  };
  capabilities: string[];
  log_summary: LogSummary;
}

export interface SftpPreviewEnvelope extends SftpTransferPreview {
  dry_run?: boolean;
}

export type ServerRole = "signaling_only" | "signaling_and_relay";
export type DirectMode = "auto" | "relay_only";
export type NetworkRuntimeState =
  | "disconnected"
  | "enrolling"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "failed";
export type PathKind = "connecting" | "direct" | "relayed" | "unreachable";

export interface ServerEndpoints {
  coordination_url: string;
  relay_url?: string | null;
}

export interface VirtualInterfaceState {
  present: boolean;
  interface_name?: string | null;
  up: boolean;
  local_virtual_ip?: string | null;
  virtual_cidr?: string | null;
  mtu?: number | null;
  metric?: number | null;
  routes_installed: boolean;
}

export interface PathMetrics {
  rtt_ms?: number | null;
  jitter_ms?: number | null;
  packet_loss_pct?: number | null;
  throughput_tx_bps?: number | null;
  throughput_rx_bps?: number | null;
}

export interface RelayInfo {
  server: string;
  relay_session_id?: string | null;
  quota_used_bytes?: number | null;
  quota_limit_bytes?: number | null;
}

export interface PeerPathState {
  network_id: string;
  node_id: string;
  virtual_ip?: string | null;
  online: boolean;
  path: PathKind;
  transport?: "quic" | "udp" | "tcp" | "unknown" | null;
  direct_addr?: string | null;
  candidate_addrs: string[];
  nat_type?: string | null;
  metrics: PathMetrics;
  relay?: RelayInfo | null;
  updated_at: string;
}

export interface NetworkNode {
  network_id: string;
  node_id: string;
  node_name: string;
  tenant_id: string;
  virtual_ip?: string | null;
  online: boolean;
  capabilities: string[];
  candidates: Array<{ kind: string; addr: string }>;
  observed_addr?: string | null;
  nat_type?: string | null;
  agent_version?: string | null;
  cert_not_after?: string | null;
  updated_at: string;
}

export interface NetworkSummary {
  total_nodes: number;
  online_nodes: number;
  direct_peers: number;
  relayed_peers: number;
  unreachable_peers: number;
  connecting_peers: number;
}

export interface NetworkMeshGroup {
  group_id: string;
  name: string;
  node_ids: string[];
  all_nodes: boolean;
  updated_at: string;
}

export interface NetworkStatus {
  network_id?: string | null;
  network_name?: string | null;
  virtual_cidr?: string | null;
  mtu?: number | null;
  interface_metric?: number | null;
  server?: ServerEndpoints | null;
  server_role?: ServerRole | null;
  direct_mode?: DirectMode | null;
  runtime: NetworkRuntimeState;
  local_node?: NetworkNode | null;
  virtual_interface: VirtualInterfaceState;
  peers: PeerPathState[];
  nodes: NetworkNode[];
  mesh_group?: NetworkMeshGroup | null;
  service_proxies: ServiceProxyStatus[];
  summary: NetworkSummary;
  last_error?: SkeinError | null;
  connected_at?: string | null;
  updated_at: string;
  seq: number;
}

export interface NetworkConnectParams {
  network_id: string;
  node_name: string;
  coordination_url: string;
  relay_url?: string | null;
  failover_coordination_urls?: string[];
  failover_relay_urls?: string[];
  ca_file?: string | null;
  ca_cert_pem?: string | null;
  enrollment_token?: string | null;
  interface_name?: string | null;
  listen_port?: number | null;
  direct_mode?: DirectMode;
  enable_tun?: boolean;
  auto_connect?: boolean;
  service_proxies?: LoopbackServiceProxy[];
  /** Peer nodes selected by the user (current node is added automatically). */
  selected_node_ids?: string[];
  /** Optional mesh group name; derived by the daemon when omitted. */
  network_group?: string | null;
  /** Admin mTLS endpoint/files required when selected_node_ids is non-empty. */
  server_url?: string | null;
  admin_cert_file?: string | null;
  admin_key_file?: string | null;
  admin_ca_file?: string | null;
}

export interface NetworkNodeList {
  items: NetworkNode[];
}

export interface NetworkServerNodesParams {
  server_url: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
  network_id: string;
}

export interface NetworkServerNode {
  node_id: string;
  node_name: string;
  online: boolean;
  virtual_ip?: string | null;
}

export interface NetworkServerNodeList {
  network_id: string;
  items: NetworkServerNode[];
}

export interface NetworkServer {
  id: string;
  name: string;
  coordination_url: string;
  relay_url?: string | null;
  failover_coordination_urls: string[];
  failover_relay_urls: string[];
  ca_file?: string | null;
  network_id?: string | null;
  network_name?: string | null;
  admin_url?: string | null;
  admin_cert_file?: string | null;
  admin_key_file?: string | null;
  admin_ca_file?: string | null;
  created_at: string;
  updated_at: string;
}

export interface NetworkServerInput {
  name: string;
  coordination_url: string;
  relay_url?: string | null;
  failover_coordination_urls?: string[];
  failover_relay_urls?: string[];
  ca_file?: string | null;
  network_id?: string | null;
  network_name?: string | null;
  admin_url?: string | null;
  admin_cert_file?: string | null;
  admin_key_file?: string | null;
  admin_ca_file?: string | null;
}

export interface NetworkServerList {
  items: NetworkServer[];
}

export interface NetworkServerDeleteResult {
  id: string;
  deleted: boolean;
}

export interface NetworkServerDeployParams {
  host_id: string;
  name: string;
  public_host: string;
  network_name?: string | null;
  server_binary_path?: string | null;
  remote_data_dir?: string | null;
  port?: number | null;
  relay_port?: number | null;
  force?: boolean;
  wait?: boolean;
  wait_timeout_ms?: number;
}

export interface NetworkServerDeployResult {
  host_id: string;
  server: NetworkServer;
  public_host: string;
  network_id: string;
  network_name: string;
  coordination_url: string;
  relay_url?: string | null;
  admin_url: string;
  ca_file: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
  remote_binary_path: string;
  remote_data_dir: string;
  log_file?: string | null;
  pid?: number | null;
  ready?: boolean | null;
}

export interface NetworkGroup {
  id: string;
  network_id: string;
  name: string;
  node_ids: string[];
  all_nodes: boolean;
  revision: number;
  created_at: string;
  updated_at: string;
}

export interface NetworkGroupCreateParams {
  server_url: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
  network_id: string;
  name: string;
  node_ids?: string[];
  all_nodes?: boolean;
}

export interface NetworkGroupListParams {
  server_url: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
  network_id: string;
}

export interface NetworkGroupUpdateParams extends NetworkGroupListParams {
  group_id: string;
  name?: string | null;
  node_ids?: string[] | null;
  all_nodes?: boolean | null;
  expected_revision?: number | null;
}

export interface NetworkGroupDeleteParams extends NetworkGroupListParams {
  group_id: string;
  expected_revision?: number | null;
}

export interface NetworkGroupList {
  items: NetworkGroup[];
}

export interface NetworkGroupDeleteResult {
  group_id: string;
  deleted: boolean;
}

export interface VirtualIpView {
  network_id: string;
  node_id: string;
  node_name: string;
  address: string;
  online: boolean;
}

export interface VirtualIpList {
  items: VirtualIpView[];
}

export interface NetworkTokenCreateParams {
  server_url: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
  network_id: string;
  tenant_id?: string;
  node_name?: string | null;
  ttl_seconds?: number;
}

export interface NetworkTokenCreateResult {
  token_id: string;
  token: string;
  network_id: string;
  tenant_id: string;
  expires_at: string;
  max_uses: number;
}

export interface NetworkTestParams {
  coordination_url: string;
  relay_url?: string | null;
  failover_coordination_urls?: string[];
  failover_relay_urls?: string[];
  ca_file?: string | null;
  ca_cert_pem?: string | null;
  network_id?: string | null;
  timeout_ms?: number | null;
}

export interface NetworkTestResult {
  ok: boolean;
  coordination_url: string;
  relay_url?: string | null;
  network_id: string;
  network_name: string;
  server_role: ServerRole;
  server_version: string;
  protocol_min: number;
  protocol_max: number;
  latency_ms: number;
  checked_at: string;
  note: string;
}

export interface NodeInstallCommandParams {
  network_id: string;
  node_name: string;
  coordination_url: string;
  relay_url?: string | null;
  failover_coordination_urls?: string[];
  failover_relay_urls?: string[];
  enrollment_token: string;
  platform?: string | null;
  agent_binary_path?: string | null;
  ca_file?: string | null;
  service_proxies?: LoopbackServiceProxy[];
}

export interface NodeInstallCommandResult {
  platform: string;
  install_command: string;
  service_unit: string;
  uninstall_command: string;
  notes: string[];
}

export interface NodeAgentExportParams {
  network_id: string;
  node_name: string;
  coordination_url: string;
  relay_url?: string | null;
  failover_coordination_urls?: string[];
  failover_relay_urls?: string[];
  enrollment_token: string;
  ca_file?: string | null;
  ca_cert_pem?: string | null;
  agent_binary_path?: string | null;
  platform?: string | null;
  output_dir?: string | null;
  direct_mode?: DirectMode;
  enable_tun?: boolean;
  service_proxies?: LoopbackServiceProxy[];
}

export interface NodeAgentExportResult {
  platform: string;
  binary_path: string;
  source_binary_path: string;
  directory: string;
  file_name: string;
  binary_bytes: number;
  binary_sha256: string;
  network_id: string;
  node_name: string;
  ca_file?: string | null;
  start_command: string;
  default_data_dir: string;
  log_file_hint: string;
  stop_command_hint: string;
  notes: string[];
}

export type NodeServiceMode =
  | "systemd_user"
  | "systemd_system"
  | "user_process"
  | "files_only";

export interface NodeDeployParams {
  host_id: string;
  network_id: string;
  node_name: string;
  coordination_url: string;
  relay_url?: string | null;
  failover_coordination_urls?: string[];
  failover_relay_urls?: string[];
  ca_cert_pem?: string;
  ca_file?: string | null;
  enrollment_token: string;
  agent_binary_path: string;
  service_mode?: NodeServiceMode;
  remote_bin_dir?: string | null;
  direct_mode?: DirectMode;
  enable_tun?: boolean;
  force_install?: boolean;
  wait?: boolean;
  wait_timeout_ms?: number;
  single_binary?: boolean;
  service_proxies?: LoopbackServiceProxy[];
}

export interface NodeDeployResult {
  host_id: string;
  node_name: string;
  service_mode: NodeServiceMode;
  remote_binary_path: string;
  remote_config_path: string;
  remote_ca_path: string;
  binary_sha256: string;
  binary_bytes: number;
  installed: boolean;
  started: boolean;
  service_unit_path?: string | null;
  single_binary: boolean;
}

export interface NodeRevokeParams {
  server_url: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
  node_id: string;
}

export interface NodeRevokeResult {
  node_id: string;
  revoked: boolean;
  revoked_at: string;
}

export type ForwardProtocol = "tcp" | "udp";
export type ForwardStatus = "stopped" | "starting" | "active" | "degraded" | "failed";

export interface LoopbackServiceProxy {
  protocol: ForwardProtocol;
  virtual_port: number;
  loopback_port: number;
  enabled?: boolean;
}

export type ServiceTargetBinding =
  | { mode: "virtual_ip" }
  | { mode: "loopback_proxy"; loopback_port: number };

export type LoopbackProxyState = "starting" | "listening" | "stopped" | "failed";

export interface ServiceProxyStatus {
  network_id: string;
  node_id: string;
  protocol: ForwardProtocol;
  bind_address: string;
  virtual_port: number;
  loopback_port: number;
  state: LoopbackProxyState;
  connections_active: number;
  connections_total: number;
  connections_rejected: number;
  bytes_sent: number;
  bytes_received: number;
  datagrams_sent: number;
  datagrams_received: number;
  last_error?: SkeinError | null;
  updated_at: string;
}

export interface ServiceProxyEvent {
  network_id: string;
  node_id: string;
  status: ServiceProxyStatus;
  occurred_at: string;
}

export interface TargetPolicy {
  allowed_cidrs: string[];
  denied_cidrs: string[];
  allowed_ports: number[];
  denied_ports: number[];
}

export interface ServiceSpec {
  id: string;
  network_id: string;
  name: string;
  node_id: string;
  protocol: ForwardProtocol;
  remote_virtual_ip: string;
  remote_port: number;
  policy: TargetPolicy;
  target_binding: ServiceTargetBinding;
  revision: number;
  created_at: string;
  updated_at: string;
}

export interface ServiceList {
  items: ServiceSpec[];
}

export interface ServiceCreate {
  network_id: string;
  name: string;
  node_id: string;
  protocol: ForwardProtocol;
  remote_virtual_ip: string;
  remote_port: number;
  policy?: TargetPolicy;
  target_binding?: ServiceTargetBinding;
}

export interface ServicePatch {
  name?: string;
  node_id?: string;
  protocol?: ForwardProtocol;
  remote_virtual_ip?: string;
  remote_port?: number;
  policy?: TargetPolicy;
  target_binding?: ServiceTargetBinding;
}

export interface ForwardSpec {
  id: string;
  name: string;
  network_id: string;
  service_id: string;
  node_id: string;
  protocol: ForwardProtocol;
  bind_address: string;
  local_port: number;
  remote_virtual_ip: string;
  remote_port: number;
  target_binding: ServiceTargetBinding;
  enabled: boolean;
  status: ForwardStatus;
  max_connections: number;
  idle_timeout_ms: number;
  allow_non_loopback: boolean;
  last_error?: SkeinError | null;
  revision: number;
  created_at: string;
  updated_at: string;
}

export interface ForwardStats {
  connections_active: number;
  connections_total: number;
  connections_rejected: number;
  bytes_sent: number;
  bytes_received: number;
  datagrams_sent: number;
  datagrams_received: number;
  last_connect_latency_ms?: number | null;
  last_error?: string | null;
  updated_at: string;
}

export interface ForwardView extends ForwardSpec {
  stats: ForwardStats;
  peer_path?: PathKind | null;
}

export interface ForwardList {
  items: ForwardView[];
}

export interface ForwardCreate {
  name: string;
  service_id: string;
  bind_address?: string;
  local_port: number;
  max_connections?: number;
  idle_timeout_ms?: number;
  allow_non_loopback?: boolean;
}

export interface ForwardPatch {
  name?: string;
  service_id?: string;
  bind_address?: string;
  local_port?: number;
  max_connections?: number;
  idle_timeout_ms?: number;
  allow_non_loopback?: boolean;
}

export interface ForwardStatusSnapshot {
  id?: string | null;
  items: ForwardView[];
  seq: number;
  updated_at: string;
}

export interface ForwardTrafficEventPayload {
  forward_id: string;
  service_id: string;
  node_id: string;
  path?: PathKind | null;
  stats: ForwardStats;
  occurred_at: string;
}

export interface ForwardTrafficHistoryQuery {
  forward_id?: string;
  since?: string;
  until?: string;
  limit?: number;
}

export interface ForwardTrafficSample {
  forward_id: string;
  service_id: string;
  node_id: string;
  path?: PathKind | null;
  stats: ForwardStats;
  sampled_at: string;
}

export interface ForwardTrafficRetention {
  max_rows: number;
  max_age_hours: number;
  sample_interval_s: number;
}

export interface ForwardTrafficHistory {
  forward_id?: string | null;
  items: ForwardTrafficSample[];
  retention: ForwardTrafficRetention;
  truncated: boolean;
}
