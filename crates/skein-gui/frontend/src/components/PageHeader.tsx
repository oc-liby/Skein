import type { ReactNode } from "react";
import { RefreshCw } from "lucide-react";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import { formatDateTime } from "../utils/format";

export interface PageHeaderProps {
  title: string;
  subtitle: string;
  className?: string;
  beforeRefresh?: ReactNode;
  afterRefresh?: ReactNode;
  onRefresh?: () => void | Promise<void>;
  refreshing?: boolean;
  refreshDisabled?: boolean;
  refreshLabel?: string;
}

export function PageHeader({
  title,
  subtitle,
  className,
  beforeRefresh,
  afterRefresh,
  onRefresh,
  refreshing: refreshingOverride,
  refreshDisabled,
  refreshLabel,
}: PageHeaderProps) {
  const { t, locale } = useI18n();
  const store = useAppStore();
  const bridgeStatus = store.bridgeStatus;
  const bridgeStatusKnown = store.bridgeStatusKnown;
  const lastRefreshAt = store.lastRefreshAt ?? null;
  const refreshing = refreshingOverride ?? store.refreshing ?? false;
  const refreshAction = onRefresh ?? store.refreshAll;
  const canRefresh =
    typeof refreshAction === "function" &&
    Boolean(bridgeStatus?.daemon_connected);
  const canReconnect =
    Boolean(bridgeStatusKnown) &&
    Boolean(bridgeStatus) &&
    !bridgeStatus?.daemon_connected &&
    typeof store.reconnectBridge === "function";

  return (
    <div className={`topbar page-header${className ? ` ${className}` : ""}`}>
      <div className="topbar-title">
        <h1>{title}</h1>
        <p className="topbar-subtitle">{subtitle}</p>
      </div>
      <div className="topbar-actions">
        <span className="updated-at">
          {t("common.lastUpdated")}{" "}
          {lastRefreshAt ? formatDateTime(lastRefreshAt, locale) : "—"}
        </span>
        {canReconnect ? (
          <button
            type="button"
            className="btn secondary"
            onClick={() => void store.reconnectBridge()}
          >
            {t("connection.reconnect")}
          </button>
        ) : null}
        {beforeRefresh}
        <button
          type="button"
          className="btn secondary"
          onClick={() => void refreshAction?.()}
          disabled={refreshDisabled ?? (refreshing || !canRefresh)}
        >
          <RefreshCw
            size={14}
            className={refreshing ? "spin-icon" : undefined}
          />
          {refreshLabel ?? t("common.refresh")}
        </button>
        {afterRefresh}
      </div>
    </div>
  );
}
