import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { NetworkStatus, NodeAgentExportResult } from "../api/types";
import { I18nProvider } from "../i18n";
import { NETWORK_WIZARD_STORAGE_KEY } from "../utils/networkWizard";
import { NetworkPage } from "./NetworkPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  networkTest: vi.fn(),
  nodeAgentExport: vi.fn(),
  networkConnect: vi.fn(),
  networkDisconnect: vi.fn(),
  networkTokenCreate: vi.fn(),
  networkSetDirectMode: vi.fn(),
  nodeDeploy: vi.fn(),
  nodeInstallCommand: vi.fn(),
  openInFolder: vi.fn(),
}));

vi.mock("../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../api/daemon", () => ({
  daemonApi: {
    networkTest: mocks.networkTest,
    nodeAgentExport: mocks.nodeAgentExport,
    networkConnect: mocks.networkConnect,
    networkDisconnect: mocks.networkDisconnect,
    networkTokenCreate: mocks.networkTokenCreate,
    networkSetDirectMode: mocks.networkSetDirectMode,
    nodeDeploy: mocks.nodeDeploy,
    nodeInstallCommand: mocks.nodeInstallCommand,
  },
}));

vi.mock("../api/client", () => ({
  errorMessage: (error: unknown) =>
    error instanceof Error ? `[internal] ${error.message}` : `[internal] ${String(error)}`,
  openInFolder: mocks.openInFolder,
}));

function makeStatus(overrides: Partial<NetworkStatus> = {}): NetworkStatus {
  return {
    runtime: "disconnected",
    network_id: "net_00000000000000000000000000000001",
    network_name: "office-net",
    virtual_cidr: "10.88.0.0/24",
    server: {
      coordination_url: "quic://coord.example:7443",
      relay_url: "quic://relay.example:7444",
    },
    server_role: "signaling_and_relay",
    direct_mode: "auto",
    virtual_interface: {
      present: false,
      up: false,
      routes_installed: false,
    },
    peers: [],
    nodes: [],
    service_proxies: [],
    summary: {
      total_nodes: 0,
      online_nodes: 0,
      direct_peers: 0,
      relayed_peers: 0,
      unreachable_peers: 0,
      connecting_peers: 0,
    },
    updated_at: "2026-12-29T00:00:00Z",
    seq: 1,
    ...overrides,
  };
}

function baseState(overrides: Record<string, unknown> = {}) {
  return {
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "/tmp/skein",
      reconnect_attempts: 0,
      last_event_seq: 0,
    },
    networkStatus: makeStatus(),
    serviceProxies: {},
    hosts: [
      {
        id: "host_00000000000000000000000000000001",
        name: "lab",
        username: "ops",
        hostname: "10.0.0.5",
        port: 22,
      },
    ],
    eventFeed: [],
    refreshNetwork: vi.fn().mockResolvedValue(undefined),
    waitForOperation: vi.fn().mockResolvedValue({ status: "succeeded" }),
    showToast: vi.fn(),
    ...overrides,
  };
}

function renderPage() {
  return render(
    <I18nProvider>
      <NetworkPage />
    </I18nProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.networkTest.mockReset();
  mocks.nodeAgentExport.mockReset();
  mocks.networkConnect.mockReset();
  mocks.networkDisconnect.mockReset().mockResolvedValue(makeStatus());
  mocks.networkTokenCreate.mockReset();
  mocks.networkSetDirectMode.mockReset();
  mocks.nodeDeploy.mockReset();
  mocks.nodeInstallCommand.mockReset();
  mocks.openInFolder.mockReset().mockResolvedValue(undefined);
  mocks.state = baseState();
});

afterEach(cleanup);

describe("NetworkPage wizard", () => {
  it("tests the coordination server, saves the draft and advances to step 2", async () => {
    const user = userEvent.setup();
    mocks.state = baseState({
      networkStatus: makeStatus({
        network_id: null,
        network_name: null,
        server: null,
      }),
    });
    mocks.networkTest.mockResolvedValue({
      ok: true,
      coordination_url: "quic://coord.example:7443",
      network_id: "net_00000000000000000000000000000001",
      network_name: "office-net",
      server_role: "signaling_and_relay",
      server_version: "0.1.0",
      protocol_min: 1,
      protocol_max: 1,
      latency_ms: 12,
      checked_at: "2026-12-29T00:00:00Z",
      note: "",
    });
    renderPage();

    expect(screen.getByRole("button", { name: "测试并保存" })).toBeInTheDocument();
    await user.type(
      screen.getByPlaceholderText("quic://coordination.example:7443"),
      "quic://coord.example:7443",
    );
    await user.click(screen.getByRole("button", { name: "测试并保存" }));

    await waitFor(() =>
      expect(mocks.networkTest).toHaveBeenCalledWith(
        expect.objectContaining({
          coordination_url: "quic://coord.example:7443",
          network_id: null,
        }),
      ),
    );
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: "生成 Agent 单文件" }),
      ).toBeInTheDocument(),
    );
    expect(screen.getAllByText(/office-net/).length).toBeGreaterThan(0);
    const saved = window.localStorage.getItem(NETWORK_WIZARD_STORAGE_KEY) ?? "";
    expect(saved).toContain("net_00000000000000000000000000000001");
    expect(saved).toContain("office-net");
  });

  it("switches admin/join modes and keeps advanced options collapsed", async () => {
    const user = userEvent.setup();
    renderPage();

    const advancedSummary = screen.getByText("高级选项");
    const details = advancedSummary.closest("details");
    expect(details).not.toBeNull();
    expect(details?.open).toBe(false);
    expect(screen.getByPlaceholderText("/path/to/admin.crt")).toBeInTheDocument();

    await user.click(screen.getByRole("radio", { name: /我加入别人网络/ }));
    expect(screen.getByPlaceholderText("skein_enroll_...")).toBeInTheDocument();
    expect(screen.queryByPlaceholderText("/path/to/admin.crt")).not.toBeInTheDocument();

    await user.click(advancedSummary);
    expect(details?.open).toBe(true);
    expect(screen.getByPlaceholderText("quic://coordination-b.example:7443")).toBeInTheDocument();

    await user.click(screen.getByRole("radio", { name: /我来部署服务器/ }));
    expect(screen.getByPlaceholderText("/path/to/admin.crt")).toBeInTheDocument();
    expect(screen.getByText("租户 ID")).toBeInTheDocument();
  });

  it("exports a single-file Agent with folder and command actions", async () => {
    const user = userEvent.setup();
    const exportResult: NodeAgentExportResult = {
      platform: "windows",
      binary_path: "C:\\Users\\me\\Downloads\\skein-agent.exe",
      source_binary_path: "C:\\Program Files\\Skein\\skein-agent.exe",
      directory: "C:\\Users\\me\\Downloads",
      file_name: "skein-agent.exe",
      binary_bytes: 12_345_678,
      binary_sha256: "a".repeat(64),
      network_id: "net_00000000000000000000000000000001",
      node_name: "workstation",
      start_command:
        "C:\\Users\\me\\Downloads\\skein-agent.exe run --server \"quic://coord.example:7443\" --token \"skein_enroll_once\" --background",
      default_data_dir: "C:\\ProgramData\\Skein\\Agent",
      log_file_hint: "C:\\ProgramData\\Skein\\Agent\\logs\\agent.log",
      stop_command_hint: "skein-agent.exe stop",
      notes: [],
    };
    mocks.nodeAgentExport.mockResolvedValue(exportResult);
    window.localStorage.setItem(
      NETWORK_WIZARD_STORAGE_KEY,
      JSON.stringify({
        mode: "join",
        coordination_url: "quic://coord.example:7443",
        relay_url: "quic://relay.example:7444",
        failover_coordination_urls: "",
        failover_relay_urls: "",
        ca_file: "C:\\ProgramData\\Skein\\ca.crt",
        network_id: "net_00000000000000000000000000000001",
        network_name: "office-net",
        node_name: "workstation",
      }),
    );
    renderPage();

    await user.click(screen.getByRole("button", { name: /生成节点$/ }));
    await user.type(screen.getByPlaceholderText("skein_enroll_..."), "skein_enroll_once");
    await user.click(screen.getByRole("button", { name: "生成 Agent 单文件" }));

    await waitFor(() =>
      expect(mocks.nodeAgentExport).toHaveBeenCalledWith(
        expect.objectContaining({
          network_id: "net_00000000000000000000000000000001",
          node_name: "workstation",
          enrollment_token: "skein_enroll_once",
          ca_file: "C:\\ProgramData\\Skein\\ca.crt",
          output_dir: null,
        }),
      ),
    );
    expect(
      await screen.findByText("C:\\Users\\me\\Downloads\\skein-agent.exe"),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "打开文件夹" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "复制启动命令" })).toBeInTheDocument();
    expect(screen.getByText("从 SSH 主机一键部署")).toBeInTheDocument();
    expect(
      screen.getByText(/当前导出的 Agent 是 windows 平台/),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "部署单文件 Agent" }),
    ).toBeDisabled();

    await user.click(screen.getByRole("button", { name: "打开文件夹" }));
    await waitFor(() =>
      expect(mocks.openInFolder).toHaveBeenCalledWith("C:\\Users\\me\\Downloads"),
    );
    const persisted = window.localStorage.getItem(NETWORK_WIZARD_STORAGE_KEY) ?? "";
    expect(persisted).not.toContain("skein_enroll_once");
  });

  it("keeps the exported command and token when files_only uploads without starting", async () => {
    const user = userEvent.setup();
    const exportResult: NodeAgentExportResult = {
      platform: "linux",
      binary_path: "/tmp/skein-agent",
      source_binary_path: "/usr/bin/skein-agent",
      directory: "/tmp",
      file_name: "skein-agent",
      binary_bytes: 12_345_678,
      binary_sha256: "b".repeat(64),
      network_id: "net_00000000000000000000000000000001",
      node_name: "workstation",
      ca_file: "/etc/skein/ca.crt",
      start_command:
        "/tmp/skein-agent run --server 'quic://coord.example:7443' --token 'skein_enroll_once' --background",
      default_data_dir: "~/.local/share/skein-agent",
      log_file_hint: "~/.local/share/skein-agent/logs/agent.log",
      stop_command_hint: "./skein-agent stop",
      notes: [],
    };
    mocks.nodeAgentExport.mockResolvedValue(exportResult);
    const waitForOperation = vi.fn().mockResolvedValue({
      status: "succeeded",
      result: {
        started: false,
        single_binary: true,
        remote_binary_path: "/home/ops/.local/bin/skein-agent",
      },
    });
    mocks.nodeDeploy.mockResolvedValue({ operation_id: "op_deploy" });
    mocks.state = baseState({ waitForOperation });
    renderPage();

    await user.click(screen.getByRole("button", { name: /生成节点$/ }));
    await user.type(screen.getByPlaceholderText("skein_enroll_..."), "skein_enroll_once");
    await user.click(screen.getByRole("button", { name: "生成 Agent 单文件" }));
    await screen.findByText("/tmp/skein-agent");

    const hostSelect = screen.getByRole("combobox", { name: "SSH 主机" });
    await user.selectOptions(
      hostSelect,
      "host_00000000000000000000000000000001",
    );
    const modeSelect = screen.getByRole("combobox", { name: "安装方式" });
    await user.selectOptions(modeSelect, "files_only");
    expect(screen.getByText(/仅上传单文件，不自动启动 Agent/)).toBeInTheDocument();
    const deployButton = screen.getByRole("button", { name: "部署单文件 Agent" });
    expect(deployButton).toBeEnabled();
    await user.click(deployButton);

    await waitFor(() =>
      expect(mocks.nodeDeploy).toHaveBeenCalledWith(
        expect.objectContaining({
          host_id: "host_00000000000000000000000000000001",
          agent_binary_path: "/tmp/skein-agent",
          service_mode: "files_only",
          single_binary: true,
        }),
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    expect(waitForOperation).toHaveBeenCalledWith("op_deploy", 65_000);
    await waitFor(() =>
      expect(mocks.state.showToast).toHaveBeenCalledWith(
        expect.objectContaining({
          tone: "success",
          title: "单文件 Agent 已上传（尚未启动）",
        }),
      ),
    );
    expect(mocks.state.showToast).not.toHaveBeenCalledWith(
      expect.objectContaining({
        title: "单文件 Agent 已部署并在后台启动",
      }),
    );
    expect(screen.getByText("/tmp/skein-agent")).toBeInTheDocument();
    expect(screen.getByPlaceholderText("skein_enroll_...")).toHaveValue(
      "skein_enroll_once",
    );
    expect(
      screen.getByText(
        "文件已上传到 /home/ops/.local/bin/skein-agent；已保留启动命令与注册令牌，请在目标机手动启动 Agent。",
      ),
    ).toBeInTheDocument();
  });

  it("guides from an empty node list and connects the local node", async () => {
    const user = userEvent.setup();
    mocks.networkConnect.mockResolvedValue({
      result: { id: "op_1" },
      operation_id: "op_1",
    });
    renderPage();

    await user.click(screen.getByRole("button", { name: /连接$/ }));
    expect(screen.getByText("暂无节点数据")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "生成并部署其他节点的 Agent" }),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "连接本机节点" }));
    await waitFor(() =>
      expect(mocks.networkConnect).toHaveBeenCalledWith(
        expect.objectContaining({
          network_id: "net_00000000000000000000000000000001",
          coordination_url: "quic://coord.example:7443",
          node_name: "workstation",
        }),
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    expect(mocks.state.waitForOperation).toHaveBeenCalledWith("op_1", 35_000);
  });

  it("shows a retry empty state when status is unavailable", async () => {
    const user = userEvent.setup();
    const refreshNetwork = vi.fn().mockResolvedValue(undefined);
    mocks.state = baseState({ networkStatus: null, refreshNetwork });
    renderPage();

    expect(screen.getByText("无法获取虚拟局域网状态")).toBeInTheDocument();
    refreshNetwork.mockClear();
    await user.click(screen.getByRole("button", { name: "重试" }));
    await waitFor(() => expect(refreshNetwork).toHaveBeenCalled());
  });
});
