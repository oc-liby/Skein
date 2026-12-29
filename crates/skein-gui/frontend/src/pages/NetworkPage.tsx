import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  ArrowLeft,
  ArrowRight,
  Check,
  Download,
  FolderOpen,
  Globe2,
  KeyRound,
  Play,
  RadioTower,
  RefreshCw,
  Router,
  ServerCog,
  ShieldCheck,
  Square,
  WifiOff,
} from "lucide-react";
import { errorMessage, openInFolder } from "../api/client";
import { daemonApi } from "../api/daemon";
import type {
  DirectMode,
  NetworkConnectParams,
  NetworkGroup,
  NetworkNode,
  NetworkServerNode,
  NetworkTestResult,
  NetworkTokenCreateResult,
  NodeAgentExportResult,
  NodeDeployResult,
  NodeInstallCommandResult,
  NodeServiceMode,
  Operation,
  PeerPathState,
} from "../api/types";
import {
  CopyButton,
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
  NETWORK_WIZARD_STEPS,
  MAX_MESH_NODES,
  MAX_REMOTE_MESH_NODES,
  draftFromNetworkStatus,
  initialWizardStep,
  loadWizardDraft,
  parseMultilineList,
  sanitizeWizardDraft,
  saveWizardDraft,
  toggleSelectedNode,
  validateServerDraft,
  type NetworkWizardDraft,
  type NetworkWizardStep,
} from "../utils/networkWizard";
import { parseServiceProxies } from "../utils/serviceProxy";
import { sortServiceProxyStatuses } from "../utils/serviceProxyState";

interface AdminForm {
  admin_url: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
  tenant_id: string;
  ttl_seconds: string;
}

const EMPTY_ADMIN: AdminForm = {
  admin_url: "",
  admin_cert_file: "",
  admin_key_file: "",
  admin_ca_file: "",
  tenant_id: "default",
  ttl_seconds: "600",
};

function pathTone(path?: string | null): "success" | "info" | "warning" | "danger" | "neutral" {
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

export function NetworkPage() {
  const { t, locale } = useI18n();
  const {
    bridgeStatus,
    networkStatus,
    serviceProxies,
    hosts,
    eventFeed,
    refreshNetwork,
    waitForOperation,
    showToast,
  } = useAppStore();

  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [step, setStep] = useState<NetworkWizardStep>("server");
  const [draft, setDraft] = useState<NetworkWizardDraft>(() =>
    draftFromNetworkStatus(loadWizardDraft(), networkStatus),
  );
  const [serverError, setServerError] = useState<string | null>(null);
  const [testedServer, setTestedServer] = useState<NetworkTestResult | null>(null);
  const [adminForm, setAdminForm] = useState<AdminForm>(EMPTY_ADMIN);
  const [tokenResult, setTokenResult] = useState<NetworkTokenCreateResult | null>(null);
  const [enrollmentToken, setEnrollmentToken] = useState("");
  const [tokenError, setTokenError] = useState<string | null>(null);
  const [outputDir, setOutputDir] = useState("");
  const [agentBinaryPath, setAgentBinaryPath] = useState("");
  const [serviceProxiesText, setServiceProxiesText] = useState("");
  const [exportResult, setExportResult] = useState<NodeAgentExportResult | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);
  const [deployNotice, setDeployNotice] = useState<string | null>(null);
  const [deployHostId, setDeployHostId] = useState("");
  const [deployMode, setDeployMode] = useState<NodeServiceMode>("user_process");
  const [deployForce, setDeployForce] = useState(false);
  const [interfaceName, setInterfaceName] = useState("");
  const [listenPort, setListenPort] = useState("");
  const [enableTun, setEnableTun] = useState(true);
  const [autoConnect, setAutoConnect] = useState(false);
  const [connectDirectMode, setConnectDirectMode] = useState<DirectMode>("auto");
  const [connectError, setConnectError] = useState<string | null>(null);
  const [serverNodes, setServerNodes] = useState<NetworkServerNode[]>([]);
  const [serverGroups, setServerGroups] = useState<NetworkGroup[]>([]);
  const [directoryError, setDirectoryError] = useState<string | null>(null);
  const [selectedNodeIds, setSelectedNodeIds] = useState<string[]>([]);
  const [meshGroupName, setMeshGroupName] = useState("");
  const [installPlatform, setInstallPlatform] = useState("auto");
  const [installBinary, setInstallBinary] = useState("skein-agent");
  const [installResult, setInstallResult] = useState<NodeInstallCommandResult | null>(null);
  const [installError, setInstallError] = useState<string | null>(null);
  const initializedRef = useRef(false);

  const refresh = async (manual = false) => {
    if (!bridgeStatus.daemon_connected) return;
    if (manual) setLoading(true);
    setError(null);
    try {
      await refreshNetwork();
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      if (manual) setLoading(false);
    }
  };

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refresh();
    const timer = window.setInterval(() => {
      void refresh();
    }, 2_000);
    return () => window.clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bridgeStatus.daemon_connected]);

  useEffect(() => {
    if (initializedRef.current || !networkStatus) return;
    initializedRef.current = true;
    setDraft((current) =>
      sanitizeWizardDraft(draftFromNetworkStatus(current, networkStatus)),
    );
    if (networkStatus.direct_mode) {
      setConnectDirectMode(networkStatus.direct_mode);
    }
    if (initialWizardStep(networkStatus) === "connect") {
      setStep("connect");
    }
    if (networkStatus.mesh_group) {
      setMeshGroupName(networkStatus.mesh_group.name);
      setSelectedNodeIds(
        networkStatus.mesh_group.node_ids.filter(
          (nodeId) => nodeId !== networkStatus.local_node?.node_id,
        ),
      );
    }
  }, [networkStatus]);

  const connected = networkStatus?.runtime === "connected";
  const reconnecting = networkStatus?.runtime === "reconnecting";
  const iface = networkStatus?.virtual_interface;
  const localNode = networkStatus?.local_node;
  const stepIndex = NETWORK_WIZARD_STEPS.indexOf(step);
  const effectiveNetworkId =
    draft.network_id.trim() ||
    testedServer?.network_id ||
    networkStatus?.network_id ||
    "";
  const effectiveNodeName =
    draft.node_name.trim() || localNode?.node_name || "workstation";
  const displayedDirectMode =
    connected || reconnecting
      ? (networkStatus.direct_mode ?? connectDirectMode)
      : connectDirectMode;
  const canSshDeploy = exportResult?.platform === "linux";
  const adminCredentialsReady = Boolean(
    adminForm.admin_url.trim() &&
      adminForm.admin_cert_file.trim() &&
      adminForm.admin_key_file.trim() &&
      adminForm.admin_ca_file.trim(),
  );
  const selectedRemoteIds = useMemo(
    () => selectedNodeIds.filter((nodeId) => nodeId !== localNode?.node_id),
    [selectedNodeIds, localNode?.node_id],
  );
  const selectedMeshCount = selectedRemoteIds.length + 1;
  const meshGroup = networkStatus?.mesh_group ?? null;
  const visibleMeshNodeIds = useMemo(() => {
    const ids = new Set<string>();
    if (localNode?.node_id) ids.add(localNode.node_id);
    if (meshGroup?.node_ids.length) {
      for (const nodeId of meshGroup.node_ids) ids.add(nodeId);
    } else if (networkStatus?.peers.length) {
      for (const peer of networkStatus.peers) ids.add(peer.node_id);
    } else if (!connected && selectedRemoteIds.length) {
      for (const nodeId of selectedRemoteIds) ids.add(nodeId);
    }
    return Array.from(ids);
  }, [
    connected,
    localNode?.node_id,
    meshGroup,
    networkStatus?.peers,
    selectedRemoteIds,
  ]);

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

  const proxyStatuses = useMemo(
    () => sortServiceProxyStatuses(serviceProxies),
    [serviceProxies],
  );
  const pathEvents = useMemo(
    () =>
      [...eventFeed]
        .filter((event) => event.topic === "network.path.changed")
        .sort((left, right) => right.seq - left.seq)
        .slice(0, 20),
    [eventFeed],
  );

  const updateDraft = (patch: Partial<NetworkWizardDraft>) => {
    const nextPatch = { ...patch };
    const probeChanged =
      "coordination_url" in patch ||
      "relay_url" in patch ||
      "ca_file" in patch ||
      "failover_coordination_urls" in patch ||
      "failover_relay_urls" in patch;
    const endpointChanged =
      "coordination_url" in patch || "network_id" in patch;
    if (probeChanged || endpointChanged) {
      if (
        "coordination_url" in patch &&
        testedServer &&
        draft.network_id === testedServer.network_id
      ) {
        nextPatch.network_id = "";
      }
      setTestedServer(null);
    }
    if (endpointChanged) {
      setTokenResult(null);
      setEnrollmentToken("");
      setServerNodes([]);
      setServerGroups([]);
      setSelectedNodeIds([]);
      setDirectoryError(null);
    }
    const next = sanitizeWizardDraft({ ...draft, ...nextPatch });
    setDraft(next);
    saveWizardDraft(next);
    setServerError(null);
    setExportResult(null);
    setExportError(null);
    setDeployNotice(null);
  };

  const adminDirectoryParams = (networkIdOverride?: string) => ({
    server_url: adminForm.admin_url.trim(),
    admin_cert_file: adminForm.admin_cert_file.trim(),
    admin_key_file: adminForm.admin_key_file.trim(),
    admin_ca_file: adminForm.admin_ca_file.trim(),
    network_id: (networkIdOverride ?? effectiveNetworkId).trim(),
  });

  const handleLoadServerNodes = async (
    networkIdOverride?: string,
    silent = false,
  ): Promise<boolean> => {
    const params = adminDirectoryParams(networkIdOverride);
    if (
      !params.server_url ||
      !params.admin_cert_file ||
      !params.admin_key_file ||
      !params.admin_ca_file ||
      !params.network_id
    ) {
      setDirectoryError(t("network.wizard.adminFieldsRequired"));
      return false;
    }
    setBusy("server-nodes");
    setDirectoryError(null);
    try {
      const [nodesResult, groupsResult] = await Promise.all([
        daemonApi.networkServerNodes(params),
        daemonApi.networkGroupList(params).catch(() => null),
      ]);
      setServerNodes(nodesResult.items);
      if (groupsResult) {
        setServerGroups(groupsResult.items);
      }
      setSelectedNodeIds((current) =>
        current.filter(
          (nodeId) =>
            nodeId === localNode?.node_id ||
            nodesResult.items.some((node) => node.node_id === nodeId),
        ),
      );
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
      setDirectoryError(errorMessage(cause));
      return false;
    } finally {
      setBusy(null);
    }
  };

  const handleToggleNode = (nodeId: string) => {
    if (busy !== null) return;
    setSelectedNodeIds((current) =>
      toggleSelectedNode(current, nodeId, localNode?.node_id),
    );
    setConnectError(null);
  };

  const handleApplyGroup = (group: NetworkGroup) => {
    if (group.all_nodes) return;
    setMeshGroupName(group.name);
    setSelectedNodeIds(
      group.node_ids
        .filter((nodeId) => nodeId !== localNode?.node_id)
        .slice(0, MAX_REMOTE_MESH_NODES),
    );
    setConnectError(null);
  };

  const handleDeleteGroup = async (group: NetworkGroup) => {
    const params = adminDirectoryParams();
    if (
      !params.server_url ||
      !params.admin_cert_file ||
      !params.admin_key_file ||
      !params.admin_ca_file ||
      !params.network_id
    ) {
      setDirectoryError(t("network.wizard.adminFieldsRequired"));
      return;
    }
    setBusy(`group-delete:${group.id}`);
    setDirectoryError(null);
    try {
      await daemonApi.networkGroupDelete({
        ...params,
        group_id: group.id,
        expected_revision: group.revision,
      });
      await handleLoadServerNodes(undefined, true);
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

  const buildBaseConnectParams = (): NetworkConnectParams => {
    const listenPortValue = listenPort.trim() ? Number(listenPort) : null;
    return {
      network_id: effectiveNetworkId,
      node_name: effectiveNodeName,
      coordination_url: draft.coordination_url.trim(),
      relay_url: draft.relay_url.trim() || null,
      failover_coordination_urls: parseMultilineList(
        draft.failover_coordination_urls,
      ),
      failover_relay_urls: parseMultilineList(draft.failover_relay_urls),
      ca_file: draft.ca_file.trim() || null,
      enrollment_token: enrollmentToken.trim() || null,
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

  const handleTestAndSave = async (event: FormEvent) => {
    event.preventDefault();
    const errors = validateServerDraft(draft);
    const firstError = errors.coordinationUrl ?? errors.networkId;
    if (firstError) {
      setServerError(t(firstError as Parameters<typeof t>[0]));
      return;
    }
    setBusy("test");
    setServerError(null);
    try {
      const result = await daemonApi.networkTest({
        coordination_url: draft.coordination_url.trim(),
        relay_url: draft.relay_url.trim() || null,
        failover_coordination_urls: parseMultilineList(draft.failover_coordination_urls),
        failover_relay_urls: parseMultilineList(draft.failover_relay_urls),
        ca_file: draft.ca_file.trim() || null,
        network_id: draft.network_id.trim() || null,
      });
      setTestedServer(result);
      const next = sanitizeWizardDraft({
        ...draft,
        coordination_url: draft.coordination_url.trim(),
        relay_url: draft.relay_url.trim(),
        network_id: result.network_id,
        network_name: result.network_name,
      });
      setDraft(next);
      saveWizardDraft(next);
      setExportResult(null);
      setExportError(null);
      setDeployNotice(null);
      if (tokenResult && tokenResult.network_id !== result.network_id) {
        setTokenResult(null);
        setEnrollmentToken("");
      }
      showToast({
        tone: "success",
        title: t("network.wizard.serverSaved"),
        message: `${result.network_name} · ${result.network_id}`,
      });
      if (
        draft.mode === "admin" &&
        adminCredentialsReady &&
        result.network_id
      ) {
        await handleLoadServerNodes(result.network_id, true);
      }
      setStep("agent");
    } catch (cause) {
      setServerError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const handleGenerateToken = async () => {
    const networkId = effectiveNetworkId;
    if (
      !adminForm.admin_url.trim() ||
      !adminForm.admin_cert_file.trim() ||
      !adminForm.admin_key_file.trim() ||
      !adminForm.admin_ca_file.trim() ||
      !networkId
    ) {
      setTokenError(t("network.wizard.adminFieldsRequired"));
      return;
    }
    setBusy("token");
    setTokenError(null);
    try {
      const result = await daemonApi.networkTokenCreate({
        server_url: adminForm.admin_url.trim(),
        admin_cert_file: adminForm.admin_cert_file.trim(),
        admin_key_file: adminForm.admin_key_file.trim(),
        admin_ca_file: adminForm.admin_ca_file.trim(),
        network_id: networkId,
        tenant_id: adminForm.tenant_id.trim() || "default",
        node_name: null,
        ttl_seconds: Number(adminForm.ttl_seconds) || 600,
      });
      setTokenResult(result);
      setEnrollmentToken(result.token);
      setExportResult(null);
      showToast({ tone: "success", title: t("network.tokenGenerated") });
    } catch (cause) {
      setTokenError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const handleExportAgent = async () => {
    setBusy("export");
    setExportError(null);
    setDeployNotice(null);
    try {
      if (!effectiveNetworkId) {
        throw new Error(t("network.wizard.errorNetworkIdRequired"));
      }
      if (!enrollmentToken.trim()) {
        throw new Error(t("network.wizard.tokenRequired"));
      }
      const serviceProxies = parseServiceProxiesOrThrow(
        serviceProxiesText,
        t("network.serviceProxyInvalid"),
      );
      const result = await daemonApi.nodeAgentExport({
        network_id: effectiveNetworkId,
        node_name: effectiveNodeName,
        coordination_url: draft.coordination_url.trim(),
        relay_url: draft.relay_url.trim() || null,
        failover_coordination_urls: parseMultilineList(
          draft.failover_coordination_urls,
        ),
        failover_relay_urls: parseMultilineList(draft.failover_relay_urls),
        enrollment_token: enrollmentToken.trim(),
        ca_file: draft.ca_file.trim() || null,
        agent_binary_path: agentBinaryPath.trim() || null,
        output_dir: outputDir.trim() || null,
        direct_mode: connectDirectMode,
        enable_tun: enableTun,
        service_proxies: serviceProxies,
      });
      if (!draft.node_name.trim()) {
        const next = sanitizeWizardDraft({ ...draft, node_name: effectiveNodeName });
        setDraft(next);
        saveWizardDraft(next);
      }
      setExportResult(result);
      setDeployNotice(null);
      showToast({ tone: "success", title: t("network.wizard.exportReady") });
    } catch (cause) {
      setExportError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const handleOpenFolder = async () => {
    if (!exportResult) return;
    try {
      await openInFolder(exportResult.directory);
    } catch (cause) {
      showToast({
        tone: "error",
        title: t("common.error"),
        message: errorMessage(cause),
      });
    }
  };

  const handleDeployFromWizard = async () => {
    if (!exportResult || !deployHostId) return;
    if (exportResult.platform !== "linux") {
      showToast({
        tone: "error",
        title: t("common.error"),
        message: t("network.wizard.sshPlatformMismatch", {
          platform: exportResult.platform,
        }),
      });
      return;
    }
    setBusy("deploy");
    setDeployNotice(null);
    try {
      const serviceProxies = parseServiceProxiesOrThrow(
        serviceProxiesText,
        t("network.serviceProxyInvalid"),
      );
      const outcome = await daemonApi.nodeDeploy(
        {
          host_id: deployHostId,
          network_id: effectiveNetworkId,
          node_name: effectiveNodeName,
          coordination_url: draft.coordination_url.trim(),
          relay_url: draft.relay_url.trim() || null,
          failover_coordination_urls: parseMultilineList(
            draft.failover_coordination_urls,
          ),
          failover_relay_urls: parseMultilineList(draft.failover_relay_urls),
          ca_cert_pem: "",
          ca_file: exportResult.ca_file || draft.ca_file.trim() || null,
          enrollment_token: enrollmentToken.trim(),
          agent_binary_path: exportResult.binary_path,
          service_mode: deployMode,
          direct_mode: connectDirectMode,
          enable_tun: enableTun,
          force_install: deployForce,
          single_binary: true,
          service_proxies: serviceProxies,
          wait: false,
        },
        { idempotency_key: newIdempotencyKey("gui-node-deploy") },
      );
      let operation: Operation | null = null;
      if (outcome.operation_id) {
        operation = await waitForOperation(outcome.operation_id, 65_000);
        if (operation?.status !== "succeeded") {
          throw new Error(operation?.error?.message ?? t("network.deployFailed"));
        }
      }
      const deployResult =
        operation?.result && typeof operation.result === "object"
          ? (operation.result as Partial<NodeDeployResult>)
          : null;
      const started = deployResult?.started ?? (deployMode !== "files_only");
      if (!started) {
        const notice = t("network.wizard.deployUploadedOnlyMessage", {
          path: deployResult?.remote_binary_path ?? t("common.unknown"),
        });
        setDeployNotice(notice);
        showToast({
          tone: "success",
          title: t("network.wizard.deployUploadedOnly"),
          message: notice,
        });
        await refreshNetwork();
        return;
      }
      setExportResult(null);
      setEnrollmentToken("");
      showToast({
        tone: "success",
        title: t("network.wizard.deploySuccess"),
      });
      await refreshNetwork();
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

  const handleConnect = async () => {
    setBusy("connect");
    setConnectError(null);
    try {
      if (!effectiveNetworkId) {
        throw new Error(t("network.wizard.errorNetworkIdRequired"));
      }
      if (!draft.coordination_url.trim()) {
        throw new Error(t("network.wizard.errorServerRequired"));
      }
      const params = buildBaseConnectParams();
      const outcome = await daemonApi.networkConnect(params, {
        idempotency_key: newIdempotencyKey("gui-network-connect"),
      });
      if (outcome.operation_id) {
        const operation = await waitForOperation(outcome.operation_id, 35_000);
        if (operation?.status !== "succeeded") {
          throw new Error(
            operation?.error?.message ?? t("network.connectFailed"),
          );
        }
      }
      await refreshNetwork();
      showToast({ tone: "success", title: t("network.vpnConnectedToast") });
    } catch (cause) {
      setConnectError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const handleConnectMesh = async () => {
    setBusy("connect-mesh");
    setConnectError(null);
    try {
      if (!effectiveNetworkId) {
        throw new Error(t("network.wizard.errorNetworkIdRequired"));
      }
      if (!draft.coordination_url.trim()) {
        throw new Error(t("network.wizard.errorServerRequired"));
      }
      if (!adminCredentialsReady) {
        throw new Error(t("network.wizard.adminFieldsRequired"));
      }
      if (selectedRemoteIds.length === 0) {
        throw new Error(t("network.wizard.meshSelectRequired"));
      }
      if (selectedRemoteIds.length + 1 > MAX_MESH_NODES) {
        throw new Error(
          t("network.wizard.meshLimit", { count: MAX_MESH_NODES }),
        );
      }
      const params: NetworkConnectParams = {
        ...buildBaseConnectParams(),
        selected_node_ids: selectedRemoteIds,
        network_group: meshGroupName.trim() || null,
        server_url: adminForm.admin_url.trim(),
        admin_cert_file: adminForm.admin_cert_file.trim(),
        admin_key_file: adminForm.admin_key_file.trim(),
        admin_ca_file: adminForm.admin_ca_file.trim(),
      };
      const outcome = await daemonApi.networkConnect(params, {
        idempotency_key: newIdempotencyKey("gui-network-mesh-connect"),
      });
      if (outcome.operation_id) {
        const operation = await waitForOperation(outcome.operation_id, 35_000);
        if (operation?.status !== "succeeded") {
          throw new Error(operation?.error?.message ?? t("network.connectFailed"));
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

  const handleDisconnect = async () => {
    setBusy("disconnect");
    setConnectError(null);
    try {
      await daemonApi.networkDisconnect();
      await refreshNetwork();
      showToast({ tone: "success", title: t("network.vpnDisconnectedToast") });
    } catch (cause) {
      setConnectError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const handleModeSelect = async (mode: DirectMode) => {
    setConnectDirectMode(mode);
    if (!(connected || reconnecting)) return;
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

  const handleInstallCommand = async () => {
    setBusy("install");
    setInstallError(null);
    try {
      if (!effectiveNetworkId) {
        throw new Error(t("network.wizard.errorNetworkIdRequired"));
      }
      if (!enrollmentToken.trim()) {
        throw new Error(t("network.wizard.tokenRequired"));
      }
      const result = await daemonApi.nodeInstallCommand({
        network_id: effectiveNetworkId,
        node_name: effectiveNodeName,
        coordination_url: draft.coordination_url.trim(),
        relay_url: draft.relay_url.trim() || null,
        failover_coordination_urls: parseMultilineList(
          draft.failover_coordination_urls,
        ),
        failover_relay_urls: parseMultilineList(draft.failover_relay_urls),
        enrollment_token: enrollmentToken.trim(),
        platform: installPlatform === "auto" ? null : installPlatform,
        agent_binary_path: installBinary.trim() || "skein-agent",
        ca_file: draft.ca_file.trim() || null,
        service_proxies: parseServiceProxiesOrThrow(
          serviceProxiesText,
          t("network.serviceProxyInvalid"),
        ),
      });
      setInstallResult(result);
      showToast({ tone: "success", title: t("network.installGeneratedToast") });
    } catch (cause) {
      setInstallError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const stepLabel = (item: NetworkWizardStep) => {
    if (item === "server") return t("network.wizard.stepServer");
    if (item === "agent") return t("network.wizard.stepAgent");
    return t("network.wizard.stepConnect");
  };

  return (
    <div className="page">
      <div className="page-head">
        <div>
          <h2 className="sr-only">{t("network.title")}</h2>
          <p>{t("network.desc")}</p>
        </div>
      </div>

      {error ? (
        <InlineError message={error} onRetry={() => void refresh(true)} />
      ) : null}

      {!networkStatus ? (
        <EmptyState
          icon={<Globe2 size={24} />}
          title={t("network.noStatus")}
          description={
            bridgeStatus.daemon_connected
              ? t("network.connectFormDesc")
              : t("connection.bannerBody")
          }
          action={
            <button
              type="button"
              className="btn primary"
              onClick={() => void refresh(true)}
              disabled={loading || !bridgeStatus.daemon_connected}
            >
              <RefreshCw size={14} />
              {t("common.retry")}
            </button>
          }
        />
      ) : (
        <>
          <section className="card">
            <div className="card-body">
              <ol
                className="wizard-steps network-wizard-steps"
                aria-label={t("network.wizard.title")}
              >
                {NETWORK_WIZARD_STEPS.map((item, index) => {
                  const done = index < stepIndex;
                  const current = item === step;
                  return (
                    <li
                      key={item}
                      className={`wizard-step${current ? " active" : ""}${done ? " done" : ""}`}
                    >
                      <button
                        type="button"
                        className="wizard-step-button"
                        onClick={() => setStep(item)}
                        disabled={
                          busy !== null ||
                          (item !== "server" && !draft.coordination_url.trim())
                        }
                        aria-current={current ? "step" : undefined}
                      >
                        <span className="wizard-step-index">
                          {done ? <Check size={12} /> : index + 1}
                        </span>
                        <span>{stepLabel(item)}</span>
                      </button>
                    </li>
                  );
                })}
              </ol>

              {step === "server" ? (
                <form
                  className="network-step-panel"
                  onSubmit={(event) => void handleTestAndSave(event)}
                >
                  <div
                    className="network-mode-switch"
                    role="radiogroup"
                    aria-label={t("network.wizard.modeLabel")}
                  >
                    <button
                      type="button"
                      role="radio"
                      aria-checked={draft.mode === "admin"}
                      className={`network-mode-card${draft.mode === "admin" ? " active" : ""}`}
                      onClick={() => updateDraft({ mode: "admin" })}
                    >
                      <ShieldCheck size={18} />
                      <strong>{t("network.wizard.modeAdmin")}</strong>
                      <span>{t("network.wizard.modeAdminDesc")}</span>
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={draft.mode === "join"}
                      className={`network-mode-card${draft.mode === "join" ? " active" : ""}`}
                      onClick={() => updateDraft({ mode: "join" })}
                    >
                      <KeyRound size={18} />
                      <strong>{t("network.wizard.modeJoin")}</strong>
                      <span>{t("network.wizard.modeJoinDesc")}</span>
                    </button>
                  </div>

                  <div className="inline-info" style={{ marginTop: 10 }}>
                    <ShieldCheck size={14} />
                    <span>{t("network.wizard.serverOnlyHint")}</span>
                  </div>

                  <div className="form-grid">
                    <Field
                      label={t("network.coordinationUrl")}
                      required
                      error={
                        serverError === t("network.wizard.errorServerRequired")
                          ? serverError
                          : undefined
                      }
                      className="span-2"
                    >
                      <input
                        className="input mono"
                        value={draft.coordination_url}
                        placeholder="quic://coordination.example:7443"
                        spellCheck={false}
                        onChange={(event) =>
                          updateDraft({ coordination_url: event.target.value })
                        }
                      />
                    </Field>
                    <Field label={t("network.relayUrl")} className="span-2">
                      <input
                        className="input mono"
                        value={draft.relay_url}
                        placeholder="quic://relay.example:7444"
                        spellCheck={false}
                        onChange={(event) =>
                          updateDraft({ relay_url: event.target.value })
                        }
                      />
                    </Field>
                    {draft.mode === "join" ? (
                      <Field
                        label={t("network.enrollmentToken")}
                        hint={t("network.wizard.joinTokenHint")}
                        required
                        className="span-2"
                      >
                        <input
                          type="password"
                          className="input mono"
                          value={enrollmentToken}
                          placeholder="skein_enroll_..."
                          autoComplete="off"
                          onChange={(event) => {
                            setEnrollmentToken(event.target.value);
                            setTokenResult(null);
                            setExportResult(null);
                          }}
                        />
                      </Field>
                    ) : null}
                  </div>

                  <details className="wizard-advanced network-advanced">
                    <summary>
                      <span>{t("network.wizard.advanced")}</span>
                      <small>{t("network.wizard.advancedHint")}</small>
                    </summary>
                    <div className="wizard-advanced-body">
                      <div className="form-grid">
                        <Field
                          label={t("network.caFile")}
                          hint={t("network.wizard.caHint")}
                          className="span-2"
                        >
                          <input
                            className="input mono"
                            value={draft.ca_file}
                            placeholder="C:\ProgramData\Skein\ca.crt"
                            spellCheck={false}
                            onChange={(event) =>
                              updateDraft({ ca_file: event.target.value })
                            }
                          />
                        </Field>
                        <Field
                          label={t("network.networkId")}
                          hint={t("network.wizard.networkIdHint")}
                          error={
                            serverError === t("network.wizard.errorNetworkId")
                              ? serverError
                              : undefined
                          }
                        >
                          <input
                            className="input mono"
                            value={draft.network_id}
                            placeholder="net_..."
                            spellCheck={false}
                            onChange={(event) =>
                              updateDraft({ network_id: event.target.value })
                            }
                          />
                        </Field>
                        {draft.mode === "admin" ? (
                          <Field label={t("network.tenantId")}>
                            <input
                              className="input mono"
                              value={adminForm.tenant_id}
                              onChange={(event) =>
                                setAdminForm((current) => ({
                                  ...current,
                                  tenant_id: event.target.value,
                                }))
                              }
                            />
                          </Field>
                        ) : null}
                        <Field
                          label={t("network.wizard.failoverCoord")}
                          className="span-2"
                        >
                          <textarea
                            className="textarea mono"
                            rows={2}
                            value={draft.failover_coordination_urls}
                            placeholder="quic://coordination-b.example:7443"
                            onChange={(event) =>
                              updateDraft({
                                failover_coordination_urls: event.target.value,
                              })
                            }
                          />
                        </Field>
                        <Field
                          label={t("network.wizard.failoverRelay")}
                          className="span-2"
                        >
                          <textarea
                            className="textarea mono"
                            rows={2}
                            value={draft.failover_relay_urls}
                            placeholder="quic://relay-b.example:7444"
                            onChange={(event) =>
                              updateDraft({
                                failover_relay_urls: event.target.value,
                              })
                            }
                          />
                        </Field>
                      </div>

                      {draft.mode === "admin" ? (
                        <>
                          <div className="inline-info" style={{ marginTop: 12 }}>
                            {t("network.wizard.adminTokenHint")}
                          </div>
                          <div className="form-grid" style={{ marginTop: 10 }}>
                            <Field label={t("network.adminUrl")} required>
                              <input
                                className="input mono"
                                value={adminForm.admin_url}
                                placeholder="https://127.0.0.1:9443"
                                onChange={(event) =>
                                  setAdminForm((current) => ({
                                    ...current,
                                    admin_url: event.target.value,
                                  }))
                                }
                              />
                            </Field>
                            <Field label={t("network.ttlSeconds")}>
                              <input
                                className="input"
                                type="number"
                                min={1}
                                max={3600}
                                value={adminForm.ttl_seconds}
                                onChange={(event) =>
                                  setAdminForm((current) => ({
                                    ...current,
                                    ttl_seconds: event.target.value,
                                  }))
                                }
                              />
                            </Field>
                            <Field label={t("network.adminCertFile")} required>
                              <input
                                className="input mono"
                                value={adminForm.admin_cert_file}
                                placeholder="/path/to/admin.crt"
                                onChange={(event) =>
                                  setAdminForm((current) => ({
                                    ...current,
                                    admin_cert_file: event.target.value,
                                  }))
                                }
                              />
                            </Field>
                            <Field label={t("network.adminKeyFile")} required>
                              <input
                                className="input mono"
                                value={adminForm.admin_key_file}
                                placeholder="/path/to/admin.key"
                                onChange={(event) =>
                                  setAdminForm((current) => ({
                                    ...current,
                                    admin_key_file: event.target.value,
                                  }))
                                }
                              />
                            </Field>
                            <Field
                              label={t("network.adminCaFile")}
                              required
                              className="span-2"
                            >
                              <input
                                className="input mono"
                                value={adminForm.admin_ca_file}
                                placeholder="/path/to/admin-ca.crt"
                                onChange={(event) =>
                                  setAdminForm((current) => ({
                                    ...current,
                                    admin_ca_file: event.target.value,
                                  }))
                                }
                              />
                            </Field>
                          </div>
                          <div className="toolbar" style={{ marginTop: 10 }}>
                            <button
                              type="button"
                              className="btn secondary"
                              disabled={busy !== null}
                              onClick={() => void handleGenerateToken()}
                            >
                              <KeyRound size={14} />
                              {t("network.wizard.generateToken")}
                            </button>
                          </div>
                          {tokenError ? (
                            <div className="editor-error">
                              <InlineError message={tokenError} />
                            </div>
                          ) : null}
                        </>
                      ) : null}
                    </div>
                  </details>

                  {tokenResult ? (
                    <div className="result-panel">
                      <div className="result-panel-head">
                        <strong>{t("network.wizard.tokenReady")}</strong>
                        <CopyButton text={tokenResult.token} showLabel />
                      </div>
                      <div className="inline-info">
                        {t("network.tokenOnceWarning")}
                      </div>
                      <div className="mono code-inline">{tokenResult.token}</div>
                    </div>
                  ) : null}

                  {serverError ? (
                    <div className="editor-error">
                      <InlineError message={serverError} />
                    </div>
                  ) : null}
                  {directoryError ? (
                    <div className="editor-error">
                      <InlineError message={directoryError} />
                    </div>
                  ) : null}
                  {serverNodes.length > 0 ? (
                    <div className="inline-info" style={{ marginTop: 10 }}>
                      <ServerCog size={14} />
                      <span>
                        {t("network.wizard.serverNodesReady", {
                          count: serverNodes.length,
                        })}
                      </span>
                    </div>
                  ) : null}

                  {testedServer ? (
                    <div className="wizard-test-box">
                      <div className="wizard-test-note">
                        <ShieldCheck size={14} />
                        <span>
                          {t("network.wizard.serverSaved")} ·{" "}
                          {testedServer.latency_ms} ms
                        </span>
                      </div>
                      <dl className="wizard-summary" style={{ marginTop: 10 }}>
                        <div className="wizard-summary-row">
                          <dt>{t("network.serverCoordination")}</dt>
                          <dd className="mono">
                            {testedServer.coordination_url}
                          </dd>
                        </div>
                        <div className="wizard-summary-row">
                          <dt>{t("network.wizard.savedNetwork")}</dt>
                          <dd>
                            {testedServer.network_name} ·{" "}
                            <span className="mono">
                              {testedServer.network_id}
                            </span>
                          </dd>
                        </div>
                        <div className="wizard-summary-row">
                          <dt>{t("network.serverRole")}</dt>
                          <dd>
                            {testedServer.server_role === "signaling_and_relay"
                              ? t("network.roleSignalingRelay")
                              : t("network.roleSignalingOnly")}
                          </dd>
                        </div>
                      </dl>
                    </div>
                  ) : null}

                  <div className="toolbar network-step-actions">
                    <button
                      type="submit"
                      className="btn primary"
                      disabled={busy !== null || !bridgeStatus.daemon_connected}
                    >
                      <ShieldCheck size={14} />
                      {busy === "test"
                        ? t("network.wizard.testing")
                        : t("network.wizard.testAndSave")}
                    </button>
                    {draft.mode === "admin" ? (
                      <button
                        type="button"
                        className="btn secondary"
                        disabled={
                          busy !== null ||
                          !bridgeStatus.daemon_connected ||
                          !adminCredentialsReady ||
                          !effectiveNetworkId
                        }
                        onClick={() => void handleLoadServerNodes()}
                      >
                        <RefreshCw size={14} />
                        {busy === "server-nodes"
                          ? t("network.wizard.loadingNodes")
                          : t("network.wizard.loadServerNodes")}
                      </button>
                    ) : null}
                  </div>
                </form>
              ) : null}

              {step === "agent" ? (
                <div className="network-step-panel">
                  <dl className="wizard-summary">
                    <div className="wizard-summary-row">
                      <dt>{t("network.wizard.savedServer")}</dt>
                      <dd className="mono">
                        {draft.coordination_url || "—"}
                      </dd>
                    </div>
                    <div className="wizard-summary-row">
                      <dt>{t("network.wizard.savedNetwork")}</dt>
                      <dd>
                        {draft.network_name || t("common.unknown")} ·{" "}
                        <span className="mono">
                          {effectiveNetworkId || "—"}
                        </span>
                      </dd>
                    </div>
                  </dl>

                  <div className="form-grid" style={{ marginTop: 12 }}>
                    <Field label={t("network.nodeName")} required>
                      <input
                        className="input"
                        value={draft.node_name}
                        placeholder={localNode?.node_name ?? "workstation"}
                        onChange={(event) =>
                          updateDraft({ node_name: event.target.value })
                        }
                      />
                    </Field>
                    <Field
                      label={t("network.enrollmentToken")}
                      hint={t("network.wizard.joinTokenHint")}
                      required
                    >
                      <input
                        type="password"
                        className="input mono"
                        value={enrollmentToken}
                        placeholder="skein_enroll_..."
                        autoComplete="off"
                        onChange={(event) => {
                          setEnrollmentToken(event.target.value);
                          setTokenResult(null);
                          setExportResult(null);
                        }}
                      />
                    </Field>
                  </div>

                  <details className="wizard-advanced network-advanced">
                    <summary>
                      <span>{t("network.wizard.advancedAgent")}</span>
                      <small>{t("network.wizard.advancedAgentHint")}</small>
                    </summary>
                    <div className="wizard-advanced-body">
                      <div className="form-grid">
                        <Field
                          label={t("network.wizard.outputDir")}
                          hint={t("network.wizard.outputDirHint")}
                          className="span-2"
                        >
                          <input
                            className="input mono"
                            value={outputDir}
                            placeholder={t("network.wizard.outputDirPlaceholder")}
                            spellCheck={false}
                            onChange={(event) => {
                              setOutputDir(event.target.value);
                              setExportResult(null);
                            }}
                          />
                        </Field>
                        <Field
                          label={t("network.wizard.agentBinaryOverride")}
                          hint={t("network.wizard.agentBinaryOverrideHint")}
                          className="span-2"
                        >
                          <input
                            className="input mono"
                            value={agentBinaryPath}
                            placeholder="skein-agent"
                            spellCheck={false}
                            onChange={(event) => {
                              setAgentBinaryPath(event.target.value);
                              setExportResult(null);
                            }}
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
                            placeholder={"tcp:8080=8080\nudp:5353=127.0.0.1:5353"}
                            onChange={(event) => {
                              setServiceProxiesText(event.target.value);
                              setExportResult(null);
                            }}
                          />
                        </Field>
                      </div>
                    </div>
                  </details>

                  <div className="inline-info" style={{ marginTop: 12 }}>
                    {t("network.wizard.singleBinaryNote")}
                  </div>

                  {exportError ? (
                    <div className="editor-error">
                      <InlineError message={exportError} />
                    </div>
                  ) : null}

                  {exportResult ? (
                    <div className="result-panel network-export-result">
                      <div className="result-panel-head">
                        <strong>{t("network.wizard.exportReady")}</strong>
                        <StatusBadge tone="success">
                          {exportResult.platform}
                        </StatusBadge>
                      </div>
                      <dl className="wizard-summary">
                        <div className="wizard-summary-row">
                          <dt>{t("network.wizard.singleFile")}</dt>
                          <dd className="mono">{exportResult.binary_path}</dd>
                        </div>
                        <div className="wizard-summary-row">
                          <dt>{t("network.wizard.fileSize")}</dt>
                          <dd>
                            {formatBytes(exportResult.binary_bytes)} ·{" "}
                            <span className="mono">
                              {shortId(exportResult.binary_sha256, 16)}
                            </span>
                          </dd>
                        </div>
                        <div className="wizard-summary-row">
                          <dt>{t("network.wizard.backgroundLog")}</dt>
                          <dd className="mono">{exportResult.log_file_hint}</dd>
                        </div>
                        <div className="wizard-summary-row">
                          <dt>{t("network.wizard.stopHint")}</dt>
                          <dd className="mono">
                            {exportResult.stop_command_hint}
                          </dd>
                        </div>
                      </dl>
                      <div className="inline-info">
                        {t("network.wizard.tokenCommandWarning")}
                      </div>
                      <ResultBlock
                        label={t("network.wizard.startCommand")}
                        text={exportResult.start_command}
                      />
                      <div className="toolbar">
                        <button
                          type="button"
                          className="btn secondary"
                          onClick={() => void handleOpenFolder()}
                        >
                          <FolderOpen size={14} />
                          {t("network.wizard.openFolder")}
                        </button>
                        <CopyButton
                          text={exportResult.start_command}
                          compact={false}
                          showLabel
                          label={t("network.wizard.copyCommand")}
                        />
                      </div>

                      <div className="network-deploy-inline">
                        <h4>{t("network.wizard.sshOneClick")}</h4>
                        {!canSshDeploy ? (
                          <div className="inline-warning">
                            {t("network.wizard.sshPlatformMismatch", {
                              platform: exportResult.platform,
                            })}
                          </div>
                        ) : null}
                        {hosts.length === 0 ? (
                          <div className="inline-info">
                            {t("network.noHostsHint")}
                          </div>
                        ) : (
                          <div className="form-grid">
                            <Field label={t("network.sshHost")} required>
                              <select
                                className="select"
                                aria-label={t("network.sshHost")}
                                value={deployHostId}
                                onChange={(event) => {
                                  setDeployHostId(event.target.value);
                                  setDeployNotice(null);
                                }}
                              >
                                <option value="">
                                  {t("common.selectPlaceholder")}
                                </option>
                                {hosts.map((host) => (
                                  <option key={host.id} value={host.id}>
                                    {host.name} ({host.username}@{host.hostname})
                                  </option>
                                ))}
                              </select>
                            </Field>
                            <Field label={t("network.serviceMode")}>
                              <select
                                className="select"
                                aria-label={t("network.serviceMode")}
                                value={deployMode}
                                onChange={(event) => {
                                  setDeployMode(
                                    event.target.value as NodeServiceMode,
                                  );
                                  setDeployNotice(null);
                                }}
                              >
                                <option value="user_process">
                                  {t("network.wizard.deployModeBackground")}
                                </option>
                                <option value="systemd_system">
                                  {t("network.wizard.deployModeSystem")}
                                </option>
                                <option value="files_only">
                                  {t("network.wizard.deployModeFilesOnly")}
                                </option>
                              </select>
                            </Field>
                            <div className="span-2 checkbox-row">
                              <label className="checkbox-row">
                                <input
                                  type="checkbox"
                                  checked={deployForce}
                                  onChange={(event) =>
                                    setDeployForce(event.target.checked)
                                  }
                                />
                                <span>{t("network.forceInstall")}</span>
                              </label>
                            </div>
                          </div>
                        )}
                        <div className="toolbar" style={{ marginTop: 10 }}>
                          <button
                            type="button"
                            className="btn primary"
                            disabled={
                              busy !== null ||
                              !deployHostId ||
                              !bridgeStatus.daemon_connected ||
                              !canSshDeploy
                            }
                            onClick={() => void handleDeployFromWizard()}
                          >
                            <ServerCog size={14} />
                            {busy === "deploy"
                              ? t("network.wizard.deploying")
                              : t("network.wizard.sshDeploy")}
                          </button>
                        </div>
                        {deployMode === "files_only" ? (
                          <div className="inline-info">
                            {t("network.wizard.filesOnlyHint")}
                          </div>
                        ) : null}
                        {deployNotice ? (
                          <div className="inline-info">{deployNotice}</div>
                        ) : null}
                        <div className="cell-sub">
                          {t("network.wizard.sshDeployNote")}
                        </div>
                      </div>
                    </div>
                  ) : null}

                  <div className="toolbar network-step-actions">
                    <button
                      type="button"
                      className="btn secondary"
                      disabled={busy !== null}
                      onClick={() => setStep("server")}
                    >
                      <ArrowLeft size={14} />
                      {t("network.wizard.back")}
                    </button>
                    <button
                      type="button"
                      className="btn primary"
                      disabled={
                        busy !== null ||
                        !bridgeStatus.daemon_connected ||
                        !enrollmentToken.trim()
                      }
                      onClick={() => void handleExportAgent()}
                    >
                      <Download size={14} />
                      {busy === "export"
                        ? t("network.wizard.generatingAgent")
                        : t("network.wizard.generateAgent")}
                    </button>
                    <button
                      type="button"
                      className="btn secondary"
                      disabled={busy !== null}
                      onClick={() => setStep("connect")}
                    >
                      {t("network.wizard.nextConnect")}
                      <ArrowRight size={14} />
                    </button>
                  </div>
                </div>
              ) : null}

              {step === "connect" ? (
                <div className="network-step-panel">
                  <dl className="wizard-summary">
                    <div className="wizard-summary-row">
                      <dt>{t("network.runtimeState")}</dt>
                      <dd>
                        <StatusBadge
                          tone={runtimeTone(networkStatus.runtime)}
                          dot
                          pulse={connected}
                        >
                          {t(`status.${networkStatus.runtime}`)}
                        </StatusBadge>
                      </dd>
                    </div>
                    <div className="wizard-summary-row">
                      <dt>{t("network.serverCoordination")}</dt>
                      <dd className="mono">
                        {networkStatus.server?.coordination_url ??
                          draft.coordination_url ??
                          "—"}
                      </dd>
                    </div>
                    <div className="wizard-summary-row">
                      <dt>{t("network.wizard.savedNetwork")}</dt>
                      <dd>
                        {draft.network_name ||
                          networkStatus.network_name ||
                          t("common.unknown")}{" "}
                        ·{" "}
                        <span className="mono">
                          {draft.network_id || networkStatus.network_id || "—"}
                        </span>
                      </dd>
                    </div>
                    <div className="wizard-summary-row">
                      <dt>{t("network.localVip")}</dt>
                      <dd className="mono">
                        {iface?.local_virtual_ip ??
                          localNode?.virtual_ip ??
                          "—"}
                      </dd>
                    </div>
                  </dl>

                  <section
                    className="card"
                    style={{ marginTop: 14, boxShadow: "none" }}
                  >
                    <div className="card-header">
                      <div>
                        <h3>{t("network.wizard.meshTitle")}</h3>
                        <p>{t("network.wizard.meshDesc")}</p>
                      </div>
                      <StatusBadge
                        tone={
                          meshGroup
                            ? "success"
                            : selectedRemoteIds.length > 0
                              ? "info"
                              : "neutral"
                        }
                      >
                        {meshGroup
                          ? meshGroup.name
                          : `${selectedMeshCount}/${MAX_MESH_NODES}`}
                      </StatusBadge>
                    </div>
                    <div className="card-body">
                      <div className="inline-info">
                        <ShieldCheck size={14} />
                        <span>{t("network.wizard.serverOnlyHint")}</span>
                      </div>
                      {!connected && draft.mode === "admin" ? (
                        <div
                          className="toolbar"
                          style={{ marginTop: 10, flexWrap: "wrap" }}
                        >
                          <button
                            type="button"
                            className="btn secondary"
                            disabled={
                              busy !== null ||
                              !bridgeStatus.daemon_connected ||
                              !adminCredentialsReady ||
                              !effectiveNetworkId
                            }
                            onClick={() => void handleLoadServerNodes()}
                          >
                            <RefreshCw size={14} />
                            {busy === "server-nodes"
                              ? t("network.wizard.loadingNodes")
                              : t("network.wizard.loadServerNodes")}
                          </button>
                          <span className="cell-sub">
                            {t("network.wizard.meshDirectoryHint", {
                              count: serverNodes.length,
                              max: MAX_MESH_NODES,
                            })}
                          </span>
                        </div>
                      ) : draft.mode !== "admin" ? (
                        <p className="cell-sub" style={{ marginTop: 8 }}>
                          {t("network.wizard.meshAdminOnly")}
                        </p>
                      ) : null}
                      {directoryError ? (
                        <div className="editor-error" style={{ marginTop: 8 }}>
                          <InlineError message={directoryError} />
                        </div>
                      ) : null}
                      {!connected && draft.mode === "admin" ? (
                        <div className="table-wrap" style={{ marginTop: 10 }}>
                          <table className="data-table">
                            <thead>
                              <tr>
                                <th>{t("network.wizard.colNode")}</th>
                                <th>{t("network.wizard.colStatus")}</th>
                                <th>{t("network.wizard.colVip")}</th>
                                <th>{t("network.wizard.colPath")}</th>
                              </tr>
                            </thead>
                            <tbody>
                              <tr>
                                <td>
                                  <label className="checkbox-row">
                                    <input
                                      type="checkbox"
                                      checked
                                      disabled
                                      aria-label={t(
                                        "network.wizard.localAutoLabel",
                                      )}
                                    />
                                    <span>
                                      {localNode?.node_name ??
                                        effectiveNodeName}
                                    </span>
                                  </label>
                                  <div className="cell-sub">
                                    {t("network.wizard.localAutoIncluded")}
                                  </div>
                                </td>
                                <td>
                                  <StatusBadge
                                    tone={
                                      localNode?.online
                                        ? "success"
                                        : "neutral"
                                    }
                                    dot
                                  >
                                    {localNode?.online
                                      ? t("network.nodeOnline")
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
                              {serverNodes
                                .filter(
                                  (node) =>
                                    node.node_id !== localNode?.node_id,
                                )
                                .map((node) => {
                                  const checked = selectedNodeIds.includes(
                                    node.node_id,
                                  );
                                  const limitReached =
                                    selectedRemoteIds.length >=
                                    MAX_REMOTE_MESH_NODES;
                                  const peer = networkStatus.peers.find(
                                    (candidate) =>
                                      candidate.node_id === node.node_id,
                                  );
                                  return (
                                    <tr key={node.node_id}>
                                      <td>
                                        <label className="checkbox-row">
                                          <input
                                            type="checkbox"
                                            checked={checked}
                                            disabled={
                                              busy !== null ||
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
                                          tone={
                                            node.online
                                              ? "success"
                                              : "neutral"
                                          }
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
                                        {peer ? (
                                          <StatusBadge
                                            tone={pathTone(peer.path)}
                                            dot
                                          >
                                            {t(`status.${peer.path}`)}
                                          </StatusBadge>
                                        ) : checked ? (
                                          <StatusBadge tone="warning">
                                            {t(
                                              "network.wizard.selectedPending",
                                            )}
                                          </StatusBadge>
                                        ) : (
                                          <span className="cell-sub">—</span>
                                        )}
                                      </td>
                                    </tr>
                                  );
                                })}
                            </tbody>
                          </table>
                        </div>
                      ) : null}
                      {!connected &&
                      draft.mode === "admin" &&
                      serverNodes.length === 0 ? (
                        <p className="cell-sub" style={{ marginTop: 8 }}>
                          {t("network.wizard.meshDirectoryEmpty")}
                        </p>
                      ) : null}
                      <div className="form-grid" style={{ marginTop: 10 }}>
                        <Field
                          label={t("network.wizard.meshGroupName")}
                          hint={t("network.wizard.meshGroupNameHint")}
                        >
                          <input
                            className="input mono"
                            value={meshGroupName}
                            placeholder="office-mesh"
                            disabled={connected || reconnecting}
                            onChange={(event) => {
                              setMeshGroupName(event.target.value);
                              setConnectError(null);
                            }}
                          />
                        </Field>
                        <div>
                          <div className="field-label">
                            {t("network.wizard.meshSelection")}
                          </div>
                          <div className="cell-sub" style={{ marginTop: 6 }}>
                            {t("network.wizard.meshSelectionCount", {
                              count: selectedMeshCount,
                              max: MAX_MESH_NODES,
                            })}
                          </div>
                        </div>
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
                                    disabled={busy !== null || connected}
                                    onClick={() => handleApplyGroup(group)}
                                  >
                                    {t("network.wizard.applyGroup")}
                                  </button>
                                ) : null}
                                <button
                                  type="button"
                                  className="btn danger"
                                  disabled={
                                    busy !== null || connected || reconnecting
                                  }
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
                        {connected || reconnecting ? (
                          <button
                            type="button"
                            className="btn danger"
                            disabled={busy !== null}
                            onClick={() => void handleDisconnect()}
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
                              !adminCredentialsReady ||
                              !effectiveNetworkId
                            }
                            onClick={() => void handleConnectMesh()}
                          >
                            <ShieldCheck size={14} />
                            {busy === "connect-mesh"
                              ? t("network.wizard.connecting")
                              : t("network.wizard.confirmMesh")}
                          </button>
                        )}
                      </div>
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
                                {networkStatus.summary.direct_peers}
                              </StatusBadge>
                              <StatusBadge tone="info">
                                {t("network.summaryRelay")}:{" "}
                                {networkStatus.summary.relayed_peers}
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
                                  const peer = networkStatus.peers.find(
                                    (candidate) =>
                                      candidate.node_id === nodeId,
                                  );
                                  const selected = selectedRemoteIds.includes(
                                    nodeId,
                                  );
                                  const pathLabel = info.local
                                    ? t("network.wizard.localNode")
                                    : peer
                                      ? t(`status.${peer.path}`)
                                      : selected && !connected
                                        ? t("network.wizard.selectedPending")
                                        : info.online
                                          ? t("network.wizard.joinedPending")
                                          : t("network.wizard.offlineNode");
                                  const tone = info.local
                                    ? "info"
                                    : peer
                                      ? pathTone(peer.path)
                                      : selected && !connected
                                        ? "warning"
                                        : "neutral";
                                  return (
                                    <tr key={nodeId}>
                                      <td>
                                        <div className="cell-main">
                                          {info.name}
                                        </div>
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
                    </div>
                  </section>

                  <div className="network-status-banner">
                    {connected || reconnecting ? (
                      <button
                        type="button"
                        className="btn danger"
                        disabled={busy !== null}
                        onClick={() => void handleDisconnect()}
                      >
                        <Square size={14} />
                        {t("network.wizard.disconnect")}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="btn primary"
                        disabled={
                          busy !== null || !bridgeStatus.daemon_connected
                        }
                        onClick={() => void handleConnect()}
                      >
                        <Play size={14} />
                        {busy === "connect"
                          ? t("network.wizard.connecting")
                          : t("network.wizard.connectNow")}
                      </button>
                    )}
                    <div className="wizard-test-note">
                      <ShieldCheck size={14} />
                      <span>{t("network.wizard.connectDesc")}</span>
                    </div>
                  </div>

                  {connectError ? (
                    <div className="editor-error">
                      <InlineError message={connectError} />
                    </div>
                  ) : null}

                  <details className="wizard-advanced network-advanced">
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
                            placeholder={"tcp:8080=8080\nudp:5353=127.0.0.1:5353"}
                            onChange={(event) => {
                              setServiceProxiesText(event.target.value);
                              setExportResult(null);
                            }}
                          />
                        </Field>
                        <div className="span-2 checkbox-row">
                          <label className="checkbox-row">
                            <input
                              type="checkbox"
                              checked={enableTun}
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
                                displayedDirectMode === "auto"
                                  ? " active"
                                  : ""
                              }`}
                              disabled={busy !== null}
                              onClick={() => void handleModeSelect("auto")}
                            >
                              {t("network.modeAuto")}
                            </button>
                            <button
                              type="button"
                              className={`segment${
                                displayedDirectMode === "relay_only"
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

                  <section
                    className="card"
                    style={{ marginTop: 14, boxShadow: "none" }}
                  >
                    <div className="card-header">
                      <div>
                        <h3>{t("network.wizard.interfaceTitle")}</h3>
                        <p>{t("network.wizard.interfaceDesc")}</p>
                      </div>
                      <StatusBadge
                        tone={
                          iface?.present &&
                          iface.up &&
                          iface.routes_installed
                            ? "success"
                            : "warning"
                        }
                        dot
                      >
                        {iface?.present &&
                        iface.up &&
                        iface.routes_installed
                          ? t("status.ok")
                          : t("status.degraded")}
                      </StatusBadge>
                    </div>
                    {iface?.present ? (
                      <div className="card-body">
                        <dl className="kv-grid">
                          <div className="kv-item">
                            <dt>{t("network.interfaceName")}</dt>
                            <dd className="mono">
                              {iface.interface_name ?? "—"}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("network.interfaceUp")}</dt>
                            <dd>
                              {iface.up ? t("common.yes") : t("common.no")}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("network.routesInstalled")}</dt>
                            <dd>
                              {iface.routes_installed
                                ? t("network.routesVirtualOnly")
                                : t("common.no")}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("network.virtualCidr")}</dt>
                            <dd className="mono">
                              {iface.virtual_cidr ??
                                networkStatus.virtual_cidr ??
                                "—"}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("network.localVip")}</dt>
                            <dd className="mono">
                              {iface.local_virtual_ip ??
                                localNode?.virtual_ip ??
                                "—"}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("network.mtu")}</dt>
                            <dd>{iface.mtu ?? networkStatus.mtu ?? "—"}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("network.metric")}</dt>
                            <dd>
                              {iface.metric ??
                                networkStatus.interface_metric ??
                                "—"}
                            </dd>
                          </div>
                        </dl>
                      </div>
                    ) : (
                      <EmptyState
                        compact
                        icon={<WifiOff size={20} />}
                        title={t("network.wizard.interfaceEmpty")}
                      />
                    )}
                  </section>

                  <section
                    className="card"
                    style={{ marginTop: 14, boxShadow: "none" }}
                  >
                    <div className="card-header">
                      <div>
                        <h3>{t("network.wizard.nodesTitle")}</h3>
                        <p>{t("network.wizard.nodesDesc")}</p>
                      </div>
                      <StatusBadge tone="info">
                        {networkStatus.nodes.length}
                      </StatusBadge>
                    </div>
                    {networkStatus.nodes.length === 0 ? (
                      <EmptyState
                        compact
                        icon={<Router size={20} />}
                        title={t("network.wizard.emptyNodes")}
                        description={t("network.wizard.emptyNodesDesc")}
                        action={
                          <button
                            type="button"
                            className="btn secondary"
                            onClick={() => setStep("agent")}
                          >
                            {t("network.wizard.emptyNodesAction")}
                          </button>
                        }
                      />
                    ) : (
                      <>
                        <div className="table-wrap">
                          <table className="data-table">
                            <thead>
                              <tr>
                                <th>{t("network.wizard.colNode")}</th>
                                <th>{t("network.wizard.colStatus")}</th>
                                <th>{t("network.wizard.colVip")}</th>
                                <th>{t("network.wizard.colPath")}</th>
                              </tr>
                            </thead>
                            <tbody>
                              {networkStatus.nodes.map((node: NetworkNode) => {
                                const peer = networkStatus.peers.find(
                                  (candidate) =>
                                    candidate.node_id === node.node_id,
                                );
                                const isLocal =
                                  localNode?.node_id === node.node_id;
                                const pathToneValue = isLocal
                                  ? "info"
                                  : !node.online
                                    ? "neutral"
                                    : peer
                                      ? pathTone(peer.path)
                                      : "warning";
                                const pathLabel = isLocal
                                  ? t("network.wizard.localNode")
                                  : !node.online
                                    ? t("network.wizard.offlineNode")
                                    : peer
                                      ? t(`status.${peer.path}`)
                                      : t("status.connecting");
                                return (
                                  <tr key={node.node_id}>
                                    <td>
                                      <div className="cell-main">
                                        {node.node_name}
                                      </div>
                                      <div className="cell-sub mono">
                                        {shortId(node.node_id, 10)}
                                      </div>
                                    </td>
                                    <td>
                                      <StatusBadge
                                        tone={
                                          node.online ? "success" : "neutral"
                                        }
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
                                      <StatusBadge
                                        tone={pathToneValue}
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
                        {connected &&
                        networkStatus.nodes.length === 1 &&
                        localNode ? (
                          <div
                            className="inline-info"
                            style={{ margin: 14 }}
                          >
                            {t("network.wizard.onlyLocalGuide")}
                          </div>
                        ) : null}
                      </>
                    )}
                  </section>

                  <div className="toolbar network-step-actions">
                    <button
                      type="button"
                      className="btn secondary"
                      disabled={busy !== null}
                      onClick={() => setStep("agent")}
                    >
                      <ArrowLeft size={14} />
                      {t("network.wizard.back")}
                    </button>
                  </div>
                </div>
              ) : null}
            </div>
          </section>

          <details className="wizard-advanced network-advanced">
            <summary>
              <span>{t("network.wizard.pageAdvanced")}</span>
              <small>{t("network.wizard.pageAdvancedHint")}</small>
            </summary>
            <div className="wizard-advanced-body">
              <h4 className="network-advanced-title">
                {t("network.wizard.installCommandTitle")}
              </h4>
              <p className="cell-sub">
                {t("network.wizard.installCommandDesc")}
              </p>
              <div className="form-grid" style={{ marginTop: 10 }}>
                <Field label={t("network.platform")}>
                  <select
                    className="select"
                    value={installPlatform}
                    onChange={(event) =>
                      setInstallPlatform(event.target.value)
                    }
                  >
                    <option value="auto">{t("network.platformAuto")}</option>
                    <option value="linux">linux</option>
                    <option value="macos">macos</option>
                    <option value="windows">windows</option>
                  </select>
                </Field>
                <Field label={t("network.agentBinary")}>
                  <input
                    className="input mono"
                    value={installBinary}
                    onChange={(event) => setInstallBinary(event.target.value)}
                  />
                </Field>
              </div>
              <div className="toolbar" style={{ marginTop: 10 }}>
                <button
                  type="button"
                  className="btn secondary"
                  disabled={busy !== null || !bridgeStatus.daemon_connected}
                  onClick={() => void handleInstallCommand()}
                >
                  <ServerCog size={14} />
                  {busy === "install"
                    ? t("network.wizard.generatingInstall")
                    : t("network.generateInstall")}
                </button>
              </div>
              {installError ? (
                <div className="editor-error">
                  <InlineError message={installError} />
                </div>
              ) : null}
              {installResult ? (
                <div className="result-panel">
                  <div className="result-panel-head">
                    <strong>{t("network.installGenerated")}</strong>
                    <StatusBadge tone="teal">
                      {installResult.platform}
                    </StatusBadge>
                  </div>
                  <ResultBlock
                    label={t("network.installCommand")}
                    text={installResult.install_command}
                  />
                  <ResultBlock
                    label={t("network.serviceUnit")}
                    text={installResult.service_unit}
                  />
                  <ResultBlock
                    label={t("network.uninstallCommand")}
                    text={installResult.uninstall_command}
                  />
                </div>
              ) : null}

              {networkStatus.peers.length > 0 ? (
                <div className="network-advanced-section">
                  <h4 className="network-advanced-title">
                    {t("network.peers")}
                  </h4>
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
                        {networkStatus.peers.map(
                          (peer: PeerPathState) => (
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
                                  {t(`status.${peer.path}`)}
                                </StatusBadge>
                              </td>
                              <td className="mono">
                                {peer.direct_addr ?? "—"}
                              </td>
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
                                      peer.metrics.throughput_tx_bps ??
                                        null,
                                    )}
                                    /s · ↓
                                    {formatBytes(
                                      peer.metrics.throughput_rx_bps ??
                                        null,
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
                                        ? formatBytes(
                                            peer.relay.quota_limit_bytes,
                                          )
                                        : "—"}
                                    </span>
                                  </div>
                                ) : (
                                  <span className="muted">—</span>
                                )}
                              </td>
                            </tr>
                          ),
                        )}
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
                          <th>{t("forward.proxyLastError")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {proxyStatuses.map((proxy) => (
                          <tr
                            key={`${proxy.node_id}:${proxy.protocol}:${proxy.virtual_port}`}
                          >
                            <td>
                              <div className="cell-main mono">
                                {proxy.protocol.toUpperCase()}:
                                {proxy.virtual_port}
                              </div>
                              <div className="cell-sub">
                                {localNode?.node_id === proxy.node_id
                                  ? localNode.node_name
                                  : shortId(proxy.node_id, 10)}
                              </div>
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
                            <td>
                              {proxy.last_error ? (
                                <span
                                  className="mono"
                                  style={{
                                    color: "var(--danger)",
                                    fontSize: 12,
                                    overflowWrap: "anywhere",
                                  }}
                                >
                                  [{proxy.last_error.code}]{" "}
                                  {proxy.last_error.message}
                                </span>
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
                              {String(
                                payload.detail ?? t("common.none"),
                              )}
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

              {networkStatus.peers.length === 0 &&
              proxyStatuses.length === 0 &&
              pathEvents.length === 0 ? (
                <div className="inline-info" style={{ marginTop: 12 }}>
                  <RadioTower size={14} /> {t("network.noPeers")}
                </div>
              ) : null}
            </div>
          </details>
        </>
      )}
    </div>
  );
}

function ResultBlock({ label, text }: { label: string; text: string }) {
  return (
    <div className="result-block">
      <div className="result-panel-head">
        <span className="field-label">{label}</span>
        <CopyButton text={text} />
      </div>
      <pre className="code-block">
        <code>{text}</code>
      </pre>
    </div>
  );
}
