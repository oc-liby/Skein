import { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  ArrowLeftRight,
  CheckCircle2,
  HardDrive,
  Laptop,
  Monitor,
  Play,
  Plug,
  RefreshCw,
  Share2,
  Square,
} from "lucide-react";
import {
  connectWslClient,
  disconnectToLocalDaemon,
  errorMessage,
  getWslStatus,
  startWslClient,
  stopWslClient,
  syncWslConfiguration,
} from "../api/client";
import type {
  WslDistributionStatus,
  WslOverview,
  WslSyncOptions,
  WslSyncResult,
} from "../api/types";
import { EmptyState, StatusBadge, type BadgeTone } from "../components/ui";
import { useI18n, type MessageKey } from "../i18n";
import { useAppStore } from "../state/store";

const SHARE_STORAGE_KEY = "skein.wsl.share";

interface SharePreferences extends WslSyncOptions {
  auto_sync: boolean;
}

const DEFAULT_SHARE_PREFERENCES: SharePreferences = {
  credentials: true,
  hosts: true,
  servers: true,
  direction: "to_wsl",
  auto_sync: false,
};

function loadSharePreferences(): SharePreferences {
  if (typeof window === "undefined") return DEFAULT_SHARE_PREFERENCES;
  try {
    const raw = window.localStorage.getItem(SHARE_STORAGE_KEY);
    if (!raw) return DEFAULT_SHARE_PREFERENCES;
    const parsed = JSON.parse(raw) as Partial<SharePreferences> | null;
    if (!parsed || typeof parsed !== "object") {
      return DEFAULT_SHARE_PREFERENCES;
    }
    return {
      credentials:
        typeof parsed.credentials === "boolean"
          ? parsed.credentials
          : DEFAULT_SHARE_PREFERENCES.credentials,
      hosts:
        typeof parsed.hosts === "boolean"
          ? parsed.hosts
          : DEFAULT_SHARE_PREFERENCES.hosts,
      servers:
        typeof parsed.servers === "boolean"
          ? parsed.servers
          : DEFAULT_SHARE_PREFERENCES.servers,
      direction:
        parsed.direction === "from_wsl" ? "from_wsl" : "to_wsl",
      auto_sync: parsed.auto_sync === true,
    };
  } catch {
    return DEFAULT_SHARE_PREFERENCES;
  }
}

function syncOptions(preferences: SharePreferences): WslSyncOptions {
  return {
    credentials: preferences.credentials,
    hosts: preferences.hosts,
    servers: preferences.servers,
    direction: preferences.direction,
  };
}

function clientStatusPresentation(
  distribution: WslDistributionStatus,
  t: (key: MessageKey, vars?: Record<string, string | number>) => string,
): { label: string; tone: BadgeTone; dot: boolean } {
  if (!distribution.running) {
    return { label: t("remote.clientUnknown"), tone: "neutral", dot: false };
  }
  if (distribution.installed === false) {
    return { label: t("remote.clientNotInstalled"), tone: "neutral", dot: false };
  }
  if (distribution.version_matches === false) {
    return {
      label: t("remote.clientOutdated", {
        version: distribution.installed_version ?? "?",
      }),
      tone: "warning",
      dot: true,
    };
  }
  if (distribution.client_running) {
    return { label: t("remote.clientRunning"), tone: "success", dot: true };
  }
  if (distribution.installed) {
    return { label: t("remote.clientStopped"), tone: "neutral", dot: false };
  }
  return { label: t("remote.clientUnknown"), tone: "neutral", dot: false };
}

type DistroAction = "start" | "stop" | "connect" | "sync";

export function RemoteHostsPage() {
  const { t } = useI18n();
  const {
    bridgeStatus,
    daemonControl,
    health,
    lastRefreshAt,
    refreshDaemonControl,
    showToast,
  } = useAppStore();
  const [overview, setOverview] = useState<WslOverview | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [busy, setBusy] = useState<{
    distro: string;
    action: DistroAction;
  } | null>(null);
  const [localBusy, setLocalBusy] = useState(false);
  const [sharePreferences, setSharePreferences] =
    useState<SharePreferences>(loadSharePreferences);
  const [selectedDistro, setSelectedDistro] = useState("");
  const [lastSync, setLastSync] = useState<{
    distro: string;
    result: WslSyncResult;
  } | null>(null);

  const targetIsWsl = bridgeStatus.target_kind === "wsl";
  const activeDistro = targetIsWsl ? bridgeStatus.distribution ?? null : null;

  const refreshWsl = useCallback(
    async (silent = false) => {
      if (!silent) setLoading(true);
      try {
        const next = await getWslStatus();
        setOverview(next);
        setLoadError(null);
        setSelectedDistro((current) => {
          if (
            current &&
            next.distributions.some((distribution) => distribution.name === current)
          ) {
            return current;
          }
          return (
            next.distributions.find((distribution) => distribution.running)?.name ??
            next.distributions[0]?.name ??
            ""
          );
        });
      } catch (error) {
        const message = errorMessage(error);
        setLoadError(message);
        if (!silent) {
          showToast({
            tone: "error",
            title: t("remote.detectFailed"),
            message,
          });
        }
      } finally {
        if (!silent) setLoading(false);
      }
    },
    [showToast, t],
  );

  useEffect(() => {
    void refreshWsl();
    void refreshDaemonControl();
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        void refreshWsl(true);
        void refreshDaemonControl();
      }
    }, 8_000);
    return () => window.clearInterval(timer);
  }, [refreshDaemonControl, refreshWsl]);

  useEffect(() => {
    if (!lastRefreshAt) return;
    void refreshWsl(true);
    void refreshDaemonControl();
  }, [lastRefreshAt, refreshDaemonControl, refreshWsl]);

  useEffect(() => {
    try {
      window.localStorage.setItem(
        SHARE_STORAGE_KEY,
        JSON.stringify(sharePreferences),
      );
    } catch {
      // 本地存储不可用时仍保留当前会话内选择。
    }
  }, [sharePreferences]);

  const localRunning =
    daemonControl?.running ??
    (!targetIsWsl && bridgeStatus.daemon_connected);
  const localVersion =
    daemonControl?.version ?? (!targetIsWsl ? health?.version : null);
  const distributions = useMemo(
    () => overview?.distributions ?? [],
    [overview],
  );

  const runAction = async (
    distro: string,
    action: DistroAction,
    operation: () => Promise<void>,
  ) => {
    if (busy || localBusy) return;
    setBusy({ distro, action });
    try {
      await operation();
    } finally {
      setBusy(null);
    }
  };

  const handleStart = (distro: string) =>
    runAction(distro, "start", async () => {
      try {
        await startWslClient(distro);
        showToast({
          tone: "success",
          title: t("remote.startSuccess", { name: distro }),
        });
        await refreshWsl(true);
        await refreshDaemonControl();
      } catch (error) {
        showToast({
          tone: "error",
          title: t("remote.actionStartFailed"),
          message: errorMessage(error),
        });
      }
    });

  const handleStop = (distro: string) =>
    runAction(distro, "stop", async () => {
      try {
        await stopWslClient(distro);
        showToast({
          tone: "success",
          title: t("remote.stopSuccess", { name: distro }),
        });
        await refreshWsl(true);
        await refreshDaemonControl();
      } catch (error) {
        showToast({
          tone: "error",
          title: t("remote.actionStopFailed"),
          message: errorMessage(error),
        });
      }
    });

  const handleConnect = (distro: string) =>
    runAction(distro, "connect", async () => {
      try {
        if (sharePreferences.auto_sync) {
          try {
            const synced = await syncWslConfiguration(
              distro,
              syncOptions(sharePreferences),
            );
            setLastSync({ distro, result: synced });
          } catch (error) {
            showToast({
              tone: "warning",
              title: t("remote.syncFailed"),
              message: errorMessage(error),
            });
          }
        }
        const status = await connectWslClient(distro);
        if (
          !status.daemon_connected ||
          status.target_kind !== "wsl" ||
          status.distribution !== distro
        ) {
          throw new Error(
            status.last_error?.message ?? t("remote.actionConnectFailed"),
          );
        }
        showToast({
          tone: "success",
          title: t("remote.connectSuccess", { name: distro }),
        });
        await refreshWsl(true);
        await refreshDaemonControl();
      } catch (error) {
        showToast({
          tone: "error",
          title: t("remote.actionConnectFailed"),
          message: errorMessage(error),
        });
      }
    });

  const handleUseLocal = async () => {
    if (busy || localBusy) return;
    setLocalBusy(true);
    try {
      const status = await disconnectToLocalDaemon();
      showToast({
        tone: status.daemon_connected ? "success" : "info",
        title: t("remote.localSuccess"),
      });
      await refreshDaemonControl();
    } catch (error) {
      showToast({
        tone: "error",
        title: t("remote.actionLocalFailed"),
        message: errorMessage(error),
      });
    } finally {
      setLocalBusy(false);
    }
  };

  const handleSync = async () => {
    if (busy || localBusy) return;
    if (!selectedDistro) {
      showToast({
        tone: "warning",
        title: t("remote.shareNeedTarget"),
      });
      return;
    }
    setBusy({ distro: selectedDistro, action: "sync" });
    try {
      const result = await syncWslConfiguration(
        selectedDistro,
        syncOptions(sharePreferences),
      );
      setLastSync({ distro: selectedDistro, result });
      showToast({
        tone: "success",
        title: t("remote.syncDone"),
        message: t("remote.syncSummary", {
          credentials: result.credentials_imported,
          credentialsSkipped: result.credentials_skipped,
          created: result.hosts_created,
          updated: result.hosts_updated,
          serversCreated: result.servers_created,
          serversUpdated: result.servers_updated,
        }),
      });
      if (result.warnings.length > 0) {
        showToast({
          tone: "warning",
          title: t("remote.syncWarnings", { count: result.warnings.length }),
          message: result.warnings[0],
        });
      }
      await refreshWsl(true);
    } catch (error) {
      showToast({
        tone: "error",
        title: t("remote.syncFailed"),
        message: errorMessage(error),
      });
    } finally {
      setBusy(null);
    }
  };

  const updateShare = <Key extends keyof SharePreferences>(
    key: Key,
    value: SharePreferences[Key],
  ) => {
    setSharePreferences((current) => ({ ...current, [key]: value }));
  };

  return (
    <div className="page remote-page">
      <div className="remote-shell">
        <section className="remote-intro" aria-label={t("remote.linuxOnlyHint")}>
          <div className="remote-intro-icon">
            <ArrowLeftRight size={15} />
          </div>
          <p>{t("remote.linuxOnlyHint")}</p>
          <StatusBadge
            tone={bridgeStatus.daemon_connected ? "success" : "danger"}
            dot
            pulse={!bridgeStatus.daemon_connected}
          >
            {bridgeStatus.daemon_connected
              ? t("connection.online")
              : t("connection.offline")}
          </StatusBadge>
        </section>

        <div className="remote-overview-grid">
          <section className="card remote-panel">
            <div className="remote-panel-head">
              <div className="remote-panel-title">
                <span className="remote-icon-box">
                  {targetIsWsl ? <HardDrive size={17} /> : <Laptop size={17} />}
                </span>
                <div>
                  <span className="remote-eyebrow">{t("remote.currentTarget")}</span>
                  <h2>
                    {targetIsWsl
                      ? t("remote.wslTargetName", {
                          name: activeDistro ?? "WSL",
                        })
                      : t("remote.localTarget")}
                  </h2>
                </div>
              </div>
              <StatusBadge
                tone={bridgeStatus.daemon_connected ? "success" : "info"}
                dot
                pulse={!bridgeStatus.daemon_connected}
              >
                {bridgeStatus.daemon_connected
                  ? t("remote.connected")
                  : bridgeStatus.state === "connecting" ||
                      bridgeStatus.state === "reconnecting"
                    ? t("remote.connecting")
                    : t("connection.offline")}
              </StatusBadge>
            </div>
            <p className="remote-panel-desc">
              {targetIsWsl
                ? t("remote.usingWsl", { name: activeDistro ?? "WSL" })
                : t("remote.usingLocal")}
            </p>
            <dl className="remote-meta-grid">
              <div>
                <dt>{t("remote.endpoint")}</dt>
                <dd className="mono" title={bridgeStatus.endpoint}>
                  {bridgeStatus.endpoint}
                </dd>
              </div>
              <div>
                <dt>{t("remote.dataDir")}</dt>
                <dd className="mono" title={bridgeStatus.data_dir}>
                  {bridgeStatus.data_dir}
                </dd>
              </div>
              <div>
                <dt>{t("remote.clientVersion")}</dt>
                <dd>{bridgeStatus.daemon_version ?? "—"}</dd>
              </div>
              <div>
                <dt>{t("remote.clientPid")}</dt>
                <dd>{bridgeStatus.daemon_pid ?? "—"}</dd>
              </div>
            </dl>
            <div className="remote-panel-actions">
              <button
                type="button"
                className="btn primary sm"
                onClick={() => void handleUseLocal()}
                disabled={!targetIsWsl || busy !== null || localBusy}
              >
                <Monitor size={14} />
                {localBusy ? t("remote.switching") : t("remote.connectLocal")}
              </button>
              {targetIsWsl ? (
                <span className="remote-soft-note">
                  {t("remote.localKeepsWsl")}
                </span>
              ) : null}
            </div>
          </section>

          <section className="card remote-panel">
            <div className="remote-panel-head">
              <div className="remote-panel-title">
                <span className="remote-icon-box">
                  <Monitor size={17} />
                </span>
                <div>
                  <span className="remote-eyebrow">{t("remote.localDaemon")}</span>
                  <h2>{t("remote.localTarget")}</h2>
                </div>
              </div>
              <StatusBadge
                tone={localRunning ? "success" : "neutral"}
                dot
              >
                {localRunning
                  ? t("remote.localRunning")
                  : t("remote.localStopped")}
              </StatusBadge>
            </div>
            <p className="remote-panel-desc">
              {localRunning
                ? t("remote.localRunningHint")
                : t("remote.localStoppedHint")}
            </p>
            <dl className="remote-meta-grid compact">
              <div>
                <dt>{t("remote.clientVersion")}</dt>
                <dd>{localVersion ?? "—"}</dd>
              </div>
              <div>
                <dt>{t("remote.binary")}</dt>
                <dd
                  className="mono"
                  title={daemonControl?.binary_path ?? undefined}
                >
                  {daemonControl?.binary_path ?? "—"}
                </dd>
              </div>
            </dl>
          </section>
        </div>

        <section className="remote-section">
          <div className="remote-section-head">
            <div>
              <h2>{t("remote.wslTitle")}</h2>
              <p>{t("remote.wslSubtitle")}</p>
            </div>
          </div>

          {loadError ? (
            <div className="inline-warning remote-alert" role="alert">
              <AlertTriangle size={15} />
              <span>{loadError}</span>
            </div>
          ) : null}

          {overview && !overview.supported ? (
            <EmptyState
              compact
              icon={<HardDrive size={20} />}
              title={t("remote.unsupported")}
              description={t("remote.unsupportedHint")}
            />
          ) : overview && !overview.available ? (
            <EmptyState
              compact
              icon={<AlertTriangle size={20} />}
              title={t("remote.wslUnavailable")}
              description={overview.error ?? t("remote.emptyBody")}
              action={
                <button
                  type="button"
                  className="btn secondary sm"
                  onClick={() => void refreshWsl()}
                >
                  <RefreshCw size={14} />
                  {t("remote.retry")}
                </button>
              }
            />
          ) : loading && !overview ? (
            <div className="remote-loading" role="status">
              <span className="spinner small" />
              {t("remote.detecting")}
            </div>
          ) : distributions.length === 0 ? (
            <EmptyState
              compact
              icon={<HardDrive size={20} />}
              title={t("remote.emptyTitle")}
              description={t("remote.emptyBody")}
            />
          ) : (
            <div className="remote-distro-list">
              {distributions.map((distribution) => {
                const name = distribution.name;
                const connected =
                  bridgeStatus.daemon_connected &&
                  targetIsWsl &&
                  activeDistro === name;
                const client = clientStatusPresentation(distribution, t);
                const action = busy?.distro === name ? busy.action : null;
                const globalBusy = busy !== null || localBusy;
                return (
                  <article
                    key={name}
                    className={`card remote-distro-card${connected ? " connected" : ""}`}
                  >
                    <div className="remote-distro-main">
                      <div className="remote-distro-head">
                        <div className="remote-distro-title">
                          <span className="remote-icon-box">
                            <HardDrive size={16} />
                          </span>
                          <div>
                            <div className="remote-distro-name-row">
                              <h3 title={name}>{name}</h3>
                              {distribution.is_default ? (
                                <span className="remote-tag">
                                  {t("remote.default")}
                                </span>
                              ) : null}
                              {distribution.wsl_version ? (
                                <span className="remote-tag">
                                  {t("remote.wslVersion", {
                                    version: distribution.wsl_version,
                                  })}
                                </span>
                              ) : null}
                            </div>
                            <div className="remote-distro-badges">
                              <StatusBadge
                                tone={distribution.running ? "success" : "neutral"}
                                dot
                              >
                                {distribution.running
                                  ? t("remote.running")
                                  : t("remote.stopped")}
                              </StatusBadge>
                              <StatusBadge tone={client.tone} dot={client.dot}>
                                {client.label}
                              </StatusBadge>
                              {connected ? (
                                <StatusBadge tone="success" dot>
                                  {t("remote.connectedBadge")}
                                </StatusBadge>
                              ) : null}
                            </div>
                          </div>
                        </div>
                      </div>

                      <p className="remote-distro-desc">
                        {distribution.client_running
                          ? t("remote.clientRunningHint")
                          : distribution.running
                            ? t("remote.clientStoppedHint")
                            : t("remote.distroStoppedHint")}
                      </p>

                      {distribution.message ? (
                        <div className="inline-warning remote-alert" role="status">
                          <AlertTriangle size={14} />
                          <span>{distribution.message}</span>
                        </div>
                      ) : null}

                      <dl className="remote-distro-meta">
                        {distribution.pid ? (
                          <div>
                            <dt>{t("remote.clientPid")}</dt>
                            <dd>{distribution.pid}</dd>
                          </div>
                        ) : null}
                        {distribution.endpoint ? (
                          <div>
                            <dt>{t("remote.endpoint")}</dt>
                            <dd className="mono" title={distribution.endpoint}>
                              {distribution.endpoint}
                            </dd>
                          </div>
                        ) : null}
                        {distribution.data_dir ? (
                          <div>
                            <dt>{t("remote.dataDir")}</dt>
                            <dd className="mono" title={distribution.data_dir}>
                              {distribution.data_dir}
                            </dd>
                          </div>
                        ) : null}
                        {distribution.installed_version ? (
                          <div>
                            <dt>{t("remote.clientVersion")}</dt>
                            <dd>{distribution.installed_version}</dd>
                          </div>
                        ) : null}
                      </dl>

                      <p className="remote-keep-hint">
                        {distribution.installed === false ||
                        distribution.version_matches === false
                          ? t("remote.autoInstallHint")
                          : t("remote.keepAliveHint")}
                      </p>
                    </div>

                    <div className="remote-distro-actions">
                      {distribution.client_running ? (
                        <button
                          type="button"
                          className="btn secondary sm"
                          onClick={() => void handleStop(name)}
                          disabled={globalBusy}
                        >
                          {action === "stop" ? (
                            <span className="spinner small" />
                          ) : (
                            <Square size={13} />
                          )}
                          {action === "stop"
                            ? t("remote.stopping")
                            : t("remote.stop")}
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="btn secondary sm"
                          onClick={() => void handleStart(name)}
                          disabled={globalBusy}
                        >
                          {action === "start" ? (
                            <span className="spinner small" />
                          ) : (
                            <Play size={13} />
                          )}
                          {action === "start"
                            ? t("remote.starting")
                            : t("remote.start")}
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn primary sm"
                        onClick={() => void handleConnect(name)}
                        disabled={globalBusy || connected}
                      >
                        {action === "connect" ? (
                          <span className="spinner small" />
                        ) : connected ? (
                          <CheckCircle2 size={14} />
                        ) : (
                          <Plug size={14} />
                        )}
                        {action === "connect"
                          ? t("remote.connecting")
                          : connected
                            ? t("remote.connectedBadge")
                            : t("remote.connect")}
                      </button>
                    </div>
                  </article>
                );
              })}
            </div>
          )}
        </section>

        <section className="card remote-share-card">
          <div className="remote-panel-head">
            <div className="remote-panel-title">
              <span className="remote-icon-box">
                <Share2 size={16} />
              </span>
              <div>
                <span className="remote-eyebrow">{t("remote.shareEyebrow")}</span>
                <h2>{t("remote.shareTitle")}</h2>
              </div>
            </div>
            <div className="remote-share-target">
              <label className="field-label" htmlFor="remote-share-distro">
                {t("remote.shareTarget")}
              </label>
              <select
                id="remote-share-distro"
                className="select"
                value={selectedDistro}
                onChange={(event) => setSelectedDistro(event.target.value)}
                disabled={distributions.length === 0 || busy !== null}
              >
                {distributions.length === 0 ? (
                  <option value="">{t("remote.noDistroOption")}</option>
                ) : null}
                {distributions.map((distribution) => (
                  <option key={distribution.name} value={distribution.name}>
                    {distribution.name}
                  </option>
                ))}
              </select>
            </div>
          </div>
          <p className="remote-panel-desc">{t("remote.shareSubtitle")}</p>

          <div className="remote-share-grid">
            <div className="remote-share-options">
              <label className="toggle-row">
                <input
                  type="checkbox"
                  checked={sharePreferences.credentials}
                  onChange={(event) =>
                    updateShare("credentials", event.target.checked)
                  }
                />
                <span>
                  <strong>{t("remote.shareCredentials")}</strong>
                  <small>{t("remote.shareCredentialsHint")}</small>
                </span>
              </label>
              <label className="toggle-row">
                <input
                  type="checkbox"
                  checked={sharePreferences.hosts}
                  onChange={(event) =>
                    updateShare("hosts", event.target.checked)
                  }
                />
                <span>
                  <strong>{t("remote.shareHosts")}</strong>
                  <small>{t("remote.shareHostsHint")}</small>
                </span>
              </label>
              <label className="toggle-row">
                <input
                  type="checkbox"
                  checked={sharePreferences.servers}
                  onChange={(event) =>
                    updateShare("servers", event.target.checked)
                  }
                />
                <span>
                  <strong>{t("remote.shareServers")}</strong>
                  <small>{t("remote.shareServersHint")}</small>
                </span>
              </label>
            </div>

            <div className="remote-share-controls">
              <div className="field">
                <span className="field-label">{t("remote.shareDirection")}</span>
                <div className="segmented" role="group" aria-label={t("remote.shareDirection")}>
                  <button
                    type="button"
                    className={`segment${sharePreferences.direction === "to_wsl" ? " active" : ""}`}
                    onClick={() => updateShare("direction", "to_wsl")}
                  >
                    {t("remote.directionToWsl")}
                  </button>
                  <button
                    type="button"
                    className={`segment${sharePreferences.direction === "from_wsl" ? " active" : ""}`}
                    onClick={() => updateShare("direction", "from_wsl")}
                  >
                    {t("remote.directionFromWsl")}
                  </button>
                </div>
              </div>
              <label className="toggle-row remote-auto-sync">
                <input
                  type="checkbox"
                  checked={sharePreferences.auto_sync}
                  onChange={(event) =>
                    updateShare("auto_sync", event.target.checked)
                  }
                />
                <span>
                  <strong>{t("remote.autoSync")}</strong>
                  <small>{t("remote.autoSyncHint")}</small>
                </span>
              </label>
              <button
                type="button"
                className="btn primary sm"
                onClick={() => void handleSync()}
                disabled={
                  busy !== null ||
                  localBusy ||
                  !selectedDistro ||
                  !sharePreferences.credentials &&
                    !sharePreferences.hosts &&
                    !sharePreferences.servers
                }
              >
                {busy?.action === "sync" ? (
                  <span className="spinner small" />
                ) : (
                  <Share2 size={14} />
                )}
                {busy?.action === "sync"
                  ? t("remote.syncing")
                  : t("remote.syncNow")}
              </button>
            </div>
          </div>

          {lastSync ? (
            <div className="remote-sync-result" role="status">
              <CheckCircle2 size={15} />
              <div>
                <strong>
                  {t("remote.lastSync", { name: lastSync.distro })}
                </strong>
                <span>
                  {t("remote.syncSummary", {
                    credentials: lastSync.result.credentials_imported,
                    credentialsSkipped: lastSync.result.credentials_skipped,
                    created: lastSync.result.hosts_created,
                    updated: lastSync.result.hosts_updated,
                    serversCreated: lastSync.result.servers_created,
                    serversUpdated: lastSync.result.servers_updated,
                  })}
                </span>
                {lastSync.result.warnings.length > 0 ? (
                  <small>
                    {t("remote.syncWarnings", {
                      count: lastSync.result.warnings.length,
                    })}
                    : {lastSync.result.warnings[0]}
                  </small>
                ) : null}
              </div>
            </div>
          ) : null}
        </section>
      </div>
    </div>
  );
}
