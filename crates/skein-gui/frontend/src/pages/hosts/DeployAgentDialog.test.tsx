import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ForwardView,
  Host,
  NetworkServer,
  NetworkStatus,
  NetworkTestResult,
} from "../../api/types";
import { I18nProvider } from "../../i18n";
import {
  NETWORK_ACTIVE_SERVER_STORAGE_KEY,
  NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
} from "../../utils/networkServers";
import { DeployAgentDialog } from "./DeployAgentDialog";

const NETWORK_ID_A = "net_00000000000000000000000000000001";
const NETWORK_ID_B = "net_00000000000000000000000000000002";
const TOKEN = "skein_enroll_secret_token_value";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  networkServerList: vi.fn(),
  networkTest: vi.fn(),
  networkTokenCreate: vi.fn(),
  nodeAgentExport: vi.fn(),
  nodeDeploy: vi.fn(),
  networkServerNodes: vi.fn(),
  networkStatus: vi.fn(),
}));

vi.mock("../../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../../api/daemon", () => ({
  daemonApi: {
    networkServerList: mocks.networkServerList,
    networkTest: mocks.networkTest,
    networkTokenCreate: mocks.networkTokenCreate,
    nodeAgentExport: mocks.nodeAgentExport,
    nodeDeploy: mocks.nodeDeploy,
    networkServerNodes: mocks.networkServerNodes,
    networkStatus: mocks.networkStatus,
  },
}));

vi.mock("../../api/client", () => ({
  errorMessage: (error: unknown) =>
    error instanceof Error ? error.message : String(error),
}));

function makeServer(overrides: Partial<NetworkServer> = {}): NetworkServer {
  return {
    id: "nsrv_00000000000000000000000000000001",
    name: "office",
    coordination_url: "quic://coord-a.secret.example:7443",
    relay_url: "quic://relay-a.secret.example:7444",
    failover_coordination_urls: [],
    failover_relay_urls: [],
    ca_file: "/keys/ca.crt",
    network_id: NETWORK_ID_A,
    network_name: "Office",
    admin_url: "https://127.0.0.1:7445",
    admin_cert_file: "/keys/admin.crt",
    admin_key_file: "/keys/admin.key",
    admin_ca_file: "/keys/admin-ca.crt",
    created_at: "2026-12-30T00:00:00Z",
    updated_at: "2026-12-30T00:00:00Z",
    ...overrides,
  };
}

function makeHost(): Host {
  return {
    id: "host_00000000000000000000000000000001",
    name: "prod",
    username: "ops",
    hostname: "10.0.0.5",
    port: 22,
  } as Host;
}

function makeTestResult(server: NetworkServer): NetworkTestResult {
  return {
    ok: true,
    coordination_url: server.coordination_url,
    relay_url: server.relay_url,
    network_id: server.network_id ?? NETWORK_ID_A,
    network_name: server.network_name ?? "Office",
    server_role: "signaling_and_relay",
    server_version: "0.1.0",
    protocol_min: 1,
    protocol_max: 1,
    latency_ms: 12,
    checked_at: "2026-12-30T00:00:00Z",
    note: "",
  };
}

function makeStatus(peerPath: "direct" | "relayed" = "direct"): NetworkStatus {
  return {
    runtime: "connected",
    network_id: NETWORK_ID_B,
    network_name: "Lab",
    server: {
      coordination_url: "quic://coord-b.secret.example:7443",
      relay_url: "quic://relay-b.secret.example:7444",
    },
    virtual_interface: { present: true, up: true, routes_installed: true },
    peers: [
      {
        network_id: NETWORK_ID_B,
        node_id: "node_0000000000000000000000000000000b",
        virtual_ip: "10.88.0.2",
        online: true,
        path: peerPath,
        candidate_addrs: [],
        metrics: {},
        updated_at: "2026-12-30T00:00:00Z",
      },
    ],
    nodes: [],
    service_proxies: [],
    summary: {
      total_nodes: 1,
      online_nodes: 1,
      direct_peers: peerPath === "direct" ? 1 : 0,
      relayed_peers: peerPath === "relayed" ? 1 : 0,
      unreachable_peers: 0,
      connecting_peers: 0,
    },
    updated_at: "2026-12-30T00:00:00Z",
    seq: 1,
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
    forwards: [] as ForwardView[],
    waitForOperation: vi.fn().mockResolvedValue({
      status: "succeeded",
      result: {
        started: true,
        single_binary: true,
        remote_binary_path: "/home/ops/.local/bin/skein-agent",
      },
    }),
    refreshNetwork: vi.fn().mockResolvedValue(undefined),
    showToast: vi.fn(),
    navigate: vi.fn(),
    ...overrides,
  };
}

function renderDialog(
  host: Host | null,
  onClose = vi.fn(),
) {
  return render(
    <I18nProvider>
      <DeployAgentDialog
        initialHost={host}
        hosts={host ? [host] : []}
        onClose={onClose}
      />
    </I18nProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.networkServerList.mockReset().mockResolvedValue({ items: [] });
  mocks.networkTest.mockReset().mockResolvedValue(makeTestResult(makeServer()));
  mocks.networkTokenCreate.mockReset();
  mocks.nodeAgentExport.mockReset();
  mocks.nodeDeploy.mockReset();
  mocks.networkServerNodes.mockReset();
  mocks.networkStatus.mockReset();
  mocks.state = baseState();
});

afterEach(cleanup);

describe("DeployAgentDialog", () => {
  it("disables deployment and guides to Virtual LAN when no server is connected", async () => {
    const user = userEvent.setup();
    const server = makeServer();
    const host = makeHost();
    const onClose = vi.fn();
    mocks.networkServerList.mockResolvedValue({ items: [server] });
    renderDialog(host, onClose);

    expect(
      await screen.findByText("尚未连接虚拟局域网服务器"),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "一键部署并启动" }),
    ).toBeDisabled();
    const forceInstall = screen.getByRole("checkbox", {
      name: "覆盖远端已有 Agent",
    });
    expect(forceInstall.closest("details")).toBeNull();
    expect(forceInstall).toBeEnabled();
    await user.click(screen.getByRole("button", { name: "前往虚拟局域网" }));
    expect(onClose).toHaveBeenCalled();
    expect(mocks.state.navigate).toHaveBeenCalledWith("network");
    expect(mocks.networkTokenCreate).not.toHaveBeenCalled();
  });

  it("deploys with the selected connected server and returns connection parameters without endpoints or token", async () => {
    const user = userEvent.setup();
    const serverA = makeServer();
    const serverB = makeServer({
      id: "nsrv_00000000000000000000000000000002",
      name: "lab",
      coordination_url: "quic://coord-b.secret.example:7443",
      relay_url: "quic://relay-b.secret.example:7444",
      network_id: NETWORK_ID_B,
      network_name: "Lab",
      admin_url: "https://127.0.0.1:8445",
      admin_cert_file: "/keys-b/admin.crt",
      admin_key_file: "/keys-b/admin.key",
      admin_ca_file: "/keys-b/admin-ca.crt",
      ca_file: "/keys-b/ca.crt",
    });
    const host = makeHost();
    const nodeId = "node_0000000000000000000000000000000b";
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: serverA.id, connected_at: "2026-12-30T00:00:00Z" },
        { id: serverB.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    window.localStorage.setItem(NETWORK_ACTIVE_SERVER_STORAGE_KEY, serverA.id);
    mocks.networkServerList.mockResolvedValue({
      items: [serverA, serverB],
    });
    mocks.networkTokenCreate.mockResolvedValue({
      token_id: "tok_1",
      token: TOKEN,
      network_id: NETWORK_ID_B,
      tenant_id: "default",
      expires_at: "2026-12-30T00:10:00Z",
      max_uses: 1,
    });
    mocks.nodeAgentExport.mockResolvedValue({
      platform: "linux",
      binary_path: "/tmp/skein-agent",
      source_binary_path: "/usr/bin/skein-agent",
      directory: "/tmp",
      file_name: "skein-agent",
      binary_bytes: 12_345_678,
      binary_sha256: "b".repeat(64),
      network_id: NETWORK_ID_B,
      node_name: "prod",
      ca_file: "/keys-b/ca.crt",
      start_command: `/tmp/skein-agent run --token '${TOKEN}'`,
      default_data_dir: "~/.local/share/skein-agent",
      log_file_hint: "/home/ops/.local/share/skein-agent/logs/agent.log",
      stop_command_hint: "skein-agent stop",
      notes: [],
    });
    mocks.nodeDeploy.mockResolvedValue({
      operation_id: "op_deploy",
      result: { id: "op_deploy" },
    });
    mocks.networkServerNodes.mockResolvedValue({
      network_id: NETWORK_ID_B,
      items: [
        {
          node_id: nodeId,
          node_name: "prod",
          online: true,
          virtual_ip: "10.88.0.2",
        },
      ],
    });
    mocks.networkStatus.mockResolvedValue(makeStatus("direct"));
    mocks.state = baseState({
      forwards: [
        {
          id: "fwd_1",
          node_id: nodeId,
          bind_address: "127.0.0.1",
          local_port: 18080,
          status: "active",
        } as ForwardView,
      ],
    });
    renderDialog(host);

    const serverSelect = await screen.findByRole("combobox", {
      name: "部署到哪个服务器",
    });
    await user.selectOptions(serverSelect, serverB.id);
    const submit = screen.getByRole("button", {
      name: "一键部署并启动",
    });
    await waitFor(() =>
      expect(mocks.networkTest).toHaveBeenLastCalledWith(
        expect.objectContaining({
          coordination_url: serverB.coordination_url,
          relay_url: serverB.relay_url,
          ca_file: serverB.ca_file,
          network_id: NETWORK_ID_B,
        }),
      ),
    );
    await waitFor(() =>
      expect(mocks.networkServerNodes).toHaveBeenCalledWith(
        expect.objectContaining({
          server_url: serverB.admin_url,
          admin_cert_file: serverB.admin_cert_file,
          admin_key_file: serverB.admin_key_file,
          admin_ca_file: serverB.admin_ca_file,
          network_id: NETWORK_ID_B,
        }),
      ),
    );
    expect(await screen.findByText("服务器已连接")).toBeInTheDocument();
    expect(submit).toBeEnabled();
    expect(screen.getByPlaceholderText("office-node")).toHaveValue("prod");
    const forceInstall = screen.getByRole("checkbox", {
      name: "覆盖远端已有 Agent",
    });
    expect(forceInstall.closest("details")).toBeNull();
    expect(forceInstall).toBeEnabled();
    expect(forceInstall).not.toBeChecked();
    await user.click(forceInstall);
    await user.click(submit);

    await waitFor(() =>
      expect(mocks.networkTokenCreate).toHaveBeenCalledWith(
        expect.objectContaining({
          server_url: "https://127.0.0.1:8445",
          admin_cert_file: "/keys-b/admin.crt",
          admin_key_file: "/keys-b/admin.key",
          admin_ca_file: "/keys-b/admin-ca.crt",
          network_id: NETWORK_ID_B,
          node_name: "prod",
        }),
      ),
    );
    await waitFor(() =>
      expect(mocks.nodeAgentExport).toHaveBeenCalledWith(
        expect.objectContaining({
          network_id: NETWORK_ID_B,
          node_name: "prod",
          coordination_url: "quic://coord-b.secret.example:7443",
          relay_url: "quic://relay-b.secret.example:7444",
          enrollment_token: TOKEN,
          ca_file: "/keys-b/ca.crt",
          platform: "linux",
          agent_binary_path: null,
        }),
      ),
    );
    await waitFor(() =>
      expect(mocks.nodeDeploy).toHaveBeenCalledWith(
        expect.objectContaining({
          host_id: host.id,
          network_id: NETWORK_ID_B,
          node_name: "prod",
          coordination_url: "quic://coord-b.secret.example:7443",
          relay_url: "quic://relay-b.secret.example:7444",
          enrollment_token: TOKEN,
          agent_binary_path: "/tmp/skein-agent",
          single_binary: true,
          service_mode: "user_process",
          force_install: true,
        }),
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );

    const params = await screen.findByRole("region", { name: "连接参数" });
    const paramsQueries = within(params);
    expect(paramsQueries.getByText("prod")).toBeInTheDocument();
    expect(paramsQueries.getByText(nodeId)).toBeInTheDocument();
    expect(paramsQueries.getByText("10.88.0.2")).toBeInTheDocument();
    expect(paramsQueries.getByText("在线")).toBeInTheDocument();
    expect(paramsQueries.getAllByText("直连").length).toBeGreaterThan(0);
    expect(paramsQueries.getByText("127.0.0.1:18080")).toBeInTheDocument();
    expect(paramsQueries.queryByText(/coord-b\.secret/)).not.toBeInTheDocument();
    expect(paramsQueries.queryByText(/relay-b\.secret/)).not.toBeInTheDocument();
    expect(document.body.textContent ?? "").not.toContain(TOKEN);
    expect(JSON.stringify(window.localStorage)).not.toContain(TOKEN);

    const detailsSummary = screen.getByText("部署详情与引导参数");
    const details = detailsSummary.closest("details");
    expect(details?.open).toBe(false);
    expect(details?.textContent ?? "").toContain(
      "quic://coord-b.secret.example:7443",
    );
    expect(details?.textContent ?? "").toContain(
      "quic://relay-b.secret.example:7444",
    );
    expect(mocks.state.showToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Agent 已部署并启动" }),
    );
  });

  it("stops before SSH deployment when the exported binary platform is not Linux", async () => {
    const user = userEvent.setup();
    const server = makeServer();
    const host = makeHost();
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: server.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    window.localStorage.setItem(NETWORK_ACTIVE_SERVER_STORAGE_KEY, server.id);
    mocks.networkServerList.mockResolvedValue({ items: [server] });
    mocks.networkTokenCreate.mockResolvedValue({
      token_id: "tok_1",
      token: TOKEN,
      network_id: NETWORK_ID_A,
      tenant_id: "default",
      expires_at: "2026-12-30T00:10:00Z",
      max_uses: 1,
    });
    mocks.nodeAgentExport.mockResolvedValue({
      platform: "windows",
      binary_path: "C:\\skein-agent.exe",
      source_binary_path: "C:\\skein-agent.exe",
      directory: "C:\\Downloads",
      file_name: "skein-agent.exe",
      binary_bytes: 100,
      binary_sha256: "c".repeat(64),
      network_id: NETWORK_ID_A,
      node_name: "prod",
      ca_file: "/keys/ca.crt",
      start_command: `skein-agent.exe run --token '${TOKEN}'`,
      default_data_dir: "C:\\ProgramData\\Skein\\Agent",
      log_file_hint: "C:\\ProgramData\\Skein\\Agent\\logs\\agent.log",
      stop_command_hint: "skein-agent.exe stop",
      notes: [],
    });
    renderDialog(host);

    await screen.findByRole("combobox", { name: "部署到哪个服务器" });
    const submit = screen.getByRole("button", {
      name: "一键部署并启动",
    });
    await waitFor(() => expect(submit).toBeEnabled());
    await user.click(
      submit,
    );

    expect(
      await screen.findByText(
        "当前导出的 Agent 为 windows 平台，SSH 单文件部署仅支持 Linux 目标。请在高级选项指定 Linux skein-agent 后重试。",
      ),
    ).toBeInTheDocument();
    expect(mocks.nodeDeploy).not.toHaveBeenCalled();
    expect(screen.queryByRole("region", { name: "连接参数" })).not.toBeInTheDocument();
    expect(document.body.textContent ?? "").not.toContain(TOKEN);
  });

  it("reports a missing bundled Linux agent and retries with a manually selected path", async () => {
    const user = userEvent.setup();
    const server = makeServer();
    const host = makeHost();
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: server.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    window.localStorage.setItem(NETWORK_ACTIVE_SERVER_STORAGE_KEY, server.id);
    mocks.networkServerList.mockResolvedValue({ items: [server] });
    mocks.networkTokenCreate.mockResolvedValue({
      token_id: "tok_1",
      token: TOKEN,
      network_id: NETWORK_ID_A,
      tenant_id: "default",
      expires_at: "2026-12-30T00:10:00Z",
      max_uses: 1,
    });
    mocks.nodeAgentExport
      .mockRejectedValueOnce(
        new Error(
          "cannot locate a linux Agent binary; pass agent_binary_path or set SKEIN_AGENT_BIN",
        ),
      )
      .mockResolvedValueOnce({
        platform: "linux",
        binary_path: "/tmp/exports/skein-agent",
        source_binary_path: "/opt/skein-agent-linux",
        directory: "/tmp/exports",
        file_name: "skein-agent",
        binary_bytes: 12_345_678,
        binary_sha256: "d".repeat(64),
        network_id: NETWORK_ID_A,
        node_name: "prod",
        ca_file: "/keys/ca.crt",
        start_command: "/tmp/exports/skein-agent run",
        default_data_dir: "~/.local/share/skein-agent",
        log_file_hint: "~/.local/share/skein-agent/logs/agent.log",
        stop_command_hint: "./skein-agent stop",
        notes: [],
      });
    mocks.nodeDeploy.mockResolvedValue({
      operation_id: "op_deploy",
      result: { id: "op_deploy" },
    });
    mocks.networkServerNodes.mockResolvedValue({
      network_id: NETWORK_ID_A,
      items: [
        {
          node_id: "node_0000000000000000000000000000000a",
          node_name: "prod",
          online: true,
          virtual_ip: "10.88.0.2",
        },
      ],
    });
    mocks.networkStatus.mockResolvedValue(makeStatus("direct"));
    renderDialog(host);

    await screen.findByRole("combobox", { name: "部署到哪个服务器" });
    const submit = screen.getByRole("button", {
      name: "一键部署并启动",
    });
    await waitFor(() => expect(submit).toBeEnabled());
    await user.click(
      submit,
    );
    expect(
      await screen.findByText(/cannot locate a linux Agent binary/),
    ).toBeInTheDocument();
    expect(mocks.nodeDeploy).not.toHaveBeenCalled();

    await user.click(screen.getByText("高级选项"));
    await user.type(
      screen.getByPlaceholderText("skein-agent"),
      "/opt/skein-agent-linux",
    );
    await user.click(submit);

    await waitFor(() =>
      expect(mocks.nodeAgentExport).toHaveBeenLastCalledWith(
        expect.objectContaining({
          platform: "linux",
          agent_binary_path: "/opt/skein-agent-linux",
        }),
      ),
    );
    await waitFor(() => expect(mocks.nodeDeploy).toHaveBeenCalled());
    expect(
      await screen.findByRole("region", { name: "连接参数" }),
    ).toBeInTheDocument();
  });

  it("keeps deployment disabled while server connectivity is being checked", async () => {
    const server = makeServer();
    const host = makeHost();
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: server.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    mocks.networkServerList.mockResolvedValue({ items: [server] });
    mocks.networkTest.mockImplementation(
      () => new Promise<NetworkTestResult>(() => {}),
    );
    renderDialog(host);

    expect(
      await screen.findByText("正在检查服务器连接…"),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "一键部署并启动" }),
    ).toBeDisabled();
    expect(mocks.networkTokenCreate).not.toHaveBeenCalled();
  });

  it("blocks deployment when a localStorage server connection is stale", async () => {
    const server = makeServer();
    const host = makeHost();
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: server.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    mocks.networkServerList.mockResolvedValue({ items: [server] });
    mocks.networkTest.mockRejectedValue(
      new Error("coordination server offline"),
    );
    renderDialog(host);

    expect(await screen.findByText("服务器未连接")).toBeInTheDocument();
    expect(
      screen.getByText(/coordination server offline/),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "一键部署并启动" }),
    ).toBeDisabled();
    expect(mocks.networkServerNodes).not.toHaveBeenCalled();
    expect(mocks.networkTokenCreate).not.toHaveBeenCalled();
  });
});
