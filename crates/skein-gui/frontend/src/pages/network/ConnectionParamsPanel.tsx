import type { ReactNode } from "react";
import type { PathKind } from "../../api/types";
import { CopyButton, StatusBadge } from "../../components/ui";
import { useI18n } from "../../i18n";

export type ConnectionPath = PathKind | "failed";

export interface ConnectionParamsValue {
  nodeName: string;
  nodeId?: string | null;
  virtualIp?: string | null;
  online?: boolean | null;
  path?: ConnectionPath | null;
  localAddress?: string | null;
  localAddressHint?: string;
}

export function connectionPathTone(
  path?: ConnectionPath | null,
): "success" | "info" | "warning" | "danger" | "neutral" {
  switch (path) {
    case "direct":
      return "success";
    case "relayed":
      return "info";
    case "connecting":
      return "warning";
    case "unreachable":
    case "failed":
      return "danger";
    default:
      return "neutral";
  }
}

export function ConnectionParamsPanel({
  value,
  title,
  footer,
  className,
}: {
  value: ConnectionParamsValue;
  title?: string;
  footer?: ReactNode;
  className?: string;
}) {
  const { t } = useI18n();
  const pathLabel = value.path
    ? t(`status.${value.path}` as Parameters<typeof t>[0])
    : t("connectionParams.pendingPath");
  return (
    <section
      className={`connection-params-panel${className ? ` ${className}` : ""}`}
      aria-label={t("connectionParams.title")}
    >
      <div className="result-panel-head">
        <strong>{title ?? t("connectionParams.title")}</strong>
        <StatusBadge tone={connectionPathTone(value.path)} dot={Boolean(value.path)}>
          {pathLabel}
        </StatusBadge>
      </div>
      <dl className="wizard-summary" style={{ marginTop: 8 }}>
        <div className="wizard-summary-row">
          <dt>{t("connectionParams.nodeName")}</dt>
          <dd>{value.nodeName || "—"}</dd>
        </div>
        <div className="wizard-summary-row">
          <dt>{t("connectionParams.nodeId")}</dt>
          <dd className="row wrap" style={{ gap: 6 }}>
            <span className="mono">{value.nodeId || "—"}</span>
            {value.nodeId ? (
              <CopyButton text={value.nodeId} label={t("connectionParams.copyNodeId")} />
            ) : null}
          </dd>
        </div>
        <div className="wizard-summary-row">
          <dt>{t("connectionParams.virtualIp")}</dt>
          <dd className="mono">
            {value.virtualIp || t("connectionParams.virtualIpPending")}
          </dd>
        </div>
        <div className="wizard-summary-row">
          <dt>{t("connectionParams.online")}</dt>
          <dd>
            {value.online == null ? (
              <span className="muted">{t("connectionParams.onlineUnknown")}</span>
            ) : (
              <StatusBadge tone={value.online ? "success" : "neutral"} dot>
                {value.online
                  ? t("network.nodeOnline")
                  : t("network.nodeOffline")}
              </StatusBadge>
            )}
          </dd>
        </div>
        <div className="wizard-summary-row">
          <dt>{t("connectionParams.p2pPath")}</dt>
          <dd>
            <StatusBadge tone={connectionPathTone(value.path)} dot={Boolean(value.path)}>
              {pathLabel}
            </StatusBadge>
          </dd>
        </div>
        <div className="wizard-summary-row">
          <dt>{t("connectionParams.localAddress")}</dt>
          <dd className="row wrap" style={{ gap: 6 }}>
            {value.localAddress ? (
              <>
                <span className="mono">{value.localAddress}</span>
                <CopyButton
                  text={value.localAddress}
                  label={t("connectionParams.copyLocalAddress")}
                />
              </>
            ) : (
              <span className="muted">
                {value.localAddressHint ?? t("connectionParams.localAddressPending")}
              </span>
            )}
          </dd>
        </div>
      </dl>
      {footer ? <div style={{ marginTop: 10 }}>{footer}</div> : null}
    </section>
  );
}
