import { useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Cable,
  Globe2,
  KeyRound,
  Play,
  RadioTower,
  RefreshCw,
  Router,
  ServerCog,
  ShieldCheck,
  Square,
  Wifi,
  WifiOff,
} from "lucide-react";
import { errorMessage } from "../api/client";
import { daemonApi } from "../api/daemon";
import type {
  DirectMode,
  NetworkConnectParams,
  NetworkNode,
  NetworkTokenCreateResult,
  NodeInstallCommandResult,
  NodeServiceMode,
  PeerPathState,
} from "../api/types";
import {
  CopyButton,
  EmptyState,
  Field,
  InlineError,
  StatusBadge,
  Tabs,
  statusTone,
} from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import {
  formatBytes,
  formatDateTime,
  shortId,
} from "../utils/format";
import { newIdempotencyKey } from "../utils/ids";
import { parseServiceProxies } from "../utils/serviceProxy";
import { sortServiceProxyStatuses } from "../utils/serviceProxyState";

type DeployTab = "token" | "install" | "deploy";

interface ConnectForm {
  network_id: string;
  node_name: string;
  coordination_url: string;
  relay_url: string;
  ca_file: string;
  enrollment_token: string;
  interface_name: string;
  listen_port: string;
  direct_mode: DirectMode;
  enable_tun: boolean;
  auto_connect: boolean;
  service_proxies: string;
}

interface TokenForm {
  server_url: string;
  admin_cert_file: string;
  admin_key_file: string;
  admin_ca_file: string;
  network_id: string;
  tenant_id: string;
  node_name: string;
  ttl_seconds: string;
}

interface InstallForm {
  network_id: string;
  node_name: string;
  coordination_url: string;
  relay_url: string;
  ca_file: string;
  agent_binary_path: string;
  platform: string;
  enrollment_token: string;
  service_proxies: string;
}

interface DeployForm {
  host_id: string;
  network_id: string;
  node_name: string;
  coordination_url: string;
  relay_url: string;
  ca_cert_pem: string;
  enrollment_token: string;
  agent_binary_path: string;
  service_mode: NodeServiceMode;
  enable_tun: boolean;
  relay_only: boolean;
  force_install: boolean;
  service_proxies: string;
}

const EMPTY_CONNECT: ConnectForm = {
  network_id: "",
  node_name: "",
  coordination_url: "",
  relay_url: "",
  ca_file: "",
  enrollment_token: "",
  interface_name: "",
  listen_port: "",
  direct_mode: "auto",
  enable_tun: true,
  auto_connect: false,
  service_proxies: "",
};

const EMPTY_TOKEN: TokenForm = {
  server_url: "",
  admin_cert_file: "",
  admin_key_file: "",
  admin_ca_file: "",
  network_id: "",
  tenant_id: "default",
  node_name: "",
  ttl_seconds: "600",
};

const EMPTY_INSTALL: InstallForm = {
  network_id: "",
  node_name: "",
  coordination_url: "",
  relay_url: "",
  ca_file: "",
  agent_binary_path: "skein-agent",
  platform: "auto",
  enrollment_token: "",
  service_proxies: "",
};

const EMPTY_DEPLOY: DeployForm = {
  host_id: "",
  network_id: "",
  node_name: "",
  coordination_url: "",
  relay_url: "",
  ca_cert_pem: "",
  enrollment_token: "",
  agent_binary_path: "skein-agent",
  service_mode: "systemd_user",
  enable_tun: true,
  relay_only: false,
  force_install: false,
  service_proxies: "",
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

function proxyStateTone(
  state: string,
): "success" | "info" | "warning" | "danger" | "neutral" {
  switch (state) {
    case "listening":
      return "success";
    case "starting":
      return "warning";
    case "failed":
      return "danger";
    default:
      return "neutral";
  }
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
  const [connectForm, setConnectForm] = useState<ConnectForm>(EMPTY_CONNECT);
  const [deployTab, setDeployTab] = useState<DeployTab>("token");
  const [tokenForm, setTokenForm] = useState<TokenForm>(EMPTY_TOKEN);
  const [tokenResult, setTokenResult] = useState<NetworkTokenCreateResult | null>(null);
  const [installForm, setInstallForm] = useState<InstallForm>(EMPTY_INSTALL);
  const [installResult, setInstallResult] = useState<NodeInstallCommandResult | null>(null);
  const [deployForm, setDeployForm] = useState<DeployForm>(EMPTY_DEPLOY);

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

  const pathEvents = useMemo(
    () =>
      [...eventFeed]
        .filter((event) => event.topic === "network.path.changed")
        .sort((left, right) => right.seq - left.seq)
        .slice(0, 20),
    [eventFeed],
  );
  const proxyStatuses = useMemo(
    () => sortServiceProxyStatuses(serviceProxies),
    [serviceProxies],
  );

  const connected = networkStatus?.runtime === "connected";
  const iface = networkStatus?.virtual_interface;
  const summary = networkStatus?.summary;
  const localNode = networkStatus?.local_node;

  const handleConnect = async (event: FormEvent) => {
    event.preventDefault();
    setBusy("connect");
    try {
      const listenPort = connectForm.listen_port.trim()
        ? Number(connectForm.listen_port)
        : null;
      const serviceProxyList = parseServiceProxiesOrThrow(
        connectForm.service_proxies,
        t("network.serviceProxyInvalid"),
      );
      const params: NetworkConnectParams = {
        network_id: connectForm.network_id.trim() || networkStatus?.network_id || "",
        node_name: connectForm.node_name.trim(),
        coordination_url:
          connectForm.coordination_url.trim() ||
          networkStatus?.server?.coordination_url ||
          "",
        relay_url:
          connectForm.relay_url.trim() ||
          networkStatus?.server?.relay_url ||
          null,
        ca_file: connectForm.ca_file.trim() || null,
        enrollment_token: connectForm.enrollment_token.trim() || null,
        interface_name: connectForm.interface_name.trim() || null,
        listen_port: listenPort,
        direct_mode: connectForm.direct_mode,
        enable_tun: connectForm.enable_tun,
        auto_connect: connectForm.auto_connect,
        service_proxies: serviceProxyList,
      };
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
      setConnectForm((current) => ({ ...current, enrollment_token: "" }));
      await refreshNetwork();
      showToast({ tone: "success", title: t("network.vpnConnectedToast") });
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

  const handleDisconnect = async () => {
    setBusy("disconnect");
    try {
      await daemonApi.networkDisconnect();
      await refreshNetwork();
      showToast({ tone: "success", title: t("network.vpnDisconnectedToast") });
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

  const handleDirectMode = async (mode: DirectMode) => {
    setBusy(`mode-${mode}`);
    try {
      await daemonApi.networkSetDirectMode(mode);
      await refreshNetwork();
      showToast({
        tone: "success",
        title: t("network.directModeUpdated"),
        message: mode === "auto" ? t("network.modeAutoHint") : t("network.modeRelayHint"),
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

  const handleCreateToken = async (event: FormEvent) => {
    event.preventDefault();
    setBusy("token");
    try {
      const result = await daemonApi.networkTokenCreate({
        server_url: tokenForm.server_url.trim(),
        admin_cert_file: tokenForm.admin_cert_file.trim(),
        admin_key_file: tokenForm.admin_key_file.trim(),
        admin_ca_file: tokenForm.admin_ca_file.trim(),
        network_id: tokenForm.network_id.trim() || networkStatus?.network_id || "",
        tenant_id: tokenForm.tenant_id.trim() || "default",
        node_name: tokenForm.node_name.trim() || null,
        ttl_seconds: Number(tokenForm.ttl_seconds) || 600,
      });
      setTokenResult(result);
      showToast({ tone: "success", title: t("network.tokenGenerated") });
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

  const handleInstallCommand = async (event: FormEvent) => {
    event.preventDefault();
    setBusy("install");
    try {
      const result = await daemonApi.nodeInstallCommand({
        network_id: installForm.network_id.trim() || networkStatus?.network_id || "",
        node_name: installForm.node_name.trim(),
        coordination_url:
          installForm.coordination_url.trim() ||
          networkStatus?.server?.coordination_url ||
          "",
        relay_url:
          installForm.relay_url.trim() ||
          networkStatus?.server?.relay_url ||
          null,
        ca_file: installForm.ca_file.trim() || null,
        agent_binary_path: installForm.agent_binary_path.trim() || "skein-agent",
        platform:
          installForm.platform === "auto" ? null : installForm.platform,
        enrollment_token: installForm.enrollment_token.trim(),
        service_proxies: parseServiceProxiesOrThrow(
          installForm.service_proxies,
          t("network.serviceProxyInvalid"),
        ),
      });
      setInstallResult(result);
      showToast({ tone: "success", title: t("network.installGeneratedToast") });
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

  const handleDeploy = async (event: FormEvent) => {
    event.preventDefault();
    setBusy("deploy");
    try {
      const outcome = await daemonApi.nodeDeploy(
        {
          host_id: deployForm.host_id,
          network_id: deployForm.network_id.trim() || networkStatus?.network_id || "",
          node_name: deployForm.node_name.trim(),
          coordination_url:
            deployForm.coordination_url.trim() ||
            networkStatus?.server?.coordination_url ||
            "",
          relay_url:
            deployForm.relay_url.trim() ||
            networkStatus?.server?.relay_url ||
            null,
          ca_cert_pem: deployForm.ca_cert_pem,
          enrollment_token: deployForm.enrollment_token.trim(),
          agent_binary_path: deployForm.agent_binary_path.trim(),
          service_mode: deployForm.service_mode,
          direct_mode: deployForm.relay_only ? "relay_only" : "auto",
          enable_tun: deployForm.enable_tun,
          force_install: deployForm.force_install,
          service_proxies: parseServiceProxiesOrThrow(
            deployForm.service_proxies,
            t("network.serviceProxyInvalid"),
          ),
          wait: false,
        },
        { idempotency_key: newIdempotencyKey("gui-node-deploy") },
      );
      if (outcome.operation_id) {
        const operation = await waitForOperation(outcome.operation_id, 65_000);
        if (operation?.status !== "succeeded") {
          throw new Error(operation?.error?.message ?? t("network.deployFailed"));
        }
      }
      setDeployForm((current) => ({
        ...current,
        enrollment_token: "",
        ca_cert_pem: "",
      }));
      await refreshNetwork();
      showToast({ tone: "success", title: t("network.deploySuccess") });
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

  return (
    <div className="page">
      <div className="page-head">
        <div>
          <h2>{t("network.title")}</h2>
          <p>{t("network.desc")}</p>
        </div>
        <div className="toolbar">
          <button
            type="button"
            className="btn secondary"
            onClick={() => void refresh(true)}
            disabled={loading || !bridgeStatus.daemon_connected}
          >
            <RefreshCw size={14} className={loading ? "spin-icon" : undefined} />
            {t("common.refresh")}
          </button>
        </div>
      </div>

      {error ? <InlineError message={error} onRetry={() => void refresh(true)} /> : null}

      {!networkStatus ? (
        <EmptyState
          icon={<Globe2 size={24} />}
          title={t("network.noStatus")}
          description={
            bridgeStatus.daemon_connected
              ? t("network.connectFormDesc")
              : t("connection.bannerBody")
          }
        />
      ) : (
        <>
          <section className="stats-grid" aria-label={t("network.title")}>
            <article className="stat-card">
              <div className="stat-top">
                <span className="stat-label">{t("network.runtimeState")}</span>
                <span className="stat-icon">
                  {connected ? <Wifi size={15} /> : <WifiOff size={15} />}
                </span>
              </div>
              <div className="stat-value" style={{ fontSize: 20 }}>
                <StatusBadge tone={runtimeTone(networkStatus.runtime)} dot pulse={connected}>
                  {t(`status.${networkStatus.runtime}`)}
                </StatusBadge>
              </div>
              <div className="stat-hint">
                {networkStatus.updated_at
                  ? formatDateTime(networkStatus.updated_at, locale)
                  : "—"}
              </div>
            </article>
            <article className="stat-card">
              <div className="stat-top">
                <span className="stat-label">{t("network.summaryNodes")}</span>
                <span className="stat-icon blue">
                  <Router size={15} />
                </span>
              </div>
              <div className="stat-value">{summary?.total_nodes ?? 0}</div>
              <div className="stat-hint">
                {t("network.summaryOnline", { count: summary?.online_nodes ?? 0 })}
              </div>
            </article>
            <article className="stat-card">
              <div className="stat-top">
                <span className="stat-label">{t("network.summaryDirect")}</span>
                <span className="stat-icon">
                  <Cable size={15} />
                </span>
              </div>
              <div className="stat-value">{summary?.direct_peers ?? 0}</div>
              <div className="stat-hint">{t("network.summaryDirectHint")}</div>
            </article>
            <article className="stat-card">
              <div className="stat-top">
                <span className="stat-label">{t("network.summaryRelay")}</span>
                <span className="stat-icon violet">
                  <RadioTower size={15} />
                </span>
              </div>
              <div className="stat-value">{summary?.relayed_peers ?? 0}</div>
              <div className="stat-hint">{t("network.summaryRelayHint")}</div>
            </article>
            <article className="stat-card">
              <div className="stat-top">
                <span className="stat-label">{t("network.summaryUnreachable")}</span>
                <span className="stat-icon amber">
                  <ShieldCheck size={15} />
                </span>
              </div>
              <div className="stat-value">{summary?.unreachable_peers ?? 0}</div>
              <div className="stat-hint">
                {t("network.summaryConnecting", {
                  count: summary?.connecting_peers ?? 0,
                })}
              </div>
            </article>
            <article className="stat-card">
              <div className="stat-top">
                <span className="stat-label">{t("network.localVip")}</span>
                <span className="stat-icon blue">
                  <Globe2 size={15} />
                </span>
              </div>
              <div className="stat-value mono" style={{ fontSize: 18 }}>
                {iface?.local_virtual_ip ?? localNode?.virtual_ip ?? "—"}
              </div>
              <div className="stat-hint">
                {networkStatus.virtual_cidr ?? t("common.unknown")}
              </div>
            </article>
          </section>

          <div className="network-grid">
            <section className="card">
              <div className="card-header">
                <div>
                  <h3>{t("network.connectTitle")}</h3>
                  <p>{t("network.connectDesc")}</p>
                </div>
                <StatusBadge tone={runtimeTone(networkStatus.runtime)} dot>
                  {t(`status.${networkStatus.runtime}`)}
                </StatusBadge>
              </div>
              <div className="card-body">
                <dl className="kv-grid">
                  <div className="kv-item">
                    <dt>{t("network.serverCoordination")}</dt>
                    <dd className="mono">{networkStatus.server?.coordination_url ?? "—"}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.serverRelay")}</dt>
                    <dd className="mono">{networkStatus.server?.relay_url ?? "—"}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.serverRole")}</dt>
                    <dd>
                      {networkStatus.server_role === "signaling_and_relay"
                        ? t("network.roleSignalingRelay")
                        : networkStatus.server_role === "signaling_only"
                          ? t("network.roleSignalingOnly")
                          : "—"}
                    </dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.directMode")}</dt>
                    <dd>
                      <div className="segmented">
                        <button
                          type="button"
                          className={`segment${
                            (networkStatus.direct_mode ?? "auto") === "auto" ? " active" : ""
                          }`}
                          disabled={busy !== null}
                          onClick={() => void handleDirectMode("auto")}
                        >
                          {t("network.modeAuto")}
                        </button>
                        <button
                          type="button"
                          className={`segment${
                            networkStatus.direct_mode === "relay_only" ? " active" : ""
                          }`}
                          disabled={busy !== null}
                          onClick={() => void handleDirectMode("relay_only")}
                        >
                          {t("network.modeRelayOnly")}
                        </button>
                      </div>
                    </dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.localNode")}</dt>
                    <dd>
                      {localNode?.node_name ?? "—"}{" "}
                      <span className="mono muted">
                        {localNode ? shortId(localNode.node_id, 8) : ""}
                      </span>
                    </dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.nodeStatus")}</dt>
                    <dd>
                      <StatusBadge tone={localNode?.online ? "success" : "neutral"} dot>
                        {localNode?.online
                          ? t("network.nodeOnline")
                          : t("network.nodeOffline")}
                      </StatusBadge>
                    </dd>
                  </div>
                </dl>
                {networkStatus.last_error ? (
                  <div className="inline-error" style={{ marginTop: 12 }}>
                    <strong>[{networkStatus.last_error.code}]</strong>{" "}
                    {networkStatus.last_error.message}
                  </div>
                ) : null}
                <div className="toolbar" style={{ marginTop: 14 }}>
                  {connected || networkStatus.runtime === "reconnecting" ? (
                    <button
                      type="button"
                      className="btn danger"
                      disabled={busy !== null}
                      onClick={() => void handleDisconnect()}
                    >
                      <Square size={14} />
                      {t("network.disconnect")}
                    </button>
                  ) : (
                    <span className="muted">
                      {t("network.connectHint")}
                    </span>
                  )}
                </div>
              </div>
            </section>

            <section className="card">
              <div className="card-header">
                <div>
                  <h3>{t("network.virtualInterface")}</h3>
                  <p>{t("network.virtualInterfaceDesc")}</p>
                </div>
                <StatusBadge
                  tone={
                    iface?.present && iface.up && iface.routes_installed
                      ? "success"
                      : "warning"
                  }
                  dot
                >
                  {iface?.present && iface.up && iface.routes_installed
                    ? t("status.ok")
                    : t("status.degraded")}
                </StatusBadge>
              </div>
              <div className="card-body">
                <dl className="kv-grid">
                  <div className="kv-item">
                    <dt>{t("network.interfaceName")}</dt>
                    <dd className="mono">{iface?.interface_name ?? "—"}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.interfacePresent")}</dt>
                    <dd>{iface?.present ? t("common.yes") : t("common.no")}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.interfaceUp")}</dt>
                    <dd>{iface?.up ? t("common.yes") : t("common.no")}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.routesInstalled")}</dt>
                    <dd>
                      {iface?.routes_installed
                        ? t("network.routesVirtualOnly")
                        : t("common.no")}
                    </dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.virtualCidr")}</dt>
                    <dd className="mono">
                      {iface?.virtual_cidr ?? networkStatus.virtual_cidr ?? "—"}
                    </dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.localVip")}</dt>
                    <dd className="mono">
                      {iface?.local_virtual_ip ?? localNode?.virtual_ip ?? "—"}
                    </dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.mtu")}</dt>
                    <dd>{iface?.mtu ?? networkStatus.mtu ?? "—"}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t("network.metric")}</dt>
                    <dd>
                      {iface?.metric ?? networkStatus.interface_metric ?? "—"}
                    </dd>
                  </div>
                </dl>
              </div>
            </section>
          </div>

          {!connected && networkStatus.runtime !== "reconnecting" ? (
            <section className="card" style={{ marginTop: 14 }}>
              <div className="card-header">
                <div>
                  <h3>{t("network.connectFormTitle")}</h3>
                  <p>{t("network.connectFormDesc")}</p>
                </div>
                <KeyRound size={16} className="muted" />
              </div>
              <div className="card-body">
                <form onSubmit={(event) => void handleConnect(event)}>
                  <div className="form-grid three">
                    <Field label={t("network.networkId")} required>
                      <input
                        className="input mono"
                        value={connectForm.network_id}
                        placeholder={networkStatus.network_id ?? "net_..."}
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            network_id: event.target.value,
                          }))
                        }
                      />
                    </Field>
                    <Field label={t("network.nodeName")} required>
                      <input
                        className="input"
                        value={connectForm.node_name}
                        placeholder={localNode?.node_name ?? "workstation"}
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            node_name: event.target.value,
                          }))
                        }
                      />
                    </Field>
                    <Field label={t("network.directMode")}>
                      <select
                        className="select"
                        value={connectForm.direct_mode}
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            direct_mode: event.target.value as DirectMode,
                          }))
                        }
                      >
                        <option value="auto">{t("network.modeAuto")}</option>
                        <option value="relay_only">{t("network.modeRelayOnly")}</option>
                      </select>
                    </Field>
                    <Field label={t("network.coordinationUrl")} required className="span-2">
                      <input
                        className="input mono"
                        value={connectForm.coordination_url}
                        placeholder={
                          networkStatus.server?.coordination_url ??
                          "quic://coordination.example:4433"
                        }
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            coordination_url: event.target.value,
                          }))
                        }
                      />
                    </Field>
                    <Field label={t("network.relayUrl")}>
                      <input
                        className="input mono"
                        value={connectForm.relay_url}
                        placeholder={
                          networkStatus.server?.relay_url ??
                          "quic://relay.example:4434"
                        }
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            relay_url: event.target.value,
                          }))
                        }
                      />
                    </Field>
                    <Field label={t("network.caFile")}>
                      <input
                        className="input mono"
                        value={connectForm.ca_file}
                        placeholder="/path/to/ca.crt"
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            ca_file: event.target.value,
                          }))
                        }
                      />
                    </Field>
                    <Field label={t("network.enrollmentToken")} hint={t("network.tokenHint")}>
                      <input
                        type="password"
                        className="input mono"
                        value={connectForm.enrollment_token}
                        placeholder="skein_enroll_..."
                        autoComplete="off"
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            enrollment_token: event.target.value,
                          }))
                        }
                      />
                    </Field>
                    <Field label={t("network.interfaceName")}>
                      <input
                        className="input mono"
                        value={connectForm.interface_name}
                        placeholder="skein0"
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            interface_name: event.target.value,
                          }))
                        }
                      />
                    </Field>
                    <Field label={t("network.listenPort")}>
                      <input
                        className="input"
                        type="number"
                        min={1}
                        max={65535}
                        value={connectForm.listen_port}
                        placeholder="auto"
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            listen_port: event.target.value,
                          }))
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
                        value={connectForm.service_proxies}
                        placeholder={"tcp:8080=8080\nudp:5353=127.0.0.1:5353"}
                        onChange={(event) =>
                          setConnectForm((current) => ({
                            ...current,
                            service_proxies: event.target.value,
                          }))
                        }
                      />
                    </Field>
                    <div className="span-3 checkbox-row">
                      <label className="checkbox-row">
                        <input
                          type="checkbox"
                          checked={connectForm.enable_tun}
                          onChange={(event) =>
                            setConnectForm((current) => ({
                              ...current,
                              enable_tun: event.target.checked,
                            }))
                          }
                        />
                        <span>{t("network.enableTun")}</span>
                      </label>
                      <label className="checkbox-row">
                        <input
                          type="checkbox"
                          checked={connectForm.auto_connect}
                          onChange={(event) =>
                            setConnectForm((current) => ({
                              ...current,
                              auto_connect: event.target.checked,
                            }))
                          }
                        />
                        <span>{t("network.autoConnect")}</span>
                      </label>
                    </div>
                  </div>
                  <div className="toolbar" style={{ marginTop: 14 }}>
                    <button
                      type="submit"
                      className="btn primary"
                      disabled={busy !== null || !bridgeStatus.daemon_connected}
                    >
                      <Play size={14} />
                      {busy === "connect"
                        ? t("network.connecting")
                        : t("network.connectSubmit")}
                    </button>
                  </div>
                </form>
              </div>
            </section>
          ) : null}

          <section className="card" style={{ marginTop: 14 }}>
            <div className="card-header">
              <div>
                <h3>{t("forward.proxyTitle")}</h3>
                <p>{t("forward.proxyDesc")}</p>
              </div>
              <StatusBadge tone="teal">{proxyStatuses.length}</StatusBadge>
            </div>
            {proxyStatuses.length === 0 ? (
              <EmptyState
                compact
                icon={<ServerCog size={20} />}
                title={t("forward.noProxyStatus")}
                description={t("forward.noProxyStatusDesc")}
              />
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t("forward.proxyEndpoint")}</th>
                      <th>{t("common.status")}</th>
                      <th>{t("forward.proxyBinding")}</th>
                      <th>{t("forward.proxyLoopback")}</th>
                      <th>{t("forward.proxyConnections")}</th>
                      <th>{t("forward.proxyTraffic")}</th>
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
                            {proxy.protocol.toUpperCase()}:{proxy.virtual_port}
                          </div>
                          <div className="cell-sub">
                            {localNode?.node_id === proxy.node_id
                              ? localNode.node_name
                              : shortId(proxy.node_id, 10)}
                          </div>
                        </td>
                        <td>
                          <StatusBadge tone={proxyStateTone(proxy.state)} dot>
                            {t(
                              `status.${proxy.state}` as Parameters<typeof t>[0],
                            )}
                          </StatusBadge>
                        </td>
                        <td className="mono">{proxy.bind_address}</td>
                        <td className="mono">127.0.0.1:{proxy.loopback_port}</td>
                        <td>
                          {proxy.connections_active} / {proxy.connections_total}
                          <div className="cell-sub">
                            {t("forward.proxyRejected", {
                              count: proxy.connections_rejected,
                            })}
                          </div>
                        </td>
                        <td className="mono">
                          <div>↑ {formatBytes(proxy.bytes_sent)}</div>
                          <div className="cell-sub">
                            ↓ {formatBytes(proxy.bytes_received)}
                          </div>
                        </td>
                        <td>
                          {proxy.last_error ? (
                            <span
                              className="mono"
                              style={{
                                color: "var(--danger)",
                                fontSize: 11,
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
            )}
          </section>

          <section className="card" style={{ marginTop: 14 }}>
            <div className="card-header">
              <div>
                <h3>{t("network.nodes")}</h3>
                <p>{t("network.nodesDesc")}</p>
              </div>
              <StatusBadge tone="info">{networkStatus.nodes.length}</StatusBadge>
            </div>
            {networkStatus.nodes.length === 0 ? (
              <EmptyState compact icon={<Router size={20} />} title={t("network.noNodes")} />
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t("common.name")}</th>
                      <th>{t("common.status")}</th>
                      <th>{t("network.virtualIp")}</th>
                      <th>{t("network.natType")}</th>
                      <th>{t("network.capabilities")}</th>
                      <th>{t("network.agentVersion")}</th>
                      <th>{t("common.updated")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {networkStatus.nodes.map((node: NetworkNode) => (
                      <tr key={node.node_id}>
                        <td>
                          <div className="cell-main">{node.node_name}</div>
                          <div className="cell-sub mono">{shortId(node.node_id, 10)}</div>
                        </td>
                        <td>
                          <StatusBadge tone={node.online ? "success" : "neutral"} dot>
                            {node.online
                              ? t("network.nodeOnline")
                              : t("network.nodeOffline")}
                          </StatusBadge>
                        </td>
                        <td className="mono">{node.virtual_ip ?? "—"}</td>
                        <td>{node.nat_type ?? "—"}</td>
                        <td>
                          <div className="chip-row">
                            {node.capabilities.length === 0 ? (
                              <span className="muted">—</span>
                            ) : (
                              node.capabilities.map((capability) => (
                                <span key={capability} className="badge badge-neutral mono">
                                  {capability}
                                </span>
                              ))
                            )}
                          </div>
                        </td>
                        <td className="mono">{node.agent_version ?? "—"}</td>
                        <td>{formatDateTime(node.updated_at, locale)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          <section className="card" style={{ marginTop: 14 }}>
            <div className="card-header">
              <div>
                <h3>{t("network.peers")}</h3>
                <p>{t("network.peersDesc")}</p>
              </div>
              <StatusBadge tone="teal">{networkStatus.peers.length}</StatusBadge>
            </div>
            {networkStatus.peers.length === 0 ? (
              <EmptyState compact icon={<Cable size={20} />} title={t("network.noPeers")} />
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t("network.peer")}</th>
                      <th>{t("network.path")}</th>
                      <th>{t("network.transport")}</th>
                      <th>{t("network.directAddr")}</th>
                      <th>{t("network.candidates")}</th>
                      <th>{t("network.metrics")}</th>
                      <th>{t("network.relayTitle")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {networkStatus.peers.map((peer: PeerPathState) => (
                      <tr key={peer.node_id}>
                        <td>
                          <div className="cell-main mono">{shortId(peer.node_id, 10)}</div>
                          <div className="cell-sub mono">{peer.virtual_ip ?? "—"}</div>
                        </td>
                        <td>
                          <StatusBadge
                            tone={pathTone(peer.path)}
                            dot
                            pulse={peer.path === "connecting"}
                          >
                            {t(`status.${peer.path}`)}
                          </StatusBadge>
                        </td>
                        <td className="mono">{peer.transport ?? "—"}</td>
                        <td className="mono">{peer.direct_addr ?? "—"}</td>
                        <td>
                          {peer.candidate_addrs.length === 0 ? (
                            <span className="muted">—</span>
                          ) : (
                            <span
                              className="mono"
                              title={peer.candidate_addrs.join("\n")}
                            >
                              {peer.candidate_addrs.slice(0, 2).join(", ")}
                              {peer.candidate_addrs.length > 2
                                ? ` +${peer.candidate_addrs.length - 2}`
                                : ""}
                            </span>
                          )}
                          <div className="cell-sub">
                            {t("network.natType")}: {peer.nat_type ?? "—"}
                          </div>
                        </td>
                        <td>
                          <div className="metric-lines">
                            <span>
                              RTT {peer.metrics.rtt_ms != null ? `${peer.metrics.rtt_ms.toFixed(1)} ms` : "—"}
                            </span>
                            <span>
                              {t("network.loss")}{" "}
                              {peer.metrics.packet_loss_pct != null
                                ? `${peer.metrics.packet_loss_pct.toFixed(1)}%`
                                : "—"}
                            </span>
                            <span>
                              ↑{formatBytes(peer.metrics.throughput_tx_bps ?? null)}/s · ↓
                              {formatBytes(peer.metrics.throughput_rx_bps ?? null)}/s
                            </span>
                          </div>
                        </td>
                        <td>
                          {peer.relay ? (
                            <div className="metric-lines">
                              <span className="mono">{peer.relay.server}</span>
                              <span className="mono">
                                {shortId(peer.relay.relay_session_id, 8)}
                              </span>
                              <span>
                                {formatBytes(peer.relay.quota_used_bytes ?? 0)} /{" "}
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
            )}
          </section>

          <div className="network-grid" style={{ marginTop: 14 }}>
            <section className="card">
              <div className="card-header">
                <div>
                  <h3>{t("network.pathEvents")}</h3>
                  <p>{t("network.pathEventsDesc")}</p>
                </div>
                <StatusBadge tone="teal">{pathEvents.length}</StatusBadge>
              </div>
              {pathEvents.length === 0 ? (
                <EmptyState
                  compact
                  icon={<RadioTower size={20} />}
                  title={t("network.noPathEvents")}
                />
              ) : (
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
                          {formatDateTime(String(payload.occurred_at ?? event.ts), locale)}
                        </span>
                      </div>
                    );
                  })}
                </div>
              )}
            </section>

            <section className="card">
              <div className="card-header">
                <div>
                  <h3>{t("network.deployTitle")}</h3>
                  <p>{t("network.deployDesc")}</p>
                </div>
                <ServerCog size={16} className="muted" />
              </div>
              <div className="card-body">
                <Tabs
                  active={deployTab}
                  onChange={(next) => setDeployTab(next as DeployTab)}
                  items={[
                    { id: "token", label: t("network.tabToken") },
                    { id: "install", label: t("network.tabInstall") },
                    { id: "deploy", label: t("network.tabDeploy") },
                  ]}
                />

                {deployTab === "token" ? (
                  <form className="deploy-form" onSubmit={(event) => void handleCreateToken(event)}>
                    <div className="form-grid">
                      <Field label={t("network.adminUrl")} required>
                        <input
                          className="input mono"
                          value={tokenForm.server_url}
                          placeholder="https://127.0.0.1:9443"
                          onChange={(event) =>
                            setTokenForm((current) => ({
                              ...current,
                              server_url: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.networkId")} required>
                        <input
                          className="input mono"
                          value={tokenForm.network_id}
                          placeholder={networkStatus.network_id ?? "net_..."}
                          onChange={(event) =>
                            setTokenForm((current) => ({
                              ...current,
                              network_id: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.adminCertFile")} required>
                        <input
                          className="input mono"
                          value={tokenForm.admin_cert_file}
                          placeholder="/path/to/admin.crt"
                          onChange={(event) =>
                            setTokenForm((current) => ({
                              ...current,
                              admin_cert_file: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.adminKeyFile")} required>
                        <input
                          className="input mono"
                          value={tokenForm.admin_key_file}
                          placeholder="/path/to/admin.key"
                          onChange={(event) =>
                            setTokenForm((current) => ({
                              ...current,
                              admin_key_file: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.adminCaFile")} required>
                        <input
                          className="input mono"
                          value={tokenForm.admin_ca_file}
                          placeholder="/path/to/admin-ca.crt"
                          onChange={(event) =>
                            setTokenForm((current) => ({
                              ...current,
                              admin_ca_file: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.tenantId")}>
                        <input
                          className="input mono"
                          value={tokenForm.tenant_id}
                          onChange={(event) =>
                            setTokenForm((current) => ({
                              ...current,
                              tenant_id: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.nodeName")}>
                        <input
                          className="input"
                          value={tokenForm.node_name}
                          onChange={(event) =>
                            setTokenForm((current) => ({
                              ...current,
                              node_name: event.target.value,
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
                          value={tokenForm.ttl_seconds}
                          onChange={(event) =>
                            setTokenForm((current) => ({
                              ...current,
                              ttl_seconds: event.target.value,
                            }))
                          }
                        />
                      </Field>
                    </div>
                    <div className="toolbar" style={{ marginTop: 12 }}>
                      <button
                        type="submit"
                        className="btn primary"
                        disabled={busy !== null || !bridgeStatus.daemon_connected}
                      >
                        <KeyRound size={14} />
                        {t("network.createToken")}
                      </button>
                    </div>
                    {tokenResult ? (
                      <div className="result-panel">
                        <div className="result-panel-head">
                          <strong>{t("network.tokenCreated")}</strong>
                          <CopyButton text={tokenResult.token} showLabel />
                        </div>
                        <div className="inline-info">{t("network.tokenOnceWarning")}</div>
                        <div className="mono code-inline">{tokenResult.token}</div>
                        <div className="cell-sub">
                          {t("network.tokenExpires")}:{" "}
                          {formatDateTime(tokenResult.expires_at, locale)}
                        </div>
                      </div>
                    ) : null}
                  </form>
                ) : null}

                {deployTab === "install" ? (
                  <form className="deploy-form" onSubmit={(event) => void handleInstallCommand(event)}>
                    <div className="form-grid">
                      <Field label={t("network.networkId")} required>
                        <input
                          className="input mono"
                          value={installForm.network_id}
                          placeholder={networkStatus.network_id ?? "net_..."}
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              network_id: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.nodeName")} required>
                        <input
                          className="input"
                          value={installForm.node_name}
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              node_name: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.coordinationUrl")} required className="span-2">
                        <input
                          className="input mono"
                          value={installForm.coordination_url}
                          placeholder={networkStatus.server?.coordination_url ?? ""}
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              coordination_url: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.relayUrl")}>
                        <input
                          className="input mono"
                          value={installForm.relay_url}
                          placeholder={networkStatus.server?.relay_url ?? ""}
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              relay_url: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.caFile")}>
                        <input
                          className="input mono"
                          value={installForm.ca_file}
                          placeholder="/path/to/ca.crt"
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              ca_file: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.agentBinary")}>
                        <input
                          className="input mono"
                          value={installForm.agent_binary_path}
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              agent_binary_path: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.platform")}>
                        <select
                          className="select"
                          value={installForm.platform}
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              platform: event.target.value,
                            }))
                          }
                        >
                          <option value="auto">{t("network.platformAuto")}</option>
                          <option value="linux">linux</option>
                          <option value="macos">macos</option>
                          <option value="windows">windows</option>
                        </select>
                      </Field>
                      <Field
                        label={t("network.enrollmentToken")}
                        hint={t("network.tokenHint")}
                        required
                        className="span-2"
                      >
                        <input
                          type="password"
                          className="input mono"
                          value={installForm.enrollment_token}
                          autoComplete="off"
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              enrollment_token: event.target.value,
                            }))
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
                          value={installForm.service_proxies}
                          placeholder={"tcp:8080=8080\nudp:5353=127.0.0.1:5353"}
                          onChange={(event) =>
                            setInstallForm((current) => ({
                              ...current,
                              service_proxies: event.target.value,
                            }))
                          }
                        />
                      </Field>
                    </div>
                    <div className="toolbar" style={{ marginTop: 12 }}>
                      <button
                        type="submit"
                        className="btn primary"
                        disabled={busy !== null || !bridgeStatus.daemon_connected}
                      >
                        <ServerCog size={14} />
                        {t("network.generateInstall")}
                      </button>
                    </div>
                    {installResult ? (
                      <div className="result-panel">
                        <div className="result-panel-head">
                          <strong>{t("network.installGenerated")}</strong>
                          <StatusBadge tone="teal">{installResult.platform}</StatusBadge>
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
                  </form>
                ) : null}

                {deployTab === "deploy" ? (
                  <form className="deploy-form" onSubmit={(event) => void handleDeploy(event)}>
                    {hosts.length === 0 ? (
                      <div className="inline-info" style={{ marginBottom: 10 }}>
                        {t("network.noHostsHint")}
                      </div>
                    ) : null}
                    <div className="form-grid">
                      <Field label={t("network.sshHost")} required>
                        <select
                          className="select"
                          value={deployForm.host_id}
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              host_id: event.target.value,
                            }))
                          }
                        >
                          <option value="">{t("common.selectPlaceholder")}</option>
                          {hosts.map((host) => (
                            <option key={host.id} value={host.id}>
                              {host.name} ({host.username}@{host.hostname})
                            </option>
                          ))}
                        </select>
                      </Field>
                      <Field label={t("network.networkId")} required>
                        <input
                          className="input mono"
                          value={deployForm.network_id}
                          placeholder={networkStatus.network_id ?? "net_..."}
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              network_id: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.nodeName")} required>
                        <input
                          className="input"
                          value={deployForm.node_name}
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              node_name: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.coordinationUrl")} required>
                        <input
                          className="input mono"
                          value={deployForm.coordination_url}
                          placeholder={networkStatus.server?.coordination_url ?? ""}
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              coordination_url: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.relayUrl")}>
                        <input
                          className="input mono"
                          value={deployForm.relay_url}
                          placeholder={networkStatus.server?.relay_url ?? ""}
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              relay_url: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.agentBinary")} required>
                        <input
                          className="input mono"
                          value={deployForm.agent_binary_path}
                          placeholder="/path/to/skein-agent"
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              agent_binary_path: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.enrollmentToken")} required>
                        <input
                          type="password"
                          className="input mono"
                          value={deployForm.enrollment_token}
                          autoComplete="off"
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              enrollment_token: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <Field label={t("network.serviceMode")}>
                        <select
                          className="select"
                          value={deployForm.service_mode}
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              service_mode: event.target.value as NodeServiceMode,
                            }))
                          }
                        >
                          <option value="systemd_user">{t("network.systemdUser")}</option>
                          <option value="systemd_system">{t("network.systemdSystem")}</option>
                          <option value="user_process">{t("network.userProcess")}</option>
                          <option value="files_only">{t("network.filesOnly")}</option>
                        </select>
                      </Field>
                      <Field
                        label={t("network.caPem")}
                        hint={t("network.caPemHint")}
                        required
                        className="span-2"
                      >
                        <textarea
                          className="textarea mono"
                          rows={4}
                          value={deployForm.ca_cert_pem}
                          placeholder="-----BEGIN CERTIFICATE-----"
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              ca_cert_pem: event.target.value,
                            }))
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
                          value={deployForm.service_proxies}
                          placeholder={"tcp:8080=8080\nudp:5353=127.0.0.1:5353"}
                          onChange={(event) =>
                            setDeployForm((current) => ({
                              ...current,
                              service_proxies: event.target.value,
                            }))
                          }
                        />
                      </Field>
                      <div className="span-2 checkbox-row">
                        <label className="checkbox-row">
                          <input
                            type="checkbox"
                            checked={deployForm.enable_tun}
                            onChange={(event) =>
                              setDeployForm((current) => ({
                                ...current,
                                enable_tun: event.target.checked,
                              }))
                            }
                          />
                          <span>{t("network.enableTun")}</span>
                        </label>
                        <label className="checkbox-row">
                          <input
                            type="checkbox"
                            checked={deployForm.relay_only}
                            onChange={(event) =>
                              setDeployForm((current) => ({
                                ...current,
                                relay_only: event.target.checked,
                              }))
                            }
                          />
                          <span>{t("network.modeRelayOnly")}</span>
                        </label>
                        <label className="checkbox-row">
                          <input
                            type="checkbox"
                            checked={deployForm.force_install}
                            onChange={(event) =>
                              setDeployForm((current) => ({
                                ...current,
                                force_install: event.target.checked,
                              }))
                            }
                          />
                          <span>{t("network.forceInstall")}</span>
                        </label>
                      </div>
                    </div>
                    <div className="toolbar" style={{ marginTop: 12 }}>
                      <button
                        type="submit"
                        className="btn primary"
                        disabled={
                          busy !== null ||
                          !bridgeStatus.daemon_connected ||
                          !deployForm.host_id
                        }
                      >
                        <ServerCog size={14} />
                        {t("network.deploySubmit")}
                      </button>
                    </div>
                  </form>
                ) : null}
              </div>
            </section>
          </div>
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
