import type { LucideIcon } from "lucide-react";
import {
  AlertTriangle,
  ArrowLeftRight,
  Globe2,
  Languages,
  LayoutDashboard,
  Laptop,
  Monitor,
  Moon,
  Play,
  RefreshCw,
  Server,
  Settings,
  Sun,
} from "lucide-react";
import { Toasts } from "./components/Toasts";
import { useI18n, type MessageKey } from "./i18n";
import { ForwardPage } from "./pages/ForwardPage";
import { HostsPage } from "./pages/hosts/HostsPage";
import { NetworkPage } from "./pages/NetworkPage";
import { OverviewPage } from "./pages/OverviewPage";
import { RemoteHostsPage } from "./pages/RemoteHostsPage";
import { SettingsPage } from "./pages/SettingsPage";
import { useAppStore, type ViewId } from "./state/store";
import { useTheme } from "./state/theme";
import { formatDateTime } from "./utils/format";
import { SYSTEM_VIEWS, WORKSPACE_VIEWS } from "./utils/navigation";

interface ViewMeta {
  title: MessageKey;
  subtitle: MessageKey;
  icon: LucideIcon;
}

const VIEW_META: Record<ViewId, ViewMeta> = {
  overview: {
    title: "nav.overview",
    subtitle: "nav.overview.subtitle",
    icon: LayoutDashboard,
  },
  hosts: {
    title: "nav.hosts",
    subtitle: "nav.hosts.subtitle",
    icon: Server,
  },
  network: {
    title: "nav.network",
    subtitle: "nav.network.subtitle",
    icon: Globe2,
  },
  forward: {
    title: "nav.forward",
    subtitle: "nav.forward.subtitle",
    icon: ArrowLeftRight,
  },
  remote: {
    title: "nav.remote",
    subtitle: "nav.remote.subtitle",
    icon: Laptop,
  },
  settings: {
    title: "nav.settings",
    subtitle: "nav.settings.subtitle",
    icon: Settings,
  },
};

export default function App() {
  const { t, language, locale, toggleLanguage } = useI18n();
  const { preference, cyclePreference } = useTheme();
  const {
    bridgeStatus,
    bridgeStatusKnown,
    daemonControl,
    daemonStarting,
    health,
    versionInfo,
    hosts,
    forwards,
    activeView,
    navigate,
    refreshAll,
    refreshing,
    lastRefreshAt,
    reconnectBridge,
    startDaemon,
  } = useAppStore();

  const activeMeta = VIEW_META[activeView];
  const dotClass = bridgeStatus.daemon_connected
    ? "online"
    : bridgeStatus.state === "connecting" ||
        bridgeStatus.state === "reconnecting"
      ? "pending"
      : "offline";
  const wslDistribution =
    bridgeStatus.target_kind === "wsl" ? bridgeStatus.distribution : null;
  const bridgeLabel = bridgeStatus.daemon_connected
    ? wslDistribution
      ? t("connection.wslOnline", { name: wslDistribution })
      : t("connection.online")
    : bridgeStatus.state === "connecting"
      ? t("connection.connecting")
      : bridgeStatus.state === "reconnecting"
        ? t("connection.reconnecting")
        : t("connection.offline");
  const ThemeIcon =
    preference === "system" ? Monitor : preference === "light" ? Sun : Moon;
  const version =
    versionInfo?.version ?? health?.version ?? bridgeStatus.daemon_version ?? "0.1.0";
  const protocolVersion =
    bridgeStatus.protocol_version ?? health?.protocol_version ?? 1;

  const badgeFor = (view: ViewId): number | null => {
    if (view === "hosts") return hosts.length;
    if (view === "forward") {
      const activeForwards = forwards.filter(
        (forward) => forward.status === "active",
      ).length;
      return activeForwards > 0 ? activeForwards : null;
    }
    return null;
  };

  const renderNavItem = (view: ViewId) => {
    const meta = VIEW_META[view];
    const Icon = meta.icon;
    const badge = badgeFor(view);
    const active = activeView === view;
    return (
      <button
        key={view}
        type="button"
        className={`nav-item${active ? " active" : ""}`}
        onClick={() => navigate(view)}
        title={`${t(meta.title)} — ${t(meta.subtitle)}`}
        aria-label={t(meta.title)}
        aria-current={active ? "page" : undefined}
      >
        <span className="nav-icon">
          <Icon size={16} />
        </span>
        <span className="nav-copy">
          <span className="nav-label">{t(meta.title)}</span>
          <span className="nav-sub">{t(meta.subtitle)}</span>
        </span>
        {badge !== null ? <span className="nav-badge">{badge}</span> : null}
      </button>
    );
  };

  const showConnectionBanner =
    bridgeStatusKnown &&
    !bridgeStatus.daemon_connected &&
    bridgeStatus.state !== "connecting";

  return (
    <>
      <div
        className="app-shell"
        onContextMenu={(event) => event.preventDefault()}
      >
        <header className="app-menubar">
          <div className="menubar-brand">
            <div className="brand-mark" aria-hidden="true">
              S
            </div>
            <div className="brand-copy">
              <strong>Skein</strong>
              <span>{t("app.subtitle")}</span>
            </div>
          </div>

          <nav className="menubar-nav" aria-label="main navigation">
            {WORKSPACE_VIEWS.map(renderNavItem)}
            <span className="menubar-separator" aria-hidden="true" />
            {SYSTEM_VIEWS.map(renderNavItem)}
          </nav>

          <div className="menubar-actions">
            <div
              className="bridge-pill"
              title={bridgeStatus.endpoint}
              aria-label={bridgeLabel}
            >
              <span className={`bridge-dot ${dotClass}`} aria-hidden="true" />
              <span>{bridgeLabel}</span>
            </div>
            <button
              type="button"
              className="menubar-tool"
              onClick={cyclePreference}
              title={`${t("theme.switch")}: ${t(`theme.${preference}`)}`}
              aria-label={`${t("theme.switch")}: ${t(`theme.${preference}`)}`}
            >
              <ThemeIcon size={14} />
              <span>{t(`theme.${preference}`)}</span>
            </button>
            <button
              type="button"
              className="menubar-tool"
              onClick={toggleLanguage}
              title={t("language.switch")}
              aria-label={`${t("language.switch")}: ${
                language === "zh" ? t("language.en") : t("language.zh")
              }`}
            >
              <Languages size={14} />
              <span>
                {language === "zh" ? t("language.en") : t("language.zh")}
              </span>
            </button>
            <div
              className="menubar-version"
              title={`${t("app.version")} v${version} · IPC v${protocolVersion}`}
            >
              <span>v{version}</span>
              <span>IPC v{protocolVersion}</span>
            </div>
          </div>
        </header>

        <div className="workspace">
          {activeView !== "hosts" ? (
            <div className="topbar">
              <div className="topbar-title">
                <h1>{t(activeMeta.title)}</h1>
                <p className="topbar-subtitle">{t(activeMeta.subtitle)}</p>
              </div>
              <div className="topbar-actions">
                <span className="updated-at">
                  {t("common.lastUpdated")}{" "}
                  {lastRefreshAt ? formatDateTime(lastRefreshAt, locale) : "—"}
                </span>
                {!bridgeStatus.daemon_connected && bridgeStatusKnown ? (
                  <button
                    type="button"
                    className="btn secondary sm"
                    onClick={() => void reconnectBridge()}
                  >
                    {t("connection.reconnect")}
                  </button>
                ) : null}
                <button
                  type="button"
                  className="btn secondary sm"
                  onClick={() => void refreshAll()}
                  disabled={refreshing || !bridgeStatus.daemon_connected}
                >
                  <RefreshCw
                    size={14}
                    className={refreshing ? "spin-icon" : undefined}
                  />
                  {t("common.refresh")}
                </button>
              </div>
            </div>
          ) : null}

          {showConnectionBanner ? (
            <div className="connection-banner" role="alert">
              <AlertTriangle size={18} />
              <div className="connection-banner-copy">
                <strong>{t("connection.bannerTitle")}</strong>
                <p>{t("connection.bannerBody")}</p>
                <div className="connection-banner-meta">
                  <span>
                    {t("connection.endpoint")}: {bridgeStatus.endpoint}
                  </span>
                  <span>
                    {t("connection.dataDir")}: {bridgeStatus.data_dir}
                  </span>
                  {bridgeStatus.reconnect_attempts > 0 ? (
                    <span>
                      {t("connection.attempts")}: {bridgeStatus.reconnect_attempts}
                    </span>
                  ) : null}
                  {bridgeStatus.last_error ? (
                    <span>
                      [{bridgeStatus.last_error.code}] {bridgeStatus.last_error.message}
                    </span>
                  ) : null}
                  {daemonControl?.binary_path ? (
                    <span>
                      {t("connection.daemonBinary")}: {daemonControl.binary_path}
                    </span>
                  ) : null}
                  {daemonControl?.service_installed ? (
                    <span>
                      {t("connection.daemonService")}:{" "}
                      {daemonControl.service_active
                        ? t("connection.serviceActive")
                        : t("connection.serviceInstalled")}
                    </span>
                  ) : null}
                  {daemonControl?.message ? (
                    <span>{daemonControl.message}</span>
                  ) : null}
                </div>
              </div>
              <div className="connection-banner-actions">
                {bridgeStatus.target_kind === "wsl" ? (
                  <button
                    type="button"
                    className="btn primary sm"
                    onClick={() => navigate("remote")}
                  >
                    <Laptop size={14} />
                    {t("nav.remote")}
                  </button>
                ) : (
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
                )}
                <button
                  type="button"
                  className="btn secondary sm"
                  onClick={() => void reconnectBridge()}
                >
                  {t("connection.reconnect")}
                </button>
              </div>
            </div>
          ) : null}

          <main className="content">
            {activeView === "hosts" ? (
              <div className="page-layer">
                <HostsPage />
              </div>
            ) : null}
            {activeView === "overview" ? (
              <div className="page-layer">
                <OverviewPage />
              </div>
            ) : null}
            {activeView === "network" ? (
              <div className="page-layer">
                <NetworkPage />
              </div>
            ) : null}
            {activeView === "forward" ? (
              <div className="page-layer">
                <ForwardPage />
              </div>
            ) : null}
            {activeView === "remote" ? (
              <div className="page-layer">
                <RemoteHostsPage />
              </div>
            ) : null}
            {activeView === "settings" ? (
              <div className="page-layer">
                <SettingsPage />
              </div>
            ) : null}
          </main>
        </div>
      </div>
      <Toasts />
    </>
  );
}
