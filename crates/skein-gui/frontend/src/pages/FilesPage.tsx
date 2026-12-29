import { useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDownToLine,
  ArrowUp,
  ArrowUpFromLine,
  ChevronDown,
  ChevronRight,
  Download,
  FileText,
  Folder,
  FolderOpen,
  RefreshCw,
  Settings2,
  Upload,
  XCircle,
} from "lucide-react";
import { errorMessage } from "../api/client";
import { daemonApi } from "../api/daemon";
import type {
  Operation,
  SftpEntry,
  SftpGetParams,
  SftpListResult,
  SftpPreviewEnvelope,
  SftpPutParams,
  SftpTransferResult,
  TransferDirection,
  TransferVerifyMode,
} from "../api/types";
import {
  CopyButton,
  EmptyState,
  Field,
  InlineError,
  ProgressBar,
  StatusBadge,
  operationTone,
} from "../components/ui";
import { useI18n } from "../i18n";
import { useAppStore } from "../state/store";
import {
  formatBytes,
  formatDateTime,
  formatDuration,
  shortId,
} from "../utils/format";
import {
  entryCanBeDownloaded,
  entryOpensDirectory,
  parentRemotePath,
  remoteBreadcrumbs,
  uploadTargetForDirectory,
} from "../utils/fileBrowser";
import { newIdempotencyKey } from "../utils/ids";

function activeStatus(status: string): boolean {
  return status === "queued" || status === "running";
}

export function FilesPage({
  embedded = false,
  initialHostId = null,
}: {
  embedded?: boolean;
  initialHostId?: string | null;
} = {}) {
  const { t, locale } = useI18n();
  const {
    hosts,
    sessions,
    operations,
    sftpProgress,
    bridgeStatus,
    upsertOperation,
    waitForOperation,
    cancelOperation,
    refreshOperations,
    showToast,
  } = useAppStore();

  const connectedSessions = useMemo(
    () => sessions.filter((session) => session.status === "connected"),
    [sessions],
  );
  const [targetMode, setTargetMode] = useState<"host" | "session">("host");
  const [hostId, setHostId] = useState("");
  const [sessionId, setSessionId] = useState("");
  const [direction, setDirection] = useState<TransferDirection>("put");
  const [localPath, setLocalPath] = useState("");
  const [remotePath, setRemotePath] = useState("");
  const [verify, setVerify] = useState<TransferVerifyMode>("size");
  const [resume, setResume] = useState(false);
  const [overwrite, setOverwrite] = useState(true);
  const [chunkSize, setChunkSize] = useState("");
  const [maxBytes, setMaxBytes] = useState("");
  const [rateLimit, setRateLimit] = useState("");
  const [preview, setPreview] = useState<SftpPreviewEnvelope | null>(null);
  const [selectedOperationId, setSelectedOperationId] = useState<string | null>(null);
  const [busy, setBusy] = useState<"preview" | "start" | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [remoteDirectory, setRemoteDirectory] = useState(".");
  const [directoryInput, setDirectoryInput] = useState(".");
  const [listing, setListing] = useState<SftpListResult | null>(null);
  const [selectedEntry, setSelectedEntry] = useState<SftpEntry | null>(null);
  const [directoryLoading, setDirectoryLoading] = useState(false);
  const [directoryError, setDirectoryError] = useState<string | null>(null);
  const [transferSettingsOpen, setTransferSettingsOpen] = useState(false);
  const directoryRequest = useRef(0);
  const submitKey = useRef<{ signature: string; key: string } | null>(null);
  const appliedInitialHost = useRef<string | null>(null);
  const browserTarget = useMemo(() => {
    if (targetMode === "host") {
      return hostId ? { host_id: hostId } : null;
    }
    return sessionId ? { session_id: sessionId } : null;
  }, [hostId, sessionId, targetMode]);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refreshOperations().catch(() => {});
  }, [bridgeStatus.daemon_connected, refreshOperations]);

  useEffect(() => {
    if (!hostId && hosts.length > 0) {
      setHostId(hosts[0].id);
    }
  }, [hostId, hosts]);

  useEffect(() => {
    if (!initialHostId || appliedInitialHost.current === initialHostId) return;
    if (!hosts.some((host) => host.id === initialHostId)) return;
    appliedInitialHost.current = initialHostId;
    setTargetMode("host");
    setHostId(initialHostId);
    setPreview(null);
  }, [hosts, initialHostId]);

  useEffect(() => {
    if (!sessionId && connectedSessions.length > 0) {
      setSessionId(connectedSessions[0].id);
    }
    if (
      connectedSessions.length === 0 &&
      targetMode === "session" &&
      hosts.length > 0
    ) {
      setTargetMode("host");
    }
  }, [connectedSessions, hostId, hosts.length, sessionId, targetMode]);

  const loadRemoteDirectory = async (
    path: string,
    targetOverride?: { host_id: string } | { session_id: string } | null,
  ) => {
    const target = targetOverride === undefined ? browserTarget : targetOverride;
    const requestId = ++directoryRequest.current;
    if (!bridgeStatus.daemon_connected) {
      setListing(null);
      setSelectedEntry(null);
      setDirectoryLoading(false);
      setDirectoryError(t("files.browserNotConnected"));
      return;
    }
    if (!target) {
      setListing(null);
      setSelectedEntry(null);
      setDirectoryLoading(false);
      setDirectoryError(null);
      return;
    }
    setDirectoryLoading(true);
    setDirectoryError(null);
    try {
      const outcome = await daemonApi.sftpList({
        ...target,
        path: path.trim() || ".",
        max_entries: 1000,
      });
      if (requestId !== directoryRequest.current) return;
      const next = outcome.result as SftpListResult;
      setListing(next);
      setRemoteDirectory(next.path);
      setDirectoryInput(next.path);
      setSelectedEntry(null);
      if (direction === "put" && localPath.trim()) {
        const destination = uploadTargetForDirectory(next.path, localPath);
        if (destination) setRemotePath(destination);
      }
    } catch (error) {
      if (requestId !== directoryRequest.current) return;
      setDirectoryError(errorMessage(error));
    } finally {
      if (requestId === directoryRequest.current) {
        setDirectoryLoading(false);
      }
    }
  };

  useEffect(() => {
    directoryRequest.current += 1;
    setListing(null);
    setSelectedEntry(null);
    setRemoteDirectory(".");
    setDirectoryInput(".");
    setDirectoryError(null);
    setDirectoryLoading(false);
    if (!bridgeStatus.daemon_connected || !browserTarget) return;
    void loadRemoteDirectory(".", browserTarget);
    // Target identity determines the browser root; reload on reconnect.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bridgeStatus.daemon_connected, browserTarget]);

  useEffect(
    () => () => {
      directoryRequest.current += 1;
    },
    [],
  );

  const navigateToDirectory = (path: string) => {
    const requested = path.trim() || ".";
    setDirectoryError(null);
    setSelectedEntry(null);
    setDirectoryInput(requested);
    void loadRemoteDirectory(requested);
  };

  const handleSelectEntry = (entry: SftpEntry) => {
    if (entryOpensDirectory(entry)) {
      navigateToDirectory(entry.path);
      return;
    }
    if (!entryCanBeDownloaded(entry)) return;
    setSelectedEntry(entry);
  };

  const handlePrepareDownload = (entry?: SftpEntry | null) => {
    const target = entry ?? selectedEntry;
    if (!target || !entryCanBeDownloaded(target)) return;
    setSelectedEntry(target);
    setDirection("get");
    setRemotePath(target.path);
    setPreview(null);
    setFormError(null);
  };

  const handlePrepareUploadHere = () => {
    const directory = listing?.path ?? remoteDirectory;
    const destination = uploadTargetForDirectory(directory, localPath);
    if (!destination) {
      setFormError(t("files.uploadPathRequired"));
      return;
    }
    setDirection("put");
    setRemotePath(destination);
    setPreview(null);
    setFormError(null);
  };

  const handleLocalPathChange = (value: string) => {
    setLocalPath(value);
    setPreview(null);
    if (direction !== "put") return;
    const directory = listing?.path ?? remoteDirectory;
    const next = uploadTargetForDirectory(directory, value);
    const previous = uploadTargetForDirectory(directory, localPath);
    if (next && (!remotePath.trim() || remotePath === previous)) {
      setRemotePath(next);
    }
  };

  const transferOperations = useMemo(
    () =>
      operations
        .filter(
          (operation) =>
            operation.kind === "sftp.put" || operation.kind === "sftp.get",
        )
        .sort((left, right) => right.created_at.localeCompare(left.created_at)),
    [operations],
  );

  const selectedOperation =
    operations.find((operation) => operation.id === selectedOperationId) ??
    transferOperations[0] ??
    null;

  const selectedProgress = selectedOperation
    ? sftpProgress[selectedOperation.id] ?? null
    : null;

  const result = useMemo<SftpTransferResult | null>(() => {
    if (
      !selectedOperation?.result ||
      typeof selectedOperation.result !== "object" ||
      selectedOperation.result === null
    ) {
      return null;
    }
    return selectedOperation.result as SftpTransferResult;
  }, [selectedOperation]);

  const parsedProgress = (() => {
    if (
      selectedOperation?.status === "succeeded" ||
      selectedOperation?.status === "failed" ||
      selectedOperation?.status === "cancelled"
    ) {
      return 1;
    }
    if (selectedProgress?.percent !== undefined) {
      return Math.min(1, Math.max(0, selectedProgress.percent / 100));
    }
    return selectedOperation?.progress ?? 0;
  })();

  const buildParams = (): SftpPutParams | SftpGetParams | null => {
    const local = localPath.trim();
    const remote = remotePath.trim();
    if (!local || !remote) {
      setFormError(t("files.pathRequired"));
      return null;
    }
    if (targetMode === "host" && !hostId) {
      setFormError(t("files.targetRequired"));
      return null;
    }
    if (targetMode === "session" && !sessionId) {
      setFormError(t("files.targetRequired"));
      return null;
    }
    const optionalNumber = (
      raw: string,
      min: number,
      max: number,
      errorKey: Parameters<typeof t>[0],
    ): number | null | undefined => {
      if (!raw.trim()) return undefined;
      const value = Number(raw);
      if (!Number.isInteger(value) || value < min || value > max) {
        setFormError(t(errorKey));
        return null;
      }
      return value;
    };
    const parsedChunk = optionalNumber(
      chunkSize,
      4_096,
      4_194_304,
      "validation.chunkSize",
    );
    if (parsedChunk === null) return null;
    const parsedMax = optionalNumber(
      maxBytes,
      1,
      68_719_476_736,
      "validation.maxFileBytes",
    );
    if (parsedMax === null) return null;
    const parsedRate = optionalNumber(
      rateLimit,
      1_024,
      10_737_418_240,
      "validation.rateLimit",
    );
    if (parsedRate === null) return null;

    return {
      ...(targetMode === "host"
        ? { host_id: hostId }
        : { session_id: sessionId }),
      local_path: local,
      remote_path: remote,
      verify,
      resume,
      overwrite,
      ...(parsedChunk !== undefined ? { chunk_size_bytes: parsedChunk } : {}),
      ...(parsedMax !== undefined ? { max_bytes: parsedMax } : {}),
      ...(parsedRate !== undefined ? { rate_limit_bps: parsedRate } : {}),
    };
  };

  const handlePreview = async () => {
    setFormError(null);
    const params = buildParams();
    if (!params) return;
    setBusy("preview");
    setPreview(null);
    try {
      const outcome =
        direction === "put"
          ? await daemonApi.sftpPut(params, { dry_run: true })
          : await daemonApi.sftpGet(params, { dry_run: true });
      setPreview(outcome.result as SftpPreviewEnvelope);
    } catch (error) {
      setFormError(errorMessage(error));
      showToast({
        tone: "error",
        title: t("files.previewFailed"),
        message: errorMessage(error),
      });
    } finally {
      setBusy(null);
    }
  };

  const handleStart = async () => {
    setFormError(null);
    const params = buildParams();
    if (!params) return;
    setBusy("start");
    try {
      const signature = JSON.stringify({ direction, params });
      if (!submitKey.current || submitKey.current.signature !== signature) {
        submitKey.current = {
          signature,
          key: newIdempotencyKey("gui-sftp"),
        };
      }
      const outcome =
        direction === "put"
          ? await daemonApi.sftpPut(params, {
              idempotency_key: submitKey.current.key,
            })
          : await daemonApi.sftpGet(params, {
              idempotency_key: submitKey.current.key,
            });
      const operation = outcome.result as Operation;
      upsertOperation(operation);
      setSelectedOperationId(operation.id);
      setPreview(null);
      showToast({
        tone: "success",
        title: t("files.started"),
        message: operation.id,
      });
    } catch (error) {
      setFormError(errorMessage(error));
      showToast({
        tone: "error",
        title: t("files.startFailed"),
        message: errorMessage(error),
      });
    } finally {
      setBusy(null);
    }
  };

  const handleCancel = async () => {
    if (!selectedOperation) return;
    const updated = await cancelOperation(selectedOperation.id);
    if (updated) {
      showToast({
        tone: updated.status === "cancelled" ? "success" : "info",
        title:
          updated.status === "cancelled"
            ? t("files.cancelled")
            : t("operations.notCancellable"),
      });
    }
  };

  const handleWait = async () => {
    if (!selectedOperation) return;
    const updated = await waitForOperation(selectedOperation.id, 10_000);
    if (updated && activeStatus(updated.status)) {
      showToast({ tone: "info", title: t("operations.waitTimedOut") });
    }
  };

  const wholeNumberError = (raw: string, min: number, max: number) => {
    if (!raw.trim()) return false;
    const value = Number(raw);
    return !Number.isInteger(value) || value < min || value > max;
  };
  const rangeInvalid =
    wholeNumberError(chunkSize, 4_096, 4_194_304) ||
    wholeNumberError(maxBytes, 1, 68_719_476_736) ||
    wholeNumberError(rateLimit, 1_024, 10_737_418_240);
  const entryTypeLabel = (kind: SftpEntry["type"]) => {
    switch (kind) {
      case "directory":
        return t("files.entryDirectory");
      case "file":
        return t("files.entryFile");
      case "symlink":
        return t("files.entrySymlink");
      default:
        return t("files.entryOther");
    }
  };
  const currentDirectory = listing?.path ?? remoteDirectory;
  const currentTargetSummary = (() => {
    if (targetMode === "host") {
      const host = hosts.find((item) => item.id === hostId);
      return host
        ? `${host.name} · ${host.username}@${host.hostname}`
        : t("files.targetRequired");
    }
    const session = connectedSessions.find((item) => item.id === sessionId);
    return session
      ? `${session.title} · ${session.hostname}`
      : t("files.targetRequired");
  })();

  return (
    <div className={embedded ? "files-page files-page-embedded" : "page"}>
      {!embedded ? (
        <div className="page-head">
          <div>
            <h2>{t("files.title")}</h2>
            <p>{t("files.desc")}</p>
          </div>
          <button
            type="button"
            className="btn secondary"
            onClick={() => void refreshOperations().catch(() => {})}
          >
            <RefreshCw size={14} />
            {t("common.refresh")}
          </button>
        </div>
      ) : null}

      <section
        className="card directory-browser-card"
        aria-label={t("files.browserTitle")}
      >
        {!embedded ? (
          <div className="card-header">
            <div>
              <h3>{t("files.browserTitle")}</h3>
              <p>{t("files.browserDesc")}</p>
            </div>
          </div>
        ) : null}

        <div className="directory-browser-head">
          <div className="directory-toolbar directory-browser-bar">
            <span className="directory-browser-title">
              <FolderOpen size={14} />
              <span>{t("files.browserTitle")}</span>
            </span>
            <button
              type="button"
              className="btn sm secondary icon-only"
              onClick={() =>
                navigateToDirectory(parentRemotePath(currentDirectory))
              }
              disabled={!listing || currentDirectory === "/"}
              title={t("files.browserGoUp")}
              aria-label={t("files.browserGoUp")}
            >
              <ArrowUp size={14} />
            </button>
            <div
              className="directory-breadcrumbs"
              aria-label={t("files.browserPath")}
            >
              {remoteBreadcrumbs(currentDirectory).map((crumb, index) => (
                <span key={crumb.path} className="directory-crumb-wrap">
                  {index > 0 ? (
                    <ChevronRight size={12} className="muted" />
                  ) : null}
                  <button
                    type="button"
                    className="directory-crumb"
                    onClick={() => navigateToDirectory(crumb.path)}
                    disabled={directoryLoading}
                  >
                    {crumb.label}
                  </button>
                </span>
              ))}
            </div>
            <form
              className="directory-path-form"
              onSubmit={(event) => {
                event.preventDefault();
                navigateToDirectory(directoryInput);
              }}
            >
              <input
                className="input mono"
                aria-label={t("files.browserPath")}
                value={directoryInput}
                onChange={(event) => setDirectoryInput(event.target.value)}
                placeholder="/home/user"
                spellCheck={false}
              />
              <button
                type="submit"
                className="btn sm secondary"
                disabled={!browserTarget || directoryLoading}
              >
                {t("files.browserGo")}
              </button>
            </form>
            <button
              type="button"
              className="btn sm secondary icon-only"
              onClick={() => void loadRemoteDirectory(currentDirectory)}
              disabled={!browserTarget || directoryLoading}
              title={t("files.browserRefresh")}
              aria-label={t("files.browserRefresh")}
            >
              <RefreshCw size={14} />
            </button>
            {listing ? (
              <StatusBadge
                tone="teal"
                title={t("files.browserSummary", {
                  total: listing.total_entries,
                  returned: listing.returned_entries,
                })}
              >
                {t("files.browserCount", { total: listing.total_entries })}
              </StatusBadge>
            ) : null}
            <button
              type="button"
              className="btn sm secondary icon-only"
              onClick={handlePrepareUploadHere}
              disabled={!listing || directoryLoading}
              title={t("files.browserUploadHere")}
              aria-label={t("files.browserUploadHere")}
            >
              <Upload size={14} />
            </button>
            <button
              type="button"
              className="btn sm secondary icon-only"
              onClick={() => handlePrepareDownload()}
              disabled={!selectedEntry}
              title={t("files.browserDownloadSelected")}
              aria-label={t("files.browserDownloadSelected")}
            >
              <Download size={14} />
            </button>
            <button
              type="button"
              className={`btn sm secondary directory-settings-toggle${
                transferSettingsOpen ? " active" : ""
              }`}
              aria-expanded={transferSettingsOpen}
              aria-controls="directory-transfer-settings"
              title={`${t("files.transferSettings")} · ${currentTargetSummary}`}
              onClick={() => setTransferSettingsOpen((open) => !open)}
            >
              <Settings2 size={13} />
              <span>{t("files.transferSettings")}</span>
              <ChevronDown
                size={13}
                className={`directory-settings-chevron${
                  transferSettingsOpen ? " open" : ""
                }`}
              />
            </button>
          </div>

          {transferSettingsOpen ? (
            <div
              id="directory-transfer-settings"
              className="directory-settings-body"
            >
              <Field label={t("files.target")}>
                <div className="segment-control">
                  <button
                    type="button"
                    className={`segment-button${
                      targetMode === "host" ? " active" : ""
                    }`}
                    onClick={() => {
                      setTargetMode("host");
                      setPreview(null);
                    }}
                  >
                    {t("files.targetHost")}
                  </button>
                  <button
                    type="button"
                    className={`segment-button${
                      targetMode === "session" ? " active" : ""
                    }`}
                    onClick={() => {
                      setTargetMode("session");
                      setPreview(null);
                    }}
                    disabled={connectedSessions.length === 0}
                  >
                    {t("files.targetSession")}
                  </button>
                </div>
              </Field>
              {targetMode === "host" ? (
                <Field label={t("files.host")} required>
                  <select
                    className="select"
                    aria-label={t("files.host")}
                    value={hostId}
                    onChange={(event) => {
                      setHostId(event.target.value);
                      setPreview(null);
                    }}
                  >
                    <option value="">{t("common.selectPlaceholder")}</option>
                    {hosts.map((host) => (
                      <option key={host.id} value={host.id}>
                        {host.name} · {host.username}@{host.hostname}:
                        {host.port}
                      </option>
                    ))}
                  </select>
                </Field>
              ) : (
                <Field label={t("files.session")} required>
                  <select
                    className="select"
                    aria-label={t("files.session")}
                    value={sessionId}
                    onChange={(event) => {
                      setSessionId(event.target.value);
                      setPreview(null);
                    }}
                  >
                    <option value="">{t("common.selectPlaceholder")}</option>
                    {connectedSessions.map((session) => (
                      <option key={session.id} value={session.id}>
                        {session.title} · {session.hostname}:{session.port}
                      </option>
                    ))}
                  </select>
                </Field>
              )}
            </div>
          ) : null}
        </div>

        <div className="directory-browser-content">
          {directoryError ? (
            <div className="directory-error-row">
              <InlineError message={directoryError} />
              <button
                type="button"
                className="btn sm secondary"
                onClick={() =>
                  void loadRemoteDirectory(
                    directoryInput.trim() || currentDirectory,
                  )
                }
                disabled={!browserTarget || directoryLoading}
              >
                {t("common.retry")}
              </button>
            </div>
          ) : null}

          {selectedEntry ? (
            <div className="directory-selected-row">
              <span
                className="muted mono text-caption truncate"
                title={selectedEntry.path}
              >
                {t("files.browserSelected", { path: selectedEntry.path })}
              </span>
            </div>
          ) : null}

          {!bridgeStatus.daemon_connected ? (
            <div className="directory-content-pad">
              <EmptyState
                compact
                icon={<FolderOpen size={22} />}
                title={t("files.browserNotConnected")}
              />
            </div>
          ) : !browserTarget ? (
            <div className="directory-content-pad">
              <EmptyState
                compact
                icon={<FolderOpen size={22} />}
                title={t("files.browserNoTarget")}
              />
            </div>
          ) : directoryLoading && !listing ? (
            <div className="directory-state">
              <span className="spinner small" />
              {t("files.browserLoading")}
            </div>
          ) : directoryError && !listing ? (
            <div className="directory-content-pad">
              <EmptyState
                compact
                icon={<FolderOpen size={22} />}
                title={t("files.browserLoadFailed")}
              />
            </div>
          ) : listing ? (
            <>
              {listing.truncated ? (
                <div className="inline-info directory-notice">
                  {t("files.browserTruncated", {
                    limit: listing.max_entries,
                    total: listing.total_entries,
                  })}
                </div>
              ) : null}
              {listing.entries.length === 0 ? (
                <div className="directory-content-pad">
                  <EmptyState
                    compact
                    icon={<FolderOpen size={22} />}
                    title={t("files.browserEmpty")}
                    description={t("files.browserEmptyDesc")}
                  />
                </div>
              ) : (
                <div className="table-wrap pane-scroll directory-table-wrap">
                  <table className="data-table directory-table">
                    <thead>
                      <tr>
                        <th>{t("files.entryName")}</th>
                        <th>{t("files.entryType")}</th>
                        <th>{t("files.entrySize")}</th>
                        <th>{t("files.entryPermissions")}</th>
                        <th>{t("files.entryModified")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {listing.entries.map((entry) => {
                        const selected = selectedEntry?.path === entry.path;
                        const directory = entryOpensDirectory(entry);
                        return (
                          <tr
                            key={entry.path}
                            className={`clickable${
                              directory ? " directory-row" : " file-row"
                            }${selected ? " selected" : ""}`}
                            onClick={() => handleSelectEntry(entry)}
                            onDoubleClick={() => {
                              if (!directory) {
                                handlePrepareDownload(entry);
                              }
                            }}
                          >
                            <td>
                              <button
                                type="button"
                                className={`file-entry-button${
                                  directory ? " is-directory" : ""
                                }`}
                                onClick={(event) => {
                                  event.stopPropagation();
                                  handleSelectEntry(entry);
                                }}
                                title={entry.path || entry.name}
                              >
                                {directory ? (
                                  <Folder size={16} />
                                ) : (
                                  <FileText size={15} />
                                )}
                                <span className="truncate">{entry.name}</span>
                                {directory ? (
                                  <ChevronRight
                                    size={13}
                                    className="directory-entry-chevron"
                                  />
                                ) : null}
                              </button>
                            </td>
                            <td>{entryTypeLabel(entry.type)}</td>
                            <td>
                              {directory
                                ? "—"
                                : entry.size != null
                                  ? formatBytes(entry.size)
                                  : "—"}
                            </td>
                            <td className="mono">
                              {entry.permissions_text ??
                                (entry.permissions != null
                                  ? entry.permissions.toString(8)
                                  : "—")}
                            </td>
                            <td>
                              {entry.mtime
                                ? formatDateTime(entry.mtime, locale)
                                : "—"}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )}
              {directoryLoading ? (
                <div className="directory-inline-loading muted row text-caption">
                  <span className="spinner small" />
                  {t("files.browserLoading")}
                </div>
              ) : null}
            </>
          ) : (
            <div className="directory-state">
              <span className="spinner small" />
              {t("files.browserLoading")}
            </div>
          )}
        </div>
      </section>

      <div className="files-layout">
        <section className="card">
          <div className="card-header">
            <div>
              <h3>{t("files.direction")}</h3>
              <p>{t("files.dropHint")}</p>
            </div>
            <div className="segment-control" style={{ minWidth: 190 }}>
              <button
                type="button"
                className={`segment-button${direction === "put" ? " active" : ""}`}
                onClick={() => {
                  setDirection("put");
                  setPreview(null);
                  const destination = uploadTargetForDirectory(
                    currentDirectory,
                    localPath,
                  );
                  if (destination && !remotePath.trim()) {
                    setRemotePath(destination);
                  }
                }}
              >
                <ArrowUpFromLine size={13} className="mr-8" />
                {t("files.upload")}
              </button>
              <button
                type="button"
                className={`segment-button${direction === "get" ? " active" : ""}`}
                onClick={() => {
                  setDirection("get");
                  setPreview(null);
                }}
              >
                <ArrowDownToLine size={13} className="mr-8" />
                {t("files.download")}
              </button>
            </div>
          </div>
          <div className="transfer-panel">
            <div className="stack">
              {formError ? <InlineError message={formError} /> : null}
              <div className="form-grid">
                <Field
                  label={
                    direction === "put"
                      ? t("files.localPathPut")
                      : t("files.localPathGet")
                  }
                  required
                >
                  <input
                    className="input mono"
                    value={localPath}
                    onChange={(event) => handleLocalPathChange(event.target.value)}
                    placeholder={direction === "put" ? "/home/user/file.bin" : "/tmp/file.bin"}
                    spellCheck={false}
                  />
                </Field>
                <Field
                  label={
                    direction === "put"
                      ? t("files.remotePathPut")
                      : t("files.remotePathGet")
                  }
                  required
                >
                  <input
                    className="input mono"
                    value={remotePath}
                    onChange={(event) => {
                      setRemotePath(event.target.value);
                      setPreview(null);
                    }}
                    placeholder="/tmp/file.bin"
                    spellCheck={false}
                  />
                </Field>
              </div>

              <details>
                <summary className="details-summary">
                  {t("files.advanced")}
                </summary>
                <div className="form-grid mt-12">
                  <Field label={t("files.verify")}>
                    <select
                      className="select"
                      value={verify}
                      onChange={(event) =>
                        setVerify(event.target.value as TransferVerifyMode)
                      }
                    >
                      <option value="size">{t("files.verifySize")}</option>
                      <option value="sha256">{t("files.verifySha")}</option>
                    </select>
                  </Field>
                  <div className="align-end-row">
                    <label className="checkbox-row">
                      <input
                        type="checkbox"
                        checked={overwrite}
                        onChange={(event) => setOverwrite(event.target.checked)}
                      />
                      <span>{t("files.overwrite")}</span>
                    </label>
                  </div>
                  <div className="span-2">
                    <label className="checkbox-row">
                      <input
                        type="checkbox"
                        checked={resume}
                        onChange={(event) => setResume(event.target.checked)}
                      />
                      <span>{t("files.resume")}</span>
                    </label>
                  </div>
                  <Field
                    label={t("files.chunkSize")}
                    error={
                      wholeNumberError(chunkSize, 4_096, 4_194_304)
                        ? t("validation.chunkSize")
                        : undefined
                    }
                  >
                    <input
                      className={`input${wholeNumberError(chunkSize, 4_096, 4_194_304) ? " invalid" : ""}`}
                      type="number"
                      value={chunkSize}
                      onChange={(event) => setChunkSize(event.target.value)}
                      placeholder="32768"
                    />
                  </Field>
                  <Field
                    label={t("files.maxBytes")}
                    error={
                      wholeNumberError(maxBytes, 1, 68_719_476_736)
                        ? t("validation.maxFileBytes")
                        : undefined
                    }
                  >
                    <input
                      className={`input${wholeNumberError(maxBytes, 1, 68_719_476_736) ? " invalid" : ""}`}
                      type="number"
                      value={maxBytes}
                      onChange={(event) => setMaxBytes(event.target.value)}
                      placeholder="536870912"
                    />
                  </Field>
                  <Field
                    label={t("files.rateLimit")}
                    className="span-2"
                    error={
                      wholeNumberError(rateLimit, 1_024, 10_737_418_240)
                        ? t("validation.rateLimit")
                        : undefined
                    }
                  >
                    <input
                      className={`input${wholeNumberError(rateLimit, 1_024, 10_737_418_240) ? " invalid" : ""}`}
                      type="number"
                      value={rateLimit}
                      onChange={(event) => setRateLimit(event.target.value)}
                      placeholder="0"
                    />
                  </Field>
                </div>
              </details>

              <div className="inline-info">{t("files.browserHint")}</div>

              {preview ? (
                <div className="transfer-progress-card">
                  <div className="transfer-progress-head">
                    <strong>{t("files.previewTitle")}</strong>
                    <StatusBadge tone="info">{t("files.dryRun")}</StatusBadge>
                  </div>
                  <dl className="kv-grid">
                    <div className="kv-item">
                      <dt>{t("files.direction")}</dt>
                      <dd>{t(`direction.${preview.direction}`)}</dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t("files.verify")}</dt>
                      <dd>{t(`verify.${preview.verify}`)}</dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t("files.fileBytes")}</dt>
                      <dd>
                        {preview.local_size_bytes !== null &&
                        preview.local_size_bytes !== undefined
                          ? formatBytes(preview.local_size_bytes)
                          : "—"}
                      </dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t("files.chunkSize")}</dt>
                      <dd>{formatBytes(preview.chunk_size_bytes)}</dd>
                    </div>
                  </dl>
                </div>
              ) : null}

              <div className="row wrap" style={{ justifyContent: "flex-end" }}>
                <button
                  type="button"
                  className="btn secondary"
                  onClick={() => void handlePreview()}
                  disabled={busy !== null || rangeInvalid}
                >
                  {busy === "preview" ? <span className="spinner small" /> : <FolderOpen size={14} />}
                  {t("files.preview")}
                </button>
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => void handleStart()}
                  disabled={busy !== null || rangeInvalid}
                >
                  {busy === "start" ? (
                    <span className="spinner small" />
                  ) : direction === "put" ? (
                    <ArrowUpFromLine size={14} />
                  ) : (
                    <ArrowDownToLine size={14} />
                  )}
                  {t("files.start")}
                </button>
              </div>
            </div>
          </div>
        </section>

        <div className="stack">
          <section className="card">
            <div className="card-header">
              <div>
                <h3>{t("files.activeTitle")}</h3>
                <p>{t("files.dropHint")}</p>
              </div>
              {selectedOperation ? (
                <StatusBadge
                  tone={operationTone(selectedOperation.status)}
                  dot
                  pulse={activeStatus(selectedOperation.status)}
                >
                  {t(
                    `status.${selectedOperation.status}` as Parameters<typeof t>[0],
                  )}
                </StatusBadge>
              ) : null}
            </div>
            <div className="card-body">
              {!selectedOperation ? (
                <EmptyState
                  compact
                  icon={<FolderOpen size={22} />}
                  title={t("files.noActive")}
                  description={t("files.dryRun")}
                />
              ) : (
                <div className="stack">
                  <div className="row between">
                    <div className="row wrap">
                      <StatusBadge tone="teal">
                        {selectedOperation.kind === "sftp.put"
                          ? t("direction.put")
                          : t("direction.get")}
                      </StatusBadge>
                      <span
                        className="mono text-caption"
                        title={selectedOperation.id}
                      >
                        {shortId(selectedOperation.id, 10)}
                      </span>
                    </div>
                    <CopyButton text={selectedOperation.id} />
                  </div>

                  <div>
                    <div className="progress-row mb-12">
                      <ProgressBar
                        value={parsedProgress}
                        tone={
                          selectedOperation.status === "failed"
                            ? "danger"
                            : selectedOperation.status === "cancelled"
                              ? "amber"
                              : "teal"
                        }
                        animated={activeStatus(selectedOperation.status)}
                      />
                      <span className="mono text-caption">
                        {Math.round(parsedProgress * 100)}%
                      </span>
                    </div>
                    <div className="muted text-caption">
                      {selectedProgress
                        ? `${formatBytes(selectedProgress.transferred_bytes)} / ${formatBytes(selectedProgress.total_bytes)}`
                        : (selectedOperation.message ??
                          formatDateTime(selectedOperation.created_at, locale))}
                    </div>
                  </div>

                  {activeStatus(selectedOperation.status) ? (
                    <div className="row wrap">
                      <button
                        type="button"
                        className="btn sm secondary"
                        onClick={() => void handleWait()}
                      >
                        {t("files.wait")}
                      </button>
                      <button
                        type="button"
                        className="btn sm ghost"
                        onClick={() => void handleCancel()}
                      >
                        <XCircle size={13} />
                        {t("files.cancel")}
                      </button>
                    </div>
                  ) : null}

                  {selectedOperation.error ? (
                    <InlineError
                      message={`[${selectedOperation.error.code}] ${selectedOperation.error.message}`}
                    />
                  ) : null}

                  {result ? (
                    <dl className="kv-grid">
                      <div className="kv-item">
                        <dt>{t("files.fileBytes")}</dt>
                        <dd>{formatBytes(result.file_bytes)}</dd>
                      </div>
                      <div className="kv-item">
                        <dt>{t("files.resumedBytes")}</dt>
                        <dd>{formatBytes(result.resumed_bytes)}</dd>
                      </div>
                      <div className="kv-item">
                        <dt>{t("files.verifiedBy")}</dt>
                        <dd>{t(`verify.${result.verified_by}`)}</dd>
                      </div>
                      <div className="kv-item">
                        <dt>{t("files.duration")}</dt>
                        <dd>{formatDuration(result.duration_ms)}</dd>
                      </div>
                      <div className="kv-item" style={{ gridColumn: "1 / -1" }}>
                        <dt>{t("files.sha256")}</dt>
                        <dd className="hash">{result.sha256}</dd>
                      </div>
                    </dl>
                  ) : null}
                </div>
              )}
            </div>
          </section>

          <section className="card">
            <div className="card-header">
              <div>
                <h3>{t("files.history")}</h3>
                <p>{t("files.pickOperation")}</p>
              </div>
              <StatusBadge tone="neutral">{transferOperations.length}</StatusBadge>
            </div>
            {transferOperations.length === 0 ? (
              <EmptyState
                compact
                icon={<FolderOpen size={20} />}
                title={t("files.emptyHistory")}
              />
            ) : (
              <div className="pane-scroll" style={{ maxHeight: 360 }}>
                {transferOperations.map((operation) => {
                  const opResult =
                    operation.result &&
                    typeof operation.result === "object" &&
                    operation.result !== null
                      ? (operation.result as SftpTransferResult)
                      : null;
                  return (
                    <div
                      key={operation.id}
                      className={`history-row${
                        selectedOperation?.id === operation.id ? " selected" : ""
                      }`}
                      role="button"
                      tabIndex={0}
                      onClick={() => setSelectedOperationId(operation.id)}
                      onKeyDown={(event) => {
                        if (event.key === "Enter" || event.key === " ") {
                          event.preventDefault();
                          setSelectedOperationId(operation.id);
                        }
                      }}
                    >
                      <StatusBadge
                        tone={operationTone(operation.status)}
                        dot={activeStatus(operation.status)}
                        pulse={activeStatus(operation.status)}
                      >
                        {operation.kind === "sftp.put"
                          ? t("direction.put")
                          : t("direction.get")}
                      </StatusBadge>
                      <div className="compact-row-main">
                        <div
                          className="compact-row-title mono text-caption truncate"
                          title={opResult?.remote_path ?? operation.resource_id ?? operation.id}
                        >
                          {opResult?.remote_path ?? operation.resource_id ?? operation.id}
                        </div>
                        <div className="compact-row-sub">
                          {t(
                            `status.${operation.status}` as Parameters<typeof t>[0],
                          )}{" "}
                          · {formatDateTime(operation.created_at, locale)}
                        </div>
                      </div>
                      <span className="muted text-caption">
                        {activeStatus(operation.status)
                          ? `${Math.round((operation.progress ?? 0) * 100)}%`
                          : ""}
                      </span>
                    </div>
                  );
                })}
              </div>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}
