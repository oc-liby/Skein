import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  Download,
  ListChecks,
  RefreshCw,
  Search,
  ShieldCheck,
  XCircle,
} from "lucide-react";
import { errorMessage, saveTextFile } from "../api/client";
import { daemonApi } from "../api/daemon";
import type {
  AuditList,
  AuditOutcome,
  AuditQuery,
  AuditRecord,
  EventEnvelope,
  Operation,
  OperationStatus,
} from "../api/types";
import {
  CopyButton,
  EmptyState,
  Field,
  InlineError,
  JsonBlock,
  Modal,
  ProgressBar,
  StatusBadge,
  Tabs,
  operationTone,
} from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import { describePayload, mergeEventFeed } from "../utils/events";
import {
  formatDateTime,
  formatDuration,
  shortId,
} from "../utils/format";

type OperationsTab = "operations" | "events" | "audit";

const OPERATION_STATUSES: OperationStatus[] = [
  "queued",
  "running",
  "succeeded",
  "failed",
  "cancelled",
  "interrupted",
];

const AUDIT_OUTCOMES: AuditOutcome[] = [
  "success",
  "failure",
  "replayed",
  "dry_run",
];

function isActive(status: OperationStatus): boolean {
  return status === "queued" || status === "running";
}

export function OperationsPage() {
  const { t, locale } = useI18n();
  const {
    operations,
    eventFeed,
    dataRevision,
    intent,
    clearIntent,
    bridgeStatus,
    refreshOperations,
    waitForOperation,
    cancelOperation,
    showToast,
  } = useAppStore();

  const [tab, setTab] = useState<OperationsTab>("operations");
  const [statusFilter, setStatusFilter] = useState<"all" | OperationStatus>("all");
  const [selectedOperationId, setSelectedOperationId] = useState<string | null>(null);
  const [busyOperationId, setBusyOperationId] = useState<string | null>(null);
  const [loadingOperations, setLoadingOperations] = useState(false);

  const [historyEvents, setHistoryEvents] = useState<EventEnvelope[]>([]);
  const [eventTopicFilter, setEventTopicFilter] = useState("");
  const [loadingEvents, setLoadingEvents] = useState(false);
  const [selectedEvent, setSelectedEvent] = useState<EventEnvelope | null>(null);

  const [method, setMethod] = useState("");
  const [resourceType, setResourceType] = useState("");
  const [resourceId, setResourceId] = useState("");
  const [outcome, setOutcome] = useState<"all" | AuditOutcome>("all");
  const [actor, setActor] = useState("");
  const [since, setSince] = useState("");
  const [until, setUntil] = useState("");
  const [limit, setLimit] = useState("50");
  const [offset, setOffset] = useState(0);
  const [auditPage, setAuditPage] = useState<AuditList | null>(null);
  const [loadingAudit, setLoadingAudit] = useState(false);
  const [auditError, setAuditError] = useState<string | null>(null);
  const [selectedAudit, setSelectedAudit] = useState<AuditRecord | null>(null);
  const [exportingAudit, setExportingAudit] = useState(false);

  useEffect(() => {
    if (intent === "events" || intent === "audit" || intent === "operations") {
      setTab(intent);
      clearIntent();
    }
  }, [clearIntent, intent]);

  const loadOperations = useCallback(async () => {
    if (!bridgeStatus.daemon_connected) return;
    setLoadingOperations(true);
    try {
      await refreshOperations();
    } catch {
      // The global connection banner already reports daemon availability.
    } finally {
      setLoadingOperations(false);
    }
  }, [bridgeStatus.daemon_connected, refreshOperations]);

  useEffect(() => {
    void loadOperations();
  }, [loadOperations]);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    const timer = window.setInterval(() => {
      void refreshOperations().catch(() => {});
    }, 8_000);
    return () => window.clearInterval(timer);
  }, [bridgeStatus.daemon_connected, refreshOperations]);

  const loadRecentEvents = useCallback(async () => {
    if (!bridgeStatus.daemon_connected) return;
    setLoadingEvents(true);
    try {
      const probe = await daemonApi.eventReplay(0, [], 1);
      if (probe.latest_seq === 0) {
        setHistoryEvents([]);
        return;
      }
      const start = Math.max(0, probe.latest_seq - 199);
      let replay = await daemonApi.eventReplay(start, [], 250);
      if (replay.resync_required) {
        replay = await daemonApi.eventReplay(0, [], 250);
      }
      setHistoryEvents(replay.events);
    } catch (error) {
      showToast({
        tone: "error",
        title: t("events.title"),
        message: errorMessage(error),
      });
    } finally {
      setLoadingEvents(false);
    }
  }, [bridgeStatus.daemon_connected, showToast, t]);

  useEffect(() => {
    if (tab === "events") {
      void loadRecentEvents();
    }
  }, [dataRevision, loadRecentEvents, tab]);

  const buildAuditQuery = useCallback(
    (nextOffset: number, override?: Partial<AuditQuery>): AuditQuery | null => {
      const parseTime = (value: string): string | null | undefined => {
        if (!value.trim()) return undefined;
        const date = new Date(value);
        if (Number.isNaN(date.getTime())) {
          setAuditError(t("audit.invalidDate"));
          return null;
        }
        return date.toISOString();
      };
      const parsedSince = parseTime(since);
      if (parsedSince === null) return null;
      const parsedUntil = parseTime(until);
      if (parsedUntil === null) return null;
      const parsedLimit = Number(limit);
      const pageLimit = Number.isInteger(parsedLimit)
        ? Math.min(5_000, Math.max(1, parsedLimit))
        : 50;
      return {
        method: method.trim() || undefined,
        resource_type: resourceType.trim() || undefined,
        resource_id: resourceId.trim() || undefined,
        outcome: outcome === "all" ? undefined : outcome,
        actor: actor.trim() || undefined,
        since: parsedSince,
        until: parsedUntil,
        limit: pageLimit,
        offset: nextOffset,
        ...override,
      };
    },
    [actor, limit, method, outcome, resourceId, resourceType, since, t, until],
  );

  const loadAudit = useCallback(
    async (nextOffset: number) => {
      if (!bridgeStatus.daemon_connected) return;
      setAuditError(null);
      const query = buildAuditQuery(nextOffset);
      if (!query) return;
      setLoadingAudit(true);
      try {
        const result = await daemonApi.auditList(query);
        setAuditPage(result);
        setOffset(nextOffset);
      } catch (error) {
        setAuditError(errorMessage(error));
      } finally {
        setLoadingAudit(false);
      }
    },
    [bridgeStatus.daemon_connected, buildAuditQuery],
  );

  useEffect(() => {
    if (tab === "audit" && auditPage === null) {
      void loadAudit(0);
    }
    // Only initial load is automatic; further searches are explicit.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab]);

  const filteredOperations = useMemo(() => {
    const sorted = [...operations].sort((left, right) =>
      right.created_at.localeCompare(left.created_at),
    );
    return statusFilter === "all"
      ? sorted
      : sorted.filter((operation) => operation.status === statusFilter);
  }, [operations, statusFilter]);

  const selectedOperation =
    operations.find((operation) => operation.id === selectedOperationId) ?? null;

  const mergedEvents = useMemo(() => {
    const merged = mergeEventFeed(historyEvents, eventFeed, 500);
    const query = eventTopicFilter.trim().toLowerCase();
    const filtered = query
      ? merged.filter((event) => event.topic.toLowerCase().includes(query))
      : merged;
    return filtered.reverse();
  }, [eventFeed, eventTopicFilter, historyEvents]);

  const handleWait = async (operation: Operation) => {
    setBusyOperationId(operation.id);
    const updated = await waitForOperation(operation.id, 10_000);
    if (updated && isActive(updated.status)) {
      showToast({ tone: "info", title: t("operations.waitTimedOut") });
    }
    setBusyOperationId(null);
  };

  const handleCancel = async (operation: Operation) => {
    setBusyOperationId(operation.id);
    await cancelOperation(operation.id);
    setBusyOperationId(null);
  };

  const handleExportAudit = async () => {
    setExportingAudit(true);
    setAuditError(null);
    try {
      const fixedUntil = until.trim()
        ? undefined
        : new Date().toISOString();
      let nextOffset = 0;
      const records: AuditRecord[] = [];
      for (let page = 0; page < 10; page += 1) {
        const query = buildAuditQuery(nextOffset, {
          limit: 1_000,
          offset: nextOffset,
          ...(fixedUntil ? { until: fixedUntil } : {}),
        });
        if (!query) break;
        const result = await daemonApi.auditExport(query);
        records.push(...result.items);
        nextOffset += result.items.length;
        if (result.items.length === 0 || nextOffset >= result.total) break;
      }
      const text = records.map((record) => JSON.stringify(record)).join("\n");
      const date = new Date().toISOString().slice(0, 10);
      const savedPath = await saveTextFile(
        `skein-audit-${date}.ndjson`,
        text ? `${text}\n` : "",
        "application/x-ndjson;charset=utf-8",
      );
      showToast({
        tone: "success",
        title: t("audit.exported"),
        message: `${records.length} records · ${savedPath}`,
      });
    } catch (error) {
      setAuditError(errorMessage(error));
      showToast({
        tone: "error",
        title: t("common.error"),
        message: errorMessage(error),
      });
    } finally {
      setExportingAudit(false);
    }
  };

  return (
    <div className="page">
      <div className="page-head">
        <div>
          <h2>{t("operations.title")}</h2>
          <p>{t("operations.desc")}</p>
        </div>
        <button
          type="button"
          className="btn secondary"
          onClick={() => {
            if (tab === "operations") void loadOperations();
            else if (tab === "events") void loadRecentEvents();
            else void loadAudit(offset);
          }}
        >
          <RefreshCw size={14} />
          {t("common.refresh")}
        </button>
      </div>

      <Tabs
        className="operations-page-tabs"
        active={tab}
        onChange={(next) => setTab(next as OperationsTab)}
        items={[
          { id: "operations", label: t("operations.tabOperations"), count: operations.length },
          { id: "events", label: t("operations.tabEvents"), count: mergedEvents.length },
          { id: "audit", label: t("operations.tabAudit"), count: auditPage?.total },
        ]}
      />

      {tab === "operations" ? (
        <section className="card">
          <div className="filter-bar">
            <Field label={t("operations.statusFilter")}>
              <select
                className="select"
                value={statusFilter}
                onChange={(event) =>
                  setStatusFilter(event.target.value as "all" | OperationStatus)
                }
              >
                <option value="all">{t("common.all")}</option>
                {OPERATION_STATUSES.map((status) => (
                  <option key={status} value={status}>
                    {t(`status.${status}` as Parameters<typeof t>[0])}
                  </option>
                ))}
              </select>
            </Field>
            <StatusBadge tone="info">
              {t("operations.runningCount", {
                count: operations.filter((operation) => isActive(operation.status)).length,
              })}
            </StatusBadge>
            {loadingOperations ? <span className="spinner" /> : null}
          </div>
          {filteredOperations.length === 0 ? (
            <EmptyState
              icon={<Activity size={22} />}
              title={t("operations.emptyTitle")}
              description={t("operations.emptyBody")}
            />
          ) : (
            <div style={{ overflowX: "auto" }}>
              <table className="data-table">
                <thead>
                  <tr>
                    <th>{t("common.status")}</th>
                    <th>{t("operations.kind")}</th>
                    <th>{t("operations.id")}</th>
                    <th>{t("operations.progress")}</th>
                    <th>{t("operations.message")}</th>
                    <th>{t("common.created")}</th>
                    <th>{t("common.actions")}</th>
                  </tr>
                </thead>
                <tbody>
                  {filteredOperations.map((operation) => (
                    <tr
                      key={operation.id}
                      className="clickable"
                      onClick={() => setSelectedOperationId(operation.id)}
                    >
                      <td>
                        <StatusBadge
                          tone={operationTone(operation.status)}
                          dot
                          pulse={isActive(operation.status)}
                        >
                          {t(
                            `status.${operation.status}` as Parameters<typeof t>[0],
                          )}
                        </StatusBadge>
                      </td>
                      <td className="mono" style={{ fontSize: 11 }}>
                        {operation.kind}
                      </td>
                      <td className="mono" style={{ fontSize: 10.5 }}>
                        {shortId(operation.id, 10)}
                      </td>
                      <td style={{ minWidth: 110 }}>
                        {isActive(operation.status) || operation.progress !== null ? (
                          <div className="row">
                            <div style={{ width: 72 }}>
                              <ProgressBar
                                value={operation.progress ?? 0}
                                animated={isActive(operation.status)}
                              />
                            </div>
                            <span className="mono" style={{ fontSize: 10 }}>
                              {Math.round((operation.progress ?? 0) * 100)}%
                            </span>
                          </div>
                        ) : (
                          <span className="muted">—</span>
                        )}
                      </td>
                      <td style={{ maxWidth: 220 }}>
                        <span className="truncate" style={{ display: "block" }}>
                          {operation.message ?? "—"}
                        </span>
                      </td>
                      <td style={{ whiteSpace: "nowrap", fontSize: 10.5 }}>
                        {formatDateTime(operation.created_at, locale)}
                      </td>
                      <td onClick={(event) => event.stopPropagation()}>
                        {isActive(operation.status) ? (
                          <button
                            type="button"
                            className="btn sm ghost"
                            disabled={busyOperationId === operation.id}
                            onClick={() => void handleCancel(operation)}
                          >
                            <XCircle size={12} />
                            {t("common.cancel")}
                          </button>
                        ) : (
                          <button
                            type="button"
                            className="btn sm ghost"
                            onClick={() => setSelectedOperationId(operation.id)}
                          >
                            {t("common.details")}
                          </button>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>
      ) : null}

      {tab === "events" ? (
        <section className="card">
          <div className="filter-bar">
            <Field label={t("events.topicFilter")} className="w-full">
              <div className="search-box">
                <Search size={14} />
                <input
                  className="input"
                  value={eventTopicFilter}
                  onChange={(event) => setEventTopicFilter(event.target.value)}
                  placeholder="host.*, session.status, operation.*"
                />
              </div>
            </Field>
            <button
              type="button"
              className="btn secondary"
              onClick={() => void loadRecentEvents()}
              disabled={loadingEvents}
            >
              {loadingEvents ? <span className="spinner small" /> : <RefreshCw size={14} />}
              {t("events.loadRecent")}
            </button>
            <StatusBadge
              tone={bridgeStatus.event_stream_connected ? "success" : "warning"}
              dot
              pulse={bridgeStatus.event_stream_connected}
            >
              {t("events.live")}
            </StatusBadge>
          </div>
          <div className="inline-info" style={{ margin: 12 }}>
            {t("events.desc")}
          </div>
          {mergedEvents.length === 0 ? (
            <EmptyState
              icon={<ListChecks size={22} />}
              title={t("events.empty")}
              description={t("events.desc")}
            />
          ) : (
            <div style={{ maxHeight: 560, overflowY: "auto" }}>
              <div
                style={{
                  display: "grid",
                  gridTemplateColumns:
                    "66px 126px minmax(130px,0.9fr) minmax(100px,0.7fr) minmax(160px,1.4fr)",
                  gap: 10,
                  padding: "8px 12px",
                  borderBottom: "1px solid var(--border)",
                  background: "var(--surface-2)",
                  color: "var(--text-muted)",
                  fontSize: 10.5,
                  fontWeight: 700,
                }}
              >
                <span>{t("events.seq")}</span>
                <span>{t("events.ts")}</span>
                <span>{t("events.topic")}</span>
                <span>{t("events.resource")}</span>
                <span>{t("events.payload")}</span>
              </div>
              {mergedEvents.map((event) => (
                <div
                  key={event.id}
                  className="event-row"
                  role="button"
                  tabIndex={0}
                  onClick={() => setSelectedEvent(event)}
                  onKeyDown={(keyEvent) => {
                    if (keyEvent.key === "Enter" || keyEvent.key === " ") {
                      keyEvent.preventDefault();
                      setSelectedEvent(event);
                    }
                  }}
                >
                  <span className="mono muted">#{event.seq}</span>
                  <span className="muted" style={{ fontSize: 10.5 }}>
                    {formatDateTime(event.ts, locale)}
                  </span>
                  <span className="event-topic">{event.topic}</span>
                  <span className="mono truncate" style={{ fontSize: 10.5 }}>
                    {event.resource_id ? shortId(event.resource_id, 8) : "—"}
                  </span>
                  <span className="muted truncate event-payload-cell" style={{ fontSize: 10.5 }}>
                    {describePayload(event.payload, 96)}
                  </span>
                </div>
              ))}
            </div>
          )}
        </section>
      ) : null}

      {tab === "audit" ? (
        <section className="card">
          <div className="filter-bar">
            <Field label={t("audit.method")}>
              <input
                className="input mono"
                value={method}
                onChange={(event) => setMethod(event.target.value)}
                placeholder="host.create"
              />
            </Field>
            <Field label={t("audit.resourceType")}>
              <input
                className="input"
                value={resourceType}
                onChange={(event) => setResourceType(event.target.value)}
                placeholder="host"
              />
            </Field>
            <Field label={t("audit.resourceId")}>
              <input
                className="input mono"
                value={resourceId}
                onChange={(event) => setResourceId(event.target.value)}
                placeholder="host_…"
              />
            </Field>
            <Field label={t("audit.outcome")}>
              <select
                className="select"
                value={outcome}
                onChange={(event) =>
                  setOutcome(event.target.value as "all" | AuditOutcome)
                }
              >
                <option value="all">{t("common.all")}</option>
                {AUDIT_OUTCOMES.map((item) => (
                  <option key={item} value={item}>
                    {t(`outcome.${item}` as Parameters<typeof t>[0])}
                  </option>
                ))}
              </select>
            </Field>
            <Field label={t("audit.actor")}>
              <input
                className="input"
                value={actor}
                onChange={(event) => setActor(event.target.value)}
                placeholder="skein-cli"
              />
            </Field>
            <Field label={t("audit.since")}>
              <input
                className="input"
                type="datetime-local"
                value={since}
                onChange={(event) => setSince(event.target.value)}
              />
            </Field>
            <Field label={t("audit.until")}>
              <input
                className="input"
                type="datetime-local"
                value={until}
                onChange={(event) => setUntil(event.target.value)}
              />
            </Field>
            <Field label={t("audit.limit")}>
              <input
                className="input"
                type="number"
                min={1}
                max={5000}
                value={limit}
                onChange={(event) => setLimit(event.target.value)}
                style={{ width: 92 }}
              />
            </Field>
            <button
              type="button"
              className="btn primary"
              onClick={() => void loadAudit(0)}
              disabled={loadingAudit}
            >
              {loadingAudit ? <span className="spinner small" /> : <Search size={14} />}
              {t("audit.search")}
            </button>
            <button
              type="button"
              className="btn secondary"
              onClick={() => void handleExportAudit()}
              disabled={exportingAudit || !bridgeStatus.daemon_connected}
            >
              {exportingAudit ? <span className="spinner small" /> : <Download size={14} />}
              {t("audit.exportNdjson")}
            </button>
          </div>
          {auditError ? (
            <div style={{ padding: 12 }}>
              <InlineError message={auditError} />
            </div>
          ) : null}
          {!auditPage || auditPage.items.length === 0 ? (
            <EmptyState
              icon={<ShieldCheck size={22} />}
              title={t("audit.empty")}
              description={t("audit.desc")}
            />
          ) : (
            <>
              <div style={{ overflowX: "auto" }}>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t("common.time")}</th>
                      <th>{t("audit.actor")}</th>
                      <th>{t("audit.method")}</th>
                      <th>{t("common.resource")}</th>
                      <th>{t("audit.outcome")}</th>
                      <th>{t("audit.errorCode")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {auditPage.items.map((record) => (
                      <tr
                        key={record.id}
                        className="clickable"
                        onClick={() => setSelectedAudit(record)}
                      >
                        <td style={{ whiteSpace: "nowrap", fontSize: 10.5 }}>
                          {formatDateTime(record.ts, locale)}
                        </td>
                        <td className="mono" style={{ fontSize: 10.5 }}>
                          {record.actor}
                        </td>
                        <td className="mono" style={{ fontSize: 10.5 }}>
                          {record.method}
                        </td>
                        <td>
                          <div>{record.resource_type ?? "—"}</div>
                          {record.resource_id ? (
                            <div className="muted mono" style={{ fontSize: 9.5 }}>
                              {shortId(record.resource_id, 8)}
                            </div>
                          ) : null}
                        </td>
                        <td>
                          <StatusBadge
                            tone={
                              record.outcome === "failure"
                                ? "danger"
                                : record.outcome === "success"
                                  ? "success"
                                  : record.outcome === "replayed"
                                    ? "warning"
                                    : "neutral"
                            }
                          >
                            {t(
                              `outcome.${record.outcome}` as Parameters<typeof t>[0],
                            )}
                          </StatusBadge>
                        </td>
                        <td className="mono text-danger" style={{ fontSize: 10.5 }}>
                          {record.error_code ?? "—"}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              <div className="pagination">
                <span>{t("audit.total", { total: auditPage.total })}</span>
                <span>
                  {t("audit.page", {
                    page: Math.floor(auditPage.offset / auditPage.limit) + 1,
                  })}
                </span>
                <button
                  type="button"
                  className="btn sm secondary"
                  disabled={auditPage.offset === 0 || loadingAudit}
                  onClick={() =>
                    void loadAudit(Math.max(0, auditPage.offset - auditPage.limit))
                  }
                >
                  {t("common.previous")}
                </button>
                <button
                  type="button"
                  className="btn sm secondary"
                  disabled={
                    auditPage.offset + auditPage.items.length >= auditPage.total ||
                    loadingAudit
                  }
                  onClick={() =>
                    void loadAudit(auditPage.offset + auditPage.limit)
                  }
                >
                  {t("common.next")}
                </button>
              </div>
            </>
          )}
        </section>
      ) : null}

      {selectedOperation ? (
        <Modal
          title={t("operations.detailTitle")}
          subtitle={`${selectedOperation.kind} · ${selectedOperation.id}`}
          size="lg"
          onClose={() => setSelectedOperationId(null)}
          footer={
            <>
              {isActive(selectedOperation.status) ? (
                <>
                  <button
                    type="button"
                    className="btn secondary"
                    onClick={() => void handleWait(selectedOperation)}
                    disabled={busyOperationId === selectedOperation.id}
                  >
                    {t("operations.wait")}
                  </button>
                  <button
                    type="button"
                    className="btn danger"
                    onClick={() => void handleCancel(selectedOperation)}
                    disabled={busyOperationId === selectedOperation.id}
                  >
                    {busyOperationId === selectedOperation.id ? (
                      <span className="spinner small" />
                    ) : (
                      <XCircle size={14} />
                    )}
                    {t("operations.cancel")}
                  </button>
                </>
              ) : null}
              <button
                type="button"
                className="btn secondary"
                onClick={() => setSelectedOperationId(null)}
              >
                {t("common.close")}
              </button>
            </>
          }
        >
          <div className="stack">
            <dl className="kv-grid">
              <div className="kv-item">
                <dt>{t("common.status")}</dt>
                <dd>
                  <StatusBadge
                    tone={operationTone(selectedOperation.status)}
                    dot
                    pulse={isActive(selectedOperation.status)}
                  >
                    {t(
                      `status.${selectedOperation.status}` as Parameters<typeof t>[0],
                    )}
                  </StatusBadge>
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("operations.id")}</dt>
                <dd className="row">
                  <span className="mono" style={{ fontSize: 10.5 }}>
                    {selectedOperation.id}
                  </span>
                  <CopyButton text={selectedOperation.id} />
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("operations.kind")}</dt>
                <dd className="mono">{selectedOperation.kind}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("operations.resourceId")}</dt>
                <dd className="mono" style={{ fontSize: 10.5 }}>
                  {selectedOperation.resource_id ?? "—"}
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("operations.message")}</dt>
                <dd>{selectedOperation.message ?? "—"}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("operations.progress")}</dt>
                <dd>
                  {Math.round((selectedOperation.progress ?? 0) * 100)}%
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("common.created")}</dt>
                <dd>{formatDateTime(selectedOperation.created_at, locale)}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("operations.startedAt")}</dt>
                <dd>{formatDateTime(selectedOperation.started_at, locale)}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("operations.finishedAt")}</dt>
                <dd>{formatDateTime(selectedOperation.finished_at, locale)}</dd>
              </div>
              {selectedOperation.started_at && selectedOperation.finished_at ? (
                <div className="kv-item">
                  <dt>{t("common.duration")}</dt>
                  <dd>
                    {formatDuration(
                      new Date(selectedOperation.finished_at).getTime() -
                        new Date(selectedOperation.started_at).getTime(),
                    )}
                  </dd>
                </div>
              ) : null}
            </dl>
            {selectedOperation.error ? (
              <div>
                <div className="field-label" style={{ marginBottom: 6 }}>
                  {t("operations.operationError")}
                </div>
                <JsonBlock value={selectedOperation.error} />
              </div>
            ) : null}
            {selectedOperation.result !== null &&
            selectedOperation.result !== undefined ? (
              <div>
                <div className="field-label" style={{ marginBottom: 6 }}>
                  {t("operations.operationResult")}
                </div>
                <JsonBlock value={selectedOperation.result} maxHeight={300} />
              </div>
            ) : null}
          </div>
        </Modal>
      ) : null}

      {selectedEvent ? (
        <Modal
          title={t("events.detailTitle")}
          subtitle={`#${selectedEvent.seq} · ${selectedEvent.topic}`}
          size="lg"
          onClose={() => setSelectedEvent(null)}
          footer={
            <button
              type="button"
              className="btn secondary"
              onClick={() => setSelectedEvent(null)}
            >
              {t("common.close")}
            </button>
          }
        >
          <div className="stack">
            <dl className="kv-grid">
              <div className="kv-item">
                <dt>{t("events.seq")}</dt>
                <dd>{selectedEvent.seq}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("events.topic")}</dt>
                <dd className="mono">{selectedEvent.topic}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("events.ts")}</dt>
                <dd>{formatDateTime(selectedEvent.ts, locale)}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("events.resource")}</dt>
                <dd className="mono" style={{ fontSize: 10.5 }}>
                  {selectedEvent.resource_id ?? "—"}
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("audit.requestId")}</dt>
                <dd className="mono" style={{ fontSize: 10.5 }}>
                  {selectedEvent.request_id ?? "—"}
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("common.id")}</dt>
                <dd className="mono" style={{ fontSize: 10.5 }}>
                  {selectedEvent.id}
                </dd>
              </div>
            </dl>
            <div>
              <div className="field-label" style={{ marginBottom: 6 }}>
                {t("events.payload")}
              </div>
              <JsonBlock value={selectedEvent.payload} maxHeight={380} />
            </div>
          </div>
        </Modal>
      ) : null}

      {selectedAudit ? (
        <Modal
          title={t("audit.details")}
          subtitle={`${selectedAudit.method} · ${selectedAudit.id}`}
          size="lg"
          onClose={() => setSelectedAudit(null)}
          footer={
            <button
              type="button"
              className="btn secondary"
              onClick={() => setSelectedAudit(null)}
            >
              {t("common.close")}
            </button>
          }
        >
          <div className="stack">
            <dl className="kv-grid">
              <div className="kv-item">
                <dt>{t("common.time")}</dt>
                <dd>{formatDateTime(selectedAudit.ts, locale)}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("audit.actor")}</dt>
                <dd className="mono">{selectedAudit.actor}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("audit.method")}</dt>
                <dd className="mono">{selectedAudit.method}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("audit.outcome")}</dt>
                <dd>
                  <StatusBadge
                    tone={
                      selectedAudit.outcome === "failure"
                        ? "danger"
                        : selectedAudit.outcome === "success"
                          ? "success"
                          : "neutral"
                    }
                  >
                    {t(
                      `outcome.${selectedAudit.outcome}` as Parameters<typeof t>[0],
                    )}
                  </StatusBadge>
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("audit.requestId")}</dt>
                <dd className="mono" style={{ fontSize: 10.5 }}>
                  {selectedAudit.request_id ?? "—"}
                </dd>
              </div>
              <div className="kv-item">
                <dt>{t("audit.errorCode")}</dt>
                <dd className="mono">{selectedAudit.error_code ?? "—"}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("audit.resourceType")}</dt>
                <dd>{selectedAudit.resource_type ?? "—"}</dd>
              </div>
              <div className="kv-item">
                <dt>{t("audit.resourceId")}</dt>
                <dd className="mono" style={{ fontSize: 10.5 }}>
                  {selectedAudit.resource_id ?? "—"}
                </dd>
              </div>
            </dl>
            <div>
              <div className="field-label" style={{ marginBottom: 6 }}>
                {t("audit.details")}
              </div>
              <JsonBlock value={selectedAudit.details ?? null} maxHeight={340} />
            </div>
          </div>
        </Modal>
      ) : null}
    </div>
  );
}
