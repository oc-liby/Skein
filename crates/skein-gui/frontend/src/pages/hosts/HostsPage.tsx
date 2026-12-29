import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type MouseEvent as ReactMouseEvent,
} from "react";
import {
  ChevronDown,
  ChevronUp,
  Copy,
  Download,
  Edit3,
  Ellipsis,
  FolderOpen,
  FolderPlus,
  FolderUp,
  Play,
  Plus,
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
import { PageHeader } from "../../components/PageHeader";
import {
  ConfirmDialog,
  EmptyState,
  InlineError,
  StatusBadge,
} from "../../components/ui";
import { useDebouncedValue } from "../../hooks/useDebouncedValue";
import {
  clampPanelSize,
  useResizablePanel,
} from "../../hooks/useResizablePanel";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { copyTextToClipboard } from "../../utils/clipboard";
import { formatNumber } from "../../utils/format";
import {
  hostConnectionStatus,
  type HostStatusTone,
} from "../../utils/hostStatus";
import { newIdempotencyKey } from "../../utils/ids";
import { verifyNetworkServerConnection } from "../../utils/networkServerConnection";
import { loadConnectedServerRecords } from "../../utils/networkServers";
import { FilesPage } from "../FilesPage";
import { DeployServerDialog } from "../network/DeployServerDialog";
import { SessionsPage } from "../sessions/SessionsPage";
import { DeployAgentDialog } from "./DeployAgentDialog";
import { GroupDialog } from "./GroupDialog";
import { HostEditor } from "./HostEditor";
import { HostTransferDialog } from "./HostTransferDialog";
import { HostWizard } from "./HostWizard";

const PAGE_SIZE = 200;
const HOST_MENU_WIDTH = 200;
const HOST_MENU_HEIGHT = 340;
const SIDEBAR_DEFAULT_WIDTH = 296;
const SIDEBAR_MIN_WIDTH = 200;
const SIDEBAR_MAX_WIDTH = 420;
const MAIN_MIN_WIDTH = 360;
const RESIZE_HANDLE_SIZE = 6;
const FILES_PANEL_MIN_HEIGHT = 160;
const FILES_PANEL_DEFAULT_MIN = 280;
const FILES_PANEL_DEFAULT_MAX = 560;
const FILES_PANEL_MAX_VIEWPORT_RATIO = 0.7;
const FILES_PANEL_DEFAULT_VIEWPORT_RATIO = 0.44;
const TERMINAL_MIN_HEIGHT = 160;
const HOSTS_SIDEBAR_WIDTH_KEY = "skein.hosts.sidebarWidth";
const HOSTS_FILES_HEIGHT_KEY = "skein.hosts.filesPanelHeight";

function clampHostMenuPosition(left: number, top: number) {
  return {
    left: Math.max(
      8,
      Math.min(left, window.innerWidth - HOST_MENU_WIDTH - 8),
    ),
    top: Math.max(
      8,
      Math.min(top, window.innerHeight - HOST_MENU_HEIGHT - 8),
    ),
  };
}

function statusDotClass(tone: HostStatusTone): string {
  if (tone === "success") return "online";
  if (tone === "warning") return "pending";
  if (tone === "danger") return "offline";
  return "";
}

export function HostsPage() {
  const { t, tDynamic } = useI18n();
  const {
    hosts: allHosts,
    groups,
    credentials,
    operations,
    sessions,
    activeSessionId,
    dataRevision,
    intent,
    clearIntent,
    bridgeStatus,
    refreshing,
    refreshAll,
    refreshHosts,
    refreshGroups,
    refreshCredentials,
    upsertHost,
    upsertOperation,
    waitForOperation,
    openHostSession,
    openLocalSession,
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
  const [menuPosition, setMenuPosition] = useState<{
    top: number;
    left: number;
  } | null>(null);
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
  const [openingLocal, setOpeningLocal] = useState(false);
  const [selectedHostId, setSelectedHostId] = useState<string | null>(null);
  const [filesOpen, setFilesOpen] = useState(false);
  const [filesHostId, setFilesHostId] = useState<string | null>(null);
  const [deployHost, setDeployHost] = useState<Host | null | undefined>(
    undefined,
  );
  const [deployServerHost, setDeployServerHost] = useState<
    Host | null | undefined
  >(undefined);
  const [agentDeployAvailability, setAgentDeployAvailability] = useState<
    "checking" | "available" | "unavailable"
  >("checking");
  const workspaceBodyRef = useRef<HTMLDivElement>(null);
  const workspaceMainRef = useRef<HTMLElement>(null);
  const [viewportSize, setViewportSize] = useState(() => ({
    width: typeof window === "undefined" ? 1280 : window.innerWidth,
    height: typeof window === "undefined" ? 800 : window.innerHeight,
  }));
  const [workspaceSize, setWorkspaceSize] = useState({
    width: 0,
    height: 0,
  });

  const measureWorkspace = useCallback(() => {
    const bodyRect = workspaceBodyRef.current?.getBoundingClientRect();
    const mainRect = workspaceMainRef.current?.getBoundingClientRect();
    setWorkspaceSize({
      width: bodyRect && bodyRect.width > 0 ? bodyRect.width : 0,
      height: mainRect && mainRect.height > 0 ? mainRect.height : 0,
    });
  }, []);

  useEffect(() => {
    measureWorkspace();
    const onResize = () => {
      setViewportSize({
        width: window.innerWidth,
        height: window.innerHeight,
      });
      measureWorkspace();
    };
    window.addEventListener("resize", onResize);
    const observer =
      typeof ResizeObserver !== "undefined"
        ? new ResizeObserver(measureWorkspace)
        : null;
    if (observer) {
      if (workspaceBodyRef.current) observer.observe(workspaceBodyRef.current);
      if (workspaceMainRef.current) observer.observe(workspaceMainRef.current);
    }
    return () => {
      window.removeEventListener("resize", onResize);
      observer?.disconnect();
    };
  }, [measureWorkspace]);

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
    if (!intent) return;
    if (intent === "new-host") {
      clearIntent();
      setWizardOpen(true);
    } else if (intent === "import-hosts") {
      clearIntent();
      setManageOpen(true);
      setTransferMode("import");
    } else if (intent === "deploy-agent") {
      clearIntent();
      setDeployHost(null);
    } else if (intent === "manage-hosts") {
      clearIntent();
      setManageOpen(true);
    } else if (intent === "files") {
      clearIntent();
      setFilesOpen(true);
    } else if (intent.startsWith("host:")) {
      const id = intent.slice("host:".length);
      clearIntent();
      setFilesHostId(id);
      setFilesOpen(true);
    } else if (intent === "sessions") {
      clearIntent();
    }
  }, [clearIntent, intent]);

  useEffect(() => {
    setPageOffset(0);
  }, [debouncedSearch, selectedGroupId, selectedTags]);

  const closeHostMenu = useCallback(() => {
    setMenuHostId(null);
    setMenuPosition(null);
  }, []);

  useEffect(() => {
    if (!menuHostId) return;
    const onPointerDown = (event: MouseEvent) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (!target.closest(`[data-host-menu="${menuHostId}"]`)) {
        closeHostMenu();
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") closeHostMenu();
    };
    const onResize = () => closeHostMenu();
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("resize", onResize);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("resize", onResize);
    };
  }, [closeHostMenu, menuHostId]);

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

  const activeSession = useMemo(
    () =>
      sessions.find((session) => session.id === activeSessionId) ??
      sessions[0] ??
      null,
    [activeSessionId, sessions],
  );
  const activeSessionHostId = activeSession?.host_id ?? null;
  const highlightedHostId = selectedHostId ?? activeSessionHostId;
  const filesTargetHostId =
    filesHostId ?? selectedHostId ?? activeSession?.host_id ?? null;

  const sidebarAvailableWidth =
    workspaceSize.width > 0 ? workspaceSize.width : viewportSize.width;
  const sidebarMaxWidth = Math.max(
    RESIZE_HANDLE_SIZE,
    Math.min(
      SIDEBAR_MAX_WIDTH,
      Math.floor(
        sidebarAvailableWidth - MAIN_MIN_WIDTH - RESIZE_HANDLE_SIZE,
      ),
    ),
  );
  const sidebarMinWidth = Math.min(SIDEBAR_MIN_WIDTH, sidebarMaxWidth);
  const sidebarResize = useResizablePanel<HTMLDivElement>({
    storageKey: HOSTS_SIDEBAR_WIDTH_KEY,
    defaultValue: SIDEBAR_DEFAULT_WIDTH,
    min: sidebarMinWidth,
    max: sidebarMaxWidth,
    orientation: "vertical",
    direction: 1,
  });

  const mainAvailableHeight =
    workspaceSize.height > 0 ? workspaceSize.height : viewportSize.height;
  const filesPanelMaxHeight = Math.max(
    0,
    Math.min(
      Math.round(viewportSize.height * FILES_PANEL_MAX_VIEWPORT_RATIO),
      Math.floor(
        mainAvailableHeight - TERMINAL_MIN_HEIGHT - RESIZE_HANDLE_SIZE,
      ),
    ),
  );
  const filesPanelMinHeight = Math.min(
    FILES_PANEL_MIN_HEIGHT,
    filesPanelMaxHeight,
  );
  const filesPanelDefaultHeight = clampPanelSize(
    Math.max(
      FILES_PANEL_DEFAULT_MIN,
      Math.min(
        FILES_PANEL_DEFAULT_MAX,
        Math.round(viewportSize.height * FILES_PANEL_DEFAULT_VIEWPORT_RATIO),
      ),
    ),
    filesPanelMinHeight,
    filesPanelMaxHeight,
  );
  const filesPanelResize = useResizablePanel<HTMLDivElement>({
    storageKey: HOSTS_FILES_HEIGHT_KEY,
    defaultValue: filesPanelDefaultHeight,
    min: filesPanelMinHeight,
    max: filesPanelMaxHeight,
    orientation: "horizontal",
    direction: -1,
  });

  useEffect(() => {
    setSelectedHostId(activeSessionHostId);
  }, [activeSessionHostId, activeSessionId]);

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

  const handleRefresh = () => {
    void refreshAll().catch(() => {});
  };

  const handleOpenLocalShell = async () => {
    setOpeningLocal(true);
    try {
      await openLocalSession();
    } finally {
      setOpeningLocal(false);
    }
  };

  const handleHostSaved = (saved: Host) => {
    upsertHost(saved);
    setEditingHost(null);
    reload();
  };

  const handleOpenTerminal = async (host: Host) => {
    closeHostMenu();
    setSelectedHostId(host.id);
    setOpeningHostId(host.id);
    try {
      await openHostSession(host);
    } finally {
      setOpeningHostId(null);
    }
  };

  const handleOpenHostMenu = (
    event: ReactMouseEvent<HTMLButtonElement>,
    hostId: string,
  ) => {
    event.stopPropagation();
    if (menuHostId === hostId) {
      closeHostMenu();
      return;
    }
    const rect = event.currentTarget.getBoundingClientRect();
    const left = Math.max(
      8,
      Math.min(rect.left, window.innerWidth - HOST_MENU_WIDTH - 8),
    );
    const top =
      window.innerHeight - rect.bottom >= HOST_MENU_HEIGHT + 8
        ? rect.bottom + 4
        : Math.max(8, rect.top - HOST_MENU_HEIGHT - 4);
    setMenuPosition(clampHostMenuPosition(left, top));
    setMenuHostId(hostId);
  };

  const handleHostContextMenu = (
    event: ReactMouseEvent<HTMLDivElement>,
    hostId: string,
  ) => {
    event.preventDefault();
    event.stopPropagation();
    const target = event.target;
    if (target instanceof Element && target.closest(".ssh-host-menu")) {
      return;
    }
    setMenuPosition(
      clampHostMenuPosition(event.clientX, event.clientY),
    );
    setMenuHostId(hostId);
  };

  const handleOpenFilesForHost = (host: Host) => {
    closeHostMenu();
    setSelectedHostId(host.id);
    setFilesHostId(host.id);
    setFilesOpen(true);
  };

  const handleCopyAddress = async (host: Host) => {
    closeHostMenu();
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
    closeHostMenu();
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
    <div className="ssh-workspace">
      <PageHeader
        className="ssh-topbar"
        title={t("nav.hosts")}
        subtitle={t("nav.hosts.subtitle")}
        refreshing={refreshing || loading}
        refreshDisabled={refreshing || loading || !bridgeStatus.daemon_connected}
        onRefresh={handleRefresh}
        beforeRefresh={
          <>
          <button
            type="button"
            className="btn secondary"
            onClick={() => void handleOpenLocalShell()}
            disabled={openingLocal || !bridgeStatus.daemon_connected}
            title={t("hosts.localShellHint")}
          >
            {openingLocal ? (
              <span className="spinner small" />
            ) : (
              <SquareTerminal size={14} />
            )}
            {t("hosts.localShell")}
          </button>
          <button
            type="button"
            className={`btn secondary${manageOpen ? " active" : ""}`}
            onClick={() => setManageOpen((value) => !value)}
            aria-expanded={manageOpen}
          >
            <Settings2 size={14} />
            {t("hosts.manageButton")}
          </button>
          </>
        }
        afterRefresh={
          <button
            type="button"
            className="btn primary"
            onClick={() => setWizardOpen(true)}
          >
            <Plus size={14} />
            {t("hosts.newHost")}
          </button>
        }
      />

      <div
        ref={workspaceBodyRef}
        className="ssh-workspace-body"
        style={
          {
            "--ssh-sidebar-width": `${sidebarResize.size}px`,
          } as CSSProperties
        }
      >
        <aside
          className="ssh-host-sidebar"
          aria-label={t("hosts.hostsLabel")}
        >
          <div className="ssh-host-sidebar-head">
            <span className="ssh-host-sidebar-title">
              <Server size={14} />
              <strong>{t("hosts.hostsLabel")}</strong>
            </span>
            <span className="ssh-host-count" title={t("hosts.count", { count: total })}>
              {formatNumber(total)}
            </span>
          </div>

          <div className="hosts-toolbar ssh-host-toolbar">
            <div className="search-box hosts-search ssh-host-search">
              <Search size={14} />
              <input
                className="input"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder={t("hosts.searchPlaceholder")}
                aria-label={t("hosts.searchPlaceholder")}
              />
            </div>
            <button
              type="button"
              className={`btn sm secondary${hasFilters ? " active" : ""}`}
              onClick={() => setManageOpen(true)}
              title={t("hosts.filters")}
            >
              <Settings2 size={13} />
              {t("hosts.filters")}
            </button>
          </div>

          {manageOpen ? (
            <section className="card hosts-manage-panel ssh-host-manage-panel">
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
                      <span className="explorer-item-label" title={t("hosts.allHosts")}>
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
                          <span className="explorer-item-label" title={group.name}>
                            {group.name}
                          </span>
                          <span className="explorer-count">
                            {group.host_count}
                          </span>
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
            <div className="hosts-active-filters ssh-host-active-filters">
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
            <InlineError
              title={t("common.error")}
              message={errorMessage(loadError)}
              onRetry={reload}
            />
          ) : null}

          {loading && hosts.length === 0 ? (
            <div className="hosts-loading">
              <span className="spinner" />
            </div>
          ) : hosts.length === 0 && !loadError ? (
            <div className="ssh-host-empty">
              <EmptyState
                compact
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
                    <button
                      type="button"
                      className="btn secondary sm"
                      onClick={clearFilters}
                    >
                      {t("common.clear")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn primary sm"
                      onClick={() => setWizardOpen(true)}
                    >
                      <Plus size={14} />
                      {t("hosts.newHost")}
                    </button>
                  )
                }
              />
            </div>
          ) : (
            <>
              <div
                className="ssh-host-list"
                role="list"
                aria-label={t("hosts.count", { count: total })}
              >
                {hosts.map((host) => {
                  const status = hostConnectionStatus(
                    host.id,
                    sessions,
                    operations,
                  );
                  const selected = highlightedHostId === host.id;
                  const opening = openingHostId === host.id;
                  const address = `${host.username}@${host.hostname}:${host.port}`;
                  const statusLabel = tDynamic(status.key, status.key);
                  return (
                    <div
                      key={host.id}
                      className={`ssh-host-row${selected ? " selected" : ""}`}
                      role="listitem"
                      onContextMenu={(event) =>
                        handleHostContextMenu(event, host.id)
                      }
                    >
                      <button
                        type="button"
                        className="ssh-host-row-main"
                        onClick={() => {
                          closeHostMenu();
                          setSelectedHostId(host.id);
                        }}
                        onDoubleClick={() => void handleOpenTerminal(host)}
                        aria-current={selected ? "true" : undefined}
                        title={`${host.name} · ${address}`}
                      >
                        <span
                          className={`bridge-dot ${statusDotClass(status.tone)}`}
                          aria-hidden="true"
                        />
                        <span className="ssh-host-row-copy">
                          <span className="ssh-host-row-name">
                            <strong title={host.name}>{host.name}</strong>
                            {host.group ? (
                              <span className="mini-tag">
                                {host.group.name}
                              </span>
                            ) : null}
                          </span>
                          <span
                            className="ssh-host-row-address mono"
                            title={address}
                          >
                            {address}
                          </span>
                          <span className="ssh-host-row-meta">
                            <span className="ssh-host-row-status">
                              {statusLabel}
                            </span>
                            {host.tags.slice(0, 2).map((tag) => (
                              <span key={tag} className="mini-tag">
                                #{tag}
                              </span>
                            ))}
                            {host.tags.length > 2 ? (
                              <span className="mini-tag">
                                +{host.tags.length - 2}
                              </span>
                            ) : null}
                          </span>
                        </span>
                      </button>
                      <div className="ssh-host-row-actions">
                        <button
                          type="button"
                          className="icon-btn ssh-host-connect-btn"
                          title={t("hosts.newSession")}
                          aria-label={t("hosts.newSession")}
                          disabled={opening}
                          onClick={(event) => {
                            event.stopPropagation();
                            void handleOpenTerminal(host);
                          }}
                        >
                          {opening ? (
                            <span className="spinner small" />
                          ) : (
                            <SquareTerminal size={14} />
                          )}
                        </button>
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
                            onClick={(event) =>
                              handleOpenHostMenu(event, host.id)
                            }
                          >
                            <Ellipsis size={16} />
                          </button>
                          {menuHostId === host.id ? (
                            <div
                              className="host-menu ssh-host-menu"
                              role="menu"
                              style={
                                menuPosition
                                  ? {
                                      top: menuPosition.top,
                                      left: menuPosition.left,
                                    }
                                  : undefined
                              }
                            >
                              <button
                                type="button"
                                role="menuitem"
                                disabled={opening}
                                onClick={() => void handleOpenTerminal(host)}
                              >
                                {opening ? (
                                  <span className="spinner small" />
                                ) : (
                                  <SquareTerminal size={14} />
                                )}
                                {t("hosts.newSession")}
                              </button>
                              <button
                                type="button"
                                role="menuitem"
                                onClick={() => {
                                  closeHostMenu();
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
                                  closeHostMenu();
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
                                  closeHostMenu();
                                  setDeployServerHost(host);
                                }}
                              >
                                <Rocket size={14} />
                                {t("hosts.deployServer")}
                              </button>
                              <button
                                type="button"
                                role="menuitem"
                                onClick={() => handleOpenFilesForHost(host)}
                              >
                                <FolderUp size={14} />
                                {t("hosts.transfer")}
                              </button>
                              <button
                                type="button"
                                role="menuitem"
                                className="danger"
                                onClick={() => {
                                  closeHostMenu();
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
                    </div>
                  );
                })}
              </div>
              {total > PAGE_SIZE ? (
                <div className="hosts-pagination ssh-host-pagination">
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

          <button
            type="button"
            className="btn secondary ssh-host-new-btn"
            onClick={() => setWizardOpen(true)}
          >
            <Plus size={14} />
            {t("hosts.newHost")}
          </button>
        </aside>

        <div
          {...sidebarResize.handleProps}
          className={`ssh-resize-handle ssh-resize-handle-col${
            sidebarResize.dragging ? " is-dragging" : ""
          }`}
          aria-label={t("hosts.resizeSidebar")}
          title={t("hosts.resizeSidebarHint")}
        />

        <section
          ref={workspaceMainRef}
          className="ssh-main"
          aria-label={t("nav.hosts")}
          style={
            {
              "--ssh-files-panel-height": `${filesPanelResize.size}px`,
            } as CSSProperties
          }
        >
          <div className="ssh-terminal-region">
            <SessionsPage active embedded />
          </div>
          <section
            className={`ssh-files-panel${filesOpen ? " expanded" : ""}`}
            aria-label={t("hosts.fileBrowser")}
          >
            {filesOpen ? (
              <div
                {...filesPanelResize.handleProps}
                className={`ssh-resize-handle ssh-resize-handle-row${
                  filesPanelResize.dragging ? " is-dragging" : ""
                }`}
                aria-label={t("hosts.resizeFilesPanel")}
                title={t("hosts.resizeFilesPanelHint")}
              />
            ) : null}
            <div className="ssh-files-panel-head">
              <button
                type="button"
                className="ssh-files-toggle"
                aria-expanded={filesOpen}
                aria-label={
                  filesOpen
                    ? t("hosts.fileBrowserCollapse")
                    : t("hosts.fileBrowserExpand")
                }
                onClick={() => setFilesOpen((value) => !value)}
              >
                <span className="ssh-files-toggle-label">
                  <FolderOpen size={14} />
                  <span>{t("hosts.fileBrowser")}</span>
                </span>
                <span className="ssh-files-toggle-end">
                  <span className="ssh-files-panel-tag">SFTP</span>
                  {filesOpen ? (
                    <ChevronDown size={15} />
                  ) : (
                    <ChevronUp size={15} />
                  )}
                </span>
              </button>
            </div>
            {filesOpen ? (
              <div className="ssh-files-panel-body">
                <FilesPage
                  embedded
                  initialHostId={filesTargetHostId}
                />
              </div>
            ) : null}
          </section>
        </section>
      </div>

      {sidebarResize.dragging || filesPanelResize.dragging ? (
        <div
          className={`ssh-resize-overlay ${
            sidebarResize.dragging ? "col-resize" : "row-resize"
          }`}
          aria-hidden="true"
        />
      ) : null}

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
