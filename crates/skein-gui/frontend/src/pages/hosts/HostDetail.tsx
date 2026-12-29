import {
  ArrowUpRight,
  Edit3,
  FolderUp,
  KeyRound,
  Play,
  RefreshCw,
  Rocket,
  ShieldCheck,
  SquareTerminal,
  Trash2,
} from "lucide-react";
import type {
  CredentialMetadata,
  Host,
  Operation,
} from "../../api/types";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import {
  formatDateTime,
  formatDuration,
  shortId,
} from "../../utils/format";
import {
  CopyButton,
  InlineError,
  ProgressBar,
  StatusBadge,
  operationTone,
} from "../../components/ui";

function policyTone(policy: string) {
  if (policy === "strict") return "success" as const;
  if (policy === "insecure") return "danger" as const;
  return "info" as const;
}

export function HostDetail({
  host,
  credentials,
  allHosts,
  testing,
  testOperation,
  onEdit,
  onDelete,
  onTest,
  onOpenTerminal,
  onDeployAgent,
  onDeployServer,
  onTransfer,
  onCancelOperation,
  deployAgentDisabled = false,
}: {
  host: Host;
  credentials: CredentialMetadata[];
  allHosts: Host[];
  testing: boolean;
  testOperation: Operation | null;
  onEdit: () => void;
  onDelete: () => void;
  onTest: () => void;
  onOpenTerminal: () => void;
  onDeployAgent: () => void;
  onDeployServer: () => void;
  onTransfer: () => void;
  onCancelOperation: (id: string) => void;
  deployAgentDisabled?: boolean;
}) {
  const { t, locale } = useI18n();
  const { showToast } = useAppStore();

  const credential = credentials.find(
    (item) => item.id === host.credential_ref,
  );
  const proxyCredential = credentials.find(
    (item) => item.id === host.proxy_credential_ref,
  );
  const jumps = (host.jump_host_ids ?? []).map((id) => {
    const found = allHosts.find((candidate) => candidate.id === id);
    return { id, name: found?.name ?? shortId(id), address: found ? `${found.hostname}:${found.port}` : "" };
  });
  const algorithmEntries = Object.entries(host.ssh_algorithms ?? {}).filter(
    ([, values]) => values.length > 0,
  );
  const testResult =
    testOperation?.result &&
    typeof testOperation.result === "object" &&
    testOperation.result !== null
      ? (testOperation.result as Record<string, unknown>)
      : null;
  const testRunning =
    testOperation?.status === "queued" ||
    testOperation?.status === "running";

  return (
    <aside className="host-inspector" aria-label={host.name}>
      <div className="detail-header">
        <div className="detail-title">
          <div className="row wrap" style={{ gap: 6 }}>
            <h2>{host.name}</h2>
            {host.group ? (
              <StatusBadge tone="teal">{host.group.name}</StatusBadge>
            ) : (
              <StatusBadge tone="neutral">{t("hosts.unassigned")}</StatusBadge>
            )}
          </div>
          <p>
            {host.username}@{host.hostname}:{host.port}
          </p>
          {host.description ? (
            <p style={{ fontFamily: "var(--font-sans)", marginTop: 6 }}>
              {host.description}
            </p>
          ) : null}
        </div>
        <CopyButton
          text={host.id}
          label={t("hosts.copyId")}
          onCopied={() => showToast({ tone: "success", title: t("common.copiedToClipboard") })}
          onFailed={() => showToast({ tone: "warning", title: t("common.copyFailed") })}
        />
      </div>

      <div className="detail-actions">
        <button type="button" className="btn primary sm" onClick={onOpenTerminal}>
          <SquareTerminal size={14} />
          {t("hosts.openTerminal")}
        </button>
        <button
          type="button"
          className="btn secondary sm"
          disabled={deployAgentDisabled}
          title={
            deployAgentDisabled
              ? t("hosts.deployAgentNeedsServer")
              : undefined
          }
          onClick={onDeployAgent}
        >
          <Rocket size={14} />
          {t("hosts.deployAgent")}
        </button>
        <button type="button" className="btn secondary sm" onClick={onDeployServer}>
          <Rocket size={14} />
          {t("hosts.deployServer")}
        </button>
        <button
          type="button"
          className="btn secondary sm"
          onClick={onTest}
          disabled={testing || testRunning}
        >
          {testing || testRunning ? (
            <RefreshCw size={14} className="spin-icon" />
          ) : (
            <Play size={14} />
          )}
          {testing ? t("hosts.testing") : t("hosts.testConnection")}
        </button>
        <button type="button" className="btn ghost sm" onClick={onTransfer}>
          <FolderUp size={14} />
          {t("nav.files")}
        </button>
        <button type="button" className="btn ghost sm" onClick={onEdit}>
          <Edit3 size={14} />
          {t("common.edit")}
        </button>
        <button type="button" className="btn ghost sm" onClick={onDelete}>
          <Trash2 size={14} />
          {t("common.delete")}
        </button>
      </div>
      {deployAgentDisabled ? (
        <div className="inline-warning" role="status" style={{ marginTop: 10 }}>
          {t("hosts.deployAgentNeedsServer")}
        </div>
      ) : null}

      {testing || testOperation ? (
        <div className="test-panel">
          <div className="test-panel-head">
            <span className="row">
              <ShieldCheck size={14} />
              {t("hosts.testResult")}
            </span>
            {testOperation ? (
              <StatusBadge
                tone={operationTone(testOperation.status)}
                dot
                pulse={testRunning}
              >
                {t(
                  `status.${testOperation.status}` as Parameters<typeof t>[0],
                )}
              </StatusBadge>
            ) : (
              <StatusBadge tone="info" dot pulse>
                {t("status.queued")}
              </StatusBadge>
            )}
          </div>
          {!testOperation ? (
            <div className="muted" style={{ fontSize: 12 }}>
              {t("hosts.loadingTest")}
            </div>
          ) : null}
          {testOperation && testRunning ? (
            <div className="progress-row">
              <ProgressBar
                value={testOperation.progress ?? 0.2}
                animated
              />
              <span className="muted" style={{ fontSize: 12 }}>
                {testOperation.message ?? t("hosts.testing")}
              </span>
            </div>
          ) : null}
          {testOperation?.error ? (
            <InlineError
              message={`[${testOperation.error.code}] ${testOperation.error.message}`}
            />
          ) : null}
          {testResult ? (
            <div className="test-facts">
              {testResult.reachable !== undefined ? (
                <div className="test-fact">
                  <span>{t("hosts.testReachable")}</span>
                  <strong>
                    {testResult.reachable ? t("common.yes") : t("common.no")}
                  </strong>
                </div>
              ) : null}
              {testResult.authenticated !== undefined ? (
                <div className="test-fact">
                  <span>{t("hosts.testAuthenticated")}</span>
                  <strong>
                    {testResult.authenticated ? t("common.yes") : t("common.no")}
                  </strong>
                </div>
              ) : null}
              {typeof testResult.latency_ms === "number" ? (
                <div className="test-fact">
                  <span>{t("hosts.testLatency")}</span>
                  <strong>{formatDuration(testResult.latency_ms)}</strong>
                </div>
              ) : null}
              {typeof testResult.error_code === "string" ? (
                <div className="test-fact">
                  <span>{t("common.error")}</span>
                  <strong className="text-danger">{testResult.error_code}</strong>
                </div>
              ) : null}
              {typeof testResult.error === "string" ? (
                <div className="test-fact" style={{ gridColumn: "1 / -1" }}>
                  <span>{t("common.error")}</span>
                  <strong className="text-danger">{testResult.error}</strong>
                </div>
              ) : null}
              {Array.isArray(testResult.route) && testResult.route.length > 0 ? (
                <div className="test-fact" style={{ gridColumn: "1 / -1" }}>
                  <span>{t("hosts.testRoute")}</span>
                  <strong className="mono">
                    {(testResult.route as string[]).join(" → ")}
                  </strong>
                </div>
              ) : null}
            </div>
          ) : null}
          {testRunning && testOperation ? (
            <div style={{ marginTop: 8 }}>
              <button
                type="button"
                className="btn sm ghost"
                onClick={() => onCancelOperation(testOperation.id)}
              >
                {t("operations.cancel")}
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      <section className="detail-section">
        <h3>{t("hosts.connectionSection")}</h3>
        <dl className="detail-grid">
          <div>
            <div className="detail-label">{t("hosts.endpoint")}</div>
            <div className="detail-value mono">
              {host.username}@{host.hostname}:{host.port}
            </div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.credential")}</div>
            <div className="detail-value">
              {credential ? (
                <span className="row wrap" style={{ gap: 5 }}>
                  <KeyRound size={12} />
                  {credential.label}
                  <span className="muted mono">{shortId(credential.id, 8)}</span>
                </span>
              ) : host.credential_ref ? (
                <span className="mono">{shortId(host.credential_ref, 10)}</span>
              ) : (
                <span className="muted">{t("hosts.credentialNone")}</span>
              )}
            </div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.group")}</div>
            <div className="detail-value">
              {host.group?.name ?? t("hosts.unassigned")}
            </div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.tagsLabel")}</div>
            <div className="detail-value row wrap" style={{ gap: 4 }}>
              {host.tags.length > 0
                ? host.tags.map((tag) => (
                    <span key={tag} className="mini-tag">
                      {tag}
                    </span>
                  ))
                : t("hosts.notSet")}
            </div>
          </div>
          {host.network_node_id ? (
            <div className="full">
              <div className="detail-label">{t("hosts.networkNode")}</div>
              <div className="detail-value mono">{host.network_node_id}</div>
            </div>
          ) : null}
          <div className="full">
            <div className="detail-label">{t("common.id")}</div>
            <div className="detail-value mono">{host.id}</div>
          </div>
        </dl>
      </section>

      <section className="detail-section">
        <h3>{t("hosts.routeSection")}</h3>
        {jumps.length === 0 && !host.proxy_url ? (
          <StatusBadge tone="neutral">
            <ArrowUpRight size={12} />
            {t("hosts.direct")}
          </StatusBadge>
        ) : null}
        {jumps.length > 0 ? (
          <div className="jump-chain">
            {jumps.map((hop, index) => (
              <div key={hop.id} className="jump-hop">
                <span className="jump-index">{index + 1}</span>
                <span style={{ fontWeight: 500 }}>{hop.name}</span>
                {hop.address ? (
                  <span className="muted mono" style={{ fontSize: 12 }}>
                    {hop.address}
                  </span>
                ) : null}
              </div>
            ))}
          </div>
        ) : null}
        {host.proxy_url ? (
          <div style={{ marginTop: jumps.length > 0 ? 10 : 0 }}>
            <div className="detail-label">{t("hosts.proxy")}</div>
            <div className="detail-value mono">{host.proxy_url}</div>
            {host.proxy_credential_ref ? (
              <div className="detail-value muted">
                {proxyCredential?.label ?? shortId(host.proxy_credential_ref, 10)}
              </div>
            ) : null}
          </div>
        ) : null}
      </section>

      <section className="detail-section">
        <h3>{t("hosts.securitySection")}</h3>
        <dl className="detail-grid">
          <div>
            <div className="detail-label">{t("hosts.hostKeyPolicy")}</div>
            <div className="detail-value">
              <StatusBadge tone={policyTone(host.host_key_policy)}>
                {t(
                  `status.${host.host_key_policy}` as Parameters<typeof t>[0],
                )}
              </StatusBadge>
            </div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.encoding")}</div>
            <div className="detail-value mono">{host.encoding}</div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.hostKeyPin")}</div>
            <div className="detail-value mono">
              {host.host_key_pin ?? t("hosts.notSet")}
            </div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.knownHostsPath")}</div>
            <div className="detail-value mono">
              {host.known_hosts_path ?? t("hosts.notSet")}
            </div>
          </div>
          <div className="full">
            <div className="detail-label">{t("hosts.algorithms")}</div>
            {algorithmEntries.length === 0 ? (
              <div className="detail-value muted">
                {t("hosts.algorithmsDefault")}
              </div>
            ) : (
              <div style={{ marginTop: 5 }}>
                <dl className="detail-grid">
                  {algorithmEntries.map(([key, values]) => (
                    <div key={key} className="full">
                      <div className="detail-label mono">{key}</div>
                      <div className="detail-value mono" style={{ fontSize: 12 }}>
                        {values.join(", ")}
                      </div>
                    </div>
                  ))}
                </dl>
              </div>
            )}
          </div>
        </dl>
      </section>

      <section className="detail-section">
        <h3>{t("hosts.behaviorSection")}</h3>
        <dl className="detail-grid">
          <div>
            <div className="detail-label">{t("hosts.connectTimeout")}</div>
            <div className="detail-value">
              {formatDuration(host.connect_timeout_ms)}
            </div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.keepalive")}</div>
            <div className="detail-value">
              {host.keepalive_interval_s > 0
                ? `${host.keepalive_interval_s}s × ${host.keepalive_max_misses}`
                : t("hosts.keepaliveDisabled")}
            </div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.reconnect")}</div>
            <div className="detail-value">
              <StatusBadge
                tone={host.reconnect_enabled ? "success" : "neutral"}
              >
                {host.reconnect_enabled
                  ? t("hosts.reconnectEnabled")
                  : t("hosts.reconnectDisabled")}
              </StatusBadge>
            </div>
          </div>
          {host.reconnect_enabled ? (
            <>
              <div>
                <div className="detail-label">
                  {t("hosts.reconnectAttempts")}
                </div>
                <div className="detail-value">
                  {host.reconnect_max_attempts}
                </div>
              </div>
              <div className="full">
                <div className="detail-label">{t("hosts.reconnectDelays")}</div>
                <div className="detail-value">
                  {formatDuration(host.reconnect_initial_delay_ms)} →{" "}
                  {formatDuration(host.reconnect_max_delay_ms)}
                </div>
              </div>
            </>
          ) : null}
        </dl>
      </section>

      <section className="detail-section">
        <h3>{t("hosts.metadataSection")}</h3>
        <dl className="detail-grid">
          <div>
            <div className="detail-label">{t("hosts.revision")}</div>
            <div className="detail-value">#{host.revision}</div>
          </div>
          <div>
            <div className="detail-label">{t("hosts.createdAt")}</div>
            <div className="detail-value">
              {formatDateTime(host.created_at, locale)}
            </div>
          </div>
          <div className="full">
            <div className="detail-label">{t("hosts.updatedAt")}</div>
            <div className="detail-value">
              {formatDateTime(host.updated_at, locale)}
            </div>
          </div>
        </dl>
      </section>
    </aside>
  );
}
