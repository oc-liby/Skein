import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Download,
  Edit3,
  FolderPlus,
  Plus,
  RefreshCw,
  Search,
  Server,
  SquareTerminal,
  Trash2,
  Upload,
} from "lucide-react";
import { errorMessage, normalizeVelaError } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type { Group, Host, VelaError } from "../../api/types";
import { useDebouncedValue } from "../../hooks/useDebouncedValue";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { formatNumber } from "../../utils/format";
import { newIdempotencyKey } from "../../utils/ids";
import {
  ConfirmDialog,
  EmptyState,
  InlineError,
  StatusBadge,
} from "../../components/ui";
import { GroupDialog } from "./GroupDialog";
import { HostDetail } from "./HostDetail";
import { HostEditor } from "./HostEditor";
import { HostTransferDialog } from "./HostTransferDialog";

type EditorState = { mode: "create" } | { mode: "edit"; host: Host };
const PAGE_SIZE = 200;

export function HostsPage() {
  const { t } = useI18n();
  const {
    hosts: allHosts,
    groups,
    credentials,
    operations,
    dataRevision,
    intent,
    clearIntent,
    bridgeStatus,
    refreshHosts,
    refreshGroups,
    refreshCredentials,
    upsertHost,
    upsertOperation,
    upsertSession,
    waitForOperation,
    cancelOperation,
    navigate,
    showToast,
  } = useAppStore();

  const [search, setSearch] = useState("");
  const debouncedSearch = useDebouncedValue(search, 180);
  const [selectedGroupId, setSelectedGroupId] = useState<string | null>(null);
  const [selectedTags, setSelectedTags] = useState<string[]>([]);
  const [hosts, setHosts] = useState<Host[]>([]);
  const [total, setTotal] = useState(0);
  const [pageOffset, setPageOffset] = useState(0);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<VelaError | null>(null);
  const [selectedHostId, setSelectedHostId] = useState<string | null>(null);
  const [localRevision, setLocalRevision] = useState(0);
  const [editor, setEditor] = useState<EditorState | null>(null);
  const [groupDialog, setGroupDialog] = useState<Group | "create" | null>(null);
  const [deleteGroupTarget, setDeleteGroupTarget] = useState<Group | null>(null);
  const [deleteHostTarget, setDeleteHostTarget] = useState<Host | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [transferMode, setTransferMode] = useState<"import" | "export" | null>(null);
  const [testingHostId, setTestingHostId] = useState<string | null>(null);
  const [openingHostId, setOpeningHostId] = useState<string | null>(null);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refreshGroups().catch(() => {});
    void refreshHosts().catch(() => {});
    void refreshCredentials().catch(() => {});
  }, [
    bridgeStatus.daemon_connected,
    refreshCredentials,
    refreshGroups,
    refreshHosts,
  ]);

  useEffect(() => {
    if (intent === "new-host") {
      clearIntent();
      setEditor({ mode: "create" });
    } else if (intent === "import-hosts") {
      clearIntent();
      setTransferMode("import");
    }
  }, [clearIntent, intent]);

  useEffect(() => {
    setPageOffset(0);
  }, [debouncedSearch, selectedGroupId, selectedTags]);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    let cancelled = false;
    setLoading(true);
    const timer = window.setTimeout(() => {
      void daemonApi
        .hostList({
          search: debouncedSearch.trim() || null,
          group_id: selectedGroupId,
          tags: selectedTags,
          limit: PAGE_SIZE,
          offset: pageOffset,
          sort: "name",
          descending: false,
        })
        .then((page) => {
          if (cancelled) return;
          setHosts(page.items);
          setTotal(page.total);
          setLoadError(null);
          setSelectedHostId((current) => {
            if (!current) return current;
            const exists =
              page.items.some((host) => host.id === current) ||
              allHosts.some((host) => host.id === current);
            return exists ? current : null;
          });
        })
        .catch((error) => {
          if (!cancelled) setLoadError(normalizeVelaError(error));
        })
        .finally(() => {
          if (!cancelled) setLoading(false);
        });
    }, 0);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [
    allHosts,
    bridgeStatus.daemon_connected,
    dataRevision,
    debouncedSearch,
    localRevision,
    pageOffset,
    selectedGroupId,
    selectedTags,
  ]);

  const allTags = useMemo(() => {
    const tags = new Set<string>();
    for (const host of allHosts) {
      for (const tag of host.tags) tags.add(tag);
    }
    return [...tags].sort((left, right) => left.localeCompare(right));
  }, [allHosts]);

  const selectedGroup = useMemo(
    () => groups.find((group) => group.id === selectedGroupId) ?? null,
    [groups, selectedGroupId],
  );

  const selectedHost = useMemo(
    () =>
      hosts.find((host) => host.id === selectedHostId) ??
      allHosts.find((host) => host.id === selectedHostId) ??
      null,
    [allHosts, hosts, selectedHostId],
  );

  const latestTestOperation = useMemo(() => {
    if (!selectedHost) return null;
    const matching = operations.filter(
      (operation) =>
        operation.kind === "host.test_connection" &&
        operation.resource_id === selectedHost.id,
    );
    matching.sort((left, right) =>
      right.created_at.localeCompare(left.created_at),
    );
    return matching[0] ?? null;
  }, [operations, selectedHost]);

  const hasFilters =
    search.trim().length > 0 ||
    selectedGroupId !== null ||
    selectedTags.length > 0;

  const toggleTag = (tag: string) => {
    setSelectedTags((current) =>
      current.includes(tag)
        ? current.filter((item) => item !== tag)
        : [...current, tag],
    );
  };

  const clearFilters = () => {
    setSearch("");
    setSelectedGroupId(null);
    setSelectedTags([]);
  };

  const reload = useCallback(() => {
    setLocalRevision((value) => value + 1);
    void refreshHosts().catch(() => {});
    void refreshGroups().catch(() => {});
  }, [refreshGroups, refreshHosts]);

  const handleHostSaved = (saved: Host) => {
    upsertHost(saved);
    setSelectedHostId(saved.id);
    setEditor(null);
    reload();
  };

  const handleRunTest = async (host: Host) => {
    setTestingHostId(host.id);
    try {
      const outcome = await daemonApi.hostTestConnection(host.id, {
        idempotency_key: newIdempotencyKey("gui-host-test"),
      });
      upsertOperation(outcome.result);
      showToast({
        tone: "info",
        title: t("hosts.testStarted"),
        message: outcome.result.id,
      });
      void waitForOperation(outcome.result.id, 15_000);
    } catch (error) {
      showToast({
        tone: "error",
        title: t("hosts.testConnection"),
        message: errorMessage(error),
      });
    } finally {
      setTestingHostId(null);
    }
  };

  const handleOpenTerminal = async (host: Host) => {
    setOpeningHostId(host.id);
    try {
      const session = await daemonApi.sessionOpen(
        {
          host_id: host.id,
          cols: 120,
          rows: 32,
          encoding: host.encoding,
        },
        { idempotency_key: newIdempotencyKey("gui-session-open") },
      );
      upsertSession(session);
      showToast({ tone: "success", title: t("sessions.opened") });
      navigate("sessions");
    } catch (error) {
      showToast({
        tone: "error",
        title: t("hosts.startSessionFailed"),
        message: errorMessage(error),
      });
    } finally {
      setOpeningHostId(null);
    }
  };

  const handleDeleteHost = async () => {
    if (!deleteHostTarget) return;
    setDeleteBusy(true);
    setDeleteError(null);
    try {
      await daemonApi.hostDelete(deleteHostTarget.id, deleteHostTarget.revision, {
        idempotency_key: newIdempotencyKey("gui-host-delete"),
      });
      if (selectedHostId === deleteHostTarget.id) {
        setSelectedHostId(null);
      }
      setDeleteHostTarget(null);
      reload();
      showToast({ tone: "success", title: t("common.success") });
    } catch (error) {
      const normalized = normalizeVelaError(error);
      const details = normalized.details
        ? ` · ${JSON.stringify(normalized.details)}`
        : "";
      setDeleteError(`${errorMessage(normalized)}${details}`);
    } finally {
      setDeleteBusy(false);
    }
  };

  const handleDeleteGroup = async () => {
    if (!deleteGroupTarget) return;
    setDeleteBusy(true);
    setDeleteError(null);
    try {
      await daemonApi.groupDelete(
        deleteGroupTarget.id,
        deleteGroupTarget.revision,
        { idempotency_key: newIdempotencyKey("gui-group-delete") },
      );
      if (selectedGroupId === deleteGroupTarget.id) {
        setSelectedGroupId(null);
      }
      setDeleteGroupTarget(null);
      reload();
      showToast({ tone: "success", title: t("common.success") });
    } catch (error) {
      setDeleteError(errorMessage(error));
    } finally {
      setDeleteBusy(false);
    }
  };

  const editorHost = editor?.mode === "edit" ? editor.host : null;

  return (
    <div className="page hosts-page">
      <div className="hosts-layout">
        <aside className="host-explorer">
          <div className="pane-header">
            <h2>{t("hosts.explorerTitle")}</h2>
            <button
              type="button"
              className="icon-btn"
              title={t("hosts.newGroup")}
              onClick={() => setGroupDialog("create")}
            >
              <FolderPlus size={15} />
            </button>
          </div>
          <div className="pane-scroll">
            <div className="explorer-section">
              <div className="explorer-section-title">
                <span>{t("hosts.groups")}</span>
                <span>{groups.length}</span>
              </div>
              <button
                type="button"
                className={`explorer-item${selectedGroupId === null ? " active" : ""}`}
                onClick={() => setSelectedGroupId(null)}
              >
                <Server size={14} />
                <span className="explorer-item-label">{t("hosts.allHosts")}</span>
                <span className="explorer-count">{allHosts.length}</span>
              </button>
              {groups.length === 0 ? (
                <div className="muted" style={{ padding: "7px 6px", fontSize: 11 }}>
                  {t("hosts.noGroups")}
                </div>
              ) : (
                groups.map((group) => (
                  <div
                    key={group.id}
                    className={`explorer-item${selectedGroupId === group.id ? " active" : ""}`}
                    role="button"
                    tabIndex={0}
                    onClick={() => setSelectedGroupId(group.id)}
                    onKeyDown={(event) => {
                      if (event.key === "Enter" || event.key === " ") {
                        event.preventDefault();
                        setSelectedGroupId(group.id);
                      }
                    }}
                  >
                    <span
                      style={{
                        width: 7,
                        height: 7,
                        borderRadius: 999,
                        background: "var(--violet)",
                        flex: "0 0 auto",
                      }}
                    />
                    <span className="explorer-item-label">{group.name}</span>
                    <span className="explorer-count">{group.host_count}</span>
                    <span className="explorer-actions">
                      <button
                        type="button"
                        className="icon-btn"
                        style={{ width: 22, height: 22 }}
                        title={t("common.edit")}
                        onClick={(event) => {
                          event.stopPropagation();
                          setGroupDialog(group);
                        }}
                      >
                        <Edit3 size={12} />
                      </button>
                      <button
                        type="button"
                        className="icon-btn"
                        style={{ width: 22, height: 22 }}
                        title={t("common.delete")}
                        onClick={(event) => {
                          event.stopPropagation();
                          setDeleteError(null);
                          setDeleteGroupTarget(group);
                        }}
                      >
                        <Trash2 size={12} />
                      </button>
                    </span>
                  </div>
                ))
              )}
              <div className="muted" style={{ padding: "5px 6px", fontSize: 10 }}>
                {t("hosts.noGroupsHint")}
              </div>
            </div>

            <div className="explorer-section">
              <div className="explorer-section-title">
                <span>{t("hosts.tags")}</span>
                {selectedTags.length > 0 ? (
                  <button
                    type="button"
                    className="icon-btn"
                    style={{ width: 20, height: 20 }}
                    title={t("common.clear")}
                    onClick={() => setSelectedTags([])}
                  >
                    <Trash2 size={11} />
                  </button>
                ) : null}
              </div>
              {allTags.length === 0 ? (
                <div className="muted" style={{ padding: "4px 6px", fontSize: 11 }}>
                  {t("hosts.noTags")}
                </div>
              ) : (
                <div className="tag-list">
                  {allTags.map((tag) => (
                    <button
                      key={tag}
                      type="button"
                      className={`tag-chip${selectedTags.includes(tag) ? " active" : ""}`}
                      onClick={() => toggleTag(tag)}
                    >
                      {tag}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </div>
        </aside>

        <section className="host-list-pane">
          <div className="pane-header">
            <div className="row">
              <h2>{selectedGroup ? selectedGroup.name : t("hosts.listTitle")}</h2>
              <StatusBadge tone="neutral">
                {t("hosts.count", { count: formatNumber(total) })}
              </StatusBadge>
            </div>
            <div className="row" style={{ gap: 3 }}>
              <button
                type="button"
                className="icon-btn"
                title={t("common.refresh")}
                onClick={reload}
                disabled={loading}
              >
                <RefreshCw size={15} className={loading ? "spin-icon" : undefined} />
              </button>
              <button
                type="button"
                className="btn sm primary"
                onClick={() => setEditor({ mode: "create" })}
              >
                <Plus size={14} />
                {t("hosts.newHost")}
              </button>
            </div>
          </div>
          <div className="host-toolbar">
            <div className="search-box" style={{ flex: 1 }}>
              <Search size={14} />
              <input
                className="input"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder={t("hosts.searchPlaceholder")}
              />
            </div>
            <button
              type="button"
              className="icon-btn"
              title={t("hosts.import")}
              onClick={() => setTransferMode("import")}
            >
              <Upload size={15} />
            </button>
            <button
              type="button"
              className="icon-btn"
              title={t("hosts.export")}
              onClick={() => setTransferMode("export")}
            >
              <Download size={15} />
            </button>
          </div>
          {hasFilters ? (
            <div
              className="row wrap"
              style={{
                padding: "7px 12px",
                borderBottom: "1px solid var(--border)",
                fontSize: 10.5,
              }}
            >
              <span className="muted">{t("common.filters")}:</span>
              {selectedGroup ? (
                <StatusBadge tone="violet">{selectedGroup.name}</StatusBadge>
              ) : null}
              {selectedTags.map((tag) => (
                <StatusBadge key={tag} tone="teal">
                  #{tag}
                </StatusBadge>
              ))}
              <button type="button" className="btn sm ghost" onClick={clearFilters}>
                {t("common.clear")}
              </button>
            </div>
          ) : null}
          <div className="pane-scroll">
            {loadError ? (
              <div style={{ padding: 12 }}>
                <InlineError
                  title={t("common.error")}
                  message={errorMessage(loadError)}
                  onRetry={reload}
                />
              </div>
            ) : null}
            {loading && hosts.length === 0 ? (
              <div style={{ padding: 28, textAlign: "center" }}>
                <span className="spinner" />
              </div>
            ) : hosts.length === 0 && !loadError ? (
              <EmptyState
                icon={<Server size={22} />}
                title={
                  hasFilters ? t("common.noData") : t("hosts.emptyTitle")
                }
                description={
                  hasFilters
                    ? t("hosts.emptyFilterBody")
                    : t("hosts.emptyBody")
                }
                action={
                  hasFilters ? (
                    <button type="button" className="btn secondary" onClick={clearFilters}>
                      {t("common.clear")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn primary"
                      onClick={() => setEditor({ mode: "create" })}
                    >
                      <Plus size={14} />
                      {t("hosts.newHost")}
                    </button>
                  )
                }
              />
            ) : (
              <div className="host-list">
                {hosts.map((host) => (
                  <div
                    key={host.id}
                    className={`host-row${selectedHostId === host.id ? " selected" : ""}`}
                    role="button"
                    tabIndex={0}
                    onClick={() => setSelectedHostId(host.id)}
                    onDoubleClick={() => void handleOpenTerminal(host)}
                    onKeyDown={(event) => {
                      if (event.key === "Enter") {
                        void handleOpenTerminal(host);
                      } else if (event.key === " ") {
                        event.preventDefault();
                        setSelectedHostId(host.id);
                      }
                    }}
                  >
                    <span className="host-avatar">
                      <Server size={16} />
                    </span>
                    <div className="host-row-main">
                      <div className="host-row-name">
                        <span className="truncate">{host.name}</span>
                        {host.group ? (
                          <span className="mini-tag">{host.group.name}</span>
                        ) : null}
                      </div>
                      <div className="host-row-address">
                        {host.username}@{host.hostname}:{host.port}
                      </div>
                      {host.tags.length > 0 ? (
                        <div className="host-row-tags">
                          {host.tags.slice(0, 4).map((tag) => (
                            <span key={tag} className="mini-tag">
                              {tag}
                            </span>
                          ))}
                          {host.tags.length > 4 ? (
                            <span className="mini-tag">+{host.tags.length - 4}</span>
                          ) : null}
                        </div>
                      ) : null}
                    </div>
                    <div className="host-row-actions">
                      <button
                        type="button"
                        className="icon-btn"
                        title={t("hosts.openTerminal")}
                        disabled={openingHostId === host.id}
                        onClick={(event) => {
                          event.stopPropagation();
                          void handleOpenTerminal(host);
                        }}
                      >
                        {openingHostId === host.id ? (
                          <span className="spinner small" />
                        ) : (
                          <SquareTerminal size={14} />
                        )}
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
          {total > PAGE_SIZE ? (
            <div className="pagination">
              <span>
                {t("common.total")}: {total}
              </span>
              <button
                type="button"
                className="btn sm secondary"
                disabled={pageOffset === 0 || loading}
                onClick={() =>
                  setPageOffset(Math.max(0, pageOffset - PAGE_SIZE))
                }
              >
                {t("common.previous")}
              </button>
              <button
                type="button"
                className="btn sm secondary"
                disabled={pageOffset + hosts.length >= total || loading}
                onClick={() => setPageOffset(pageOffset + PAGE_SIZE)}
              >
                {t("common.next")}
              </button>
            </div>
          ) : null}
        </section>

        {selectedHost ? (
          <HostDetail
            host={selectedHost}
            credentials={credentials}
            allHosts={allHosts}
            testing={testingHostId === selectedHost.id}
            testOperation={latestTestOperation}
            onEdit={() => setEditor({ mode: "edit", host: selectedHost })}
            onDelete={() => {
              setDeleteError(null);
              setDeleteHostTarget(selectedHost);
            }}
            onTest={() => void handleRunTest(selectedHost)}
            onOpenTerminal={() => void handleOpenTerminal(selectedHost)}
            onTransfer={() => navigate("files", `host:${selectedHost.id}`)}
            onCancelOperation={(id) => void cancelOperation(id)}
          />
        ) : (
          <aside className="host-inspector">
            <div className="host-empty-pane">
              <EmptyState
                icon={<Server size={22} />}
                title={t("hosts.selectTitle")}
                description={t("hosts.selectBody")}
              />
            </div>
          </aside>
        )}
      </div>

      {editor ? (
        <HostEditor
          key={editor.mode === "create" ? "create" : `edit-${editor.host.id}`}
          host={editorHost}
          groups={groups}
          credentials={credentials}
          allHosts={allHosts}
          defaultGroupId={selectedGroupId}
          onClose={() => setEditor(null)}
          onSaved={handleHostSaved}
        />
      ) : null}

      {groupDialog ? (
        <GroupDialog
          key={groupDialog === "create" ? "group-create" : groupDialog.id}
          group={groupDialog === "create" ? null : groupDialog}
          onClose={() => setGroupDialog(null)}
          onSaved={() => {
            setGroupDialog(null);
            reload();
          }}
        />
      ) : null}

      {transferMode ? (
        <HostTransferDialog
          mode={transferMode}
          selectedGroupId={selectedGroupId}
          groupName={selectedGroup?.name ?? null}
          onClose={() => setTransferMode(null)}
          onImported={reload}
        />
      ) : null}

      {deleteHostTarget ? (
        <ConfirmDialog
          title={t("hosts.deleteTitle")}
          message={t("hosts.deleteBody", { name: deleteHostTarget.name })}
          confirmLabel={t("hosts.deleteConfirm")}
          cancelLabel={t("common.cancel")}
          busy={deleteBusy}
          error={deleteError}
          onConfirm={() => void handleDeleteHost()}
          onClose={() => {
            if (!deleteBusy) setDeleteHostTarget(null);
          }}
        />
      ) : null}

      {deleteGroupTarget ? (
        <ConfirmDialog
          title={t("hosts.groupDeleteTitle")}
          message={t("hosts.groupDeleteBody", { name: deleteGroupTarget.name })}
          confirmLabel={t("hosts.groupDeleteConfirm")}
          cancelLabel={t("common.cancel")}
          busy={deleteBusy}
          error={deleteError}
          onConfirm={() => void handleDeleteGroup()}
          onClose={() => {
            if (!deleteBusy) setDeleteGroupTarget(null);
          }}
        />
      ) : null}
    </div>
  );
}
