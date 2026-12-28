import { useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDown,
  ArrowUp,
  KeyRound,
  Plus,
  Trash2,
} from "lucide-react";
import type {
  CredentialMetadata,
  Group,
  Host,
} from "../../api/types";
import { daemonApi } from "../../api/daemon";
import { errorMessage, normalizeSkeinError } from "../../api/client";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import {
  ENCODINGS,
  HOST_KEY_POLICIES,
  buildHostCreate,
  buildHostPatch,
  emptyHostForm,
  hostToForm,
  parseTags,
  validateHostForm,
  type HostFormState,
} from "../../utils/hostForm";
import { shortId } from "../../utils/format";
import { newIdempotencyKey } from "../../utils/ids";
import {
  Field,
  FormSection,
  InlineError,
  Modal,
  Tabs,
} from "../../components/ui";

const TABS = [
  { id: "general", key: "hostForm.tabGeneral" },
  { id: "auth", key: "hostForm.tabAuth" },
  { id: "route", key: "hostForm.tabRoute" },
  { id: "security", key: "hostForm.tabSecurity" },
  { id: "behavior", key: "hostForm.tabBehavior" },
] as const;

const FIELD_TAB: Record<string, string> = {
  name: "general",
  hostname: "general",
  port: "general",
  username: "general",
  description: "general",
  tagsText: "general",
  credentialRef: "auth",
  networkNodeId: "auth",
  jumpHostIds: "route",
  proxyUrl: "route",
  proxyCredentialRef: "route",
  hostKeyPolicy: "security",
  knownHostsPath: "security",
  hostKeyPin: "security",
  kex: "security",
  ciphers: "security",
  macs: "security",
  hostKeyAlgorithms: "security",
  encoding: "behavior",
  connectTimeoutMs: "behavior",
  keepaliveIntervalS: "behavior",
  keepaliveMaxMisses: "behavior",
  reconnectMaxAttempts: "behavior",
  reconnectInitialDelayMs: "behavior",
  reconnectMaxDelayMs: "behavior",
};

export function HostEditor({
  host,
  groups,
  credentials,
  allHosts,
  defaultGroupId,
  onClose,
  onSaved,
}: {
  host: Host | null;
  groups: Group[];
  credentials: CredentialMetadata[];
  allHosts: Host[];
  defaultGroupId?: string | null;
  onClose: () => void;
  onSaved: (host: Host) => void;
}) {
  const { t } = useI18n();
  const { showToast, navigate } = useAppStore();
  const [form, setForm] = useState<HostFormState>(() =>
    host
      ? hostToForm(host)
      : { ...emptyHostForm(), groupId: defaultGroupId ?? "" },
  );
  const [tab, setTab] = useState<string>("general");
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [serverError, setServerError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [jumpToAdd, setJumpToAdd] = useState("");
  const lastSubmit = useRef<{ signature: string; key: string } | null>(null);

  useEffect(() => {
    if (host) {
      setForm(hostToForm(host));
    }
  }, [host]);

  const loginCredentials = useMemo(
    () =>
      credentials.filter(
        (item) =>
          item.kind === "ssh_password" || item.kind === "ssh_private_key",
      ),
    [credentials],
  );
  const proxyCredentials = useMemo(
    () => credentials.filter((item) => item.kind === "proxy_password"),
    [credentials],
  );
  const jumpCandidates = useMemo(
    () =>
      allHosts.filter(
        (candidate) =>
          candidate.id !== host?.id &&
          !form.jumpHostIds.includes(candidate.id),
      ),
    [allHosts, form.jumpHostIds, host?.id],
  );
  const tagPreview = useMemo(() => parseTags(form.tagsText), [form.tagsText]);

  const update = <K extends keyof HostFormState>(
    key: K,
    value: HostFormState[K],
  ) => {
    setForm((current) => ({ ...current, [key]: value }));
  };

  const moveJump = (index: number, delta: -1 | 1) => {
    const target = index + delta;
    if (target < 0 || target >= form.jumpHostIds.length) return;
    const next = [...form.jumpHostIds];
    [next[index], next[target]] = [next[target], next[index]];
    update("jumpHostIds", next);
  };

  const addJump = () => {
    if (!jumpToAdd) return;
    update("jumpHostIds", [...form.jumpHostIds, jumpToAdd]);
    setJumpToAdd("");
  };

  const handleSave = async () => {
    const validation = validateHostForm(form, { excludeHostId: host?.id });
    setErrors(validation);
    setServerError(null);
    const errorKeys = Object.keys(validation);
    if (errorKeys.length > 0) {
      const firstTab = FIELD_TAB[errorKeys[0]] ?? "general";
      setTab(firstTab);
      showToast({
        tone: "warning",
        title: t("validation.formSummary", { count: errorKeys.length }),
      });
      return;
    }

    let payload: unknown;
    if (host) {
      const patch = buildHostPatch(host, form);
      if (Object.keys(patch).length === 0) {
        showToast({ tone: "info", title: t("hostForm.noChanges") });
        return;
      }
      payload = { id: host.id, expected_revision: host.revision, patch };
    } else {
      payload = buildHostCreate(form);
    }

    const signature = JSON.stringify({ mode: host ? "edit" : "create", payload });
    if (!lastSubmit.current || lastSubmit.current.signature !== signature) {
      lastSubmit.current = {
        signature,
        key: newIdempotencyKey(host ? "gui-host-update" : "gui-host-create"),
      };
    }

    setSaving(true);
    try {
      const saved = host
        ? (
            await daemonApi.hostUpdate(
              host.id,
              host.revision,
              (payload as { patch: ReturnType<typeof buildHostPatch> }).patch,
              { idempotency_key: lastSubmit.current.key },
            )
          ).result
        : (
            await daemonApi.hostCreate(payload as ReturnType<typeof buildHostCreate>, {
              idempotency_key: lastSubmit.current.key,
            })
          ).result;
      showToast({ tone: "success", title: t("common.success") });
      onSaved(saved);
    } catch (error) {
      const normalized = normalizeSkeinError(error);
      setServerError(errorMessage(normalized));
      if (normalized.code === "validation_failed" && normalized.details) {
        setServerError(
          `${errorMessage(normalized)} · ${JSON.stringify(normalized.details)}`,
        );
      }
    } finally {
      setSaving(false);
    }
  };

  const errorText = (field: string) =>
    errors[field] ? t(errors[field] as Parameters<typeof t>[0]) : undefined;

  return (
    <Modal
      title={host ? t("hostForm.titleEdit") : t("hostForm.titleCreate")}
      subtitle={
        host
          ? `${host.name} · ${host.username}@${host.hostname}:${host.port}`
          : t("nav.hosts.subtitle")
      }
      size="lg"
      bodyClassName="host-editor-body"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={saving}>
            {t("common.cancel")}
          </button>
          <button type="button" className="btn primary" onClick={handleSave} disabled={saving}>
            {saving ? <span className="spinner small" /> : null}
            {host ? t("hostForm.saveEdit") : t("hostForm.saveCreate")}
          </button>
        </>
      }
    >
      {serverError ? (
        <div className="editor-error">
          <InlineError title={t("hostForm.serverError")} message={serverError} />
        </div>
      ) : null}
      <Tabs
        className="form-tabs"
        active={tab}
        onChange={setTab}
        items={TABS.map((item) => ({ id: item.id, label: t(item.key) }))}
      />

      {tab === "general" ? (
        <div className="form-tab-panel">
          <FormSection title={t("hostForm.tabGeneral")}>
            <div className="form-grid">
              <Field label={t("hostForm.name")} required error={errorText("name")}>
                <input
                  className={`input${errors.name ? " invalid" : ""}`}
                  value={form.name}
                  onChange={(event) => update("name", event.target.value)}
                  autoFocus
                />
              </Field>
              <Field
                label={t("hostForm.hostname")}
                required
                error={errorText("hostname")}
              >
                <input
                  className={`input mono${errors.hostname ? " invalid" : ""}`}
                  value={form.hostname}
                  onChange={(event) => update("hostname", event.target.value)}
                  placeholder="example.com"
                  spellCheck={false}
                />
              </Field>
              <Field label={t("hostForm.port")} required error={errorText("port")}>
                <input
                  className={`input${errors.port ? " invalid" : ""}`}
                  type="number"
                  min={1}
                  max={65535}
                  value={form.port}
                  onChange={(event) => update("port", event.target.value)}
                />
              </Field>
              <Field
                label={t("hostForm.username")}
                required
                error={errorText("username")}
              >
                <input
                  className={`input${errors.username ? " invalid" : ""}`}
                  value={form.username}
                  onChange={(event) => update("username", event.target.value)}
                  autoComplete="off"
                />
              </Field>
              <Field label={t("hostForm.group")}>
                <select
                  className="select"
                  value={form.groupId}
                  onChange={(event) => update("groupId", event.target.value)}
                >
                  <option value="">{t("hosts.unassigned")}</option>
                  {groups.map((group) => (
                    <option key={group.id} value={group.id}>
                      {group.name} ({group.host_count})
                    </option>
                  ))}
                </select>
              </Field>
              <Field
                label={t("hostForm.tags")}
                hint={t("hostForm.tagsHint")}
                error={errorText("tagsText")}
              >
                <input
                  className={`input${errors.tagsText ? " invalid" : ""}`}
                  value={form.tagsText}
                  onChange={(event) => update("tagsText", event.target.value)}
                  placeholder="prod, web, edge"
                />
              </Field>
              {tagPreview.length > 0 ? (
                <div className="span-2 tag-list" style={{ padding: 0 }}>
                  {tagPreview.map((tag) => (
                    <span key={tag} className="tag-chip active">
                      {tag}
                    </span>
                  ))}
                </div>
              ) : null}
              <Field
                label={t("hostForm.description")}
                error={errorText("description")}
                className="span-2"
              >
                <textarea
                  className={`textarea${errors.description ? " invalid" : ""}`}
                  value={form.description}
                  onChange={(event) => update("description", event.target.value)}
                  rows={3}
                />
              </Field>
            </div>
          </FormSection>
        </div>
      ) : null}

      {tab === "auth" ? (
        <div className="form-tab-panel">
          <FormSection
            title={t("hostForm.tabAuth")}
            description={t("hostForm.credentialHint")}
            right={
              <button
                type="button"
                className="btn sm ghost"
                onClick={() => {
                  navigate("settings", "credentials");
                  onClose();
                }}
              >
                <KeyRound size={13} />
                {t("nav.credentials")}
              </button>
            }
          >
            <div className="form-grid">
              <Field
                label={t("hostForm.credential")}
                hint={t("hostForm.credentialHint")}
                error={errorText("credentialRef")}
                className="span-2"
              >
                <select
                  className={`select${errors.credentialRef ? " invalid" : ""}`}
                  value={form.credentialRef}
                  onChange={(event) => update("credentialRef", event.target.value)}
                >
                  <option value="">{t("hostForm.credentialNone")}</option>
                  {form.credentialRef &&
                  !loginCredentials.some((item) => item.id === form.credentialRef) ? (
                    <option value={form.credentialRef}>
                      {t("common.unknown")} · {shortId(form.credentialRef, 10)}
                    </option>
                  ) : null}
                  {loginCredentials.map((item) => (
                    <option key={item.id} value={item.id}>
                      {item.label} · {t(`credKind.${item.kind}` as Parameters<typeof t>[0])}
                    </option>
                  ))}
                </select>
              </Field>
              <Field
                label={t("hostForm.networkNode")}
                hint={t("hostForm.networkNodeHint")}
                error={errorText("networkNodeId")}
                className="span-2"
              >
                <input
                  className={`input mono${errors.networkNodeId ? " invalid" : ""}`}
                  value={form.networkNodeId}
                  onChange={(event) => update("networkNodeId", event.target.value)}
                  placeholder="node_…"
                  spellCheck={false}
                />
              </Field>
            </div>
          </FormSection>
        </div>
      ) : null}

      {tab === "route" ? (
        <div className="form-tab-panel">
          <FormSection
            title={t("hostForm.jumpHosts")}
            description={t("hostForm.jumpHostsHint")}
          >
            <div className="jump-builder">
              {form.jumpHostIds.length === 0 ? (
                <div className="muted" style={{ fontSize: 11.5 }}>
                  {t("hosts.direct")}
                </div>
              ) : (
                form.jumpHostIds.map((id, index) => {
                  const hop = allHosts.find((candidate) => candidate.id === id);
                  return (
                    <div key={id} className="jump-builder-row">
                      <span className="jump-index">{index + 1}</span>
                      <div className="jump-name">
                        <div>{hop?.name ?? shortId(id)}</div>
                        {hop ? (
                          <div className="muted mono" style={{ fontSize: 10 }}>
                            {hop.username}@{hop.hostname}:{hop.port}
                          </div>
                        ) : null}
                      </div>
                      <button
                        type="button"
                        className="icon-btn"
                        title={t("hostForm.moveUp")}
                        onClick={() => moveJump(index, -1)}
                        disabled={index === 0}
                      >
                        <ArrowUp size={14} />
                      </button>
                      <button
                        type="button"
                        className="icon-btn"
                        title={t("hostForm.moveDown")}
                        onClick={() => moveJump(index, 1)}
                        disabled={index === form.jumpHostIds.length - 1}
                      >
                        <ArrowDown size={14} />
                      </button>
                      <button
                        type="button"
                        className="icon-btn"
                        title={t("hostForm.removeJump")}
                        onClick={() =>
                          update(
                            "jumpHostIds",
                            form.jumpHostIds.filter((item) => item !== id),
                          )
                        }
                      >
                        <Trash2 size={14} />
                      </button>
                    </div>
                  );
                })
              )}
              <div className="jump-builder-add">
                <select
                  className="select"
                  value={jumpToAdd}
                  onChange={(event) => setJumpToAdd(event.target.value)}
                  disabled={jumpCandidates.length === 0}
                >
                  <option value="">
                    {jumpCandidates.length === 0
                      ? t("common.noData")
                      : t("common.selectPlaceholder")}
                  </option>
                  {jumpCandidates.map((candidate) => (
                    <option key={candidate.id} value={candidate.id}>
                      {candidate.name} · {candidate.hostname}:{candidate.port}
                    </option>
                  ))}
                </select>
                <button
                  type="button"
                  className="btn secondary"
                  onClick={addJump}
                  disabled={!jumpToAdd}
                >
                  <Plus size={14} />
                  {t("hostForm.addJump")}
                </button>
              </div>
              {errors.jumpHostIds ? (
                <div className="field-error">{errorText("jumpHostIds")}</div>
              ) : null}
            </div>
          </FormSection>

          <FormSection title={t("hostForm.tabRoute")}>
            <div className="form-grid">
              <Field
                label={t("hostForm.proxyUrl")}
                hint={t("hostForm.proxyUrlHint")}
                error={errorText("proxyUrl")}
              >
                <input
                  className={`input mono${errors.proxyUrl ? " invalid" : ""}`}
                  value={form.proxyUrl}
                  onChange={(event) => update("proxyUrl", event.target.value)}
                  placeholder="socks5://user@proxy.example:1080"
                  spellCheck={false}
                />
              </Field>
              <Field
                label={t("hostForm.proxyCredential")}
                error={errorText("proxyCredentialRef")}
              >
                <select
                  className={`select${errors.proxyCredentialRef ? " invalid" : ""}`}
                  value={form.proxyCredentialRef}
                  onChange={(event) =>
                    update("proxyCredentialRef", event.target.value)
                  }
                >
                  <option value="">{t("hostForm.credentialNone")}</option>
                  {form.proxyCredentialRef &&
                  !proxyCredentials.some(
                    (item) => item.id === form.proxyCredentialRef,
                  ) ? (
                    <option value={form.proxyCredentialRef}>
                      {t("common.unknown")} · {shortId(form.proxyCredentialRef, 10)}
                    </option>
                  ) : null}
                  {proxyCredentials.map((item) => (
                    <option key={item.id} value={item.id}>
                      {item.label}
                    </option>
                  ))}
                </select>
              </Field>
            </div>
          </FormSection>
        </div>
      ) : null}

      {tab === "security" ? (
        <div className="form-tab-panel">
          <FormSection title={t("hostForm.tabSecurity")}>
            <div className="form-grid">
              <Field
                label={t("hostForm.hostKeyPolicy")}
                error={errorText("hostKeyPolicy")}
                className="span-2"
              >
                <select
                  className="select"
                  value={form.hostKeyPolicy}
                  onChange={(event) =>
                    update(
                      "hostKeyPolicy",
                      event.target.value as HostFormState["hostKeyPolicy"],
                    )
                  }
                >
                  {HOST_KEY_POLICIES.map((policy) => (
                    <option key={policy} value={policy}>
                      {t(`hostForm.hostKeyPolicy${
                        policy === "accept_new"
                          ? "AcceptNew"
                          : policy === "strict"
                            ? "Strict"
                            : "Insecure"
                      }` as Parameters<typeof t>[0])}
                    </option>
                  ))}
                </select>
              </Field>
              <Field
                label={t("hostForm.knownHostsPath")}
                error={errorText("knownHostsPath")}
              >
                <input
                  className={`input mono${errors.knownHostsPath ? " invalid" : ""}`}
                  value={form.knownHostsPath}
                  onChange={(event) => update("knownHostsPath", event.target.value)}
                  spellCheck={false}
                />
              </Field>
              <Field
                label={t("hostForm.hostKeyPin")}
                error={errorText("hostKeyPin")}
              >
                <input
                  className={`input mono${errors.hostKeyPin ? " invalid" : ""}`}
                  value={form.hostKeyPin}
                  onChange={(event) => update("hostKeyPin", event.target.value)}
                  placeholder="SHA256:…"
                  spellCheck={false}
                />
              </Field>
            </div>
          </FormSection>
          <FormSection
            title={t("hosts.algorithms")}
            description={t("hostForm.algorithmsHint")}
          >
            <div className="form-grid">
              <Field label={t("hostForm.kex")}>
                <input
                  className="input mono"
                  value={form.kex}
                  onChange={(event) => update("kex", event.target.value)}
                  placeholder="curve25519-sha256, …"
                />
              </Field>
              <Field label={t("hostForm.ciphers")}>
                <input
                  className="input mono"
                  value={form.ciphers}
                  onChange={(event) => update("ciphers", event.target.value)}
                  placeholder="chacha20-poly1305@openssh.com, …"
                />
              </Field>
              <Field label={t("hostForm.macs")}>
                <input
                  className="input mono"
                  value={form.macs}
                  onChange={(event) => update("macs", event.target.value)}
                />
              </Field>
              <Field label={t("hostForm.hostKeyAlgorithms")}>
                <input
                  className="input mono"
                  value={form.hostKeyAlgorithms}
                  onChange={(event) =>
                    update("hostKeyAlgorithms", event.target.value)
                  }
                  placeholder="ssh-ed25519, …"
                />
              </Field>
            </div>
          </FormSection>
        </div>
      ) : null}

      {tab === "behavior" ? (
        <div className="form-tab-panel">
          <FormSection title={t("hostForm.tabBehavior")}>
            <div className="form-grid">
              <Field
                label={t("hostForm.encoding")}
                error={errorText("encoding")}
              >
                <select
                  className="select"
                  value={form.encoding}
                  onChange={(event) => update("encoding", event.target.value)}
                >
                  {ENCODINGS.map((encoding) => (
                    <option key={encoding} value={encoding}>
                      {encoding}
                    </option>
                  ))}
                </select>
              </Field>
              <Field
                label={t("hostForm.connectTimeout")}
                error={errorText("connectTimeoutMs")}
              >
                <input
                  className={`input${errors.connectTimeoutMs ? " invalid" : ""}`}
                  type="number"
                  value={form.connectTimeoutMs}
                  onChange={(event) =>
                    update("connectTimeoutMs", event.target.value)
                  }
                />
              </Field>
              <Field
                label={t("hostForm.keepaliveInterval")}
                error={errorText("keepaliveIntervalS")}
              >
                <input
                  className={`input${errors.keepaliveIntervalS ? " invalid" : ""}`}
                  type="number"
                  value={form.keepaliveIntervalS}
                  onChange={(event) =>
                    update("keepaliveIntervalS", event.target.value)
                  }
                />
              </Field>
              <Field
                label={t("hostForm.keepaliveMaxMisses")}
                error={errorText("keepaliveMaxMisses")}
              >
                <input
                  className={`input${errors.keepaliveMaxMisses ? " invalid" : ""}`}
                  type="number"
                  value={form.keepaliveMaxMisses}
                  onChange={(event) =>
                    update("keepaliveMaxMisses", event.target.value)
                  }
                />
              </Field>
              <div className="span-2">
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={form.reconnectEnabled}
                    onChange={(event) =>
                      update("reconnectEnabled", event.target.checked)
                    }
                  />
                  <span>{t("hostForm.reconnectEnabled")}</span>
                </label>
              </div>
              <Field
                label={t("hostForm.reconnectMaxAttempts")}
                error={errorText("reconnectMaxAttempts")}
              >
                <input
                  className={`input${errors.reconnectMaxAttempts ? " invalid" : ""}`}
                  type="number"
                  value={form.reconnectMaxAttempts}
                  onChange={(event) =>
                    update("reconnectMaxAttempts", event.target.value)
                  }
                  disabled={!form.reconnectEnabled}
                />
              </Field>
              <Field
                label={t("hostForm.reconnectInitialDelay")}
                error={errorText("reconnectInitialDelayMs")}
              >
                <input
                  className={`input${errors.reconnectInitialDelayMs ? " invalid" : ""}`}
                  type="number"
                  value={form.reconnectInitialDelayMs}
                  onChange={(event) =>
                    update("reconnectInitialDelayMs", event.target.value)
                  }
                  disabled={!form.reconnectEnabled}
                />
              </Field>
              <Field
                label={t("hostForm.reconnectMaxDelay")}
                error={errorText("reconnectMaxDelayMs")}
                className="span-2"
              >
                <input
                  className={`input${errors.reconnectMaxDelayMs ? " invalid" : ""}`}
                  type="number"
                  value={form.reconnectMaxDelayMs}
                  onChange={(event) =>
                    update("reconnectMaxDelayMs", event.target.value)
                  }
                  disabled={!form.reconnectEnabled}
                />
              </Field>
            </div>
          </FormSection>
        </div>
      ) : null}
    </Modal>
  );
}
