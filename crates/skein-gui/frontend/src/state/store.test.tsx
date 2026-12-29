import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Session } from "../api/types";
import { I18nProvider } from "../i18n";
import { AppStoreProvider, useAppStore } from "./store";

const mocks = vi.hoisted(() => ({
  getBridgeStatus: vi.fn(),
  getDaemonControlStatus: vi.fn(),
  listenBridgeEvent: vi.fn(),
  requestBridgeReconnect: vi.fn(),
  setAutostart: vi.fn(),
  startDaemon: vi.fn(),
  health: vi.fn(),
  version: vi.fn(),
  diagnose: vi.fn(),
  hostList: vi.fn(),
  groupList: vi.fn(),
  credentialList: vi.fn(),
  credentialStatus: vi.fn(),
  sessionList: vi.fn(),
  operationList: vi.fn(),
  networkStatus: vi.fn(),
  serviceList: vi.fn(),
  forwardStatus: vi.fn(),
  settingsList: vi.fn(),
  sessionOpen: vi.fn(),
}));

vi.mock("../api/client", () => ({
  BRIDGE_EVENT_CONNECTION: "skein://connection",
  BRIDGE_EVENT_LIVE: "skein://event",
  BRIDGE_EVENT_RESYNC: "skein://resync",
  errorMessage: (error: unknown) =>
    error instanceof Error ? error.message : String(error),
  getBridgeStatus: mocks.getBridgeStatus,
  getDaemonControlStatus: mocks.getDaemonControlStatus,
  listenBridgeEvent: mocks.listenBridgeEvent,
  normalizeSkeinError: (error: unknown) => ({
    code: "unknown",
    message: error instanceof Error ? error.message : String(error),
    details: null,
    retryable: false,
  }),
  requestBridgeReconnect: mocks.requestBridgeReconnect,
  setAutostart: mocks.setAutostart,
  startDaemon: mocks.startDaemon,
}));

vi.mock("../api/daemon", () => ({
  daemonApi: {
    health: mocks.health,
    version: mocks.version,
    diagnose: mocks.diagnose,
    hostList: mocks.hostList,
    groupList: mocks.groupList,
    credentialList: mocks.credentialList,
    credentialStatus: mocks.credentialStatus,
    sessionList: mocks.sessionList,
    operationList: mocks.operationList,
    networkStatus: mocks.networkStatus,
    serviceList: mocks.serviceList,
    forwardStatus: mocks.forwardStatus,
    settingsList: mocks.settingsList,
    sessionOpen: mocks.sessionOpen,
  },
}));

vi.mock("../utils/updateStartup", () => ({
  runStartupUpdateCheck: vi.fn().mockResolvedValue({
    ran: false,
    result: null,
    error: null,
  }),
}));

function makeLocalSession(id: string): Session {
  return {
    id,
    kind: "local",
    host_id: null,
    host_name: null,
    hostname: "localhost",
    port: 0,
    username: "local",
    title: "本机终端",
    status: "connected",
    encoding: "utf-8",
    term: "xterm-256color",
    cols: 120,
    rows: 32,
    output_buffer_bytes: 262_144,
    output_start_offset: 0,
    output_end_offset: 0,
    output_buffered_bytes: 0,
    output_dropped_bytes: 0,
    output_seq: 0,
    reconnect_attempts: 0,
    shell: "powershell.exe",
    cwd: null,
    created_at: "2026-12-30T00:00:00Z",
    updated_at: "2026-12-30T00:00:00Z",
  } as unknown as Session;
}

function makeSshSession(id: string, hostId = "host_1"): Session {
  return {
    id,
    kind: "ssh",
    host_id: hostId,
    host_name: "Prod",
    hostname: "prod.example.com",
    port: 22,
    username: "deploy",
    title: "Prod",
    status: "connected",
    encoding: "utf-8",
    term: "xterm-256color",
    cols: 120,
    rows: 32,
    output_buffer_bytes: 0,
    output_start_offset: 0,
    output_end_offset: 0,
    output_buffered_bytes: 0,
    output_dropped_bytes: 0,
    output_seq: 0,
    reconnect_attempts: 0,
    created_at: "2026-12-30T00:00:00Z",
    updated_at: "2026-12-30T00:00:00Z",
  } as unknown as Session;
}

const localSession = makeLocalSession("sess_local_new");
const existingLocalSession = makeLocalSession("sess_local_existing");

function Probe() {
  const store = useAppStore();
  return (
    <div>
      <span data-testid="view">{store.activeView}</span>
      <span data-testid="active-session">
        {store.activeSessionId ?? "none"}
      </span>
      <span data-testid="bootstrapping">
        {String(store.sessionsBootstrapping)}
      </span>
      <span data-testid="session-count">{store.sessions.length}</span>
      <span data-testid="session-ids">
        {store.sessions.map((session) => session.id).join(",")}
      </span>
      <span data-testid="toasts">
        {store.toasts
          .map((toast) => `${toast.tone}:${toast.title}:${toast.message ?? ""}`)
          .join("|")}
      </span>
      <button type="button" onClick={() => void store.refreshAll()}>
        refresh-all
      </button>
      <button
        type="button"
        onClick={() =>
          void store.openHostSession({ id: "host_1", encoding: "utf-8" })
        }
      >
        open-host
      </button>
    </div>
  );
}

function renderStore() {
  return render(
    <I18nProvider>
      <AppStoreProvider>
        <Probe />
      </AppStoreProvider>
    </I18nProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  for (const mock of Object.values(mocks)) mock.mockReset();

  mocks.getBridgeStatus.mockResolvedValue({
    daemon_connected: true,
    event_stream_connected: true,
    state: "connected",
    endpoint: "pipe",
    data_dir: "data",
    reconnect_attempts: 0,
    last_event_seq: 0,
    protocol_version: 1,
  });
  mocks.getDaemonControlStatus.mockResolvedValue(null);
  mocks.listenBridgeEvent.mockResolvedValue(() => {});
  mocks.health.mockResolvedValue({
    status: "ok",
    version: "0.1.0",
    protocol_version: 1,
    pid: 4242,
  });
  mocks.version.mockResolvedValue({ version: "0.1.0", protocol_version: 1 });
  mocks.diagnose.mockResolvedValue({ ok: true });
  mocks.hostList.mockResolvedValue({
    items: [],
    total: 0,
    limit: 200,
    offset: 0,
  });
  mocks.groupList.mockResolvedValue({ items: [] });
  mocks.credentialList.mockResolvedValue({ items: [] });
  mocks.credentialStatus.mockResolvedValue({});
  mocks.sessionList.mockResolvedValue({ items: [] });
  mocks.operationList.mockResolvedValue({
    items: [],
    total: 0,
    limit: 100,
    offset: 0,
  });
  mocks.networkStatus.mockResolvedValue({
    service_proxies: [],
    updated_at: "2026-12-30T00:00:00Z",
  });
  mocks.serviceList.mockResolvedValue({ items: [] });
  mocks.forwardStatus.mockResolvedValue({ items: [], seq: 0 });
  mocks.settingsList.mockResolvedValue({ items: [] });
  mocks.sessionOpen.mockResolvedValue(localSession);
});

afterEach(cleanup);

describe("AppStoreProvider startup", () => {
  it("starts in the SSH workspace and opens one local shell on first connect", async () => {
    window.localStorage.setItem("skein.view", "overview");
    renderStore();

    await waitFor(() => expect(mocks.sessionOpen).toHaveBeenCalledTimes(1));
    await waitFor(() =>
      expect(screen.getByTestId("bootstrapping")).toHaveTextContent("false"),
    );
    expect(screen.getByTestId("view")).toHaveTextContent("hosts");
    expect(screen.getByTestId("active-session")).toHaveTextContent(
      localSession.id,
    );
    expect(screen.getByTestId("session-count")).toHaveTextContent("1");
    expect(mocks.sessionOpen).toHaveBeenCalledWith(
      {
        kind: "local",
        cols: 120,
        rows: 32,
        term: "xterm-256color",
        encoding: "utf-8",
        output_buffer_bytes: 262_144,
      },
      expect.objectContaining({
        idempotency_key: expect.stringContaining("gui-local-session-open"),
      }),
    );

    mocks.sessionList.mockResolvedValue({ items: [localSession] });
    fireEvent.click(screen.getByRole("button", { name: "refresh-all" }));
    await waitFor(() =>
      expect(mocks.sessionList.mock.calls.length).toBeGreaterThan(1),
    );
    expect(mocks.sessionOpen).toHaveBeenCalledTimes(1);
  });

  it("reuses an existing live local session instead of opening a duplicate", async () => {
    mocks.sessionList.mockResolvedValue({ items: [existingLocalSession] });
    renderStore();

    await waitFor(() =>
      expect(screen.getByTestId("active-session")).toHaveTextContent(
        existingLocalSession.id,
      ),
    );
    await waitFor(() =>
      expect(screen.getByTestId("bootstrapping")).toHaveTextContent("false"),
    );
    expect(mocks.sessionOpen).not.toHaveBeenCalled();
    expect(screen.getByTestId("session-count")).toHaveTextContent("1");
  });

  it("reports one startup local-shell failure without retrying later", async () => {
    mocks.sessionOpen.mockRejectedValue(new Error("pty unavailable"));
    renderStore();

    await waitFor(() =>
      expect(screen.getByTestId("toasts")).toHaveTextContent(
        "error:打开会话失败:pty unavailable",
      ),
    );
    await waitFor(() =>
      expect(screen.getByTestId("bootstrapping")).toHaveTextContent("false"),
    );
    expect(screen.getByTestId("active-session")).toHaveTextContent("none");

    fireEvent.click(screen.getByRole("button", { name: "refresh-all" }));
    await waitFor(() =>
      expect(mocks.sessionList.mock.calls.length).toBeGreaterThan(1),
    );
    expect(mocks.sessionOpen).toHaveBeenCalledTimes(1);
  });

  it("opens a new session every time for the same host instead of reusing an existing one", async () => {
    const existingSsh = makeSshSession("sess_ssh_existing");
    const firstNew = makeSshSession("sess_ssh_new_1");
    const secondNew = makeSshSession("sess_ssh_new_2");
    mocks.sessionList.mockResolvedValue({
      items: [existingLocalSession, existingSsh],
    });
    mocks.sessionOpen
      .mockResolvedValueOnce(firstNew)
      .mockResolvedValueOnce(secondNew);

    renderStore();
    await waitFor(() =>
      expect(screen.getByTestId("bootstrapping")).toHaveTextContent("false"),
    );
    await waitFor(() =>
      expect(screen.getByTestId("session-count")).toHaveTextContent("2"),
    );

    const openHost = screen.getByRole("button", { name: "open-host" });
    fireEvent.click(openHost);
    fireEvent.click(openHost);

    await waitFor(() => expect(mocks.sessionOpen).toHaveBeenCalledTimes(2));
    await waitFor(() =>
      expect(screen.getByTestId("session-ids")).toHaveTextContent(
        [
          existingLocalSession.id,
          existingSsh.id,
          firstNew.id,
          secondNew.id,
        ].join(","),
      ),
    );
    expect(screen.getByTestId("active-session")).toHaveTextContent(
      secondNew.id,
    );
    const expectedParams = {
      host_id: "host_1",
      cols: 120,
      rows: 32,
      encoding: "utf-8",
    };
    expect(mocks.sessionOpen).toHaveBeenNthCalledWith(
      1,
      expectedParams,
      expect.objectContaining({
        idempotency_key: expect.stringContaining("gui-session-open"),
      }),
    );
    expect(mocks.sessionOpen).toHaveBeenNthCalledWith(
      2,
      expectedParams,
      expect.objectContaining({
        idempotency_key: expect.stringContaining("gui-session-open"),
      }),
    );
    const keys = mocks.sessionOpen.mock.calls.map(
      (call) => (call[1] as { idempotency_key?: string }).idempotency_key,
    );
    expect(new Set(keys).size).toBe(2);
  });
});
