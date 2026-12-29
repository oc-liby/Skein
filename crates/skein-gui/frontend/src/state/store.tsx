import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  BRIDGE_EVENT_CONNECTION,
  BRIDGE_EVENT_LIVE,
  BRIDGE_EVENT_RESYNC,
  errorMessage,
  getBridgeStatus,
  getDaemonControlStatus,
  listenBridgeEvent,
  normalizeSkeinError,
  requestBridgeReconnect,
  setAutostart as setAutostartCommand,
  startDaemon as startDaemonCommand,
} from "../api/client";
import { daemonApi } from "../api/daemon";
import { updateApi, type UpdateCheckResponse } from "../api/updates";
import type {
  BridgeStatus,
  CredentialMetadata,
  CredentialStatus,
  DaemonLaunchStatus,
  Diagnosis,
  EventEnvelope,
  ForwardTrafficEventPayload,
  ForwardView,
  Group,
  Health,
  Host,
  NetworkStatus,
  Operation,
  ResyncNotice,
  ServiceProxyStatus,
  ServiceSpec,
  Session,
  SessionOutputPayload,
  SettingItem,
  SftpProgress,
  VersionInfo,
} from "../api/types";
import { useI18n } from "../i18n";
import {
  extractOperation,
  extractSession,
  extractSettingItem,
  extractSftpProgress,
  mergeEventFeed,
  payloadObject,
  removeById,
  upsertById,
} from "../utils/events";
import { newIdempotencyKey } from "../utils/ids";
import { runStartupUpdateCheck } from "../utils/updateStartup";
import {
  mergeServiceProxyStatus,
  mergeServiceProxySnapshot,
  parseServiceProxyStatusFromEvent,
} from "../utils/serviceProxyState";
import {
  resolveNavigation,
  resolveStoredLocation,
  type HostsSection,
  type SettingsSection,
  type ViewId,
} from "../utils/navigation";
import {
  defaultLocalSessionParams,
  isLiveLocalSession,
} from "../utils/sessionTarget";
import { sessionOutputHub } from "./sessionOutputHub";

export type { HostsSection, SettingsSection, ViewId } from "../utils/navigation";

export type ToastTone = "info" | "success" | "warning" | "error";

export interface ToastMessage {
  id: string;
  tone: ToastTone;
  title: string;
  message?: string;
}

function initialLocation() {
  return resolveStoredLocation(null);
}

const initialBridgeStatus: BridgeStatus = {
  daemon_connected: false,
  event_stream_connected: false,
  state: "connecting",
  endpoint: "—",
  data_dir: "—",
  reconnect_attempts: 0,
  last_event_seq: 0,
};

interface AppStoreValue {
  bridgeStatus: BridgeStatus;
  bridgeStatusKnown: boolean;
  daemonControl: DaemonLaunchStatus | null;
  daemonControlLoading: boolean;
  daemonStarting: boolean;
  autostartBusy: boolean;
  health: Health | null;
  versionInfo: VersionInfo | null;
  diagnosis: Diagnosis | null;
  hosts: Host[];
  groups: Group[];
  credentials: CredentialMetadata[];
  credentialStatus: CredentialStatus | null;
  sessions: Session[];
  sessionsLoaded: boolean;
  sessionsBootstrapping: boolean;
  activeSessionId: string | null;
  operations: Operation[];
  operationsTotal: number;
  networkStatus: NetworkStatus | null;
  services: ServiceSpec[];
  forwards: ForwardView[];
  forwardSeq: number;
  serviceProxies: Record<string, ServiceProxyStatus>;
  sftpProgress: Record<string, SftpProgress>;
  settings: SettingItem[];
  eventFeed: EventEnvelope[];
  dataRevision: number;
  lastRefreshAt: string | null;
  refreshing: boolean;
  activeView: ViewId;
  hostsSection: HostsSection;
  settingsSection: SettingsSection;
  intent: string | null;
  toasts: ToastMessage[];
  updateStartupResult: UpdateCheckResponse | null;
  updateStartupError: string | null;
  navigate: (view: ViewId, intent?: string) => void;
  setHostsSection: (section: HostsSection) => void;
  setSettingsSection: (section: SettingsSection) => void;
  openHostSession: (
    host: Pick<Host, "id" | "encoding">,
  ) => Promise<boolean>;
  openLocalSession: () => Promise<Session | null>;
  clearIntent: () => void;
  refreshAll: () => Promise<void>;
  refreshHealth: () => Promise<void>;
  refreshVersion: () => Promise<void>;
  refreshDiagnosis: () => Promise<void>;
  refreshHosts: () => Promise<void>;
  refreshGroups: () => Promise<void>;
  refreshCredentials: () => Promise<void>;
  refreshSessions: () => Promise<void>;
  refreshOperations: () => Promise<void>;
  refreshNetwork: () => Promise<void>;
  refreshServices: () => Promise<void>;
  refreshForwards: () => Promise<void>;
  refreshSettings: () => Promise<void>;
  upsertHost: (host: Host) => void;
  upsertSession: (session: Session) => void;
  selectSession: (id: string | null) => void;
  removeSession: (id: string) => void;
  upsertOperation: (operation: Operation) => void;
  upsertSetting: (item: SettingItem) => void;
  waitForOperation: (id: string, timeoutMs?: number) => Promise<Operation | null>;
  cancelOperation: (id: string) => Promise<Operation | null>;
  showToast: (toast: Omit<ToastMessage, "id">) => void;
  dismissToast: (id: string) => void;
  reconnectBridge: () => Promise<void>;
  refreshDaemonControl: () => Promise<void>;
  startDaemon: () => Promise<void>;
  setAutostart: (enabled: boolean) => Promise<void>;
}

const AppStoreContext = createContext<AppStoreValue | null>(null);

async function fetchAllHosts(): Promise<Host[]> {
  const result: Host[] = [];
  let offset = 0;
  for (let pageIndex = 0; pageIndex < 100; pageIndex += 1) {
    const page = await daemonApi.hostList({ limit: 200, offset });
    result.push(...page.items);
    offset += page.items.length;
    if (page.items.length < 200 || result.length >= page.total || page.items.length === 0) {
      break;
    }
  }
  return result;
}

function isHostPayload(payload: unknown): payload is Host {
  const object = payloadObject(payload);
  return (
    typeof object.id === "string" &&
    object.id.startsWith("host_") &&
    typeof object.hostname === "string" &&
    typeof object.name === "string"
  );
}

function isGroupPayload(payload: unknown): payload is Group {
  const object = payloadObject(payload);
  return (
    typeof object.id === "string" &&
    object.id.startsWith("grp_") &&
    typeof object.name === "string"
  );
}

export function AppStoreProvider({ children }: { children: ReactNode }) {
  const { t } = useI18n();
  const [startupLocation] = useState(initialLocation);
  const [bridgeStatus, setBridgeStatus] = useState<BridgeStatus>(initialBridgeStatus);
  const [bridgeStatusKnown, setBridgeStatusKnown] = useState(false);
  const [daemonControl, setDaemonControl] = useState<DaemonLaunchStatus | null>(null);
  const [daemonControlLoading, setDaemonControlLoading] = useState(false);
  const [daemonStarting, setDaemonStarting] = useState(false);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const bridgeStatusRef = useRef<BridgeStatus>(initialBridgeStatus);
  const bridgeTargetRef = useRef<string>("");
  const everConnectedRef = useRef(false);
  const [health, setHealth] = useState<Health | null>(null);
  const [versionInfo, setVersionInfo] = useState<VersionInfo | null>(null);
  const [diagnosis, setDiagnosis] = useState<Diagnosis | null>(null);
  const [hosts, setHosts] = useState<Host[]>([]);
  const [groups, setGroups] = useState<Group[]>([]);
  const [credentials, setCredentials] = useState<CredentialMetadata[]>([]);
  const [credentialStatus, setCredentialStatus] = useState<CredentialStatus | null>(null);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [sessionsLoaded, setSessionsLoaded] = useState(false);
  const [startupSessionResolved, setStartupSessionResolved] = useState(false);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const sessionsRef = useRef<Session[]>([]);
  const sessionsRefreshRef = useRef<Promise<void> | null>(null);
  const startupLocalSessionRef = useRef(false);
  const [operations, setOperations] = useState<Operation[]>([]);
  const [operationsTotal, setOperationsTotal] = useState(0);
  const [networkStatus, setNetworkStatus] = useState<NetworkStatus | null>(null);
  const [services, setServices] = useState<ServiceSpec[]>([]);
  const [forwards, setForwards] = useState<ForwardView[]>([]);
  const [forwardSeq, setForwardSeq] = useState(0);
  const [serviceProxies, setServiceProxies] = useState<
    Record<string, ServiceProxyStatus>
  >({});
  const [sftpProgress, setSftpProgress] = useState<Record<string, SftpProgress>>({});
  const [settings, setSettings] = useState<SettingItem[]>([]);
  const [eventFeed, setEventFeed] = useState<EventEnvelope[]>([]);
  const [dataRevision, setDataRevision] = useState(0);
  const [lastRefreshAt, setLastRefreshAt] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const refreshDepthRef = useRef(0);
  const [activeView, setActiveView] = useState<ViewId>(startupLocation.view);
  const [hostsSection, setHostsSectionState] = useState<HostsSection>(
    startupLocation.hostsSection,
  );
  const [settingsSection, setSettingsSectionState] = useState<SettingsSection>(
    startupLocation.settingsSection,
  );
  const [intent, setIntent] = useState<string | null>(null);
  const [toasts, setToasts] = useState<ToastMessage[]>([]);
  const [updateStartupResult, setUpdateStartupResult] =
    useState<UpdateCheckResponse | null>(null);
  const [updateStartupError, setUpdateStartupError] = useState<string | null>(
    null,
  );
  const toastTimers = useRef<Map<string, number>>(new Map());

  const showToast = useCallback((toast: Omit<ToastMessage, "id">) => {
    const id = newIdempotencyKey("toast");
    setToasts((current) => [...current.slice(-3), { ...toast, id }]);
    const timer = window.setTimeout(() => {
      setToasts((current) => current.filter((item) => item.id !== id));
      toastTimers.current.delete(id);
    }, 5_000);
    toastTimers.current.set(id, timer);
  }, []);

  useEffect(
    () => () => {
      for (const timer of toastTimers.current.values()) {
        window.clearTimeout(timer);
      }
      toastTimers.current.clear();
    },
    [],
  );

  useEffect(() => {
    let active = true;
    void runStartupUpdateCheck(updateApi).then((outcome) => {
      if (!active) return;
      if (outcome.result) {
        setUpdateStartupResult(outcome.result);
      }
      if (outcome.error) {
        setUpdateStartupError(errorMessage(outcome.error));
      }
    });
    return () => {
      active = false;
    };
  }, []);

  const dismissToast = useCallback((id: string) => {
    const timer = toastTimers.current.get(id);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      toastTimers.current.delete(id);
    }
    setToasts((current) => current.filter((item) => item.id !== id));
  }, []);

  const refreshHealth = useCallback(async () => {
    const next = await daemonApi.health();
    setHealth(next);
  }, []);

  const refreshVersion = useCallback(async () => {
    setVersionInfo(await daemonApi.version());
  }, []);

  const refreshDiagnosis = useCallback(async () => {
    setDiagnosis(await daemonApi.diagnose());
  }, []);

  const refreshHosts = useCallback(async () => {
    setHosts(await fetchAllHosts());
  }, []);

  const refreshGroups = useCallback(async () => {
    const result = await daemonApi.groupList();
    setGroups(result.items);
  }, []);

  const refreshCredentials = useCallback(async () => {
    const [list, status] = await Promise.all([
      daemonApi.credentialList(),
      daemonApi.credentialStatus(),
    ]);
    setCredentials(list.items);
    setCredentialStatus(status);
  }, []);

  const refreshSessions = useCallback(async () => {
    if (sessionsRefreshRef.current) return sessionsRefreshRef.current;
    const request = (async () => {
      const result = await daemonApi.sessionList();
      sessionsRef.current = result.items;
      setSessions(result.items);
      setSessionsLoaded(true);
    })();
    sessionsRefreshRef.current = request;
    try {
      await request;
    } finally {
      if (sessionsRefreshRef.current === request) {
        sessionsRefreshRef.current = null;
      }
    }
  }, []);

  const refreshOperations = useCallback(async () => {
    const result = await daemonApi.operationList({ limit: 100, offset: 0 });
    setOperations(result.items);
    setOperationsTotal(result.total);
  }, []);

  const refreshNetwork = useCallback(async () => {
    const status = await daemonApi.networkStatus();
    setNetworkStatus(status);
    setServiceProxies((current) =>
      mergeServiceProxySnapshot(
        current,
        status.service_proxies ?? [],
        status.updated_at,
      ),
    );
  }, []);

  const refreshServices = useCallback(async () => {
    const result = await daemonApi.serviceList();
    setServices(result.items);
  }, []);

  const refreshForwards = useCallback(async () => {
    const result = await daemonApi.forwardStatus();
    setForwards(result.items);
    setForwardSeq(result.seq);
  }, []);

  const refreshSettings = useCallback(async () => {
    const result = await daemonApi.settingsList();
    setSettings(result.items);
  }, []);

  const refreshDaemonControl = useCallback(async () => {
    setDaemonControlLoading(true);
    try {
      setDaemonControl(await getDaemonControlStatus());
    } catch {
      setDaemonControl(null);
    } finally {
      setDaemonControlLoading(false);
    }
  }, []);

  const refreshAll = useCallback(async () => {
    refreshDepthRef.current += 1;
    setRefreshing(true);
    try {
      const results = await Promise.allSettled([
        refreshHealth(),
        refreshVersion(),
        refreshDiagnosis(),
        refreshHosts(),
        refreshGroups(),
        refreshCredentials(),
        refreshSessions(),
        refreshOperations(),
        refreshNetwork(),
        refreshServices(),
        refreshForwards(),
        refreshSettings(),
      ]);
      if (results.some((result) => result.status === "fulfilled")) {
        setLastRefreshAt(new Date().toISOString());
      }
    } finally {
      refreshDepthRef.current -= 1;
      if (refreshDepthRef.current <= 0) {
        refreshDepthRef.current = 0;
        setRefreshing(false);
      }
    }
  }, [
    refreshCredentials,
    refreshDiagnosis,
    refreshGroups,
    refreshHealth,
    refreshHosts,
    refreshNetwork,
    refreshOperations,
    refreshForwards,
    refreshSessions,
    refreshServices,
    refreshSettings,
    refreshVersion,
  ]);

  const upsertHost = useCallback((host: Host) => {
    setHosts((current) => upsertById(current, host));
  }, []);

  const upsertSession = useCallback((session: Session) => {
    setSessions((current) => {
      const next = upsertById(current, session);
      sessionsRef.current = next;
      return next;
    });
    setSessionsLoaded(true);
  }, []);

  const selectSession = useCallback((id: string | null) => {
    setActiveSessionId(id);
  }, []);

  const removeSession = useCallback((id: string) => {
    setSessions((current) => {
      const next = removeById(current, id);
      sessionsRef.current = next;
      return next;
    });
    setActiveSessionId((current) => (current === id ? null : current));
  }, []);

  const upsertOperation = useCallback((operation: Operation) => {
    setOperations((current) => upsertById(current, operation));
  }, []);

  const upsertSetting = useCallback((item: SettingItem) => {
    setSettings((current) => {
      const index = current.findIndex((setting) => setting.key === item.key);
      if (index < 0) return [...current, item];
      const copy = current.slice();
      copy[index] = item;
      return copy;
    });
  }, []);

  const waitForOperation = useCallback(
    async (id: string, timeoutMs = 10_000): Promise<Operation | null> => {
      try {
        const operation = await daemonApi.operationWait(id, timeoutMs);
        upsertOperation(operation);
        return operation;
      } catch (error) {
        const normalized = normalizeSkeinError(error);
        if (normalized.code === "timeout") {
          try {
            const current = await daemonApi.operationGet(id);
            upsertOperation(current);
            return current;
          } catch {
            return null;
          }
        }
        showToast({
          tone: "error",
          title: t("common.error"),
          message: errorMessage(error),
        });
        return null;
      }
    },
    [showToast, t, upsertOperation],
  );

  const cancelOperation = useCallback(
    async (id: string): Promise<Operation | null> => {
      try {
        const operation = await daemonApi.operationCancel(id, {
          idempotency_key: newIdempotencyKey("gui-cancel"),
        });
        upsertOperation(operation);
        return operation;
      } catch (error) {
        showToast({
          tone: "error",
          title: t("operations.cancelFailed"),
          message: errorMessage(error),
        });
        return null;
      }
    },
    [showToast, t, upsertOperation],
  );

  const handleDurableEvent = useCallback(
    (event: EventEnvelope) => {
      setEventFeed((current) => mergeEventFeed(current, [event], 500));

      if (event.topic.startsWith("host.") || event.topic.startsWith("group.")) {
        setDataRevision((value) => value + 1);
      }
      if (event.topic.startsWith("network.")) {
        setDataRevision((value) => value + 1);
        void refreshNetwork().catch(() => {});
        void refreshForwards().catch(() => {});
      }
      if (event.topic === "service.proxy.state") {
        const proxyStatus = parseServiceProxyStatusFromEvent(event);
        if (proxyStatus) {
          setDataRevision((value) => value + 1);
          setServiceProxies((current) =>
            mergeServiceProxyStatus(current, proxyStatus),
          );
        }
      } else if (event.topic.startsWith("service.")) {
        setDataRevision((value) => value + 1);
        void refreshServices().catch(() => {});
      }
      if (event.topic.startsWith("forward.")) {
        setDataRevision((value) => value + 1);
        const payload = payloadObject(event.payload);
        if (
          event.topic === "forward.state" &&
          typeof payload.forward_id === "string" &&
          typeof payload.status === "string"
        ) {
          setForwards((current) =>
            current.map((forward) =>
              forward.id === payload.forward_id
                ? {
                    ...forward,
                    status: payload.status as ForwardView["status"],
                    last_error:
                      (payload.last_error as ForwardView["last_error"]) ?? null,
                  }
                : forward,
            ),
          );
        }
        void refreshForwards().catch(() => {});
        void refreshNetwork().catch(() => {});
      }

      if (event.topic === "host.created" || event.topic === "host.updated") {
        if (isHostPayload(event.payload)) {
          setHosts((current) => upsertById(current, event.payload as Host));
        }
        void refreshGroups().catch(() => {});
        void refreshCredentials().catch(() => {});
      } else if (event.topic === "host.deleted") {
        const id = payloadObject(event.payload).id;
        if (typeof id === "string") {
          setHosts((current) => removeById(current, id));
        }
        void refreshGroups().catch(() => {});
      } else if (event.topic === "host.imported") {
        void refreshHosts().catch(() => {});
        void refreshGroups().catch(() => {});
        void refreshCredentials().catch(() => {});
      } else if (event.topic === "group.created" || event.topic === "group.updated") {
        if (isGroupPayload(event.payload)) {
          setGroups((current) => upsertById(current, event.payload as Group));
        }
      } else if (event.topic === "group.deleted") {
        const id = payloadObject(event.payload).id;
        if (typeof id === "string") {
          setGroups((current) => removeById(current, id));
        }
        void refreshHosts().catch(() => {});
      }

      if (event.topic.startsWith("operation.")) {
        const operation = extractOperation(event);
        if (operation) {
          setOperations((current) => upsertById(current, operation));
        }
      } else if (event.topic === "session.status") {
        const session = extractSession(event);
        if (session) {
          setSessions((current) => upsertById(current, session));
          setSessionsLoaded(true);
        }
      } else if (event.topic === "session.resized") {
        const payload = payloadObject(event.payload);
        if (
          typeof payload.session_id === "string" &&
          typeof payload.cols === "number" &&
          typeof payload.rows === "number"
        ) {
          setSessions((current) =>
            current.map((session) =>
              session.id === payload.session_id
                ? {
                    ...session,
                    cols: payload.cols as number,
                    rows: payload.rows as number,
                  }
                : session,
            ),
          );
        }
      } else if (event.topic === "settings.updated") {
        const item = extractSettingItem(event);
        if (item) {
          setSettings((current) => {
            const index = current.findIndex((setting) => setting.key === item.key);
            if (index < 0) return [...current, item];
            const copy = current.slice();
            copy[index] = item;
            return copy;
          });
        } else {
          void refreshSettings().catch(() => {});
        }
      }
    },
    [
      refreshCredentials,
      refreshForwards,
      refreshGroups,
      refreshHosts,
      refreshNetwork,
      refreshServices,
      refreshSettings,
    ],
  );

  const handleLiveEvent = useCallback(
    (event: EventEnvelope) => {
      if (!event.ephemeral) {
        handleDurableEvent(event);
        return;
      }
      if (event.topic === "session.output") {
        const payload = payloadObject(event.payload);
        if (typeof payload.session_id === "string") {
          sessionOutputHub.emit(payload as unknown as SessionOutputPayload);
        }
      } else if (event.topic === "sftp.progress") {
        const progress = extractSftpProgress(event);
        if (progress) {
          setSftpProgress((current) => ({
            ...current,
            [progress.operation_id]: progress,
          }));
        }
      } else if (event.topic === "forward.traffic") {
        const payload = payloadObject(event.payload);
        if (
          typeof payload.forward_id === "string" &&
          typeof payload.stats === "object" &&
          payload.stats !== null
        ) {
          const traffic = payload as unknown as ForwardTrafficEventPayload;
          setForwards((current) =>
            current.map((forward) =>
              forward.id === traffic.forward_id
                ? {
                    ...forward,
                    stats: traffic.stats,
                    peer_path: traffic.path ?? forward.peer_path ?? null,
                  }
                : forward,
            ),
          );
        }
      }
    },
    [handleDurableEvent],
  );

  const applyBridgeStatus = useCallback(
    (status: BridgeStatus, emitRecovery: boolean) => {
      const wasConnected = bridgeStatusRef.current.daemon_connected;
      const nextTarget = `${status.target_kind ?? "local"}:${status.distribution ?? ""}:${status.endpoint}`;
      const targetChanged =
        bridgeTargetRef.current !== "" && bridgeTargetRef.current !== nextTarget;
      bridgeTargetRef.current = nextTarget;
      bridgeStatusRef.current = status;
      setBridgeStatus(status);
      setBridgeStatusKnown(true);
      void refreshDaemonControl();
      if (targetChanged) {
        everConnectedRef.current = false;
        sessionsRef.current = [];
        setHealth(null);
        setVersionInfo(null);
        setDiagnosis(null);
        setHosts([]);
        setGroups([]);
        setCredentials([]);
        setCredentialStatus(null);
        setSessions([]);
        setSessionsLoaded(false);
        setActiveSessionId(null);
        setOperations([]);
        setOperationsTotal(0);
        setNetworkStatus(null);
        setServices([]);
        setForwards([]);
        setForwardSeq(0);
        setServiceProxies({});
        setSftpProgress({});
        setSettings([]);
        setEventFeed([]);
        setDataRevision((value) => value + 1);
      }
      if (status.daemon_connected && (!wasConnected || targetChanged)) {
        void refreshAll();
        if (emitRecovery && everConnectedRef.current) {
          showToast({
            tone: "success",
            title: t("connection.recoveredTitle"),
            message: t("connection.recoveredBody"),
          });
        }
        if (status.daemon_connected) {
          everConnectedRef.current = true;
        }
      }
    },
    [refreshAll, refreshDaemonControl, showToast, t],
  );

  useEffect(() => {
    let cancelled = false;
    const unlisteners: Array<() => void> = [];

    void getBridgeStatus()
      .then((status) => {
        if (!cancelled) applyBridgeStatus(status, false);
      })
      .catch(() => {
        if (!cancelled) setBridgeStatusKnown(true);
      });
    void refreshDaemonControl();

    const register = async (
      eventName: string,
      handler: (payload: never) => void,
    ) => {
      const unlisten = await listenBridgeEvent(eventName, handler);
      if (cancelled) {
        unlisten();
      } else {
        unlisteners.push(unlisten);
      }
    };

    void register(BRIDGE_EVENT_CONNECTION, ((payload: BridgeStatus) => {
      applyBridgeStatus(payload, true);
    }) as (payload: never) => void);
    void register(BRIDGE_EVENT_LIVE, ((payload: EventEnvelope) => {
      handleLiveEvent(payload);
    }) as (payload: never) => void);
    void register(BRIDGE_EVENT_RESYNC, ((payload: ResyncNotice) => {
      setDataRevision((value) => value + 1);
      void refreshAll();
      showToast({
        tone: "warning",
        title: t("connection.resyncTitle"),
        message: payload.reason || t("connection.resyncBody"),
      });
    }) as (payload: never) => void);

    return () => {
      cancelled = true;
      for (const unlisten of unlisteners) unlisten();
    };
  }, [
    applyBridgeStatus,
    handleLiveEvent,
    refreshAll,
    refreshDaemonControl,
    showToast,
    t,
  ]);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    const timer = window.setInterval(() => {
      void refreshHealth().catch(() => {});
    }, 5_000);
    return () => window.clearInterval(timer);
  }, [bridgeStatus.daemon_connected, refreshHealth]);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    const timer = window.setInterval(() => {
      void refreshCredentials().catch(() => {});
    }, 15_000);
    return () => window.clearInterval(timer);
  }, [bridgeStatus.daemon_connected, refreshCredentials]);

  const navigate = useCallback(
    (view: ViewId, nextIntent?: string) => {
      const target = resolveNavigation(view, nextIntent, {
        hostsSection,
        settingsSection,
      });
      setActiveView(target.view);
      setHostsSectionState(target.hostsSection);
      setSettingsSectionState(target.settingsSection);
      setIntent(nextIntent ?? null);
    },
    [hostsSection, settingsSection],
  );

  const setHostsSection = useCallback((section: HostsSection) => {
    setHostsSectionState(section);
    setIntent(null);
  }, []);

  const setSettingsSection = useCallback((section: SettingsSection) => {
    setSettingsSectionState(section);
    setIntent(null);
  }, []);

  const openHostSession = useCallback(
    async (host: Pick<Host, "id" | "encoding">): Promise<boolean> => {
      const existing =
        sessions.find(
          (session) =>
            session.kind === "ssh" &&
            session.host_id === host.id &&
            session.status === "connected",
        ) ??
        sessions.find(
          (session) =>
            session.kind === "ssh" &&
            session.host_id === host.id &&
            session.status !== "closed" &&
            session.status !== "failed",
        );
      if (existing) {
        setActiveSessionId(existing.id);
        navigate("hosts");
        return true;
      }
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
        setActiveSessionId(session.id);
        showToast({ tone: "success", title: t("sessions.opened") });
        navigate("hosts");
        return true;
      } catch (error) {
        showToast({
          tone: "error",
          title: t("hosts.startSessionFailed"),
          message: errorMessage(error),
        });
        return false;
      }
    },
    [navigate, sessions, showToast, t, upsertSession],
  );

  const createLocalSession = useCallback(
    async (announce: boolean): Promise<Session | null> => {
      try {
        const session = await daemonApi.sessionOpen(
          defaultLocalSessionParams(),
          { idempotency_key: newIdempotencyKey("gui-local-session-open") },
        );
        upsertSession(session);
        setActiveSessionId(session.id);
        if (announce) {
          showToast({ tone: "success", title: t("sessions.opened") });
          navigate("hosts");
        }
        return session;
      } catch (error) {
        showToast({
          tone: "error",
          title: t("sessions.openFailed"),
          message: errorMessage(error),
        });
        return null;
      }
    },
    [navigate, showToast, t, upsertSession],
  );

  const openLocalSession = useCallback(
    () => createLocalSession(true),
    [createLocalSession],
  );

  useEffect(() => {
    if (!bridgeStatus.daemon_connected || startupLocalSessionRef.current) {
      return;
    }
    startupLocalSessionRef.current = true;
    void (async () => {
      try {
        await refreshSessions();
      } catch {
        // 列表读取失败时仍尝试打开默认本机 shell，由打开动作统一提示错误。
      }
      const existing = sessionsRef.current.find(isLiveLocalSession);
      if (existing) {
        setActiveSessionId(existing.id);
        setStartupSessionResolved(true);
        return;
      }
      await createLocalSession(false);
      setStartupSessionResolved(true);
    })();
  }, [
    bridgeStatus.daemon_connected,
    createLocalSession,
    refreshSessions,
  ]);

  const clearIntent = useCallback(() => setIntent(null), []);

  const reconnectBridge = useCallback(async () => {
    try {
      const status = await requestBridgeReconnect();
      applyBridgeStatus(status, false);
      if (status.daemon_connected) {
        void refreshAll();
      }
    } catch (error) {
      showToast({
        tone: "error",
        title: t("connection.bannerTitle"),
        message: errorMessage(error),
      });
    }
  }, [applyBridgeStatus, refreshAll, showToast, t]);

  const startDaemon = useCallback(async () => {
    if (daemonStarting) return;
    setDaemonStarting(true);
    try {
      const result = await startDaemonCommand();
      showToast({
        tone: "success",
        title: result.already_running
          ? t("connection.daemonAlreadyRunning")
          : t("connection.daemonStarted"),
        message: result.message,
      });
      await refreshDaemonControl();
      await reconnectBridge();
    } catch (error) {
      showToast({
        tone: "error",
        title: t("connection.daemonStartFailed"),
        message: errorMessage(error),
      });
      await refreshDaemonControl();
    } finally {
      setDaemonStarting(false);
    }
  }, [
    daemonStarting,
    reconnectBridge,
    refreshDaemonControl,
    showToast,
    t,
  ]);

  const setAutostart = useCallback(
    async (enabled: boolean) => {
      if (autostartBusy) return;
      setAutostartBusy(true);
      try {
        const status = await setAutostartCommand(enabled);
        setDaemonControl((current) =>
          current
            ? {
                ...current,
                autostart_enabled: status.enabled,
                autostart_supported: status.supported,
              }
            : current,
        );
        showToast({
          tone: "success",
          title: status.enabled
            ? t("connection.autostartEnabled")
            : t("connection.autostartDisabled"),
        });
      } catch (error) {
        showToast({
          tone: "error",
          title: t("connection.autostartFailed"),
          message: errorMessage(error),
        });
      } finally {
        setAutostartBusy(false);
      }
    },
    [autostartBusy, showToast, t],
  );

  const value = useMemo<AppStoreValue>(
    () => ({
      bridgeStatus,
      bridgeStatusKnown,
      daemonControl,
      daemonControlLoading,
      daemonStarting,
      autostartBusy,
      health,
      versionInfo,
      diagnosis,
      hosts,
      groups,
      credentials,
      credentialStatus,
      sessions,
      sessionsLoaded,
      sessionsBootstrapping:
        !startupSessionResolved &&
        (!bridgeStatusKnown || bridgeStatus.daemon_connected),
      activeSessionId,
      operations,
      operationsTotal,
      networkStatus,
      services,
      forwards,
      forwardSeq,
      serviceProxies,
      sftpProgress,
      settings,
      eventFeed,
      dataRevision,
      lastRefreshAt,
      refreshing,
      activeView,
      hostsSection,
      settingsSection,
      intent,
      toasts,
      updateStartupResult,
      updateStartupError,
      navigate,
      setHostsSection,
      setSettingsSection,
      openHostSession,
      openLocalSession,
      clearIntent,
      refreshAll,
      refreshHealth,
      refreshVersion,
      refreshDiagnosis,
      refreshHosts,
      refreshGroups,
      refreshCredentials,
      refreshSessions,
      refreshOperations,
      refreshNetwork,
      refreshServices,
      refreshForwards,
      refreshSettings,
      upsertHost,
      upsertSession,
      selectSession,
      removeSession,
      upsertOperation,
      upsertSetting,
      waitForOperation,
      cancelOperation,
      showToast,
      dismissToast,
      reconnectBridge,
      refreshDaemonControl,
      startDaemon,
      setAutostart,
    }),
    [
      activeView,
      activeSessionId,
      autostartBusy,
      bridgeStatus,
      bridgeStatusKnown,
      cancelOperation,
      clearIntent,
      credentialStatus,
      credentials,
      dataRevision,
      daemonControl,
      daemonControlLoading,
      daemonStarting,
      diagnosis,
      dismissToast,
      eventFeed,
      groups,
      health,
      hosts,
      hostsSection,
      intent,
      lastRefreshAt,
      navigate,
      openHostSession,
      openLocalSession,
      forwards,
      forwardSeq,
      serviceProxies,
      services,
      networkStatus,
      operations,
      operationsTotal,
      reconnectBridge,
      refreshAll,
      refreshCredentials,
      refreshDaemonControl,
      refreshDiagnosis,
      refreshGroups,
      refreshHealth,
      refreshHosts,
      refreshForwards,
      refreshNetwork,
      refreshOperations,
      refreshServices,
      refreshSessions,
      refreshSettings,
      refreshVersion,
      refreshing,
      removeSession,
      sessions,
      sessionsLoaded,
      selectSession,
      settings,
      settingsSection,
      setHostsSection,
      setSettingsSection,
      sftpProgress,
      showToast,
      startupSessionResolved,
      startDaemon,
      toasts,
      setAutostart,
      updateStartupResult,
      updateStartupError,
      upsertHost,
      upsertOperation,
      upsertSession,
      upsertSetting,
      versionInfo,
      waitForOperation,
    ],
  );

  return (
    <AppStoreContext.Provider value={value}>
      {children}
    </AppStoreContext.Provider>
  );
}

export function useAppStore(): AppStoreValue {
  const context = useContext(AppStoreContext);
  if (!context) {
    throw new Error("useAppStore must be used within AppStoreProvider");
  }
  return context;
}
