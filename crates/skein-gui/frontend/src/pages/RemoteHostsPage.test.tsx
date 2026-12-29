import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  BridgeStatus,
  WslDistributionStatus,
  WslOverview,
} from "../api/types";
import { I18nProvider } from "../i18n";
import { RemoteHostsPage } from "./RemoteHostsPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  getWslStatus: vi.fn(),
  startWslClient: vi.fn(),
  stopWslClient: vi.fn(),
  connectWslClient: vi.fn(),
  disconnectToLocalDaemon: vi.fn(),
  syncWslConfiguration: vi.fn(),
}));

vi.mock("../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../api/client", () => ({
  getWslStatus: mocks.getWslStatus,
  startWslClient: mocks.startWslClient,
  stopWslClient: mocks.stopWslClient,
  connectWslClient: mocks.connectWslClient,
  disconnectToLocalDaemon: mocks.disconnectToLocalDaemon,
  syncWslConfiguration: mocks.syncWslConfiguration,
  errorMessage: (error: unknown) =>
    error instanceof Error ? error.message : String(error),
}));

const localBridge: BridgeStatus = {
  daemon_connected: true,
  event_stream_connected: true,
  state: "connected",
  endpoint: "pipe",
  data_dir: "C:\\data",
  target_kind: "local",
  distribution: null,
  reconnect_attempts: 0,
  last_event_seq: 0,
  protocol_version: 1,
  daemon_version: "0.1.0",
  daemon_pid: 42,
};

function makeDistribution(
  overrides: Partial<WslDistributionStatus> = {},
): WslDistributionStatus {
  return {
    name: "kali",
    state: "running",
    wsl_version: 2,
    is_default: true,
    running: true,
    installed: true,
    installed_version: "0.1.0",
    version_matches: true,
    client_running: true,
    endpoint: "tcp://127.0.0.1:43127",
    pid: 321,
    data_dir: "/root/.local/share/skein",
    message: null,
    ...overrides,
  };
}

function overview(distributions: WslDistributionStatus[]): WslOverview {
  return {
    supported: true,
    available: true,
    version: "0.1.0",
    distributions,
    error: null,
  };
}

function setupState(bridge: BridgeStatus = localBridge) {
  mocks.state = {
    bridgeStatus: bridge,
    daemonControl: {
      running: true,
      service_installed: false,
      service_active: false,
      launch_mode: "running",
      binary_path: "C:\\Skein\\skein-daemon.exe",
      autostart_enabled: false,
      autostart_supported: true,
      data_dir: "C:\\data",
      endpoint: "pipe",
    },
    health: { version: "0.1.0" },
    refreshDaemonControl: vi.fn().mockResolvedValue(undefined),
    showToast: vi.fn(),
  };
}

function renderPage() {
  return render(
    <I18nProvider>
      <RemoteHostsPage />
    </I18nProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  for (const mock of Object.values(mocks)) {
    if (typeof mock === "function" && "mockReset" in mock) {
      mock.mockReset();
    }
  }
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown })
    .__TAURI_INTERNALS__;
  setupState();
  mocks.getWslStatus.mockResolvedValue(overview([makeDistribution()]));
  mocks.startWslClient.mockResolvedValue(makeDistribution());
  mocks.stopWslClient.mockResolvedValue(
    makeDistribution({ client_running: false, pid: null, endpoint: null }),
  );
  mocks.connectWslClient.mockResolvedValue({
    ...localBridge,
    endpoint: "tcp://127.0.0.1:43127",
    data_dir: "/root/.local/share/skein",
    target_kind: "wsl",
    distribution: "kali",
  });
  mocks.disconnectToLocalDaemon.mockResolvedValue(localBridge);
  mocks.syncWslConfiguration.mockResolvedValue({
    direction: "to_wsl",
    credentials_imported: 2,
    credentials_skipped: 0,
    hosts_created: 3,
    hosts_updated: 1,
    hosts_skipped: 0,
    servers_created: 1,
    servers_updated: 0,
    servers_skipped: 0,
    warnings: [],
  });
});

afterEach(cleanup);

describe("RemoteHostsPage", () => {
  it("lists discovered WSL distributions and stops a running Linux client", async () => {
    const user = userEvent.setup();
    renderPage();

    expect(await screen.findByRole("heading", { name: "kali" })).toBeInTheDocument();
    expect(screen.getAllByText("Linux 客户端运行中").length).toBeGreaterThan(0);
    expect(screen.getByText("tcp://127.0.0.1:43127")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "启动" })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "停止" }));
    await waitFor(() =>
      expect(mocks.stopWslClient).toHaveBeenCalledWith("kali"),
    );
  });

  it("shows installed-but-stopped state and starts the Linux client explicitly", async () => {
    const user = userEvent.setup();
    mocks.getWslStatus.mockResolvedValue(
      overview([
        makeDistribution({
          client_running: false,
          pid: null,
          endpoint: null,
        }),
      ]),
    );
    renderPage();

    expect(
      await screen.findByText("Linux 客户端已停止"),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "启动" }));
    await waitFor(() =>
      expect(mocks.startWslClient).toHaveBeenCalledWith("kali"),
    );
  });

  it("keeps a stopped distribution unknown until the user starts it", async () => {
    mocks.getWslStatus.mockResolvedValue(
      overview([
        makeDistribution({
          state: "stopped",
          running: false,
          installed: null,
          installed_version: null,
          version_matches: null,
          client_running: false,
          endpoint: null,
          pid: null,
        }),
      ]),
    );
    renderPage();

    expect(
      await screen.findByText("发行版已停止，客户端状态未知"),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "启动" })).toBeInTheDocument();
    expect(screen.getByText("发行版当前已停止；点击“启动”或“连接”会唤醒它并检查 Linux 客户端。")).toBeInTheDocument();
  });

  it("connects using the WSL daemon and can return to the local daemon", async () => {
    const user = userEvent.setup();
    renderPage();
    await screen.findByRole("heading", { name: "kali" });

    await user.click(screen.getByRole("button", { name: "连接" }));
    await waitFor(() =>
      expect(mocks.connectWslClient).toHaveBeenCalledWith("kali"),
    );

    cleanup();
    setupState({
      ...localBridge,
      endpoint: "tcp://127.0.0.1:43127",
      data_dir: "/root/.local/share/skein",
      target_kind: "wsl",
      distribution: "kali",
    });
    renderPage();
    expect(await screen.findByText("WSL Linux · kali")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "连接本机" }));
    await waitFor(() =>
      expect(mocks.disconnectToLocalDaemon).toHaveBeenCalledTimes(1),
    );
  });

  it("runs optional sharing before connecting and renders the sync summary", async () => {
    const user = userEvent.setup();
    window.localStorage.setItem(
      "skein.wsl.share",
      JSON.stringify({
        credentials: true,
        hosts: true,
        servers: true,
        direction: "to_wsl",
        auto_sync: true,
      }),
    );
    renderPage();
    await screen.findByRole("heading", { name: "kali" });

    await user.click(screen.getByRole("button", { name: "连接" }));
    await waitFor(() =>
      expect(mocks.connectWslClient).toHaveBeenCalledWith("kali"),
    );
    expect(mocks.syncWslConfiguration).toHaveBeenCalledWith("kali", {
      credentials: true,
      hosts: true,
      servers: true,
      direction: "to_wsl",
    });
    expect(
      mocks.syncWslConfiguration.mock.invocationCallOrder[0],
    ).toBeLessThan(mocks.connectWslClient.mock.invocationCallOrder[0]);
    expect(
      await screen.findByText(/凭证 新增 2 \/ 跳过 0，主机 新建 3 \/ 更新 1/),
    ).toBeInTheDocument();
  });

  it("shares selected configuration in the chosen direction on demand", async () => {
    const user = userEvent.setup();
    renderPage();
    await screen.findByRole("heading", { name: "kali" });

    await user.click(screen.getByRole("button", { name: "WSL → 本机" }));
    await user.click(screen.getByRole("button", { name: "立即同步" }));

    await waitFor(() =>
      expect(mocks.syncWslConfiguration).toHaveBeenCalledWith("kali", {
        credentials: true,
        hosts: true,
        servers: true,
        direction: "from_wsl",
      }),
    );
    expect(screen.getByText("最近一次同步 · kali")).toBeInTheDocument();
  });
});
