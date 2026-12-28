import type { LucideIcon } from "lucide-react";
import {
  AlertTriangle,
  ArrowLeftRight,
  FileUp,
  Globe2,
  Languages,
  LayoutDashboard,
  Monitor,
  Moon,
  Play,
  RefreshCw,
  Server,
  Settings,
  SquareTerminal,
  Sun,
} from "lucide-react";
import { Toasts } from "./components/Toasts";
import { useI18n, type MessageKey } from "./i18n";
import { FilesPage } from "./pages/FilesPage";
import { ForwardPage } from "./pages/ForwardPage";
import { HostsPage } from "./pages/hosts/HostsPage";
import { NetworkPage } from "./pages/NetworkPage";
import { OverviewPage } from "./pages/OverviewPage";
import { SessionsPage } from "./pages/sessions/SessionsPage";
import { SettingsPage } from "./pages/SettingsPage";
import { useAppStore, type ViewId } from "./state/store";
import { useTheme } from "./state/theme";
import { formatDateTime } from "./utils/format";
import {
  SYSTEM_VIEWS,
  WORKSPACE_VIEWS,
  type HostsSection,
} from "./utils/navigation";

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
    sessions,
    forwards,
    activeView,
    hostsSection,
    setHostsSection,
    navigate,
    refreshAll,
    refreshing,
    lastRefreshAt,
    reconnectBridge,
    startDaemon,
  } = useAppStore();

  const activeMeta = VIEW_META[activeView];
  const openSessions = sessions.filter(
    (session) => session.status !== "closed" && session.status !== "failed",
  ).length;
  const dotClass = bridgeStatus.daemon_connected
    ? "online"
    : bridgeStatus.state === "connecting" ||
        bridgeStatus.state === "reconnecting"
      ? "pending"
      : "offline";
  const bridgeLabel = bridgeStatus.daemon_connected
    ? t("connection.online")
    : bridgeStatus.state === "connecting"
      ? t("connection.connecting")
      : bridgeStatus.state === "reconnecting"
        ? t("connection.reconnecting")
        : t("connection.offline");
  const ThemeIcon =
    preference === "system" ? Monitor : preference === "light" ? Sun : Moon;
  const version =
    versionInfo?.version ?? health?.version ?? bridgeStatus.daemon_version ?? "0.1.0";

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

  const hostsSubnavItems: Array<{
    id: HostsSection;
    label: MessageKey;
    icon: LucideIcon;
    count?: number | null;
  }> = [
    {
      id: "list",
      label: "nav.hosts.tabHosts",
      icon: Server,
      count: hosts.length > 0 ? hosts.length : null,
    },
    {
      id: "sessions",
      label: "nav.hosts.tabSessions",
      icon: SquareTerminal,
      count: openSessions > 0 ? openSessions : null,
    },
    {
      id: "files",
      label: "nav.hosts.tabFiles",
      icon: FileUp,
    },
  ];

  const renderNavItem = (view: ViewId) => {
    const meta = VIEW_META[view];
    const Icon = meta.icon;
    const badge = badgeFor(view);
    return (
      <button
        key={view}
        type="button"
        className={`nav-item${activeView === view ? " active" : ""}`}
        onClick={() => navigate(view)}
        title={`${t(meta.title)} — ${t(meta.subtitle)}`}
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
      <div className="app-shell">
        <aside className="sidebar">
          <div className="sidebar-brand">
            <div className="brand-mark" aria-hidden="true">
              V
            </div>
            <div className="brand-copy">
              <strong>Skein</strong>
              <span>{t("app.subtitle")}</span>
            </div>
          </div>

          <nav className="sidebar-nav" aria-label="main navigation">
            <div className="nav-group">
              <div className="nav-section-label">{t("nav.section.manage")}</div>
              {WORKSPACE_VIEWS.map(renderNavItem)}
            </div>
            <div className="nav-group">
              <div className="nav-section-label">{t("nav.section.system")}</div>
              {SYSTEM_VIEWS.map(renderNavItem)}
            </div>
          </nav>

          <div className="sidebar-footer">
            <div className="bridge-pill" title={bridgeStatus.endpoint}>
              <span className={`bridge-dot ${dotClass}`} />
              <span>{bridgeLabel}</span>
            </div>
            <div className="sidebar-tools">
              <button
                type="button"
                className="sidebar-tool"
                onClick={cyclePreference}
                title={`${t("theme.switch")}: ${t(`theme.${preference}`)}`}
              >
                <ThemeIcon size={14} />
                <span>{t(`theme.${preference}`)}</span>
              </button>
              <button
                type="button"
                className="sidebar-tool"
                onClick={toggleLanguage}
                title={t("language.switch")}
              >
                <Languages size={14} />
                <span>{language === "zh" ? t("language.en") : t("language.zh")}</span>
              </button>
            </div>
            <div className="sidebar-version">
              <span>v{version}</span>
              <span>IPC v{bridgeStatus.protocol_version ?? health?.protocol_version ?? 1}</span>
            </div>
          </div>
        </aside>

        <div className="workspace">
          <header className="topbar">
            <div className="topbar-title">
              <p className="eyebrow">{t("app.localFirst")}</p>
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
          </header>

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

          {activeView === "hosts" ? (
            <div
              className="view-subnav"
              role="tablist"
              aria-label={t("nav.hosts.tabsLabel")}
            >
              {hostsSubnavItems.map((item) => {
                const Icon = item.icon;
                return (
                  <button
                    key={item.id}
                    type="button"
                    role="tab"
                    aria-selected={hostsSection === item.id}
                    className={`view-subtab${hostsSection === item.id ? " active" : ""}`}
                    onClick={() => setHostsSection(item.id)}
                  >
                    <Icon size={14} />
                    <span>{t(item.label)}</span>
                    {item.count !== undefined && item.count !== null ? (
                      <span className="tab-count">{item.count}</span>
                    ) : null}
                  </button>
                );
              })}
            </div>
          ) : null}

          <main className="content">
            <div
              className={
                activeView === "hosts" && hostsSection === "sessions"
                  ? "page-layer"
                  : "page-layer hidden"
              }
            >
              <SessionsPage
                active={activeView === "hosts" && hostsSection === "sessions"}
              />
            </div>
            {activeView === "overview" ? (
              <div className="page-layer">
                <OverviewPage />
              </div>
            ) : null}
            {activeView === "hosts" && hostsSection === "list" ? (
              <div className="page-layer">
                <HostsPage />
              </div>
            ) : null}
            {activeView === "hosts" && hostsSection === "files" ? (
              <div className="page-layer">
                <FilesPage />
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
