import { useMemo, useState } from "react";
import { Rocket, ServerCog } from "lucide-react";
import { errorMessage } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type {
  Host,
  NetworkServer,
  NetworkServerDeployResult,
  Operation,
} from "../../api/types";
import {
  Field,
  InlineError,
  Modal,
  StatusBadge,
} from "../../components/ui";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { newIdempotencyKey } from "../../utils/ids";

export function DeployServerDialog({
  initialHost,
  hosts,
  onClose,
  onDeployed,
  onConnect,
}: {
  initialHost: Host | null;
  hosts: Host[];
  onClose: () => void;
  onDeployed: (result: NetworkServerDeployResult) => void;
  onConnect?: (server: NetworkServer) => void;
}) {
  const { t } = useI18n();
  const { bridgeStatus, waitForOperation, showToast, navigate } =
    useAppStore();
  const [selectedHostId, setSelectedHostId] = useState(
    initialHost?.id ?? "",
  );
  const [serverName, setServerName] = useState(initialHost?.name ?? "");
  const [publicHost, setPublicHost] = useState(initialHost?.hostname ?? "");
  const [networkName, setNetworkName] = useState("default");
  const [binaryPath, setBinaryPath] = useState("");
  const [remoteDataDir, setRemoteDataDir] = useState("");
  const [port, setPort] = useState("");
  const [relayPort, setRelayPort] = useState("");
  const [force, setForce] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<NetworkServerDeployResult | null>(null);

  const selectedHost = useMemo(
    () =>
      hosts.find((host) => host.id === selectedHostId) ??
      (initialHost?.id === selectedHostId ? initialHost : null),
    [hosts, selectedHostId, initialHost],
  );

  const handleSelectHost = (id: string) => {
    setSelectedHostId(id);
    const host = hosts.find((item) => item.id === id);
    if (host) {
      setServerName(host.name);
      setPublicHost(host.hostname);
    }
    setError(null);
  };

  const parseOptionalPort = (
    raw: string,
    invalidMessage: string,
  ): number | null => {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const value = Number(trimmed);
    if (!Number.isInteger(value) || value < 1 || value > 65_535) {
      throw new Error(invalidMessage);
    }
    return value;
  };

  const handleDeploy = async () => {
    setError(null);
    if (!selectedHost) {
      setError(t("deployServer.errHost"));
      return;
    }
    const name = serverName.trim();
    if (!name) {
      setError(t("deployServer.errName"));
      return;
    }
    const publicHostValue = publicHost.trim();
    if (!publicHostValue || /\s/.test(publicHostValue)) {
      setError(t("deployServer.errPublicHost"));
      return;
    }
    let parsedPort: number | null;
    let parsedRelayPort: number | null;
    try {
      parsedPort = parseOptionalPort(port, t("deployServer.errPort"));
      parsedRelayPort = parseOptionalPort(relayPort, t("deployServer.errPort"));
      if (
        parsedPort !== null &&
        parsedRelayPort !== null &&
        parsedPort === parsedRelayPort
      ) {
        throw new Error(t("deployServer.errPort"));
      }
    } catch (cause) {
      setError(errorMessage(cause));
      return;
    }

    setBusy(true);
    try {
      const outcome = await daemonApi.networkServerDeploy(
        {
          host_id: selectedHost.id,
          name,
          public_host: publicHostValue,
          network_name: networkName.trim() || null,
          server_binary_path: binaryPath.trim() || null,
          remote_data_dir: remoteDataDir.trim() || null,
          port: parsedPort,
          relay_port: parsedRelayPort,
          force,
          wait: false,
        },
        { idempotency_key: newIdempotencyKey("gui-network-server-deploy") },
      );
      let operation: Operation | null = null;
      if (outcome.operation_id) {
        operation = await waitForOperation(outcome.operation_id, 180_000);
        if (operation?.status !== "succeeded") {
          throw new Error(
            operation?.error?.message ?? t("deployServer.failed"),
          );
        }
      }
      const deployed = operation?.result as
        | NetworkServerDeployResult
        | null
        | undefined;
      if (!deployed || !deployed.server) {
        throw new Error(
          operation?.error?.message ?? t("deployServer.failed"),
        );
      }
      setResult(deployed);
      onDeployed(deployed);
      showToast({
        tone: "success",
        title: t("deployServer.success"),
        message: deployed.server.name,
      });
    } catch (cause) {
      const message = errorMessage(cause);
      setError(message);
      showToast({
        tone: "error",
        title: t("deployServer.failed"),
        message,
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title={t("deployServer.title")}
      subtitle={t("deployServer.subtitle")}
      size="lg"
      onClose={onClose}
      footer={
        result ? (
          <>
            <button
              type="button"
              className="btn secondary"
              onClick={onClose}
            >
              {t("common.close")}
            </button>
            {onConnect ? (
              <button
                type="button"
                className="btn primary"
                onClick={() => onConnect(result.server)}
              >
                {t("deployServer.connectNow")}
              </button>
            ) : (
              <button
                type="button"
                className="btn primary"
                onClick={() => {
                  onClose();
                  navigate("network");
                }}
              >
                {t("deployServer.goNetwork")}
              </button>
            )}
          </>
        ) : (
          <>
            <button
              type="button"
              className="btn secondary"
              onClick={onClose}
              disabled={busy}
            >
              {t("common.cancel")}
            </button>
            <button
              type="button"
              className="btn primary"
              onClick={() => void handleDeploy()}
              disabled={busy || !bridgeStatus.daemon_connected}
            >
              {busy ? (
                <span className="spinner small" />
              ) : (
                <Rocket size={14} />
              )}
              {busy
                ? t("deployServer.working")
                : t("deployServer.submit")}
            </button>
          </>
        )
      }
    >
      {result ? (
        <div className="network-server-form">
          <div className="inline-info">
            <ServerCog size={14} />
            <span>{t("deployServer.success")}</span>
          </div>
          <section
            className="connection-params-panel"
            aria-label={t("deployServer.resultTitle")}
          >
            <div className="result-panel-head">
              <strong>{t("deployServer.resultTitle")}</strong>
              <StatusBadge
                tone={result.ready === false ? "warning" : "success"}
                dot
              >
                {result.ready === false
                  ? t("deployServer.notReady")
                  : t("deployServer.ready")}
              </StatusBadge>
            </div>
            <dl className="wizard-summary" style={{ marginTop: 8 }}>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultServer")}</dt>
                <dd>
                  {result.server.name} ·{" "}
                  <span className="mono">{result.public_host}</span>
                </dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultCoordination")}</dt>
                <dd className="mono">{result.coordination_url}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultRelay")}</dt>
                <dd className="mono">{result.relay_url ?? "—"}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultNetwork")}</dt>
                <dd>
                  {result.network_name} ·{" "}
                  <span className="mono">{result.network_id}</span>
                </dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultAdminUrl")}</dt>
                <dd className="mono">{result.admin_url}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultCa")}</dt>
                <dd className="mono">{result.ca_file}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultAdminCert")}</dt>
                <dd className="mono">{result.admin_cert_file}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultAdminKey")}</dt>
                <dd className="mono">{result.admin_key_file}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultAdminCa")}</dt>
                <dd className="mono">{result.admin_ca_file}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultRemoteBinary")}</dt>
                <dd className="mono">{result.remote_binary_path}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultRemoteData")}</dt>
                <dd className="mono">{result.remote_data_dir}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultLog")}</dt>
                <dd className="mono">{result.log_file ?? "—"}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("deployServer.resultPid")}</dt>
                <dd className="mono">{result.pid ?? "—"}</dd>
              </div>
            </dl>
          </section>
          <div className="inline-info">{t("deployServer.secretNote")}</div>
        </div>
      ) : (
        <div className="network-server-form">
          <div className="inline-info">{t("deployServer.note")}</div>
          {!initialHost ? (
            <Field label={t("deployServer.host")} required>
              <select
                className="select"
                aria-label={t("deployServer.host")}
                value={selectedHostId}
                onChange={(event) => handleSelectHost(event.target.value)}
                disabled={busy}
              >
                <option value="">
                  {t("deployServer.hostSelectPlaceholder")}
                </option>
                {hosts.map((host) => (
                  <option key={host.id} value={host.id}>
                    {host.name} ({host.username}@{host.hostname}:{host.port})
                  </option>
                ))}
              </select>
            </Field>
          ) : (
            <div className="inline-info">
              <ServerCog size={14} />
              <span>
                {t("deployServer.host")}: <strong>{initialHost.name}</strong> ·{" "}
                <span className="mono">
                  {initialHost.username}@{initialHost.hostname}:
                  {initialHost.port}
                </span>
              </span>
            </div>
          )}
          <div className="form-grid">
            <Field label={t("deployServer.serverName")} required>
              <input
                className="input"
                value={serverName}
                placeholder="office-server"
                disabled={busy}
                onChange={(event) => {
                  setServerName(event.target.value);
                  setError(null);
                }}
              />
            </Field>
            <Field label={t("deployServer.networkName")}>
              <input
                className="input"
                value={networkName}
                placeholder="default"
                disabled={busy}
                onChange={(event) => setNetworkName(event.target.value)}
              />
            </Field>
            <Field
              label={t("deployServer.publicHost")}
              hint={t("deployServer.publicHostHint")}
              required
              className="span-2"
            >
              <input
                className="input mono"
                value={publicHost}
                placeholder="203.0.113.10"
                spellCheck={false}
                disabled={busy}
                onChange={(event) => {
                  setPublicHost(event.target.value);
                  setError(null);
                }}
              />
            </Field>
          </div>

          <details className="wizard-advanced network-advanced">
            <summary>
              <span>{t("deployServer.advanced")}</span>
              <small>{t("deployServer.advancedHint")}</small>
            </summary>
            <div className="wizard-advanced-body">
              <div className="form-grid">
                <Field
                  label={t("deployServer.binaryPath")}
                  hint={t("deployServer.binaryPathHint")}
                  className="span-2"
                >
                  <input
                    className="input mono"
                    value={binaryPath}
                    placeholder="skein-server"
                    spellCheck={false}
                    disabled={busy}
                    onChange={(event) => setBinaryPath(event.target.value)}
                  />
                </Field>
                <Field
                  label={t("deployServer.remoteDataDir")}
                  hint={t("deployServer.remoteDataDirHint")}
                  className="span-2"
                >
                  <input
                    className="input mono"
                    value={remoteDataDir}
                    placeholder="/var/lib/skein-server"
                    spellCheck={false}
                    disabled={busy}
                    onChange={(event) =>
                      setRemoteDataDir(event.target.value)
                    }
                  />
                </Field>
                <Field label={t("deployServer.port")}>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    max={65535}
                    value={port}
                    placeholder="7443"
                    disabled={busy}
                    onChange={(event) => setPort(event.target.value)}
                  />
                </Field>
                <Field label={t("deployServer.relayPort")}>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    max={65535}
                    value={relayPort}
                    placeholder="7444"
                    disabled={busy}
                    onChange={(event) => setRelayPort(event.target.value)}
                  />
                </Field>
                <div className="span-2 checkbox-row">
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={force}
                      disabled={busy}
                      onChange={(event) => setForce(event.target.checked)}
                    />
                    <span>{t("deployServer.force")}</span>
                  </label>
                </div>
              </div>
            </div>
          </details>

          {error ? <InlineError message={error} /> : null}
        </div>
      )}
    </Modal>
  );
}
