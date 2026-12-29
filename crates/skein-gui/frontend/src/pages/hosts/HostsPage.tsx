import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Copy,
  Download,
  Edit3,
  Ellipsis,
  FolderPlus,
  FolderUp,
  Play,
  Plus,
  RefreshCw,
  Rocket,
  Search,
  Server,
  Settings2,
  SquareTerminal,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { errorMessage, normalizeSkeinError } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type { Group, Host, SkeinError } from "../../api/types";
import {
  ConfirmDialog,
  EmptyState,
  InlineError,
  StatusBadge,
} from "../../components/ui";
import { useDebouncedValue } from "../../hooks/useDebouncedValue";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { copyTextToClipboard } from "../../utils/clipboard";
import { formatNumber } from "../../utils/format";
import { hostConnectionStatus } from "../../utils/hostStatus";
import { newIdempotencyKey } from "../../utils/ids";
import { verifyNetworkServerConnection } from "../../utils/networkServerConnection";
import { loadConnectedServerRecords } from "../../utils/networkServers";
import { GroupDialog } from "./GroupDialog";
import { HostEditor } from "./HostEditor";
import { HostTransferDialog } from "./HostTransferDialog";
import { HostWizard } from "./HostWizard";
import { DeployAgentDialog } from "./DeployAgentDialog";
import { DeployServerDialog } from "../network/DeployServerDialog";

const PAGE_SIZE = 200;

export function HostsPage() {
  const { t, tDynamic } = useI18n();
  const {
    hosts: allHosts,
    groups,
    credentials,
    operations,
    sessions,
    dataRevision,
    intent,
    clearIntent,
    bridgeStatus,
    refreshHosts,
    refreshGroups,
    refreshCredentials,
    upsertHost,
    upsertOperation,
    waitForOperation,
    openHostSession,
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
  const [loadError, setLoadError] = useState<SkeinError | null>(null);
  const [localRevision, setLocalRevision] = useState(0);
  const [manageOpen, setManageOpen] = useState(false);
  const [menuHostId, setMenuHostId] = useState<string | null>(null);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [editingHost, setEditingHost] = useState<Host | null>(null);
  const [groupDialog, setGroupDialog] = useState<Group | "create" | null>(null);
  const [deleteGroupTarget, setDeleteGroupTarget] = useState<Group | null>(null);
  const [deleteHostTarget, setDeleteHostTarget] = useState<Host | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [transferMode, setTransferMode] = useState<"import" | "export" | null>(
    null,
  );
  const [testingHostId, setTestingHostId] = useState<string | null>(null);
  const [openingHostId, setOpeningHostId] = useState<string | null>(null);
  const [deployHost, setDeployHost] = useState<Host | null | undefined>(
    undefined,
  );
  const [deployServerHost, setDeployServerHost] = useState<
    Host | null | undefined
  >(undefined);
  const [agentDeployAvailability, setAgentDeployAvailability] = useState<
    "checking" | "available" | "unavailable"
  >("checking");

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
    if (!bridgeStatus.daemon_connected) {
      setAgentDeployAvailability("unavailable");
      return;
    }
    const connectedIds = new Set(
      loadConnectedServerRecords().map((record) => record.id),
    );
    if (connectedIds.size === 0) {
      setAgentDeployAvailability("unavailable");
      return;
    }
    let cancelled = false;
    setAgentDeployAvailability("checking");
    const messages = {
      missingAdmin: t("deploy.serverMissingAdmin"),
      testFailed: t("deploy.connectionTestFailed"),
    };
    void daemonApi
      .networkServerList()
      .then(async (listing) => {
        const candidates = listing.items.filter((server) =>
          connectedIds.has(server.id),
        );
        if (candidates.length === 0) return false;
        const checks = await Promise.allSettled(
          candidates.map((server) =>
            verifyNetworkServerConnection(server, messages),
          ),
        );
        return checks.some((check) => check.status === "fulfilled");
      })
      .then((connected) => {
        if (!cancelled) {
          setAgentDeployAvailability(
            connected ? "available" : "unavailable",
          );
        }
      })
      .catch(() => {
        if (!cancelled) setAgentDeployAvailability("unavailable");
      });
    return () => {
      cancelled = true;
    };
  }, [bridgeStatus.daemon_connected, t]);

  useEffect(() => {
    if (intent === "new-host") {
      clearIntent();
      setWizardOpen(true);
    } else if (intent === "import-hosts") {
      clearIntent();
      setTransferMode("import");
    } else if (intent === "deploy-agent") {
      clearIntent();
      setDeployHost(null);
    }
  }, [clearIntent, intent]);

  useEffect(() => {
    setPageOffset(0);
  }, [debouncedSearch, selectedGroupId, selectedTags]);

  useEffect(() => {
    if (!menuHostId) return;
    const onPointerDown = (event: MouseEvent) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (!target.closest(`[data-host-menu="${menuHostId}"]`)) {
        setMenuHostId(null);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMenuHostId(null);
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [menuHostId]);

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
        })
        .catch((error) => {
          if (!cancelled) setLoadError(normalizeSkeinError(error));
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
    setEditingHost(null);
    reload();
  };

  const handleOpenTerminal = async (host: Host) => {
    setMenuHostId(null);
    setOpeningHostId(host.id);
    try {
      await openHostSession(host);
    } finally {
      setOpeningHostId(null);
    }
  };

  const handleCopyAddress = async (host: Host) => {
    setMenuHostId(null);
    const ok = await copyTextToClipboard(
      `${host.username}@${host.hostname}:${host.port}`,
    );
    showToast(
      ok
        ? { tone: "success", title: t("hosts.copyAddressDone") }
        : { tone: "warning", title: t("common.copyFailed") },
    );
  };

  const handleRunTest = async (host: Host) => {
    setMenuHostId(null);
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

  const handleDeleteHost = async () => {
    if (!deleteHostTarget) return;
    setDeleteBusy(true);
    setDeleteError(null);
    try {
      await daemonApi.hostDelete(deleteHostTarget.id, deleteHostTarget.revision, {
        idempotency_key: newIdempotencyKey("gui-host-delete"),
      });
      setDeleteHostTarget(null);
      reload();
      showToast({ tone: "success", title: t("common.success") });
    } catch (error) {
      const normalized = normalizeSkeinError(error);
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

  const canDeployAgent = agentDeployAvailability === "available";
  const deployAgentUnavailableHint =
    agentDeployAvailability === "checking"
      ? t("hosts.deployAgentChecking")
      : t("hosts.deployAgentNeedsServer");

  return (
    <div className="page hosts-page">
      <div className="page-head">
        <div>
          <h2 className="sr-only">{t("hosts.listTitle")}</h2>
          <p>{t("hosts.listDesc")}</p>
        </div>
        <div className="toolbar">
          <button
            type="button"
            className={`btn secondary${manageOpen ? " active" : ""}`}
            onClick={() => setManageOpen((value) => !value)}
            aria-expanded={manageOpen}
          >
            <Settings2 size={14} />
            {t("hosts.manageButton")}
          </button>
          <button
            type="button"
            className="btn secondary"
            disabled={!canDeployAgent}
            title={!canDeployAgent ? deployAgentUnavailableHint : undefined}
            onClick={() => {
              if (canDeployAgent) setDeployHost(null);
            }}
          >
            <Rocket size={14} />
            {t("hosts.deployAgent")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={() => setWizardOpen(true)}
          >
            <Plus size={14} />
            {t("hosts.newHost")}
          </button>
        </div>
      </div>

      {agentDeployAvailability === "checking" ? (
        <div className="inline-info" role="status" style={{ marginBottom: 12 }}>
          {t("hosts.deployAgentChecking")}
        </div>
      ) : agentDeployAvailability === "unavailable" ? (
        <div
          className="inline-warning"
          role="status"
          style={{ marginBottom: 12 }}
        >
          {t("hosts.deployAgentNeedsServer")}
        </div>
      ) : null}

      <div className="hosts-toolbar">
        <div className="search-box hosts-search">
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
          className={`btn sm secondary${hasFilters ? " active" : ""}`}
          onClick={() => setManageOpen(true)}
        >
          <Settings2 size={13} />
          {t("hosts.filters")}
        </button>
        <button
          type="button"
          className="icon-btn"
          title={t("common.refresh")}
          onClick={reload}
          disabled={loading}
        >
          <RefreshCw size={15} className={loading ? "spin-icon" : undefined} />
        </button>
      </div>

      {manageOpen ? (
        <section className="card hosts-manage-panel">
          <div className="card-header">
            <div>
              <h3>{t("hosts.manageTitle")}</h3>
              <p>{t("hosts.manageDesc")}</p>
            </div>
            <button
              type="button"
              className="icon-btn"
              onClick={() => setManageOpen(false)}
              aria-label={t("common.close")}
            >
              <X size={15} />
            </button>
          </div>
          <div className="card-body hosts-manage-grid">
            <div className="hosts-manage-group">
              <div className="hosts-manage-title">
                <span>{t("hosts.groups")}</span>
                <button
                  type="button"
                  className="btn sm ghost"
                  onClick={() => setGroupDialog("create")}
                >
                  <FolderPlus size={13} />
                  {t("hosts.newGroup")}
                </button>
              </div>
              <div className="hosts-group-list">
                <button
                  type="button"
                  className={`explorer-item${selectedGroupId === null ? " active" : ""}`}
                  onClick={() => setSelectedGroupId(null)}
                >
                  <Server size={14} />
                  <span className="explorer-item-label">
                    {t("hosts.allHosts")}
                  </span>
                  <span className="explorer-count">{allHosts.length}</span>
                </button>
                {groups.length === 0 ? (
                  <div className="muted hosts-manage-empty">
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
                      <span className="hosts-group-dot" />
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
              </div>
            </div>

            <div className="hosts-manage-group">
              <div className="hosts-manage-title">
                <span>{t("hosts.tags")}</span>
                {selectedTags.length > 0 ? (
                  <button
                    type="button"
                    className="btn sm ghost"
                    onClick={() => setSelectedTags([])}
                  >
                    {t("common.clear")}
                  </button>
                ) : null}
              </div>
              {allTags.length === 0 ? (
                <div className="muted hosts-manage-empty">
                  {t("hosts.noTags")}
                </div>
              ) : (
                <div className="tag-list hosts-manage-tags">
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

            <div className="hosts-manage-group">
              <div className="hosts-manage-title">
                <span>
                  {t("hosts.import")} / {t("hosts.export")}
                </span>
              </div>
              <div className="hosts-manage-actions">
                <button
                  type="button"
                  className="btn secondary"
                  onClick={() => setTransferMode("import")}
                >
                  <Upload size={14} />
                  {t("hosts.import")}
                </button>
                <button
                  type="button"
                  className="btn secondary"
                  onClick={() => setTransferMode("export")}
                >
                  <Download size={14} />
                  {t("hosts.export")}
                </button>
              </div>
              <p className="muted hosts-manage-note">
                {t("hostTransfer.noSecrets")}
              </p>
            </div>
          </div>
        </section>
      ) : null}

      {hasFilters ? (
        <div className="hosts-active-filters">
          <span className="muted">{t("hosts.activeFilters")}:</span>
          {selectedGroup ? (
            <StatusBadge tone="violet">{selectedGroup.name}</StatusBadge>
          ) : null}
          {selectedTags.map((tag) => (
            <StatusBadge key={tag} tone="teal">
              #{tag}
            </StatusBadge>
          ))}
          <button
            type="button"
            className="btn sm ghost"
            onClick={clearFilters}
          >
            {t("common.clear")}
          </button>
        </div>
      ) : null}

      {loadError ? (
        <div style={{ marginBottom: 12 }}>
          <InlineError
            title={t("common.error")}
            message={errorMessage(loadError)}
            onRetry={reload}
          />
        </div>
      ) : null}

      {loading && hosts.length === 0 ? (
        <div className="hosts-loading">
          <span className="spinner" />
        </div>
      ) : hosts.length === 0 && !loadError ? (
        <div className="card hosts-empty-wrap">
          <EmptyState
            icon={<Server size={24} />}
            title={hasFilters ? t("common.noData") : t("hosts.emptyTitle")}
            description={
              hasFilters ? t("hosts.emptyFilterBody") : t("hosts.emptyBody")
            }
            action={
              hasFilters ? (
                <button
                  type="button"
                  className="btn secondary"
                  onClick={clearFilters}
                >
                  {t("common.clear")}
                </button>
              ) : (
                <div className="row wrap" style={{ justifyContent: "center" }}>
                  <button
                    type="button"
                    className="btn primary"
                    onClick={() => setWizardOpen(true)}
                  >
                    <Plus size={14} />
                    {t("hosts.newHost")}
                  </button>
                  <button
                    type="button"
                    className="btn secondary"
                    onClick={() => setTransferMode("import")}
                  >
                    <Upload size={14} />
                    {t("hosts.import")}
                  </button>
                </div>
              )
            }
          />
        </div>
      ) : (
        <>
          <div className="host-cards-grid">
            {hosts.map((host) => {
              const status = hostConnectionStatus(
                host.id,
                sessions,
                operations,
              );
              return (
                <article key={host.id} className="host-card">
                  <div className="host-card-head">
                    <span className="host-avatar">
                      <Server size={17} />
                    </span>
                    <div className="host-card-title">
                      <h3 title={host.name}>{host.name}</h3>
                      {host.group || host.tags.length > 0 ? (
                        <div className="host-card-tags">
                          {host.group ? (
                            <span className="mini-tag">{host.group.name}</span>
                          ) : null}
                          {host.tags.slice(0, 3).map((tag) => (
                            <span key={tag} className="mini-tag">
                              #{tag}
                            </span>
                          ))}
                          {host.tags.length > 3 ? (
                            <span className="mini-tag">
                              +{host.tags.length - 3}
                            </span>
                          ) : null}
                        </div>
                      ) : null}
                    </div>
                    <div
                      className="host-card-menu-wrap"
                      data-host-menu={host.id}
                    >
                      <button
                        type="button"
                        className="icon-btn"
                        title={t("hosts.moreActions")}
                        aria-label={t("hosts.moreActions")}
                        aria-haspopup="menu"
                        aria-expanded={menuHostId === host.id}
                        onClick={() =>
                          setMenuHostId((current) =>
                            current === host.id ? null : host.id,
                          )
                        }
                      >
                        <Ellipsis size={16} />
                      </button>
                      {menuHostId === host.id ? (
                        <div className="host-menu" role="menu">
                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setMenuHostId(null);
                              setEditingHost(host);
                            }}
                          >
                            <Edit3 size={14} />
                            {t("common.edit")}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => void handleCopyAddress(host)}
                          >
                            <Copy size={14} />
                            {t("hosts.copyAddress")}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            disabled={testingHostId === host.id}
                            onClick={() => void handleRunTest(host)}
                          >
                            {testingHostId === host.id ? (
                              <span className="spinner small" />
                            ) : (
                              <Play size={14} />
                            )}
                            {testingHostId === host.id
                              ? t("hosts.testing")
                              : t("hosts.testAction")}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            disabled={!canDeployAgent}
                            title={
                              !canDeployAgent
                                ? deployAgentUnavailableHint
                                : undefined
                            }
                            onClick={() => {
                              if (!canDeployAgent) return;
                              setMenuHostId(null);
                              setDeployHost(host);
                            }}
                          >
                            <Rocket size={14} />
                            {t("hosts.deployAgent")}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setMenuHostId(null);
                              setDeployServerHost(host);
                            }}
                          >
                            <Rocket size={14} />
                            {t("hosts.deployServer")}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setMenuHostId(null);
                              navigate("hosts", `host:${host.id}`);
                            }}
                          >
                            <FolderUp size={14} />
                            {t("hosts.transfer")}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            className="danger"
                            onClick={() => {
                              setMenuHostId(null);
                              setDeleteError(null);
                              setDeleteHostTarget(host);
                            }}
                          >
                            <Trash2 size={14} />
                            {t("common.delete")}
                          </button>
                        </div>
                      ) : null}
                    </div>
                  </div>
                  <div className="host-card-address mono">
                    {host.username}@{host.hostname}:{host.port}
                  </div>
                  <div className="host-card-footer">
                    <StatusBadge
                      tone={status.tone}
                      dot
                      pulse={status.pulse}
                    >
                      {tDynamic(status.key, status.key)}
                    </StatusBadge>
                    <button
                      type="button"
                      className="btn secondary host-card-connect"
                      disabled={openingHostId === host.id}
                      onClick={() => void handleOpenTerminal(host)}
                    >
                      {openingHostId === host.id ? (
                        <span className="spinner small" />
                      ) : (
                        <SquareTerminal size={14} />
                      )}
                      {openingHostId === host.id
                        ? t("hosts.connecting")
                        : t("hosts.connect")}
                    </button>
                  </div>
                </article>
              );
            })}
          </div>
          {total > PAGE_SIZE ? (
            <div className="hosts-pagination">
              <span>
                {t("common.total")}: {formatNumber(total)}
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
        </>
      )}

      {wizardOpen ? (
        <HostWizard
          groups={groups}
          credentials={credentials}
          allHosts={allHosts}
          onClose={() => setWizardOpen(false)}
          onSaved={handleHostSaved}
        />
      ) : null}

      {deployHost !== undefined ? (
        <DeployAgentDialog
          key={deployHost?.id ?? "deploy-agent"}
          initialHost={deployHost}
          hosts={allHosts}
          onClose={() => setDeployHost(undefined)}
        />
      ) : null}

      {deployServerHost !== undefined ? (
        <DeployServerDialog
          key={deployServerHost?.id ?? "deploy-server"}
          initialHost={deployServerHost}
          hosts={allHosts}
          onClose={() => setDeployServerHost(undefined)}
          onDeployed={() => {}}
        />
      ) : null}

      {editingHost ? (
        <HostEditor
          key={`edit-${editingHost.id}`}
          host={editingHost}
          groups={groups}
          credentials={credentials}
          allHosts={allHosts}
          defaultGroupId={selectedGroupId}
          onClose={() => setEditingHost(null)}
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
