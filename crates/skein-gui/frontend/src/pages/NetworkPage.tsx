import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
} from "react";
import {
  ArrowRight,
  Globe2,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Rocket,
  Router,
  ShieldCheck,
  Square,
  Trash2,
  WifiOff,
} from "lucide-react";
import { errorMessage } from "../api/client";
import { daemonApi } from "../api/daemon";
import type {
  DirectMode,
  NetworkConnectParams,
  NetworkGroup,
  NetworkMeshGroup,
  NetworkServer,
  NetworkServerDeployResult,
  NetworkServerNode,
  NetworkTestResult,
  Operation,
  PeerPathState,
} from "../api/types";
import {
  ConfirmDialog,
  EmptyState,
  Field,
  InlineError,
  StatusBadge,
  statusTone,
} from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import { formatBytes, formatDateTime, shortId } from "../utils/format";
import { newIdempotencyKey } from "../utils/ids";
import {
  loadActiveServerId,
  loadConnectedServerRecords,
  markServerConnected,
  saveActiveServerId,
  saveConnectedServerRecords,
  unmarkServerConnected,
  type ConnectedServerRecord,
} from "../utils/networkServers";
import {
  MAX_MESH_NODES,
  MAX_REMOTE_MESH_NODES,
  toggleSelectedNode,
} from "../utils/networkWizard";
import { parseServiceProxies } from "../utils/serviceProxy";
import { sortServiceProxyStatuses } from "../utils/serviceProxyState";
import {
  ConnectionParamsPanel,
  type ConnectionPath,
} from "./network/ConnectionParamsPanel";
import { NetworkServerDialog } from "./network/NetworkServerDialog";
import { DeployServerDialog } from "./network/DeployServerDialog";

type ServerDialogState = NetworkServer | "create" | null;

interface P2pAttemptResult {
  node: NetworkServerNode;
  path: ConnectionPath;
  online: boolean;
  reconstructed: boolean;
  detail?: string;
}

function pathTone(
  path?: string | null,
): "success" | "info" | "warning" | "danger" | "neutral" {
  switch (path) {
    case "direct":
      return "success";
    case "relayed":
      return "info";
    case "connecting":
      return "warning";
    case "unreachable":
      return "danger";
    default:
      return "neutral";
  }
}

function runtimeTone(runtime?: string | null) {
  return statusTone(runtime ?? "disconnected");
}

function parseServiceProxiesOrThrow(input: string, message: string) {
  try {
    return parseServiceProxies(input);
  } catch {
    throw new Error(message);
  }
}

function hasAdminCredentials(server: NetworkServer): boolean {
  return Boolean(
    server.admin_url?.trim() &&
      server.admin_cert_file?.trim() &&
      server.admin_key_file?.trim() &&
      server.admin_ca_file?.trim(),
  );
}

function adminDirectoryParams(server: NetworkServer) {
  return {
    server_url: server.admin_url?.trim() ?? "",
    admin_cert_file: server.admin_cert_file?.trim() ?? "",
    admin_key_file: server.admin_key_file?.trim() ?? "",
    admin_ca_file: server.admin_ca_file?.trim() ?? "",
    network_id: server.network_id?.trim() ?? "",
  };
}

function isNodeInMesh(
  status: { mesh_group?: NetworkMeshGroup | null; peers: PeerPathState[] },
  nodeId: string,
) {
  return Boolean(
    status.mesh_group?.all_nodes ||
      status.mesh_group?.node_ids.includes(nodeId) ||
      status.peers.some((peer) => peer.node_id === nodeId),
  );
}

export function NetworkPage() {
  const { t, locale } = useI18n();
  const {
    bridgeStatus,
    networkStatus,
    serviceProxies,
    forwards,
    hosts: allHosts,
    eventFeed,
    refreshNetwork,
    waitForOperation,
    showToast,
    navigate,
  } = useAppStore();

  const [statusLoading, setStatusLoading] = useState(false);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [servers, setServers] = useState<NetworkServer[]>([]);
  const [serversLoading, setServersLoading] = useState(false);
  const [serversLoaded, setServersLoaded] = useState(false);
  const [serversError, setServersError] = useState<string | null>(null);
  const [serverActionError, setServerActionError] = useState<string | null>(null);
  const [serverDialog, setServerDialog] = useState<ServerDialogState>(null);
  const [deployServerOpen, setDeployServerOpen] = useState(false);
  const [deleteServerTarget, setDeleteServerTarget] =
    useState<NetworkServer | null>(null);
  const [deleteServerBusy, setDeleteServerBusy] = useState(false);
  const [deleteServerError, setDeleteServerError] = useState<string | null>(null);
  const [connectingServerId, setConnectingServerId] = useState<string | null>(
    null,
  );
  const [connectedRecords, setConnectedRecords] = useState<
    ConnectedServerRecord[]
  >(() => loadConnectedServerRecords());
  const [activeServerId, setActiveServerId] = useState<string | null>(() =>
    loadActiveServerId(),
  );

  const [serverNodes, setServerNodes] = useState<NetworkServerNode[]>([]);
  const [serverGroups, setServerGroups] = useState<NetworkGroup[]>([]);
  const [directoryLoading, setDirectoryLoading] = useState(false);
  const [directoryError, setDirectoryError] = useState<string | null>(null);
  const [directoryLoadedFor, setDirectoryLoadedFor] = useState<string | null>(
    null,
  );

  const [selectedNodeIds, setSelectedNodeIds] = useState<string[]>([]);
  const [meshGroupName, setMeshGroupName] = useState("");
  const [nodeName, setNodeName] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [connectError, setConnectError] = useState<string | null>(null);
  const [interfaceName, setInterfaceName] = useState("");
  const [listenPort, setListenPort] = useState("");
  const [enableTun, setEnableTun] = useState(true);
  const [autoConnect, setAutoConnect] = useState(false);
  const [connectDirectMode, setConnectDirectMode] =
    useState<DirectMode>("auto");
  const [serviceProxiesText, setServiceProxiesText] = useState("");

  const [contextMenu, setContextMenu] = useState<{
    node: NetworkServerNode;
    x: number;
    y: number;
  } | null>(null);
  const [p2pBusyNodeId, setP2pBusyNodeId] = useState<string | null>(null);
  const [p2pResult, setP2pResult] = useState<P2pAttemptResult | null>(null);

  const restoredRef = useRef(false);
  const lastGroupIdRef = useRef<string | null>(null);

  const connected = networkStatus?.runtime === "connected";
  const reconnecting = networkStatus?.runtime === "reconnecting";
  const meshActive = connected || reconnecting;
  const localNode = networkStatus?.local_node;
  const iface = networkStatus?.virtual_interface;
  const meshGroup = networkStatus?.mesh_group ?? null;

  const connectedIdSet = useMemo(
    () => new Set(connectedRecords.map((record) => record.id)),
    [connectedRecords],
  );

  const activeServer = useMemo(() => {
    const byId = new Map(servers.map((server) => [server.id, server]));
    const preferred = activeServerId ? byId.get(activeServerId) : undefined;
    if (preferred && connectedIdSet.has(preferred.id)) return preferred;
    for (const record of connectedRecords) {
      const found = byId.get(record.id);
      if (found) return found;
    }
    return null;
  }, [servers, activeServerId, connectedIdSet, connectedRecords]);

  const effectiveNodeName =
    nodeName.trim() || localNode?.node_name || "workstation";

  const selectedRemoteIds = useMemo(
    () => selectedNodeIds.filter((nodeId) => nodeId !== localNode?.node_id),
    [selectedNodeIds, localNode?.node_id],
  );
  const selectedMeshCount = selectedRemoteIds.length + 1;

  const visibleMeshNodeIds = useMemo(() => {
    const ids = new Set<string>();
    if (localNode?.node_id) ids.add(localNode.node_id);
    if (meshGroup?.node_ids.length) {
      for (const nodeId of meshGroup.node_ids) ids.add(nodeId);
    } else if (networkStatus?.peers.length) {
      for (const peer of networkStatus.peers) ids.add(peer.node_id);
    } else if (!meshActive && selectedRemoteIds.length) {
      for (const nodeId of selectedRemoteIds) ids.add(nodeId);
    }
    return Array.from(ids);
  }, [
    localNode?.node_id,
    meshGroup,
    networkStatus?.peers,
    meshActive,
    selectedRemoteIds,
  ]);

  const proxyStatuses = useMemo(
    () => sortServiceProxyStatuses(serviceProxies ?? {}),
    [serviceProxies],
  );
  const pathEvents = useMemo(
    () =>
      [...(eventFeed ?? [])]
        .filter((event) => event.topic === "network.path.changed")
        .sort((left, right) => right.seq - left.seq)
        .slice(0, 20),
    [eventFeed],
  );

  const refresh = useCallback(
    async (manual = false) => {
      if (!bridgeStatus.daemon_connected) return;
      if (manual) setStatusLoading(true);
      setStatusError(null);
      try {
        await refreshNetwork();
      } catch (cause) {
        setStatusError(errorMessage(cause));
      } finally {
        if (manual) setStatusLoading(false);
      }
    },
    [bridgeStatus.daemon_connected, refreshNetwork],
  );

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refresh();
    const timer = window.setInterval(() => {
      void refresh();
    }, 2_000);
    return () => window.clearInterval(timer);
  }, [bridgeStatus.daemon_connected, refresh]);

  const loadServers = useCallback(async () => {
    setServersLoading(true);
    setServersError(null);
    try {
      const result = await daemonApi.networkServerList();
      const items = [...result.items].sort((left, right) =>
        left.name.localeCompare(right.name),
      );
      setServers(items);
      const existing = new Set(items.map((server) => server.id));
      const pruned = loadConnectedServerRecords().filter((record) =>
        existing.has(record.id),
      );
      saveConnectedServerRecords(pruned);
      setConnectedRecords(pruned);
      const remembered = loadActiveServerId();
      const nextActive =
        remembered && pruned.some((record) => record.id === remembered)
          ? remembered
          : (pruned[0]?.id ?? null);
      setActiveServerId(nextActive);
      saveActiveServerId(nextActive);
      setServersLoaded(true);
    } catch (cause) {
      setServersError(errorMessage(cause));
    } finally {
      setServersLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void loadServers();
  }, [bridgeStatus.daemon_connected, loadServers]);

  useEffect(() => {
    if (networkStatus?.local_node?.node_name) {
      const localName = networkStatus.local_node.node_name;
      setNodeName((current) => current || localName);
    }
    if (networkStatus?.direct_mode) {
      setConnectDirectMode(networkStatus.direct_mode);
    }
  }, [networkStatus?.local_node?.node_name, networkStatus?.direct_mode]);

  useEffect(() => {
    const group = networkStatus?.mesh_group;
    if (!group || group.group_id === lastGroupIdRef.current) return;
    lastGroupIdRef.current = group.group_id;
    setMeshGroupName(group.name);
    setSelectedNodeIds(
      group.node_ids.filter(
        (nodeId) => nodeId !== networkStatus.local_node?.node_id,
      ),
    );
  }, [networkStatus?.mesh_group, networkStatus?.local_node?.node_id]);

  const applyDirectory = useCallback(
    (serverId: string, nodes: NetworkServerNode[], groups: NetworkGroup[]) => {
      setServerNodes(nodes);
      setServerGroups(groups);
      setDirectoryLoadedFor(serverId);
      setSelectedNodeIds((current) =>
        current.filter(
          (nodeId) =>
            nodeId === localNode?.node_id ||
            nodes.some((node) => node.node_id === nodeId),
        ),
      );
    },
    [localNode?.node_id],
  );

  const loadServerDirectory = useCallback(
    async (server: NetworkServer, silent = false): Promise<boolean> => {
      if (!hasAdminCredentials(server) || !server.network_id?.trim()) {
        const message = t("network.connectServerMissingAdmin");
        setDirectoryError(message);
        if (!silent) {
          showToast({
            tone: "warning",
            title: t("network.connectServerMissingAdminTitle"),
            message,
          });
        }
        return false;
      }
      setDirectoryLoading(true);
      setDirectoryError(null);
      try {
        const params = adminDirectoryParams(server);
        const [nodesResult, groupsResult] = await Promise.all([
          daemonApi.networkServerNodes(params),
          daemonApi.networkGroupList(params).catch(() => null),
        ]);
        applyDirectory(server.id, nodesResult.items, groupsResult?.items ?? []);
        if (!silent) {
          showToast({
            tone: "success",
            title: t("network.wizard.nodesLoaded"),
            message: t("network.wizard.nodesLoadedCount", {
              count: nodesResult.items.length,
            }),
          });
        }
        return true;
      } catch (cause) {
        const message = errorMessage(cause);
        setDirectoryError(message);
        if (!silent) {
          showToast({
            tone: "error",
            title: t("network.nodesLoadFailed"),
            message,
          });
        }
        return false;
      } finally {
        setDirectoryLoading(false);
      }
    },
    [applyDirectory, showToast, t],
  );

  useEffect(() => {
    if (restoredRef.current || !serversLoaded || !activeServer) return;
    restoredRef.current = true;
    if (connectedIdSet.has(activeServer.id)) {
      void loadServerDirectory(activeServer, true);
    }
  }, [
    serversLoaded,
    activeServer,
    connectedIdSet,
    loadServerDirectory,
  ]);

  useEffect(() => {
    if (!contextMenu) return;
    const close = () => setContextMenu(null);
    const onPointerDown = (event: MouseEvent) => {
      if (
        event.target instanceof Element &&
        event.target.closest("[data-node-context-menu]")
      ) {
        return;
      }
      close();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("scroll", close, true);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("scroll", close, true);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("resize", close);
    };
  }, [contextMenu]);

  const handleConnectServer = async (server: NetworkServer) => {
    if (connectingServerId) return;
    setConnectingServerId(server.id);
    setServerActionError(null);
    setDirectoryError(null);
    try {
      const test: NetworkTestResult = await daemonApi.networkTest({
        coordination_url: server.coordination_url.trim(),
        relay_url: server.relay_url?.trim() || null,
        failover_coordination_urls: server.failover_coordination_urls,
        failover_relay_urls: server.failover_relay_urls,
        ca_file: server.ca_file?.trim() || null,
        network_id: server.network_id?.trim() || null,
      });
      let current = server;
      if (
        server.network_id !== test.network_id ||
        server.network_name !== test.network_name
      ) {
        const updated = await daemonApi.networkServerUpdate(server.id, {
          name: server.name,
          coordination_url: server.coordination_url,
          relay_url: server.relay_url ?? null,
          failover_coordination_urls: server.failover_coordination_urls,
          failover_relay_urls: server.failover_relay_urls,
          ca_file: server.ca_file ?? null,
          network_id: test.network_id,
          network_name: test.network_name,
          admin_url: server.admin_url ?? null,
          admin_cert_file: server.admin_cert_file ?? null,
          admin_key_file: server.admin_key_file ?? null,
          admin_ca_file: server.admin_ca_file ?? null,
        });
        current = updated;
        setServers((items) =>
          items.map((item) => (item.id === updated.id ? updated : item)),
        );
      }
      if (!hasAdminCredentials(current)) {
        throw new Error(t("network.connectServerMissingAdmin"));
      }
      setDirectoryLoading(true);
      const params = adminDirectoryParams(current);
      const [nodesResult, groupsResult] = await Promise.all([
        daemonApi.networkServerNodes(params),
        daemonApi.networkGroupList(params).catch(() => null),
      ]);
      applyDirectory(current.id, nodesResult.items, groupsResult?.items ?? []);
      const records = markServerConnected(current.id, test.latency_ms);
      setConnectedRecords(records);
      setActiveServerId(current.id);
      saveActiveServerId(current.id);
      showToast({
        tone: "success",
        title: t("network.serverConnectedToast", { name: current.name }),
        message: `${test.network_name} · ${test.latency_ms} ms`,
      });
    } catch (cause) {
      const message = errorMessage(cause);
      setServerActionError(message);
      showToast({
        tone: "error",
        title: t("network.connectServerFailed"),
        message,
      });
    } finally {
      setDirectoryLoading(false);
      setConnectingServerId(null);
    }
  };

  const handleDisconnectServer = (server: NetworkServer) => {
    const records = unmarkServerConnected(server.id);
    setConnectedRecords(records);
    showToast({
      tone: "info",
      title: t("network.serverDisconnectedToast", { name: server.name }),
    });
    if (activeServer?.id === server.id) {
      const nextId =
        records.find((record) =>
          servers.some((candidate) => candidate.id === record.id),
        )?.id ?? null;
      setActiveServerId(nextId);
      saveActiveServerId(nextId);
      setServerNodes([]);
      setServerGroups([]);
      setDirectoryLoadedFor(null);
      setDirectoryError(null);
      if (nextId) {
        const next = servers.find((candidate) => candidate.id === nextId);
        if (next) void loadServerDirectory(next, true);
      }
    }
  };

  const handleViewServerNodes = (server: NetworkServer) => {
    setActiveServerId(server.id);
    saveActiveServerId(server.id);
    void loadServerDirectory(server, false);
  };

  const handleServerSaved = (saved: NetworkServer) => {
    setServers((current) => {
      const exists = current.some((server) => server.id === saved.id);
      const next = exists
        ? current.map((server) => (server.id === saved.id ? saved : server))
        : [...current, saved];
      return next.sort((left, right) => left.name.localeCompare(right.name));
    });
    setServerDialog(null);
    setServerActionError(null);
    showToast({
      tone: "success",
      title: t("network.serverSavedToast", { name: saved.name }),
    });
    if (activeServer?.id === saved.id && connectedIdSet.has(saved.id)) {
      void loadServerDirectory(saved, true);
    }
  };

  const handleServerDeployed = (result: NetworkServerDeployResult) => {
    const saved = result.server;
    setServers((current) => {
      const exists = current.some((server) => server.id === saved.id);
      const next = exists
        ? current.map((server) => (server.id === saved.id ? saved : server))
        : [...current, saved];
      return next.sort((left, right) => left.name.localeCompare(right.name));
    });
    showToast({
      tone: "success",
      title: t("network.serverDeployedToast", { name: saved.name }),
    });
  };

  const handleConnectDeployedServer = (server: NetworkServer) => {
    setDeployServerOpen(false);
    void handleConnectServer(server);
  };

  const handleDeleteServer = async () => {
    if (!deleteServerTarget) return;
    setDeleteServerBusy(true);
    setDeleteServerError(null);
    try {
      const deletedId = deleteServerTarget.id;
      const deletedName = deleteServerTarget.name;
      await daemonApi.networkServerDelete(deletedId);
      const remaining = servers.filter((server) => server.id !== deletedId);
      setServers(remaining);
      const records = unmarkServerConnected(deletedId);
      setConnectedRecords(records);
      if (activeServer?.id === deletedId) {
        const nextId =
          records.find((record) =>
            remaining.some((server) => server.id === record.id),
          )?.id ?? null;
        setActiveServerId(nextId);
        saveActiveServerId(nextId);
        setServerNodes([]);
        setServerGroups([]);
        setDirectoryLoadedFor(null);
        setDirectoryError(null);
        if (nextId) {
          const next = remaining.find((server) => server.id === nextId);
          if (next) void loadServerDirectory(next, true);
        }
      }
      setDeleteServerTarget(null);
      showToast({
        tone: "success",
        title: t("network.serverDeletedToast", { name: deletedName }),
      });
    } catch (cause) {
      setDeleteServerError(errorMessage(cause));
    } finally {
      setDeleteServerBusy(false);
    }
  };

  const handleToggleNode = (nodeId: string) => {
    if (busy !== null || meshActive) return;
    setSelectedNodeIds((current) =>
      toggleSelectedNode(current, nodeId, localNode?.node_id),
    );
    setConnectError(null);
  };

  const handleApplyGroup = (group: NetworkGroup) => {
    if (group.all_nodes || meshActive) return;
    setMeshGroupName(group.name);
    setSelectedNodeIds(
      group.node_ids
        .filter((nodeId) => nodeId !== localNode?.node_id)
        .slice(0, MAX_REMOTE_MESH_NODES),
    );
    setConnectError(null);
  };

  const handleDeleteGroup = async (group: NetworkGroup) => {
    if (!activeServer) {
      setDirectoryError(t("network.selectServerHint"));
      return;
    }
    if (!hasAdminCredentials(activeServer) || !activeServer.network_id?.trim()) {
      setDirectoryError(t("network.connectServerMissingAdmin"));
      return;
    }
    setBusy(`group-delete:${group.id}`);
    setDirectoryError(null);
    try {
      await daemonApi.networkGroupDelete({
        ...adminDirectoryParams(activeServer),
        group_id: group.id,
        expected_revision: group.revision,
      });
      await loadServerDirectory(activeServer, true);
      showToast({
        tone: "success",
        title: t("network.wizard.groupDeletedToast"),
      });
    } catch (cause) {
      const message = errorMessage(cause);
      setDirectoryError(message);
      showToast({
        tone: "error",
        title: t("network.wizard.groupDeleteFailed"),
        message,
      });
    } finally {
      setBusy(null);
    }
  };

  const ensureEnrollmentToken = async (
    server: NetworkServer,
    networkId: string,
  ): Promise<string | null> => {
    if (localNode?.network_id === networkId) return null;
    if (localNode && localNode.network_id !== networkId) {
      throw new Error(t("network.localNodeOtherNetwork"));
    }
    if (!hasAdminCredentials(server)) {
      throw new Error(t("network.connectServerMissingAdmin"));
    }
    const admin = adminDirectoryParams(server);
    const created = await daemonApi.networkTokenCreate({
      server_url: admin.server_url,
      admin_cert_file: admin.admin_cert_file,
      admin_key_file: admin.admin_key_file,
      admin_ca_file: admin.admin_ca_file,
      network_id: networkId,
      tenant_id: "default",
      node_name: effectiveNodeName,
      ttl_seconds: 600,
    });
    return created.token;
  };

  const buildConnectParams = (
    server: NetworkServer,
    enrollmentToken: string | null,
  ): NetworkConnectParams => {
    const listenPortValue = listenPort.trim() ? Number(listenPort) : null;
    return {
      network_id: server.network_id ?? "",
      node_name: effectiveNodeName,
      coordination_url: server.coordination_url.trim(),
      relay_url: server.relay_url?.trim() || null,
      failover_coordination_urls: server.failover_coordination_urls,
      failover_relay_urls: server.failover_relay_urls,
      ca_file: server.ca_file?.trim() || null,
      enrollment_token: enrollmentToken,
      interface_name: interfaceName.trim() || null,
      listen_port: listenPortValue,
      direct_mode: connectDirectMode,
      enable_tun: enableTun,
      auto_connect: autoConnect,
      service_proxies: parseServiceProxiesOrThrow(
        serviceProxiesText,
        t("network.serviceProxyInvalid"),
      ),
    };
  };

  const handleConnectMesh = async () => {
    if (!activeServer) {
      setConnectError(t("network.selectServerHint"));
      return;
    }
    setBusy("connect-mesh");
    setConnectError(null);
    try {
      if (!activeServer.network_id?.trim()) {
        throw new Error(t("network.wizard.errorNetworkIdRequired"));
      }
      if (!hasAdminCredentials(activeServer)) {
        throw new Error(t("network.connectServerMissingAdmin"));
      }
      if (selectedRemoteIds.length === 0) {
        throw new Error(t("network.wizard.meshSelectRequired"));
      }
      if (selectedRemoteIds.length + 1 > MAX_MESH_NODES) {
        throw new Error(
          t("network.wizard.meshLimit", { count: MAX_MESH_NODES }),
        );
      }
      const token = await ensureEnrollmentToken(
        activeServer,
        activeServer.network_id,
      );
      const admin = adminDirectoryParams(activeServer);
      const outcome = await daemonApi.networkConnect(
        {
          ...buildConnectParams(activeServer, token),
          selected_node_ids: selectedRemoteIds,
          network_group: meshGroupName.trim() || null,
          server_url: admin.server_url,
          admin_cert_file: admin.admin_cert_file,
          admin_key_file: admin.admin_key_file,
          admin_ca_file: admin.admin_ca_file,
        },
        { idempotency_key: newIdempotencyKey("gui-network-mesh-connect") },
      );
      if (outcome.operation_id) {
        const operation = await waitForOperation(outcome.operation_id, 35_000);
        if (operation?.status !== "succeeded") {
          throw new Error(
            operation?.error?.message ?? t("network.connectFailed"),
          );
        }
      }
      await refreshNetwork();
      showToast({
        tone: "success",
        title: t("network.wizard.meshConnectedToast"),
        message: meshGroupName.trim() || undefined,
      });
    } catch (cause) {
      setConnectError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const handleDisconnectMesh = async () => {
    setBusy("disconnect");
    setConnectError(null);
    try {
      await daemonApi.networkDisconnect();
      await refreshNetwork();
      showToast({
        tone: "success",
        title: t("network.vpnDisconnectedToast"),
      });
    } catch (cause) {
      setConnectError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const handleModeSelect = async (mode: DirectMode) => {
    setConnectDirectMode(mode);
    if (!meshActive) return;
    setBusy(`mode-${mode}`);
    try {
      await daemonApi.networkSetDirectMode(mode);
      await refreshNetwork();
      showToast({
        tone: "success",
        title: t("network.directModeUpdated"),
        message:
          mode === "auto" ? t("network.modeAutoHint") : t("network.modeRelayHint"),
      });
    } catch (cause) {
      showToast({
        tone: "error",
        title: t("common.error"),
        message: errorMessage(cause),
      });
    } finally {
      setBusy(null);
    }
  };

  const pollPeerPath = async (nodeId: string): Promise<PeerPathState | null> => {
    const deadline = Date.now() + 8_000;
    let latest: PeerPathState | null = null;
    for (let attempt = 0; attempt < 9; attempt += 1) {
      const status = await daemonApi.networkStatus();
      latest = status.peers.find((peer) => peer.node_id === nodeId) ?? null;
      if (
        latest &&
        (latest.path === "direct" ||
          latest.path === "relayed" ||
          latest.path === "unreachable")
      ) {
        return latest;
      }
      if (Date.now() >= deadline) break;
      await new Promise((resolve) => setTimeout(resolve, 1_000));
    }
    return latest;
  };

  const handleAttemptP2p = async (node: NetworkServerNode) => {
    if (!activeServer || p2pBusyNodeId) return;
    setP2pBusyNodeId(node.node_id);
    setP2pResult(null);
    setConnectError(null);
    let reconstructed = false;
    try {
      if (!node.online) {
        throw new Error(t("network.p2pOfflineDisabled"));
      }
      if (node.node_id === localNode?.node_id) {
        throw new Error(t("network.p2pLocalDisabled"));
      }
      if (!activeServer.network_id?.trim()) {
        throw new Error(t("network.wizard.errorNetworkIdRequired"));
      }
      if (!hasAdminCredentials(activeServer)) {
        throw new Error(t("network.connectServerMissingAdmin"));
      }
      const currentStatus = await daemonApi.networkStatus();
      const currentlyConnected =
        currentStatus.runtime === "connected" ||
        currentStatus.runtime === "reconnecting";
      const inMesh =
        currentlyConnected && isNodeInMesh(currentStatus, node.node_id);
      if (currentlyConnected && !inMesh) {
        await daemonApi.networkDisconnect();
        await refreshNetwork();
      }
      if (!currentlyConnected || !inMesh) {
        const token = await ensureEnrollmentToken(
          activeServer,
          activeServer.network_id,
        );
        const admin = adminDirectoryParams(activeServer);
        const outcome = await daemonApi.networkConnect(
          {
            ...buildConnectParams(activeServer, token),
            selected_node_ids: [node.node_id],
            network_group: null,
            server_url: admin.server_url,
            admin_cert_file: admin.admin_cert_file,
            admin_key_file: admin.admin_key_file,
            admin_ca_file: admin.admin_ca_file,
          },
          { idempotency_key: newIdempotencyKey("gui-network-p2p-connect") },
        );
        if (outcome.operation_id) {
          const operation: Operation | null = await waitForOperation(
            outcome.operation_id,
            35_000,
          );
          if (operation?.status !== "succeeded") {
            throw new Error(
              operation?.error?.message ?? t("network.connectFailed"),
            );
          }
        }
        reconstructed = true;
        setSelectedNodeIds([node.node_id]);
        setMeshGroupName("");
        await refreshNetwork();
      } else if (currentStatus.direct_mode === "relay_only") {
        await daemonApi.networkSetDirectMode("auto");
        await refreshNetwork();
      }

      const peer = await pollPeerPath(node.node_id);
      const finalStatus = await daemonApi.networkStatus().catch(() => null);
      const finalPeer =
        finalStatus?.peers.find((item) => item.node_id === node.node_id) ??
        peer;
      const directoryNode = finalStatus?.nodes.find(
        (item) => item.node_id === node.node_id,
      );
      const path = (finalPeer?.path ?? "connecting") as ConnectionPath;
      const result: P2pAttemptResult = {
        node: {
          ...node,
          node_name: directoryNode?.node_name ?? node.node_name,
          virtual_ip: directoryNode?.virtual_ip ?? node.virtual_ip,
          online: directoryNode?.online ?? node.online,
        },
        path,
        online: directoryNode?.online ?? node.online,
        reconstructed,
        detail:
          path === "unreachable"
            ? t("network.p2pUnreachableHint")
            : undefined,
      };
      setP2pResult(result);
      await refreshNetwork();
      if (path === "direct") {
        showToast({
          tone: "success",
          title: t("network.p2pDirectToast"),
          message: node.node_name,
        });
      } else if (path === "relayed") {
        showToast({
          tone: "info",
          title: t("network.p2pRelayedToast"),
          message: node.node_name,
        });
      } else if (path === "unreachable") {
        showToast({
          tone: "error",
          title: t("network.p2pFailed"),
          message: t("network.p2pUnreachableHint"),
        });
      } else {
        showToast({
          tone: "warning",
          title: t("network.p2pPendingToast"),
          message: node.node_name,
        });
      }
    } catch (cause) {
      const message = errorMessage(cause);
      setP2pResult({
        node,
        path: "failed",
        online: node.online,
        reconstructed,
        detail: message,
      });
      setConnectError(message);
      showToast({
        tone: "error",
        title: t("network.p2pFailed"),
        message,
      });
    } finally {
      setP2pBusyNodeId(null);
    }
  };

  const openNodeContextMenu = (
    event: ReactMouseEvent,
    node: NetworkServerNode,
  ) => {
    event.preventDefault();
    const width = typeof window !== "undefined" ? window.innerWidth : 1024;
    const height = typeof window !== "undefined" ? window.innerHeight : 768;
    setContextMenu({
      node,
      x: Math.max(8, Math.min(event.clientX, width - 240)),
      y: Math.max(8, Math.min(event.clientY, height - 150)),
    });
  };

  const localAddressForNode = (nodeId: string): string | null => {
    const forward = (forwards ?? []).find(
      (item) => item.node_id === nodeId && item.status === "active",
    );
    return forward ? `${forward.bind_address}:${forward.local_port}` : null;
  };

  const meshNodeView = (nodeId: string) => {
    if (localNode?.node_id === nodeId) {
      return {
        nodeId,
        name: localNode.node_name,
        online: localNode.online,
        virtualIp: localNode.virtual_ip ?? null,
        local: true,
      };
    }
    const live = networkStatus?.nodes.find((node) => node.node_id === nodeId);
    const directory = serverNodes.find((node) => node.node_id === nodeId);
    return {
      nodeId,
      name: live?.node_name ?? directory?.node_name ?? shortId(nodeId, 16),
      online: live?.online ?? directory?.online ?? false,
      virtualIp: live?.virtual_ip ?? directory?.virtual_ip ?? null,
      local: false,
    };
  };

  const nodeRows = serverNodes.filter(
    (node) => node.node_id !== localNode?.node_id,
  );

  return (
    <div className="page">
      <div className="page-head">
        <div>
          <h2 className="sr-only">{t("network.title")}</h2>
          <p>{t("network.desc")}</p>
        </div>
        <div className="toolbar">
          <button
            type="button"
            className="btn secondary"
            onClick={() => void loadServers()}
            disabled={serversLoading || !bridgeStatus.daemon_connected}
          >
            <RefreshCw
              size={14}
              className={serversLoading ? "spin-icon" : undefined}
            />
            {t("common.refresh")}
          </button>
          <button
            type="button"
            className="btn secondary"
            onClick={() => setDeployServerOpen(true)}
            disabled={!bridgeStatus.daemon_connected}
          >
            <Rocket size={14} />
            {t("network.deployServerEntry")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={() => setServerDialog("create")}
            disabled={!bridgeStatus.daemon_connected}
          >
            <Plus size={14} />
            {t("network.addServer")}
          </button>
        </div>
      </div>

      {statusError ? (
        <InlineError
          message={statusError}
          onRetry={() => void refresh(true)}
        />
      ) : null}

      <section className="card network-servers-card">
        <div className="card-header">
          <div>
            <h3>{t("network.serversTitle")}</h3>
            <p>{t("network.serversDesc")}</p>
          </div>
          <StatusBadge tone={servers.length > 0 ? "info" : "neutral"}>
            {servers.length}
          </StatusBadge>
        </div>
        <div className="card-body">
          <div className="inline-info">
            <ShieldCheck size={14} />
            <span>{t("network.serverConnectHint")}</span>
          </div>
          {serversError ? (
            <div className="editor-error" style={{ marginTop: 10 }}>
              <InlineError
                message={serversError}
                onRetry={() => void loadServers()}
              />
            </div>
          ) : null}
          {serverActionError ? (
            <div className="editor-error" style={{ marginTop: 10 }}>
              <InlineError message={serverActionError} />
            </div>
          ) : null}

          {!bridgeStatus.daemon_connected ? (
            <EmptyState
              compact
              icon={<Globe2 size={22} />}
              title={t("connection.bannerTitle")}
              description={t("connection.bannerBody")}
              action={
                <button
                  type="button"
                  className="btn secondary"
                  onClick={() => void loadServers()}
                  disabled
                >
                  {t("common.refresh")}
                </button>
              }
            />
          ) : serversLoading && servers.length === 0 ? (
            <div className="hosts-loading">
              <span className="spinner" />
            </div>
          ) : servers.length === 0 ? (
            <EmptyState
              compact
              icon={<Router size={22} />}
              title={t("network.serversEmptyTitle")}
              description={t("network.serversEmptyDesc")}
              action={
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => setServerDialog("create")}
                >
                  <Plus size={14} />
                  {t("network.addServer")}
                </button>
              }
            />
          ) : (
            <div className="table-wrap" style={{ marginTop: 10 }}>
              <table className="data-table network-servers-table">
                <thead>
                  <tr>
                    <th>{t("network.serverColumn")}</th>
                    <th>{t("network.networkColumn")}</th>
                    <th>{t("network.endpointColumn")}</th>
                    <th>{t("common.status")}</th>
                    <th>{t("network.actionsColumn")}</th>
                  </tr>
                </thead>
                <tbody>
                  {servers.map((server) => {
                    const isConnected = connectedIdSet.has(server.id);
                    const isActive = activeServer?.id === server.id;
                    const record = connectedRecords.find(
                      (item) => item.id === server.id,
                    );
                    const isConnecting = connectingServerId === server.id;
                    return (
                      <tr
                        key={server.id}
                        className={
                          isActive
                            ? "network-server-row active"
                            : "network-server-row"
                        }
                      >
                        <td>
                          <div className="cell-main">{server.name}</div>
                          <div className="cell-sub mono">
                            {shortId(server.id, 12)}
                          </div>
                        </td>
                        <td>
                          {server.network_name ? (
                            <div className="cell-main">
                              {server.network_name}
                            </div>
                          ) : (
                            <span className="muted">
                              {t("network.networkUnknown")}
                            </span>
                          )}
                          {server.network_id ? (
                            <div className="cell-sub mono">
                              {server.network_id}
                            </div>
                          ) : null}
                        </td>
                        <td>
                          <div
                            className="mono"
                            style={{ overflowWrap: "anywhere" }}
                          >
                            {server.coordination_url}
                          </div>
                          {server.relay_url ? (
                            <div className="cell-sub mono">
                              {server.relay_url}
                            </div>
                          ) : null}
                        </td>
                        <td>
                          <StatusBadge
                            tone={isConnected ? "success" : "neutral"}
                            dot
                          >
                            {isConnected
                              ? t("network.serverConnected")
                              : t("network.serverDisconnected")}
                          </StatusBadge>
                          {isConnected && isActive ? (
                            <div className="cell-sub">
                              {t("network.currentServer")}
                            </div>
                          ) : null}
                          {record?.latency_ms != null ? (
                            <div className="cell-sub">
                              {record.latency_ms} ms
                            </div>
                          ) : null}
                        </td>
                        <td>
                          <div
                            className="toolbar"
                            style={{ gap: 6, flexWrap: "wrap" }}
                          >
                            {isConnected ? (
                              <>
                                {!isActive ? (
                                  <button
                                    type="button"
                                    className="btn sm secondary"
                                    onClick={() =>
                                      handleViewServerNodes(server)
                                    }
                                    disabled={directoryLoading}
                                  >
                                    <Router size={13} />
                                    {t("network.viewNodes")}
                                  </button>
                                ) : null}
                                <button
                                  type="button"
                                  className="btn sm secondary"
                                  onClick={() => handleDisconnectServer(server)}
                                >
                                  <WifiOff size={13} />
                                  {t("network.disconnectServer")}
                                </button>
                              </>
                            ) : (
                              <button
                                type="button"
                                className="btn sm primary"
                                onClick={() => void handleConnectServer(server)}
                                disabled={
                                  isConnecting ||
                                  connectingServerId !== null ||
                                  !bridgeStatus.daemon_connected
                                }
                              >
                                {isConnecting ? (
                                  <span className="spinner small" />
                                ) : (
                                  <Play size={13} />
                                )}
                                {isConnecting
                                  ? t("network.connectingServer")
                                  : t("network.connectServer")}
                              </button>
                            )}
                            <button
                              type="button"
                              className="icon-btn"
                              title={t("network.editServer")}
                              aria-label={t("network.editServer")}
                              onClick={() => setServerDialog(server)}
                            >
                              <Pencil size={14} />
                            </button>
                            <button
                              type="button"
                              className="icon-btn"
                              title={t("network.deleteServer")}
                              aria-label={t("network.deleteServer")}
                              onClick={() => {
                                setDeleteServerError(null);
                                setDeleteServerTarget(server);
                              }}
                            >
                              <Trash2 size={14} />
                            </button>
                          </div>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </div>
      </section>

      <section className="card network-nodes-card" style={{ marginTop: 14 }}>
        <div className="card-header">
          <div>
            <h3>
              {activeServer
                ? t("network.nodesTitleFor", { name: activeServer.name })
                : t("network.nodesTitle")}
            </h3>
            <p>
              {activeServer
                ? `${activeServer.network_name ?? "—"} · ${
                    activeServer.network_id ?? "—"
                  }`
                : t("network.nodesConnectGuide")}
            </p>
          </div>
          <div className="toolbar">
            {directoryLoading ? <span className="spinner small" /> : null}
            {activeServer ? (
              <button
                type="button"
                className="btn sm secondary"
                onClick={() => void loadServerDirectory(activeServer, false)}
                disabled={directoryLoading}
              >
                <RefreshCw size={13} />
                {t("network.reloadNodes")}
              </button>
            ) : null}
          </div>
        </div>
        <div className="card-body">
          {!activeServer ? (
            <div className="inline-info">
              <Globe2 size={14} />
              <span>{t("network.nodesConnectGuide")}</span>
            </div>
          ) : (
            <>
              <div className="network-runtime-strip">
                <StatusBadge
                  tone={runtimeTone(networkStatus?.runtime)}
                  dot
                  pulse={connected}
                >
                  {t(
                    `status.${networkStatus?.runtime ?? "disconnected"}` as Parameters<
                      typeof t
                    >[0],
                  )}
                </StatusBadge>
                <span className="cell-sub">
                  {t("network.runtimeSummary", {
                    direct: networkStatus?.summary.direct_peers ?? 0,
                    relay: networkStatus?.summary.relayed_peers ?? 0,
                  })}
                </span>
                <span className="cell-sub mono">
                  {t("network.localVip")}:{" "}
                  {iface?.local_virtual_ip ?? localNode?.virtual_ip ?? "—"}
                </span>
              </div>
              {directoryError ? (
                <div className="editor-error" style={{ marginTop: 8 }}>
                  <InlineError message={directoryError} />
                </div>
              ) : null}
              {localNode &&
              activeServer.network_id &&
              localNode.network_id !== activeServer.network_id ? (
                <div className="inline-warning" style={{ marginTop: 8 }}>
                  {t("network.localNodeOtherNetwork")}
                </div>
              ) : null}

              {directoryLoadedFor === activeServer.id ? (
                <>
                  <div className="inline-info" style={{ marginTop: 10 }}>
                    <ShieldCheck size={14} />
                    <span>{t("network.rightClickP2pHint")}</span>
                    <span className="muted">
                      {" "}
                      ·{" "}
                      {t("network.wizard.meshSelectionCount", {
                        count: selectedMeshCount,
                        max: MAX_MESH_NODES,
                      })}
                    </span>
                  </div>
                  <div className="table-wrap" style={{ marginTop: 10 }}>
                    <table className="data-table network-nodes-table">
                      <thead>
                        <tr>
                          <th>{t("network.wizard.colNode")}</th>
                          <th>{t("network.wizard.colStatus")}</th>
                          <th>{t("network.wizard.colVip")}</th>
                          <th>{t("network.wizard.colPath")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        <tr className="network-local-node-row">
                          <td>
                            <label className="checkbox-row">
                              <input
                                type="checkbox"
                                checked
                                disabled
                                aria-label={t("network.wizard.localAutoLabel")}
                              />
                              <span>
                                {localNode?.node_name ?? effectiveNodeName}
                              </span>
                            </label>
                            <div className="cell-sub">
                              {t("network.wizard.localAutoIncluded")}
                            </div>
                          </td>
                          <td>
                            <StatusBadge
                              tone={localNode?.online ? "success" : "neutral"}
                              dot
                            >
                              {localNode?.online
                                ? t("network.nodeOnline")
                                : localNode
                                  ? t("network.nodeOffline")
                                  : t("network.wizard.notEnrolledYet")}
                            </StatusBadge>
                          </td>
                          <td className="mono">
                            {localNode?.virtual_ip ?? "—"}
                          </td>
                          <td>
                            <StatusBadge tone="info">
                              {t("network.wizard.localNode")}
                            </StatusBadge>
                          </td>
                        </tr>
                        {nodeRows.map((node) => {
                          const checked = selectedNodeIds.includes(node.node_id);
                          const limitReached =
                            selectedRemoteIds.length >= MAX_REMOTE_MESH_NODES;
                          const peer = networkStatus?.peers.find(
                            (candidate) => candidate.node_id === node.node_id,
                          );
                          const p2pBusy = p2pBusyNodeId === node.node_id;
                          return (
                            <tr
                              key={node.node_id}
                              className="network-node-row"
                              tabIndex={0}
                              title={t("network.rightClickP2pHint")}
                              onContextMenu={(event) =>
                                openNodeContextMenu(event, node)
                              }
                              onKeyDown={(event) => {
                                if (
                                  event.key === "ContextMenu" ||
                                  (event.shiftKey && event.key === "F10")
                                ) {
                                  event.preventDefault();
                                  const rect =
                                    event.currentTarget.getBoundingClientRect();
                                  setContextMenu({
                                    node,
                                    x: rect.left + 24,
                                    y: rect.bottom,
                                  });
                                }
                              }}
                            >
                              <td>
                                <label className="checkbox-row">
                                  <input
                                    type="checkbox"
                                    checked={checked}
                                    disabled={
                                      busy !== null ||
                                      meshActive ||
                                      (!checked && limitReached)
                                    }
                                    aria-label={t(
                                      "network.wizard.selectNodeLabel",
                                      { name: node.node_name },
                                    )}
                                    onChange={() =>
                                      handleToggleNode(node.node_id)
                                    }
                                  />
                                  <span>{node.node_name}</span>
                                </label>
                                <div className="cell-sub mono">
                                  {shortId(node.node_id, 12)}
                                </div>
                              </td>
                              <td>
                                <StatusBadge
                                  tone={node.online ? "success" : "neutral"}
                                  dot
                                >
                                  {node.online
                                    ? t("network.nodeOnline")
                                    : t("network.nodeOffline")}
                                </StatusBadge>
                              </td>
                              <td className="mono">
                                {node.virtual_ip ?? "—"}
                              </td>
                              <td>
                                {p2pBusy ? (
                                  <StatusBadge tone="warning" dot pulse>
                                    {t("network.p2pAttempting")}
                                  </StatusBadge>
                                ) : peer ? (
                                  <StatusBadge
                                    tone={pathTone(peer.path)}
                                    dot
                                  >
                                    {t(
                                      `status.${peer.path}` as Parameters<
                                        typeof t
                                      >[0],
                                    )}
                                  </StatusBadge>
                                ) : checked ? (
                                  <StatusBadge tone="warning">
                                    {meshActive
                                      ? t("network.wizard.joinedPending")
                                      : t("network.wizard.selectedPending")}
                                  </StatusBadge>
                                ) : (
                                  <span className="muted">—</span>
                                )}
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>

                  {nodeRows.length === 0 ? (
                    <div style={{ marginTop: 10 }}>
                      <EmptyState
                        compact
                        icon={<Router size={20} />}
                        title={t("network.noNodesTitle")}
                        description={t("network.noNodesDesc")}
                        action={
                          <button
                            type="button"
                            className="btn secondary"
                            onClick={() => navigate("hosts", "deploy-agent")}
                          >
                            {t("network.goDeployAgent")}
                          </button>
                        }
                      />
                    </div>
                  ) : null}

                  <div className="form-grid" style={{ marginTop: 12 }}>
                    <Field
                      label={t("network.localNodeName")}
                      hint={t("network.localNodeNameHint")}
                    >
                      <input
                        className="input"
                        value={nodeName}
                        placeholder="workstation"
                        disabled={Boolean(localNode) || meshActive}
                        onChange={(event) =>
                          setNodeName(event.target.value)
                        }
                      />
                    </Field>
                    <Field
                      label={t("network.wizard.meshGroupName")}
                      hint={t("network.wizard.meshGroupNameHint")}
                    >
                      <input
                        className="input mono"
                        value={meshGroupName}
                        placeholder="office-mesh"
                        disabled={meshActive}
                        onChange={(event) => {
                          setMeshGroupName(event.target.value);
                          setConnectError(null);
                        }}
                      />
                    </Field>
                  </div>

                  {serverGroups.length > 0 ? (
                    <div style={{ marginTop: 10 }}>
                      <div className="field-label">
                        {t("network.wizard.existingGroups")}
                      </div>
                      <div
                        className="toolbar"
                        style={{ flexWrap: "wrap", marginTop: 6 }}
                      >
                        {serverGroups.map((group) => (
                          <div key={group.id} className="mesh-group-chip">
                            <span className="mono">{group.name}</span>
                            <StatusBadge
                              tone={group.all_nodes ? "warning" : "info"}
                            >
                              {group.all_nodes
                                ? t("network.wizard.groupAllNodes")
                                : t("network.wizard.groupNodeCount", {
                                    count: group.node_ids.length,
                                  })}
                            </StatusBadge>
                            {!group.all_nodes ? (
                              <button
                                type="button"
                                className="btn secondary"
                                disabled={busy !== null || meshActive}
                                onClick={() => handleApplyGroup(group)}
                              >
                                {t("network.wizard.applyGroup")}
                              </button>
                            ) : null}
                            <button
                              type="button"
                              className="btn danger"
                              disabled={busy !== null || meshActive}
                              onClick={() => void handleDeleteGroup(group)}
                            >
                              {t("network.wizard.deleteGroup")}
                            </button>
                          </div>
                        ))}
                      </div>
                    </div>
                  ) : null}

                  <div
                    className="toolbar"
                    style={{ marginTop: 12, flexWrap: "wrap" }}
                  >
                    {meshActive ? (
                      <button
                        type="button"
                        className="btn danger"
                        disabled={busy !== null}
                        onClick={() => void handleDisconnectMesh()}
                      >
                        <Square size={14} />
                        {t("network.wizard.disconnectMesh")}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="btn primary"
                        disabled={
                          busy !== null ||
                          !bridgeStatus.daemon_connected ||
                          selectedRemoteIds.length === 0 ||
                          !hasAdminCredentials(activeServer) ||
                          !activeServer.network_id
                        }
                        onClick={() => void handleConnectMesh()}
                      >
                        <ShieldCheck size={14} />
                        {busy === "connect-mesh"
                          ? t("network.wizard.connecting")
                          : t("network.wizard.confirmMesh")}
                      </button>
                    )}
                    {meshActive ? (
                      <span className="cell-sub">
                        {t("network.meshActiveHint")}
                      </span>
                    ) : (
                      <span className="cell-sub">
                        {t("network.meshConfirmHint")}
                      </span>
                    )}
                  </div>

                  {connectError ? (
                    <div className="editor-error" style={{ marginTop: 8 }}>
                      <InlineError message={connectError} />
                    </div>
                  ) : null}

                  <details
                    className="wizard-advanced network-advanced"
                    style={{ marginTop: 12 }}
                  >
                    <summary>
                      <span>{t("network.wizard.connectAdvanced")}</span>
                      <small>{t("network.wizard.connectAdvancedHint")}</small>
                    </summary>
                    <div className="wizard-advanced-body">
                      <div className="form-grid">
                        <Field label={t("network.interfaceName")}>
                          <input
                            className="input mono"
                            value={interfaceName}
                            placeholder="skein0"
                            disabled={meshActive}
                            onChange={(event) =>
                              setInterfaceName(event.target.value)
                            }
                          />
                        </Field>
                        <Field label={t("network.listenPort")}>
                          <input
                            className="input"
                            type="number"
                            min={1}
                            max={65535}
                            value={listenPort}
                            placeholder="auto"
                            disabled={meshActive}
                            onChange={(event) =>
                              setListenPort(event.target.value)
                            }
                          />
                        </Field>
                        <Field
                          label={t("network.serviceProxies")}
                          hint={t("network.serviceProxiesHint")}
                          className="span-2"
                        >
                          <textarea
                            className="textarea mono"
                            rows={2}
                            value={serviceProxiesText}
                            placeholder={
                              "tcp:8080=8080\nudp:5353=127.0.0.1:5353"
                            }
                            disabled={meshActive}
                            onChange={(event) =>
                              setServiceProxiesText(event.target.value)
                            }
                          />
                        </Field>
                        <div className="span-2 checkbox-row">
                          <label className="checkbox-row">
                            <input
                              type="checkbox"
                              checked={enableTun}
                              disabled={meshActive}
                              onChange={(event) =>
                                setEnableTun(event.target.checked)
                              }
                            />
                            <span>{t("network.enableTun")}</span>
                          </label>
                          <label className="checkbox-row">
                            <input
                              type="checkbox"
                              checked={autoConnect}
                              disabled={meshActive}
                              onChange={(event) =>
                                setAutoConnect(event.target.checked)
                              }
                            />
                            <span>{t("network.autoConnect")}</span>
                          </label>
                        </div>
                        <div className="span-2">
                          <div className="field-label">
                            {t("network.directMode")}
                          </div>
                          <div className="segmented" style={{ marginTop: 6 }}>
                            <button
                              type="button"
                              className={`segment${
                                connectDirectMode === "auto" ? " active" : ""
                              }`}
                              disabled={busy !== null}
                              onClick={() => void handleModeSelect("auto")}
                            >
                              {t("network.modeAuto")}
                            </button>
                            <button
                              type="button"
                              className={`segment${
                                connectDirectMode === "relay_only"
                                  ? " active"
                                  : ""
                              }`}
                              disabled={busy !== null}
                              onClick={() =>
                                void handleModeSelect("relay_only")
                              }
                            >
                              {t("network.modeRelayOnly")}
                            </button>
                          </div>
                        </div>
                      </div>
                    </div>
                  </details>

                  {visibleMeshNodeIds.length > 0 ? (
                    <div style={{ marginTop: 14 }}>
                      <div
                        className="card-header"
                        style={{ padding: 0, borderBottom: "none" }}
                      >
                        <div>
                          <h4>{t("network.wizard.meshMembersTitle")}</h4>
                          <p>{t("network.wizard.meshMembersDesc")}</p>
                        </div>
                        <div className="toolbar">
                          <StatusBadge tone="success">
                            {t("network.summaryDirect")}:{" "}
                            {networkStatus?.summary.direct_peers ?? 0}
                          </StatusBadge>
                          <StatusBadge tone="info">
                            {t("network.summaryRelay")}:{" "}
                            {networkStatus?.summary.relayed_peers ?? 0}
                          </StatusBadge>
                        </div>
                      </div>
                      <div style={{ marginTop: 8 }}>
                        <table className="data-table">
                          <thead>
                            <tr>
                              <th>{t("network.wizard.colNode")}</th>
                              <th>{t("network.wizard.colVip")}</th>
                              <th>{t("network.wizard.colPath")}</th>
                            </tr>
                          </thead>
                          <tbody>
                            {visibleMeshNodeIds.map((nodeId) => {
                              const info = meshNodeView(nodeId);
                              const peer = networkStatus?.peers.find(
                                (candidate) => candidate.node_id === nodeId,
                              );
                              const selected =
                                selectedRemoteIds.includes(nodeId);
                              const pathLabel = info.local
                                ? t("network.wizard.localNode")
                                : peer
                                  ? t(
                                      `status.${peer.path}` as Parameters<
                                        typeof t
                                      >[0],
                                    )
                                  : selected && !meshActive
                                    ? t("network.wizard.selectedPending")
                                    : info.online
                                      ? t("network.wizard.joinedPending")
                                      : t("network.wizard.offlineNode");
                              const tone = info.local
                                ? "info"
                                : peer
                                  ? pathTone(peer.path)
                                  : selected && !meshActive
                                    ? "warning"
                                    : "neutral";
                              return (
                                <tr key={nodeId}>
                                  <td>
                                    <div className="cell-main">{info.name}</div>
                                    <div className="cell-sub mono">
                                      {shortId(nodeId, 12)}
                                    </div>
                                  </td>
                                  <td className="mono">
                                    {info.virtualIp ?? "—"}
                                  </td>
                                  <td>
                                    <StatusBadge
                                      tone={tone}
                                      dot={Boolean(peer)}
                                    >
                                      {pathLabel}
                                    </StatusBadge>
                                  </td>
                                </tr>
                              );
                            })}
                          </tbody>
                        </table>
                      </div>
                    </div>
                  ) : null}
                </>
              ) : directoryLoading ? (
                <div className="hosts-loading">
                  <span className="spinner" />
                </div>
              ) : (
                <div className="toolbar" style={{ marginTop: 10 }}>
                  <button
                    type="button"
                    className="btn secondary"
                    onClick={() =>
                      void loadServerDirectory(activeServer, false)
                    }
                  >
                    <RefreshCw size={14} />
                    {t("network.loadNodes")}
                  </button>
                </div>
              )}
            </>
          )}
        </div>
      </section>

      {p2pResult ? (
        <section className="card" style={{ marginTop: 14 }}>
          <div className="card-body">
            <ConnectionParamsPanel
              title={
                p2pResult.path === "failed"
                  ? t("network.p2pResultFailed")
                  : t("connectionParams.title")
              }
              value={{
                nodeName: p2pResult.node.node_name,
                nodeId: p2pResult.node.node_id,
                virtualIp: p2pResult.node.virtual_ip,
                online: p2pResult.online,
                path: p2pResult.path,
                localAddress: localAddressForNode(p2pResult.node.node_id),
                localAddressHint: t(
                  "connectionParams.localAddressAfterForward",
                ),
              }}
              footer={
                <div
                  className="toolbar"
                  style={{ flexWrap: "wrap", alignItems: "center" }}
                >
                  {p2pResult.reconstructed ? (
                    <span className="cell-sub">
                      {t("network.p2pReformedMesh")}
                    </span>
                  ) : null}
                  {p2pResult.path === "connecting" ? (
                    <span className="cell-sub">
                      {t("network.p2pConnectingHint")}
                    </span>
                  ) : null}
                  {p2pResult.detail ? (
                    <InlineError message={p2pResult.detail} />
                  ) : null}
                  {p2pResult.path === "direct" ||
                  p2pResult.path === "relayed" ? (
                    <button
                      type="button"
                      className="btn primary"
                      onClick={() =>
                        navigate(
                          "forward",
                          `forward:node:${p2pResult.node.node_id}`,
                        )
                      }
                    >
                      {t("network.goToForward")}
                      <ArrowRight size={14} />
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="btn secondary"
                    onClick={() => setP2pResult(null)}
                  >
                    {t("common.close")}
                  </button>
                </div>
              }
            />
          </div>
        </section>
      ) : null}

      <details
        className="wizard-advanced network-advanced"
        style={{ marginTop: 14 }}
      >
        <summary>
          <span>{t("network.wizard.pageAdvanced")}</span>
          <small>{t("network.wizard.pageAdvancedHint")}</small>
        </summary>
        <div className="wizard-advanced-body">
          <dl className="wizard-summary">
            <div className="wizard-summary-row">
              <dt>{t("network.runtimeState")}</dt>
              <dd>
                <StatusBadge
                  tone={runtimeTone(networkStatus?.runtime)}
                  dot
                  pulse={connected}
                >
                  {t(
                    `status.${networkStatus?.runtime ?? "disconnected"}` as Parameters<
                      typeof t
                    >[0],
                  )}
                </StatusBadge>
              </dd>
            </div>
            <div className="wizard-summary-row">
              <dt>{t("network.wizard.savedNetwork")}</dt>
              <dd>
                {networkStatus?.network_name ?? "—"} ·{" "}
                <span className="mono">
                  {networkStatus?.network_id ?? "—"}
                </span>
              </dd>
            </div>
            <div className="wizard-summary-row">
              <dt>{t("network.wizard.interfaceTitle")}</dt>
              <dd>
                {iface?.present ? (
                  <StatusBadge
                    tone={
                      iface.up && iface.routes_installed
                        ? "success"
                        : "warning"
                    }
                    dot
                  >
                    {iface.interface_name ?? "—"}
                  </StatusBadge>
                ) : (
                  <span className="muted">
                    {t("network.wizard.interfaceEmpty")}
                  </span>
                )}
              </dd>
            </div>
          </dl>

          {(networkStatus?.peers.length ?? 0) > 0 ? (
            <div className="network-advanced-section">
              <h4 className="network-advanced-title">{t("network.peers")}</h4>
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t("network.peer")}</th>
                      <th>{t("network.path")}</th>
                      <th>{t("network.directAddr")}</th>
                      <th>{t("network.metrics")}</th>
                      <th>{t("network.relayTitle")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {networkStatus?.peers.map((peer) => (
                      <tr key={peer.node_id}>
                        <td>
                          <div className="cell-main mono">
                            {shortId(peer.node_id, 10)}
                          </div>
                          <div className="cell-sub mono">
                            {peer.virtual_ip ?? "—"}
                          </div>
                        </td>
                        <td>
                          <StatusBadge tone={pathTone(peer.path)} dot>
                            {t(
                              `status.${peer.path}` as Parameters<typeof t>[0],
                            )}
                          </StatusBadge>
                        </td>
                        <td className="mono">{peer.direct_addr ?? "—"}</td>
                        <td>
                          <div className="metric-lines">
                            <span>
                              RTT{" "}
                              {peer.metrics.rtt_ms != null
                                ? `${peer.metrics.rtt_ms.toFixed(1)} ms`
                                : "—"}
                            </span>
                            <span>
                              {t("network.loss")}{" "}
                              {peer.metrics.packet_loss_pct != null
                                ? `${peer.metrics.packet_loss_pct.toFixed(1)}%`
                                : "—"}
                            </span>
                            <span>
                              ↑
                              {formatBytes(
                                peer.metrics.throughput_tx_bps ?? null,
                              )}
                              /s · ↓
                              {formatBytes(
                                peer.metrics.throughput_rx_bps ?? null,
                              )}
                              /s
                            </span>
                          </div>
                        </td>
                        <td>
                          {peer.relay ? (
                            <div className="metric-lines">
                              <span className="mono">
                                {peer.relay.server}
                              </span>
                              <span className="mono">
                                {shortId(
                                  peer.relay.relay_session_id ?? "",
                                  8,
                                )}
                              </span>
                              <span>
                                {formatBytes(
                                  peer.relay.quota_used_bytes ?? 0,
                                )}{" "}
                                /{" "}
                                {peer.relay.quota_limit_bytes != null
                                  ? formatBytes(peer.relay.quota_limit_bytes)
                                  : "—"}
                              </span>
                            </div>
                          ) : (
                            <span className="muted">—</span>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          ) : null}

          {proxyStatuses.length > 0 ? (
            <div className="network-advanced-section">
              <h4 className="network-advanced-title">
                {t("forward.proxyTitle")}
              </h4>
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t("forward.proxyEndpoint")}</th>
                      <th>{t("common.status")}</th>
                      <th>{t("forward.proxyBinding")}</th>
                      <th>{t("forward.proxyLoopback")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {proxyStatuses.map((proxy) => (
                      <tr
                        key={`${proxy.node_id}:${proxy.protocol}:${proxy.virtual_port}`}
                      >
                        <td className="mono">
                          {proxy.protocol.toUpperCase()}:
                          {proxy.virtual_port}
                        </td>
                        <td>
                          <StatusBadge
                            tone={
                              proxy.state === "listening"
                                ? "success"
                                : proxy.state === "failed"
                                  ? "danger"
                                  : proxy.state === "starting"
                                    ? "warning"
                                    : "neutral"
                            }
                            dot
                          >
                            {t(
                              `status.${proxy.state}` as Parameters<
                                typeof t
                              >[0],
                            )}
                          </StatusBadge>
                        </td>
                        <td className="mono">{proxy.bind_address}</td>
                        <td className="mono">
                          127.0.0.1:{proxy.loopback_port}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          ) : null}

          {pathEvents.length > 0 ? (
            <div className="network-advanced-section">
              <h4 className="network-advanced-title">
                {t("network.pathEvents")}
              </h4>
              <div className="compact-list">
                {pathEvents.map((event) => {
                  const payload = event.payload as Record<string, unknown>;
                  return (
                    <div className="compact-row" key={event.id}>
                      <StatusBadge
                        tone={pathTone(String(payload.current ?? ""))}
                      >
                        {String(payload.change ?? event.topic)}
                      </StatusBadge>
                      <div className="compact-row-main">
                        <div className="compact-row-title mono">
                          {shortId(String(payload.node_id ?? ""), 10)} ·{" "}
                          {String(payload.previous ?? "—")} →{" "}
                          {String(payload.current ?? "—")}
                        </div>
                        <div className="compact-row-meta">
                          {String(payload.detail ?? t("common.none"))}
                        </div>
                      </div>
                      <span className="compact-row-time">
                        {formatDateTime(
                          String(payload.occurred_at ?? event.ts),
                          locale,
                        )}
                      </span>
                    </div>
                  );
                })}
              </div>
            </div>
          ) : null}

          {!bridgeStatus.daemon_connected ? (
            <EmptyState
              compact
              icon={<Globe2 size={20} />}
              title={t("network.noStatus")}
              description={t("connection.bannerBody")}
            />
          ) : null}
          {bridgeStatus.daemon_connected &&
          !networkStatus &&
          !statusLoading ? (
            <EmptyState
              compact
              icon={<Globe2 size={20} />}
              title={t("network.noStatus")}
              description={t("network.connectFormDesc")}
              action={
                <button
                  type="button"
                  className="btn secondary"
                  onClick={() => void refresh(true)}
                >
                  {t("common.retry")}
                </button>
              }
            />
          ) : null}
        </div>
      </details>

      {contextMenu ? (
        <div
          className="node-context-menu"
          data-node-context-menu
          role="menu"
          style={{ left: contextMenu.x, top: contextMenu.y }}
        >
          <div className="node-context-menu-title">
            {contextMenu.node.node_name}
          </div>
          <button
            type="button"
            role="menuitem"
            disabled={
              !contextMenu.node.online ||
              p2pBusyNodeId !== null ||
              busy !== null ||
              !activeServer
            }
            onClick={() => {
              const node = contextMenu.node;
              setContextMenu(null);
              void handleAttemptP2p(node);
            }}
          >
            <Play size={14} />
            {p2pBusyNodeId === contextMenu.node.node_id
              ? t("network.p2pAttempting")
              : t("network.attemptP2p")}
          </button>
          <div className="cell-sub">
            {contextMenu.node.online
              ? t("network.p2pContextHint")
              : t("network.p2pOfflineDisabled")}
          </div>
        </div>
      ) : null}

      {serverDialog ? (
        <NetworkServerDialog
          server={serverDialog === "create" ? null : serverDialog}
          onClose={() => setServerDialog(null)}
          onSaved={handleServerSaved}
          onDeployFromSsh={() => {
            setServerDialog(null);
            setDeployServerOpen(true);
          }}
        />
      ) : null}

      {deployServerOpen ? (
        <DeployServerDialog
          initialHost={null}
          hosts={allHosts ?? []}
          onClose={() => setDeployServerOpen(false)}
          onDeployed={handleServerDeployed}
          onConnect={handleConnectDeployedServer}
        />
      ) : null}

      {deleteServerTarget ? (
        <ConfirmDialog
          title={t("network.deleteServerTitle")}
          message={t("network.deleteServerBody", {
            name: deleteServerTarget.name,
          })}
          confirmLabel={t("common.delete")}
          cancelLabel={t("common.cancel")}
          busy={deleteServerBusy}
          error={deleteServerError}
          onConfirm={() => void handleDeleteServer()}
          onClose={() => setDeleteServerTarget(null)}
        />
      ) : null}
    </div>
  );
}
