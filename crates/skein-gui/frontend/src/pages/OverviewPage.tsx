import { useEffect, useMemo, useState } from "react";
import {
  ArrowLeftRight,
  ArrowRight,
  Globe2,
  Plus,
  Server,
  SquareTerminal,
} from "lucide-react";
import type { Host } from "../api/types";
import { EmptyState, StatusBadge } from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import { formatDateTime } from "../utils/format";

export function OverviewPage() {
  const { t, locale } = useI18n();
  const {
    bridgeStatus,
    health,
    hosts,
    networkStatus,
    forwards,
    navigate,
    openHostSession,
    refreshHealth,
  } = useAppStore();
  const [connectingId, setConnectingId] = useState<string | null>(null);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refreshHealth().catch(() => {});
  }, [bridgeStatus.daemon_connected, refreshHealth]);

  const recentHosts = useMemo(
    () =>
      [...hosts]
        .sort((left, right) => right.updated_at.localeCompare(left.updated_at))
        .slice(0, 4),
    [hosts],
  );
  const activeForwards = forwards.filter(
    (forward) => forward.status === "active",
  ).length;
  const virtualInterface = networkStatus?.virtual_interface ?? null;
  const interfacePresent = Boolean(virtualInterface?.present);
  const interfaceName = interfacePresent
    ? (virtualInterface?.interface_name ?? "Skein")
    : t("overview.statusNotCreated");
  const localVirtualIp =
    virtualInterface?.local_virtual_ip ??
    networkStatus?.local_node?.virtual_ip ??
    null;
  const daemonOnline = bridgeStatus.daemon_connected;

  const handleConnect = async (host: Host) => {
    setConnectingId(host.id);
    try {
      await openHostSession(host);
    } finally {
      setConnectingId(null);
    }
  };

  return (
    <div className="page overview-page">
      <section className="overview-hero">
        <div>
          <h2>{t("overview.heroTitle")}</h2>
          <p>{t("overview.heroBody")}</p>
        </div>
        <StatusBadge
          tone={daemonOnline ? "success" : "danger"}
          dot
          pulse={!daemonOnline && bridgeStatus.state === "reconnecting"}
        >
          {daemonOnline ? t("connection.online") : t("connection.offline")}
        </StatusBadge>
      </section>

      <section className="task-grid" aria-label={t("overview.title")}>
        <article className="task-card">
          <div className="task-icon">
            <Server size={20} />
          </div>
          <div className="task-copy">
            <h3>{t("overview.taskSshTitle")}</h3>
            <p>{t("overview.taskSshBody")}</p>
          </div>
          <button
            type="button"
            className="btn primary"
            onClick={() => navigate("hosts")}
          >
            {t("overview.taskSshAction")}
            <ArrowRight size={14} />
          </button>
        </article>
        <article className="task-card">
          <div className="task-icon blue">
            <Globe2 size={20} />
          </div>
          <div className="task-copy">
            <h3>{t("overview.taskNetworkTitle")}</h3>
            <p>{t("overview.taskNetworkBody")}</p>
          </div>
          <button
            type="button"
            className="btn secondary"
            onClick={() => navigate("network")}
          >
            {t("overview.taskNetworkAction")}
            <ArrowRight size={14} />
          </button>
        </article>
        <article className="task-card">
          <div className="task-icon violet">
            <ArrowLeftRight size={20} />
          </div>
          <div className="task-copy">
            <h3>{t("overview.taskForwardTitle")}</h3>
            <p>{t("overview.taskForwardBody")}</p>
          </div>
          <button
            type="button"
            className="btn secondary"
            onClick={() => navigate("forward")}
          >
            {t("overview.taskForwardAction")}
            <ArrowRight size={14} />
          </button>
        </article>
      </section>

      <section
        className="card overview-status-card"
        aria-label={t("overview.statusTitle")}
      >
        <div className="card-header">
          <div>
            <h3>{t("overview.statusTitle")}</h3>
          </div>
        </div>
        <div className="card-body">
          <dl className="overview-status-grid">
            <div className="overview-status-item">
              <dt>{t("overview.statusDaemon")}</dt>
              <dd>
                <StatusBadge tone={daemonOnline ? "success" : "danger"} dot>
                  {daemonOnline
                    ? t("connection.online")
                    : t("connection.offline")}
                </StatusBadge>
                <span className="overview-status-detail">
                  {daemonOnline && health
                    ? t("overview.pid", { pid: health.pid })
                    : t("overview.offlineHint")}
                </span>
              </dd>
            </div>
            <div className="overview-status-item">
              <dt>{t("overview.statusInterface")}</dt>
              <dd>
                <strong className={interfacePresent ? "mono" : "text-muted"}>
                  {interfaceName}
                </strong>
                <span className="overview-status-detail">
                  {interfacePresent
                    ? virtualInterface?.up
                      ? t("overview.statusInterfaceUp")
                      : t("overview.statusInterfaceDown")
                    : t("overview.statusNoNetwork")}
                </span>
              </dd>
            </div>
            <div className="overview-status-item">
              <dt>{t("overview.statusLocalIp")}</dt>
              <dd>
                <strong className={localVirtualIp ? "mono" : "text-muted"}>
                  {localVirtualIp ?? "—"}
                </strong>
                <span className="overview-status-detail">
                  {networkStatus?.network_name ?? t("overview.statusNoNetwork")}
                </span>
              </dd>
            </div>
            <div className="overview-status-item">
              <dt>{t("overview.statusActiveForwards")}</dt>
              <dd>
                <strong>
                  {t("overview.statusForwardsValue", {
                    count: activeForwards,
                  })}
                </strong>
                <span className="overview-status-detail">
                  {t("nav.forward")}
                </span>
              </dd>
            </div>
          </dl>
        </div>
      </section>

      <section className="card overview-recent-card">
        <div className="card-header">
          <div>
            <h3>{t("overview.recentHostsTitle")}</h3>
            <p>{t("overview.recentHostsDesc")}</p>
          </div>
          {hosts.length > 0 ? (
            <button
              type="button"
              className="btn sm ghost"
              onClick={() => navigate("hosts")}
            >
              {t("overview.viewAllHosts")}
              <ArrowRight size={13} />
            </button>
          ) : null}
        </div>
        {recentHosts.length === 0 ? (
          <div className="card-body">
            <EmptyState
              compact
              icon={<Server size={22} />}
              title={t("overview.noHostsTitle")}
              description={t("overview.noHostsBody")}
              action={
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => navigate("hosts", "new-host")}
                >
                  <Plus size={14} />
                  {t("overview.addFirstHost")}
                </button>
              }
            />
          </div>
        ) : (
          <div className="recent-host-list">
            {recentHosts.map((host) => (
              <div key={host.id} className="recent-host-row">
                <span className="host-avatar">
                  <Server size={16} />
                </span>
                <div className="recent-host-main">
                  <div className="recent-host-name" title={host.name}>
                    {host.name}
                  </div>
                  <div
                    className="recent-host-address mono"
                    title={`${host.username}@${host.hostname}:${host.port}`}
                  >
                    {host.username}@{host.hostname}:{host.port}
                  </div>
                </div>
                <span className="recent-host-time muted">
                  {formatDateTime(host.updated_at, locale)}
                </span>
                <button
                  type="button"
                  className="btn secondary sm"
                  disabled={connectingId === host.id}
                  onClick={() => void handleConnect(host)}
                >
                  {connectingId === host.id ? (
                    <span className="spinner small" />
                  ) : (
                    <SquareTerminal size={14} />
                  )}
                  {connectingId === host.id
                    ? t("overview.connectingHost")
                    : t("overview.connectHost")}
                </button>
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
