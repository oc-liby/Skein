import { invokeBridgeRpc, type RpcCallOptions } from "./client";
import { RPC } from "./methods";
import type {
  AuditList,
  AuditQuery,
  CredentialBundle,
  CredentialBundleImportResult,
  CredentialList,
  CredentialMetadata,
  CredentialRotateResult,
  CredentialStatus,
  Diagnosis,
  DirectMode,
  EventReplayResult,
  ForwardCreate,
  ForwardList,
  ForwardPatch,
  ForwardStatusSnapshot,
  ForwardTrafficHistory,
  ForwardTrafficHistoryQuery,
  ForwardView,
  Group,
  GroupCreate,
  GroupList,
  GroupPatch,
  Health,
  Host,
  HostCreate,
  HostExportDocument,
  HostImportParams,
  HostImportPreview,
  HostImportResult,
  HostListQuery,
  HostPatch,
  NetworkConnectParams,
  NetworkGroup,
  NetworkGroupCreateParams,
  NetworkGroupDeleteParams,
  NetworkGroupDeleteResult,
  NetworkGroupList,
  NetworkGroupListParams,
  NetworkGroupUpdateParams,
  NetworkNodeList,
  NetworkServerNodeList,
  NetworkServerNodesParams,
  NetworkServerDeleteResult,
  NetworkServerDeployParams,
  NetworkServerInput,
  NetworkServerList,
  NetworkServer,
  NetworkStatus,
  NetworkTestParams,
  NetworkTestResult,
  NetworkTokenCreateParams,
  NetworkTokenCreateResult,
  NodeAgentExportParams,
  NodeAgentExportResult,
  NodeDeployParams,
  NodeInstallCommandParams,
  NodeInstallCommandResult,
  NodeRevokeParams,
  NodeRevokeResult,
  Operation,
  OperationList,
  Page,
  RpcOutcome,
  ServiceCreate,
  ServiceList,
  ServicePatch,
  ServiceSpec,
  Session,
  SessionList,
  SessionOpenParams,
  SessionReadParams,
  SessionReadResult,
  SessionSendResult,
  SettingItem,
  SettingsList,
  SftpGetParams,
  SftpListParams,
  SftpListPreview,
  SftpListResult,
  SftpPreviewEnvelope,
  SftpPutParams,
  VersionInfo,
  VirtualIpList,
} from "./types";

type SimpleParams = Record<string, unknown>;

export const daemonApi = {
  health: (): Promise<Health> => invokeBridgeRpc<Health>(RPC.HEALTH).then((r) => r.result),
  version: (): Promise<VersionInfo> =>
    invokeBridgeRpc<VersionInfo>(RPC.VERSION).then((r) => r.result),
  diagnose: (): Promise<Diagnosis> =>
    invokeBridgeRpc<Diagnosis>(RPC.DIAGNOSE).then((r) => r.result),

  hostList: (query: HostListQuery = {}): Promise<Page<Host>> =>
    invokeBridgeRpc<Page<Host>>(RPC.HOST_LIST, query).then((r) => r.result),
  hostGet: (id: string): Promise<Host> =>
    invokeBridgeRpc<Host>(RPC.HOST_GET, { id }).then((r) => r.result),
  hostCreate: (params: HostCreate, options?: RpcCallOptions): Promise<RpcOutcome<Host>> =>
    invokeBridgeRpc<Host>(RPC.HOST_CREATE, params, options),
  hostUpdate: (
    id: string,
    expectedRevision: number,
    patch: HostPatch,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<Host>> =>
    invokeBridgeRpc<Host>(
      RPC.HOST_UPDATE,
      { id, expected_revision: expectedRevision, patch },
      options,
    ),
  hostDelete: (
    id: string,
    expectedRevision?: number,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<{ id: string; deleted: boolean }>> =>
    invokeBridgeRpc(
      RPC.HOST_DELETE,
      expectedRevision === undefined
        ? { id }
        : { id, expected_revision: expectedRevision },
      options,
    ),
  hostTestConnection: (
    id: string,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<Operation>> =>
    invokeBridgeRpc<Operation>(RPC.HOST_TEST_CONNECTION, { id }, options),
  hostExport: (
    params: { host_ids?: string[]; group_id?: string; tags?: string[] } = {},
  ): Promise<HostExportDocument> =>
    invokeBridgeRpc<HostExportDocument>(RPC.HOST_EXPORT, params).then((r) => r.result),
  hostImport: (
    params: HostImportParams,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<HostImportPreview | HostImportResult>> =>
    invokeBridgeRpc<HostImportPreview | HostImportResult>(RPC.HOST_IMPORT, params, options),

  groupList: (): Promise<GroupList> =>
    invokeBridgeRpc<GroupList>(RPC.GROUP_LIST).then((r) => r.result),
  groupCreate: (params: GroupCreate, options?: RpcCallOptions): Promise<Group> =>
    invokeBridgeRpc<Group>(RPC.GROUP_CREATE, params, options).then((r) => r.result),
  groupUpdate: (
    id: string,
    expectedRevision: number,
    patch: GroupPatch,
    options?: RpcCallOptions,
  ): Promise<Group> =>
    invokeBridgeRpc<Group>(
      RPC.GROUP_UPDATE,
      { id, expected_revision: expectedRevision, patch },
      options,
    ).then((r) => r.result),
  groupDelete: (
    id: string,
    expectedRevision?: number,
    options?: RpcCallOptions,
  ): Promise<{ id: string; deleted: boolean }> =>
    invokeBridgeRpc<{ id: string; deleted: boolean }>(
      RPC.GROUP_DELETE,
      expectedRevision === undefined
        ? { id }
        : { id, expected_revision: expectedRevision },
      options,
    ).then((r) => r.result),

  credentialStatus: (): Promise<CredentialStatus> =>
    invokeBridgeRpc<CredentialStatus>(RPC.CREDENTIAL_STATUS).then((r) => r.result),
  credentialList: (): Promise<CredentialList> =>
    invokeBridgeRpc<CredentialList>(RPC.CREDENTIAL_LIST).then((r) => r.result),
  credentialImport: (
    params: { kind: string; label: string; secret: string },
    options?: RpcCallOptions,
  ): Promise<CredentialMetadata> =>
    invokeBridgeRpc<CredentialMetadata>(RPC.CREDENTIAL_IMPORT, params, options).then(
      (r) => r.result,
    ),
  credentialUpdate: (
    id: string,
    label: string,
    options?: RpcCallOptions,
  ): Promise<CredentialMetadata> =>
    invokeBridgeRpc<CredentialMetadata>(
      RPC.CREDENTIAL_UPDATE,
      { id, label },
      options,
    ).then((r) => r.result),
  credentialDelete: (
    id: string,
    options?: RpcCallOptions,
  ): Promise<{ id: string; deleted: boolean }> =>
    invokeBridgeRpc<{ id: string; deleted: boolean }>(
      RPC.CREDENTIAL_DELETE,
      { id },
      options,
    ).then((r) => r.result),
  credentialRotate: (
    id: string | null,
    rotateKek: boolean,
    options?: RpcCallOptions,
  ): Promise<CredentialRotateResult> =>
    invokeBridgeRpc<CredentialRotateResult>(
      RPC.CREDENTIAL_ROTATE,
      { id, rotate_kek: rotateKek },
      options,
    ).then((r) => r.result),
  credentialExport: (
    ids: string[],
    passphrase: string,
  ): Promise<CredentialBundle> =>
    invokeBridgeRpc<CredentialBundle>(RPC.CREDENTIAL_EXPORT, {
      ids,
      passphrase,
    }).then((r) => r.result),
  credentialImportBundle: (
    bundle: CredentialBundle,
    passphrase: string,
    preserveRefs: boolean,
    options?: RpcCallOptions,
  ): Promise<CredentialBundleImportResult> =>
    invokeBridgeRpc<CredentialBundleImportResult>(
      RPC.CREDENTIAL_IMPORT_BUNDLE,
      { bundle, passphrase, preserve_refs: preserveRefs },
      options,
    ).then((r) => r.result),

  sessionOpen: (params: SessionOpenParams, options?: RpcCallOptions): Promise<Session> =>
    invokeBridgeRpc<Session>(RPC.SESSION_OPEN, params, options).then((r) => r.result),
  sessionList: (): Promise<SessionList> =>
    invokeBridgeRpc<SessionList>(RPC.SESSION_LIST).then((r) => r.result),
  sessionRead: (params: SessionReadParams): Promise<SessionReadResult> =>
    invokeBridgeRpc<SessionReadResult>(RPC.SESSION_READ, params).then((r) => r.result),
  sessionSend: (
    id: string,
    data: string,
    options?: RpcCallOptions,
  ): Promise<SessionSendResult> =>
    invokeBridgeRpc<SessionSendResult>(
      RPC.SESSION_SEND,
      { id, data },
      options,
    ).then((r) => r.result),
  sessionResize: (
    id: string,
    cols: number,
    rows: number,
    options?: RpcCallOptions,
  ): Promise<Session> =>
    invokeBridgeRpc<Session>(
      RPC.SESSION_RESIZE,
      { id, cols, rows },
      options,
    ).then((r) => r.result),
  sessionClose: (id: string, options?: RpcCallOptions): Promise<Session> =>
    invokeBridgeRpc<Session>(RPC.SESSION_CLOSE, { id }, options).then((r) => r.result),

  sftpPut: (
    params: SftpPutParams,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<Operation | SftpPreviewEnvelope>> =>
    invokeBridgeRpc<Operation | SftpPreviewEnvelope>(RPC.SFTP_PUT, params, options),
  sftpGet: (
    params: SftpGetParams,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<Operation | SftpPreviewEnvelope>> =>
    invokeBridgeRpc<Operation | SftpPreviewEnvelope>(RPC.SFTP_GET, params, options),
  sftpList: (
    params: SftpListParams,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<SftpListResult | SftpListPreview>> =>
    invokeBridgeRpc<SftpListResult | SftpListPreview>(RPC.SFTP_LIST, params, options),

  operationGet: (id: string): Promise<Operation> =>
    invokeBridgeRpc<Operation>(RPC.OPERATION_GET, { id }).then((r) => r.result),
  operationList: (
    params: { status?: string | null; limit?: number; offset?: number } = {},
  ): Promise<OperationList> =>
    invokeBridgeRpc<OperationList>(RPC.OPERATION_LIST, params).then((r) => r.result),
  operationWait: (id: string, timeoutMs = 10_000): Promise<Operation> =>
    invokeBridgeRpc<Operation>(
      RPC.OPERATION_WAIT,
      { id, timeout_ms: timeoutMs },
      { timeout_ms: timeoutMs + 10_000 },
    ).then((r) => r.result),
  operationCancel: (id: string, options?: RpcCallOptions): Promise<Operation> =>
    invokeBridgeRpc<Operation>(RPC.OPERATION_CANCEL, { id }, options).then(
      (r) => r.result,
    ),

  eventReplay: (afterSeq: number, topics: string[] = [], limit = 200): Promise<EventReplayResult> =>
    invokeBridgeRpc<EventReplayResult>(RPC.EVENT_REPLAY, {
      after_seq: afterSeq,
      topics,
      limit,
    }).then((r) => r.result),

  settingsList: (): Promise<SettingsList> =>
    invokeBridgeRpc<SettingsList>(RPC.SETTINGS_LIST).then((r) => r.result),
  settingsSet: (
    key: string,
    value: unknown,
    options?: RpcCallOptions,
  ): Promise<SettingItem> =>
    invokeBridgeRpc<SettingItem>(RPC.SETTINGS_SET, { key, value }, options).then(
      (r) => r.result,
    ),

  auditList: (query: AuditQuery = {}): Promise<AuditList> =>
    invokeBridgeRpc<AuditList>(RPC.AUDIT_LIST, query).then((r) => r.result),
  auditExport: (query: AuditQuery = {}): Promise<AuditList> =>
    invokeBridgeRpc<AuditList>(RPC.AUDIT_EXPORT, query).then((r) => r.result),

  networkStatus: (): Promise<NetworkStatus> =>
    invokeBridgeRpc<NetworkStatus>(RPC.NETWORK_STATUS).then((r) => r.result),
  networkConnect: (
    params: NetworkConnectParams,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<Operation>> =>
    invokeBridgeRpc<Operation>(RPC.NETWORK_CONNECT, params, options),
  networkDisconnect: (): Promise<NetworkStatus> =>
    invokeBridgeRpc<NetworkStatus>(RPC.NETWORK_DISCONNECT).then((r) => r.result),
  networkNodeList: (): Promise<NetworkNodeList> =>
    invokeBridgeRpc<NetworkNodeList>(RPC.NETWORK_NODE_LIST).then((r) => r.result),
  networkServerNodes: (
    params: NetworkServerNodesParams,
  ): Promise<NetworkServerNodeList> =>
    invokeBridgeRpc<NetworkServerNodeList>(RPC.NETWORK_SERVER_NODES, params).then(
      (r) => r.result,
    ),
  networkServerList: (): Promise<NetworkServerList> =>
    invokeBridgeRpc<NetworkServerList>(RPC.NETWORK_SERVER_LIST).then(
      (r) => r.result,
    ),
  networkServerCreate: (params: NetworkServerInput): Promise<NetworkServer> =>
    invokeBridgeRpc<NetworkServer>(RPC.NETWORK_SERVER_CREATE, params).then(
      (r) => r.result,
    ),
  networkServerUpdate: (
    id: string,
    params: NetworkServerInput,
  ): Promise<NetworkServer> =>
    invokeBridgeRpc<NetworkServer>(RPC.NETWORK_SERVER_UPDATE, {
      id,
      ...params,
    }).then((r) => r.result),
  networkServerDelete: (id: string): Promise<NetworkServerDeleteResult> =>
    invokeBridgeRpc<NetworkServerDeleteResult>(RPC.NETWORK_SERVER_DELETE, {
      id,
    }).then((r) => r.result),
  networkServerDeploy: (
    params: NetworkServerDeployParams,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<Operation>> =>
    invokeBridgeRpc<Operation>(RPC.NETWORK_SERVER_DEPLOY, params, options),
  networkGroupList: (params: NetworkGroupListParams): Promise<NetworkGroupList> =>
    invokeBridgeRpc<NetworkGroupList>(RPC.NETWORK_GROUP_LIST, params).then(
      (r) => r.result,
    ),
  networkGroupCreate: (
    params: NetworkGroupCreateParams,
  ): Promise<NetworkGroup> =>
    invokeBridgeRpc<NetworkGroup>(RPC.NETWORK_GROUP_CREATE, params).then(
      (r) => r.result,
    ),
  networkGroupUpdate: (
    params: NetworkGroupUpdateParams,
  ): Promise<NetworkGroup> =>
    invokeBridgeRpc<NetworkGroup>(RPC.NETWORK_GROUP_UPDATE, params).then(
      (r) => r.result,
    ),
  networkGroupDelete: (
    params: NetworkGroupDeleteParams,
  ): Promise<NetworkGroupDeleteResult> =>
    invokeBridgeRpc<NetworkGroupDeleteResult>(
      RPC.NETWORK_GROUP_DELETE,
      params,
    ).then((r) => r.result),
  networkVipList: (): Promise<VirtualIpList> =>
    invokeBridgeRpc<VirtualIpList>(RPC.NETWORK_VIP_LIST).then((r) => r.result),
  networkTokenCreate: (
    params: NetworkTokenCreateParams,
  ): Promise<NetworkTokenCreateResult> =>
    invokeBridgeRpc<NetworkTokenCreateResult>(RPC.NETWORK_TOKEN_CREATE, params).then(
      (r) => r.result,
    ),
  networkSetDirectMode: (mode: DirectMode): Promise<NetworkStatus> =>
    invokeBridgeRpc<NetworkStatus>(RPC.NETWORK_SET_DIRECT_MODE, { mode }).then(
      (r) => r.result,
    ),
  networkTest: (params: NetworkTestParams): Promise<NetworkTestResult> =>
    invokeBridgeRpc<NetworkTestResult>(RPC.NETWORK_TEST, params).then(
      (r) => r.result,
    ),

  nodeInstallCommand: (
    params: NodeInstallCommandParams,
  ): Promise<NodeInstallCommandResult> =>
    invokeBridgeRpc<NodeInstallCommandResult>(RPC.NODE_INSTALL_COMMAND, params).then(
      (r) => r.result,
    ),
  nodeAgentExport: (
    params: NodeAgentExportParams,
  ): Promise<NodeAgentExportResult> =>
    invokeBridgeRpc<NodeAgentExportResult>(RPC.NODE_AGENT_EXPORT, params).then(
      (r) => r.result,
    ),
  nodeDeploy: (
    params: NodeDeployParams,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<Operation>> =>
    invokeBridgeRpc<Operation>(RPC.NODE_DEPLOY, params, options),
  nodeRevoke: (params: NodeRevokeParams): Promise<NodeRevokeResult> =>
    invokeBridgeRpc<NodeRevokeResult>(RPC.NODE_REVOKE, params).then((r) => r.result),

  serviceList: (): Promise<ServiceList> =>
    invokeBridgeRpc<ServiceList>(RPC.SERVICE_LIST).then((r) => r.result),
  serviceGet: (id: string): Promise<ServiceSpec> =>
    invokeBridgeRpc<ServiceSpec>(RPC.SERVICE_GET, { id }).then((r) => r.result),
  serviceCreate: (
    params: ServiceCreate,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<ServiceSpec>> =>
    invokeBridgeRpc<ServiceSpec>(RPC.SERVICE_CREATE, params, options),
  serviceUpdate: (
    id: string,
    expectedRevision: number,
    patch: ServicePatch,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<ServiceSpec>> =>
    invokeBridgeRpc<ServiceSpec>(
      RPC.SERVICE_UPDATE,
      { id, expected_revision: expectedRevision, patch },
      options,
    ),
  serviceDelete: (
    id: string,
    expectedRevision?: number,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<{ id: string; deleted: boolean }>> =>
    invokeBridgeRpc(
      RPC.SERVICE_DELETE,
      expectedRevision === undefined
        ? { id }
        : { id, expected_revision: expectedRevision },
      options,
    ),

  forwardList: (): Promise<ForwardList> =>
    invokeBridgeRpc<ForwardList>(RPC.FORWARD_LIST).then((r) => r.result),
  forwardGet: (id: string): Promise<ForwardView> =>
    invokeBridgeRpc<ForwardView>(RPC.FORWARD_GET, { id }).then((r) => r.result),
  forwardCreate: (
    params: ForwardCreate,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<ForwardView>> =>
    invokeBridgeRpc<ForwardView>(RPC.FORWARD_CREATE, params, options),
  forwardUpdate: (
    id: string,
    expectedRevision: number,
    patch: ForwardPatch,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<ForwardView>> =>
    invokeBridgeRpc<ForwardView>(
      RPC.FORWARD_UPDATE,
      { id, expected_revision: expectedRevision, patch },
      options,
    ),
  forwardDelete: (
    id: string,
    expectedRevision?: number,
    options?: RpcCallOptions,
  ): Promise<RpcOutcome<{ id: string; deleted: boolean }>> =>
    invokeBridgeRpc(
      RPC.FORWARD_DELETE,
      expectedRevision === undefined
        ? { id }
        : { id, expected_revision: expectedRevision },
      options,
    ),
  forwardStart: (id: string, options?: RpcCallOptions): Promise<RpcOutcome<ForwardView>> =>
    invokeBridgeRpc<ForwardView>(RPC.FORWARD_START, { id }, options),
  forwardStop: (id: string, options?: RpcCallOptions): Promise<RpcOutcome<ForwardView>> =>
    invokeBridgeRpc<ForwardView>(RPC.FORWARD_STOP, { id }, options),
  forwardStatus: (id?: string): Promise<ForwardStatusSnapshot> =>
    invokeBridgeRpc<ForwardStatusSnapshot>(
      RPC.FORWARD_STATUS,
      id ? { id } : {},
    ).then((r) => r.result),
  forwardTrafficHistory: (
    params: ForwardTrafficHistoryQuery = {},
  ): Promise<ForwardTrafficHistory> =>
    invokeBridgeRpc<ForwardTrafficHistory>(
      RPC.FORWARD_TRAFFIC_HISTORY,
      params,
    ).then((r) => r.result),

  raw: <T>(method: string, params: SimpleParams = {}, options?: RpcCallOptions) =>
    invokeBridgeRpc<T>(method, params, options),
};

export { RPC };
