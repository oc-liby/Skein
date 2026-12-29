import { useEffect, useMemo, useState } from "react";
import { RefreshCw, Rocket, ServerCog } from "lucide-react";
import { errorMessage } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type {
  Host,
  NetworkServer,
  NetworkServerNode,
  NodeDeployResult,
  NodeServiceMode,
  Operation,
  PathKind,
} from "../../api/types";
import {
  Field,
  InlineError,
  Modal,
  StatusBadge,
} from "../../components/ui";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { newIdempotencyKey } from "../../utils/ids";
import {
  hasNetworkServerAdminCredentials,
  networkServerAdminParams,
  verifyNetworkServerConnection,
} from "../../utils/networkServerConnection";
import {
  loadActiveServerId,
  loadConnectedServerRecords,
} from "../../utils/networkServers";
import { ConnectionParamsPanel } from "../network/ConnectionParamsPanel";

interface DeployResultView {
  hostName: string;
  nodeName: string;
  server: NetworkServer;
  nodeId: string | null;
  virtualIp: string | null;
  online: boolean | null;
  path: PathKind | null;
  remoteBinaryPath: string | null;
  started: boolean;
  serviceMode: NodeServiceMode;
  platform: string;
  logFileHint: string;
  stopCommandHint: string;
  exportedBinaryPath: string;
  directoryPending: boolean;
  directoryError: string | null;
}

function defaultNodeName(host: Host): string {
  const raw = (host.name || host.hostname.split(".")[0] || "node").trim();
  return raw.slice(0, 64);
}

export function DeployAgentDialog({
  initialHost,
  hosts,
  onClose,
}: {
  initialHost: Host | null;
  hosts: Host[];
  onClose: () => void;
}) {
  const { t } = useI18n();
  const {
    bridgeStatus,
    forwards,
    waitForOperation,
    refreshNetwork,
    showToast,
    navigate,
  } = useAppStore();

  const [servers, setServers] = useState<NetworkServer[]>([]);
  const [serversLoading, setServersLoading] = useState(false);
  const [serversError, setServersError] = useState<string | null>(null);
  const [selectedServerId, setSelectedServerId] = useState("");
  const [selectedHostId, setSelectedHostId] = useState(initialHost?.id ?? "");
  const [nodeName, setNodeName] = useState(() =>
    initialHost ? defaultNodeName(initialHost) : "",
  );
  const [caFile, setCaFile] = useState("");
  const [agentBinaryPath, setAgentBinaryPath] = useState("");
  const [serviceMode, setServiceMode] =
    useState<NodeServiceMode>("user_process");
  const [forceInstall, setForceInstall] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<DeployResultView | null>(null);
  const [refreshingDirectory, setRefreshingDirectory] = useState(false);
  const [connectionStatus, setConnectionStatus] = useState<
    "idle" | "checking" | "connected" | "failed"
  >("idle");
  const [connectionError, setConnectionError] = useState<string | null>(null);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    let cancelled = false;
    setServersLoading(true);
    setServersError(null);
    void daemonApi
      .networkServerList()
      .then((listing) => {
        if (cancelled) return;
        const connected = new Set(
          loadConnectedServerRecords().map((record) => record.id),
        );
        const available = listing.items.filter((server) =>
          connected.has(server.id),
        );
        setServers(available);
        if (available.length > 0) {
          const preferredId = loadActiveServerId();
          const chosen =
            available.find((server) => server.id === preferredId) ??
            available[0];
          setConnectionStatus("checking");
          setSelectedServerId(chosen.id);
          setCaFile(chosen.ca_file ?? "");
        }
      })
      .catch((cause) => {
        if (!cancelled) setServersError(errorMessage(cause));
      })
      .finally(() => {
        if (!cancelled) setServersLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [bridgeStatus.daemon_connected]);

  const selectedHost = useMemo(
    () =>
      hosts.find((host) => host.id === selectedHostId) ??
      (initialHost?.id === selectedHostId ? initialHost : null),
    [hosts, selectedHostId, initialHost],
  );
  const selectedServer =
    servers.find((server) => server.id === selectedServerId) ?? null;

  useEffect(() => {
    if (!selectedServer) {
      setConnectionStatus("idle");
      setConnectionError(null);
      return;
    }
    if (!bridgeStatus.daemon_connected) {
      setConnectionStatus("failed");
      setConnectionError(t("deploy.daemonUnavailable"));
      return;
    }
    let cancelled = false;
    setConnectionStatus("checking");
    setConnectionError(null);
    void verifyNetworkServerConnection(selectedServer, {
      missingAdmin: t("deploy.serverMissingAdmin"),
      testFailed: t("deploy.connectionTestFailed"),
    })
      .then(() => {
        if (!cancelled) setConnectionStatus("connected");
      })
      .catch((cause) => {
        if (!cancelled) {
          setConnectionError(errorMessage(cause));
          setConnectionStatus("failed");
        }
      });
    return () => {
      cancelled = true;
    };
  }, [bridgeStatus.daemon_connected, selectedServer, t]);

  const localAddressForNode = (nodeId: string | null) => {
    if (!nodeId) return null;
    const forward = (forwards ?? []).find(
      (item) => item.node_id === nodeId && item.status === "active",
    );
    return forward ? `${forward.bind_address}:${forward.local_port}` : null;
  };

  const handleSelectServer = (id: string) => {
    setConnectionStatus("checking");
    setConnectionError(null);
    setSelectedServerId(id);
    const server = servers.find((item) => item.id === id);
    setCaFile(server?.ca_file ?? "");
    setError(null);
  };

  const handleSelectHost = (id: string) => {
    setSelectedHostId(id);
    const host = hosts.find((item) => item.id === id);
    if (!nodeName.trim() && host) {
      setNodeName(defaultNodeName(host));
    }
    setError(null);
  };

  const findDirectoryNode = async (
    server: NetworkServer,
    targetName: string,
  ): Promise<{ node?: NetworkServerNode; error?: string }> => {
    const params = networkServerAdminParams(server);
    for (let attempt = 0; attempt < 4; attempt += 1) {
      try {
        const listing = await daemonApi.networkServerNodes(params);
        const found = listing.items.find(
          (item) => item.node_name === targetName,
        );
        if (found) return { node: found };
      } catch (cause) {
        if (attempt === 3) return { error: errorMessage(cause) };
      }
      if (attempt < 3) {
        await new Promise((resolve) => setTimeout(resolve, 1_000));
      }
    }
    return {};
  };

  const handleDeploy = async () => {
    setError(null);
    setResult(null);
    if (!selectedHost) {
      setError(t("deploy.noHost"));
      return;
    }
    if (!selectedServer) {
      setError(t("deploy.noServersTitle"));
      return;
    }
    if (connectionStatus !== "connected") {
      setError(t("deploy.connectionFailedHint"));
      return;
    }
    const targetNodeName = nodeName.trim();
    if (!targetNodeName) {
      setError(t("deploy.nodeNameRequired"));
      return;
    }
    if (
      !hasNetworkServerAdminCredentials(selectedServer) ||
      !selectedServer.network_id?.trim()
    ) {
      setError(t("deploy.serverMissingAdmin"));
      return;
    }
    const effectiveCaFile =
      caFile.trim() || selectedServer.ca_file?.trim() || "";
    if (!effectiveCaFile) {
      setError(t("deploy.serverMissingCa"));
      return;
    }
    const networkId = selectedServer.network_id.trim();
    setBusy("token");
    try {
      const admin = networkServerAdminParams(selectedServer);
      const tokenResult = await daemonApi.networkTokenCreate({
        server_url: admin.server_url,
        admin_cert_file: admin.admin_cert_file,
        admin_key_file: admin.admin_key_file,
        admin_ca_file: admin.admin_ca_file,
        network_id: networkId,
        tenant_id: "default",
        node_name: targetNodeName,
        ttl_seconds: 600,
      });

      setBusy("export");
      const exported = await daemonApi.nodeAgentExport({
        network_id: networkId,
        node_name: targetNodeName,
        coordination_url: selectedServer.coordination_url.trim(),
        relay_url: selectedServer.relay_url?.trim() || null,
        failover_coordination_urls: selectedServer.failover_coordination_urls,
        failover_relay_urls: selectedServer.failover_relay_urls,
        enrollment_token: tokenResult.token,
        ca_file: effectiveCaFile,
        ca_cert_pem: null,
        agent_binary_path: agentBinaryPath.trim() || null,
        platform: "linux",
        output_dir: null,
        direct_mode: "auto",
        enable_tun: true,
        service_proxies: [],
      });
      if (exported.platform !== "linux") {
        throw new Error(
          t("deploy.platformUnsupported", { platform: exported.platform }),
        );
      }

      setBusy("deploy");
      const outcome = await daemonApi.nodeDeploy(
        {
          host_id: selectedHost.id,
          network_id: networkId,
          node_name: targetNodeName,
          coordination_url: selectedServer.coordination_url.trim(),
          relay_url: selectedServer.relay_url?.trim() || null,
          failover_coordination_urls: selectedServer.failover_coordination_urls,
          failover_relay_urls: selectedServer.failover_relay_urls,
          ca_cert_pem: "",
          ca_file: exported.ca_file || effectiveCaFile,
          enrollment_token: tokenResult.token,
          agent_binary_path: exported.binary_path,
          service_mode: serviceMode,
          direct_mode: "auto",
          enable_tun: true,
          force_install: forceInstall,
          wait: false,
          single_binary: true,
          service_proxies: [],
        },
        { idempotency_key: newIdempotencyKey("gui-host-deploy-agent") },
      );
      let operation: Operation | null = null;
      if (outcome.operation_id) {
        operation = await waitForOperation(outcome.operation_id, 65_000);
        if (operation?.status !== "succeeded") {
          throw new Error(
            operation?.error?.message ?? t("deploy.failedTitle"),
          );
        }
      }
      const deployResult =
        operation?.result && typeof operation.result === "object"
          ? (operation.result as Partial<NodeDeployResult>)
          : null;
      if (deployResult?.started === false) {
        throw new Error(t("deploy.startedFalse"));
      }

      setBusy("directory");
      const lookup = await findDirectoryNode(selectedServer, targetNodeName);
      let network = null;
      try {
        network = await daemonApi.networkStatus();
      } catch {
        network = null;
      }
      const directoryNode = lookup.node ?? null;
      const peer = directoryNode
        ? network?.peers.find(
            (item) => item.node_id === directoryNode.node_id,
          )
        : null;
      setResult({
        hostName: selectedHost.name,
        nodeName: targetNodeName,
        server: selectedServer,
        nodeId: directoryNode?.node_id ?? null,
        virtualIp: directoryNode?.virtual_ip ?? null,
        online: directoryNode?.online ?? null,
        path: peer?.path ?? null,
        remoteBinaryPath: deployResult?.remote_binary_path ?? null,
        started: deployResult?.started ?? true,
        serviceMode,
        platform: exported.platform,
        logFileHint: exported.log_file_hint,
        stopCommandHint: exported.stop_command_hint,
        exportedBinaryPath: exported.binary_path,
        directoryPending: !directoryNode,
        directoryError: lookup.error ?? null,
      });
      showToast({
        tone: "success",
        title: t("deploy.successTitle"),
        message: targetNodeName,
      });
      void refreshNetwork().catch(() => {});
    } catch (cause) {
      const message = errorMessage(cause);
      setError(message);
      showToast({
        tone: "error",
        title: t("deploy.failedTitle"),
        message,
      });
    } finally {
      setBusy(null);
    }
  };

  const handleRefreshDirectory = async () => {
    if (!result) return;
    setRefreshingDirectory(true);
    try {
      const lookup = await findDirectoryNode(result.server, result.nodeName);
      const network = await daemonApi.networkStatus().catch(() => null);
      const node = lookup.node ?? null;
      const peer = node
        ? network?.peers.find((item) => item.node_id === node.node_id)
        : null;
      setResult({
        ...result,
        nodeId: node?.node_id ?? result.nodeId,
        virtualIp: node?.virtual_ip ?? result.virtualIp,
        online: node?.online ?? result.online,
        path: peer?.path ?? result.path,
        directoryPending: !node,
        directoryError: lookup.error ?? null,
      });
    } finally {
      setRefreshingDirectory(false);
    }
  };

  const deployDisabled =
    busy !== null ||
    connectionStatus !== "connected" ||
    !bridgeStatus.daemon_connected ||
    !selectedHost ||
    !selectedServer ||
    !nodeName.trim();

  return (
    <Modal
      title={t("deploy.title")}
      subtitle={t("deploy.subtitle")}
      size="lg"
      onClose={onClose}
      footer={
        <>
          <button
            type="button"
            className="btn secondary"
            onClick={onClose}
            disabled={busy !== null}
          >
            {t("common.close")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={() => void handleDeploy()}
            disabled={deployDisabled}
          >
            {busy ? (
              <span className="spinner small" />
            ) : (
              <Rocket size={14} />
            )}
            {busy
              ? t(
                  `deploy.busy${
                    busy === "token"
                      ? "Token"
                      : busy === "export"
                        ? "Export"
                        : busy === "deploy"
                          ? "Deploy"
                          : "Directory"
                  }` as Parameters<typeof t>[0],
                )
              : t("deploy.submit")}
          </button>
        </>
      }
    >
      <div className="network-server-form">
        {!selectedHost ? (
          <Field label={t("deploy.host")} required>
            <select
              className="select"
              aria-label={t("deploy.host")}
              value={selectedHostId}
              onChange={(event) => handleSelectHost(event.target.value)}
              disabled={busy !== null}
            >
              <option value="">{t("deploy.hostSelectPlaceholder")}</option>
              {hosts.map((host) => (
                <option key={host.id} value={host.id}>
                  {host.name} ({host.username}@{host.hostname}:{host.port})
                </option>
              ))}
            </select>
          </Field>
        ) : (
          <div className="inline-info">
            <ServerCog size={14} />
            <span>
              {t("deploy.host")}: <strong>{selectedHost.name}</strong> ·{" "}
              <span className="mono">
                {selectedHost.username}@{selectedHost.hostname}:
                {selectedHost.port}
              </span>
            </span>
          </div>
        )}

        {serversError ? <InlineError message={serversError} /> : null}
        {serversLoading ? (
          <div className="inline-info">
            <span className="spinner small" />
            <span>{t("deploy.loadingServers")}</span>
          </div>
        ) : servers.length === 0 ? (
          <div className="inline-warning">
            <div>
              <strong>{t("deploy.noServersTitle")}</strong>
              <p style={{ margin: "4px 0 8px" }}>{t("deploy.noServersBody")}</p>
              <button
                type="button"
                className="btn secondary sm"
                onClick={() => {
                  onClose();
                  navigate("network");
                }}
              >
                {t("deploy.goNetwork")}
              </button>
            </div>
          </div>
        ) : (
          <Field
            label={t("deploy.server")}
            hint={t("deploy.stepsHint")}
            required
          >
            <select
              className="select"
              aria-label={t("deploy.server")}
              value={selectedServerId}
              onChange={(event) => handleSelectServer(event.target.value)}
              disabled={busy !== null}
            >
              <option value="">
                {t("deploy.serverSelectPlaceholder")}
              </option>
              {servers.map((server) => (
                <option key={server.id} value={server.id}>
                  {server.name} ·{" "}
                  {server.network_name ?? server.network_id ?? "—"}
                </option>
              ))}
            </select>
          </Field>
        )}

        {selectedServer && !hasNetworkServerAdminCredentials(selectedServer) ? (
          <div className="inline-warning">
            {t("deploy.serverMissingAdmin")}
          </div>
        ) : null}

        {selectedServer ? (
          connectionStatus === "checking" ? (
            <div className="inline-info" role="status">
              <span className="spinner small" />{" "}
              {t("deploy.checkingConnection")}
            </div>
          ) : connectionStatus === "connected" ? (
            <div className="inline-info" role="status">
              <StatusBadge tone="success" dot>
                {t("deploy.serverConnected")}
              </StatusBadge>
            </div>
          ) : connectionStatus === "failed" ? (
            <InlineError
              title={t("deploy.connectionFailedTitle")}
              message={
                connectionError
                  ? `${connectionError} · ${t("deploy.connectionFailedHint")}`
                  : t("deploy.connectionFailedHint")
              }
            />
          ) : null
        ) : null}

        <div className="form-grid">
          <Field
            label={t("deploy.nodeName")}
            hint={t("deploy.nodeNameHint")}
            required
          >
            <input
              className="input"
              value={nodeName}
              placeholder="office-node"
              disabled={busy !== null}
              onChange={(event) => {
                setNodeName(event.target.value);
                setError(null);
              }}
            />
          </Field>
          <div className="field">
            <div className="field-label">SSH</div>
            <div className="inline-info">
              <span>{t("deploy.server")}:</span>
              <strong>{selectedServer?.name ?? "—"}</strong>
            </div>
          </div>
        </div>

        <label
          className="checkbox-row"
          style={{ marginTop: 12, marginBottom: 12 }}
        >
          <input
            type="checkbox"
            checked={forceInstall}
            disabled={busy !== null}
            onChange={(event) => setForceInstall(event.target.checked)}
          />
          <span>{t("deploy.forceInstall")}</span>
        </label>

        <details className="wizard-advanced network-advanced">
          <summary>
            <span>{t("deploy.advanced")}</span>
            <small>{t("deploy.advancedHint")}</small>
          </summary>
          <div className="wizard-advanced-body">
            <div className="form-grid">
              <Field label={t("deploy.serviceMode")}>
                <select
                  className="select"
                  value={serviceMode}
                  disabled={busy !== null}
                  onChange={(event) =>
                    setServiceMode(event.target.value as NodeServiceMode)
                  }
                >
                  <option value="user_process">
                    {t("deploy.modeBackground")}
                  </option>
                  <option value="systemd_system">
                    {t("deploy.modeSystem")}
                  </option>
                </select>
              </Field>
              <Field label={t("deploy.caFile")} hint={t("deploy.caFileHint")}>
                <input
                  className="input mono"
                  value={caFile}
                  placeholder="/path/to/ca.crt"
                  disabled={busy !== null}
                  onChange={(event) => setCaFile(event.target.value)}
                />
              </Field>
              <Field
                label={t("deploy.agentBinaryPath")}
                hint={t("deploy.agentBinaryPathHint")}
                className="span-2"
              >
                <input
                  className="input mono"
                  value={agentBinaryPath}
                  placeholder="skein-agent"
                  disabled={busy !== null}
                  onChange={(event) => setAgentBinaryPath(event.target.value)}
                />
              </Field>
            </div>
          </div>
        </details>

        <div className="inline-info">{t("deploy.tokenNote")}</div>

        {error ? <InlineError message={error} /> : null}

        {result ? (
          <>
            <ConnectionParamsPanel
              title={t("deploy.resultTitle")}
              value={{
                nodeName: result.nodeName,
                nodeId: result.nodeId,
                virtualIp: result.virtualIp,
                online: result.online,
                path: result.path,
                localAddress: localAddressForNode(result.nodeId),
                localAddressHint: t(
                  "connectionParams.localAddressAfterForward",
                ),
              }}
              footer={
                <div
                  className="toolbar"
                  style={{ flexWrap: "wrap", alignItems: "center" }}
                >
                  {result.directoryPending ? (
                    <span className="cell-sub">
                      {t("deploy.directoryPending")}
                    </span>
                  ) : (
                    <StatusBadge tone="success" dot>
                      {t("deploy.successTitle")}
                    </StatusBadge>
                  )}
                  {result.directoryError ? (
                    <InlineError message={result.directoryError} />
                  ) : null}
                  <button
                    type="button"
                    className="btn secondary sm"
                    onClick={() => void handleRefreshDirectory()}
                    disabled={refreshingDirectory}
                  >
                    <RefreshCw
                      size={13}
                      className={
                        refreshingDirectory ? "spin-icon" : undefined
                      }
                    />
                    {t("deploy.refreshDirectory")}
                  </button>
                  {result.nodeId ? (
                    <button
                      type="button"
                      className="btn primary sm"
                      onClick={() => {
                        onClose();
                        navigate("forward", `forward:node:${result.nodeId}`);
                      }}
                    >
                      {t("deploy.goForward")}
                    </button>
                  ) : null}
                </div>
              }
            />
            <details className="wizard-advanced network-advanced">
              <summary>
                <span>{t("deploy.detailsTitle")}</span>
                <small>{t("deploy.detailsHint")}</small>
              </summary>
              <div className="wizard-advanced-body">
                <dl className="wizard-summary">
                  <div className="wizard-summary-row">
                    <dt>{t("deploy.detailServer")}</dt>
                    <dd>
                      {result.server.name} ·{" "}
                      <span className="mono">
                        {result.server.network_id ?? "—"}
                      </span>
                    </dd>
                  </div>
                  <div className="wizard-summary-row">
                    <dt>{t("deploy.detailCoordination")}</dt>
                    <dd className="mono">
                      {result.server.coordination_url}
                    </dd>
                  </div>
                  <div className="wizard-summary-row">
                    <dt>{t("deploy.detailRelay")}</dt>
                    <dd className="mono">
                      {result.server.relay_url ?? "—"}
                    </dd>
                  </div>
                  <div className="wizard-summary-row">
                    <dt>{t("deploy.detailStarted")}</dt>
                    <dd>
                      <StatusBadge tone={result.started ? "success" : "warning"}>
                        {result.started
                          ? t("deploy.started")
                          : t("deploy.notStarted")}
                      </StatusBadge>
                    </dd>
                  </div>
                  <div className="wizard-summary-row">
                    <dt>{t("deploy.detailLocalBinary")}</dt>
                    <dd className="mono">{result.exportedBinaryPath}</dd>
                  </div>
                  <div className="wizard-summary-row">
                    <dt>{t("deploy.detailRemoteBinary")}</dt>
                    <dd className="mono">
                      {result.remoteBinaryPath ?? "—"}
                    </dd>
                  </div>
                  <div className="wizard-summary-row">
                    <dt>{t("deploy.detailLog")}</dt>
                    <dd className="mono">{result.logFileHint}</dd>
                  </div>
                  <div className="wizard-summary-row">
                    <dt>{t("deploy.detailStop")}</dt>
                    <dd className="mono">{result.stopCommandHint}</dd>
                  </div>
                </dl>
              </div>
            </details>
          </>
        ) : null}
      </div>
    </Modal>
  );
}
