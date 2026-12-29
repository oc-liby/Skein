import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Host, NetworkServer } from "../../api/types";
import { I18nProvider } from "../../i18n";
import { NETWORK_CONNECTED_SERVERS_STORAGE_KEY } from "../../utils/networkServers";
import { HostsPage } from "./HostsPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  hostList: vi.fn(),
  networkServerList: vi.fn(),
  networkTest: vi.fn(),
  networkServerNodes: vi.fn(),
}));

vi.mock("../../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../../api/daemon", () => ({
  daemonApi: {
    hostList: mocks.hostList,
    networkServerList: mocks.networkServerList,
    networkTest: mocks.networkTest,
    networkServerNodes: mocks.networkServerNodes,
    hostDelete: vi.fn(),
    groupDelete: vi.fn(),
    hostCreate: vi.fn(),
    hostUpdate: vi.fn(),
    hostTestConnection: vi.fn(),
    credentialImport: vi.fn(),
    credentialDelete: vi.fn(),
    sessionOpen: vi.fn(),
    groupCreate: vi.fn(),
    groupUpdate: vi.fn(),
    hostExport: vi.fn(),
    hostImport: vi.fn(),
  },
}));

const sampleHost = {
  id: "host_1",
  name: "Prod",
  username: "deploy",
  hostname: "prod.example.com",
  port: 22,
  group: null,
  tags: [],
  revision: 1,
} as unknown as Host;

const sampleServer: NetworkServer = {
  id: "nsrv_00000000000000000000000000000001",
  name: "office",
  coordination_url: "quic://coord.example:7443",
  relay_url: "quic://relay.example:7444",
  failover_coordination_urls: [],
  failover_relay_urls: [],
  ca_file: "/keys/ca.crt",
  network_id: "net_00000000000000000000000000000001",
  network_name: "Office",
  admin_url: "https://127.0.0.1:7445",
  admin_cert_file: "/keys/admin.crt",
  admin_key_file: "/keys/admin.key",
  admin_ca_file: "/keys/admin-ca.crt",
  created_at: "2026-12-30T00:00:00Z",
  updated_at: "2026-12-30T00:00:00Z",
};

function baseStore(overrides: Record<string, unknown> = {}) {
  return {
    hosts: [] as Host[],
    groups: [],
    credentials: [],
    operations: [],
    sessions: [],
    dataRevision: 0,
    intent: null,
    clearIntent: vi.fn(),
    bridgeStatus: {
      daemon_connected: true,
      event_stream_connected: true,
      state: "connected",
      endpoint: "pipe",
      data_dir: "data",
      reconnect_attempts: 0,
      last_event_seq: 0,
    },
    refreshHosts: vi.fn().mockResolvedValue(undefined),
    refreshGroups: vi.fn().mockResolvedValue(undefined),
    refreshCredentials: vi.fn().mockResolvedValue(undefined),
    upsertHost: vi.fn(),
    upsertOperation: vi.fn(),
    waitForOperation: vi.fn().mockResolvedValue(null),
    openHostSession: vi.fn().mockResolvedValue(true),
    navigate: vi.fn(),
    showToast: vi.fn(),
    ...overrides,
  };
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.hostList.mockReset();
  mocks.networkServerList.mockReset().mockResolvedValue({ items: [] });
  mocks.networkTest.mockReset().mockResolvedValue({
    ok: true,
    coordination_url: sampleServer.coordination_url,
    relay_url: sampleServer.relay_url,
    network_id: sampleServer.network_id,
    network_name: sampleServer.network_name,
    server_role: "signaling_and_relay",
    server_version: "0.1.0",
    protocol_min: 1,
    protocol_max: 1,
    latency_ms: 12,
    checked_at: "2026-12-30T00:00:00Z",
    note: "",
  });
  mocks.networkServerNodes.mockReset().mockResolvedValue({
    network_id: sampleServer.network_id,
    items: [],
  });
  mocks.state = baseStore();
});

afterEach(cleanup);

describe("HostsPage", () => {
  it("renders host cards with connect action and keeps management collapsed", async () => {
    const user = userEvent.setup();
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: sampleServer.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    mocks.networkServerList.mockResolvedValue({ items: [sampleServer] });
    mocks.hostList.mockResolvedValue({
      items: [sampleHost],
      total: 1,
      limit: 200,
      offset: 0,
    });
    mocks.state = baseStore({ hosts: [sampleHost] });

    render(
      <I18nProvider>
        <HostsPage />
      </I18nProvider>,
    );

    expect(await screen.findByText("Prod")).toBeInTheDocument();
    expect(screen.getByText("deploy@prod.example.com:22")).toBeInTheDocument();
    expect(screen.getByText("未测试")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "连接" })).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "一键部署 Agent" }),
    ).toBeInTheDocument();
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: "一键部署 Agent" }),
      ).toBeEnabled(),
    );
    expect(
      screen.queryByText("分组、标签与导入导出"),
    ).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "管理" }));
    expect(screen.getByText("分组、标签与导入导出")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "导入" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "导出" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "更多操作" }));
    for (const label of [
      "编辑",
      "复制地址",
      "测试连接",
      "一键部署 Agent",
      "一键部署中继服务器",
      "文件传输",
      "删除",
    ]) {
      expect(
        screen.getByRole("menuitem", { name: label }),
      ).toBeInTheDocument();
    }

    await user.click(
      screen.getByRole("menuitem", { name: "一键部署 Agent" }),
    );
    expect(
      await screen.findByRole("heading", { name: "一键部署 Agent" }),
    ).toBeInTheDocument();
    const deployDialog = screen.getByRole("dialog");
    await user.click(
      within(deployDialog).getByRole("button", { name: "关闭" }),
    );

    await user.click(screen.getByRole("button", { name: "更多操作" }));
    await user.click(
      screen.getByRole("menuitem", { name: "一键部署中继服务器" }),
    );
    expect(
      await screen.findByRole("heading", { name: "一键部署中继服务器" }),
    ).toBeInTheDocument();
    const serverDialog = screen.getByRole("dialog");
    await user.click(
      within(serverDialog).getByRole("button", { name: "取消" }),
    );

    await user.click(screen.getByRole("button", { name: "连接" }));
    expect(mocks.state.openHostSession).toHaveBeenCalledWith(sampleHost);
  });

  it("shows an empty-state guide that opens the three-step wizard", async () => {
    const user = userEvent.setup();
    mocks.hostList.mockResolvedValue({
      items: [],
      total: 0,
      limit: 200,
      offset: 0,
    });
    mocks.state = baseStore();

    render(
      <I18nProvider>
        <HostsPage />
      </I18nProvider>,
    );

    expect(await screen.findByText("还没有 SSH 主机")).toBeInTheDocument();
    const newButtons = screen.getAllByRole("button", {
      name: "新建 SSH 连接",
    });
    await user.click(newButtons[newButtons.length - 1]);

    expect(
      screen.getByRole("heading", { name: "新建 SSH 连接" }),
    ).toBeInTheDocument();
    expect(screen.getByText("连接到哪台服务器？")).toBeInTheDocument();
  });

  it("disables deploy Agent actions and explains how to connect a server", async () => {
    const user = userEvent.setup();
    mocks.hostList.mockResolvedValue({
      items: [sampleHost],
      total: 1,
      limit: 200,
      offset: 0,
    });
    mocks.state = baseStore({ hosts: [sampleHost] });

    render(
      <I18nProvider>
        <HostsPage />
      </I18nProvider>,
    );

    expect(await screen.findByText("Prod")).toBeInTheDocument();
    const topDeploy = screen.getByRole("button", {
      name: "一键部署 Agent",
    });
    await waitFor(() => expect(topDeploy).toBeDisabled());
    expect(topDeploy).toHaveAttribute(
      "title",
      "请先在虚拟局域网连接服务器",
    );
    expect(
      await screen.findByText("请先在虚拟局域网连接服务器"),
    ).toBeInTheDocument();
    expect(mocks.networkTest).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "更多操作" }));
    const menuDeploy = screen.getByRole("menuitem", {
      name: "一键部署 Agent",
    });
    expect(menuDeploy).toBeDisabled();
    expect(menuDeploy).toHaveAttribute(
      "title",
      "请先在虚拟局域网连接服务器",
    );
  });

  it("keeps deploy Agent disabled for a stale localStorage connection", async () => {
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: sampleServer.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    mocks.networkServerList.mockResolvedValue({ items: [sampleServer] });
    mocks.networkTest.mockRejectedValue(new Error("coordination offline"));
    mocks.hostList.mockResolvedValue({
      items: [sampleHost],
      total: 1,
      limit: 200,
      offset: 0,
    });
    mocks.state = baseStore({ hosts: [sampleHost] });

    render(
      <I18nProvider>
        <HostsPage />
      </I18nProvider>,
    );

    expect(
      await screen.findByText("请先在虚拟局域网连接服务器"),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "一键部署 Agent" }),
    ).toBeDisabled();
    expect(mocks.networkTest).toHaveBeenCalledWith(
      expect.objectContaining({
        coordination_url: sampleServer.coordination_url,
        relay_url: sampleServer.relay_url,
        ca_file: sampleServer.ca_file,
        network_id: sampleServer.network_id,
      }),
    );
    expect(mocks.networkServerNodes).not.toHaveBeenCalled();
  });
});
