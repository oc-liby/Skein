import { useEffect, useMemo, useState, type FormEvent } from "react";
import {
  Activity,
  ArrowLeftRight,
  Cable,
  CirclePlay,
  Pencil,
  Plus,
  RefreshCw,
  Server,
  Square,
  Trash2,
} from "lucide-react";
import { errorMessage } from "../api/client";
import { daemonApi } from "../api/daemon";
import type {
  ForwardCreate,
  ForwardPatch,
  ForwardTrafficHistory,
  ForwardView,
  NetworkNode,
  ServiceCreate,
  ServicePatch,
  ServiceSpec,
  ServiceTargetBinding,
  TargetPolicy,
} from "../api/types";
import {
  ConfirmDialog,
  EmptyState,
  Field,
  InlineError,
  Modal,
  StatusBadge,
  statusTone,
} from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import {
  formatBytes,
  formatDateTime,
  formatNumber,
  shortId,
} from "../utils/format";
import { newIdempotencyKey } from "../utils/ids";
import { formatServiceTarget } from "../utils/serviceProxy";
import {
  serviceProxyEventSummary,
  sortServiceProxyStatuses,
} from "../utils/serviceProxyState";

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

function parseList(value: string): string[] {
  return value
    .split(/[\n,]/)
    .map((item) => item.trim())
    .filter(Boolean);
}

function parsePorts(value: string): number[] {
  return parseList(value)
    .map((item) => Number(item))
    .filter((item) => Number.isInteger(item) && item > 0 && item <= 65535);
}

function policyToText(policy?: TargetPolicy | null) {
  return {
    allowedCidrs: (policy?.allowed_cidrs ?? []).join("\n"),
    deniedCidrs: (policy?.denied_cidrs ?? []).join("\n"),
    allowedPorts: (policy?.allowed_ports ?? []).join(", "),
    deniedPorts: (policy?.denied_ports ?? []).join(", "),
  };
}

export function ForwardPage() {
  const { t, locale } = useI18n();
  const {
    bridgeStatus,
    networkStatus,
    services,
    forwards,
    forwardSeq,
    serviceProxies,
    eventFeed,
    refreshNetwork,
    refreshServices,
    refreshForwards,
    showToast,
  } = useAppStore();
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [serviceDialog, setServiceDialog] = useState<ServiceSpec | "create" | null>(null);
  const [forwardDialog, setForwardDialog] = useState<ForwardView | "create" | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<
    | { kind: "service"; service: ServiceSpec }
    | { kind: "forward"; forward: ForwardView }
    | null
  >(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [history, setHistory] = useState<ForwardTrafficHistory | null>(null);
  const [historyForwardId, setHistoryForwardId] = useState("");
  const [historyError, setHistoryError] = useState<string | null>(null);

  const refresh = async (manual = false) => {
    if (!bridgeStatus.daemon_connected) return;
    if (manual) setLoading(true);
    setError(null);
    try {
      await Promise.all([refreshNetwork(), refreshServices(), refreshForwards()]);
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
      void Promise.allSettled([refreshForwards(), refreshNetwork()]);
    }, 2_000);
    return () => window.clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bridgeStatus.daemon_connected]);

  const refreshHistory = async (forwardId = historyForwardId) => {
    if (!bridgeStatus.daemon_connected) return;
    try {
      const result = await daemonApi.forwardTrafficHistory({
        ...(forwardId ? { forward_id: forwardId } : {}),
        limit: 120,
      });
      setHistory(result);
      setHistoryError(null);
    } catch (cause) {
      setHistoryError(errorMessage(cause));
    }
  };

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refreshHistory();
    const timer = window.setInterval(() => {
      void refreshHistory();
    }, 5_000);
    return () => window.clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bridgeStatus.daemon_connected, historyForwardId, forwards.length]);

  const serviceName = useMemo(() => {
    const map = new Map<string, string>();
    for (const service of services) map.set(service.id, service.name);
    return map;
  }, [services]);

  const forwardName = useMemo(() => {
    const map = new Map<string, string>();
    for (const forward of forwards) map.set(forward.id, forward.name);
    return map;
  }, [forwards]);

  const summary = useMemo(() => {
    const active = forwards.filter((item) => item.status === "active").length;
    const degraded = forwards.filter(
      (item) => item.status === "degraded" || item.status === "failed",
    ).length;
    const stopped = forwards.filter((item) => item.status === "stopped").length;
    const connections = forwards.reduce(
      (total, item) => total + item.stats.connections_active,
      0,
    );
    const bytes = forwards.reduce(
      (total, item) =>
        total + item.stats.bytes_sent + item.stats.bytes_received,
      0,
    );
    return { active, degraded, stopped, connections, bytes };
  }, [forwards]);

  const forwardEvents = useMemo(
    () =>
      [...eventFeed]
        .filter(
          (event) =>
            event.topic.startsWith("forward.") ||
            event.topic.startsWith("service."),
        )
        .sort((left, right) => right.seq - left.seq)
        .slice(0, 30),
    [eventFeed],
  );

  const proxyStatuses = useMemo(
    () => sortServiceProxyStatuses(serviceProxies),
    [serviceProxies],
  );

  const nodes: NetworkNode[] = networkStatus?.nodes ?? [];
  const networkReady =
    networkStatus?.runtime === "connected" &&
    Boolean(networkStatus?.virtual_interface.present);

  const handleForwardAction = async (
    forward: ForwardView,
    action: "start" | "stop",
  ) => {
    setBusy(`${action}-${forward.id}`);
    try {
      const options = {
        idempotency_key: newIdempotencyKey(`gui-forward-${action}`),
      };
      if (action === "start") {
        await daemonApi.forwardStart(forward.id, options);
      } else {
        await daemonApi.forwardStop(forward.id, options);
      }
      await Promise.all([refreshForwards(), refreshNetwork()]);
      showToast({
        tone: "success",
        title: action === "start" ? t("forward.startedToast") : t("forward.stoppedToast"),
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

  const handleConfirmDelete = async () => {
    if (!deleteTarget) return;
    setBusy("delete");
    setDeleteError(null);
    try {
      if (deleteTarget.kind === "service") {
        await daemonApi.serviceDelete(
          deleteTarget.service.id,
          deleteTarget.service.revision,
          { idempotency_key: newIdempotencyKey("gui-service-delete") },
        );
        await refreshServices();
        showToast({ tone: "success", title: t("forward.serviceDeletedToast") });
      } else {
        await daemonApi.forwardDelete(
          deleteTarget.forward.id,
          deleteTarget.forward.revision,
          { idempotency_key: newIdempotencyKey("gui-forward-delete") },
        );
        await Promise.all([refreshForwards(), refreshNetwork()]);
        showToast({ tone: "success", title: t("forward.deletedToast") });
      }
      setDeleteTarget(null);
    } catch (cause) {
      setDeleteError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="page">
      <div className="page-head">
        <div>
          <h2>{t("forward.title")}</h2>
          <p>{t("forward.desc")}</p>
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
          <button
            type="button"
            className="btn secondary"
            onClick={() => setServiceDialog("create")}
            disabled={!bridgeStatus.daemon_connected}
          >
            <Plus size={14} />
            {t("forward.createService")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={() => setForwardDialog("create")}
            disabled={!bridgeStatus.daemon_connected || services.length === 0}
          >
            <Plus size={14} />
            {t("forward.createForward")}
          </button>
        </div>
      </div>

      {error ? <InlineError message={error} onRetry={() => void refresh(true)} /> : null}
      {!networkReady ? (
        <div className="inline-info" style={{ marginBottom: 12 }}>
          {t("forward.networkHint")}
        </div>
      ) : null}

      <section className="stats-grid" aria-label={t("forward.title")}>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("forward.summaryActive")}</span>
            <span className="stat-icon">
              <Activity size={15} />
            </span>
          </div>
          <div className="stat-value">{summary.active}</div>
          <div className="stat-hint">
            {t("forward.summaryStopped", { count: summary.stopped })}
          </div>
        </article>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("forward.summaryDegraded")}</span>
            <span className="stat-icon amber">
              <Cable size={15} />
            </span>
          </div>
          <div className="stat-value">{summary.degraded}</div>
          <div className="stat-hint">{t("forward.degradedHint")}</div>
        </article>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("forward.services")}</span>
            <span className="stat-icon blue">
              <Server size={15} />
            </span>
          </div>
          <div className="stat-value">{services.length}</div>
          <div className="stat-hint">{t("forward.servicesHint")}</div>
        </article>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("forward.summaryConnections")}</span>
            <span className="stat-icon violet">
              <ArrowLeftRight size={15} />
            </span>
          </div>
          <div className="stat-value">{summary.connections}</div>
          <div className="stat-hint">
            {t("forward.summaryBytes", { bytes: formatBytes(summary.bytes) })}
          </div>
        </article>
      </section>

      <section className="card" style={{ marginBottom: 14 }}>
        <div className="card-header">
          <div>
            <h3>{t("forward.services")}</h3>
            <p>{t("forward.servicesDesc")}</p>
          </div>
          <StatusBadge tone="teal">{services.length}</StatusBadge>
        </div>
        {services.length === 0 ? (
          <EmptyState
            compact
            icon={<Server size={20} />}
            title={t("forward.noServices")}
            description={t("forward.noServicesDesc")}
          />
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>{t("common.name")}</th>
                  <th>{t("forward.protocol")}</th>
                  <th>{t("forward.target")}</th>
                  <th>{t("forward.node")}</th>
                  <th>{t("forward.policy")}</th>
                  <th>{t("common.revision")}</th>
                  <th>{t("common.actions")}</th>
                </tr>
              </thead>
              <tbody>
                {services.map((service) => (
                  <tr key={service.id}>
                    <td>
                      <div className="cell-main">{service.name}</div>
                      <div className="cell-sub mono">{shortId(service.id, 10)}</div>
                    </td>
                    <td>
                      <StatusBadge tone="neutral">{service.protocol}</StatusBadge>
                    </td>
                    <td className="mono">
                      <div>
                        {service.remote_virtual_ip}:{service.remote_port}
                      </div>
                      {service.target_binding?.mode === "loopback_proxy" ? (
                        <div className="cell-sub">
                          {t("forward.loopbackProxyShort", {
                            port: service.target_binding.loopback_port,
                          })}
                        </div>
                      ) : null}
                    </td>
                    <td>
                      <div className="mono">{shortId(service.node_id, 10)}</div>
                      <div className="cell-sub">
                        {nodes.find((node) => node.node_id === service.node_id)?.node_name ??
                          "—"}
                      </div>
                    </td>
                    <td>
                      {service.policy.allowed_cidrs.length === 0 &&
                      service.policy.denied_cidrs.length === 0 &&
                      service.policy.allowed_ports.length === 0 &&
                      service.policy.denied_ports.length === 0 ? (
                        <span className="muted">{t("forward.policyVirtualOnly")}</span>
                      ) : (
                        <div className="metric-lines">
                          {service.policy.allowed_cidrs.length > 0 ? (
                            <span>
                              {t("forward.policyAllowed")}{" "}
                              {service.policy.allowed_cidrs.join(", ")}
                            </span>
                          ) : null}
                          {service.policy.denied_cidrs.length > 0 ? (
                            <span>
                              {t("forward.policyDenied")}{" "}
                              {service.policy.denied_cidrs.join(", ")}
                            </span>
                          ) : null}
                          {service.policy.allowed_ports.length > 0 ? (
                            <span>
                              {t("forward.allowedPorts")}:{" "}
                              {service.policy.allowed_ports.join(", ")}
                            </span>
                          ) : null}
                          {service.policy.denied_ports.length > 0 ? (
                            <span>
                              {t("forward.deniedPorts")}:{" "}
                              {service.policy.denied_ports.join(", ")}
                            </span>
                          ) : null}
                        </div>
                      )}
                    </td>
                    <td>{service.revision}</td>
                    <td>
                      <div className="row-actions">
                        <button
                          type="button"
                          className="icon-btn"
                          title={t("common.edit")}
                          onClick={() => setServiceDialog(service)}
                        >
                          <Pencil size={14} />
                        </button>
                        <button
                          type="button"
                          className="icon-btn danger"
                          title={t("common.delete")}
                          onClick={() => {
                            setDeleteError(null);
                            setDeleteTarget({ kind: "service", service });
                          }}
                        >
                          <Trash2 size={14} />
                        </button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      <section className="card" style={{ marginBottom: 14 }}>
        <div className="card-header">
          <div>
            <h3>{t("forward.forwards")}</h3>
            <p>{t("forward.forwardsDesc", { seq: forwardSeq })}</p>
          </div>
          <StatusBadge tone="teal">{forwards.length}</StatusBadge>
        </div>
        {forwards.length === 0 ? (
          <EmptyState
            compact
            icon={<ArrowLeftRight size={20} />}
            title={t("forward.noForwards")}
            description={
              services.length === 0
                ? t("forward.noServicesForForward")
                : t("forward.noForwardsDesc")
            }
          />
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>{t("common.name")}</th>
                  <th>{t("common.status")}</th>
                  <th>{t("forward.listen")}</th>
                  <th>{t("forward.target")}</th>
                  <th>{t("forward.path")}</th>
                  <th>{t("forward.connections")}</th>
                  <th>{t("forward.traffic")}</th>
                  <th>{t("common.actions")}</th>
                </tr>
              </thead>
              <tbody>
                {forwards.map((forward) => (
                  <tr key={forward.id}>
                    <td>
                      <div className="cell-main">{forward.name}</div>
                      <div className="cell-sub mono">
                        {serviceName.get(forward.service_id) ?? shortId(forward.service_id, 10)}
                      </div>
                    </td>
                    <td>
                      <StatusBadge
                        tone={statusTone(forward.status)}
                        dot
                        pulse={forward.status === "starting"}
                        title={forward.last_error?.message}
                      >
                        {t(`status.${forward.status}`)}
                      </StatusBadge>
                      {forward.last_error ? (
                        <div className="cell-sub text-danger">
                          {forward.last_error.code}
                        </div>
                      ) : null}
                    </td>
                    <td className="mono">
                      {forward.protocol}://{forward.bind_address}:{forward.local_port}
                    </td>
                    <td>
                      <div className="mono">
                        {forward.remote_virtual_ip}:{forward.remote_port}
                      </div>
                      <div className="cell-sub mono">
                        {shortId(forward.node_id, 10)}
                      </div>
                      {forward.target_binding?.mode === "loopback_proxy" ? (
                        <div className="cell-sub">
                          {t("forward.loopbackProxyShort", {
                            port: forward.target_binding.loopback_port,
                          })}
                        </div>
                      ) : null}
                    </td>
                    <td>
                      {forward.peer_path ? (
                        <StatusBadge tone={pathTone(forward.peer_path)} dot>
                          {t(`status.${forward.peer_path}`)}
                        </StatusBadge>
                      ) : (
                        <span className="muted">—</span>
                      )}
                    </td>
                    <td>
                      <div className="cell-main">
                        {forward.stats.connections_active} /{" "}
                        {forward.max_connections}
                      </div>
                      <div className="cell-sub">
                        {t("forward.totalConns")}: {forward.stats.connections_total} ·{" "}
                        {t("forward.rejectedConns")}:{" "}
                        {forward.stats.connections_rejected}
                      </div>
                    </td>
                    <td>
                      <div className="metric-lines">
                        <span>
                          ↑ {formatBytes(forward.stats.bytes_sent)} · ↓{" "}
                          {formatBytes(forward.stats.bytes_received)}
                        </span>
                        <span>
                          {t("forward.datagrams")}:{" "}
                          {formatNumber(forward.stats.datagrams_sent)} /{" "}
                          {formatNumber(forward.stats.datagrams_received)}
                        </span>
                        {forward.stats.last_connect_latency_ms != null ? (
                          <span>
                            {t("forward.latency")}:{" "}
                            {forward.stats.last_connect_latency_ms.toFixed(2)} ms
                          </span>
                        ) : null}
                        {forward.stats.last_error ? (
                          <span className="text-danger">
                            {forward.stats.last_error}
                          </span>
                        ) : null}
                      </div>
                    </td>
                    <td>
                      <div className="row-actions">
                        {forward.status !== "active" ? (
                          <button
                            type="button"
                            className="icon-btn"
                            title={t("forward.start")}
                            disabled={busy !== null}
                            onClick={() => void handleForwardAction(forward, "start")}
                          >
                            <CirclePlay size={14} />
                          </button>
                        ) : (
                          <button
                            type="button"
                            className="icon-btn"
                            title={t("forward.stop")}
                            disabled={busy !== null}
                            onClick={() => void handleForwardAction(forward, "stop")}
                          >
                            <Square size={14} />
                          </button>
                        )}
                        <button
                          type="button"
                          className="icon-btn"
                          title={t("common.edit")}
                          onClick={() => setForwardDialog(forward)}
                        >
                          <Pencil size={14} />
                        </button>
                        <button
                          type="button"
                          className="icon-btn danger"
                          title={t("common.delete")}
                          onClick={() => {
                            setDeleteError(null);
                            setDeleteTarget({ kind: "forward", forward });
                          }}
                        >
                          <Trash2 size={14} />
                        </button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      <section className="card" style={{ marginBottom: 14 }}>
        <div className="card-header">
          <div>
            <h3>{t("forward.history")}</h3>
            <p>{t("forward.historyDesc")}</p>
          </div>
          <div className="row-actions">
            <select
              value={historyForwardId}
              aria-label={t("forward.historyFilter")}
              onChange={(event) => setHistoryForwardId(event.target.value)}
            >
              <option value="">{t("forward.historyAll")}</option>
              {forwards.map((forward) => (
                <option key={forward.id} value={forward.id}>
                  {forward.name}
                </option>
              ))}
            </select>
            <button
              type="button"
              className="icon-btn"
              title={t("common.refresh")}
              onClick={() => void refreshHistory()}
            >
              <RefreshCw size={14} />
            </button>
          </div>
        </div>
        {historyError ? <InlineError message={historyError} /> : null}
        {history ? (
          <>
            <p className="muted">
              {t("forward.historyRetention", {
                rows: formatNumber(history.retention.max_rows),
                hours: history.retention.max_age_hours,
                interval: history.retention.sample_interval_s,
              })}
            </p>
            {history.truncated ? (
              <p className="muted">{t("forward.historyTruncated")}</p>
            ) : null}
            {history.items.length === 0 ? (
              <EmptyState
                compact
                icon={<Activity size={20} />}
                title={t("forward.historyEmpty")}
                description={t("forward.historyEmptyDesc")}
              />
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t("forward.historySampled")}</th>
                      <th>{t("common.name")}</th>
                      <th>{t("forward.path")}</th>
                      <th>{t("forward.historyActive")}</th>
                      <th>{t("forward.historyTotal")}</th>
                      <th>{t("forward.historyRejected")}</th>
                      <th>{t("forward.traffic")}</th>
                      <th>{t("forward.datagrams")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {[...history.items].reverse().map((sample, index) => (
                      <tr key={`${sample.forward_id}-${sample.sampled_at}-${index}`}>
                        <td className="mono">{formatDateTime(sample.sampled_at)}</td>
                        <td>{forwardName.get(sample.forward_id) ?? shortId(sample.forward_id, 12)}</td>
                        <td>
                          {sample.path ? (
                            <StatusBadge tone={pathTone(sample.path)} dot>
                              {t(`status.${sample.path}`)}
                            </StatusBadge>
                          ) : (
                            <span className="muted">—</span>
                          )}
                        </td>
                        <td>{sample.stats.connections_active}</td>
                        <td>{formatNumber(sample.stats.connections_total)}</td>
                        <td>{formatNumber(sample.stats.connections_rejected)}</td>
                        <td>
                          ↑ {formatBytes(sample.stats.bytes_sent)} · ↓{" "}
                          {formatBytes(sample.stats.bytes_received)}
                        </td>
                        <td>
                          {formatNumber(sample.stats.datagrams_sent)} /{" "}
                          {formatNumber(sample.stats.datagrams_received)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </>
        ) : historyError ? null : (
          <p className="muted">{t("common.loading")}</p>
        )}
      </section>

      <section className="card">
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
            icon={<Server size={20} />}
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
                {proxyStatuses.map((proxy) => {
                  const node = nodes.find((item) => item.node_id === proxy.node_id);
                  return (
                    <tr key={`${proxy.node_id}:${proxy.protocol}:${proxy.virtual_port}`}>
                      <td>
                        <div className="cell-main mono">
                          {proxy.protocol.toUpperCase()}:{proxy.virtual_port}
                        </div>
                        <div className="cell-sub">
                          {node?.node_name ?? shortId(proxy.node_id, 10)}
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
                        <div>
                          {proxy.connections_active} / {proxy.connections_total}
                        </div>
                        <div className="cell-sub">
                          {t("forward.proxyRejected", {
                            count: proxy.connections_rejected,
                          })}
                          {proxy.protocol === "udp"
                            ? ` · ${t("forward.proxyDatagrams", {
                                sent: proxy.datagrams_sent,
                                received: proxy.datagrams_received,
                              })}`
                            : ""}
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
                            [{proxy.last_error.code}] {proxy.last_error.message}
                          </span>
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
        )}
      </section>

      <section className="card">
        <div className="card-header">
          <div>
            <h3>{t("forward.events")}</h3>
            <p>{t("forward.eventsDesc")}</p>
          </div>
          <StatusBadge tone="teal">{forwardEvents.length}</StatusBadge>
        </div>
        {forwardEvents.length === 0 ? (
          <EmptyState compact icon={<Activity size={20} />} title={t("forward.noEvents")} />
        ) : (
          <div className="compact-list">
            {forwardEvents.map((event) => {
              const payload = event.payload as Record<string, unknown>;
              const proxySummary = serviceProxyEventSummary(event);
              const label =
                proxySummary
                  ? proxySummary.label
                  : event.topic === "forward.state"
                  ? `${String(payload.previous ?? "—")} → ${String(payload.status ?? "—")}`
                  : event.topic;
              return (
                <div className="compact-row" key={event.id}>
                  <StatusBadge tone="neutral">{event.topic}</StatusBadge>
                  <div className="compact-row-main">
                    <div className="compact-row-title mono">
                      {label}
                      {payload.forward_id ? ` · ${shortId(String(payload.forward_id), 10)}` : ""}
                      {payload.service_id ? ` · ${shortId(String(payload.service_id), 10)}` : ""}
                      {payload.id ? ` · ${shortId(String(payload.id), 10)}` : ""}
                    </div>
                    <div className="compact-row-meta">
                      {proxySummary
                        ? proxySummary.detail
                        : String(payload.reason ?? payload.name ?? t("common.none"))}
                    </div>
                  </div>
                  <span className="compact-row-time">
                    {formatDateTime(event.ts, locale)}
                  </span>
                </div>
              );
            })}
          </div>
        )}
      </section>

      {serviceDialog ? (
        <ServiceDialog
          service={serviceDialog === "create" ? null : serviceDialog}
          nodes={nodes}
          defaultNetworkId={networkStatus?.network_id ?? ""}
          onClose={() => setServiceDialog(null)}
          onSaved={async () => {
            setServiceDialog(null);
            await refreshServices();
          }}
        />
      ) : null}

      {forwardDialog ? (
        <ForwardDialog
          forward={forwardDialog === "create" ? null : forwardDialog}
          services={services}
          onClose={() => setForwardDialog(null)}
          onSaved={async () => {
            setForwardDialog(null);
            await Promise.all([refreshForwards(), refreshNetwork()]);
          }}
        />
      ) : null}

      {deleteTarget ? (
        <ConfirmDialog
          title={
            deleteTarget.kind === "service"
              ? t("forward.deleteService")
              : t("forward.deleteForward")
          }
          message={
            deleteTarget.kind === "service"
              ? t("forward.deleteServiceConfirm", {
                  name: deleteTarget.service.name,
                })
              : t("forward.deleteForwardConfirm", {
                  name: deleteTarget.forward.name,
                })
          }
          confirmLabel={t("common.delete")}
          cancelLabel={t("common.cancel")}
          busy={busy === "delete"}
          error={deleteError}
          onConfirm={() => void handleConfirmDelete()}
          onClose={() => setDeleteTarget(null)}
        />
      ) : null}
    </div>
  );
}

function ServiceDialog({
  service,
  nodes,
  defaultNetworkId,
  onClose,
  onSaved,
}: {
  service: ServiceSpec | null;
  nodes: NetworkNode[];
  defaultNetworkId: string;
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const { t } = useI18n();
  const { showToast } = useAppStore();
  const initialPolicy = policyToText(service?.policy);
  const [name, setName] = useState(service?.name ?? "");
  const [nodeId, setNodeId] = useState(service?.node_id ?? "");
  const [protocol, setProtocol] = useState<"tcp" | "udp">(service?.protocol ?? "tcp");
  const [remoteIp, setRemoteIp] = useState(service?.remote_virtual_ip ?? "");
  const [remotePort, setRemotePort] = useState(String(service?.remote_port ?? 22));
  const [targetMode, setTargetMode] = useState<"virtual_ip" | "loopback_proxy">(
    service?.target_binding?.mode ?? "virtual_ip",
  );
  const [loopbackPort, setLoopbackPort] = useState(
    String(
      service?.target_binding?.mode === "loopback_proxy"
        ? service.target_binding.loopback_port
        : service?.remote_port ?? 22,
    ),
  );
  const [allowedCidrs, setAllowedCidrs] = useState(initialPolicy.allowedCidrs);
  const [deniedCidrs, setDeniedCidrs] = useState(initialPolicy.deniedCidrs);
  const [allowedPorts, setAllowedPorts] = useState(initialPolicy.allowedPorts);
  const [deniedPorts, setDeniedPorts] = useState(initialPolicy.deniedPorts);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const policy: TargetPolicy = {
    allowed_cidrs: parseList(allowedCidrs),
    denied_cidrs: parseList(deniedCidrs),
    allowed_ports: parsePorts(allowedPorts),
    denied_ports: parsePorts(deniedPorts),
  };

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const port = Number(remotePort);
      const proxyPort = Number(loopbackPort);
      if (
        targetMode === "loopback_proxy" &&
        (!Number.isInteger(proxyPort) || proxyPort < 1 || proxyPort > 65_535)
      ) {
        setError(t("forward.loopbackPortInvalid"));
        return;
      }
      const targetBinding: ServiceTargetBinding =
        targetMode === "loopback_proxy"
          ? { mode: "loopback_proxy", loopback_port: proxyPort }
          : { mode: "virtual_ip" };
      if (service) {
        const patch: ServicePatch = {
          name: name.trim(),
          node_id: nodeId,
          protocol,
          remote_virtual_ip: remoteIp.trim(),
          remote_port: port,
          policy,
          target_binding: targetBinding,
        };
        await daemonApi.serviceUpdate(service.id, service.revision, patch, {
          idempotency_key: newIdempotencyKey("gui-service-update"),
        });
        showToast({ tone: "success", title: t("forward.serviceUpdatedToast") });
      } else {
        const input: ServiceCreate = {
          network_id: defaultNetworkId,
          name: name.trim(),
          node_id: nodeId,
          protocol,
          remote_virtual_ip: remoteIp.trim(),
          remote_port: port,
          policy,
          target_binding: targetBinding,
        };
        await daemonApi.serviceCreate(input, {
          idempotency_key: newIdempotencyKey("gui-service-create"),
        });
        showToast({ tone: "success", title: t("forward.serviceCreatedToast") });
      }
      await onSaved();
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title={
        service ? t("forward.serviceDialogEdit") : t("forward.serviceDialogCreate")
      }
      subtitle={t("forward.serviceDialogDesc")}
      size="lg"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={busy}>
            {t("common.cancel")}
          </button>
          <button
            type="submit"
            form="service-form"
            className="btn primary"
            disabled={busy}
          >
            {busy ? <span className="spinner small" /> : null}
            {t("common.save")}
          </button>
        </>
      }
    >
      <form id="service-form" onSubmit={(event) => void submit(event)}>
        {error ? <div className="inline-error">{error}</div> : null}
        <div className="form-grid">
          <Field label={t("forward.serviceName")} required>
            <input
              className="input"
              value={name}
              onChange={(event) => setName(event.target.value)}
              required
            />
          </Field>
          <Field label={t("forward.node")} required>
            <select
              className="select"
              value={nodeId}
              onChange={(event) => {
                const next = event.target.value;
                setNodeId(next);
                const node = nodes.find((item) => item.node_id === next);
                if (node?.virtual_ip) setRemoteIp(node.virtual_ip);
              }}
              required
            >
              <option value="">{t("forward.nodeSelectPlaceholder")}</option>
              {nodes
                .filter((node) => node.node_id !== nodes[0]?.node_id || nodes.length === 1)
                .map((node) => (
                  <option key={node.node_id} value={node.node_id}>
                    {node.node_name} · {node.virtual_ip ?? "—"}
                    {node.online ? "" : ` (${t("network.nodeOffline")})`}
                  </option>
                ))}
            </select>
          </Field>
          <Field label={t("forward.protocol")} required>
            <select
              className="select"
              value={protocol}
              onChange={(event) => setProtocol(event.target.value as "tcp" | "udp")}
            >
              <option value="tcp">TCP</option>
              <option value="udp">UDP</option>
            </select>
          </Field>
          <Field label={t("forward.remoteVirtualIp")} required>
            <input
              className="input mono"
              value={remoteIp}
              onChange={(event) => setRemoteIp(event.target.value)}
              placeholder="10.88.0.2"
              required
            />
          </Field>
          <Field label={t("forward.remotePort")} required>
            <input
              className="input"
              type="number"
              min={1}
              max={65535}
              value={remotePort}
              onChange={(event) => setRemotePort(event.target.value)}
              required
            />
          </Field>
          <Field label={t("forward.targetBinding")} className="span-2">
            <div className="segment-control">
              <button
                type="button"
                className={`segment-button${targetMode === "virtual_ip" ? " active" : ""}`}
                onClick={() => setTargetMode("virtual_ip")}
              >
                {t("forward.bindingVirtualIp")}
              </button>
              <button
                type="button"
                className={`segment-button${targetMode === "loopback_proxy" ? " active" : ""}`}
                onClick={() => setTargetMode("loopback_proxy")}
              >
                {t("forward.bindingLoopbackProxy")}
              </button>
            </div>
          </Field>
          {targetMode === "loopback_proxy" ? (
            <Field
              label={t("forward.loopbackPort")}
              hint={t("forward.loopbackPortHint")}
              className="span-2"
              required
            >
              <input
                className="input"
                type="number"
                min={1}
                max={65535}
                value={loopbackPort}
                onChange={(event) => setLoopbackPort(event.target.value)}
                required
              />
            </Field>
          ) : (
            <div />
          )}
          <Field
            label={t("forward.allowedCidrs")}
            hint={t("forward.cidrHint")}
            className="span-2"
          >
            <textarea
              className="textarea mono"
              rows={2}
              value={allowedCidrs}
              onChange={(event) => setAllowedCidrs(event.target.value)}
            />
          </Field>
          <Field
            label={t("forward.deniedCidrs")}
            hint={t("forward.cidrHint")}
            className="span-2"
          >
            <textarea
              className="textarea mono"
              rows={2}
              value={deniedCidrs}
              onChange={(event) => setDeniedCidrs(event.target.value)}
            />
          </Field>
          <Field label={t("forward.allowedPorts")} hint={t("forward.portHint")}>
            <input
              className="input mono"
              value={allowedPorts}
              onChange={(event) => setAllowedPorts(event.target.value)}
              placeholder="22, 443"
            />
          </Field>
          <Field label={t("forward.deniedPorts")} hint={t("forward.portHint")}>
            <input
              className="input mono"
              value={deniedPorts}
              onChange={(event) => setDeniedPorts(event.target.value)}
              placeholder="23, 445"
            />
          </Field>
        </div>
      </form>
    </Modal>
  );
}

function ForwardDialog({
  forward,
  services,
  onClose,
  onSaved,
}: {
  forward: ForwardView | null;
  services: ServiceSpec[];
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const { t } = useI18n();
  const { showToast } = useAppStore();
  const [name, setName] = useState(forward?.name ?? "");
  const [serviceId, setServiceId] = useState(
    forward?.service_id ?? services[0]?.id ?? "",
  );
  const [bindAddress, setBindAddress] = useState(forward?.bind_address ?? "127.0.0.1");
  const [localPort, setLocalPort] = useState(String(forward?.local_port ?? 2222));
  const [maxConnections, setMaxConnections] = useState(
    String(forward?.max_connections ?? 128),
  );
  const [idleTimeoutMs, setIdleTimeoutMs] = useState(
    String(forward?.idle_timeout_ms ?? 300_000),
  );
  const [allowNonLoopback, setAllowNonLoopback] = useState(
    forward?.allow_non_loopback ?? false,
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const selectedService = services.find((item) => item.id === serviceId);
  const nonLoopback =
    bindAddress.trim() !== "" &&
    bindAddress.trim() !== "::1" &&
    !bindAddress.trim().startsWith("127.");

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const port = Number(localPort);
      const maxConnectionsValue = Number(maxConnections);
      const idleTimeoutValue = Number(idleTimeoutMs);
      if (forward) {
        const patch: ForwardPatch = {
          name: name.trim(),
          service_id: serviceId,
          bind_address: bindAddress.trim(),
          local_port: port,
          max_connections: maxConnectionsValue,
          idle_timeout_ms: idleTimeoutValue,
          allow_non_loopback: allowNonLoopback,
        };
        await daemonApi.forwardUpdate(forward.id, forward.revision, patch, {
          idempotency_key: newIdempotencyKey("gui-forward-update"),
        });
        showToast({ tone: "success", title: t("forward.updatedToast") });
      } else {
        const input: ForwardCreate = {
          name: name.trim(),
          service_id: serviceId,
          bind_address: bindAddress.trim(),
          local_port: port,
          max_connections: maxConnectionsValue,
          idle_timeout_ms: idleTimeoutValue,
          allow_non_loopback: allowNonLoopback,
        };
        await daemonApi.forwardCreate(input, {
          idempotency_key: newIdempotencyKey("gui-forward-create"),
        });
        showToast({ tone: "success", title: t("forward.createdToast") });
      }
      await onSaved();
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title={forward ? t("forward.editForward") : t("forward.createForward")}
      subtitle={t("forward.forwardDialogDesc")}
      size="lg"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={busy}>
            {t("common.cancel")}
          </button>
          <button
            type="submit"
            form="forward-form"
            className="btn primary"
            disabled={busy}
          >
            {busy ? <span className="spinner small" /> : null}
            {t("common.save")}
          </button>
        </>
      }
    >
      <form id="forward-form" onSubmit={(event) => void submit(event)}>
        {error ? <div className="inline-error">{error}</div> : null}
        <div className="form-grid">
          <Field label={t("forward.forwardName")} required>
            <input
              className="input"
              value={name}
              onChange={(event) => setName(event.target.value)}
              required
            />
          </Field>
          <Field label={t("forward.service")} required>
            <select
              className="select"
              value={serviceId}
              onChange={(event) => setServiceId(event.target.value)}
              required
            >
              <option value="">{t("common.selectPlaceholder")}</option>
              {services.map((service) => (
                <option key={service.id} value={service.id}>
                  {service.name} ·{" "}
                  {formatServiceTarget(
                    service.protocol,
                    service.remote_virtual_ip,
                    service.remote_port,
                    service.target_binding,
                  )}
                </option>
              ))}
            </select>
          </Field>
          {selectedService ? (
            <div className="inline-info span-2">
              {t("forward.selectedTarget", {
                protocol: selectedService.protocol,
                target: formatServiceTarget(
                  selectedService.protocol,
                  selectedService.remote_virtual_ip,
                  selectedService.remote_port,
                  selectedService.target_binding,
                ),
                node: shortId(selectedService.node_id, 10),
              })}
            </div>
          ) : null}
          <Field label={t("forward.bindAddress")} required>
            <input
              className="input mono"
              value={bindAddress}
              onChange={(event) => setBindAddress(event.target.value)}
              required
            />
          </Field>
          <Field label={t("forward.localPort")} required>
            <input
              className="input"
              type="number"
              min={1}
              max={65535}
              value={localPort}
              onChange={(event) => setLocalPort(event.target.value)}
              required
            />
          </Field>
          <Field label={t("forward.maxConnections")}>
            <input
              className="input"
              type="number"
              min={1}
              max={4096}
              value={maxConnections}
              onChange={(event) => setMaxConnections(event.target.value)}
            />
          </Field>
          <Field label={t("forward.idleTimeoutMs")}>
            <input
              className="input"
              type="number"
              min={1000}
              max={86400000}
              value={idleTimeoutMs}
              onChange={(event) => setIdleTimeoutMs(event.target.value)}
            />
          </Field>
          <label className="checkbox-row span-2">
            <input
              type="checkbox"
              checked={allowNonLoopback}
              onChange={(event) => setAllowNonLoopback(event.target.checked)}
            />
            <span>{t("forward.allowNonLoopback")}</span>
          </label>
          {nonLoopback ? (
            <div className="inline-warning span-2">{t("forward.bindWarning")}</div>
          ) : null}
        </div>
      </form>
    </Modal>
  );
}
