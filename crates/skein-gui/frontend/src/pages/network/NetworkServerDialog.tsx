import { useState, type FormEvent } from "react";
import { RefreshCw, Rocket, Save, ShieldCheck } from "lucide-react";
import { errorMessage } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type {
  NetworkServer,
  NetworkTestResult,
} from "../../api/types";
import {
  Field,
  InlineError,
  Modal,
  StatusBadge,
} from "../../components/ui";
import { useI18n } from "../../i18n";
import {
  emptyNetworkServerForm,
  formFromNetworkServer,
  inputFromNetworkServerForm,
  validateNetworkServerForm,
  type NetworkServerFormErrors,
  type NetworkServerFormState,
} from "../../utils/networkServers";
import { parseMultilineList } from "../../utils/networkWizard";

export function NetworkServerDialog({
  server,
  onClose,
  onSaved,
  onDeployFromSsh,
}: {
  server: NetworkServer | null;
  onClose: () => void;
  onSaved: (server: NetworkServer) => void;
  onDeployFromSsh?: () => void;
}) {
  const { t } = useI18n();
  const [form, setForm] = useState<NetworkServerFormState>(() =>
    server ? formFromNetworkServer(server) : emptyNetworkServerForm(),
  );
  const [errors, setErrors] = useState<NetworkServerFormErrors>({});
  const [serverError, setServerError] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<NetworkTestResult | null>(null);
  const [busy, setBusy] = useState<"test" | "save" | null>(null);

  const updateForm = (patch: Partial<NetworkServerFormState>) => {
    setForm((current) => ({ ...current, ...patch }));
    if (
      "name" in patch ||
      "coordination_url" in patch ||
      "relay_url" in patch ||
      "network_id" in patch ||
      "ca_file" in patch ||
      "admin_url" in patch ||
      "admin_cert_file" in patch ||
      "admin_key_file" in patch ||
      "admin_ca_file" in patch
    ) {
      setTestResult(null);
    }
    setErrors((current) => {
      const next = { ...current };
      if ("name" in patch) delete next.name;
      if ("coordination_url" in patch) delete next.coordinationUrl;
      if ("network_id" in patch) delete next.networkId;
      if (
        "admin_url" in patch ||
        "admin_cert_file" in patch ||
        "admin_key_file" in patch ||
        "admin_ca_file" in patch
      ) {
        delete next.admin;
        delete next.adminUrl;
      }
      return next;
    });
    setServerError(null);
  };

  const showFormErrors = () => {
    const nextErrors = validateNetworkServerForm(form);
    setErrors(nextErrors);
    const first = Object.values(nextErrors).find(Boolean);
    if (first) {
      setServerError(t(first as Parameters<typeof t>[0]));
      return false;
    }
    return true;
  };

  const handleTest = async () => {
    setBusy("test");
    setServerError(null);
    try {
      const result = await daemonApi.networkTest({
        coordination_url: form.coordination_url.trim(),
        relay_url: form.relay_url.trim() || null,
        failover_coordination_urls: parseMultilineList(
          form.failover_coordination_urls,
        ),
        failover_relay_urls: parseMultilineList(form.failover_relay_urls),
        ca_file: form.ca_file.trim() || null,
        network_id: form.network_id.trim() || null,
      });
      setTestResult(result);
      setForm((current) => ({
        ...current,
        network_id: result.network_id,
        network_name: result.network_name,
      }));
    } catch (cause) {
      setTestResult(null);
      setServerError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const saveServer = async () => {
    if (!showFormErrors()) return;
    setBusy("save");
    setServerError(null);
    try {
      const input = inputFromNetworkServerForm(form);
      const saved = server
        ? await daemonApi.networkServerUpdate(server.id, input)
        : await daemonApi.networkServerCreate(input);
      onSaved(saved);
    } catch (cause) {
      setServerError(errorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    await saveServer();
  };

  const fieldError = (key: keyof NetworkServerFormErrors) =>
    errors[key] ? t(errors[key] as Parameters<typeof t>[0]) : undefined;

  return (
    <Modal
      title={
        server ? t("network.editServer") : t("network.addServer")
      }
      subtitle={t("network.serverFormDesc")}
      size="lg"
      onClose={onClose}
      footer={
        <>
          <button
            type="button"
            className="btn secondary"
            onClick={onClose}
            disabled={busy !== null}
          >
            {t("common.cancel")}
          </button>
          <button
            type="button"
            className="btn secondary"
            onClick={() => void handleTest()}
            disabled={busy !== null || !form.coordination_url.trim()}
          >
            <RefreshCw
              size={14}
              className={busy === "test" ? "spin-icon" : undefined}
            />
            {busy === "test" ? t("network.serverTesting") : t("network.serverTest")}
          </button>
          <button
            type="button"
            className="btn primary"
            disabled={busy !== null}
            onClick={() => void saveServer()}
          >
            <Save size={14} />
            {busy === "save" ? t("common.saving") : t("common.save")}
          </button>
        </>
      }
    >
      <form
        id="network-server-form"
        className="network-server-form"
        onSubmit={(event) => void handleSubmit(event)}
      >
        {onDeployFromSsh ? (
          <div className="toolbar">
            <button
              type="button"
              className="btn secondary"
              onClick={onDeployFromSsh}
              disabled={busy !== null}
            >
              <Rocket size={14} />
              {t("network.deployServerEntry")}
            </button>
          </div>
        ) : null}
        <div className="form-grid">
          <Field
            label={t("network.serverName")}
            required
            error={fieldError("name")}
          >
            <input
              className="input"
              value={form.name}
              placeholder={t("network.serverNamePlaceholder")}
              onChange={(event) => updateForm({ name: event.target.value })}
            />
          </Field>
          <Field label={t("network.wizard.savedNetwork")}>
            <input
              className="input"
              value={form.network_name}
              placeholder={t("network.serverNetworkNamePlaceholder")}
              onChange={(event) =>
                updateForm({ network_name: event.target.value })
              }
            />
          </Field>
          <Field
            label={t("network.coordinationUrl")}
            required
            error={fieldError("coordinationUrl")}
            className="span-2"
          >
            <input
              className="input mono"
              value={form.coordination_url}
              placeholder="quic://coordination.example:7443"
              spellCheck={false}
              onChange={(event) =>
                updateForm({ coordination_url: event.target.value })
              }
            />
          </Field>
          <Field label={t("network.relayUrl")} className="span-2">
            <input
              className="input mono"
              value={form.relay_url}
              placeholder="quic://relay.example:7444"
              spellCheck={false}
              onChange={(event) =>
                updateForm({ relay_url: event.target.value })
              }
            />
          </Field>
          <Field
            label={t("network.networkId")}
            error={fieldError("networkId")}
            hint={t("network.serverNetworkIdHint")}
          >
            <input
              className="input mono"
              value={form.network_id}
              placeholder="net_..."
              spellCheck={false}
              onChange={(event) =>
                updateForm({ network_id: event.target.value })
              }
            />
          </Field>
          <Field label={t("network.caFile")}>
            <input
              className="input mono"
              value={form.ca_file}
              placeholder="C:\ProgramData\Skein\ca.crt"
              spellCheck={false}
              onChange={(event) => updateForm({ ca_file: event.target.value })}
            />
          </Field>
        </div>

        <details className="wizard-advanced network-advanced">
          <summary>
            <span>{t("network.wizard.advanced")}</span>
            <small>{t("network.serverFailoverHint")}</small>
          </summary>
          <div className="wizard-advanced-body">
            <div className="form-grid">
              <Field
                label={t("network.wizard.failoverCoord")}
                className="span-2"
              >
                <textarea
                  className="textarea mono"
                  rows={2}
                  value={form.failover_coordination_urls}
                  placeholder="quic://coordination-b.example:7443"
                  onChange={(event) =>
                    updateForm({
                      failover_coordination_urls: event.target.value,
                    })
                  }
                />
              </Field>
              <Field
                label={t("network.wizard.failoverRelay")}
                className="span-2"
              >
                <textarea
                  className="textarea mono"
                  rows={2}
                  value={form.failover_relay_urls}
                  placeholder="quic://relay-b.example:7444"
                  onChange={(event) =>
                    updateForm({ failover_relay_urls: event.target.value })
                  }
                />
              </Field>
            </div>
          </div>
        </details>

        <div className="network-server-admin-section">
          <div className="card-header" style={{ padding: 0, borderBottom: "none" }}>
            <div>
              <h4>{t("network.adminSection")}</h4>
              <p>{t("network.adminSectionDesc")}</p>
            </div>
            <StatusBadge tone="info">
              <ShieldCheck size={12} />
              Admin mTLS
            </StatusBadge>
          </div>
          <div className="form-grid" style={{ marginTop: 10 }}>
            <Field
              label={t("network.adminUrl")}
              error={fieldError("adminUrl")}
              className="span-2"
            >
              <input
                className="input mono"
                value={form.admin_url}
                placeholder="https://127.0.0.1:7445"
                spellCheck={false}
                onChange={(event) =>
                  updateForm({ admin_url: event.target.value })
                }
              />
            </Field>
            <Field
              label={t("network.adminCertFile")}
            >
              <input
                className="input mono"
                value={form.admin_cert_file}
                placeholder="/path/to/admin.crt"
                spellCheck={false}
                onChange={(event) =>
                  updateForm({ admin_cert_file: event.target.value })
                }
              />
            </Field>
            <Field
              label={t("network.adminKeyFile")}
            >
              <input
                className="input mono"
                value={form.admin_key_file}
                placeholder="/path/to/admin.key"
                spellCheck={false}
                onChange={(event) =>
                  updateForm({ admin_key_file: event.target.value })
                }
              />
            </Field>
            <Field
              label={t("network.adminCaFile")}
              className="span-2"
            >
              <input
                className="input mono"
                value={form.admin_ca_file}
                placeholder="/path/to/admin-ca.crt"
                spellCheck={false}
                onChange={(event) =>
                  updateForm({ admin_ca_file: event.target.value })
                }
              />
            </Field>
          </div>
          <div className="inline-info" style={{ marginTop: 10 }}>
            <ShieldCheck size={14} />
            <span>{t("network.adminPathOnlyHint")}</span>
          </div>
          {errors.admin ? (
            <div className="editor-error" style={{ marginTop: 8 }}>
              <InlineError
                message={t(errors.admin as Parameters<typeof t>[0])}
              />
            </div>
          ) : null}
        </div>

        {testResult ? (
          <div className="wizard-test-box">
            <div className="wizard-test-note">
              <ShieldCheck size={14} />
              <span>
                {t("network.serverTestPassed")} · {testResult.latency_ms} ms
              </span>
            </div>
            <dl className="wizard-summary" style={{ marginTop: 10 }}>
              <div className="wizard-summary-row">
                <dt>{t("network.wizard.savedNetwork")}</dt>
                <dd>
                  {testResult.network_name} ·{" "}
                  <span className="mono">{testResult.network_id}</span>
                </dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("network.serverRole")}</dt>
                <dd>
                  {testResult.server_role === "signaling_and_relay"
                    ? t("network.roleSignalingRelay")
                    : t("network.roleSignalingOnly")}
                </dd>
              </div>
            </dl>
          </div>
        ) : null}

        {serverError ? (
          <div className="editor-error">
            <InlineError message={serverError} />
          </div>
        ) : null}
      </form>
    </Modal>
  );
}
