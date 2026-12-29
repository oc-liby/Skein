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
import type { Host, NetworkServer, Session } from "../../api/types";
import { I18nProvider } from "../../i18n";
import { ThemeProvider } from "../../state/theme";
import { NETWORK_CONNECTED_SERVERS_STORAGE_KEY } from "../../utils/networkServers";
import { HostsPage } from "./HostsPage";

const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>,
  hostList: vi.fn(),
  sftpList: vi.fn(),
  networkServerList: vi.fn(),
  networkTest: vi.fn(),
  networkServerNodes: vi.fn(),
}));

const SIDEBAR_WIDTH_KEY = "skein.hosts.sidebarWidth";
const FILES_HEIGHT_KEY = "skein.hosts.filesPanelHeight";
const initialInnerWidth = window.innerWidth;
const initialInnerHeight = window.innerHeight;

function setWindowSize(width: number, height: number) {
  Object.defineProperty(window, "innerWidth", {
    configurable: true,
    writable: true,
    value: width,
  });
  Object.defineProperty(window, "innerHeight", {
    configurable: true,
    writable: true,
    value: height,
  });
}

vi.mock("../../state/store", () => ({
  useAppStore: () => mocks.state,
}));

vi.mock("../sessions/TerminalView", () => ({
  TerminalView: () => null,
}));

vi.mock("../../api/daemon", () => ({
  daemonApi: {
    hostList: mocks.hostList,
    sftpList: mocks.sftpList,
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
    sessionClose: vi.fn(),
    sessionResize: vi.fn(),
    groupCreate: vi.fn(),
    groupUpdate: vi.fn(),
    hostExport: vi.fn(),
    hostImport: vi.fn(),
    sftpPut: vi.fn(),
    sftpGet: vi.fn(),
    operationCancel: vi.fn(),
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

const secondHost = {
  id: "host_2",
  name: "Stage",
  username: "ops",
  hostname: "stage.example.com",
  port: 2222,
  group: null,
  tags: [],
  revision: 1,
} as unknown as Host;

const sampleSession = {
  id: "sess_1",
  kind: "ssh",
  host_id: sampleHost.id,
  host_name: sampleHost.name,
  hostname: sampleHost.hostname,
  port: sampleHost.port,
  username: sampleHost.username,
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
    sessions: [] as Session[],
    activeSessionId: null as string | null,
    selectSession: vi.fn(),
    sftpProgress: {},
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
    bridgeStatusKnown: true,
    lastRefreshAt: "2026-12-30T03:33:50Z",
    refreshing: false,
    refreshAll: vi.fn().mockResolvedValue(undefined),
    refreshHosts: vi.fn().mockResolvedValue(undefined),
    refreshGroups: vi.fn().mockResolvedValue(undefined),
    refreshCredentials: vi.fn().mockResolvedValue(undefined),
    refreshOperations: vi.fn().mockResolvedValue(undefined),
    refreshSessions: vi.fn().mockResolvedValue(undefined),
    upsertHost: vi.fn(),
    upsertSession: vi.fn(),
    removeSession: vi.fn(),
    upsertOperation: vi.fn(),
    waitForOperation: vi.fn().mockResolvedValue(null),
    cancelOperation: vi.fn().mockResolvedValue(null),
    openHostSession: vi.fn().mockResolvedValue(true),
    openLocalSession: vi.fn().mockResolvedValue(null),
    sessionsBootstrapping: false,
    reconnectBridge: vi.fn().mockResolvedValue(undefined),
    navigate: vi.fn(),
    showToast: vi.fn(),
    ...overrides,
  };
}

function renderPage() {
  return render(
    <ThemeProvider>
      <I18nProvider>
        <HostsPage />
      </I18nProvider>
    </ThemeProvider>,
  );
}

function renderWithDefaultHost(overrides: Record<string, unknown> = {}) {
  return renderWithHosts([sampleHost], overrides);
}

function renderWithHosts(
  hosts: Host[],
  overrides: Record<string, unknown> = {},
) {
  mocks.hostList.mockResolvedValue({
    items: hosts,
    total: hosts.length,
    limit: 200,
    offset: 0,
  });
  mocks.state = baseStore({ hosts, ...overrides });
  return renderPage();
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("skein.language", "zh");
  mocks.hostList.mockReset();
  mocks.sftpList.mockReset().mockResolvedValue({
    result: {
      path: "/home/deploy",
      entries: [],
      total_entries: 0,
      returned_entries: 0,
      max_entries: 1000,
      truncated: false,
    },
  });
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

afterEach(() => {
  cleanup();
  setWindowSize(initialInnerWidth, initialInnerHeight);
});

describe("HostsPage", () => {
  it("renders the top toolbar, host sidebar, terminal tabs and a collapsed file browser", async () => {
    const user = userEvent.setup();
    mocks.hostList.mockResolvedValue({
      items: [sampleHost],
      total: 1,
      limit: 200,
      offset: 0,
    });
    mocks.state = baseStore({
      hosts: [sampleHost],
      sessions: [sampleSession],
      activeSessionId: sampleSession.id,
    });

    renderPage();

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();
    expect(
      within(sidebar).getByText("deploy@prod.example.com:22"),
    ).toBeInTheDocument();
    expect(within(sidebar).getByText("已连接")).toBeInTheDocument();
    expect(
      within(sidebar).getByRole("button", { name: "新建会话" }),
    ).toBeInTheDocument();

    const toolbar = screen
      .getByRole("heading", { name: "SSH 连接", level: 1 })
      .closest(".ssh-topbar") as HTMLElement;
    expect(
      within(toolbar).getByRole("heading", { name: "SSH 连接", level: 1 }),
    ).toBeInTheDocument();
    expect(within(toolbar).getByText(/上次更新时间/)).toBeInTheDocument();
    expect(
      within(toolbar).getByRole("button", { name: "本机 shell" }),
    ).toBeInTheDocument();
    expect(
      within(toolbar).getByRole("button", { name: "管理" }),
    ).toBeInTheDocument();
    expect(
      within(toolbar).getByRole("button", { name: "刷新" }),
    ).toBeInTheDocument();
    expect(
      within(toolbar).getByRole("button", { name: "新建 SSH 连接" }),
    ).toBeInTheDocument();

    expect(
      screen.queryByRole("tablist", { name: "SSH 连接分区" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("tab", { name: "文件传输" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "一键部署 Agent" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText("请先在虚拟局域网连接服务器"),
    ).not.toBeInTheDocument();

    const sessionTabs = screen.getByRole("tablist", { name: "会话标签" });
    expect(
      within(sessionTabs).getByRole("tab", { name: /Prod/ }),
    ).toHaveAttribute("aria-selected", "true");

    const expandButton = screen.getByRole("button", {
      name: "展开文件浏览",
    });
    expect(expandButton).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("远端目录")).not.toBeInTheDocument();
    expect(mocks.sftpList).not.toHaveBeenCalled();

    expect(
      screen.queryByText("分组、标签与导入导出"),
    ).not.toBeInTheDocument();
    await user.click(within(toolbar).getByRole("button", { name: "管理" }));
    expect(
      screen.getByText("分组、标签与导入导出"),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "导入" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "导出" })).toBeInTheDocument();

    await user.click(expandButton);
    expect(
      await screen.findByRole("button", { name: "收起文件浏览" }),
    ).toHaveAttribute("aria-expanded", "true");
    expect(await screen.findByText("远端目录")).toBeInTheDocument();
    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({
          host_id: sampleHost.id,
          path: ".",
        }),
      ),
    );

    await user.click(
      screen.getByRole("button", { name: "收起文件浏览" }),
    );
    expect(screen.queryByText("远端目录")).not.toBeInTheDocument();

    await user.click(within(toolbar).getByRole("button", { name: "刷新" }));
    expect(mocks.state.refreshAll).toHaveBeenCalled();
  });

  it("opens deploy dialogs from the host menu while the top bar stays clean", async () => {
    const user = userEvent.setup();
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: sampleServer.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    mocks.networkServerList.mockResolvedValue({ items: [sampleServer] });
    renderWithDefaultHost();

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "一键部署 Agent" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText("请先在虚拟局域网连接服务器"),
    ).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "更多操作" }));
    for (const label of [
      "新建会话",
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
    const deployAgent = screen.getByRole("menuitem", {
      name: "一键部署 Agent",
    });
    await waitFor(() => expect(deployAgent).toBeEnabled());

    await user.click(deployAgent);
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
  });

  it("explains deploy Agent availability only inside the host menu", async () => {
    const user = userEvent.setup();
    renderWithDefaultHost();

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "一键部署 Agent" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText("请先在虚拟局域网连接服务器"),
    ).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "更多操作" }));
    const menuDeploy = screen.getByRole("menuitem", {
      name: "一键部署 Agent",
    });
    await waitFor(() => expect(menuDeploy).toBeDisabled());
    expect(menuDeploy).toHaveAttribute(
      "title",
      "请先在虚拟局域网连接服务器",
    );
    expect(
      screen.queryByText("请先在虚拟局域网连接服务器"),
    ).not.toBeInTheDocument();
    expect(mocks.networkTest).not.toHaveBeenCalled();
  });

  it("keeps deploy Agent disabled for a stale localStorage connection", async () => {
    const user = userEvent.setup();
    window.localStorage.setItem(
      NETWORK_CONNECTED_SERVERS_STORAGE_KEY,
      JSON.stringify([
        { id: sampleServer.id, connected_at: "2026-12-30T00:00:00Z" },
      ]),
    );
    mocks.networkServerList.mockResolvedValue({ items: [sampleServer] });
    mocks.networkTest.mockRejectedValue(new Error("coordination offline"));
    renderWithDefaultHost();

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "更多操作" }));
    const menuDeploy = screen.getByRole("menuitem", {
      name: "一键部署 Agent",
    });
    await waitFor(() => expect(menuDeploy).toBeDisabled());
    expect(menuDeploy).toHaveAttribute(
      "title",
      "请先在虚拟局域网连接服务器",
    );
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

  it("selects a host on single click without opening a session", async () => {
    const user = userEvent.setup();
    renderWithHosts([sampleHost, secondHost], {
      sessions: [sampleSession],
      activeSessionId: sampleSession.id,
    });

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Stage")).toBeInTheDocument();
    const prodRow = within(sidebar)
      .getByTitle("Prod · deploy@prod.example.com:22")
      .closest(".ssh-host-row");
    const stageRow = within(sidebar)
      .getByTitle("Stage · ops@stage.example.com:2222")
      .closest(".ssh-host-row");
    expect(prodRow).toHaveClass("selected");
    expect(stageRow).not.toHaveClass("selected");

    await user.click(
      within(sidebar).getByTitle("Stage · ops@stage.example.com:2222"),
    );

    expect(stageRow).toHaveClass("selected");
    expect(prodRow).not.toHaveClass("selected");
    expect(mocks.state.openHostSession).not.toHaveBeenCalled();
  });

  it("opens a new session from double click, the connect button, the context menu and switches tabs", async () => {
    const user = userEvent.setup();
    renderWithHosts([sampleHost, secondHost], {
      sessions: [sampleSession],
      activeSessionId: sampleSession.id,
    });

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Stage")).toBeInTheDocument();
    const prodTitle = "Prod · deploy@prod.example.com:22";
    const stageTitle = "Stage · ops@stage.example.com:2222";
    const prodRow = within(sidebar)
      .getByTitle(prodTitle)
      .closest(".ssh-host-row") as HTMLElement;
    const stageRow = within(sidebar)
      .getByTitle(stageTitle)
      .closest(".ssh-host-row") as HTMLElement;

    await user.dblClick(within(sidebar).getByTitle(stageTitle));
    expect(mocks.state.openHostSession).toHaveBeenCalledTimes(1);
    expect(mocks.state.openHostSession).toHaveBeenLastCalledWith(secondHost);
    await waitFor(() =>
      expect(
        within(stageRow).getByRole("button", { name: "新建会话" }),
      ).toBeEnabled(),
    );

    await user.click(
      within(prodRow).getByRole("button", { name: "新建会话" }),
    );
    expect(mocks.state.openHostSession).toHaveBeenCalledTimes(2);
    expect(mocks.state.openHostSession).toHaveBeenLastCalledWith(sampleHost);

    fireEvent.contextMenu(stageRow);
    await user.click(screen.getByRole("menuitem", { name: "新建会话" }));
    expect(mocks.state.openHostSession).toHaveBeenCalledTimes(3);
    expect(mocks.state.openHostSession).toHaveBeenLastCalledWith(secondHost);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();

    const sessionTabs = screen.getByRole("tablist", { name: "会话标签" });
    await user.click(within(sessionTabs).getByRole("tab", { name: /Prod/ }));
    expect(mocks.state.selectSession).toHaveBeenCalledWith(sampleSession.id);
  });

  it("opens the file browser for a host from its row menu", async () => {
    const user = userEvent.setup();
    renderWithDefaultHost();

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "更多操作" }));
    await user.click(
      screen.getByRole("menuitem", { name: "文件传输" }),
    );

    expect(
      await screen.findByRole("button", { name: "收起文件浏览" }),
    ).toHaveAttribute("aria-expanded", "true");
    expect(await screen.findByText("远端目录")).toBeInTheDocument();
    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({ host_id: sampleHost.id }),
      ),
    );
  });

  it("shows an empty-state guide and opens the wizard from the top toolbar", async () => {
    const user = userEvent.setup();
    mocks.hostList.mockResolvedValue({
      items: [],
      total: 0,
      limit: 200,
      offset: 0,
    });
    mocks.state = baseStore();
    renderPage();

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(
      await within(sidebar).findByText("还没有 SSH 主机"),
    ).toBeInTheDocument();
    expect(
      within(sidebar).getAllByRole("button", { name: "新建 SSH 连接" }).length,
    ).toBeGreaterThan(0);

    const toolbar = screen
      .getByRole("heading", { name: "SSH 连接", level: 1 })
      .closest(".ssh-topbar") as HTMLElement;
    await user.click(
      within(toolbar).getByRole("button", { name: "新建 SSH 连接" }),
    );

    expect(
      screen.getByRole("heading", { name: "新建 SSH 连接" }),
    ).toBeInTheDocument();
    expect(screen.getByText("连接到哪台服务器？")).toBeInTheDocument();
  });

  it("opens a new local shell from the SSH top toolbar", async () => {
    const user = userEvent.setup();
    const openLocalSession = vi.fn().mockResolvedValue(null);
    renderWithDefaultHost({ openLocalSession });

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: "本机 shell" }),
    );
    expect(openLocalSession).toHaveBeenCalledTimes(1);
  });

  it("opens the host actions menu from a row context menu and blocks the default menu", async () => {
    const user = userEvent.setup();
    renderWithDefaultHost();

    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();
    const row = within(sidebar).getByRole("listitem");
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();

    expect(
      fireEvent.contextMenu(row, { clientX: 160, clientY: 120 }),
    ).toBe(false);
    const menu = screen.getByRole("menu");
    expect(menu).toHaveStyle({ top: "120px", left: "160px" });
    for (const label of [
      "新建会话",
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
      screen.getByRole("menuitem", { name: "文件传输" }),
    );
    expect(
      await screen.findByRole("button", { name: "收起文件浏览" }),
    ).toHaveAttribute("aria-expanded", "true");
  });

  it("resizes, persists, resets and clamps the host sidebar width", async () => {
    renderWithDefaultHost();
    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();

    const handle = screen.getByRole("separator", {
      name: "调整主机列表宽度",
    });
    const workspaceBody = handle.closest(
      ".ssh-workspace-body",
    ) as HTMLElement;
    expect(handle).toHaveAttribute("aria-orientation", "vertical");
    expect(handle).toHaveAttribute("aria-valuemin", "200");
    expect(handle).toHaveAttribute("aria-valuemax", "420");
    expect(handle).toHaveAttribute("aria-valuenow", "296");

    fireEvent.pointerDown(handle, {
      pointerId: 1,
      button: 0,
      clientX: 500,
      clientY: 200,
    });
    expect(document.body).toHaveClass("panel-resizing");
    expect(
      document.querySelector(".ssh-resize-overlay.col-resize"),
    ).toBeInTheDocument();

    fireEvent.pointerMove(handle, { pointerId: 1, clientX: 560 });
    expect(handle).toHaveAttribute("aria-valuenow", "356");
    expect(
      workspaceBody.style.getPropertyValue("--ssh-sidebar-width"),
    ).toBe("356px");
    expect(window.localStorage.getItem(SIDEBAR_WIDTH_KEY)).toBe("356");

    fireEvent.pointerMove(handle, { pointerId: 1, clientX: 2000 });
    expect(handle).toHaveAttribute("aria-valuenow", "420");
    expect(window.localStorage.getItem(SIDEBAR_WIDTH_KEY)).toBe("420");

    fireEvent.pointerMove(handle, { pointerId: 1, clientX: 0 });
    expect(handle).toHaveAttribute("aria-valuenow", "200");
    expect(window.localStorage.getItem(SIDEBAR_WIDTH_KEY)).toBe("200");

    fireEvent.pointerUp(handle, { pointerId: 1, clientX: 0 });
    expect(document.body).not.toHaveClass("panel-resizing");
    expect(document.querySelector(".ssh-resize-overlay")).not.toBeInTheDocument();

    fireEvent.keyDown(handle, { key: "ArrowRight" });
    expect(handle).toHaveAttribute("aria-valuenow", "216");
    expect(window.localStorage.getItem(SIDEBAR_WIDTH_KEY)).toBe("216");

    fireEvent.keyDown(handle, { key: "ArrowLeft" });
    expect(handle).toHaveAttribute("aria-valuenow", "200");

    fireEvent(
      handle,
      new MouseEvent("dblclick", { bubbles: true, cancelable: true }),
    );
    expect(handle).toHaveAttribute("aria-valuenow", "296");
    expect(window.localStorage.getItem(SIDEBAR_WIDTH_KEY)).toBeNull();
    expect(
      workspaceBody.style.getPropertyValue("--ssh-sidebar-width"),
    ).toBe("296px");
  });

  it("restores the persisted sidebar width and clamps it when the window narrows", async () => {
    window.localStorage.setItem(SIDEBAR_WIDTH_KEY, "360");
    renderWithDefaultHost();

    const handle = screen.getByRole("separator", {
      name: "调整主机列表宽度",
    });
    const workspaceBody = handle.closest(
      ".ssh-workspace-body",
    ) as HTMLElement;
    expect(handle).toHaveAttribute("aria-valuenow", "360");

    setWindowSize(650, 768);
    fireEvent(window, new Event("resize"));
    await waitFor(() => expect(handle).toHaveAttribute("aria-valuenow", "284"));
    expect(
      workspaceBody.style.getPropertyValue("--ssh-sidebar-width"),
    ).toBe("284px");
  });

  it("resizes, persists, resets and clamps the file browser height", async () => {
    const user = userEvent.setup();
    renderWithDefaultHost();
    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Prod")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "展开文件浏览" }));

    const handle = await screen.findByRole("separator", {
      name: "调整文件浏览高度",
    });
    const workspaceMain = handle.closest(".ssh-main") as HTMLElement;
    expect(handle).toHaveAttribute("aria-orientation", "horizontal");
    expect(handle).toHaveAttribute("aria-valuemin", "160");
    expect(handle).toHaveAttribute("aria-valuemax", "538");
    expect(handle).toHaveAttribute("aria-valuenow", "338");

    fireEvent.pointerDown(handle, {
      pointerId: 2,
      button: 0,
      clientX: 200,
      clientY: 300,
    });
    expect(
      document.querySelector(".ssh-resize-overlay.row-resize"),
    ).toBeInTheDocument();

    fireEvent.pointerMove(handle, { pointerId: 2, clientY: 200 });
    expect(handle).toHaveAttribute("aria-valuenow", "438");
    expect(
      workspaceMain.style.getPropertyValue("--ssh-files-panel-height"),
    ).toBe("438px");
    expect(window.localStorage.getItem(FILES_HEIGHT_KEY)).toBe("438");

    fireEvent.pointerMove(handle, { pointerId: 2, clientY: 2000 });
    expect(handle).toHaveAttribute("aria-valuenow", "160");
    expect(window.localStorage.getItem(FILES_HEIGHT_KEY)).toBe("160");

    fireEvent.pointerMove(handle, { pointerId: 2, clientY: -2000 });
    expect(handle).toHaveAttribute("aria-valuenow", "538");
    expect(window.localStorage.getItem(FILES_HEIGHT_KEY)).toBe("538");

    fireEvent.pointerUp(handle, { pointerId: 2, clientY: -2000 });
    expect(document.body).not.toHaveClass("panel-resizing");

    fireEvent.keyDown(handle, { key: "ArrowDown" });
    expect(handle).toHaveAttribute("aria-valuenow", "522");
    fireEvent.keyDown(handle, { key: "ArrowUp" });
    expect(handle).toHaveAttribute("aria-valuenow", "538");

    fireEvent(
      handle,
      new MouseEvent("dblclick", { bubbles: true, cancelable: true }),
    );
    expect(handle).toHaveAttribute("aria-valuenow", "338");
    expect(window.localStorage.getItem(FILES_HEIGHT_KEY)).toBeNull();
  });

  it("clamps the persisted file browser height when the window height shrinks", async () => {
    const user = userEvent.setup();
    setWindowSize(1024, 1000);
    window.localStorage.setItem(FILES_HEIGHT_KEY, "500");
    renderWithDefaultHost();

    await user.click(screen.getByRole("button", { name: "展开文件浏览" }));
    const handle = await screen.findByRole("separator", {
      name: "调整文件浏览高度",
    });
    const workspaceMain = handle.closest(".ssh-main") as HTMLElement;
    expect(handle).toHaveAttribute("aria-valuenow", "500");

    setWindowSize(1024, 500);
    fireEvent(window, new Event("resize"));
    await waitFor(() => expect(handle).toHaveAttribute("aria-valuenow", "334"));
    expect(
      workspaceMain.style.getPropertyValue("--ssh-files-panel-height"),
    ).toBe("334px");
  });

  it("shows the directory table first for the selected host with transfer settings folded", async () => {
    const user = userEvent.setup();
    mocks.sftpList.mockResolvedValue({
      result: {
        path: "/srv/app",
        entries: [
          {
            name: "logs",
            path: "/srv/app/logs",
            type: "directory",
            size: null,
            permissions: 493,
            permissions_text: "drwxr-xr-x",
            mtime: "2026-12-30T00:00:00Z",
          },
        ],
        total_entries: 1,
        returned_entries: 1,
        max_entries: 1000,
        truncated: false,
      },
    });
    renderWithHosts([sampleHost, secondHost]);
    const sidebar = screen.getByRole("complementary", { name: "SSH 主机" });
    expect(await within(sidebar).findByText("Stage")).toBeInTheDocument();

    await user.click(
      within(sidebar).getByTitle("Stage · ops@stage.example.com:2222"),
    );
    await user.click(screen.getByRole("button", { name: "展开文件浏览" }));

    expect(await screen.findByText("logs")).toBeInTheDocument();
    expect(screen.getByText("共 1 项")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "传输设置" }),
    ).toHaveAttribute("aria-expanded", "false");
    expect(
      document.querySelector("#directory-transfer-settings"),
    ).not.toBeInTheDocument();
    await waitFor(() =>
      expect(mocks.sftpList).toHaveBeenCalledWith(
        expect.objectContaining({
          host_id: secondHost.id,
          path: ".",
        }),
      ),
    );
  });
});
