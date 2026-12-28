import { useMemo, useRef, useState } from "react";
import { CheckCircle2, FileJson, Upload } from "lucide-react";
import type {
  HostExportDocument,
  HostImportPreview,
  HostImportResult,
  ImportConflictPolicy,
} from "../../api/types";
import { daemonApi } from "../../api/daemon";
import { errorMessage, saveTextFile } from "../../api/client";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { copyTextToClipboard } from "../../utils/clipboard";
import { formatJson } from "../../utils/format";
import { newIdempotencyKey } from "../../utils/ids";
import {
  Field,
  InlineError,
  Modal,
  Spinner,
  StatusBadge,
} from "../../components/ui";

export function HostTransferDialog({
  mode,
  selectedGroupId,
  groupName,
  onClose,
  onImported,
}: {
  mode: "import" | "export";
  selectedGroupId: string | null;
  groupName: string | null;
  onClose: () => void;
  onImported: () => void;
}) {
  const { t } = useI18n();
  const { showToast } = useAppStore();
  const [scope, setScope] = useState<"all" | "group">(
    selectedGroupId ? "group" : "all",
  );
  const [document, setDocument] = useState<HostExportDocument | null>(null);
  const [exporting, setExporting] = useState(false);
  const [exportError, setExportError] = useState<string | null>(null);

  const [rawJson, setRawJson] = useState("");
  const [policy, setPolicy] = useState<ImportConflictPolicy>("fail");
  const [allowMissing, setAllowMissing] = useState(false);
  const [preview, setPreview] = useState<HostImportPreview | null>(null);
  const [result, setResult] = useState<HostImportResult | null>(null);
  const [importError, setImportError] = useState<string | null>(null);
  const [busy, setBusy] = useState<"preview" | "import" | null>(null);
  const lastImportKey = useRef<{ signature: string; key: string } | null>(null);

  const documentJson = useMemo(
    () => (document ? `${formatJson(document)}\n` : ""),
    [document],
  );

  const handleGenerateExport = async () => {
    setExporting(true);
    setExportError(null);
    try {
      const params =
        scope === "group" && selectedGroupId
          ? { group_id: selectedGroupId }
          : {};
      const exported = await daemonApi.hostExport(params);
      setDocument(exported);
    } catch (error) {
      setExportError(errorMessage(error));
    } finally {
      setExporting(false);
    }
  };

  const parseDocument = (): HostExportDocument | null => {
    const trimmed = rawJson.trim();
    if (!trimmed) {
      setImportError(t("hostTransfer.invalidJson"));
      return null;
    }
    try {
      const parsed = JSON.parse(trimmed) as HostExportDocument;
      if (
        typeof parsed !== "object" ||
        parsed === null ||
        typeof parsed.format !== "string" ||
        typeof parsed.version !== "number"
      ) {
        setImportError(t("hostTransfer.invalidJson"));
        return null;
      }
      return parsed;
    } catch {
      setImportError(t("hostTransfer.invalidJson"));
      return null;
    }
  };

  const handlePreview = async () => {
    const parsed = parseDocument();
    if (!parsed) return;
    setBusy("preview");
    setImportError(null);
    setPreview(null);
    setResult(null);
    try {
      const outcome = await daemonApi.hostImport(
        {
          document: parsed,
          conflict_policy: policy,
          allow_missing_credentials: allowMissing,
        },
        { dry_run: true },
      );
      setPreview(outcome.result as HostImportPreview);
    } catch (error) {
      setImportError(errorMessage(error));
    } finally {
      setBusy(null);
    }
  };

  const handleImport = async () => {
    const parsed = parseDocument();
    if (!parsed) return;
    setBusy("import");
    setImportError(null);
    try {
      const payload = {
        document: parsed,
        conflict_policy: policy,
        allow_missing_credentials: allowMissing,
      };
      const signature = JSON.stringify(payload);
      if (!lastImportKey.current || lastImportKey.current.signature !== signature) {
        lastImportKey.current = {
          signature,
          key: newIdempotencyKey("gui-host-import"),
        };
      }
      const outcome = await daemonApi.hostImport(payload, {
        idempotency_key: lastImportKey.current.key,
      });
      const imported = outcome.result as HostImportResult;
      setResult(imported);
      setPreview(null);
      showToast({ tone: "success", title: t("hostTransfer.imported") });
      onImported();
    } catch (error) {
      setImportError(errorMessage(error));
    } finally {
      setBusy(null);
    }
  };

  const handleFile = async (file: File | undefined) => {
    if (!file) return;
    try {
      setRawJson(await file.text());
      setImportError(null);
      setPreview(null);
      setResult(null);
    } catch (error) {
      setImportError(errorMessage(error));
    }
  };

  return (
    <Modal
      title={mode === "export" ? t("hostTransfer.exportTitle") : t("hostTransfer.importTitle")}
      subtitle={mode === "export" ? t("hostTransfer.exportDesc") : t("hostTransfer.importDesc")}
      size="lg"
      onClose={onClose}
      footer={
        mode === "export" ? (
          <button type="button" className="btn secondary" onClick={onClose}>
            {t("common.close")}
          </button>
        ) : (
          <>
            <button type="button" className="btn secondary" onClick={onClose} disabled={busy !== null}>
              {t("common.close")}
            </button>
            <button
              type="button"
              className="btn secondary"
              onClick={handlePreview}
              disabled={busy !== null}
            >
              {busy === "preview" ? <span className="spinner small" /> : null}
              {t("hostTransfer.preview")}
            </button>
            <button
              type="button"
              className="btn primary"
              onClick={handleImport}
              disabled={busy !== null || preview?.would_fail === true}
            >
              {busy === "import" ? <span className="spinner small" /> : null}
              {t("hostTransfer.applyImport")}
            </button>
          </>
        )
      }
    >
      {mode === "export" ? (
        <div className="stack">
          <div className="row wrap" style={{ alignItems: "flex-end" }}>
            <Field label={t("hostTransfer.scope")} className="w-full">
              <select
                className="select"
                value={scope}
                onChange={(event) => setScope(event.target.value as "all" | "group")}
                disabled={!selectedGroupId}
              >
                <option value="all">{t("hostTransfer.scopeAll")}</option>
                <option value="group">
                  {t("hostTransfer.scopeGroup")}
                  {groupName ? ` · ${groupName}` : ""}
                </option>
              </select>
            </Field>
            <button
              type="button"
              className="btn primary"
              onClick={handleGenerateExport}
              disabled={exporting}
            >
              {exporting ? <span className="spinner small" /> : <FileJson size={15} />}
              {t("hostTransfer.exportAction")}
            </button>
          </div>
          <div className="inline-info">{t("hostTransfer.noSecrets")}</div>
          {exportError ? <InlineError message={exportError} /> : null}
          <Field label={t("hostTransfer.document")}>
            <textarea
              className="textarea mono transfer-document"
              value={documentJson}
              readOnly
              placeholder={t("hostTransfer.noDocument")}
            />
          </Field>
          <div className="row wrap">
            <button
              type="button"
              className="btn secondary"
              disabled={!document}
              onClick={async () => {
                const ok = await copyTextToClipboard(documentJson);
                showToast({
                  tone: ok ? "success" : "warning",
                  title: ok ? t("common.copiedToClipboard") : t("common.copyFailed"),
                });
              }}
            >
              {t("hostTransfer.copyJson")}
            </button>
            <button
              type="button"
              className="btn secondary"
              disabled={!document}
              onClick={async () => {
                const date = new Date().toISOString().slice(0, 10);
                try {
                  const saved = await saveTextFile(
                    `skein-hosts-${date}.json`,
                    documentJson,
                  );
                  showToast({
                    tone: "success",
                    title: t("common.downloadStarted"),
                    message: saved,
                  });
                } catch (error) {
                  showToast({
                    tone: "error",
                    title: t("common.error"),
                    message: errorMessage(error),
                  });
                }
              }}
            >
              {t("hostTransfer.downloadJson")}
            </button>
          </div>
        </div>
      ) : (
        <div className="stack">
          <div className="form-grid">
            <Field label={t("hostTransfer.conflictPolicy")}>
              <select
                className="select"
                value={policy}
                onChange={(event) => {
                  setPolicy(event.target.value as ImportConflictPolicy);
                  setPreview(null);
                }}
              >
                <option value="fail">{t("hostTransfer.policyFail")}</option>
                <option value="skip">{t("hostTransfer.policySkip")}</option>
                <option value="overwrite">{t("hostTransfer.policyOverwrite")}</option>
                <option value="rename">{t("hostTransfer.policyRename")}</option>
              </select>
            </Field>
            <div style={{ display: "flex", alignItems: "flex-end", paddingBottom: 8 }}>
              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={allowMissing}
                  onChange={(event) => {
                    setAllowMissing(event.target.checked);
                    setPreview(null);
                  }}
                />
                <span>{t("hostTransfer.allowMissing")}</span>
              </label>
            </div>
          </div>
          <Field label={t("hostTransfer.importInput")}>
            <div className="row wrap" style={{ marginBottom: 6 }}>
              <label className="btn sm secondary" style={{ cursor: "pointer" }}>
                <Upload size={14} />
                {t("hostTransfer.chooseJson")}
                <input
                  type="file"
                  accept=".json,application/json"
                  style={{ display: "none" }}
                  onChange={(event) => void handleFile(event.target.files?.[0])}
                />
              </label>
            </div>
            <textarea
              className="textarea mono transfer-document"
              value={rawJson}
              onChange={(event) => {
                setRawJson(event.target.value);
                setPreview(null);
                setResult(null);
                setImportError(null);
              }}
              placeholder={t("hostTransfer.pasteJson")}
              spellCheck={false}
            />
          </Field>
          {importError ? <InlineError message={importError} /> : null}
          {preview ? (
            <div className="import-preview">
              <div className="row between">
                <h3>{t("hostTransfer.previewTitle")}</h3>
                {preview.would_fail ? (
                  <StatusBadge tone="danger">{t("hostTransfer.wouldFail")}</StatusBadge>
                ) : (
                  <StatusBadge tone="success">
                    <CheckCircle2 size={12} />
                    {t("common.ready")}
                  </StatusBadge>
                )}
              </div>
              <div className="import-stats">
                <div className="import-stat">
                  <span>{t("hostTransfer.groupsCreate")}</span>
                  <strong>{preview.groups_to_create}</strong>
                </div>
                <div className="import-stat">
                  <span>{t("hostTransfer.groupsUpdate")}</span>
                  <strong>{preview.groups_updated}</strong>
                </div>
                <div className="import-stat">
                  <span>{t("hostTransfer.hostsCreate")}</span>
                  <strong>{preview.hosts_to_create.length}</strong>
                </div>
                <div className="import-stat">
                  <span>{t("hostTransfer.hostsUpdate")}</span>
                  <strong>
                    {preview.hosts_updated.length + preview.hosts_skipped.length}
                  </strong>
                </div>
              </div>
              {preview.conflicts.length > 0 ? (
                <div style={{ marginTop: 10 }}>
                  <div className="field-label">{t("hostTransfer.conflicts")}</div>
                  <ul className="import-list">
                    {preview.conflicts.map((conflict, index) => (
                      <li key={`${conflict.kind}-${conflict.name}-${index}`}>
                        {conflict.kind} · {conflict.name} → {conflict.resolution}
                      </li>
                    ))}
                  </ul>
                </div>
              ) : null}
              {preview.warnings.length > 0 ? (
                <div style={{ marginTop: 10 }}>
                  <div className="field-label">{t("hostTransfer.warnings")}</div>
                  <ul className="import-list">
                    {preview.warnings.map((warning, index) => (
                      <li key={`${warning.code}-${index}`}>
                        {warning.code}: {warning.message}
                      </li>
                    ))}
                  </ul>
                </div>
              ) : null}
            </div>
          ) : null}
          {result ? (
            <div className="import-preview">
              <h3>{t("hostTransfer.resultTitle")}</h3>
              <div className="import-stats">
                <div className="import-stat">
                  <span>{t("hostTransfer.groupsCreate")}</span>
                  <strong>{result.groups_created}</strong>
                </div>
                <div className="import-stat">
                  <span>{t("hostTransfer.groupsUpdate")}</span>
                  <strong>{result.groups_updated}</strong>
                </div>
                <div className="import-stat">
                  <span>{t("hostTransfer.hostsCreate")}</span>
                  <strong>{result.hosts_created.length}</strong>
                </div>
                <div className="import-stat">
                  <span>{t("hostTransfer.hostsUpdate")}</span>
                  <strong>{result.hosts_updated.length}</strong>
                </div>
              </div>
              {result.warnings.length > 0 ? (
                <ul className="import-list">
                  {result.warnings.map((warning, index) => (
                    <li key={`${warning.code}-${index}`}>{warning.message}</li>
                  ))}
                </ul>
              ) : null}
            </div>
          ) : null}
          {busy ? <Spinner label={t("common.loading")} /> : null}
        </div>
      )}
    </Modal>
  );
}
