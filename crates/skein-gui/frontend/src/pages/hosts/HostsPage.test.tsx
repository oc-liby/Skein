import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Host } from "../../api/types";
import { I18nProvider } from "../../i18n";
import { HostsPage } from "./HostsPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  hostList: vi.fn(),
}));

vi.mock("../../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../../api/daemon", () => ({
  daemonApi: {
    hostList: mocks.hostList,
    networkServerList: vi.fn().mockResolvedValue({ items: [] }),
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
  mocks.state = baseStore();
});

afterEach(cleanup);

describe("HostsPage", () => {
  it("renders host cards with connect action and keeps management collapsed", async () => {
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
    expect(screen.getByText("deploy@prod.example.com:22")).toBeInTheDocument();
    expect(screen.getByText("未测试")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "连接" })).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "一键部署 Agent" }),
    ).toBeInTheDocument();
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
});
