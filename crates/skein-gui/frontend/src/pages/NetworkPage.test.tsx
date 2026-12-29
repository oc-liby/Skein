import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  Host,
  NetworkGroup,
  NetworkServer,
  NetworkServerNode,
  NetworkStatus,
} from "../api/types";
import { I18nProvider } from "../i18n";
import {
  NETWORK_ACTIVE_SERVER_STORAGE_KEY,
  NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
} from "../utils/networkServers";
import { NetworkPage } from "./NetworkPage";

const NETWORK_ID = "net_00000000000000000000000000000001";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  networkServerList: vi.fn(),
  networkServerCreate: vi.fn(),
  networkServerUpdate: vi.fn(),
  networkServerDelete: vi.fn(),
  networkTest: vi.fn(),
  networkServerNodes: vi.fn(),
  networkGroupList: vi.fn(),
  networkGroupDelete: vi.fn(),
  networkTokenCreate: vi.fn(),
  networkConnect: vi.fn(),
  networkDisconnect: vi.fn(),
  networkStatus: vi.fn(),
  networkSetDirectMode: vi.fn(),
}));

vi.mock("../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../api/daemon", () => ({
  daemonApi: {
    networkServerList: mocks.networkServerList,
    networkServerCreate: mocks.networkServerCreate,
    networkServerUpdate: mocks.networkServerUpdate,
    networkServerDelete: mocks.networkServerDelete,
    networkTest: mocks.networkTest,
    networkServerNodes: mocks.networkServerNodes,
    networkGroupList: mocks.networkGroupList,
    networkGroupDelete: mocks.networkGroupDelete,
    networkTokenCreate: mocks.networkTokenCreate,
    networkConnect: mocks.networkConnect,
    networkDisconnect: mocks.networkDisconnect,
    networkStatus: mocks.networkStatus,
    networkSetDirectMode: mocks.networkSetDirectMode,
  },
}));

vi.mock("../api/client", () => ({
  errorMessage: (error: unknown) =>
    error instanceof Error
      ? `[internal] ${error.message}`
      : `[internal] ${String(error)}`,
}));

vi.mock("../utils/clipboard", () => ({
  copyTextToClipboard: vi.fn().mockResolvedValue(true),
}));

function makeServer(overrides: Partial<NetworkServer> = {}): NetworkServer {
  return {
    id: "nsrv_00000000000000000000000000000001",
    name: "office",
    coordination_url: "quic://coord.example:7443",
    relay_url: "quic://relay.example:7444",
    failover_coordination_urls: [],
    failover_relay_urls: [],
    ca_file: "/keys/ca.crt",
    network_id: NETWORK_ID,
    network_name: "office-net",
    admin_url: "https://127.0.0.1:7445",
    admin_cert_file: "/keys/admin.crt",
    admin_key_file: "/keys/admin.key",
    admin_ca_file: "/keys/admin-ca.crt",
    created_at: "2026-12-30T00:00:00Z",
    updated_at: "2026-12-30T00:00:00Z",
    ...overrides,
  };
}

function makeNode(
  overrides: Partial<NetworkServerNode> = {},
): NetworkServerNode {
  return {
    node_id: "node_0000000000000000000000000000000b",
    node_name: "beta",
    online: true,
    virtual_ip: "10.88.0.2",
    ...overrides,
  };
}

function makeStatus(overrides: Partial<NetworkStatus> = {}): NetworkStatus {
  return {
    runtime: "disconnected",
    network_id: NETWORK_ID,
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
    updated_at: "2026-12-30T00:00:00Z",
    seq: 1,
    ...overrides,
  };
}

function makeLocalNode() {
  return {
    network_id: NETWORK_ID,
    node_id: "node_0000000000000000000000000000000a",
    node_name: "desk",
    tenant_id: "default",
    online: false,
    capabilities: [],
    candidates: [],
    updated_at: "2026-12-30T00:00:00Z",
  };
}

function testResult() {
  return {
    ok: true,
    coordination_url: "quic://coord.example:7443",
    network_id: NETWORK_ID,
    network_name: "office-net",
    server_role: "signaling_and_relay",
    server_version: "0.1.0",
    protocol_min: 1,
    protocol_max: 1,
    latency_ms: 12,
    checked_at: "2026-12-30T00:00:00Z",
    note: "",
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
    forwards: [],
    hosts: [],
    eventFeed: [],
    refreshNetwork: vi.fn().mockResolvedValue(undefined),
    waitForOperation: vi.fn().mockResolvedValue({ status: "succeeded" }),
    showToast: vi.fn(),
    navigate: vi.fn(),
    ...overrides,
  };
}

function rememberConnected(server: NetworkServer) {
  window.localStorage.setItem(
    NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
    JSON.stringify([
      {
        id: server.id,
        connected_at: "2026-12-30T00:00:00Z",
        latency_ms: 12,
      },
    ]),
  );
  window.localStorage.setItem(NETWORK_ACTIVE_SERVER_STORAGE_KEY, server.id);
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
  mocks.networkServerList.mockReset().mockResolvedValue({ items: [] });
  mocks.networkServerCreate.mockReset();
  mocks.networkServerUpdate.mockReset();
  mocks.networkServerDelete.mockReset().mockResolvedValue({
    id: "nsrv_00000000000000000000000000000001",
    deleted: true,
  });
  mocks.networkTest.mockReset().mockResolvedValue(testResult());
  mocks.networkServerNodes.mockReset().mockResolvedValue({
    network_id: NETWORK_ID,
    items: [],
  });
  mocks.networkGroupList.mockReset().mockResolvedValue({ items: [] });
  mocks.networkGroupDelete.mockReset().mockResolvedValue({
    group_id: "",
    deleted: true,
  });
  mocks.networkTokenCreate.mockReset().mockResolvedValue({
    token_id: "tok_1",
    token: "skein_enroll_once",
    network_id: NETWORK_ID,
    tenant_id: "default",
    expires_at: "2026-12-30T00:10:00Z",
    max_uses: 1,
  });
  mocks.networkConnect.mockReset();
  mocks.networkDisconnect.mockReset().mockResolvedValue(makeStatus());
  mocks.networkStatus.mockReset().mockResolvedValue(makeStatus());
  mocks.networkSetDirectMode.mockReset().mockResolvedValue(makeStatus());
  mocks.state = baseState();
});

afterEach(cleanup);

describe("NetworkPage servers and nodes", () => {
  it("shows the server list on entry and adds a server after testing it", async () => {
    const user = userEvent.setup();
    const created = makeServer({
      name: "office",
      created_at: "2026-12-30T00:00:00Z",
    });
    mocks.networkServerCreate.mockResolvedValue(created);
    renderPage();

    expect(
      await screen.findByRole("heading", { name: "服务器列表" }),
    ).toBeInTheDocument();
    expect(screen.getByText("还没有服务器")).toBeInTheDocument();
    expect(
      screen.getAllByRole("button", { name: "添加服务器" }).length,
    ).toBeGreaterThan(0);

    await user.click(screen.getAllByRole("button", { name: "添加服务器" })[0]);
    const dialog = screen.getByRole("dialog");
    const form = within(dialog);
    await user.type(
      form.getByPlaceholderText("例如：办公室协调服务器"),
      "office",
    );
    await user.type(
      form.getByPlaceholderText("quic://coordination.example:7443"),
      "quic://coord.example:7443",
    );
    await user.type(
      form.getByPlaceholderText("https://127.0.0.1:7445"),
      "https://127.0.0.1:7445",
    );
    await user.type(
      form.getByPlaceholderText("/path/to/admin.crt"),
      "/keys/admin.crt",
    );
    await user.type(
      form.getByPlaceholderText("/path/to/admin.key"),
      "/keys/admin.key",
    );
    await user.type(
      form.getByPlaceholderText("/path/to/admin-ca.crt"),
      "/keys/admin-ca.crt",
    );

    await user.click(form.getByRole("button", { name: "测试服务器" }));
    await waitFor(() =>
      expect(mocks.networkTest).toHaveBeenCalledWith(
        expect.objectContaining({
          coordination_url: "quic://coord.example:7443",
          network_id: null,
        }),
      ),
    );
    await waitFor(() =>
      expect(form.getByDisplayValue(NETWORK_ID)).toBeInTheDocument(),
    );
    expect(form.getByText(/服务器连通/)).toBeInTheDocument();

    await user.click(form.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(mocks.networkServerCreate).toHaveBeenCalledWith(
        expect.objectContaining({
          name: "office",
          coordination_url: "quic://coord.example:7443",
          network_id: NETWORK_ID,
          network_name: "office-net",
          admin_cert_file: "/keys/admin.crt",
          admin_key_file: "/keys/admin.key",
          admin_ca_file: "/keys/admin-ca.crt",
        }),
      ),
    );
    expect(await screen.findByText("office")).toBeInTheDocument();
    const persisted = JSON.stringify(window.localStorage);
    expect(persisted).not.toContain("/keys/admin.key");
    expect(persisted).not.toContain("skein_enroll_once");
  });

  it("connects a server to load the directory without enrolling or creating a TUN", async () => {
    const user = userEvent.setup();
    const server = makeServer();
    const beta = makeNode();
    const gamma = makeNode({
      node_id: "node_0000000000000000000000000000000c",
      node_name: "gamma",
      online: false,
      virtual_ip: "10.88.0.3",
    });
    mocks.networkServerList.mockResolvedValue({ items: [server] });
    mocks.networkServerNodes.mockResolvedValue({
      network_id: NETWORK_ID,
      items: [beta, gamma],
    });
    renderPage();

    expect(await screen.findByText("office")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "连接" }));

    await waitFor(() =>
      expect(mocks.networkTest).toHaveBeenCalledWith(
        expect.objectContaining({
          coordination_url: "quic://coord.example:7443",
          relay_url: "quic://relay.example:7444",
          network_id: NETWORK_ID,
        }),
      ),
    );
    await waitFor(() =>
      expect(mocks.networkServerNodes).toHaveBeenCalledWith(
        expect.objectContaining({
          server_url: "https://127.0.0.1:7445",
          admin_cert_file: "/keys/admin.crt",
          admin_key_file: "/keys/admin.key",
          admin_ca_file: "/keys/admin-ca.crt",
          network_id: NETWORK_ID,
        }),
      ),
    );
    expect(await screen.findByText("beta")).toBeInTheDocument();
    expect(screen.getByText("gamma")).toBeInTheDocument();
    expect(mocks.networkConnect).not.toHaveBeenCalled();
    expect(mocks.networkDisconnect).not.toHaveBeenCalled();
    expect(mocks.networkTokenCreate).not.toHaveBeenCalled();
    expect(
      window.localStorage.getItem(NETWORK_CONNECTED_SERVERS_STORAGE_KEY),
    ).toContain(server.id);
    expect(
      window.localStorage.getItem(NETWORK_ACTIVE_SERVER_STORAGE_KEY),
    ).toBe(server.id);

    await user.click(screen.getByRole("button", { name: "断开" }));
    await waitFor(() =>
      expect(
        window.localStorage.getItem(NETWORK_CONNECTED_SERVERS_STORAGE_KEY),
      ).not.toContain(server.id),
    );
    expect(screen.queryByText("beta")).not.toBeInTheDocument();
    expect(mocks.networkDisconnect).not.toHaveBeenCalled();
  });

  it("multi-selects directory nodes and forms a mesh only after confirmation", async () => {
    const user = userEvent.setup();
    const server = makeServer();
    const localNode = makeLocalNode();
    const beta = makeNode();
    const gamma = makeNode({
      node_id: "node_0000000000000000000000000000000c",
      node_name: "gamma",
      virtual_ip: "10.88.0.3",
    });
    const savedGroup: NetworkGroup = {
      id: "ngrp_00000000000000000000000000000001",
      network_id: NETWORK_ID,
      name: "saved-mesh",
      node_ids: [beta.node_id],
      all_nodes: false,
      revision: 1,
      created_at: "2026-12-30T00:00:00Z",
      updated_at: "2026-12-30T00:00:00Z",
    };
    rememberConnected(server);
    mocks.networkServerList.mockResolvedValue({ items: [server] });
    mocks.networkServerNodes.mockResolvedValue({
      network_id: NETWORK_ID,
      items: [beta, gamma],
    });
    mocks.networkGroupList.mockResolvedValue({ items: [savedGroup] });
    mocks.networkConnect.mockResolvedValue({
      result: { id: "op_mesh" },
      operation_id: "op_mesh",
    });
    mocks.state = baseState({
      networkStatus: makeStatus({
        local_node: localNode,
        nodes: [localNode],
      }),
    });
    renderPage();

    expect(await screen.findByText("beta")).toBeInTheDocument();
    expect(screen.getByText("saved-mesh")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "套用" }));
    expect(
      screen.getByRole("checkbox", { name: "选择节点 beta" }),
    ).toBeChecked();
    await user.click(
      screen.getByRole("checkbox", { name: "选择节点 gamma" }),
    );
    const groupInput = screen.getByPlaceholderText("office-mesh");
    await user.clear(groupInput);
    await user.type(groupInput, "team-mesh");
    await user.click(screen.getByRole("button", { name: "确认组建小网" }));

    await waitFor(() =>
      expect(mocks.networkConnect).toHaveBeenCalledWith(
        expect.objectContaining({
          selected_node_ids: [beta.node_id, gamma.node_id],
          network_group: "team-mesh",
          server_url: "https://127.0.0.1:7445",
          admin_cert_file: "/keys/admin.crt",
          admin_key_file: "/keys/admin.key",
          admin_ca_file: "/keys/admin-ca.crt",
          enable_tun: true,
        }),
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    expect(mocks.state.waitForOperation).toHaveBeenCalledWith(
      "op_mesh",
      35_000,
    );
    expect(mocks.networkTokenCreate).not.toHaveBeenCalled();
    expect(mocks.state.refreshNetwork).toHaveBeenCalled();
  });

  it("opens a node context menu, forms a one-node mesh for P2P, and links to tunneling", async () => {
    const user = userEvent.setup();
    const server = makeServer();
    const localNode = makeLocalNode();
    const beta = makeNode();
    const gamma = makeNode({
      node_id: "node_0000000000000000000000000000000c",
      node_name: "gamma",
      online: false,
      virtual_ip: "10.88.0.3",
    });
    const connectedStatus = makeStatus({
      runtime: "connected",
      local_node: localNode,
      nodes: [
        localNode,
        {
          ...localNode,
          node_id: beta.node_id,
          node_name: beta.node_name,
          virtual_ip: beta.virtual_ip,
          online: true,
        },
      ],
      peers: [
        {
          network_id: NETWORK_ID,
          node_id: beta.node_id,
          virtual_ip: beta.virtual_ip,
          online: true,
          path: "direct",
          candidate_addrs: [],
          metrics: {},
          updated_at: "2026-12-30T00:00:00Z",
        },
      ],
      summary: {
        total_nodes: 2,
        online_nodes: 2,
        direct_peers: 1,
        relayed_peers: 0,
        unreachable_peers: 0,
        connecting_peers: 0,
      },
    });
    rememberConnected(server);
    mocks.networkServerList.mockResolvedValue({ items: [server] });
    mocks.networkServerNodes.mockResolvedValue({
      network_id: NETWORK_ID,
      items: [beta, gamma],
    });
    mocks.networkConnect.mockResolvedValue({
      result: { id: "op_p2p" },
      operation_id: "op_p2p",
    });
    mocks.networkStatus
      .mockResolvedValueOnce(makeStatus({ local_node: localNode }))
      .mockResolvedValue(connectedStatus);
    mocks.state = baseState({
      networkStatus: makeStatus({ local_node: localNode }),
    });
    renderPage();

    expect(await screen.findByText("beta")).toBeInTheDocument();

    fireEvent.contextMenu(
      screen.getByText("gamma").closest("tr") as HTMLElement,
    );
    expect(
      screen.getByRole("menuitem", { name: "尝试开启 P2P" }),
    ).toBeDisabled();
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() =>
      expect(screen.queryByRole("menuitem")).not.toBeInTheDocument(),
    );

    fireEvent.contextMenu(
      screen.getByText("beta").closest("tr") as HTMLElement,
    );
    const item = screen.getByRole("menuitem", { name: "尝试开启 P2P" });
    expect(item).toBeEnabled();
    fireEvent.click(item);

    await waitFor(() =>
      expect(mocks.networkConnect).toHaveBeenCalledWith(
        expect.objectContaining({
          selected_node_ids: [beta.node_id],
          network_group: null,
          server_url: "https://127.0.0.1:7445",
          admin_key_file: "/keys/admin.key",
        }),
        expect.objectContaining({ idempotency_key: expect.any(String) }),
      ),
    );
    const params = await screen.findByRole("region", { name: "连接参数" });
    const paramsQueries = within(params);
    expect(paramsQueries.getByText("beta")).toBeInTheDocument();
    expect(paramsQueries.getByText(beta.node_id)).toBeInTheDocument();
    expect(paramsQueries.getByText("10.88.0.2")).toBeInTheDocument();
    expect(paramsQueries.getAllByText("直连").length).toBeGreaterThan(0);
    expect(paramsQueries.queryByText(/quic:\/\//)).not.toBeInTheDocument();
    expect(mocks.networkTokenCreate).not.toHaveBeenCalled();

    await user.click(
      paramsQueries.getByRole("button", { name: /前往 P2P 内网穿透/ }),
    );
    expect(mocks.state.navigate).toHaveBeenCalledWith(
      "forward",
      `forward:node:${beta.node_id}`,
    );
  });

  it("opens one-click relay server deployment from the server page", async () => {
    const user = userEvent.setup();
    const host = {
      id: "host_00000000000000000000000000000001",
      name: "edge",
      username: "ops",
      hostname: "203.0.113.10",
      port: 22,
    } as Host;
    mocks.state = baseState({ hosts: [host] });
    renderPage();

    await user.click(
      screen.getByRole("button", { name: "从 SSH 主机一键部署" }),
    );
    expect(
      await screen.findByRole("heading", { name: "一键部署中继服务器" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("combobox", { name: "目标 SSH 主机" }),
    ).toBeInTheDocument();
  });
});
