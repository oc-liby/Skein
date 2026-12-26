import { useEffect, useRef, useState } from "react";
import { Download, RefreshCw, Save, ShieldCheck } from "lucide-react";
import { errorMessage } from "../api/client";
import {
  updateApi,
  type UpdateCheckResponse,
  type UpdateConfig,
  type UpdateDownloadResponse,
  type UpdateInstallResponse,
} from "../api/updates";
import {
  Field,
  InlineError,
  Modal,
  StatusBadge,
} from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import { formatBytes, formatDateTime } from "../utils/format";
import {
  updateAssetKindLabel,
  validateUpdateConfigDraft,
} from "../utils/update";

const EMPTY_CONFIG: UpdateConfig = {
  enabled: false,
  manifest_source: "",
  signature_source: "",
  public_key_path: "",
  ca_cert_path: "",
  check_on_startup: false,
};

export function UpdatesPanel() {
  const { t, locale } = useI18n();
  const { showToast } = useAppStore();
  const autoChecked = useRef(false);
  const [config, setConfig] = useState<UpdateConfig>(EMPTY_CONFIG);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<
    "save" | "check" | "download" | "install" | null
  >(null);
  const [error, setError] = useState<string | null>(null);
  const [checkResult, setCheckResult] = useState<UpdateCheckResponse | null>(
    null,
  );
  const [downloadResult, setDownloadResult] =
    useState<UpdateDownloadResponse | null>(null);
  const [installResult, setInstallResult] =
    useState<UpdateInstallResponse | null>(null);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [confirmed, setConfirmed] = useState(false);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const loaded = await updateApi.getConfig();
        if (cancelled) return;
        setConfig(loaded);
        if (
          loaded.enabled &&
          loaded.check_on_startup &&
          !autoChecked.current
        ) {
          autoChecked.current = true;
          setBusy("check");
          const checked = await updateApi.check();
          if (!cancelled) setCheckResult(checked);
        }
      } catch (caught) {
        if (!cancelled) setError(errorMessage(caught));
      } finally {
        if (!cancelled) {
          setLoading(false);
          setBusy(null);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const validate = (): boolean => {
    const code = validateUpdateConfigDraft(config);
    if (!code) return true;
    setError(t(`updates.error.${code}` as Parameters<typeof t>[0]));
    return false;
  };

  const persistConfig = async (): Promise<UpdateConfig | null> => {
    if (!validate()) return null;
    const saved = await updateApi.setConfig(config);
    setConfig(saved);
    return saved;
  };

  const handleSave = async () => {
    setBusy("save");
    setError(null);
    try {
      const saved = await persistConfig();
      if (!saved) return;
      showToast({ tone: "success", title: t("common.saved") });
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy(null);
    }
  };

  const handleCheck = async () => {
    setBusy("check");
    setError(null);
    setDownloadResult(null);
    setInstallResult(null);
    try {
      const saved = await persistConfig();
      if (!saved) return;
      setCheckResult(await updateApi.check());
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy(null);
    }
  };

  const handleDownload = async () => {
    setBusy("download");
    setError(null);
    setInstallResult(null);
    try {
      const downloaded = await updateApi.download();
      setDownloadResult(downloaded);
      setCheckResult(downloaded.release);
      showToast({ tone: "success", title: t("updates.downloaded") });
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy(null);
    }
  };

  const handleInstall = async () => {
    if (!downloadResult?.release.version || !downloadResult.release.asset) {
      return;
    }
    setBusy("install");
    setError(null);
    try {
      const result = await updateApi.install({
        version: downloadResult.release.version,
        asset_name: downloadResult.release.asset.name,
        confirm: true,
      });
      setInstallResult(result);
      setConfirmOpen(false);
      setConfirmed(false);
      showToast({
        tone: result.launched ? "success" : "info",
        title: result.launched
          ? t("updates.installerLaunched")
          : t("updates.manualInstall"),
      });
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy(null);
    }
  };

  const asset = downloadResult?.release.asset ?? checkResult?.asset ?? null;
  const version = checkResult?.version;

  return (
    <div className="stack">
      <section className="card">
        <div className="card-header">
          <div>
            <h3>{t("updates.title")}</h3>
            <p>{t("updates.desc")}</p>
          </div>
          <ShieldCheck size={16} className="muted" />
        </div>
        <div className="card-body">
          <div className="inline-info">{t("updates.securityBoundary")}</div>
          {error ? <InlineError message={error} /> : null}
          {loading ? (
            <div className="muted">{t("common.loading")}</div>
          ) : (
            <div className="stack" style={{ marginTop: 14 }}>
              <label className="toggle-row">
                <input
                  type="checkbox"
                  checked={config.enabled}
                  onChange={(event) =>
                    setConfig({ ...config, enabled: event.target.checked })
                  }
                />
                <span>
                  <strong>{t("updates.enabled")}</strong>
                  <small>{t("updates.enabledDesc")}</small>
                </span>
              </label>
              <div className="form-grid">
                <Field
                  label={t("updates.manifestSource")}
                  required={config.enabled}
                  hint={t("updates.manifestSourceHint")}
                >
                  <input
                    className="input mono"
                    value={config.manifest_source}
                    onChange={(event) => {
                      setConfig({
                        ...config,
                        manifest_source: event.target.value,
                      });
                      setCheckResult(null);
                      setDownloadResult(null);
                    }}
                    placeholder={t("updates.manifestSourcePlaceholder")}
                    autoComplete="off"
                  />
                </Field>
                <Field
                  label={t("updates.signatureSource")}
                  hint={t("updates.signatureSourceHint")}
                >
                  <input
                    className="input mono"
                    value={config.signature_source}
                    onChange={(event) =>
                      setConfig({
                        ...config,
                        signature_source: event.target.value,
                      })
                    }
                    placeholder={t("updates.signatureSourcePlaceholder")}
                    autoComplete="off"
                  />
                </Field>
                <Field label={t("updates.publicKey")} required={config.enabled}>
                  <input
                    className="input mono"
                    value={config.public_key_path}
                    onChange={(event) =>
                      setConfig({
                        ...config,
                        public_key_path: event.target.value,
                      })
                    }
                    autoComplete="off"
                  />
                </Field>
                <Field
                  label={t("updates.caCert")}
                  hint={t("updates.caCertHint")}
                >
                  <input
                    className="input mono"
                    value={config.ca_cert_path}
                    onChange={(event) =>
                      setConfig({ ...config, ca_cert_path: event.target.value })
                    }
                    autoComplete="off"
                  />
                </Field>
              </div>
              <label className="row" style={{ cursor: "pointer" }}>
                <input
                  type="checkbox"
                  checked={config.check_on_startup}
                  onChange={(event) =>
                    setConfig({
                      ...config,
                      check_on_startup: event.target.checked,
                    })
                  }
                />
                {t("updates.checkOnStartup")}
              </label>
              <div className="row wrap">
                <button
                  type="button"
                  className="btn secondary"
                  onClick={() => void handleSave()}
                  disabled={busy !== null}
                >
                  {busy === "save" ? (
                    <span className="spinner small" />
                  ) : (
                    <Save size={14} />
                  )}
                  {t("common.save")}
                </button>
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => void handleCheck()}
                  disabled={busy !== null || !config.enabled}
                >
                  <RefreshCw
                    size={14}
                    className={busy === "check" ? "spin-icon" : undefined}
                  />
                  {t("updates.check")}
                </button>
              </div>
            </div>
          )}
        </div>
      </section>

      <section className="card">
        <div className="card-header">
          <div>
            <h3>{t("updates.resultTitle")}</h3>
            <p>{t("updates.resultDesc")}</p>
          </div>
          <StatusBadge
            tone={
              checkResult?.available
                ? "warning"
                : checkResult
                  ? "success"
                  : "neutral"
            }
          >
            {checkResult?.available
              ? t("updates.available")
              : checkResult
                ? t("updates.upToDate")
                : t("updates.notChecked")}
          </StatusBadge>
        </div>
        <div className="card-body stack">
          <div className="kv-grid">
            <div className="kv-item">
              <dt>{t("updates.currentVersion")}</dt>
              <dd className="mono">
                {checkResult?.current_version ?? "—"}
              </dd>
            </div>
            <div className="kv-item">
              <dt>{t("updates.manifestVersion")}</dt>
              <dd className="mono">{version ?? "—"}</dd>
            </div>
            <div className="kv-item">
              <dt>{t("updates.signature")}</dt>
              <dd>
                {checkResult?.signature_verified
                  ? t("updates.signatureVerified")
                  : "—"}
              </dd>
            </div>
            <div className="kv-item">
              <dt>{t("updates.publicKeyFingerprint")}</dt>
              <dd className="mono" style={{ fontSize: 10.5 }}>
                {checkResult?.public_key_fingerprint ?? "—"}
              </dd>
            </div>
          </div>
          {checkResult ? (
            <div className="inline-info">{checkResult.message}</div>
          ) : null}
          {asset ? (
            <dl className="detail-grid">
              <div>
                <div className="detail-label">{t("updates.asset")}</div>
                <div className="detail-value mono" style={{ fontSize: 11 }}>
                  {asset.name}
                </div>
              </div>
              <div>
                <div className="detail-label">{t("updates.assetKind")}</div>
                <div className="detail-value">
                  {updateAssetKindLabel(asset.kind)} · {asset.platform}/
                  {asset.arch}
                </div>
              </div>
              <div>
                <div className="detail-label">{t("updates.assetSize")}</div>
                <div className="detail-value">
                  {formatBytes(asset.size)}
                </div>
              </div>
              <div>
                <div className="detail-label">{t("updates.assetSource")}</div>
                <div
                  className="detail-value mono"
                  style={{ fontSize: 10.5, wordBreak: "break-all" }}
                >
                  {asset.source}
                </div>
              </div>
              <div className="full">
                <div className="detail-label">SHA-256</div>
                <div
                  className="detail-value mono"
                  style={{ fontSize: 10.5, wordBreak: "break-all" }}
                >
                  {asset.sha256}
                </div>
              </div>
              {downloadResult ? (
                <div className="full">
                  <div className="detail-label">
                    {t("updates.cachedArtifact")}
                  </div>
                  <div
                    className="detail-value mono"
                    style={{ fontSize: 10.5, wordBreak: "break-all" }}
                  >
                    {downloadResult.artifact_path}
                  </div>
                </div>
              ) : null}
            </dl>
          ) : null}
          {checkResult?.notes_url ? (
            <div className="muted" style={{ fontSize: 11, wordBreak: "break-all" }}>
              {t("updates.notesUrl")}:{" "}
              <span className="mono">{checkResult.notes_url}</span>
            </div>
          ) : null}
          {checkResult ? (
            <div className="muted" style={{ fontSize: 10.5 }}>
              {t("updates.checkedAt")}:{" "}
              {formatDateTime(checkResult.checked_at, locale)}
            </div>
          ) : null}
          <div className="row wrap">
            <button
              type="button"
              className="btn secondary"
              onClick={() => void handleDownload()}
              disabled={
                busy !== null ||
                !checkResult?.available ||
                !checkResult.asset
              }
            >
              {busy === "download" ? (
                <span className="spinner small" />
              ) : (
                <Download size={14} />
              )}
              {t("updates.download")}
            </button>
            <button
              type="button"
              className="btn primary"
              onClick={() => {
                setConfirmed(false);
                setConfirmOpen(true);
              }}
              disabled={
                busy !== null ||
                !downloadResult?.verified ||
                !downloadResult.release.asset
              }
            >
              {t("updates.install")}
            </button>
          </div>
          {installResult ? (
            <div
              className={
                installResult.launched ? "inline-success" : "inline-info"
              }
            >
              {installResult.message}
            </div>
          ) : null}
        </div>
      </section>

      {confirmOpen ? (
        <Modal
          title={t("updates.confirmTitle")}
          subtitle={t("updates.confirmDesc")}
          size="sm"
          onClose={() => {
            if (busy !== "install") setConfirmOpen(false);
          }}
          footer={
            <>
              <button
                type="button"
                className="btn secondary"
                onClick={() => setConfirmOpen(false)}
                disabled={busy === "install"}
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                className="btn primary"
                onClick={() => void handleInstall()}
                disabled={busy === "install" || !confirmed}
              >
                {busy === "install" ? <span className="spinner small" /> : null}
                {t("updates.confirmInstall")}
              </button>
            </>
          }
        >
          <div className="stack">
            <div className="inline-info">{t("updates.confirmBackup")}</div>
            <label className="row" style={{ cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={confirmed}
                onChange={(event) => setConfirmed(event.target.checked)}
              />
              {t("updates.confirmCheckbox")}
            </label>
          </div>
        </Modal>
      ) : null}
    </div>
  );
}
