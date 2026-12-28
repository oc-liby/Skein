import { useEffect, useMemo, useState } from "react";
import {
  Download,
  Eye,
  EyeOff,
  FileKey2,
  KeyRound,
  Pencil,
  Plus,
  RefreshCw,
  RotateCw,
  Search,
  ShieldCheck,
  Trash2,
  Upload,
} from "lucide-react";
import { errorMessage, normalizeSkeinError } from "../api/client";
import { daemonApi } from "../api/daemon";
import type {
  CredentialBundle,
  CredentialBundleImportResult,
  CredentialKind,
  CredentialMetadata,
} from "../api/types";
import {
  ConfirmDialog,
  CopyButton,
  EmptyState,
  Field,
  InlineError,
  Modal,
  StatusBadge,
} from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import {
  downloadTextFile,
  formatDateTime,
  shortId,
} from "../utils/format";
import { newIdempotencyKey } from "../utils/ids";

const CREDENTIAL_KINDS: CredentialKind[] = [
  "ssh_password",
  "ssh_private_key",
  "ssh_key_passphrase",
  "proxy_password",
];

function kindTone(kind: CredentialKind): "teal" | "violet" | "info" | "warning" {
  if (kind === "ssh_private_key") return "violet";
  if (kind === "ssh_password") return "teal";
  if (kind === "ssh_key_passphrase") return "info";
  return "warning";
}

export function CredentialsPage() {
  const { t, locale } = useI18n();
  const {
    credentials,
    credentialStatus,
    hosts: allHosts,
    settings,
    bridgeStatus,
    refreshCredentials,
    refreshHosts,
    refreshSettings,
    showToast,
  } = useAppStore();

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [importOpen, setImportOpen] = useState(false);
  const [editTarget, setEditTarget] = useState<CredentialMetadata | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<CredentialMetadata | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [rotateTarget, setRotateTarget] = useState<CredentialMetadata | "vault" | null>(null);
  const [rotateBusy, setRotateBusy] = useState(false);
  const [rotateError, setRotateError] = useState<string | null>(null);
  const [exportOpen, setExportOpen] = useState(false);
  const [bundleImportOpen, setBundleImportOpen] = useState(false);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const refresh = async () => {
    setLoading(true);
    setLoadError(null);
    try {
      await refreshCredentials();
    } catch (error) {
      setLoadError(errorMessage(error));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refresh();
    // refreshCredentials is stable; run when the daemon becomes reachable.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bridgeStatus.daemon_connected]);

  const selected = useMemo(
    () => credentials.find((item) => item.id === selectedId) ?? null,
    [credentials, selectedId],
  );

  const filtered = useMemo(() => {
    const query = search.trim().toLowerCase();
    if (!query) return credentials;
    return credentials.filter((item) => {
      return (
        item.label.toLowerCase().includes(query) ||
        item.id.toLowerCase().includes(query) ||
        item.kind.toLowerCase().includes(query)
      );
    });
  }, [credentials, search]);

  const references = useMemo(() => {
    if (!selected) return [];
    const rows: Array<{
      key: string;
      title: string;
      kind: string;
      detail: string;
    }> = [];
    for (const host of allHosts) {
      if (host.credential_ref === selected.id) {
        rows.push({
          key: `host-login-${host.id}`,
          title: host.name,
          kind: t("credentials.usedByHostLogin"),
          detail: `${host.username}@${host.hostname}:${host.port}`,
        });
      }
      if (host.proxy_credential_ref === selected.id) {
        rows.push({
          key: `host-proxy-${host.id}`,
          title: host.name,
          kind: t("credentials.usedByProxy"),
          detail: host.proxy_url ?? shortId(host.id),
        });
      }
    }
    for (const setting of settings) {
      if (setting.value === selected.id) {
        rows.push({
          key: `setting-${setting.key}`,
          title: setting.key,
          kind: t("credentials.usedBySetting"),
          detail: String(setting.value),
        });
      }
    }
    return rows;
  }, [allHosts, selected, settings, t]);

  const handleDelete = async () => {
    if (!deleteTarget) return;
    setDeleteBusy(true);
    setDeleteError(null);
    try {
      await daemonApi.credentialDelete(deleteTarget.id, {
        idempotency_key: newIdempotencyKey("gui-credential-delete"),
      });
      if (selectedId === deleteTarget.id) setSelectedId(null);
      setDeleteTarget(null);
      await refreshCredentials();
      showToast({ tone: "success", title: t("common.success") });
    } catch (error) {
      const normalized = normalizeSkeinError(error);
      const details = normalized.details
        ? ` · ${JSON.stringify(normalized.details)}`
        : "";
      setDeleteError(
        normalized.code === "conflict"
          ? `${t("credentials.deleteConflict")} · ${normalized.message}${details}`
          : `${errorMessage(normalized)}${details}`,
      );
    } finally {
      setDeleteBusy(false);
    }
  };

  const handleRotate = async () => {
    if (!rotateTarget) return;
    setRotateBusy(true);
    setRotateError(null);
    try {
      const rotateKek = rotateTarget === "vault";
      await daemonApi.credentialRotate(
        rotateKek ? null : rotateTarget.id,
        rotateKek,
        { idempotency_key: newIdempotencyKey("gui-credential-rotate") },
      );
      setRotateTarget(null);
      await refreshCredentials();
      showToast({
        tone: "success",
        title: rotateKek
          ? t("credentials.rotateKekSuccess")
          : t("credentials.rotateDekSuccess"),
      });
    } catch (error) {
      setRotateError(errorMessage(error));
    } finally {
      setRotateBusy(false);
    }
  };

  const recheckReferences = async () => {
    try {
      await Promise.all([refreshHosts(), refreshSettings()]);
      showToast({ tone: "success", title: t("common.refreshed") });
    } catch (error) {
      showToast({
        tone: "error",
        title: t("common.error"),
        message: errorMessage(error),
      });
    }
  };

  return (
    <div className="page">
      <div className="page-head">
        <div>
          <h2>{t("credentials.summaryTitle")}</h2>
          <p>{t("credentials.summaryBody")}</p>
        </div>
        <div className="toolbar">
          <button type="button" className="btn secondary" onClick={() => void refresh()} disabled={loading}>
            <RefreshCw size={14} className={loading ? "spin-icon" : undefined} />
            {t("common.refresh")}
          </button>
          <button
            type="button"
            className="btn secondary"
            onClick={() => {
              setRotateError(null);
              setRotateTarget("vault");
            }}
          >
            <RotateCw size={14} />
            {t("credentials.rotateKek")}
          </button>
          <button
            type="button"
            className="btn secondary"
            disabled={credentials.length === 0}
            onClick={() => setExportOpen(true)}
          >
            <Download size={14} />
            {t("credentials.exportBundle")}
          </button>
          <button
            type="button"
            className="btn secondary"
            onClick={() => setBundleImportOpen(true)}
          >
            <Upload size={14} />
            {t("credentials.importBundle")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={() => setImportOpen(true)}
          >
            <Plus size={15} />
            {t("credentials.import")}
          </button>
        </div>
      </div>

      <section className="summary-grid">
        <article className="card">
          <div className="card-body">
            <div className="stat-label">{t("credentials.vaultBackend")}</div>
            <div className="row wrap" style={{ marginTop: 7 }}>
              <ShieldCheck size={16} />
              <StatusBadge
                tone={credentialStatus?.available ? "success" : "warning"}
                dot
              >
                {credentialStatus
                  ? t(
                      `status.${credentialStatus.backend}` as Parameters<typeof t>[0],
                    )
                  : "—"}
              </StatusBadge>
            </div>
            <div className="stat-hint" style={{ marginTop: 7 }}>
              {credentialStatus?.description ?? t("common.loading")}
            </div>
          </div>
        </article>
        <article className="card">
          <div className="card-body">
            <div className="stat-label">{t("credentials.vaultAvailable")}</div>
            <div className="stat-value" style={{ marginTop: 5, fontSize: 18 }}>
              {credentialStatus?.available
                ? t("credentials.available")
                : t("credentials.unavailable")}
            </div>
            <div className="stat-hint" style={{ marginTop: 6 }}>
              {credentialStatus?.backend ?? "—"}
            </div>
          </div>
        </article>
        <article className="card">
          <div className="card-body">
            <div className="stat-label">{t("credentials.total")}</div>
            <div className="stat-value" style={{ marginTop: 5 }}>
              {credentials.length}
            </div>
            <div className="stat-hint" style={{ marginTop: 6 }}>
              {t("credentials.oneWay")}
            </div>
          </div>
        </article>
        <article className="card">
          <div className="card-body">
            <div className="stat-label">{t("credentials.policy")}</div>
            <div className="stat-value" style={{ marginTop: 5, fontSize: 16 }}>
              {t("credentials.policyValue")}
            </div>
            <div className="stat-hint" style={{ marginTop: 6 }}>
              {t("credentials.verifyNote")}
            </div>
          </div>
        </article>
      </section>

      {loadError ? <InlineError message={loadError} onRetry={() => void refresh()} /> : null}

      <div className="credentials-layout" style={{ marginTop: 14 }}>
        <section className="card">
          <div className="pane-header">
            <h2>{t("credentials.listTitle")}</h2>
            <StatusBadge tone="neutral">{filtered.length}</StatusBadge>
          </div>
          <div className="explorer-search">
            <div className="search-box">
              <Search size={14} />
              <input
                className="input"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder={t("common.search")}
              />
            </div>
          </div>
          {filtered.length === 0 ? (
            <EmptyState
              compact
              icon={<KeyRound size={22} />}
              title={t("credentials.emptyTitle")}
              description={t("credentials.emptyBody")}
              action={
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => setImportOpen(true)}
                >
                  <Plus size={14} />
                  {t("credentials.import")}
                </button>
              }
            />
          ) : (
            <div className="cred-list">
              {filtered.map((item) => (
                <button
                  key={item.id}
                  type="button"
                  className={`cred-row${selectedId === item.id ? " selected" : ""}`}
                  onClick={() => setSelectedId(item.id)}
                >
                  <span className="cred-icon">
                    <KeyRound size={15} />
                  </span>
                  <span className="cred-main">
                    <span className="cred-label">{item.label}</span>
                    <span className="cred-meta">
                      <StatusBadge tone={kindTone(item.kind)}>
                        {t(`credKind.${item.kind}` as Parameters<typeof t>[0])}
                      </StatusBadge>
                    </span>
                    <span className="cred-ref">{item.id}</span>
                  </span>
                </button>
              ))}
            </div>
          )}
        </section>

        <section className="card">
          {selected ? (
            <>
              <div className="detail-header">
                <div className="detail-title">
                  <div className="row wrap">
                    <h2>{selected.label}</h2>
                    <StatusBadge tone={kindTone(selected.kind)}>
                      {t(`credKind.${selected.kind}` as Parameters<typeof t>[0])}
                    </StatusBadge>
                  </div>
                  <p>{selected.id}</p>
                </div>
                <div className="row">
                  <button
                    type="button"
                    className="btn sm ghost"
                    onClick={() => {
                      setRotateError(null);
                      setRotateTarget(selected);
                    }}
                  >
                    <RotateCw size={13} />
                    {t("credentials.rotateDek")}
                  </button>
                  <button
                    type="button"
                    className="btn sm ghost"
                    onClick={() => setEditTarget(selected)}
                  >
                    <Pencil size={13} />
                    {t("credentials.editLabel")}
                  </button>
                  <button
                    type="button"
                    className="btn sm ghost"
                    onClick={() => {
                      setDeleteError(null);
                      setDeleteTarget(selected);
                    }}
                  >
                    <Trash2 size={13} />
                    {t("common.delete")}
                  </button>
                </div>
              </div>
              <div className="detail-section">
                <h3>{t("credentials.ref")}</h3>
                <dl className="detail-grid">
                  <div className="full">
                    <div className="detail-label">{t("credentials.ref")}</div>
                    <div className="detail-value row">
                      <code className="mono">{selected.id}</code>
                      <CopyButton text={selected.id} />
                    </div>
                  </div>
                  <div className="full">
                    <div className="detail-label">{t("credentials.fingerprint")}</div>
                    <div className="detail-value mono">
                      {selected.fingerprint ?? t("hosts.notSet")}
                    </div>
                  </div>
                  <div>
                    <div className="detail-label">{t("credentials.createdAt")}</div>
                    <div className="detail-value">
                      {formatDateTime(selected.created_at, locale)}
                    </div>
                  </div>
                  <div>
                    <div className="detail-label">{t("credentials.updatedAt")}</div>
                    <div className="detail-value">
                      {formatDateTime(selected.updated_at, locale)}
                    </div>
                  </div>
                </dl>
              </div>
              <div className="detail-section">
                <div className="row between" style={{ marginBottom: 9 }}>
                  <h3 style={{ margin: 0 }}>{t("credentials.references")}</h3>
                  <button
                    type="button"
                    className="btn sm secondary"
                    onClick={() => void recheckReferences()}
                  >
                    <RefreshCw size={12} />
                    {t("credentials.checkReferences")}
                  </button>
                </div>
                {references.length === 0 ? (
                  <div className="inline-success">{t("credentials.noReferences")}</div>
                ) : (
                  <div className="reference-list">
                    {references.map((reference) => (
                      <div key={reference.key} className="reference-row">
                        <KeyRound size={13} />
                        <div style={{ minWidth: 0 }}>
                          <div style={{ fontWeight: 600 }}>{reference.title}</div>
                          <div className="muted" style={{ fontSize: 10.5 }}>
                            {reference.detail}
                          </div>
                        </div>
                        <span className="kind">{reference.kind}</span>
                      </div>
                    ))}
                  </div>
                )}
                <div className="muted" style={{ marginTop: 10, fontSize: 10.5 }}>
                  {t("credentials.verifyNote")}
                </div>
              </div>
            </>
          ) : (
            <EmptyState
              icon={<KeyRound size={24} />}
              title={t("credentials.selectTitle")}
              description={t("credentials.selectBody")}
            />
          )}
        </section>
      </div>

      {importOpen ? (
        <CredentialImportDialog
          onClose={() => setImportOpen(false)}
          onImported={(credential) => {
            setImportOpen(false);
            setSelectedId(credential.id);
            void refreshCredentials().catch(() => {});
          }}
        />
      ) : null}

      {editTarget ? (
        <CredentialLabelDialog
          credential={editTarget}
          onClose={() => setEditTarget(null)}
          onSaved={() => {
            setEditTarget(null);
            void refreshCredentials().catch(() => {});
          }}
        />
      ) : null}

      {deleteTarget ? (
        <ConfirmDialog
          title={t("credentials.deleteTitle")}
          message={t("credentials.deleteBody", { label: deleteTarget.label })}
          confirmLabel={t("common.delete")}
          cancelLabel={t("common.cancel")}
          busy={deleteBusy}
          error={deleteError}
          onConfirm={() => void handleDelete()}
          onClose={() => {
            if (!deleteBusy) setDeleteTarget(null);
          }}
        />
      ) : null}

      {rotateTarget ? (
        <ConfirmDialog
          title={
            rotateTarget === "vault"
              ? t("credentials.rotateKekTitle")
              : t("credentials.rotateDekTitle")
          }
          message={
            rotateTarget === "vault"
              ? t("credentials.rotateKekBody")
              : t("credentials.rotateDekBody", { label: rotateTarget.label })
          }
          confirmLabel={t("credentials.rotateConfirm")}
          cancelLabel={t("common.cancel")}
          tone="primary"
          busy={rotateBusy}
          error={rotateError}
          onConfirm={() => void handleRotate()}
          onClose={() => {
            if (!rotateBusy) setRotateTarget(null);
          }}
        />
      ) : null}

      {exportOpen ? (
        <CredentialExportDialog
          credentials={credentials}
          selectedId={selectedId}
          onClose={() => setExportOpen(false)}
        />
      ) : null}

      {bundleImportOpen ? (
        <CredentialBundleImportDialog
          onClose={() => setBundleImportOpen(false)}
          onImported={(result) => {
            setBundleImportOpen(false);
            if (result.imported[0]) setSelectedId(result.imported[0].id);
            void refreshCredentials().catch(() => {});
          }}
        />
      ) : null}
    </div>
  );
}

function CredentialImportDialog({
  onClose,
  onImported,
}: {
  onClose: () => void;
  onImported: (credential: CredentialMetadata) => void;
}) {
  const { t } = useI18n();
  const { showToast } = useAppStore();
  const [kind, setKind] = useState<CredentialKind>("ssh_password");
  const [label, setLabel] = useState("");
  const [secret, setSecret] = useState("");
  const [reveal, setReveal] = useState(false);
  const [labelError, setLabelError] = useState<string | null>(null);
  const [secretError, setSecretError] = useState<string | null>(null);
  const [serverError, setServerError] = useState<string | null>(null);
  const [fileLoaded, setFileLoaded] = useState(false);
  const [saving, setSaving] = useState(false);

  const isPrivateKey = kind === "ssh_private_key";

  const handleSave = async () => {
    const trimmedLabel = label.trim();
    let invalid = false;
    if (!trimmedLabel) {
      setLabelError(t("validation.labelRequired"));
      invalid = true;
    } else if ([...trimmedLabel].length > 128) {
      setLabelError(t("validation.labelTooLong"));
      invalid = true;
    } else {
      setLabelError(null);
    }
    if (!secret.trim()) {
      setSecretError(t("validation.invalidSecret"));
      invalid = true;
    } else {
      setSecretError(null);
    }
    if (invalid) return;

    setSaving(true);
    setServerError(null);
    try {
      const created = await daemonApi.credentialImport({
        kind,
        label: trimmedLabel,
        secret,
      });
      setSecret("");
      setFileLoaded(false);
      showToast({ tone: "success", title: t("credentials.imported") });
      onImported(created);
    } catch (error) {
      setServerError(errorMessage(error));
    } finally {
      setSaving(false);
    }
  };

  const loadKeyFile = async (file: File | undefined) => {
    if (!file) return;
    try {
      setSecret(await file.text());
      setFileLoaded(true);
      setSecretError(null);
    } catch (error) {
      setServerError(errorMessage(error));
    }
  };

  return (
    <Modal
      title={t("credentials.importTitle")}
      subtitle={t("credentials.summaryBody")}
      size="md"
      onClose={() => {
        setSecret("");
        onClose();
      }}
      footer={
        <>
          <button
            type="button"
            className="btn secondary"
            onClick={() => {
              setSecret("");
              onClose();
            }}
            disabled={saving}
          >
            {t("common.cancel")}
          </button>
          <button type="button" className="btn primary" onClick={handleSave} disabled={saving}>
            {saving ? <span className="spinner small" /> : <ShieldCheck size={15} />}
            {t("credentials.importSubmit")}
          </button>
        </>
      }
    >
      <div className="stack">
        <div className="inline-info">{t("credentials.oneWay")}</div>
        {serverError ? <InlineError message={serverError} /> : null}
        <div className="form-grid">
          <Field label={t("credentials.kind")} required>
            <select
              className="select"
              value={kind}
              onChange={(event) => {
                setKind(event.target.value as CredentialKind);
                setSecret("");
                setFileLoaded(false);
                setSecretError(null);
              }}
            >
              {CREDENTIAL_KINDS.map((item) => (
                <option key={item} value={item}>
                  {t(`credKind.${item}` as Parameters<typeof t>[0])}
                </option>
              ))}
            </select>
          </Field>
          <Field
            label={t("credentials.label")}
            required
            error={labelError}
          >
            <input
              className={`input${labelError ? " invalid" : ""}`}
              value={label}
              onChange={(event) => setLabel(event.target.value)}
              autoFocus
              autoComplete="off"
            />
          </Field>
        </div>
        <Field
          label={t("credentials.secret")}
          required
          error={secretError}
          hint={t("credentials.secretHint")}
        >
          <div className="secret-input-wrap">
            <textarea
              className={`textarea mono${reveal ? "" : " secret-masked"}${secretError ? " invalid" : ""}`}
              value={secret}
              onChange={(event) => {
                setSecret(event.target.value);
                setFileLoaded(false);
              }}
              rows={isPrivateKey ? 8 : 4}
              placeholder={
                isPrivateKey
                  ? t("credentials.secretPrivateKey")
                  : t("credentials.secretPassword")
              }
              autoComplete="off"
              spellCheck={false}
            />
            <button
              type="button"
              className="icon-btn reveal-btn"
              title={reveal ? t("credentials.hideSecret") : t("credentials.showSecret")}
              onClick={() => setReveal((value) => !value)}
            >
              {reveal ? <EyeOff size={15} /> : <Eye size={15} />}
            </button>
          </div>
        </Field>
        {isPrivateKey ? (
          <div className="row wrap">
            <label className="btn sm secondary" style={{ cursor: "pointer" }}>
              <Upload size={13} />
              {t("common.chooseFile")}
              <input
                type="file"
                style={{ display: "none" }}
                onChange={(event) => void loadKeyFile(event.target.files?.[0])}
              />
            </label>
            {fileLoaded ? (
              <span className="row muted" style={{ fontSize: 11 }}>
                <FileKey2 size={13} />
                {t("credentials.loadedFile")}
              </span>
            ) : null}
          </div>
        ) : null}
      </div>
    </Modal>
  );
}

function CredentialLabelDialog({
  credential,
  onClose,
  onSaved,
}: {
  credential: CredentialMetadata;
  onClose: () => void;
  onSaved: () => void;
}) {
  const { t } = useI18n();
  const { showToast } = useAppStore();
  const [label, setLabel] = useState(credential.label);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const handleSave = async () => {
    const trimmed = label.trim();
    if (!trimmed) {
      setError(t("validation.labelRequired"));
      return;
    }
    if ([...trimmed].length > 128) {
      setError(t("validation.labelTooLong"));
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await daemonApi.credentialUpdate(credential.id, trimmed, {
        idempotency_key: newIdempotencyKey("gui-credential-update"),
      });
      showToast({ tone: "success", title: t("common.success") });
      onSaved();
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      title={t("credentials.editLabelTitle")}
      size="sm"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={saving}>
            {t("common.cancel")}
          </button>
          <button type="button" className="btn primary" onClick={handleSave} disabled={saving}>
            {saving ? <span className="spinner small" /> : null}
            {t("common.save")}
          </button>
        </>
      }
    >
      <div className="stack">
        {error ? <InlineError message={error} /> : null}
        <Field label={t("credentials.label")} required error={error}>
          <input
            className="input"
            value={label}
            onChange={(event) => setLabel(event.target.value)}
            autoFocus
          />
        </Field>
        <div className="muted mono" style={{ fontSize: 10.5 }}>
          {credential.id}
        </div>
      </div>
    </Modal>
  );
}

function CredentialExportDialog({
  credentials,
  selectedId,
  onClose,
}: {
  credentials: CredentialMetadata[];
  selectedId: string | null;
  onClose: () => void;
}) {
  const { t } = useI18n();
  const { showToast } = useAppStore();
  const [selectedOnly, setSelectedOnly] = useState(Boolean(selectedId));
  const [passphrase, setPassphrase] = useState("");
  const [confirmation, setConfirmation] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const handleExport = async () => {
    if ([...passphrase].length < 12) {
      setError(t("credentials.passphraseTooShort"));
      return;
    }
    if (passphrase !== confirmation) {
      setError(t("credentials.passphraseMismatch"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const ids = selectedOnly && selectedId ? [selectedId] : [];
      const bundle = await daemonApi.credentialExport(ids, passphrase);
      const stamp = new Date().toISOString().replace(/[:.]/g, "-");
      downloadTextFile(
        `skein-credentials-${stamp}.skein-bundle.json`,
        `${JSON.stringify(bundle, null, 2)}\n`,
      );
      showToast({ tone: "success", title: t("credentials.exportSuccess") });
      onClose();
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title={t("credentials.exportTitle")}
      subtitle={t("credentials.exportDesc")}
      size="sm"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={busy}>
            {t("common.cancel")}
          </button>
          <button type="button" className="btn primary" onClick={() => void handleExport()} disabled={busy}>
            {busy ? <span className="spinner small" /> : null}
            <Download size={14} />
            {t("credentials.exportBundle")}
          </button>
        </>
      }
    >
      <div className="stack">
        {error ? <InlineError message={error} /> : null}
        {selectedId ? (
          <label className="row" style={{ cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={selectedOnly}
              onChange={(event) => setSelectedOnly(event.target.checked)}
            />
            {t("credentials.exportSelectedOnly")}
          </label>
        ) : null}
        <Field label={t("credentials.passphrase")} required hint={t("credentials.passphraseHint")}>
          <input
            className="input"
            type="password"
            value={passphrase}
            onChange={(event) => setPassphrase(event.target.value)}
            autoComplete="new-password"
            autoFocus
          />
        </Field>
        <Field label={t("credentials.passphraseConfirm")} required>
          <input
            className="input"
            type="password"
            value={confirmation}
            onChange={(event) => setConfirmation(event.target.value)}
            autoComplete="new-password"
          />
        </Field>
        <div className="muted" style={{ fontSize: 11 }}>
          {t("credentials.exportCount", { count: selectedOnly && selectedId ? 1 : credentials.length })}
        </div>
      </div>
    </Modal>
  );
}

function CredentialBundleImportDialog({
  onClose,
  onImported,
}: {
  onClose: () => void;
  onImported: (result: CredentialBundleImportResult) => void;
}) {
  const { t } = useI18n();
  const { showToast } = useAppStore();
  const [bundleText, setBundleText] = useState("");
  const [passphrase, setPassphrase] = useState("");
  const [preserveRefs, setPreserveRefs] = useState(true);
  const [preview, setPreview] = useState<CredentialBundleImportResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const parseBundle = (): CredentialBundle => {
    try {
      const parsed = JSON.parse(bundleText) as Partial<CredentialBundle>;
      if (
        !parsed ||
        typeof parsed.schema !== "string" ||
        typeof parsed.ciphertext !== "string" ||
        typeof parsed.nonce !== "string"
      ) {
        throw new Error("invalid bundle");
      }
      return parsed as CredentialBundle;
    } catch {
      throw new Error(t("credentials.bundleInvalid"));
    }
  };

  const handleRequest = async (dryRun: boolean) => {
    if ([...passphrase].length < 12) {
      setError(t("credentials.passphraseTooShort"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const bundle = parseBundle();
      const result = await daemonApi.credentialImportBundle(
        bundle,
        passphrase,
        preserveRefs,
        dryRun
          ? { dry_run: true }
          : { idempotency_key: newIdempotencyKey("gui-credential-import-bundle") },
      );
      if (dryRun) {
        setPreview(result);
      } else {
        showToast({ tone: "success", title: t("credentials.importBundleSuccess") });
        onImported(result);
      }
    } catch (caught) {
      setPreview(null);
      setError(errorMessage(caught));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title={t("credentials.importBundleTitle")}
      subtitle={t("credentials.importBundleDesc")}
      size="lg"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={busy}>
            {t("common.cancel")}
          </button>
          <button
            type="button"
            className="btn secondary"
            onClick={() => void handleRequest(true)}
            disabled={busy || !bundleText.trim()}
          >
            {t("credentials.previewBundle")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={() => void handleRequest(false)}
            disabled={busy || !bundleText.trim()}
          >
            {busy ? <span className="spinner small" /> : null}
            {t("credentials.importBundleSubmit")}
          </button>
        </>
      }
    >
      <div className="stack">
        {error ? <InlineError message={error} /> : null}
        <Field
          label={t("credentials.bundleJson")}
          required
          hint={t("credentials.bundleJsonHint")}
        >
          <textarea
            className="textarea mono"
            rows={8}
            value={bundleText}
            onChange={(event) => {
              setBundleText(event.target.value);
              setPreview(null);
            }}
            placeholder={'{ "schema": "skein.credentials.v1", ... }'}
            spellCheck={false}
          />
        </Field>
        <div className="row wrap">
          <label className="btn sm secondary" style={{ cursor: "pointer" }}>
            <Upload size={13} />
            {t("credentials.chooseBundleFile")}
            <input
              type="file"
              accept=".json,application/json"
              style={{ display: "none" }}
              onChange={(event) => {
                const file = event.target.files?.[0];
                if (!file) return;
                void file.text().then((text) => {
                  setBundleText(text);
                  setPreview(null);
                  setError(null);
                });
              }}
            />
          </label>
        </div>
        <Field label={t("credentials.passphrase")} required>
          <input
            className="input"
            type="password"
            value={passphrase}
            onChange={(event) => {
              setPassphrase(event.target.value);
              setPreview(null);
            }}
            autoComplete="off"
          />
        </Field>
        <label className="row" style={{ cursor: "pointer" }}>
          <input
            type="checkbox"
            checked={preserveRefs}
            onChange={(event) => {
              setPreserveRefs(event.target.checked);
              setPreview(null);
            }}
          />
          {t("credentials.preserveRefs")}
        </label>
        <div className="muted" style={{ fontSize: 11 }}>
          {t("credentials.preserveRefsHint")}
        </div>
        {preview ? (
          <div className="inline-success">
            {t("credentials.bundlePreview", { count: preview.imported.length })}
          </div>
        ) : null}
      </div>
    </Modal>
  );
}
