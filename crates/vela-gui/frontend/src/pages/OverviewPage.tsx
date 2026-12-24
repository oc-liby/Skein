import { useEffect, useMemo } from "react";
import {
  Activity,
  ArrowRight,
  Database,
  FileUp,
  KeyRound,
  ListChecks,
  Server,
  ShieldCheck,
  SquareTerminal,
  UsersRound,
} from "lucide-react";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import {
  formatDateTime,
  formatUptime,
  shortId,
  truncate,
} from "../utils/format";
import { describePayload } from "../utils/events";
import {
  EmptyState,
  JsonBlock,
  ProgressBar,
  StatusBadge,
  operationTone,
} from "../components/ui";

export function OverviewPage() {
  const { t, locale } = useI18n();
  const {
    bridgeStatus,
    health,
    versionInfo,
    diagnosis,
    hosts,
    groups,
    credentials,
    sessions,
    operations,
    eventFeed,
    navigate,
    refreshHealth,
    refreshVersion,
    refreshDiagnosis,
    refreshOperations,
  } = useAppStore();

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refreshHealth().catch(() => {});
    void refreshVersion().catch(() => {});
    void refreshDiagnosis().catch(() => {});
    void refreshOperations().catch(() => {});
  }, [
    bridgeStatus.daemon_connected,
    refreshDiagnosis,
    refreshHealth,
    refreshOperations,
    refreshVersion,
  ]);

  const derived = useMemo(() => {
    const tags = new Set<string>();
    for (const host of hosts) {
      for (const tag of host.tags) tags.add(tag.toLowerCase());
    }
    const activeSessions = sessions.filter((session) =>
      ["created", "connecting", "authenticating", "connected", "reconnecting"].includes(
        session.status,
      ),
    ).length;
    const runningOperations = operations.filter(
      (operation) =>
        operation.status === "running" || operation.status === "queued",
    ).length;
    const recentOperations = [...operations]
      .sort((left, right) => right.created_at.localeCompare(left.created_at))
      .slice(0, 5);
    const recentEvents = [...eventFeed]
      .sort((left, right) => right.seq - left.seq)
      .slice(0, 6);
    return {
      tagCount: tags.size,
      activeSessions,
      runningOperations,
      recentOperations,
      recentEvents,
    };
  }, [eventFeed, operations, sessions, hosts]);

  const logs = diagnosis?.log_summary.recent.slice(-4).reverse() ?? [];
  const vaultBackend = diagnosis?.vault.backend ?? "—";
  const daemonOnline = bridgeStatus.daemon_connected;

  return (
    <div className="page">
      <section className="overview-hero">
        <div>
          <p className="eyebrow">{t("overview.eyebrow")}</p>
          <h2>{t("overview.heroTitle")}</h2>
          <p>{t("overview.heroBody")}</p>
        </div>
        <StatusBadge
          tone={daemonOnline ? "teal" : "danger"}
          dot
          pulse={daemonOnline || bridgeStatus.state === "reconnecting"}
        >
          {daemonOnline
            ? t("overview.heroBadge")
            : t("overview.offlineHint")}
        </StatusBadge>
      </section>

      <section className="stats-grid" aria-label={t("overview.title")}>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("overview.statHosts")}</span>
            <span className="stat-icon">
              <Server size={15} />
            </span>
          </div>
          <div className="stat-value">{hosts.length}</div>
          <div className="stat-hint">
            {t("overview.statHostsHint", {
              groups: groups.length,
              tags: derived.tagCount,
            })}
          </div>
        </article>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("overview.statGroups")}</span>
            <span className="stat-icon blue">
              <UsersRound size={15} />
            </span>
          </div>
          <div className="stat-value">{groups.length}</div>
          <div className="stat-hint">{t("overview.statGroupsHint")}</div>
        </article>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("overview.statSessions")}</span>
            <span className="stat-icon violet">
              <SquareTerminal size={15} />
            </span>
          </div>
          <div className="stat-value">{derived.activeSessions}</div>
          <div className="stat-hint">
            {t("overview.statSessionsHint", { total: sessions.length })}
          </div>
        </article>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("overview.statOperations")}</span>
            <span className="stat-icon amber">
              <Activity size={15} />
            </span>
          </div>
          <div className="stat-value">{operations.length}</div>
          <div className="stat-hint">
            {t("overview.statOperationsHint", {
              running: derived.runningOperations,
            })}
          </div>
        </article>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("overview.statCredentials")}</span>
            <span className="stat-icon">
              <KeyRound size={15} />
            </span>
          </div>
          <div className="stat-value">{credentials.length}</div>
          <div className="stat-hint">{t("overview.statCredentialsHint")}</div>
        </article>
        <article className="stat-card">
          <div className="stat-top">
            <span className="stat-label">{t("overview.statEvents")}</span>
            <span className="stat-icon blue">
              <ListChecks size={15} />
            </span>
          </div>
          <div className="stat-value">
            {diagnosis?.events.retained_count ?? eventFeed.length}
          </div>
          <div className="stat-hint">
            {t("overview.statEventsHint", {
              seq: bridgeStatus.last_event_seq,
              buffered: eventFeed.length,
            })}
          </div>
        </article>
      </section>

      <section className="metric-strip" aria-label={t("overview.daemonCard")}>
        <article className="metric-card">
          <div className="metric-label">{t("overview.daemonCard")}</div>
          <div className="metric-value">
            {daemonOnline
              ? health?.status === "ok"
                ? t("status.ok")
                : t("status.degraded")
              : t("connection.offline")}
          </div>
          <div className="metric-detail">
            {health
              ? `${t("overview.pid", { pid: health.pid })} · ${formatUptime(health.uptime_s)}`
              : t("overview.offlineHint")}
          </div>
        </article>
        <article className="metric-card">
          <div className="metric-label">{t("overview.storageCard")}</div>
          <div className="metric-value">
            {versionInfo ? `v${versionInfo.version}` : health ? `v${health.version}` : "—"}
          </div>
          <div className="metric-detail">
            {versionInfo
              ? `${versionInfo.api_version} · IPC ${versionInfo.ipc_protocol_min}–${versionInfo.ipc_protocol_max}`
              : "—"}
          </div>
        </article>
        <article className="metric-card">
          <div className="metric-label">{t("settings.activeConnections")}</div>
          <div className="metric-value">{health?.active_connections ?? "—"}</div>
          <div className="metric-detail">
            {health
              ? `${t("settings.runningOperations")}: ${health.running_operations}`
              : "—"}
          </div>
        </article>
        <article className="metric-card">
          <div className="metric-label">{t("overview.connectionsCard")}</div>
          <div className="metric-value">
            {health?.storage.ok
              ? `Schema v${health.storage.schema_version}`
              : "—"}
          </div>
          <div className="metric-detail">
            {t("connection.eventSeq")} {health?.event_seq ?? bridgeStatus.last_event_seq}
          </div>
        </article>
      </section>

      <section className="card" style={{ marginBottom: 14 }}>
        <div className="card-header">
          <div>
            <h3>{t("overview.quickTitle")}</h3>
          </div>
        </div>
        <div className="card-body">
          <div className="quick-grid">
            <button
              type="button"
              className="quick-action"
              onClick={() => navigate("hosts", "new-host")}
            >
              <Server size={18} />
              {t("overview.quickNewHost")}
            </button>
            <button
              type="button"
              className="quick-action"
              onClick={() => navigate("sessions", "open-session")}
            >
              <SquareTerminal size={18} />
              {t("overview.quickNewSession")}
            </button>
            <button
              type="button"
              className="quick-action"
              onClick={() => navigate("files")}
            >
              <FileUp size={18} />
              {t("overview.quickTransfer")}
            </button>
            <button
              type="button"
              className="quick-action"
              onClick={() => navigate("settings", "diagnostics")}
            >
              <ShieldCheck size={18} />
              {t("overview.quickDiagnostics")}
            </button>
          </div>
        </div>
      </section>

      <section className="overview-grid">
        <article className="card">
          <div className="card-header">
            <div>
              <h3>{t("overview.recentOperations")}</h3>
              <p>
                {t("operations.runningCount", { count: derived.runningOperations })}
              </p>
            </div>
            <button
              type="button"
              className="btn sm ghost"
              onClick={() => navigate("operations", "operations")}
            >
              {t("common.viewAll")}
              <ArrowRight size={13} />
            </button>
          </div>
          {derived.recentOperations.length === 0 ? (
            <EmptyState
              compact
              icon={<Activity size={20} />}
              title={t("overview.noOperations")}
              description={t("operations.emptyBody")}
            />
          ) : (
            <div className="compact-list">
              {derived.recentOperations.map((operation) => (
                <button
                  key={operation.id}
                  type="button"
                  className="compact-row"
                  style={{
                    borderLeft: 0,
                    borderRight: 0,
                    borderTop: 0,
                    background: "transparent",
                    textAlign: "left",
                    cursor: "pointer",
                  }}
                  onClick={() => navigate("operations", "operations")}
                >
                  <StatusBadge tone={operationTone(operation.status)}>
                    {t(
                      `status.${operation.status}` as Parameters<typeof t>[0],
                    )}
                  </StatusBadge>
                  <div className="compact-row-main">
                    <div className="compact-row-title">
                      {operation.kind} · {shortId(operation.id)}
                    </div>
                    <div className="compact-row-sub">
                      {operation.message ??
                        formatDateTime(operation.created_at, locale)}
                    </div>
                    {operation.status === "running" &&
                    operation.progress !== null &&
                    operation.progress !== undefined ? (
                      <div style={{ marginTop: 6 }}>
                        <ProgressBar value={operation.progress} animated />
                      </div>
                    ) : null}
                  </div>
                  <span className="muted" style={{ fontSize: 10.5 }}>
                    {formatDateTime(operation.created_at, locale)}
                  </span>
                </button>
              ))}
            </div>
          )}
        </article>

        <article className="card">
          <div className="card-header">
            <div>
              <h3>{t("overview.recentEvents")}</h3>
              <p>{t("events.desc")}</p>
            </div>
            <button
              type="button"
              className="btn sm ghost"
              onClick={() => navigate("operations", "events")}
            >
              {t("common.viewAll")}
              <ArrowRight size={13} />
            </button>
          </div>
          {derived.recentEvents.length === 0 ? (
            <EmptyState
              compact
              icon={<ListChecks size={20} />}
              title={t("overview.noEvents")}
              description={t("events.desc")}
            />
          ) : (
            <div className="compact-list">
              {derived.recentEvents.map((event) => (
                <div key={event.id} className="compact-row">
                  <span className="badge badge-neutral mono">
                    #{event.seq}
                  </span>
                  <div className="compact-row-main">
                    <div className="compact-row-title mono">{event.topic}</div>
                    <div className="compact-row-sub">
                      {describePayload(event.payload, 96)}
                    </div>
                  </div>
                  <span className="muted" style={{ fontSize: 10.5 }}>
                    {formatDateTime(event.ts, locale)}
                  </span>
                </div>
              ))}
            </div>
          )}
        </article>
      </section>

      <section className="overview-grid" style={{ marginBottom: 0 }}>
        <article className="card">
          <div className="card-header">
            <div>
              <h3>{t("overview.security")}</h3>
              <p>{t("overview.securityBody")}</p>
            </div>
            <ShieldCheck size={18} className="muted" />
          </div>
          <div className="card-body">
            <dl className="kv-grid">
              <div className="kv-item">
                <dt>{t("overview.vault")}</dt>
                <dd className="row wrap">
                  <StatusBadge
                    tone={diagnosis?.vault.available ? "success" : "warning"}
                    dot
                  >
                    {diagnosis?.vault.available
                      ? t("credentials.available")
                      : t("credentials.unavailable")}
                  </StatusBadge>
                  <span className="mono" style={{ fontSize: 10.5 }}>
                    {vaultBackend}
                  </span>
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("overview.database")}</dt>
                <dd>
                  {diagnosis?.database.ok ? (
                    <StatusBadge tone="success">
                      Schema v{diagnosis.database.schema_version} ·{" "}
                      {diagnosis.database.journal_mode}
                    </StatusBadge>
                  ) : (
                    <StatusBadge tone="danger">{t("common.unknown")}</StatusBadge>
                  )}
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("overview.retention")}</dt>
                <dd>
                  {diagnosis
                    ? `${diagnosis.events.retention_max_rows} rows · ${diagnosis.events.retention_max_age_hours}h`
                    : "—"}
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("overview.recentLogs")}</dt>
                <dd>
                  {diagnosis
                    ? `${diagnosis.log_summary.captured_entries} captured · ${diagnosis.log_summary.error_count} err · ${diagnosis.log_summary.warn_count} warn`
                    : "—"}
                </dd>
              </div>
            </dl>
            {diagnosis ? (
              <div style={{ marginTop: 12 }}>
                <details>
                  <summary className="muted" style={{ cursor: "pointer", fontSize: 11.5 }}>
                    {t("settings.capabilities")}
                  </summary>
                  <div style={{ marginTop: 9 }}>
                    <div className="capability-list">
                      {diagnosis.capabilities.map((capability) => (
                        <span key={capability} className="badge badge-neutral mono">
                          {capability}
                        </span>
                      ))}
                    </div>
                    <div style={{ marginTop: 10 }}>
                      <JsonBlock
                        value={{
                          product: diagnosis.product,
                          version: diagnosis.version,
                          db: diagnosis.database,
                          event: diagnosis.events,
                        }}
                        maxHeight={180}
                      />
                    </div>
                  </div>
                </details>
              </div>
            ) : null}
          </div>
        </article>

        <article className="card">
          <div className="card-header">
            <div>
              <h3>{t("overview.recentLogs")}</h3>
              <p>{t("settings.diagnosticDesc")}</p>
            </div>
            <Database size={18} className="muted" />
          </div>
          {logs.length === 0 ? (
            <EmptyState
              compact
              icon={<Database size={20} />}
              title={t("settings.noLogs")}
            />
          ) : (
            <div className="compact-list">
              {logs.map((entry, index) => (
                <div key={`${entry.ts}-${index}`} className="compact-row">
                  <span
                    className={`log-level ${
                      entry.level === "error"
                        ? "error"
                        : entry.level === "warn"
                          ? "warn"
                          : ""
                    }`}
                    style={{ width: 44 }}
                  >
                    {entry.level}
                  </span>
                  <div className="compact-row-main">
                    <div className="compact-row-title mono" style={{ fontSize: 10.5 }}>
                      {truncate(entry.message, 110)}
                    </div>
                    <div className="compact-row-sub">
                      {entry.target} · {formatDateTime(entry.ts, locale)}
                    </div>
                  </div>
                </div>
              ))}
            </div>
          )}
        </article>
      </section>
    </div>
  );
}
