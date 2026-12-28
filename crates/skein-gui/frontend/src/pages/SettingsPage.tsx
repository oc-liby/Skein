import { useEffect, useMemo, useState } from "react";
import {
  Activity,
  ArrowLeft,
  BookOpen,
  Database,
  Download,
  FileText,
  KeyRound,
  Languages,
  Monitor,
  Moon,
  Play,
  RefreshCw,
  RotateCcw,
  Save,
  Server,
  ShieldCheck,
  Sun,
  Waypoints,
} from "lucide-react";
import { errorMessage } from "../api/client";
import { daemonApi } from "../api/daemon";
import type { CredentialMetadata, SettingItem } from "../api/types";
import {
  EmptyState,
  Field,
  InlineError,
  JsonBlock,
  StatusBadge,
} from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import { useTheme } from "../state/theme";
import {
  formatBytes,
  formatDateTime,
  formatUptime,
  shortId,
} from "../utils/format";
import { newIdempotencyKey } from "../utils/ids";
import {
  coerceSettingValue,
  displaySettingValue,
  editorValueFor,
  settingDescriptionKey,
  settingSchema,
} from "../utils/settings";
import { CredentialsPage } from "./CredentialsPage";
import { OperationsPage } from "./OperationsPage";
import { UpdatesPanel } from "./UpdatesPanel";

export function SettingsPage() {
  const { t, language, locale, setLanguage } = useI18n();
  const { preference, setPreference } = useTheme();
  const {
    settings,
    diagnosis,
    versionInfo,
    bridgeStatus,
    daemonControl,
    daemonControlLoading,
    daemonStarting,
    autostartBusy,
    credentials,
    operations,
    settingsSection,
    setSettingsSection,
    intent,
    clearIntent,
    refreshSettings,
    refreshDiagnosis,
    refreshVersion,
    refreshDaemonControl,
    startDaemon,
    setAutostart,
  } = useAppStore();
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  useEffect(() => {
    if (
      intent === "diagnostics" ||
      intent === "updates" ||
      intent === "credentials"
    ) {
      setSettingsSection(intent);
      clearIntent();
    }
  }, [clearIntent, intent, setSettingsSection]);

  const refresh = async () => {
    if (!bridgeStatus.daemon_connected) return;
    setLoading(true);
    setLoadError(null);
    try {
      await Promise.all([
        refreshSettings(),
        refreshDiagnosis(),
        refreshVersion(),
        refreshDaemonControl(),
      ]);
    } catch (error) {
      setLoadError(errorMessage(error));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    if (settingsSection !== "settings" && settingsSection !== "diagnostics") {
      return;
    }
    void refresh();
    // Refresh on entering the page and when the daemon reconnects.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bridgeStatus.daemon_connected, settingsSection]);

  useEffect(() => {
    if (settingsSection === "diagnostics" && bridgeStatus.daemon_connected) {
      void refreshDiagnosis().catch(() => {});
      void refreshVersion().catch(() => {});
    }
  }, [
    bridgeStatus.daemon_connected,
    refreshDiagnosis,
    refreshVersion,
    settingsSection,
  ]);

  const proxyCredentials = useMemo(
    () => credentials.filter((item) => item.kind === "proxy_password"),
    [credentials],
  );
  const showPageHead =
    settingsSection === "settings" ||
    settingsSection === "updates" ||
    settingsSection === "diagnostics";
  const activeOperations = operations.filter(
    (operation) =>
      operation.status === "running" || operation.status === "queued",
  ).length;
  const daemonOnline =
    Boolean(daemonControl?.running) || bridgeStatus.daemon_connected;
  const backToSettings = (
    <button
      type="button"
      className="btn ghost sm"
      onClick={() => setSettingsSection("settings")}
    >
      <ArrowLeft size={14} />
      {t("settings.backToSettings")}
    </button>
  );

  return (
    <div className="page settings-page">
      {showPageHead ? (
        <div className="page-head settings-page-head">
          <div>
            <h2 className={settingsSection === "settings" ? "sr-only" : undefined}>
              {settingsSection === "settings"
                ? t("settings.title")
                : settingsSection === "updates"
                  ? t("settings.updateTitle")
                  : t("settings.diagnosticTitle")}
            </h2>
            <p>
              {settingsSection === "settings"
                ? t("settings.commonDesc")
                : settingsSection === "updates"
                  ? t("settings.updateDesc")
                  : t("settings.diagnosticDesc")}
            </p>
          </div>
          {settingsSection !== "settings" ? (
            <div className="toolbar">
              {backToSettings}
              {settingsSection !== "updates" ? (
                <button
                  type="button"
                  className="btn secondary"
                  onClick={() => void refresh()}
                  disabled={loading || !bridgeStatus.daemon_connected}
                >
                  <RefreshCw
                    size={14}
                    className={loading ? "spin-icon" : undefined}
                  />
                  {t("settings.refreshDiagnostics")}
                </button>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}

      {settingsSection === "credentials" ? (
        <>
          <div className="settings-back-row">{backToSettings}</div>
          <CredentialsPage />
        </>
      ) : null}
      {settingsSection === "operations" ? (
        <>
          <div className="settings-back-row">{backToSettings}</div>
          <OperationsPage />
        </>
      ) : null}

      {loadError && showPageHead && settingsSection !== "updates" ? (
        <InlineError message={loadError} onRetry={() => void refresh()} />
      ) : null}

      {settingsSection === "settings" ? (
        <div className="settings-layout">
          <div className="settings-common-grid">
            <section className="card quick-setting-card">
              <div className="card-header">
                <div>
                  <h3>{t("settings.appearance")}</h3>
                  <p>{t("settings.appearanceDesc")}</p>
                </div>
                <Monitor size={16} className="muted" />
              </div>
              <div className="card-body">
                <div
                  className="settings-option-group"
                  role="group"
                  aria-label={t("settings.appearance")}
                >
                  {(["system", "light", "dark"] as const).map((option) => {
                    const Icon =
                      option === "system"
                        ? Monitor
                        : option === "light"
                          ? Sun
                          : Moon;
                    return (
                      <button
                        key={option}
                        type="button"
                        className={`settings-option${
                          preference === option ? " active" : ""
                        }`}
                        aria-pressed={preference === option}
                        onClick={() => setPreference(option)}
                      >
                        <Icon size={15} />
                        <span>{t(`theme.${option}`)}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            </section>

            <section className="card quick-setting-card">
              <div className="card-header">
                <div>
                  <h3>{t("settings.language")}</h3>
                  <p>{t("settings.languageDesc")}</p>
                </div>
                <Languages size={16} className="muted" />
              </div>
              <div className="card-body">
                <div
                  className="settings-option-group"
                  role="group"
                  aria-label={t("settings.language")}
                >
                  <button
                    type="button"
                    className={`settings-option${
                      language === "zh" ? " active" : ""
                    }`}
                    aria-pressed={language === "zh"}
                    onClick={() => setLanguage("zh")}
                  >
                    {t("language.zh")}
                  </button>
                  <button
                    type="button"
                    className={`settings-option${
                      language === "en" ? " active" : ""
                    }`}
                    aria-pressed={language === "en"}
                    onClick={() => setLanguage("en")}
                  >
                    {t("language.en")}
                  </button>
                </div>
              </div>
            </section>
          </div>

          <section className="card desktop-card">
            <div className="card-header">
              <div>
                <h3>{t("settings.desktopTitle")}</h3>
                <p>{t("settings.desktopDesc")}</p>
              </div>
              <Monitor size={16} className="muted" />
            </div>
            <div className="card-body">
              <dl className="kv-grid desktop-grid">
                <div className="kv-item">
                  <dt>{t("settings.desktopDaemon")}</dt>
                  <dd>
                    <StatusBadge tone={daemonOnline ? "success" : "danger"} dot>
                      {daemonOnline
                        ? t("connection.online")
                        : t("connection.offline")}
                    </StatusBadge>
                  </dd>
                </div>
                <div className="kv-item">
                  <dt>{t("settings.desktopAutostart")}</dt>
                  <dd>
                    <StatusBadge
                      tone={
                        daemonControl?.autostart_enabled ? "success" : "neutral"
                      }
                    >
                      {daemonControl?.autostart_enabled
                        ? t("common.enabled")
                        : t("common.disabled")}
                    </StatusBadge>
                  </dd>
                </div>
              </dl>
              <div className="desktop-actions">
                <label className="toggle-row">
                  <input
                    type="checkbox"
                    checked={daemonControl?.autostart_enabled ?? false}
                    disabled={
                      !daemonControl?.autostart_supported || autostartBusy
                    }
                    onChange={(event) =>
                      void setAutostart(event.target.checked)
                    }
                  />
                  <span>
                    <strong>{t("settings.desktopAutostart")}</strong>
                    <small>
                      {daemonControl?.autostart_supported
                        ? t("settings.desktopAutostartDesc")
                        : t("settings.desktopAutostartUnsupported")}
                    </small>
                  </span>
                </label>
                <div className="row wrap">
                  {!daemonOnline ? (
                    <button
                      type="button"
                      className="btn primary sm"
                      onClick={() => void startDaemon()}
                      disabled={daemonStarting}
                    >
                      <Play size={14} />
                      {daemonStarting
                        ? t("connection.startingDaemon")
                        : t("connection.startDaemon")}
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="btn secondary sm"
                    onClick={() => void refreshDaemonControl()}
                    disabled={daemonControlLoading}
                  >
                    <RefreshCw
                      size={14}
                      className={
                        daemonControlLoading ? "spin-icon" : undefined
                      }
                    />
                    {t("common.refresh")}
                  </button>
                </div>
              </div>
              {daemonControl?.message ? (
                <p className="inline-info desktop-note">
                  {daemonControl.message}
                </p>
              ) : null}
              <details className="settings-details settings-technical-details">
                <summary>{t("settings.desktopDetails")}</summary>
                <div className="settings-details-body">
                  <dl className="kv-grid desktop-grid">
                    <div className="kv-item">
                      <dt>{t("settings.desktopLaunchMode")}</dt>
                      <dd>
                        {daemonControl
                          ? t(
                              `connection.launchMode.${daemonControl.launch_mode}` as Parameters<
                                typeof t
                              >[0],
                            )
                          : "—"}
                      </dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t("settings.desktopService")}</dt>
                      <dd>
                        {daemonControl?.service_installed
                          ? daemonControl.service_active
                            ? t("connection.serviceActive")
                            : t("connection.serviceInstalled")
                          : t("connection.serviceNotInstalled")}
                      </dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t("connection.endpoint")}</dt>
                      <dd className="mono" style={{ fontSize: 12 }}>
                        {daemonControl?.endpoint ?? bridgeStatus.endpoint}
                      </dd>
                    </div>
                    {daemonControl?.binary_path ? (
                      <div
                        className="kv-item"
                        style={{ gridColumn: "1 / -1" }}
                      >
                        <dt>{t("settings.desktopBinary")}</dt>
                        <dd className="mono" style={{ fontSize: 12 }}>
                          {daemonControl.binary_path}
                        </dd>
                      </div>
                    ) : null}
                  </dl>
                </div>
              </details>
            </div>
          </section>

          <section className="card settings-advanced-card">
            <div className="card-header">
              <div>
                <h3>{t("settings.advancedTitle")}</h3>
                <p>{t("settings.advancedDesc")}</p>
              </div>
              <ShieldCheck size={16} className="muted" />
            </div>
            <div className="card-body">
              <div className="settings-advanced-grid">
                <button
                  type="button"
                  className="settings-entry"
                  onClick={() => setSettingsSection("credentials")}
                >
                  <span className="settings-entry-icon">
                    <KeyRound size={18} />
                  </span>
                  <span className="settings-entry-copy">
                    <strong>{t("settings.entryCredentials")}</strong>
                    <small>{t("settings.entryCredentialsDesc")}</small>
                  </span>
                  <StatusBadge tone="neutral">{credentials.length}</StatusBadge>
                </button>
                <button
                  type="button"
                  className="settings-entry"
                  onClick={() => setSettingsSection("operations")}
                >
                  <span className="settings-entry-icon">
                    <Activity size={18} />
                  </span>
                  <span className="settings-entry-copy">
                    <strong>{t("settings.entryOperations")}</strong>
                    <small>{t("settings.entryOperationsDesc")}</small>
                  </span>
                  <StatusBadge
                    tone={activeOperations > 0 ? "info" : "neutral"}
                  >
                    {activeOperations > 0
                      ? activeOperations
                      : operations.length}
                  </StatusBadge>
                </button>
                <button
                  type="button"
                  className="settings-entry"
                  onClick={() => setSettingsSection("updates")}
                >
                  <span className="settings-entry-icon">
                    <Download size={18} />
                  </span>
                  <span className="settings-entry-copy">
                    <strong>{t("settings.entryUpdates")}</strong>
                    <small>{t("settings.entryUpdatesDesc")}</small>
                  </span>
                </button>
                <button
                  type="button"
                  className="settings-entry"
                  onClick={() => setSettingsSection("diagnostics")}
                >
                  <span className="settings-entry-icon">
                    <Waypoints size={18} />
                  </span>
                  <span className="settings-entry-copy">
                    <strong>{t("settings.entryDiagnostics")}</strong>
                    <small>{t("settings.entryDiagnosticsDesc")}</small>
                  </span>
                </button>
              </div>

              <details className="settings-details settings-technical-details">
                <summary>
                  {t("settings.daemonSettingsSummary", {
                    count: settings.length,
                  })}
                </summary>
                <div className="settings-details-body settings-list">
                  <div className="inline-info">{t("settings.desc")}</div>
                  {settings.length === 0 ? (
                    <EmptyState
                      compact
                      icon={<BookOpen size={22} />}
                      title={t("common.noData")}
                      description={t("overview.offlineHint")}
                    />
                  ) : (
                    settings.map((item) => (
                      <SettingCard
                        key={item.key}
                        item={item}
                        proxyCredentials={proxyCredentials}
                      />
                    ))
                  )}
                </div>
              </details>
            </div>
          </section>
        </div>
      ) : null}

      {settingsSection === "diagnostics" ? (
        <div className="stack">
          {!diagnosis ? (
            <EmptyState
              icon={<Waypoints size={22} />}
              title={t("settings.diagnosticTitle")}
              description={t("overview.offlineHint")}
            />
          ) : (
            <>
              <section className="card diagnostic-summary-card">
                <div className="card-header">
                  <div>
                    <h3>{t("settings.diagnosticSummaryTitle")}</h3>
                    <p>{t("settings.diagnosticSummaryDesc")}</p>
                  </div>
                  <ShieldCheck size={16} className="muted" />
                </div>
                <div className="card-body">
                  <dl className="kv-grid diagnostic-summary-grid">
                    <div className="kv-item">
                      <dt>{t("settings.product")}</dt>
                      <dd>{diagnosis.product}</dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t("settings.version")}</dt>
                      <dd>v{diagnosis.version}</dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t("settings.daemon")}</dt>
                      <dd>
                        <StatusBadge
                          tone={
                            bridgeStatus.daemon_connected ? "success" : "danger"
                          }
                          dot
                        >
                          {bridgeStatus.daemon_connected
                            ? t("connection.online")
                            : t("connection.offline")}
                        </StatusBadge>
                      </dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t("settings.dbOk")}</dt>
                      <dd>
                        <StatusBadge
                          tone={
                            diagnosis.database.ok ? "success" : "danger"
                          }
                        >
                          {diagnosis.database.ok
                            ? t("status.ok")
                            : t("status.degraded")}
                        </StatusBadge>
                      </dd>
                    </div>
                  </dl>
                </div>
              </section>

              <details className="settings-details settings-technical-details">
                <summary>
                  <span>{t("settings.diagnosticDetails")}</span>
                  <small>{t("settings.diagnosticDetailsDesc")}</small>
                </summary>
                <div className="settings-details-body">
                  <div className="diagnostic-grid">
                    <section className="diag-card">
                      <div className="diag-card-head">
                        <h3>{t("settings.product")}</h3>
                        <BookOpen size={15} className="muted" />
                      </div>
                      <div className="diag-card-body">
                        <dl className="kv-grid">
                          <div className="kv-item">
                            <dt>{t("settings.product")}</dt>
                            <dd>{diagnosis.product}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.version")}</dt>
                            <dd>v{diagnosis.version}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.api")}</dt>
                            <dd>{diagnosis.api_version}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.protocolRange")}</dt>
                            <dd>
                              {diagnosis.ipc_protocol_min}–
                              {diagnosis.ipc_protocol_max}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.agentProtocol")}</dt>
                            <dd>
                              {diagnosis.agent_protocol_min}–
                              {diagnosis.agent_protocol_max}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("common.time")}</dt>
                            <dd>
                              {formatDateTime(
                                diagnosis.generated_at,
                                locale,
                              )}
                            </dd>
                          </div>
                        </dl>
                        {versionInfo ? (
                          <div style={{ marginTop: 12 }}>
                            <details>
                              <summary
                                style={{
                                  cursor: "pointer",
                                  fontSize: 12,
                                }}
                              >
                                {t("settings.methods")} (
                                {versionInfo.methods.length}) ·{" "}
                                {t("settings.capabilities")} (
                                {versionInfo.features.length})
                              </summary>
                              <div
                                className="capability-list"
                                style={{ marginTop: 8 }}
                              >
                                {versionInfo.features.map((feature) => (
                                  <span
                                    key={feature}
                                    className="badge badge-teal mono"
                                  >
                                    {feature}
                                  </span>
                                ))}
                              </div>
                              <div
                                className="capability-list"
                                style={{ marginTop: 8 }}
                              >
                                {versionInfo.methods.map((method) => (
                                  <span
                                    key={method}
                                    className="badge badge-neutral mono"
                                  >
                                    {method}
                                  </span>
                                ))}
                              </div>
                            </details>
                          </div>
                        ) : null}
                      </div>
                    </section>

                    <section className="diag-card">
                      <div className="diag-card-head">
                        <h3>{t("settings.daemon")}</h3>
                        <Server size={15} className="muted" />
                      </div>
                      <div className="diag-card-body">
                        <dl className="kv-grid">
                          <div className="kv-item">
                            <dt>{t("settings.pid")}</dt>
                            <dd>{diagnosis.daemon.pid}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.uptime")}</dt>
                            <dd>
                              {formatUptime(diagnosis.daemon.uptime_s)}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.activeConnections")}</dt>
                            <dd>{diagnosis.daemon.active_connections}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.runningOperations")}</dt>
                            <dd>{diagnosis.daemon.running_operations}</dd>
                          </div>
                          <div
                            className="kv-item"
                            style={{ gridColumn: "1 / -1" }}
                          >
                            <dt>{t("settings.endpoint")}</dt>
                            <dd className="mono" style={{ fontSize: 12 }}>
                              {diagnosis.daemon.endpoint}
                            </dd>
                          </div>
                        </dl>
                      </div>
                    </section>

                    <section className="diag-card">
                      <div className="diag-card-head">
                        <h3>{t("settings.bridge")}</h3>
                        <Waypoints size={15} className="muted" />
                      </div>
                      <div className="diag-card-body">
                        <dl className="kv-grid">
                          <div className="kv-item">
                            <dt>{t("settings.state")}</dt>
                            <dd>
                              <StatusBadge
                                tone={
                                  bridgeStatus.daemon_connected
                                    ? "success"
                                    : "danger"
                                }
                                dot
                              >
                                {t(
                                  `status.${bridgeStatus.state}` as Parameters<
                                    typeof t
                                  >[0],
                                )}
                              </StatusBadge>
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("connection.attempts")}</dt>
                            <dd>{bridgeStatus.reconnect_attempts}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("connection.eventSeq")}</dt>
                            <dd>{bridgeStatus.last_event_seq}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.lastConnected")}</dt>
                            <dd>
                              {formatDateTime(
                                bridgeStatus.last_connected_at,
                                locale,
                              )}
                            </dd>
                          </div>
                          <div
                            className="kv-item"
                            style={{ gridColumn: "1 / -1" }}
                          >
                            <dt>{t("connection.endpoint")}</dt>
                            <dd className="mono" style={{ fontSize: 12 }}>
                              {bridgeStatus.endpoint}
                            </dd>
                          </div>
                          <div
                            className="kv-item"
                            style={{ gridColumn: "1 / -1" }}
                          >
                            <dt>{t("connection.dataDir")}</dt>
                            <dd className="mono" style={{ fontSize: 12 }}>
                              {bridgeStatus.data_dir}
                            </dd>
                          </div>
                          {bridgeStatus.last_error ? (
                            <div
                              className="kv-item"
                              style={{ gridColumn: "1 / -1" }}
                            >
                              <dt>{t("connection.lastError")}</dt>
                              <dd
                                className="text-danger mono"
                                style={{ fontSize: 12 }}
                              >
                                [{bridgeStatus.last_error.code}]{" "}
                                {bridgeStatus.last_error.message}
                              </dd>
                            </div>
                          ) : null}
                        </dl>
                      </div>
                    </section>

                    <section className="diag-card">
                      <div className="diag-card-head">
                        <h3>{t("settings.database")}</h3>
                        <Database size={15} className="muted" />
                      </div>
                      <div className="diag-card-body">
                        <dl className="kv-grid">
                          <div className="kv-item">
                            <dt>{t("settings.dbOk")}</dt>
                            <dd>
                              <StatusBadge
                                tone={
                                  diagnosis.database.ok
                                    ? "success"
                                    : "danger"
                                }
                              >
                                {diagnosis.database.ok
                                  ? t("status.ok")
                                  : t("status.degraded")}
                              </StatusBadge>
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.schema")}</dt>
                            <dd>v{diagnosis.database.schema_version}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.journal")}</dt>
                            <dd>{diagnosis.database.journal_mode}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.foreignKeys")}</dt>
                            <dd>
                              {diagnosis.database.foreign_keys
                                ? t("common.enabled")
                                : t("common.disabled")}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.size")}</dt>
                            <dd>
                              {formatBytes(diagnosis.database.size_bytes)}
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.counts")}</dt>
                            <dd>
                              {diagnosis.database.hosts} hosts ·{" "}
                              {diagnosis.database.groups} groups ·{" "}
                              {diagnosis.database.credentials} creds
                            </dd>
                          </div>
                          <div
                            className="kv-item"
                            style={{ gridColumn: "1 / -1" }}
                          >
                            <dt>{t("common.details")}</dt>
                            <dd className="mono" style={{ fontSize: 12 }}>
                              ops {diagnosis.database.operations_total} · events{" "}
                              {diagnosis.database.events_total} · audit{" "}
                              {diagnosis.database.audit_total} · idem{" "}
                              {diagnosis.database.idempotency_records}
                            </dd>
                          </div>
                          <div
                            className="kv-item"
                            style={{ gridColumn: "1 / -1" }}
                          >
                            <dt>{t("connection.dataDir")}</dt>
                            <dd className="mono" style={{ fontSize: 12 }}>
                              {diagnosis.database.path}
                            </dd>
                          </div>
                        </dl>
                      </div>
                    </section>

                    <section className="diag-card">
                      <div className="diag-card-head">
                        <h3>{t("settings.vault")}</h3>
                        <KeyRound size={15} className="muted" />
                      </div>
                      <div className="diag-card-body">
                        <dl className="kv-grid">
                          <div className="kv-item">
                            <dt>{t("credentials.vaultBackend")}</dt>
                            <dd>{diagnosis.vault.backend}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("credentials.vaultAvailable")}</dt>
                            <dd>
                              <StatusBadge
                                tone={
                                  diagnosis.vault.available
                                    ? "success"
                                    : "warning"
                                }
                                dot
                              >
                                {diagnosis.vault.available
                                  ? t("credentials.available")
                                  : t("credentials.unavailable")}
                              </StatusBadge>
                            </dd>
                          </div>
                          <div
                            className="kv-item"
                            style={{ gridColumn: "1 / -1" }}
                          >
                            <dt>{t("common.description")}</dt>
                            <dd>{diagnosis.vault.description}</dd>
                          </div>
                        </dl>
                      </div>
                    </section>

                    <section className="diag-card">
                      <div className="diag-card-head">
                        <h3>{t("settings.events")}</h3>
                        <ShieldCheck size={15} className="muted" />
                      </div>
                      <div className="diag-card-body">
                        <dl className="kv-grid">
                          <div className="kv-item">
                            <dt>{t("connection.eventSeq")}</dt>
                            <dd>{diagnosis.events.latest_seq}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.retention")}</dt>
                            <dd>
                              {diagnosis.events.retention_max_rows} rows ·{" "}
                              {diagnosis.events.retention_max_age_hours}h
                            </dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("common.total")}</dt>
                            <dd>{diagnosis.events.retained_count}</dd>
                          </div>
                          <div className="kv-item">
                            <dt>{t("settings.subscribers")}</dt>
                            <dd>{diagnosis.events.subscribers}</dd>
                          </div>
                        </dl>
                      </div>
                    </section>
                  </div>

                  <details style={{ marginTop: 14 }}>
                    <summary
                      style={{
                        cursor: "pointer",
                        fontSize: 12,
                        fontWeight: 500,
                      }}
                    >
                      {t("common.details")} · JSON
                    </summary>
                    <div style={{ marginTop: 10 }}>
                      <JsonBlock value={diagnosis} maxHeight={360} />
                    </div>
                  </details>
                </div>
              </details>

              <section className="card">
                <div className="card-header">
                  <div>
                    <h3>{t("settings.logSummary")}</h3>
                    <p>
                      {t("settings.captured")}:{" "}
                      {diagnosis.log_summary.captured_entries} ·{" "}
                      {t("settings.logErrors")}:{" "}
                      {diagnosis.log_summary.error_count} ·{" "}
                      {t("settings.logWarnings")}:{" "}
                      {diagnosis.log_summary.warn_count}
                    </p>
                  </div>
                  <FileText size={16} className="muted" />
                </div>
                <div className="card-body">
                  {diagnosis.log_summary.recent.length === 0 ? (
                    <EmptyState compact title={t("settings.noLogs")} />
                  ) : (
                    <div className="log-list">
                      {diagnosis.log_summary.recent.map((entry, index) => (
                        <div
                          key={`${entry.ts}-${index}`}
                          className="log-row"
                        >
                          <span>{formatDateTime(entry.ts, locale)}</span>
                          <span
                            className={`log-level ${
                              entry.level === "error"
                                ? "error"
                                : entry.level === "warn"
                                  ? "warn"
                                  : ""
                            }`}
                          >
                            {entry.level}
                          </span>
                          <span>
                            [{entry.target}] {entry.message}
                          </span>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              </section>
            </>
          )}
        </div>
      ) : null}

      {settingsSection === "updates" ? <UpdatesPanel /> : null}
    </div>
  );
}

function SettingCard({
  item,
  proxyCredentials,
}: {
  item: SettingItem;
  proxyCredentials: CredentialMetadata[];
}) {
  const { t, locale, tDynamic } = useI18n();
  const { upsertSetting, showToast } = useAppStore();
  const schema = settingSchema(item.key);
  const [raw, setRaw] = useState(() => editorValueFor(item));
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState<"save" | "reset" | null>(null);

  useEffect(() => {
    setRaw(editorValueFor(item));
    setError(null);
  }, [item]);

  const initial = editorValueFor(item);
  const changed = raw !== initial;
  const descriptionKey = settingDescriptionKey(item.key);
  const description = descriptionKey
    ? t(descriptionKey as Parameters<typeof t>[0])
    : item.description || t("settings.descriptionFallback");

  const saveValue = async (value: unknown, mode: "save" | "reset") => {
    setSaving(mode);
    setError(null);
    try {
      const saved = await daemonApi.settingsSet(item.key, value, {
        idempotency_key: newIdempotencyKey("gui-settings-set"),
      });
      upsertSetting(saved);
      setRaw(editorValueFor(saved));
      showToast({ tone: "success", title: t("settings.saved") });
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setSaving(null);
    }
  };

  const handleSave = async () => {
    const coerced = coerceSettingValue(item.key, raw);
    if (!coerced.ok) {
      setError(
        tDynamic(coerced.error.key, coerced.error.key, coerced.error.vars),
      );
      return;
    }
    await saveValue(coerced.value, "save");
  };

  const handleReset = async () => {
    await saveValue(item.default_value, "reset");
  };

  return (
    <article className="setting-card">
      <div className="setting-head">
        <div>
          <div className="setting-key">{item.key}</div>
          <p className="setting-description">{description}</p>
        </div>
        <div className="row wrap">
          {item.sensitive ? (
            <StatusBadge tone="violet">{t("settings.sensitive")}</StatusBadge>
          ) : null}
          {item.is_default ? (
            <StatusBadge tone="neutral">{t("settings.isDefault")}</StatusBadge>
          ) : (
            <StatusBadge tone="teal">{t("settings.customized")}</StatusBadge>
          )}
        </div>
      </div>
      <div className="setting-editor-row">
        <Field label={t("settings.value")} error={error}>
          {schema.kind === "verify_mode" ? (
            <select
              className="select"
              value={raw}
              onChange={(event) => setRaw(event.target.value)}
            >
              <option value="size">{t("files.verifySize")}</option>
              <option value="sha256">{t("files.verifySha")}</option>
            </select>
          ) : schema.kind === "credential_ref" ? (
            <select
              className="select"
              value={raw}
              onChange={(event) => setRaw(event.target.value)}
            >
              <option value="">null</option>
              {raw &&
              !proxyCredentials.some(
                (credential) => credential.id === raw,
              ) ? (
                <option value={raw}>
                  {t("common.unknown")} · {raw}
                </option>
              ) : null}
              {proxyCredentials.map((credential) => (
                <option key={credential.id} value={credential.id}>
                  {credential.label} · {shortId(credential.id, 8)}
                </option>
              ))}
            </select>
          ) : schema.kind === "boolean" ? (
            <select
              className="select"
              value={raw}
              onChange={(event) => setRaw(event.target.value)}
            >
              <option value="true">true</option>
              <option value="false">false</option>
            </select>
          ) : (
            <input
              className="input mono"
              type={schema.kind === "integer" ? "number" : "text"}
              value={raw}
              onChange={(event) => setRaw(event.target.value)}
            />
          )}
        </Field>
        <button
          type="button"
          className="btn primary"
          onClick={() => void handleSave()}
          disabled={saving !== null || !changed}
        >
          {saving === "save" ? (
            <span className="spinner small" />
          ) : (
            <Save size={14} />
          )}
          {t("settings.save")}
        </button>
        <button
          type="button"
          className="btn secondary"
          onClick={() => void handleReset()}
          disabled={saving !== null || item.is_default}
        >
          {saving === "reset" ? (
            <span className="spinner small" />
          ) : (
            <RotateCcw size={14} />
          )}
          {t("settings.resetDefault")}
        </button>
      </div>
      <div className="setting-meta">
        <span>
          {t("settings.default")}: {displaySettingValue(item.default_value)}
        </span>
        {item.updated_at ? (
          <span>
            {t("settings.updatedAt")}: {formatDateTime(item.updated_at, locale)}
          </span>
        ) : null}
      </div>
    </article>
  );
}
